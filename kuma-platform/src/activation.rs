//! The single-instance activation socket: the first instance listens
//! here, later ones hand their request over and exit, so two copies
//! never fight over one job. The socket is keyed by app id, the
//! request is one line of the app's own choosing (Koguma carries a
//! path, a bare line is its "bring the window forward" poke), and the
//! stale-socket recovery is the crashed-instance case: a connect
//! refused removes the file and rebinds, under a lock so two launches
//! at once can't both do it.

use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;

/// The activation socket's path, keyed by app id, in the session's
/// runtime dir. There is no fallback: a socket in /tmp could be bound
/// first by another account, which would then be handed this app's
/// requests, so without a runtime dir there is no single instance.
fn socket_path_in(runtime: Option<PathBuf>, app_id: &str) -> Option<PathBuf> {
    Some(runtime?.join(format!("{app_id}.sock")))
}

pub fn socket_path(app_id: &str) -> Option<PathBuf> {
    socket_path_in(crate::xdg::runtime_dir(), app_id)
}

/// Either we own the single-instance socket or another instance
/// already does. In the handed-over case this process exits after
/// sending the request. A lock file beside the socket makes the
/// check-remove-bind one step: two launches a moment apart could
/// otherwise both find no listener, and the second would unlink the
/// first's live socket. Only a refused connect (a crashed instance's
/// leftover) removes the file.
fn become_single_instance_in(
    app_id: &str,
    request: &[u8],
    runtime: Option<PathBuf>,
) -> Option<std::os::unix::net::UnixListener> {
    use std::os::fd::AsRawFd as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let Some(path) = socket_path_in(runtime, app_id) else {
        log::warn!("single instance: no XDG_RUNTIME_DIR, so {app_id} runs on its own");
        return None;
    };
    let lock_path = path.with_extension("lock");
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(&lock_path);
    match &lock {
        // held until this function returns, when the listener is bound
        Ok(file) => {
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
                log::warn!("single instance lock: {}", std::io::Error::last_os_error());
            }
        }
        Err(err) => log::warn!("single instance lock {}: {err}", lock_path.display()),
    }

    match std::os::unix::net::UnixStream::connect(&path) {
        Ok(mut stream) => {
            // someone else's session: send the request over and leave
            let sent = stream
                .write_all(request)
                .and_then(|()| stream.write_all(b"\n"));
            match sent {
                Ok(()) => std::process::exit(0),
                Err(err) => {
                    eprintln!("{app_id}: the running instance didn't take the request: {err}");
                    std::process::exit(1);
                }
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::ConnectionRefused => {
            // a crashed instance's socket: nothing listens, so it goes
            let _ = std::fs::remove_file(&path);
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            // can't tell whether one runs: run without the socket rather
            // than take one that may be live
            log::error!("single instance connect {}: {err}", path.display());
            return None;
        }
    }
    match std::os::unix::net::UnixListener::bind(&path) {
        Ok(listener) => {
            // owner-only, enforced rather than assumed: in the runtime
            // dir the 0700 parent already covers it, and in the /tmp
            // fallback the umask's default (world-connectable) would
            // hand single-instance control to any local account
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
            log::info!("single instance: listening on {}", path.display());
            Some(listener)
        }
        Err(err) => {
            // cannot listen and cannot hand over: run anyway, the
            // worst case is two instances
            log::error!("single instance bind {}: {err}", path.display());
            None
        }
    }
}

/// The app-facing single-instance gate: the app id keys the socket,
/// the request is what a second instance hands the first. Bytes, so a
/// path that isn't UTF-8 or that starts or ends with spaces arrives as
/// it was.
pub fn become_single_instance(
    app_id: &str,
    request: &[u8],
) -> Option<std::os::unix::net::UnixListener> {
    become_single_instance_in(app_id, request, crate::xdg::runtime_dir())
}

/// Accept loop on a plain thread (blocking is fine there), forwarded
/// through an async channel so the UI thread only wakes per
/// activation. Each activation is one line's text, trimmed: the app
/// decides what it means. One small message per connection: a client
/// that connects and never writes would otherwise stall every later
/// activation, and an unbounded read would let it balloon the pump's
/// memory.
pub fn pump<F>(listener: std::os::unix::net::UnixListener, cx: &mut gpui::App, on_activation: F)
where
    F: FnMut(&[u8], &mut gpui::App) + 'static,
{
    use futures::StreamExt as _;

    let (tx, mut rx) = futures::channel::mpsc::unbounded::<Vec<u8>>();
    std::thread::Builder::new()
        .name("activation-pump".into())
        .spawn(move || {
            for stream in listener.incoming() {
                let mut stream = match stream {
                    Ok(stream) => stream,
                    Err(err) => {
                        // returning would close the listener, and the next
                        // launch would take its place as a second instance
                        log::warn!("activation accept: {err}");
                        std::thread::sleep(std::time::Duration::from_millis(100));
                        continue;
                    }
                };
                use std::io::Read as _;
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(500)));
                let mut request = Vec::new();
                if (&mut stream).take(4096).read_to_end(&mut request).is_err() {
                    continue;
                }
                if request.last() == Some(&b'\n') {
                    request.pop();
                }
                if tx.unbounded_send(request).is_err() {
                    return;
                }
            }
        })
        .expect("spawn activation pump");

    let mut on_activation = on_activation;
    cx.spawn(async move |cx| {
        while let Some(text) = rx.next().await {
            cx.update(|cx| on_activation(&text, cx));
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_socket_lives_in_the_runtime_dir_and_nowhere_else() {
        let named = socket_path_in(Some("/run/user/1000".into()), "kuma-test");
        assert_eq!(named, Some(PathBuf::from("/run/user/1000/kuma-test.sock")));
        assert_eq!(socket_path_in(None, "kuma-test"), None);
        assert!(become_single_instance_in("kuma-test-none", b"", None).is_none());
    }

    #[test]
    fn a_stale_socket_is_removed_and_rebound() {
        let runtime = std::env::temp_dir();
        let app_id = "kuma-test-stale";
        let path = socket_path_in(Some(runtime.clone()), app_id).unwrap();
        let _ = std::fs::remove_file(&path);

        // a listener that existed and died leaves the file behind: a
        // crashed instance's signature
        drop(std::os::unix::net::UnixListener::bind(&path).expect("stale bind"));

        let listener =
            become_single_instance_in(app_id, b"", Some(runtime)).expect("stale socket recovers");
        assert!(listener.local_addr().is_ok());
        // the rebound socket is live: a second bind cannot take it
        assert!(std::os::unix::net::UnixListener::bind(&path).is_err());
        let _ = std::fs::remove_file(&path);
    }
}
