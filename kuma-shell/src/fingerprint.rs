//! Fingerprint auth support: what the lock screen needs to know before
//! it starts a PAM conversation that might wait for a finger.
//!
//! Two facts about pam_fprintd shape everything here, both established
//! against this machine's hardware (Goodix MOC, 2026-11-23):
//!
//! 1. Its status messages ("Place your finger on the fingerprint
//!    reader", "Swipe your finger again", "Verification timed out")
//!    arrive as ECHO_OFF *prompts*, not TEXT_INFO, and the module
//!    ignores whatever the conversation answers. A conversation that
//!    only answers prompts with a password would feed the password to
//!    a prompt nobody reads, and a conversation that refuses extra
//!    prompts would break the exchange outright. Finger-shaped prompts
//!    get an empty answer and their text relayed to the UI.
//!
//! 2. An untouched verify runs ~30 s to the daemon's "Verification
//!    timed out" before the stack falls through (measured: `su` with
//!    stdin at EOF ended at 34.5 s, the fingerprint phase timing out
//!    before pam_unix asked). `fprintd-verify` itself never cancels.
//!    So the fingerprint attempt is bounded, but slow to fail, and a
//!    typed password sent through a fprintd-first stack (system-auth,
//!    which kuma-lock includes) eats that wait before pam_unix runs.
//!    The lock screen's password attempt therefore prefers the
//!    authselect password-only stack, and its fingerprint attempt rides
//!    `kuma-lock-touch`, or authselect's `fingerprint-auth` without it:
//!    two services, two conversations, the same split GDM makes.
//!    `fingerprint-auth` uses the reader only with authselect's
//!    `with-fingerprint` on. Without it, it fails at once.

/// How long a helper or greetd exchange may wait. It must outlast the
/// reader (30 s by default) and the stack's own delays, or a typed
/// password behind the reader is never sent.
pub const EXCHANGE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(90);

/// Whether a PAM prompt (or helper line, or greetd auth message) is
/// pam_fprintd talking about the finger rather than asking for a
/// secret. The module ignores the answer either way; the caller shows
/// the text and answers empty so no password rides into it.
///
/// It only knows English. pam_fprintd translates its prompts if its host
/// process sets a locale, which none of ours does. A prompt it does not
/// know must never make a caller keep retrying.
pub fn finger_prompt(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("finger") || lower.contains("timed out")
}

/// Whether the reader is only waiting for a first touch. The surfaces
/// have their own words for that.
pub fn waiting(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.starts_with("place your") && !lower.contains("again")
}

/// The user the availability probe asks about: the process owner
/// (`USER`, else `LOGNAME`). Empty when neither is set, which callers
/// treat as fingerprint-unavailable.
pub fn current_user() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .unwrap_or_default()
}

/// Whether there is a reader, whoever's prints it knows. For the greeter:
/// fprintd lists another user's prints only for an administrator, so it
/// can never ask about the user signing in. PAM finds that out.
pub fn reader_present() -> bool {
    default_reader().is_some()
}

/// The system bus, and the reader on it.
fn default_reader() -> Option<(zbus::blocking::Connection, zbus::zvariant::OwnedObjectPath)> {
    // the name, paths, and interfaces are all spelled with a capital F
    // on this fprintd (1.94.5, Fedora 45): the Manager object sits at
    // /net/reactivated/Fprint/Manager, not the service root. A wrong
    // spelling reads as "unavailable" by design, so each reason logs
    // at info: a silent false here is a fingerprint reader that never
    // listens, which took a pkexec test to notice.
    let conn = match zbus::blocking::Connection::system() {
        Ok(conn) => conn,
        Err(err) => {
            log::info!("fingerprint: no system bus: {err}");
            return None;
        }
    };
    let manager = match zbus::blocking::Proxy::new(
        &conn,
        "net.reactivated.Fprint",
        "/net/reactivated/Fprint/Manager",
        "net.reactivated.Fprint.Manager",
    ) {
        Ok(manager) => manager,
        Err(err) => {
            log::info!("fingerprint: no manager proxy: {err}");
            return None;
        }
    };
    // no reader: the call errors, and so does the whole feature
    match manager.call::<_, _, zbus::zvariant::OwnedObjectPath>(
        "GetDefaultDevice",
        &(),
    ) {
        Ok(device) => Some((conn.clone(), device)),
        Err(err) => {
            log::info!("fingerprint: no default reader: {err}");
            None
        }
    }
}

/// Whether fingerprint auth can work for the user right now: a reader
/// exists on the system bus and at least one finger is enrolled for
/// them. One D-Bus round-trip pair, meant to run off the UI thread at
/// lock time; a missing daemon, an absent reader, and zero prints all
/// read as unavailable, which keeps the lock screen's behavior
/// unchanged for everyone else.
pub fn available(user: &str) -> bool {
    let Some((conn, device)) = default_reader() else {
        return false;
    };
    let device = match zbus::blocking::Proxy::new(
        &conn,
        "net.reactivated.Fprint",
        device,
        "net.reactivated.Fprint.Device",
    ) {
        Ok(device) => device,
        Err(err) => {
            log::info!("fingerprint: no device proxy: {err}");
            return false;
        }
    };
    // no prints enrolled: an empty list answers cleanly on 1.94, but
    // some builds error instead; both read as unavailable
    match device.call::<_, _, Vec<String>>("ListEnrolledFingers", &(user,)) {
        Ok(fingers) if !fingers.is_empty() => true,
        Ok(_) => {
            log::info!("fingerprint: the reader has no prints for {user}");
            false
        }
        Err(err) => {
            log::info!("fingerprint: cannot list {user}'s prints: {err}");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{finger_prompt, waiting};

    #[test]
    fn only_the_first_prompt_means_waiting() {
        assert!(waiting("Place your finger on the fingerprint reader"));
        assert!(!waiting("Place your finger on the reader again"));
        assert!(!waiting("Verification timed out"));
        assert!(!waiting("Password: "));
    }

    #[test]
    fn finger_prompts_are_classified_and_secrets_are_not() {
        // the strings in this machine's pam_fprintd.so, plus the retry
        // and timeout shapes the module sends mid-verify
        assert!(finger_prompt(
            "Place your finger on the fingerprint reader"
        ));
        assert!(finger_prompt("Place your finger on the reader again"));
        assert!(finger_prompt("Swipe your finger again"));
        assert!(finger_prompt("Verification timed out"));
        // real secret prompts: never classified, whatever they say
        assert!(!finger_prompt("Password: "));
        assert!(!finger_prompt("martin's password"));
        // and the empty-password danger case: a prompt that *mentions*
        // a password stays a secret prompt
        assert!(!finger_prompt("Enter your password to unlock"));
    }
}
