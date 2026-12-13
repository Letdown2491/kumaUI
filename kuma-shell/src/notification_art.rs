//! What a notification shows beside its text: its app's icon, and a
//! picture if it came with one. Clients mix the two up, so this sorts
//! out which is which.
//!
//! Pictures stay out of the image registry: a client can reuse a file's
//! name, and a cached copy would be the wrong picture.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use zbus::zvariant::{OwnedValue, Str};

use crate::imaging::{self, IconImage};
use crate::launcher::AppEntry;
use crate::{dock, media_art};

/// The painted sizes. Both decode at twice this for hidpi screens.
pub const ICON_SIZE: f32 = 36.;
pub const PICTURE_SIZE: f32 = 40.;

/// How often an unknown sender may have the installed apps read again:
/// it may be new, or a script that will never be one.
const RESCAN_EVERY: Duration = Duration::from_secs(60);

/// What the client sent.
pub struct Sent {
    app_name: String,
    app_icon: String,
    /// the `desktop-entry` hint: the app's desktop ID
    entry: String,
    /// the `image-path` hint
    image: String,
}

impl Sent {
    pub fn new(app_name: &str, app_icon: &str, hints: &HashMap<String, OwnedValue>) -> Self {
        let hint = |keys: &[&str]| {
            keys.iter()
                .find_map(|key| hints.get(*key))
                .and_then(|value| <&Str>::try_from(value).ok())
                .map(|text| text.as_str().to_string())
                .unwrap_or_default()
        };
        let entry = hint(&["desktop-entry"]);
        Self {
            app_name: app_name.to_string(),
            app_icon: app_icon.to_string(),
            entry: entry.strip_suffix(".desktop").unwrap_or(&entry).to_string(),
            // both spellings clients use
            image: hint(&["image-path", "image_path"]),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Source {
    /// a name in the icon theme
    Name(String),
    File(PathBuf),
}

impl Source {
    fn parse(text: &str) -> Option<Self> {
        if text.is_empty() {
            None
        } else if text.starts_with('/') {
            Some(Source::File(text.into()))
        } else if text.contains("://") {
            media_art::file_path(text).map(Source::File)
        } else {
            Some(Source::Name(text.to_string()))
        }
    }

    /// Whether this is a picture: a file that nothing installed.
    fn is_picture(&self) -> bool {
        match self {
            Source::Name(_) => false,
            Source::File(path) => {
                let system = ["/usr", "/opt", "/app", "/var/lib/flatpak", "/nix"];
                !system.iter().any(|dir| path.starts_with(dir))
                    && !imaging::icon_roots()
                        .iter()
                        .any(|root| path.starts_with(root))
            }
        }
    }

    fn load(&self, size: u32) -> Option<IconImage> {
        match self {
            Source::Name(name) => imaging::resolve(name, size).map(|icon| icon.clone_shared()),
            Source::File(path) if !media_art::is_readable(path) => None,
            Source::File(path) if !self.is_picture() => {
                imaging::resolve(&path.to_string_lossy(), size).map(|icon| icon.clone_shared())
            }
            Source::File(path) if path.extension().is_some_and(|ext| ext == "svg") => {
                imaging::decode_icon_sized(path, size)
            }
            Source::File(path) => {
                media_art::load_file(path, size).map(|image| IconImage::Raster(image.into()))
            }
        }
    }
}

#[derive(Debug, Default, PartialEq)]
struct Art {
    /// best first: the first one that loads is used
    icons: Vec<Source>,
    picture: Option<Source>,
}

/// The app the client says it is. An empty name would match every entry
/// without a window class.
fn find<'a>(apps: &'a [AppEntry], id: &str) -> Option<&'a AppEntry> {
    (!id.is_empty())
        .then(|| dock::match_app(apps, id))
        .flatten()
}

fn sort_out(sent: &Sent, apps: &[AppEntry]) -> Art {
    let by_entry = find(apps, &sent.entry);
    let by_name = find(apps, &sent.app_name);
    let known = by_entry.is_some() || by_name.is_some();
    let own = |app: Option<&AppEntry>| app.and_then(|app| Source::parse(&app.icon));
    let icon = Source::parse(&sent.app_icon);
    let image = Source::parse(&sent.image);

    // a known app's own icon can be found, so a picture in its place
    // really is one. A script's is the only icon there is
    let (icon, icon_picture) = match icon {
        Some(icon) if known && icon.is_picture() => (None, Some(icon)),
        icon => (icon, None),
    };
    let (image_icon, picture) = match image {
        Some(image) if image.is_picture() => (None, Some(image)),
        image => (image, None),
    };
    let picture = picture
        .or(icon_picture)
        .filter(|picture| icon.as_ref() != Some(picture));
    let icons = [
        // it names the app itself. The icon it sent may be for a status
        own(by_entry),
        icon,
        own(by_name),
        image_icon,
        Source::parse(&sent.entry),
    ];
    Art {
        icons: icons.into_iter().flatten().collect(),
        picture,
    }
}

/// The installed apps, as far as matching one needs.
struct Apps {
    list: Vec<AppEntry>,
    scanned: Option<Instant>,
}

static APPS: Mutex<Apps> = Mutex::new(Apps {
    list: Vec::new(),
    scanned: None,
});

impl Apps {
    fn refresh(&mut self, sent: &Sent, now: Instant, scan: impl Fn() -> Vec<AppEntry>) {
        let due = match self.scanned {
            None => true,
            Some(at) => {
                now.duration_since(at) >= RESCAN_EVERY
                    && find(&self.list, &sent.entry).is_none()
                    && find(&self.list, &sent.app_name).is_none()
            }
        };
        if due {
            self.list = scan();
            self.scanned = Some(now);
        }
    }
}

fn scan() -> Vec<AppEntry> {
    crate::launcher::load_apps_by_id()
        .into_iter()
        .map(|app| AppEntry {
            id: app.id,
            wm_class: app.wm_class,
            name: app.name,
            icon: app.icon,
            ..Default::default()
        })
        .collect()
}

/// The icon and the picture. Blocking: it reads the installed apps and
/// decodes images.
pub fn load(sent: &Sent) -> (Option<IconImage>, Option<IconImage>) {
    let art = {
        let mut apps = APPS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        apps.refresh(sent, Instant::now(), scan);
        sort_out(sent, &apps.list)
    };
    let icon = art
        .icons
        .iter()
        .find_map(|icon| icon.load(ICON_SIZE as u32 * 2));
    let picture = art
        .picture
        .and_then(|picture| picture.load(PICTURE_SIZE as u32 * 2));
    (icon, picture)
}

/// An app's icon, for the shell's own notifications about it. Blocking.
pub fn app_icon(app: &str) -> Option<IconImage> {
    load(&Sent::new(app, app, &HashMap::new())).0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apps() -> Vec<AppEntry> {
        [
            ("org.example.Chat", "Chat", "chat-icon"),
            ("mail", "Mail", "/opt/mail/mail.png"),
        ]
        .map(|(id, name, icon)| AppEntry {
            id: id.into(),
            name: name.into(),
            icon: icon.into(),
            ..Default::default()
        })
        .to_vec()
    }

    fn sent(app_name: &str, app_icon: &str, hints: &[(&str, &str)]) -> Sent {
        let hints = hints
            .iter()
            .map(|(key, value)| {
                (
                    key.to_string(),
                    OwnedValue::from(Str::from(value.to_string())),
                )
            })
            .collect();
        Sent::new(app_name, app_icon, &hints)
    }

    fn name(name: &str) -> Source {
        Source::Name(name.into())
    }

    fn file(path: &str) -> Source {
        Source::File(path.into())
    }

    #[test]
    fn the_senders_own_icon_comes_first() {
        let art = sort_out(
            &sent(
                "whatever",
                "new-message",
                &[("desktop-entry", "org.example.Chat.desktop")],
            ),
            &apps(),
        );
        assert_eq!(art.icons[..2], [name("chat-icon"), name("new-message")]);
        // without the hint: what it sent, then the app with its name
        let art = sort_out(&sent("chat", "new-message", &[]), &apps());
        assert_eq!(art.icons, [name("new-message"), name("chat-icon")]);
        let art = sort_out(&sent("Mail", "", &[]), &apps());
        assert_eq!(art.icons, [file("/opt/mail/mail.png")]);
        // an app that is not listed may still have an icon in the theme
        let art = sort_out(&sent("x", "", &[("desktop-entry", "hidden.app")]), &apps());
        assert_eq!(art.icons, [name("hidden.app")]);
        // nothing to go on, so the bell. No name is not a match
        assert_eq!(sort_out(&sent("", "", &[]), &apps()), Art::default());
        assert_eq!(
            sort_out(&sent("backup-script", "", &[]), &apps()),
            Art::default()
        );
    }

    #[test]
    fn a_known_apps_picture_never_replaces_its_icon() {
        for (icon, hints) in [
            ("/tmp/alex.png", vec![]),
            ("", vec![("image-path", "/tmp/alex.png")]),
            ("", vec![("image_path", "file:///tmp/alex.png")]),
            ("/tmp/alex.png", vec![("image-path", "/tmp/alex.png")]),
        ] {
            let art = sort_out(&sent("Chat", icon, &hints), &apps());
            assert_eq!(art.icons, [name("chat-icon")], "{icon} {hints:?}");
            assert_eq!(art.picture, Some(file("/tmp/alex.png")), "{icon} {hints:?}");
        }
    }

    #[test]
    fn a_scripts_image_is_its_icon_and_is_shown_once() {
        let same = [("image-path", "/tmp/done.png")];
        for hints in [&same[..], &[]] {
            let art = sort_out(&sent("backup-script", "/tmp/done.png", hints), &apps());
            assert_eq!(
                art,
                Art {
                    icons: vec![file("/tmp/done.png")],
                    picture: None
                }
            );
        }
    }

    #[test]
    fn installed_files_and_theme_names_are_icons() {
        let installed = "/usr/share/chat/logo.png";
        let art = sort_out(
            &sent("Chat", installed, &[("image-path", installed)]),
            &apps(),
        );
        assert_eq!(art.picture, None);
        assert_eq!(art.icons[0], file(installed));
        let art = sort_out(&sent("x", "", &[("image-path", "dialog-warning")]), &apps());
        assert_eq!(
            art,
            Art {
                icons: vec![name("dialog-warning")],
                picture: None
            }
        );
    }

    #[test]
    fn nothing_is_fetched_from_the_web() {
        let web = "https://example.com/a.png";
        let art = sort_out(&sent("Chat", web, &[("image-path", web)]), &apps());
        assert_eq!(
            art,
            Art {
                icons: vec![name("chat-icon")],
                picture: None
            }
        );
    }

    #[test]
    fn only_regular_files_are_read() {
        for path in ["/dev/zero", "/dev/zero.svg", "/tmp", "/nonexistent.png"] {
            assert!(file(path).load(80).is_none(), "{path}");
        }
    }

    #[test]
    fn a_reused_file_name_shows_the_new_picture() {
        let path =
            |ext: &str| std::env::temp_dir().join(format!("kuma-art-{}.{ext}", std::process::id()));
        let pixels = |path: &PathBuf| match Source::File(path.clone()).load(80) {
            Some(IconImage::Raster(image)) => image.as_bytes(0).unwrap().to_vec(),
            _ => panic!("not a picture"),
        };
        let png = path("png");
        let draw = |red: u8| {
            image::RgbaImage::from_pixel(10, 10, image::Rgba([red, 0, 0, 255]))
                .save(&png)
                .unwrap();
            pixels(&png)
        };
        assert_ne!(draw(0), draw(255));
        std::fs::remove_file(&png).unwrap();

        let svg = path("svg");
        let draw = |color: &str| {
            let text = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10" fill="{color}"/></svg>"#
            );
            std::fs::write(&svg, text).unwrap();
            pixels(&svg)
        };
        assert_ne!(draw("black"), draw("red"));
        std::fs::remove_file(&svg).unwrap();
    }

    #[test]
    fn unknown_senders_rescan_at_most_once_a_minute() {
        let scans = std::cell::Cell::new(0);
        let scan = || {
            scans.set(scans.get() + 1);
            apps()
        };
        let mut known = Apps {
            list: Vec::new(),
            scanned: None,
        };
        let start = Instant::now();
        let (script, chat) = (sent("script", "", &[]), sent("Chat", "", &[]));
        known.refresh(&script, start, scan);
        known.refresh(&script, start + Duration::from_secs(59), scan);
        assert_eq!(scans.get(), 1);
        known.refresh(&chat, start + Duration::from_secs(600), scan);
        assert_eq!(scans.get(), 1, "a known one never does");
        known.refresh(&script, start + Duration::from_secs(600), scan);
        assert_eq!(scans.get(), 2);
    }
}
