//! The icons a workspace can wear on the bar (#165): a short list
//! chosen for what people keep on a workspace, from Lucide (see
//! `icons/workspace/LICENSES`). A workspace keeps its icon by its name
//! in the shell's settings, since niri has no place for one.

/// One icon of the set.
#[derive(Debug, PartialEq)]
pub struct WorkspaceIcon {
    /// What the settings keep: never renamed, as saved files hold it.
    pub key: &'static str,
    /// Its name on hover, and the name an unnamed workspace gets.
    pub label: &'static str,
    /// The asset path.
    pub path: &'static str,
    bytes: &'static [u8],
}

macro_rules! icon {
    ($key:literal, $label:literal) => {
        WorkspaceIcon {
            key: $key,
            label: $label,
            path: concat!("icons/workspace/", $key, ".svg"),
            bytes: include_bytes!(concat!("../icons/workspace/", $key, ".svg")),
        }
    };
}

/// The set, in the order the picker shows it.
pub const ICONS: &[WorkspaceIcon] = &[
    icon!("code", "Code"),
    icon!("terminal", "Terminal"),
    icon!("web", "Web"),
    icon!("mail", "Mail"),
    icon!("chat", "Chat"),
    icon!("music", "Music"),
    icon!("video", "Video"),
    icon!("games", "Games"),
    icon!("photos", "Photos"),
    icon!("camera", "Camera"),
    icon!("design", "Design"),
    icon!("writing", "Writing"),
    icon!("reading", "Reading"),
    icon!("files", "Files"),
    icon!("work", "Work"),
    icon!("home", "Home"),
    icon!("school", "School"),
    icon!("shopping", "Shopping"),
    icon!("finance", "Finance"),
    icon!("audio", "Audio"),
    icon!("servers", "Servers"),
    icon!("lab", "Lab"),
    icon!("favorite", "Favorite"),
];

/// The icon a key names. A key this version doesn't know, such as one
/// a newer shell saved, names none: the workspace shows its name.
pub fn find(key: &str) -> Option<&'static WorkspaceIcon> {
    ICONS.iter().find(|icon| icon.key == key)
}

/// The asset loader's part: the bytes behind an icon's path.
pub fn bytes(path: &str) -> Option<&'static [u8]> {
    ICONS
        .iter()
        .find(|icon| icon.path == path)
        .map(|icon| icon.bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_is_there_once_and_draws() {
        assert_eq!(ICONS.len(), 23);
        for (n, icon) in ICONS.iter().enumerate() {
            assert!(
                ICONS[..n]
                    .iter()
                    .all(|other| other.key != icon.key && other.label != icon.label),
                "{} twice",
                icon.key
            );
            assert_eq!(find(icon.key), Some(icon));
            let svg = std::str::from_utf8(bytes(icon.path).unwrap()).unwrap();
            assert!(svg.starts_with("<svg") && svg.contains("currentColor"));
            assert!(!svg.contains("width=\"24\""), "{}", icon.key);
        }
        assert_eq!(find("rocket"), None);
    }
}
