//! The greetd greeter client: the IPC half of the kuma greeter.
//! Phase one is the protocol layer, pure and testable: framed JSON
//! over the unix socket greetd hands its greeters in `GREETD_SOCK`,
//! the login flow driven message by message, and the session list
//! read from the wayland-sessions desktop files. No UI, no system
//! state touched; the gpui front end (phase two) hangs off these
//! functions. Protocol reference: greetd-ipc(7) on this image.

use anyhow::Context;
use serde::{Deserialize, Serialize};
use std::io::{BufReader, Read, Write};
use std::os::unix::net::UnixStream;

// ---------- wire types ----------

/// A greeter request. Reference: greetd-ipc(7) "Requests".
#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request<'a> {
    CreateSession {
        username: &'a str,
    },
    PostAuthMessageResponse {
        response: Option<&'a str>,
    },
    StartSession {
        cmd: Vec<&'a str>,
        env: Vec<&'a str>,
    },
    CancelSession,
}

/// A greeter response. The generated JSON may carry extra fields
/// (greetd adds some over versions); serde ignores what it does not
/// know.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Response {
    Success,
    Error {
        error_type: String,
        description: String,
    },
    AuthMessage {
        auth_message_type: AuthMessageType,
        auth_message: String,
    },
}

/// The four auth message kinds: a question to answer (visible or
/// secret), or a statement to acknowledge (info or error).
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AuthMessageType {
    Visible,
    Secret,
    Info,
    Error,
}

// ---------- the client ----------

/// A connection to greetd. One session conversation at a time; the
/// greeter drives it to `start_session` or cancels.
pub struct GreetdClient {
    stream: UnixStream,
    reader: BufReader<UnixStream>,
}

impl GreetdClient {
    /// Connect through the environment, the way greetd launches
    /// greeters.
    pub fn connect() -> anyhow::Result<Self> {
        let path = std::env::var("GREETD_SOCK")
            .context("GREETD_SOCK is not set: not running under greetd")?;
        Self::connect_to(&path)
    }

    pub fn connect_to(path: &str) -> anyhow::Result<Self> {
        let stream =
            UnixStream::connect(path).with_context(|| format!("connecting to greetd at {path}"))?;
        // greetd is a trusted, root-owned peer, but a wedged one must not
        // pin the greeter's auth thread forever ("signing in..." with no
        // exit); a dead one already recovers, the socket closes and every
        // read errors.
        stream.set_read_timeout(Some(GREETD_EXCHANGE_TIMEOUT))?;
        let reader = BufReader::new(stream.try_clone()?);
        Ok(Self { stream, reader })
    }

    /// Send one request and read its single response.
    pub fn request(&mut self, request: &Request) -> anyhow::Result<Response> {
        self.send(request)?;
        self.read_response()
    }

    fn send(&mut self, request: &Request) -> anyhow::Result<()> {
        let payload = serde_json::to_vec(request)?;
        self.stream
            .write_all(&(payload.len() as u32).to_ne_bytes())?;
        self.stream.write_all(&payload)?;
        self.stream.flush()?;
        Ok(())
    }

    /// Read one response: a 32-bit native-order length prefix, then
    /// that many bytes of JSON. Reading without sending is what the
    /// auth flow needs between create_session and each answer. The
    /// peer is greetd (root-owned socket), so the cap is insurance:
    /// still refuse to allocate what a header alone claims.
    pub fn read_response(&mut self) -> anyhow::Result<Response> {
        let mut length = [0u8; 4];
        self.reader.read_exact(&mut length)?;
        let length = u32::from_ne_bytes(length) as usize;
        anyhow::ensure!(
            length <= MAX_RESPONSE,
            "greetd advertises a {length}-byte response; refusing the allocation"
        );
        let mut payload = vec![0u8; length];
        self.reader.read_exact(&mut payload)?;
        Ok(serde_json::from_slice(&payload)?)
    }
}

// ---------- the login flow ----------

/// A ceiling on the JSON payload a length prefix may claim (see
/// `read_response`): real greetd messages are tiny.
const MAX_RESPONSE: usize = 1024 * 1024;

/// How long one greetd request/response round trip may take. Most take
/// milliseconds, but the answer to a finger prompt takes as long as
/// pam_fprintd waits for a touch: 30 s by default. At 30 s here too, the
/// greeter gave up first, and a typed password behind the reader was
/// never sent. The bound exists so a wedged greetd surfaces as an error
/// instead of a forever-busy greeter.
const GREETD_EXCHANGE_TIMEOUT: std::time::Duration = crate::fingerprint::EXCHANGE_TIMEOUT;

/// What the card says while a typed password waits for the reader. PAM
/// asks in its own order, and the greeter cannot skip the reader.
const READER_FIRST: &str =
    "touch the fingerprint reader, or wait about 30 seconds to use your password";

/// A real PAM exchange is a handful of messages; more is a broken or
/// hostile peer, and every secret question would carry the password
/// again.
const MAX_AUTH_MESSAGES: usize = 16;

/// How a login attempt ended: the session is running, or the auth
/// failed with greetd's description (the greeter shows it).
#[derive(Debug, PartialEq, Eq)]
pub enum LoginOutcome {
    Started,
    AuthFailed(String),
}

/// Drive one login attempt: create the session for `username`, answer
/// every auth message on the way (the password goes to secret questions
/// only; a visible question must never receive it, where a module could
/// echo it or log it, matching the polkit agent's rule), then start
/// `cmd`. pam_fprintd's status prompts ("place your finger...") ride
/// greetd as secret questions too: they take the empty string instead,
/// and their text goes out on `notes` for the card to show. A wrong
/// password surfaces as `AuthFailed` and
/// the caller may simply try again: greetd ended that attempt.
pub fn login(
    client: &mut GreetdClient,
    username: &str,
    password: &str,
    cmd: &[&str],
    notes: &smol::channel::Sender<String>,
) -> anyhow::Result<LoginOutcome> {
    let mut response = client.request(&Request::CreateSession { username })?;
    let mut messages = 0;
    let mut password_sent = false;
    loop {
        messages += 1;
        anyhow::ensure!(
            messages <= MAX_AUTH_MESSAGES,
            "the greetd auth exchange never ended"
        );
        match response {
            Response::Success => break,
            Response::Error { description, .. } => {
                return Ok(LoginOutcome::AuthFailed(description));
            }
            Response::AuthMessage {
                auth_message_type,
                auth_message,
            } => {
                // a question takes an answer: the password only for the
                // secret one that is not a fingerprint status prompt
                // (pam_fprintd ignores those answers), an empty string
                // for visible questions (a module asking echo-on wanted
                // a username or a confirmation, never the password),
                // and info and error statements only want an
                // acknowledgement
                let finger = crate::fingerprint::finger_prompt(&auth_message);
                if finger {
                    let behind_reader = !password.is_empty()
                        && !password_sent
                        && crate::fingerprint::waiting(&auth_message);
                    let _ = notes.try_send(if behind_reader {
                        READER_FIRST.to_string()
                    } else {
                        auth_message.clone()
                    });
                }
                let answer = match auth_message_type {
                    AuthMessageType::Secret if !finger => {
                        password_sent = true;
                        Some(password)
                    }
                    AuthMessageType::Info | AuthMessageType::Error => None,
                    _ => Some(""),
                };
                response =
                    client.request(&Request::PostAuthMessageResponse { response: answer })?;
            }
        }
    }
    match client.request(&Request::StartSession {
        cmd: cmd.to_vec(),
        env: vec![],
    })? {
        Response::Success => Ok(LoginOutcome::Started),
        Response::Error { description, .. } => {
            anyhow::bail!("session failed to start: {description}")
        }
        Response::AuthMessage { auth_message, .. } => {
            anyhow::bail!("unexpected auth message at start: {auth_message}")
        }
    }
}

/// Drop whatever session greetd has half-configured: the answer to a
/// cancelled attempt. Best effort by nature.
pub fn cancel(client: &mut GreetdClient) {
    let _ = client.request(&Request::CancelSession);
}

// ---------- the session list ----------

// the session list is the platform's desktop-entry work (the greeter
// variant): the names ride to greetd verbatim, no field codes
pub use kuma_platform::desktop::{Session, wayland_sessions};

#[cfg(test)]
mod tests {
    use super::*;

    /// A notes channel the tests never read: finger prompts land in it
    /// and die with the channel when the attempt ends.
    fn drop_channel() -> smol::channel::Sender<String> {
        smol::channel::unbounded().0
    }

    /// A fake greetd: one end of a socket pair, a scripted reply list
    /// served frame by frame, and the requests it received returned
    /// for assertions.
    struct FakeGreetd {
        requests: std::sync::mpsc::Receiver<serde_json::Value>,
        /// held, not read: the client owns the pair's live end
        _stream: UnixStream,
    }

    impl FakeGreetd {
        fn spawn(responses: &[serde_json::Value]) -> (GreetdClient, FakeGreetd) {
            use std::sync::mpsc;
            let (mine, theirs) = UnixStream::pair().unwrap();
            let (tx, rx) = mpsc::channel();
            let mut responses: Vec<Vec<u8>> = responses
                .iter()
                .map(|reply| serde_json::to_vec(reply).unwrap())
                .collect();
            // served in the order written: pop takes the last
            responses.reverse();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(theirs.try_clone().unwrap());
                let mut theirs = theirs;
                loop {
                    let mut length = [0u8; 4];
                    if reader.read_exact(&mut length).is_err() {
                        break;
                    }
                    let length = u32::from_ne_bytes(length) as usize;
                    let mut payload = vec![0u8; length];
                    reader.read_exact(&mut payload).unwrap();
                    tx.send(serde_json::from_slice(&payload).unwrap()).unwrap();
                    let reply = match responses.pop() {
                        Some(reply) => reply,
                        None => break,
                    };
                    let _ = theirs.write_all(&(reply.len() as u32).to_ne_bytes());
                    let _ = theirs.write_all(&reply);
                }
            });
            let reader = BufReader::new(mine.try_clone().unwrap());
            let fake = FakeGreetd {
                requests: rx,
                _stream: mine.try_clone().unwrap(),
            };
            (
                GreetdClient {
                    stream: mine,
                    reader,
                },
                fake,
            )
        }

        fn sent(&self, index: usize) -> serde_json::Value {
            self.requests
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap_or_else(|_| panic!("request {index} never arrived"))
        }
    }

    fn auth_message(kind: &str, text: &str) -> serde_json::Value {
        serde_json::json!({
            "type": "auth_message",
            "auth_message_type": kind,
            "auth_message": text,
        })
    }

    fn error(kind: &str, text: &str) -> serde_json::Value {
        serde_json::json!({
            "type": "error",
            "error_type": kind,
            "description": text,
        })
    }

    #[test]
    fn happy_path_answers_secret_and_starts() {
        let script = vec![
            auth_message("secret", "Password: "),
            serde_json::json!({ "type": "success" }),
            serde_json::json!({ "type": "success" }),
        ];
        let (mut client, fake) = FakeGreetd::spawn(&script);

        let outcome = login(
            &mut client,
            "martin",
            "hunter2",
            &["niri-session"],
            &drop_channel(),
        )
        .unwrap();
        assert_eq!(outcome, LoginOutcome::Started);

        let create = fake.sent(0);
        assert_eq!(create["type"], "create_session");
        assert_eq!(create["username"], "martin");

        let answer = fake.sent(1);
        assert_eq!(answer["type"], "post_auth_message_response");
        assert_eq!(answer["response"], "hunter2");

        let start = fake.sent(2);
        assert_eq!(start["type"], "start_session");
        assert_eq!(start["cmd"], serde_json::json!(["niri-session"]));
    }

    #[test]
    fn wrong_password_reads_as_auth_failed() {
        let script = vec![
            auth_message("secret", "Password: "),
            error("auth_error", "Authentication failure"),
        ];
        let (mut client, _fake) = FakeGreetd::spawn(&script);

        let outcome = login(
            &mut client,
            "martin",
            "nope",
            &["niri-session"],
            &drop_channel(),
        )
        .unwrap();
        assert_eq!(
            outcome,
            LoginOutcome::AuthFailed("Authentication failure".into())
        );
    }

    #[test]
    fn finger_prompts_get_an_empty_answer_and_a_note_password_is_saved() {
        // the greetd transport of the fingerprint exchange: pam_fprintd
        // (via the greetd service's stack) sends its status prompt as a
        // secret question, then pam_unix asks for the password. The
        // finger prompt must not learn the password, its text must go
        // out on the note channel for the card, and the password must
        // still reach the prompt that reads it.
        let script = vec![
            auth_message("secret", "Place your finger on the fingerprint reader"),
            auth_message("secret", "Password: "),
            serde_json::json!({ "type": "success" }),
            serde_json::json!({ "type": "success" }),
        ];
        let (mut client, fake) = FakeGreetd::spawn(&script);
        let (note_tx, note_rx) = smol::channel::unbounded::<String>();

        let outcome = login(
            &mut client,
            "martin",
            "hunter2",
            &["niri-session"],
            &note_tx,
        )
        .unwrap();
        assert_eq!(outcome, LoginOutcome::Started);

        let requests: Vec<serde_json::Value> = (0..4).map(|i| fake.sent(i)).collect();
        assert_eq!(
            requests[1]["response"], "",
            "the finger prompt must not get the password: {requests:?}"
        );
        assert_eq!(requests[2]["response"], "hunter2");

        drop(note_tx);
        let note = note_rx.recv_blocking().unwrap();
        // the typed password is behind the reader, so the note says so
        assert_eq!(note, READER_FIRST);
        assert!(note_rx.recv_blocking().is_err());
    }

    #[test]
    fn the_note_promises_a_password_check_only_when_one_is_coming() {
        let finger = "Place your finger on the fingerprint reader";
        let note_for = |script: &[serde_json::Value], password: &str| {
            let (mut client, _fake) = FakeGreetd::spawn(script);
            let (note_tx, note_rx) = smol::channel::unbounded::<String>();
            login(&mut client, "martin", password, &["niri-session"], &note_tx).unwrap();
            note_rx.try_recv().unwrap()
        };
        let success = serde_json::json!({ "type": "success" });
        // no password typed
        let script = [
            auth_message("secret", finger),
            success.clone(),
            success.clone(),
        ];
        assert_eq!(note_for(&script, ""), finger);
        // a stack that asks for the password first has already used it
        let script = [
            auth_message("secret", "Password: "),
            auth_message("secret", finger),
            success.clone(),
            success,
        ];
        assert_eq!(note_for(&script, "hunter2"), finger);
    }

    #[test]
    fn password_first_stacks_take_a_password_or_a_touch() {
        let finger = "Place your finger on the fingerprint reader";
        let success = serde_json::json!({ "type": "success" });
        // an empty field passes the password prompt by, and then touches
        let script = [
            auth_message("secret", "Password: "),
            auth_message("secret", finger),
            success.clone(),
            success.clone(),
        ];
        let (mut client, fake) = FakeGreetd::spawn(&script);
        let (note_tx, note_rx) = smol::channel::unbounded::<String>();
        let outcome = login(&mut client, "martin", "", &["niri-session"], &note_tx).unwrap();
        assert_eq!(outcome, LoginOutcome::Started);
        let requests: Vec<serde_json::Value> = (0..4).map(|i| fake.sent(i)).collect();
        assert_eq!(requests[1]["response"], "");
        assert_eq!(requests[2]["response"], "");
        assert_eq!(note_rx.try_recv().unwrap(), finger);
        // a typed password is used at once, and nothing mentions a wait
        let script = [
            auth_message("secret", "Password: "),
            success.clone(),
            success,
        ];
        let (mut client, fake) = FakeGreetd::spawn(&script);
        let (note_tx, note_rx) = smol::channel::unbounded::<String>();
        login(
            &mut client,
            "martin",
            "hunter2",
            &["niri-session"],
            &note_tx,
        )
        .unwrap();
        let requests: Vec<serde_json::Value> = (0..3).map(|i| fake.sent(i)).collect();
        assert_eq!(requests[1]["response"], "hunter2");
        assert!(note_rx.try_recv().is_err());
    }

    #[test]
    fn greetd_may_take_longer_than_the_reader() {
        // pam_fprintd's default wait, with room for the stack's delays
        assert!(GREETD_EXCHANGE_TIMEOUT.as_secs() >= 60);
    }

    #[test]
    fn info_messages_are_acknowledged_without_password() {
        let script = vec![
            auth_message("info", "Password expires today"),
            auth_message("secret", "Password: "),
            serde_json::json!({ "type": "success" }),
            serde_json::json!({ "type": "success" }),
        ];
        let (mut client, fake) = FakeGreetd::spawn(&script);

        let outcome = login(
            &mut client,
            "martin",
            "hunter2",
            &["niri-session"],
            &drop_channel(),
        )
        .unwrap();
        assert_eq!(outcome, LoginOutcome::Started);

        let create = fake.sent(0);
        assert_eq!(create["username"], "martin");
        let ack = fake.sent(1);
        assert_eq!(ack["type"], "post_auth_message_response");
        assert_eq!(ack["response"], serde_json::Value::Null);
        assert_eq!(fake.sent(2)["response"], "hunter2");
    }

    #[test]
    fn visible_questions_get_an_empty_answer_never_the_password() {
        // an echo-on question wanted a username or a confirmation; the
        // password must not ride to whatever would echo it back
        let script = vec![
            auth_message("visible", "Login: "),
            auth_message("secret", "Password: "),
            serde_json::json!({ "type": "success" }),
            serde_json::json!({ "type": "success" }),
        ];
        let (mut client, fake) = FakeGreetd::spawn(&script);

        let outcome = login(
            &mut client,
            "martin",
            "hunter2",
            &["niri-session"],
            &drop_channel(),
        )
        .unwrap();
        assert_eq!(outcome, LoginOutcome::Started);

        let requests: Vec<serde_json::Value> = (0..4).map(|i| fake.sent(i)).collect();
        assert_eq!(
            requests[1]["response"], "",
            "the visible question must not get the password: {requests:?}"
        );
        assert_eq!(requests[2]["response"], "hunter2");
    }

    #[test]
    fn pam_error_message_is_surfaced_not_answered_with_the_password() {
        // some PAM stacks report failure as an auth_message of type
        // error rather than an error response: the greeter must not
        // feed the password back into it
        let script = vec![
            auth_message("secret", "Password: "),
            auth_message("error", "Authentication token manipulation error"),
            error("auth_error", "Authentication failure"),
        ];
        let (mut client, fake) = FakeGreetd::spawn(&script);

        let outcome = login(
            &mut client,
            "martin",
            "hunter2",
            &["niri-session"],
            &drop_channel(),
        )
        .unwrap();
        assert!(matches!(outcome, LoginOutcome::AuthFailed(_)));
        // the password went to the question, the error statement got
        // an acknowledgement with no password in it
        assert_eq!(fake.sent(0)["username"], "martin");
        assert_eq!(fake.sent(1)["response"], "hunter2");
        assert_eq!(fake.sent(2)["response"], serde_json::Value::Null);
    }

    #[test]
    fn framing_is_length_prefixed_json() {
        let script = vec![serde_json::json!({ "type": "success" })];
        let (mut client, fake) = FakeGreetd::spawn(&script);

        let response = client
            .request(&Request::StartSession {
                cmd: vec!["niri-session"],
                env: vec![],
            })
            .unwrap();
        assert!(matches!(response, Response::Success));
        assert_eq!(fake.sent(0)["type"], "start_session");
    }

    // wayland_sessions itself is tested where it lives
    // (kuma-platform/src/desktop.rs); the greeter only consumes it.
}
