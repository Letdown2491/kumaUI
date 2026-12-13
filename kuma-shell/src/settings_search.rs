//! Settings in the launcher's search (#141): a list of what can be set,
//! the page or panel that sets it, and the other words people use for
//! it.

use crate::panel::PanelKind;
use crate::settings_view::Page;

/// Most settings to list under the apps.
const LIMIT: usize = 5;

/// Where a setting is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// A page of Settings.
    Page(Page),
    /// A panel with options of its own, and its name.
    Panel(PanelKind, &'static str),
}

#[derive(Debug, PartialEq)]
pub struct Setting {
    pub title: &'static str,
    /// The control's own label, where the title says more.
    label: Option<&'static str>,
    pub place: Place,
    words: &'static str,
}

const fn on(page: Page, title: &'static str, words: &'static str) -> Setting {
    Setting {
        title,
        label: None,
        place: Place::Page(page),
        words,
    }
}

const fn labelled(
    page: Page,
    title: &'static str,
    label: &'static str,
    words: &'static str,
) -> Setting {
    Setting {
        title,
        label: Some(label),
        place: Place::Page(page),
        words,
    }
}

const fn quick(title: &'static str, words: &'static str) -> Setting {
    Setting {
        title,
        label: None,
        place: Place::Panel(PanelKind::QuickSettings, "Quick settings"),
        words,
    }
}

/// In the order of their pages, which breaks ties.
const SETTINGS: &[Setting] = &[
    labelled(Page::Bar, "Bar height", "Height", "size thickness panel"),
    labelled(
        Page::Bar,
        "Bar position",
        "Position",
        "top bottom edge panel",
    ),
    on(
        Page::Bar,
        "Gap from the screen edge",
        "bar offset margin floating",
    ),
    labelled(Page::Bar, "Bar width", "Width", "full half size"),
    labelled(Page::Bar, "Bar alignment", "Alignment", "left center right"),
    labelled(Page::Bar, "Bar corner size", "Corner size", "radius round"),
    on(Page::Bar, "Rounded corners", "bar radius"),
    on(
        Page::Bar,
        "Attach panels to bar and dock",
        "floating cards gap",
    ),
    on(Page::Bar, "Quick settings button", "bar status"),
    on(Page::Bar, "Find settings in the launcher", "search"),
    labelled(
        Page::Widgets,
        "Widgets on the bar",
        "Widgets",
        "add remove move order clock tray workspaces battery weather volume media modules applets",
    ),
    labelled(
        Page::Dock,
        "Show or hide the dock",
        "Dock",
        "enable taskbar auto-hide autohide",
    ),
    labelled(
        Page::Dock,
        "Dock auto-hide",
        "Show the dock",
        "autohide always visible",
    ),
    labelled(
        Page::Dock,
        "Dock position",
        "Position",
        "left right top bottom edge",
    ),
    labelled(Page::Dock, "Dock size", "Size", "icons small medium large"),
    labelled(Page::Dock, "Dock windows", "Windows from", "workspace"),
    labelled(Page::Dock, "Dock screens", "Screens", "monitors displays"),
    labelled(
        Page::Dock,
        "Dock launcher button",
        "Launcher button",
        "apps",
    ),
    labelled(
        Page::Dock,
        "Pinned apps on the dock",
        "Pinned apps",
        "favorites unpin order",
    ),
    labelled(
        Page::Displays,
        "Turn a display on or off",
        "Enabled",
        "screen monitor disable enable",
    ),
    labelled(
        Page::Displays,
        "Display resolution",
        "Mode",
        "screen monitor refresh rate hz mode",
    ),
    labelled(
        Page::Displays,
        "Display scale",
        "Scale",
        "screen monitor zoom dpi bigger text size",
    ),
    labelled(
        Page::Displays,
        "Display rotation",
        "Rotation",
        "screen monitor rotate portrait turn",
    ),
    labelled(
        Page::Displays,
        "Arrange displays",
        "Arrange",
        "screens monitors position order left right",
    ),
    on(
        Page::Displays,
        "Variable refresh rate",
        "screen monitor display vrr freesync adaptive sync",
    ),
    on(
        Page::Idle,
        "Lock after",
        "screen timeout idle time minutes auto automatic",
    ),
    on(
        Page::Idle,
        "Screens off after",
        "display timeout idle blank minutes power",
    ),
    on(Page::Idle, "Lock before sleep", "suspend idle"),
    labelled(
        Page::Backgrounds,
        "Wallpaper",
        "Wallpapers",
        "background picture image desktop folder",
    ),
    on(
        Page::Backgrounds,
        "Change wallpaper",
        "background automatic rotate slideshow schedule",
    ),
    on(
        Page::Backgrounds,
        "Use colors from the wallpaper",
        "theme accent background palette",
    ),
    on(
        Page::Backgrounds,
        "Color style",
        "theme accent palette wallpaper",
    ),
    on(Page::About, "About", "version kumaui computer report issue"),
    quick(
        "Night light",
        "blue warm color temperature schedule evening",
    ),
    quick(
        "Do not disturb",
        "dnd notifications quiet hours silence mute",
    ),
    quick("Keep awake", "caffeine idle sleep presentation"),
    quick("Power profile", "performance balanced saver battery"),
    quick("Wi-Fi", "wifi network internet wireless"),
    quick("Bluetooth", "devices headphones pair wireless"),
    Setting {
        title: "Time format",
        label: None,
        place: Place::Panel(PanelKind::Calendar, "Calendar"),
        words: "clock hour am pm",
    },
    Setting {
        title: "Weather location and units",
        label: Some("Location and units"),
        place: Place::Panel(PanelKind::Weather, "Weather"),
        words: "temperature fahrenheit celsius city",
    },
];

impl Setting {
    /// Where it is, for the row's second line.
    pub fn place_name(&self) -> String {
        match self.place {
            Place::Page(page) => format!("Settings · {}", page.label()),
            Place::Panel(_, name) => name.to_string(),
        }
    }

    pub fn icon(&self) -> &'static str {
        match self.place {
            Place::Page(page) => page.icon(),
            Place::Panel(PanelKind::Calendar, _) => "icons/clock.svg",
            Place::Panel(..) => "icons/sliders.svg",
        }
    }
}

/// The settings a query names, best first. Stricter than the search for
/// apps: every word of the query must start a word of the setting, so a
/// few letters of an app's name don't bring up settings.
pub fn find(query: &str) -> Vec<&'static Setting> {
    let query = query.to_lowercase();
    let asked: Vec<&str> = split(&query).collect();
    // one letter starts too many words to mean anything
    if query.trim().chars().count() < 2 || asked.is_empty() {
        return Vec::new();
    }
    let mut found: Vec<((usize, bool), &Setting)> = SETTINGS
        .iter()
        .filter_map(|setting| {
            let title = setting.title.to_lowercase();
            let mut elsewhere = 0;
            for word in &asked {
                if !starts(&title, word) {
                    if !starts(setting.words, word) {
                        return None;
                    }
                    elsewhere += 1;
                }
            }
            // a page's own settings before another's that mention it
            let off_page = match setting.place {
                Place::Page(page) => !names(page.label(), &query),
                Place::Panel(..) => true,
            };
            Some(((elsewhere, off_page), setting))
        })
        .collect();
    found.sort_by_key(|(order, _)| *order);
    found.truncate(LIMIT);
    found.into_iter().map(|(_, setting)| setting).collect()
}

/// Whether every word of the query starts a word of the text.
pub fn names(text: &str, query: &str) -> bool {
    let (text, query) = (text.to_lowercase(), query.to_lowercase());
    split(&query).all(|word| starts(&text, word))
}

fn starts(text: &str, word: &str) -> bool {
    split(text).any(|own| own.starts_with(word))
}

fn split(text: &str) -> impl Iterator<Item = &str> {
    text.split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
}

/// Go to a setting, in place of the launcher.
pub fn open(place: Place, cx: &mut gpui::App) {
    let kind = match place {
        Place::Page(page) => {
            crate::settings_view::choose_page(page, cx);
            PanelKind::Settings
        }
        Place::Panel(kind, _) => kind,
    };
    crate::panel::switch_panel(kind, cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn titles(query: &str) -> Vec<&'static str> {
        find(query).iter().map(|setting| setting.title).collect()
    }

    #[test]
    fn a_setting_is_found_by_its_name_or_by_another() {
        assert_eq!(titles("night light"), ["Night light"]);
        assert_eq!(titles("nig"), ["Night light"]);
        assert_eq!(titles("warm"), ["Night light"]);
        assert_eq!(titles("light night"), ["Night light"], "in any order");
        assert_eq!(titles("wifi"), ["Wi-Fi"]);
        assert_eq!(titles("wi-fi"), ["Wi-Fi"]);
        // its own name leads, then the ones that only mention it
        assert_eq!(titles("wallpaper")[0], "Wallpaper");
        assert_eq!(titles("dock size"), ["Dock size"]);
        assert_eq!(titles("time format"), ["Time format"]);
        assert_eq!(titles("dock")[0], "Show or hide the dock");
        assert!(titles("monitor").len() > 1);
    }

    /// The other way round: a new row in Settings needs an entry here.
    #[test]
    fn every_row_in_settings_can_be_found() {
        // a label is the first string of a plain row, and the third of
        // the others, after an id and an icon
        let source = include_str!("settings_view.rs");
        let mut rows = 0;
        for (call, nth) in [
            ("setting_row(", 0),
            ("toggle_row(", 2),
            ("toggle_row_with_note(", 2),
            ("idle_number_row(", 2),
        ] {
            for (at, _) in source.match_indices(call) {
                let args = source[at + call.len()..].trim_start();
                if !args.starts_with('"') {
                    // its definition
                    continue;
                }
                let label = args.split('"').nth(nth * 2 + 1).unwrap();
                rows += 1;
                assert!(
                    SETTINGS.iter().any(|setting| {
                        matches!(setting.place, Place::Page(_))
                            && setting.label.unwrap_or(setting.title) == label
                    }),
                    "{label:?} is in Settings, but the launcher can't find it"
                );
            }
        }
        assert!(rows > 20, "only {rows} rows read");
    }

    #[test]
    fn a_stray_query_finds_nothing() {
        for query in [
            "",
            " ",
            "b",
            "ight",
            "nightx",
            "firefox",
            "2+2",
            "--",
            "night firefox",
            "12*24",
        ] {
            assert_eq!(titles(query), [""; 0], "{query:?}");
        }
        assert!(titles("s").is_empty() && titles("sc").len() <= LIMIT);
    }

    /// A renamed or removed setting must not leave its old name here.
    #[test]
    fn every_setting_is_still_where_it_says() {
        let sources = [
            include_str!("settings_view.rs"),
            include_str!("quick_panel.rs"),
            include_str!("calendar.rs"),
            include_str!("weather_panel.rs"),
        ]
        .concat();
        for setting in SETTINGS {
            let label = setting.label.unwrap_or(setting.title);
            assert!(
                sources.contains(&format!("\"{label}\"")),
                "no control is labelled {label:?}"
            );
            assert_eq!(setting.words, setting.words.to_lowercase(), "{label}");
        }
    }
}
