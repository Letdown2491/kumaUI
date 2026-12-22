use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::ffi::OsStringExt as _;
use std::path::PathBuf;

use gpui::App;
use gpui_platform::application;

mod browser;
mod epub;
mod icons;
mod input;
mod snapshots;
mod theme;
mod udisks;
mod video;
mod videopane;
mod viewer;

use browser::Browser;
use viewer::Hosts;

/// The version line `--version` prints and the boot log carries: the
/// crate version plus the commit build.sh stamped in (unstamped builds
/// read unknown), so a running instance pins to an exact build. The
/// format lives in the platform crate; the version stays a call-site
/// argument because it is this crate's.
pub(crate) fn version_line() -> String {
    kuma_platform::version::line("kuma-files", env!("CARGO_PKG_VERSION"))
}

/// The sidebar's short tag: the version alone, the name is already
/// in the title bar.
pub(crate) fn version_tag() -> String {
    kuma_platform::version::tag(env!("CARGO_PKG_VERSION"))
}

fn main() {
    if !kuma_platform::app::start("kuma-files", env!("CARGO_PKG_VERSION")) {
        return;
    }
    log::info!("koguma {}", version_line());
    kuma_platform::app::require_session("kuma-files");

    // an explicit CLI arg: a dir lists it, a file opens it in the
    // viewer. Nothing passed means "reopen where I was last time"
    // (falls back to home). %u hands over either a plain path or a
    // file:// URI, so both convert to a real path here, before the
    // socket handoff: activation lines carry paths and the pump
    // never parses URIs.
    let mut dir = std::env::args()
        .nth(1)
        .map(|arg| from_here(arg_to_path(&arg)));
    let file = dir.take_if(|path| path.is_file());

    // second launch while one is already up: hand the request over
    // and exit before any GPU work happens. The request line is the
    // dir or file to open, bare for "bring me forward".
    let request = dir
        .clone()
        .or(file.clone())
        .map(|path| path.into_os_string().into_vec())
        .unwrap_or_default();
    let listener = kuma_platform::activation::become_single_instance("kuma-files", &request);

    application()
        .with_assets(icons::Assets)
        .run(move |cx: &mut App| {
            cx.set_global(Hosts::default());
            match file.clone() {
                // the standalone open surface: no manager behind it
                Some(path) => {
                    log::info!("koguma viewer open, {}", path.display());
                    viewer::open_or_focus(path, cx);
                }
                None => {
                    let Some(handle) = kuma_platform::app::main_window(
                        cx,
                        "kuma-files",
                        "Koguma",
                        960.,
                        640.,
                        move |window, cx| {
                            log::info!(
                                "koguma window open, {}",
                                dir.as_ref().map_or_else(
                                    || "restoring saved session".to_string(),
                                    |d| format!("listing {}", d.display()),
                                )
                            );
                            Browser::new(dir.clone(), window, cx)
                        },
                    ) else {
                        return;
                    };
                    cx.global_mut::<Hosts>().browser = Some(handle);
                }
            }
            cx.activate(true);

            if let Some(listener) = listener {
                // a file lands in the viewer, a dir opens in a new
                // tab of the manager, a bare poke brings it forward
                kuma_platform::activation::pump(listener, cx, |request, cx| {
                    let path =
                        (!request.is_empty()).then(|| PathBuf::from(OsStr::from_bytes(request)));
                    match path {
                        Some(path) if path.is_file() => viewer::open_or_focus(path, cx),
                        Some(dir) => {
                            if let Some(handle) = viewer::ensure_browser(cx) {
                                let _ = handle.update(cx, |browser, window, cx| {
                                    browser.open_dir_in_new_tab(dir, cx);
                                    window.activate_window();
                                });
                            }
                        }
                        None => {
                            if let Some(handle) = viewer::ensure_browser(cx) {
                                let _ = handle.update(cx, |_, window, _| window.activate_window());
                            }
                        }
                    }
                });
            }
        });
}

/// The argv contract: `%u` hands over a plain path or a `file://`
/// URI (the x-scheme-handler/file claim invites the URI form), so
/// both convert to a real path here. A file URI with an empty or
/// localhost host percent-decodes into a path; anything else rides
/// as-is into the dir branch, where a bad path fails with an honest
/// status, exactly like a nonexistent directory argument.
/// A relative path made absolute against where Koguma was started: a
/// running Koguma that takes the hand-over has its own working folder,
/// so `kuma-files .` must say which folder it means. Anything that
/// isn't a plain relative path (an absolute one, a URI Koguma can't
/// open) is left as it is.
fn from_here(path: PathBuf) -> PathBuf {
    if path.as_os_str().is_empty() || path.is_absolute() || path.to_string_lossy().contains("://") {
        return path;
    }
    std::path::absolute(&path).unwrap_or(path)
}

fn arg_to_path(arg: &str) -> PathBuf {
    let Some(rest) = arg.strip_prefix("file://") else {
        return PathBuf::from(arg);
    };
    // a file URI is host/path: only the local forms name a path
    let Some((host, path)) = rest.split_once('/') else {
        return PathBuf::from(arg);
    };
    if !host.is_empty() && host != "localhost" {
        return PathBuf::from(arg);
    }
    // split_once consumed the path's own leading slash: put it back
    let mut decoded = kuma_platform::files::percent_decode_bytes(path, false);
    decoded.insert(0, b'/');
    PathBuf::from(OsStr::from_bytes(&decoded))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_line_names_the_binary() {
        let line = version_line();
        assert!(line.starts_with("kuma-files "));
        assert!(line.contains("(g"));
    }

    #[test]
    fn version_tag_is_short() {
        let tag = version_tag();
        assert!(tag.starts_with('v'));
        assert!(!tag.contains("kuma-files"));
        assert!(tag.contains("(g"));
    }

    #[test]
    fn the_changelog_names_this_version() {
        // bumping Cargo.toml without writing the changelog fails here;
        // the parser lives in the platform crate
        let md = include_str!("../../CHANGELOG.md");
        assert_eq!(
            kuma_platform::version::changelog_version(md, "kuma-files").as_deref(),
            Some(env!("CARGO_PKG_VERSION"))
        );
    }

    #[test]
    fn arg_to_path_passes_plain_paths_through() {
        assert_eq!(arg_to_path("/tmp/a.png"), PathBuf::from("/tmp/a.png"));
        assert_eq!(arg_to_path("relative/dir"), PathBuf::from("relative/dir"));
        assert_eq!(arg_to_path(""), PathBuf::from(""));
    }

    #[test]
    fn a_relative_folder_means_the_one_koguma_was_started_in() {
        let here = std::env::current_dir().unwrap();
        assert_eq!(from_here(PathBuf::from(".")), here.join("."));
        assert_eq!(from_here(PathBuf::from("sub/dir")), here.join("sub/dir"));
        assert_eq!(from_here(PathBuf::from("/tmp")), PathBuf::from("/tmp"));
        assert_eq!(from_here(PathBuf::from("")), PathBuf::from(""));
        assert_eq!(
            from_here(PathBuf::from("file://nas/x")),
            PathBuf::from("file://nas/x")
        );
    }

    #[test]
    fn arg_to_path_decodes_local_file_uris() {
        // the gio form: empty host
        assert_eq!(
            arg_to_path("file:///home/m/My%20File.png"),
            PathBuf::from("/home/m/My File.png")
        );
        // the RFC form: localhost
        assert_eq!(
            arg_to_path("file://localhost/home/m/x.jpg"),
            PathBuf::from("/home/m/x.jpg")
        );
        // escaped multibyte UTF-8 survives the byte-level decode
        assert_eq!(
            arg_to_path("file:///home/m/caf%C3%A9.png"),
            PathBuf::from("/home/m/café.png")
        );
        // a lone % is not an escape: it rides
        assert_eq!(
            arg_to_path("file:///tmp/100%.png"),
            PathBuf::from("/tmp/100%.png")
        );
        // a truncated escape rides too
        assert_eq!(
            arg_to_path("file:///tmp/x%2.png"),
            PathBuf::from("/tmp/x%2.png")
        );
    }

    #[test]
    fn arg_to_path_leaves_foreign_hosts_and_schemes_alone() {
        // not a local file: rides as-is, the dir branch reports it
        assert_eq!(
            arg_to_path("file://nas/share/x.png"),
            PathBuf::from("file://nas/share/x.png")
        );
        assert_eq!(
            arg_to_path("https://example.com/x.png"),
            PathBuf::from("https://example.com/x.png")
        );
        // a host with no path at all
        assert_eq!(
            arg_to_path("file://localhost"),
            PathBuf::from("file://localhost")
        );
    }
}
