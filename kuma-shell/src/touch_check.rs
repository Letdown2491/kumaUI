//! One fingerprint check for the lock screen, in a process of its own
//! (#216). pam_fprintd leaks an open file on every check, and nothing
//! outside it can say which files are safe to close. In a helper, the
//! leak goes when the check does.
//!
//! The helper is this same program, started with [`HELPER_ARG`]. It
//! runs PAM and says what happened on stdout, one JSON [`Line`] each.
//! Its stdin carries nothing: when the shell closes it, or dies, the
//! helper exits at once, and fprintd takes the reader back.

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::process::{Child, ChildStdin, Command, Stdio};

use serde::{Deserialize, Serialize};

use crate::lock::AuthError;

/// The private argument that makes kuma-shell run one check and exit.
pub const HELPER_ARG: &str = "fingerprint-check";

/// The longest one check may take. fprintd ends a check that nobody
/// touches after 30 s, and allows a few bad touches, so only a hung one
/// gets this far.
const LIMIT_MS: i32 = 5 * 60 * 1000;

/// More than any check says.
const MAX_OUTPUT: u64 = 64 * 1024;

/// What the helper says. The last line is the verdict.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
enum Line {
    /// PAM's own words for the person at the reader.
    Note(String),
    Verified,
    Rejected,
    Failed(String),
}

/// A running check.
pub(crate) struct Check(Child);

/// Ends the check when dropped.
pub(crate) struct Stop(#[allow(dead_code)] ChildStdin);

/// Start a check. `/proc/self/exe` is the program this shell is running,
/// even if an update has replaced the file since.
pub(crate) fn start() -> std::io::Result<(Check, Stop)> {
    let mut command = Command::new("/proc/self/exe");
    command.arg(HELPER_ARG);
    start_command(command)
}

fn start_command(mut command: Command) -> std::io::Result<(Check, Stop)> {
    kuma_platform::process::standard_handles_only(&mut command);
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let stdin = child.stdin.take().expect("stdin is piped");
    Ok((Check(child), Stop(stdin)))
}

impl Check {
    /// Wait for the verdict, passing on each note. Only a check that
    /// ends by saying so, and exits cleanly, is verified: an exit code
    /// alone could come from any program that never ran PAM.
    pub(crate) fn wait(mut self, mut note: impl FnMut(String)) -> Result<(), AuthError> {
        let stdout = self.0.stdout.take().expect("stdout is piped");
        let mut verdict = None;
        for line in BufReader::new(stdout.take(MAX_OUTPUT)).lines() {
            let Ok(line) = line else { break };
            verdict = match serde_json::from_str(&line) {
                Ok(Line::Note(text)) => {
                    note(text);
                    None
                }
                Ok(line) => Some(line),
                Err(err) => {
                    log::warn!("fingerprint check: a line did not parse: {err}");
                    None
                }
            };
        }
        let exited = self.0.wait().is_ok_and(|status| status.success());
        match verdict {
            Some(Line::Verified) if exited => Ok(()),
            Some(Line::Rejected) => Err(AuthError::Rejected),
            Some(Line::Failed(text)) => Err(AuthError::Systemic(text)),
            _ => Err(AuthError::Systemic(
                "the fingerprint check stopped early".into(),
            )),
        }
    }
}

/// The helper's side: one check, then the exit code.
pub fn run_helper() -> i32 {
    let out = match take_stdout() {
        Ok(out) => out,
        Err(err) => {
            log::error!("fingerprint check: no way to answer: {err}");
            return 1;
        }
    };
    std::thread::spawn(exit_with_the_shell);
    let result =
        crate::lock::authenticate_fingerprint(&crate::fingerprint::current_user(), |text| {
            say(&out, &Line::Note(text.to_string()));
        });
    let verified = result.is_ok();
    say(
        &out,
        &match result {
            Ok(()) => Line::Verified,
            Err(AuthError::Rejected) => Line::Rejected,
            Err(AuthError::Systemic(text)) => Line::Failed(text),
        },
    );
    i32::from(!verified)
}

fn say(mut out: &File, line: &Line) {
    let mut text = serde_json::to_string(line).expect("a line is plain text");
    text.push('\n');
    // the shell may be gone; then there is nobody to tell
    let _ = out.write_all(text.as_bytes());
}

/// Keep the answers to ourselves: a PAM module that prints to stdout
/// must not be read as one, so stdout becomes stderr for everything
/// else.
fn take_stdout() -> std::io::Result<File> {
    // SAFETY: plain calls on the standard handles. The new one is ours
    // alone, so OwnedFd may own it.
    unsafe {
        let ours = libc::fcntl(libc::STDOUT_FILENO, libc::F_DUPFD_CLOEXEC, 3);
        if ours < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let ours = OwnedFd::from_raw_fd(ours);
        if libc::dup2(libc::STDERR_FILENO, libc::STDOUT_FILENO) < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(File::from(ours))
    }
}

/// Exit as soon as the shell lets go of our stdin, or at the limit. PAM
/// cannot be interrupted, so this ends the whole process.
fn exit_with_the_shell() {
    let mut stdin = libc::pollfd {
        fd: std::io::stdin().as_raw_fd(),
        // only the other end closing, which poll always reports
        events: 0,
        revents: 0,
    };
    loop {
        // SAFETY: one valid pollfd, for the length of the call
        let ready = unsafe { libc::poll(&mut stdin, 1, LIMIT_MS) };
        let interrupted =
            ready < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted;
        if !interrupted {
            // SAFETY: ends the process without running exit handlers
            // under the thread that is still inside PAM
            unsafe { libc::_exit(1) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn stand_in(script: &str) -> (Check, Stop) {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        start_command(command).unwrap()
    }

    fn verdict(script: &str) -> Result<(), AuthError> {
        let (check, _stop) = stand_in(script);
        check.wait(|_| ())
    }

    #[test]
    fn only_a_clear_yes_verifies() {
        assert!(verdict(r#"echo '"Verified"'"#).is_ok());
        for no in [
            // exit 0 without a word, as an unrelated program would
            "true",
            "echo kuma-shell 0.16.1",
            "echo Verified",
            // the verdict must be last, and the exit clean
            r#"echo '"Verified"'; exit 1"#,
            r#"echo '"Verified"'; kill -9 $$"#,
            r#"echo '"Verified"'; echo '{"Note":"more"}'"#,
            r#"echo '"Verified"'; echo '"Rejected"'"#,
            // PAM's words are never a verdict
            r#"echo '{"Note":"Verified"}'"#,
        ] {
            assert!(verdict(no).is_err(), "{no}");
        }
        assert!(matches!(
            verdict(r#"echo '"Rejected"'; exit 1"#),
            Err(AuthError::Rejected)
        ));
        assert!(matches!(
            verdict(r#"echo '{"Failed":"no service"}'; exit 1"#),
            Err(AuthError::Systemic(text)) if text == "no service"
        ));
    }

    #[test]
    fn notes_arrive_in_order() {
        let (check, _stop) = stand_in(
            r#"echo '{"Note":"Place your finger"}'; echo '{"Note":"Again"}'; echo '"Verified"'"#,
        );
        let mut notes = Vec::new();
        assert!(check.wait(|text| notes.push(text)).is_ok());
        assert_eq!(notes, ["Place your finger", "Again"]);
    }

    #[test]
    fn letting_go_ends_the_check() {
        // waits on stdin, as the helper does
        let (check, stop) = stand_in("read _; exit 1");
        let started = Instant::now();
        let waiting = std::thread::spawn(move || check.wait(|_| ()));
        drop(stop);
        assert!(waiting.join().unwrap().is_err());
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}
