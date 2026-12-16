use std::{collections::BTreeMap, fs, path::PathBuf};

use crate::launcher::AppEntry;
use gpui::Context;
use log::error;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Left,
    Center,
    Right,
}

impl Section {
    pub fn label(self) -> &'static str {
        match self {
            Section::Left => "Left",
            Section::Center => "Center",
            Section::Right => "Right",
        }
    }
}

pub const SECTIONS: [Section; 3] = [Section::Left, Section::Center, Section::Right];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WidgetKind {
    Workspaces,
    WindowTitle,
    Apps,
    /// CPU, memory, temperature and disk in one: quiet until one of
    /// them needs attention.
    System,
    /// The network, volume and battery in one button, which opens
    /// quick settings and stands in for its button.
    Status,
    Cpu,
    Ram,
    Temp,
    Disk,
    Volume,
    Mic,
    Brightness,
    PowerProfile,
    Media,
    Battery,
    Clock,
    Bluetooth,
    Internet,
    Vpn,
    KeyboardLayout,
    Notifications,
    Tray,
    Nostr,
    Weather,
    Updates,
}

/// Where a Widget's icon comes from. The registry owns the decision; render
/// code consults it instead of restating paths.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WidgetIconSpec {
    Path(&'static str),
    /// drawn at render time from the widget's data (battery: level, charge, AC)
    Generated,
}

/// The widget registry: the single declaration table. Adding a widget = a new
/// entry here + a render arm in bar.rs (compiler-checked) + data in sysmon/niri.
/// Every widget whose body is data can dress it three ways.
pub const MODES_DATA: &[WidgetMode] = &[WidgetMode::Icon, WidgetMode::IconText, WidgetMode::Text];
/// Count-bearing chips: the icon is the subject and the count is its
/// shadow; the text alone ("5", "connected") is cryptic.
pub const MODES_CHIP: &[WidgetMode] = &[WidgetMode::Icon, WidgetMode::IconText];
/// Chips whose text is there only when it matters: nothing to choose.
pub const MODES_COUNT: &[WidgetMode] = &[WidgetMode::IconText];
/// The clock's dial: what it says, never how.
pub const MODES_CLOCK: &[WidgetMode] = &[WidgetMode::DateTime, WidgetMode::Time, WidgetMode::Date];
/// Widgets that render one way and know it: no dial, no pills.
pub const MODES_NONE: &[WidgetMode] = &[];

pub struct WidgetSpec {
    pub kind: WidgetKind,
    pub label: &'static str,
    pub icon: Option<WidgetIconSpec>,
    /// The display modes this widget offers; the settings page renders
    /// exactly these as pills, and a config naming anything else
    /// clamps to the kind's default.
    pub modes: &'static [WidgetMode],
}

pub const WIDGETS: &[WidgetSpec] = &[
    WidgetSpec {
        kind: WidgetKind::Workspaces,
        label: "Workspaces",
        icon: None,
        // icons where workspaces have them, names, or both
        modes: MODES_DATA,
    },
    WidgetSpec {
        kind: WidgetKind::WindowTitle,
        label: "Window title",
        icon: None,
        modes: &[WidgetMode::Text],
    },
    WidgetSpec {
        kind: WidgetKind::Apps,
        label: "Apps",
        icon: Some(WidgetIconSpec::Path("icons/apps.svg")),
        modes: &[WidgetMode::Icon],
    },
    WidgetSpec {
        kind: WidgetKind::System,
        label: "System",
        icon: Some(WidgetIconSpec::Path("icons/system.svg")),
        // the icon alone still shows warnings; with text, the numbers
        // are always there
        modes: MODES_CHIP,
    },
    WidgetSpec {
        kind: WidgetKind::Status,
        label: "Status",
        icon: Some(WidgetIconSpec::Path("icons/sliders.svg")),
        // the battery always has its number; with text, so does the
        // volume
        modes: MODES_CHIP,
    },
    WidgetSpec {
        kind: WidgetKind::Cpu,
        label: "CPU",
        icon: Some(WidgetIconSpec::Path("icons/cpu.svg")),
        modes: MODES_DATA,
    },
    WidgetSpec {
        kind: WidgetKind::Ram,
        label: "Memory",
        icon: Some(WidgetIconSpec::Path("icons/memory.svg")),
        modes: MODES_DATA,
    },
    WidgetSpec {
        kind: WidgetKind::Temp,
        label: "CPU temperature",
        icon: Some(WidgetIconSpec::Path("icons/temp.svg")),
        modes: MODES_DATA,
    },
    WidgetSpec {
        kind: WidgetKind::Disk,
        label: "Disk",
        icon: Some(WidgetIconSpec::Path("icons/drive.svg")),
        modes: MODES_DATA,
    },
    WidgetSpec {
        kind: WidgetKind::Volume,
        label: "Volume",
        icon: Some(WidgetIconSpec::Path("icons/volume.svg")),
        modes: MODES_DATA,
    },
    WidgetSpec {
        kind: WidgetKind::Mic,
        label: "Microphone",
        icon: Some(WidgetIconSpec::Path("icons/mic.svg")),
        modes: MODES_DATA,
    },
    WidgetSpec {
        kind: WidgetKind::Brightness,
        label: "Brightness",
        icon: Some(WidgetIconSpec::Path("icons/brightness.svg")),
        modes: MODES_DATA,
    },
    WidgetSpec {
        kind: WidgetKind::PowerProfile,
        label: "Power profile",
        icon: Some(WidgetIconSpec::Path("icons/power-profile.svg")),
        modes: MODES_DATA,
    },
    WidgetSpec {
        kind: WidgetKind::Media,
        label: "Media",
        icon: Some(WidgetIconSpec::Path("icons/media.svg")),
        modes: MODES_DATA,
    },
    WidgetSpec {
        kind: WidgetKind::Battery,
        label: "Battery",
        icon: Some(WidgetIconSpec::Generated),
        modes: MODES_DATA,
    },
    WidgetSpec {
        kind: WidgetKind::Clock,
        label: "Clock",
        icon: Some(WidgetIconSpec::Path("icons/clock.svg")),
        modes: MODES_CLOCK,
    },
    WidgetSpec {
        kind: WidgetKind::Bluetooth,
        label: "Bluetooth",
        icon: Some(WidgetIconSpec::Path("icons/bluetooth.svg")),
        modes: MODES_CHIP,
    },
    WidgetSpec {
        kind: WidgetKind::Internet,
        label: "Internet",
        icon: Some(WidgetIconSpec::Path("icons/wifi.svg")),
        modes: MODES_CHIP,
    },
    WidgetSpec {
        kind: WidgetKind::Vpn,
        label: "VPN",
        icon: Some(WidgetIconSpec::Path("icons/shield.svg")),
        modes: MODES_CHIP,
    },
    WidgetSpec {
        kind: WidgetKind::KeyboardLayout,
        label: "Keyboard layout",
        icon: Some(WidgetIconSpec::Path("icons/keyboard.svg")),
        modes: MODES_COUNT,
    },
    WidgetSpec {
        kind: WidgetKind::Notifications,
        label: "Notifications",
        icon: Some(WidgetIconSpec::Path("icons/bell.svg")),
        modes: MODES_COUNT,
    },
    WidgetSpec {
        kind: WidgetKind::Tray,
        label: "System tray",
        icon: None,
        modes: MODES_NONE,
    },
    WidgetSpec {
        kind: WidgetKind::Nostr,
        label: "Nostr Signer",
        icon: Some(WidgetIconSpec::Path("icons/shield-lock.svg")),
        modes: MODES_COUNT,
    },
    WidgetSpec {
        kind: WidgetKind::Weather,
        label: "Weather",
        icon: Some(WidgetIconSpec::Generated),
        modes: MODES_DATA,
    },
    WidgetSpec {
        kind: WidgetKind::Updates,
        label: "Kuma Updates",
        icon: Some(WidgetIconSpec::Path("icons/updates.svg")),
        modes: MODES_COUNT,
    },
];

impl WidgetKind {
    pub fn spec(self) -> &'static WidgetSpec {
        WIDGETS
            .iter()
            .find(|spec| spec.kind == self)
            .expect("widget registry is exhaustive")
    }

    pub fn label(self) -> &'static str {
        self.spec().label
    }

    /// The widget's dial, straight from the registry.
    pub fn modes(self) -> &'static [WidgetMode] {
        self.spec().modes
    }

    /// The mode a placement falls back to when its stored mode is not
    /// one the widget offers (an old config, a config carried between
    /// machines). The clock's default is its fuller face; the apps
    /// button has only its icon; everyone else keeps the global
    /// icon+text.
    pub fn default_mode(self) -> WidgetMode {
        match self {
            WidgetKind::Clock => WidgetMode::DateTime,
            WidgetKind::Apps | WidgetKind::System | WidgetKind::Status => WidgetMode::Icon,
            WidgetKind::WindowTitle => WidgetMode::Text,
            _ => WidgetMode::default(),
        }
    }

    /// When a widget that is on still shows nothing, for the Widgets
    /// page: without this, turning one on can look broken.
    pub fn shows_when(self) -> Option<&'static str> {
        match self {
            WidgetKind::WindowTitle => Some("Shows when a window is open"),
            WidgetKind::Media => Some("Shows when a media player is open"),
            WidgetKind::Vpn => Some("Shows when a VPN is set up"),
            WidgetKind::KeyboardLayout => Some("Shows with two or more keyboard layouts"),
            WidgetKind::Tray => Some("Shows when an app uses it"),
            WidgetKind::Updates => Some("Shows when there are updates"),
            _ => None,
        }
    }

    /// Its icon in Settings. Some draw their own on the bar, or have
    /// none there.
    pub fn list_icon(self) -> &'static str {
        match self {
            WidgetKind::Workspaces => "icons/workspaces.svg",
            WidgetKind::WindowTitle => "icons/title.svg",
            WidgetKind::Tray => "icons/tray.svg",
            WidgetKind::Battery => "icons/battery.svg",
            WidgetKind::Weather => "icons/cloud.svg",
            _ => match self.icon_spec() {
                Some(WidgetIconSpec::Path(path)) => path,
                _ => "icons/puzzle.svg",
            },
        }
    }

    pub fn icon_spec(self) -> Option<WidgetIconSpec> {
        self.spec().icon
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WidgetMode {
    Icon,
    #[default]
    IconText,
    Text,
    /// The clock's fuller face: the day beside the time. A text-only
    /// arrangement, so it belongs to the union of dials rather than to
    /// the icon grammar.
    DateTime,
    /// The clock's bare face.
    Time,
    /// The clock's date face: the day alone.
    Date,
}

impl WidgetMode {
    pub fn label(self) -> &'static str {
        match self {
            WidgetMode::Icon => "Icon",
            WidgetMode::IconText => "Icon and text",
            WidgetMode::Text => "Text",
            WidgetMode::DateTime => "Both",
            WidgetMode::Time => "Time",
            WidgetMode::Date => "Date",
        }
    }
}

/// What a placement names: a built-in kind or a user-made widget's id.
/// Untagged so an existing config's `kind = "volume"` parses exactly as
/// before and round-trips byte-identical; a string that is no built-in's
/// name lands as a custom id. The widget registry rejects a user-made
/// stem that names a built-in, so the two variants never fight over a
/// name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum WidgetRef {
    Builtin(WidgetKind),
    Custom(String),
}

impl WidgetRef {
    /// The built-in kind, when this placement names one.
    pub fn builtin(&self) -> Option<WidgetKind> {
        match self {
            WidgetRef::Builtin(kind) => Some(*kind),
            WidgetRef::Custom(_) => None,
        }
    }

    /// The user-made widget's id, when this placement names one.
    pub fn custom(&self) -> Option<&str> {
        match self {
            WidgetRef::Custom(id) => Some(id.as_str()),
            WidgetRef::Builtin(_) => None,
        }
    }

    /// The stable identity string for element ids: distinct across the
    /// two variants even if a custom id looked like a Debug form.
    pub fn key(&self) -> String {
        match self {
            WidgetRef::Builtin(kind) => format!("{kind:?}"),
            WidgetRef::Custom(id) => format!("custom-{id}"),
        }
    }

    /// The display name. A custom widget's manifest label arrives with
    /// the discovery snapshot at the call site when it matters; the id
    /// is the honest fallback for a placement whose widget is not
    /// installed.
    pub fn label(&self) -> String {
        match self {
            WidgetRef::Builtin(kind) => kind.label().to_string(),
            WidgetRef::Custom(id) => id.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WidgetConfig {
    pub kind: WidgetRef,
    #[serde(default, deserialize_with = "choice")]
    pub mode: WidgetMode,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BarWidth {
    #[default]
    Full,
    ThreeQuarter,
    TwoThirds,
    Half,
}

impl BarWidth {
    pub fn label(self) -> &'static str {
        match self {
            BarWidth::Full => "Full",
            BarWidth::ThreeQuarter => "3/4",
            BarWidth::TwoThirds => "2/3",
            BarWidth::Half => "Half",
        }
    }

    pub fn fraction(self) -> f32 {
        match self {
            BarWidth::Full => 1.0,
            BarWidth::ThreeQuarter => 0.75,
            BarWidth::TwoThirds => 2.0 / 3.0,
            BarWidth::Half => 0.5,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BarAlign {
    Left,
    #[default]
    Center,
    Right,
}

impl BarAlign {
    pub fn label(self) -> &'static str {
        match self {
            BarAlign::Left => "Left",
            BarAlign::Center => "Center",
            BarAlign::Right => "Right",
        }
    }
}

/// The screen edge the bar hangs from. Panels, toasts, and the OSD open
/// off the bar's inner face, so a bottom bar flips them all upward.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BarPosition {
    #[default]
    Top,
    Bottom,
}

impl BarPosition {
    pub fn label(self) -> &'static str {
        match self {
            BarPosition::Top => "Top",
            BarPosition::Bottom => "Bottom",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BarRadius {
    #[default]
    None,
    Sm,
    Md,
    Lg,
    Xl,
}

impl BarRadius {
    pub fn label(self) -> &'static str {
        match self {
            BarRadius::None => "None",
            BarRadius::Sm => "S",
            BarRadius::Md => "M",
            BarRadius::Lg => "L",
            BarRadius::Xl => "XL",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CornerRounding {
    pub top_left: bool,
    pub top_right: bool,
    pub bottom_left: bool,
    pub bottom_right: bool,
}

impl Default for CornerRounding {
    fn default() -> Self {
        Self {
            top_left: true,
            top_right: true,
            bottom_left: true,
            bottom_right: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BarConfig {
    pub height: f32,
    pub offset_top: f32,
    /// Whether the quick settings button ends the bar. Without it,
    /// `kuma-shell msg quick-settings` still opens the panel.
    pub quick_settings: bool,
    /// Whether panels join the bar, and dock menus the dock. Off, they
    /// are rounded cards a small gap away.
    pub attach_panels: bool,
    #[serde(deserialize_with = "choice")]
    pub width: BarWidth,
    #[serde(deserialize_with = "choice")]
    pub align: BarAlign,
    #[serde(deserialize_with = "choice")]
    pub position: BarPosition,
    #[serde(deserialize_with = "choice")]
    pub radius: BarRadius,
    pub corners: CornerRounding,
    pub left: Vec<WidgetConfig>,
    pub center: Vec<WidgetConfig>,
    pub right: Vec<WidgetConfig>,
}

impl Default for BarConfig {
    fn default() -> Self {
        Self {
            height: 36.0,
            offset_top: 0.0,
            quick_settings: true,
            attach_panels: true,
            width: BarWidth::default(),
            align: BarAlign::default(),
            position: BarPosition::default(),
            radius: BarRadius::default(),
            corners: CornerRounding::default(),
            left: Vec::new(),
            center: Vec::new(),
            right: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BackgroundConfig {
    pub folder: PathBuf,
    pub current: String,
    /// Rotate the folder's images every N minutes (0 = off). The
    /// current name rides the existing config round-trip, so the
    /// shown wallpaper survives a restart.
    pub rotate_minutes: u32,
}

impl Default for BackgroundConfig {
    fn default() -> Self {
        let folder = std::env::var("HOME")
            .map(|home| PathBuf::from(home).join("Pictures").join("Wallpapers"))
            .unwrap_or_else(|_| PathBuf::from("Pictures/Wallpapers"));
        Self {
            folder,
            current: "default".to_string(),
            rotate_minutes: 0,
        }
    }
}

/// Wallpaper-derived theming: on by default. The shipped wallpaper
/// themes well, and a new box should land with a cohesive palette and
/// nothing to configure. The flavor is the derivation's taste
/// (Faithful or Vibrant) and only means something while the flag is
/// on: off falls back to the constants.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeConfig {
    pub wallpaper_derived: bool,
    #[serde(deserialize_with = "choice")]
    pub flavor: crate::palette::Flavor,
}

impl Default for ThemeConfig {
    fn default() -> Self {
        Self {
            wallpaper_derived: true,
            flavor: crate::palette::Flavor::Faithful,
        }
    }
}

/// Night light: a manual toggle plus an optional fixed-time window.
/// No geolocation, no sunrise tables: the window is what the user
/// writes. `start > end` spans midnight; `start == end` means the
/// whole day.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NightLightConfig {
    pub enabled: bool,
    /// Color temperature while applied, 2500..=6500.
    pub kelvin: u32,
    /// "HH:MM" window start, or None for always on.
    pub window_start: Option<String>,
    /// "HH:MM" window end, or None for always on.
    pub window_end: Option<String>,
}

impl Default for NightLightConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            kelvin: 6500,
            window_start: None,
            window_end: None,
        }
    }
}

/// The window a fresh switch to Scheduled starts from: the classic
/// evening-to-morning span, and the example the settings card cites.
pub const NIGHT_DEFAULT_WINDOW: (&str, &str) = ("21:00", "07:00");

impl NightLightConfig {
    /// The window the Always/Scheduled switch writes for the given
    /// state: Always is the empty window (the schema reads that as
    /// tint whenever enabled); Scheduled keeps a stored window and
    /// lands on the default span without one.
    pub fn resolve_scheduled_window(&self, scheduled: bool) -> (Option<String>, Option<String>) {
        if !scheduled {
            return (None, None);
        }
        let have_window = self.window_start.is_some() && self.window_end.is_some();
        if have_window {
            (self.window_start.clone(), self.window_end.clone())
        } else {
            (
                Some(NIGHT_DEFAULT_WINDOW.0.to_string()),
                Some(NIGHT_DEFAULT_WINDOW.1.to_string()),
            )
        }
    }
}

impl NightLightConfig {
    /// The parsed window: `None` means no window restriction. An
    /// unparsable endpoint is ignored (treated as no window) rather
    /// than blocking the feature.
    pub fn window(&self) -> Option<((u32, u32), (u32, u32))> {
        let (Some(start), Some(end)) = (&self.window_start, &self.window_end) else {
            return None;
        };
        match (parse_hhmm(start), parse_hhmm(end)) {
            (Some(start), Some(end)) => Some((start, end)),
            _ => None,
        }
    }

    /// Whether gamma should be tinted right now: the toggle is on
    /// AND (there is no window OR the local time is inside it).
    pub fn active_now(&self, now: (u32, u32)) -> bool {
        if !self.enabled {
            return false;
        }
        match self.window() {
            None => true,
            Some((start, end)) => window_contains(start, end, now),
        }
    }
}

/// "HH:MM" to (hour, minute).
pub fn parse_hhmm(text: &str) -> Option<(u32, u32)> {
    let (hour, minute) = text.trim().split_once(':')?;
    let (hour, minute) = (hour.parse::<u32>().ok()?, minute.parse::<u32>().ok()?);
    if hour > 23 || minute > 59 {
        return None;
    }
    Some((hour, minute))
}

/// A time the way the clock setting shows it: "15:05" or "3:05 PM".
pub fn format_time(hour: u32, minute: u32, twelve_hour: bool) -> String {
    if !twelve_hour {
        return format!("{hour:02}:{minute:02}");
    }
    let half = MERIDIEM_CHOICES[usize::from(hour >= 12)];
    format!("{}:{minute:02} {half}", HOUR_CHOICES[(hour % 12) as usize])
}

/// The 12-hour clock's hours, by the 24-hour clock's hour modulo 12.
const HOUR_CHOICES: [&str; 12] = [
    "12", "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11",
];
const MERIDIEM_CHOICES: [&str; 2] = ["AM", "PM"];

/// The pinned schedule rule: `start == end` means the whole day,
/// `start > end` spans midnight.
pub fn window_contains(start: (u32, u32), end: (u32, u32), now: (u32, u32)) -> bool {
    if start == end {
        return true;
    }
    if start < end {
        now >= start && now < end
    } else {
        now >= start || now < end
    }
}

/// The linear gamma ramp for a color temperature: white at 6500K
/// and above (6500 is the "off" temperature, and sRGB white is D65
/// anyway), red-heavy and blue-starved as the temperature drops.
/// The per-channel scale comes from the Tanner Helland approximation,
/// clamped so nothing saturates past full scale. The protocol's ramps
/// are 16-bit (the XML says "16-byte", a long-standing typo: the fd
/// length must be three times gamma size).
pub fn kelvin_ramp(kelvin: u32, size: u16) -> Vec<[u16; 3]> {
    if kelvin >= 6500 {
        return (0..size)
            .map(|step| {
                let level = (f64::from(step) / f64::from(size.saturating_sub(1)).max(1.) * 65535.)
                    .round() as u16;
                [level, level, level]
            })
            .collect();
    }
    let kelvin = kelvin.clamp(1000, 40000) as f64 / 100.;
    let (r, g, b) = {
        let t = kelvin;
        let red = if t <= 66. {
            255.
        } else {
            329.7 * (t - 60.).powf(-0.1332047592)
        };
        let green = if t <= 66. {
            99.47 * t.ln() - 161.12
        } else {
            288.12 * (t - 60.).powf(-0.0755148492)
        };
        let blue = if t >= 66. {
            255.
        } else if t <= 19. {
            0.
        } else {
            138.52 * (t - 10.).ln() - 305.04
        };
        (
            red.clamp(0., 255.) / 255.,
            green.clamp(0., 255.) / 255.,
            blue.clamp(0., 255.) / 255.,
        )
    };
    (0..size)
        .map(|step| {
            let level = f64::from(step) / f64::from(size.saturating_sub(1)).max(1.);
            let scale = |c: f64| ((c * level) * 65535.).round() as u16;
            [scale(r), scale(g), scale(b)]
        })
        .collect()
}

pub fn default_wallpaper() -> PathBuf {
    PathBuf::from("/usr/share/backgrounds/kuma/kuma-wallpaper.jpg")
}

/// The image files in a wallpapers folder, sorted by name: the
/// backgrounds gallery and the rotation runner share one listing.
pub fn background_images(folder: &std::path::Path) -> Vec<(String, PathBuf)> {
    const IMAGE_EXTENSIONS: [&str; 5] = ["jpg", "jpeg", "png", "webp", "avif"];
    let mut files: Vec<(String, PathBuf)> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.is_file()
                && path.extension().is_some_and(|ext| {
                    IMAGE_EXTENSIONS.contains(&ext.to_string_lossy().to_lowercase().as_str())
                })
        })
        .filter_map(|path| {
            let name = path.file_name()?.to_string_lossy().to_string();
            Some((name, path))
        })
        .collect();
    files.sort();
    files
}

/// The next wallpaper in the folder: the entry after the current one,
/// wrapping; a current the folder doesn't know falls to the first
/// entry. A folder with nothing in it has no next.
pub fn next_background(entries: &[(String, PathBuf)], current: &str) -> Option<String> {
    if entries.is_empty() {
        return None;
    }
    let position = entries.iter().position(|(name, _)| name == current);
    let next = match position {
        Some(index) => (index + 1) % entries.len(),
        None => 0,
    };
    Some(entries[next].0.clone())
}

impl BackgroundConfig {
    pub fn current_path(&self) -> PathBuf {
        if self.current != "default" {
            let path = self.folder.join(&self.current);
            if path.exists() {
                return path;
            }
        }
        default_wallpaper()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub bar: BarConfig,
    #[serde(default)]
    pub background: BackgroundConfig,
    #[serde(default)]
    pub theme: ThemeConfig,
    #[serde(default)]
    pub night_light: NightLightConfig,
    #[serde(default)]
    pub notifications: NotificationSettings,
    #[serde(default)]
    pub dock: DockSettings,
    #[serde(default)]
    pub launcher: LauncherSettings,
    #[serde(default)]
    pub idle: IdleSettings,
    #[serde(default)]
    pub clock: ClockSettings,
    #[serde(default)]
    pub sysinfo: SysInfoSettings,
    #[serde(default)]
    pub weather: WeatherConfig,
    /// Always written, even empty: a save then removes only the icons
    /// that went, and keeps what a newer version put beside them.
    #[serde(default)]
    pub workspaces: WorkspaceSettings,
    /// The file as it was read, for saving without losing what this
    /// version does not know (#201).
    #[serde(skip)]
    loaded: Loaded,
}

/// Workspaces by name: the icon each wears on the bar (#165). niri
/// keeps the names; the icons are the shell's.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspaceSettings {
    /// Workspace name to icon key (see `workspace_icons`). A key this
    /// version doesn't know is kept, and the workspace shows its name.
    #[serde(
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "icon_keys"
    )]
    pub icons: BTreeMap<String, String>,
    /// The named workspaces that show only their icon on the bar, when
    /// the widget shows icons and names.
    #[serde(skip_serializing_if = "Vec::is_empty", deserialize_with = "names")]
    pub icon_only: Vec<String>,
}

/// Names this version can read: what isn't a string is dropped.
fn names<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let list = Vec::<toml::Value>::deserialize(deserializer)?;
    Ok(list
        .into_iter()
        .filter_map(|value| match value {
            toml::Value::String(name) if !name.is_empty() => Some(name),
            other => {
                log::warn!("config: {other} is not a workspace name, ignoring it");
                None
            }
        })
        .collect())
}

/// The icons this version can read: a value that isn't a string is
/// dropped, not the whole file.
fn icon_keys<'de, D>(deserializer: D) -> Result<BTreeMap<String, String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let table = BTreeMap::<String, toml::Value>::deserialize(deserializer)?;
    Ok(table
        .into_iter()
        .filter_map(|(name, value)| match value {
            toml::Value::String(key) if !key.is_empty() && !name.is_empty() => Some((name, key)),
            other => {
                log::warn!("config: {other} is not a workspace icon, ignoring it");
                None
            }
        })
        .collect())
}

/// What the launcher's search covers besides apps.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LauncherSettings {
    pub settings: bool,
}

impl Default for LauncherSettings {
    fn default() -> Self {
        Self { settings: true }
    }
}

/// How the shell shows times. They are always stored in 24-hour form.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClockSettings {
    pub twelve_hour: bool,
}

/// The sysinfo widgets' knobs: which mount the disk widget watches.
/// A missing or unreadable mount is a hidden widget, not an error.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SysInfoSettings {
    pub disk_mount: std::path::PathBuf,
}

impl Default for SysInfoSettings {
    fn default() -> Self {
        Self {
            disk_mount: std::path::PathBuf::from("/"),
        }
    }
}

/// A resolved location: what Nominatim answered, cached so the weather
/// poll never geocodes and the field can show the match it picked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedLocation {
    pub label: String,
    pub lat: String,
    pub lon: String,
}

/// The weather widget's knobs: the location query, its resolved
/// coordinates (empty until a resolve landed), and the unit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WeatherConfig {
    /// The raw query text ("Hillsboro, OR", "97123").
    pub query: String,
    /// The resolved match, cached across restarts.
    pub resolved: Option<ResolvedLocation>,
    /// Fahrenheit (true, the default) or Celsius.
    pub fahrenheit: bool,
}

impl Default for WeatherConfig {
    fn default() -> Self {
        Self {
            query: String::new(),
            resolved: None,
            fahrenheit: true,
        }
    }
}

/// The idle contract: lock at 15 minutes, monitors off a minute later,
/// and lock before sleep, the three clauses of the swayidle line the
/// shell replaced, with the same numbers the image pinned on noctalia.
/// The defaults are the policy; a settings file may differ, and a
/// timeout of 0 disables its clause.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct IdleSettings {
    /// Seconds of idle before the lock engages.
    pub lock_timeout: u64,
    /// Seconds of idle before the monitors power off (DPMS).
    pub screen_off_timeout: u64,
    /// Lock when the machine is about to sleep.
    pub lock_before_suspend: bool,
}

impl Default for IdleSettings {
    fn default() -> Self {
        Self {
            lock_timeout: 900,
            screen_off_timeout: 960,
            lock_before_suspend: true,
        }
    }
}

/// Do-not-disturb: persisted, mirrored into the notification state, and
/// consulted whenever a notification arrives (no toasts while on).
/// Quiet hours add a scheduled window during which the state holds DND
/// on automatically; the hours are whole hours of the day (24h), and a
/// window that crosses midnight (22 to 7) is the common case.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotificationSettings {
    pub dnd: bool,
    /// The quiet window's start hour (0-23); None disables scheduling.
    pub quiet_from: Option<u8>,
    /// The quiet window's end hour (0-23); both ends must be set.
    pub quiet_to: Option<u8>,
    /// Critical-urgency notifications pass through during quiet hours.
    pub quiet_urgent: bool,
}

/// Whether `now` (minutes since midnight) sits inside the quiet window
/// between the two hours: a same-day window is a straight range, a
/// midnight-crossing window is the complement, and equal ends mean
/// always-on.
pub fn in_quiet_window(now: u32, from: u8, to: u8) -> bool {
    let (from, to) = (u32::from(from) * 60, u32::from(to) * 60);
    if from == to {
        return true;
    }
    if from < to {
        (from..to).contains(&now)
    } else {
        now >= from || now < to
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DockPosition {
    #[default]
    Bottom,
    Top,
    Left,
    Right,
}

impl DockPosition {
    pub fn label(self) -> &'static str {
        match self {
            DockPosition::Bottom => "Bottom",
            DockPosition::Top => "Top",
            DockPosition::Left => "Left",
            DockPosition::Right => "Right",
        }
    }

    /// Whether the bar is on this edge. The two never share one.
    pub fn is_bars(self, bar: BarPosition) -> bool {
        matches!(
            (self, bar),
            (DockPosition::Top, BarPosition::Top) | (DockPosition::Bottom, BarPosition::Bottom)
        )
    }

    fn opposite(self) -> DockPosition {
        match self {
            DockPosition::Bottom => DockPosition::Top,
            DockPosition::Top => DockPosition::Bottom,
            DockPosition::Left => DockPosition::Right,
            DockPosition::Right => DockPosition::Left,
        }
    }

    /// True when the dock runs along the screen's horizontal edges.
    pub fn is_horizontal(self) -> bool {
        matches!(self, DockPosition::Bottom | DockPosition::Top)
    }
}

/// How large the dock and its icons are. A crowded dock drops to a
/// smaller size by itself, as far as it needs to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DockSize {
    Small,
    #[default]
    Medium,
    Large,
}

impl DockSize {
    pub fn label(self) -> &'static str {
        match self {
            DockSize::Small => "Small",
            DockSize::Medium => "Medium",
            DockSize::Large => "Large",
        }
    }

    /// An item's size. Its icon is 16 less.
    pub fn cell(self) -> f32 {
        match self {
            DockSize::Small => 40.,
            DockSize::Medium => 48.,
            DockSize::Large => 60.,
        }
    }

    pub fn icon(self) -> f32 {
        self.cell() - 16.
    }

    pub fn smaller(self) -> Option<DockSize> {
        match self {
            DockSize::Small => None,
            DockSize::Medium => Some(DockSize::Small),
            DockSize::Large => Some(DockSize::Medium),
        }
    }
}

/// The app dock: pinned favorites plus running windows, its own surface at
/// a screen edge.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DockSettings {
    pub enabled: bool,
    #[serde(deserialize_with = "choice")]
    pub position: DockPosition,
    #[serde(deserialize_with = "choice")]
    pub size: DockSize,
    /// Out of the way until the pointer reaches its edge.
    pub auto_hide: bool,
    /// Only the windows on its screen's current workspace.
    pub this_workspace: bool,
    /// The screens it shows on, by the compositor's names, or None for
    /// all of them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screens: Option<Vec<String>>,
    /// Whether it starts with the launcher button.
    pub launcher: bool,
    /// Desktop IDs in order, or None until the first edit: until then
    /// the dock shows the default pins, whatever of them is installed.
    /// A missing app keeps its place until it is removed: it may come
    /// back. A new key, so an emptied list is never taken for an old
    /// one that found nothing to pin.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pins: Option<Vec<String>>,
    /// The old key, which held file paths: read, never written.
    #[serde(rename = "pinned", skip_serializing)]
    old_pins: Option<Vec<String>>,
    /// The workspace each app opens on, by desktop ID. An app that is
    /// not here opens wherever you are.
    #[serde(
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "workspace_picks"
    )]
    pub workspaces: BTreeMap<String, WorkspacePick>,
}

/// The workspace an app opens on: a name, which holds wherever it is,
/// or a number, for a workspace with no name. A number counts on the
/// screen in use.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum WorkspacePick {
    Number(u8),
    Name(String),
}

impl WorkspacePick {
    /// How a menu says it.
    pub fn label(&self) -> String {
        match self {
            WorkspacePick::Name(name) => name.clone(),
            WorkspacePick::Number(number) => format!("Workspace {number}"),
        }
    }
}

/// `name_workspace_icon` without the commit. True when it changed.
fn name_icon_in(
    workspaces: &mut WorkspaceSettings,
    old: Option<&str>,
    new: Option<&str>,
    icon: Option<&str>,
    icon_only: bool,
) -> bool {
    let before = workspaces.clone();
    let named = |name: &str, other: Option<&str>| {
        other.is_some_and(|other| name.eq_ignore_ascii_case(other))
    };
    workspaces
        .icons
        .retain(|name, _| !named(name, old) && !named(name, new));
    workspaces
        .icon_only
        .retain(|name| !named(name, old) && !named(name, new));
    if let (Some(new), Some(icon)) = (new, icon) {
        workspaces.icons.insert(new.to_string(), icon.to_string());
        if icon_only {
            workspaces.icon_only.push(new.to_string());
        }
    }
    *workspaces != before
}

/// The picks this version can read: one that is neither a name nor a
/// number (a newer shell wrote it) is dropped, not the whole file.
fn workspace_picks<'de, D>(deserializer: D) -> Result<BTreeMap<String, WorkspacePick>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let table = BTreeMap::<String, toml::Value>::deserialize(deserializer)?;
    Ok(table
        .into_iter()
        .filter_map(
            |(id, value)| match WorkspacePick::deserialize(value.clone()) {
                Ok(WorkspacePick::Name(name)) if name.is_empty() => None,
                Ok(pick) => Some((id, pick)),
                Err(_) => {
                    log::warn!(
                        "config: {value} is not a workspace this version knows, ignoring it"
                    );
                    None
                }
            },
        )
        .collect())
}

impl DockSettings {
    /// The pins the dock shows, given the installed apps.
    pub fn shown_pins(&self, apps: &[AppEntry]) -> Vec<String> {
        self.shown_pins_with(|id| apps.iter().any(|app| app.id.eq_ignore_ascii_case(id)))
    }

    /// The same, for a caller without the whole list.
    pub fn shown_pins_with(&self, installed: impl Fn(&str) -> bool) -> Vec<String> {
        self.pins.clone().unwrap_or_else(|| default_pins(installed))
    }

    /// Edit the pins. The first edit starts from the ones on show.
    /// False when nothing changed, so a drop that moves nothing leaves
    /// the defaults automatic.
    fn edit_pins(&mut self, shown: &[String], edit: impl FnOnce(&mut Vec<String>)) -> bool {
        let before = self.pins.clone().unwrap_or_else(|| shown.to_vec());
        let mut pins = before.clone();
        edit(&mut pins);
        let changed = pins != before;
        if changed {
            self.pins = Some(pins);
        }
        changed
    }

    /// Whether it shows on a screen. With none of the chosen ones
    /// connected, it shows on them all: unplugging a screen should
    /// never take the dock with it.
    pub fn shows_on(&self, screen: &str, connected: &[String]) -> bool {
        self.screens.as_ref().is_none_or(|chosen| {
            chosen.iter().any(|name| name == screen)
                || !chosen.iter().any(|name| connected.contains(name))
        })
    }

    /// Choose a screen, or stop choosing it. The last connected one
    /// stays. False when nothing changed.
    fn toggle_screen(&mut self, screen: &str, connected: &[String]) -> bool {
        let mut chosen = self.screens.clone().unwrap_or_else(|| connected.to_vec());
        if chosen.iter().any(|name| name == screen) {
            chosen.retain(|name| name != screen);
            let is_connected = connected.iter().any(|name| name == screen);
            if is_connected && !chosen.iter().any(|name| connected.contains(name)) {
                return false;
            }
        } else {
            chosen.push(screen.to_string());
        }
        self.screens = (!chosen.is_empty()).then_some(chosen);
        true
    }

    /// Carry the old list over. An empty one with the dock off is taken
    /// as never chosen: the old defaults found nothing on many systems.
    fn adopt_old_pins(&mut self) {
        if let Some(old) = self.old_pins.take()
            && self.pins.is_none()
            && (self.enabled || !old.is_empty())
        {
            self.pins = Some(paths_to_ids(&old));
        }
    }
}

/// Where an app is pinned. Case never matters: an app's file can change
/// case and stay the same app.
pub fn pin_index(pins: &[String], id: &str) -> Option<usize> {
    pins.iter().position(|pin| pin.eq_ignore_ascii_case(id))
}

/// `place` is the gap the app lands in, counted as the pins stand now:
/// 0 is before the first, the pin count is after the last.
fn place_pin(pins: &mut Vec<String>, id: &str, place: usize) {
    let place = place.min(pins.len());
    match pin_index(pins, id) {
        Some(from) => {
            let pin = pins.remove(from);
            pins.insert(if from < place { place - 1 } else { place }, pin);
        }
        None => pins.insert(place, id.to_string()),
    }
}

impl Default for DockSettings {
    fn default() -> Self {
        Self {
            // the dock ships off: the bar already carries everything a
            // new user needs, and enabling it here is one setting away
            enabled: false,
            position: DockPosition::default(),
            size: DockSize::default(),
            auto_hide: false,
            this_workspace: false,
            screens: None,
            launcher: true,
            pins: None,
            old_pins: None,
            workspaces: BTreeMap::new(),
        }
    }
}

/// Each path becomes its file's ID in the same place; a repeat drops
/// out.
fn paths_to_ids(paths: &[String]) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for path in paths {
        let id = kuma_platform::desktop::desktop_id(std::path::Path::new(path));
        if !id.is_empty() && pin_index(&ids, &id).is_none() {
            ids.push(id);
        }
    }
    ids
}

/// The pins until someone edits them: a terminal, a browser and the
/// file manager, the first installed of each.
fn default_pins(installed: impl Fn(&str) -> bool) -> Vec<String> {
    let kinds: [&[&str]; 3] = [
        &["kuma-term", "kitty", "org.wezfurlong.wezterm"],
        &[
            "app.zen_browser.zen",
            "firefox",
            "org.chromium.Chromium",
            "chromium",
        ],
        &["kuma-files"],
    ];
    kinds
        .iter()
        .filter_map(|ids| ids.iter().find(|id| installed(id)))
        .map(|id| id.to_string())
        .collect()
}

/// One choice from a list, such as a bar width: a value this version
/// does not know (a newer shell wrote it) falls back to the default for
/// that setting alone, instead of failing the whole file (#201).
fn choice<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    let value = toml::Value::deserialize(deserializer)?;
    match T::deserialize(value.clone()) {
        Ok(known) => Ok(known),
        Err(err) => {
            log::warn!(
                "config: {value} is not a choice this version knows, using the default: {err}"
            );
            Ok(T::default())
        }
    }
}

/// The config file as it was read: the file's own table, and what this
/// version made of it. A save writes only what changed between that and
/// the running settings, over the file's own table, so settings and
/// choices a newer version wrote survive an older one (#201).
#[derive(Clone, Debug, Default)]
struct Loaded {
    file: toml::Table,
    understood: toml::Table,
}

/// The snapshot never makes two settings unequal: it is how the file
/// was, not what the settings are.
impl PartialEq for Loaded {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

/// `file` with the changes from `understood` to `now`: a key the
/// running settings changed or added takes the new value, one they
/// dropped goes, and every other key keeps the file's own value. Arrays
/// are single values: a changed widget list is written whole.
fn merge_changes(file: &toml::Table, understood: &toml::Table, now: &toml::Table) -> toml::Table {
    use toml::Value;
    let mut merged = file.clone();
    for key in understood.keys().chain(now.keys()) {
        match (understood.get(key), now.get(key)) {
            (Some(before), Some(after)) if before == after => {}
            (Some(Value::Table(before)), Some(Value::Table(after))) => {
                let inner = match file.get(key) {
                    Some(Value::Table(inner)) => inner.clone(),
                    _ => toml::Table::new(),
                };
                merged.insert(
                    key.clone(),
                    Value::Table(merge_changes(&inner, before, after)),
                );
            }
            (_, Some(after)) => {
                merged.insert(key.clone(), after.clone());
            }
            (Some(_), None) => {
                merged.remove(key);
            }
            (None, None) => {}
        }
    }
    merged
}

impl Default for Settings {
    fn default() -> Self {
        fn widget(kind: WidgetKind) -> WidgetConfig {
            WidgetConfig {
                kind: WidgetRef::Builtin(kind),
                mode: WidgetMode::default(),
            }
        }
        fn icon(kind: WidgetKind) -> WidgetConfig {
            WidgetConfig {
                kind: WidgetRef::Builtin(kind),
                mode: WidgetMode::Icon,
            }
        }
        // The shipped arrangement: apps and workspaces on the left, the
        // clock alone in the center, and the status cluster on the right
        // (tray, notifications, volume, internet, battery), the button
        // after it as the bar's last element. Simple and fully
        // functional out of the box; a user's first settings commit
        // takes over from there.
        Self {
            bar: BarConfig {
                height: 32.0,
                offset_top: 0.0,
                quick_settings: true,
                attach_panels: true,
                width: BarWidth::TwoThirds,
                align: BarAlign::Center,
                position: BarPosition::Top,
                radius: BarRadius::Xl,
                corners: CornerRounding {
                    top_left: false,
                    top_right: false,
                    ..CornerRounding::default()
                },
                left: vec![icon(WidgetKind::Apps), widget(WidgetKind::Workspaces)],
                center: vec![WidgetConfig {
                    kind: WidgetRef::Builtin(WidgetKind::Clock),
                    mode: WidgetMode::DateTime,
                }],
                right: vec![
                    icon(WidgetKind::Tray),
                    icon(WidgetKind::Notifications),
                    icon(WidgetKind::Volume),
                    icon(WidgetKind::Internet),
                    icon(WidgetKind::Battery),
                    icon(WidgetKind::Updates),
                ],
            },
            background: BackgroundConfig::default(),
            theme: ThemeConfig::default(),
            night_light: NightLightConfig::default(),
            notifications: NotificationSettings::default(),
            dock: DockSettings::default(),
            launcher: LauncherSettings::default(),
            idle: IdleSettings::default(),
            clock: ClockSettings::default(),
            sysinfo: SysInfoSettings::default(),
            weather: WeatherConfig::default(),
            workspaces: WorkspaceSettings::default(),
            loaded: Loaded::default(),
        }
    }
}

fn config_path() -> PathBuf {
    kuma_platform::xdg::config_dir()
        .join("kuma-shell")
        .join("config.toml")
}

/// Whether there is no config at all, as on a new account. A link to
/// nothing is a config that cannot be read.
fn is_missing(path: &std::path::Path) -> bool {
    fs::symlink_metadata(path).is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound)
}

/// Copy an unparsable config beside itself under a name that keeps the
/// bytes reachable: `config.toml.invalid-<unix-secs>`. None means the
/// file does not exist (a first boot has nothing to back up) or could
/// not be read at all.
fn backup_unreadable_config(path: &std::path::Path) -> Option<PathBuf> {
    let bytes = fs::read(path).ok()?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    let backup = path.with_extension(format!("toml.invalid-{stamp}"));
    fs::write(&backup, bytes).ok()?;
    Some(backup)
}

impl Settings {
    pub fn load() -> Settings {
        if is_missing(&config_path()) {
            log::info!("no config yet, using defaults");
            return Settings::default();
        }
        match Settings::try_load() {
            Ok(settings) => settings,
            Err(err) => {
                // the file's bytes are the one record of the user's
                // config, and the next commit writes defaults over
                // them (this boot has nothing honest to preserve).
                // Back the unreadable file up beside itself first, so
                // a torn write or a bad hand edit costs a look at the
                // backup, never the bar layout.
                let path = config_path();
                match backup_unreadable_config(&path) {
                    Some(backup) => error!(
                        "loading config from {path:?} failed, using defaults; the unreadable file is backed up at {backup:?}: {err:#}"
                    ),
                    None => error!(
                        "loading config from {path:?} failed, using defaults (no backup made: the file could not be read): {err:#}"
                    ),
                }
                Settings::default()
            }
        }
    }

    /// The config read and parsed, errors surfaced: the boot path
    /// defaults past them, and `reload` refuses on them (an unparsable
    /// file is the user's hand edit mid-flight, never a reason to
    /// write defaults over it).
    pub fn try_load() -> anyhow::Result<Settings> {
        Settings::from_text(&fs::read_to_string(config_path()).map_err(anyhow::Error::msg)?)
    }

    /// A config file's text, read. It keeps the file's own table, so a
    /// save changes only what changed (`to_text`).
    fn from_text(text: &str) -> anyhow::Result<Settings> {
        let file: toml::Table = toml::from_str(text).map_err(anyhow::Error::msg)?;
        let mut settings: Settings = toml::Value::Table(file.clone())
            .try_into()
            .map_err(anyhow::Error::msg)?;
        settings.clamp_modes();
        settings.dock.adopt_old_pins();
        settings.part_edges();
        // after the adjustments: what this version made of the file is
        // what a save compares against, so an adjustment alone never
        // rewrites the user's record
        let understood = settings.table()?;
        settings.loaded = Loaded { file, understood };
        Ok(settings)
    }

    fn table(&self) -> anyhow::Result<toml::Table> {
        match toml::Value::try_from(self).map_err(anyhow::Error::msg)? {
            toml::Value::Table(table) => Ok(table),
            other => anyhow::bail!("settings serialized as {}, not a table", other.type_str()),
        }
    }

    /// The file a save writes, as a table and as text: the file as it
    /// was read, with the changes made since. Settings and choices this
    /// version does not know stay as the file had them.
    fn merged(&self) -> anyhow::Result<(toml::Table, String)> {
        let merged = merge_changes(&self.loaded.file, &self.loaded.understood, &self.table()?);
        let text = toml::to_string_pretty(&merged).map_err(anyhow::Error::msg)?;
        Ok((merged, text))
    }

    /// After a save: what it wrote is the file now. Without this, a later
    /// save would compare against the file as it was read, and changing a
    /// setting back would put a newer version's value back too.
    fn saved_as(&mut self, file: toml::Table) -> anyhow::Result<()> {
        let understood = self.table()?;
        self.loaded = Loaded { file, understood };
        Ok(())
    }

    /// The built-in kinds placed on the bar, first seen, all sections.
    /// The sysmon poll gates its expensive passes on this: a pass
    /// feeding no placed widget is subprocess work for nobody.
    /// Whether the quick settings button ends the bar. The Status widget opens the same
    /// panel, so the button makes way for it.
    pub fn shows_quick_settings(&self) -> bool {
        self.bar.quick_settings && !self.placed_builtin_kinds().contains(&WidgetKind::Status)
    }

    /// Whether a System widget always shows its numbers.
    pub fn system_numbers(&self) -> bool {
        SECTIONS.iter().any(|&section| {
            self.widgets(section).iter().any(|widget| {
                widget.kind == WidgetRef::Builtin(WidgetKind::System)
                    && widget.mode != WidgetMode::Icon
            })
        })
    }

    pub fn placed_builtin_kinds(&self) -> Vec<WidgetKind> {
        let mut kinds: Vec<WidgetKind> = Vec::new();
        for config in self
            .bar
            .left
            .iter()
            .chain(&self.bar.center)
            .chain(&self.bar.right)
        {
            if let Some(kind) = config.kind.builtin()
                && !kinds.contains(&kind)
            {
                kinds.push(kind);
            }
        }
        kinds
    }

    /// What the dock's surface is made for.
    pub fn dock_shape(&self) -> crate::dock_layout::Shape {
        crate::dock_layout::Shape {
            position: self.dock.position,
            size: self.dock.size,
            auto_hide: self.dock.auto_hide,
            attached: self.bar.attach_panels,
        }
    }

    /// Keep the bar and the dock on different edges. The dock is the one
    /// that moves; while it is off, it has nothing to move away from.
    fn part_edges(&mut self) {
        if self.dock.enabled && self.dock.position.is_bars(self.bar.position) {
            self.dock.position = self.dock.position.opposite();
        }
    }

    /// Every placement's mode must be one its widget offers: a config
    /// can name a mode a widget does not have (the clock once offered
    /// icon+text, a config can be carried between machines). Clamped
    /// in memory only; the file stays the untouched record.
    fn clamp_modes(&mut self) {
        for section in SECTIONS {
            for widget in self.widgets_mut(section) {
                if let WidgetRef::Builtin(kind) = widget.kind
                    && !kind.modes().contains(&widget.mode)
                {
                    widget.mode = kind.default_mode();
                }
            }
        }
    }

    pub fn save(&mut self) {
        let path = config_path();
        if let Some(parent) = path.parent()
            && let Err(err) = fs::create_dir_all(parent)
        {
            error!("creating config directory failed: {err:#}");
            return;
        }
        match self.merged() {
            Ok((merged, text)) => {
                // one atomic rename: a crash or power loss mid-write
                // must tear the temp file, never the user's whole
                // config (a torn config.toml loads as defaults, and
                // the next save would seal the loss)
                match kuma_platform::files::write_atomic(&path, text.as_bytes()) {
                    Ok(()) => {
                        if let Err(err) = self.saved_as(merged) {
                            error!("remembering the saved config failed: {err:#}");
                        }
                    }
                    Err(err) => error!("writing config to {:?} failed: {err:#}", path),
                }
            }
            Err(err) => error!("serializing config failed: {err:#}"),
        }
    }

    pub fn widgets(&self, section: Section) -> &[WidgetConfig] {
        match section {
            Section::Left => &self.bar.left,
            Section::Center => &self.bar.center,
            Section::Right => &self.bar.right,
        }
    }

    fn widgets_mut(&mut self, section: Section) -> &mut Vec<WidgetConfig> {
        match section {
            Section::Left => &mut self.bar.left,
            Section::Center => &mut self.bar.center,
            Section::Right => &mut self.bar.right,
        }
    }

    /// The one commit ritual: every mutator persists and notifies here.
    /// Callers never call notify.
    fn commit(&mut self, cx: &mut Context<Self>) {
        self.save();
        cx.notify();
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        match Settings::try_load() {
            Ok(settings) => {
                *self = settings;
                self.commit(cx);
            }
            Err(err) => {
                // the file fails to parse (a hand edit with a typo,
                // most likely): the running settings stay, and the
                // file keeps its bytes. Writing defaults here would
                // destroy the user's config at the one moment the
                // on-disk record matters
                error!("reloading config failed, keeping the running settings: {err:#}");
                cx.notify();
            }
        }
    }

    pub fn set_mode(
        &mut self,
        section: Section,
        index: usize,
        mode: WidgetMode,
        cx: &mut Context<Self>,
    ) {
        if let Some(widget) = self.widgets_mut(section).get_mut(index) {
            widget.mode = mode;
        }
        self.commit(cx);
    }

    /// Move a widget between (or within) sections: the drag-and-drop
    /// seam. `to_index` is insert-before semantics: dropping onto a
    /// chip lands the dragged widget at that chip's position.
    pub fn move_widget(
        &mut self,
        from: Section,
        index: usize,
        to: Section,
        to_index: usize,
        cx: &mut Context<Self>,
    ) {
        if self.move_widget_impl(from, index, to, to_index) {
            self.commit(cx);
        }
    }

    fn move_widget_impl(
        &mut self,
        from: Section,
        index: usize,
        to: Section,
        to_index: usize,
    ) -> bool {
        if index >= self.widgets(from).len() {
            return false;
        }
        // dropping on yourself, or just after yourself, is no move
        if from == to && (index == to_index || index + 1 == to_index) {
            return false;
        }
        let widget = self.widgets_mut(from).remove(index);
        // the removal slides same-section insertions left by one
        let to_index = if from == to && index < to_index {
            to_index - 1
        } else {
            to_index
        };
        let target = self.widgets_mut(to);
        target.insert(to_index.min(target.len()), widget);
        true
    }

    pub fn remove(&mut self, section: Section, index: usize, cx: &mut Context<Self>) {
        if self.remove_impl(section, index) {
            self.commit(cx);
        }
    }

    fn remove_impl(&mut self, section: Section, index: usize) -> bool {
        if index < self.widgets(section).len() {
            self.widgets_mut(section).remove(index);
            return true;
        }
        false
    }

    /// Add a widget at the end of a section, unless it is on the bar.
    pub fn add(&mut self, kind: WidgetRef, section: Section, cx: &mut Context<Self>) {
        if self.add_impl(kind, section) {
            self.commit(cx);
        }
    }

    fn add_impl(&mut self, kind: WidgetRef, section: Section) -> bool {
        if self.is_present(&kind) {
            return false;
        }
        let mode = match kind {
            WidgetRef::Builtin(builtin) => builtin.default_mode(),
            WidgetRef::Custom(_) => WidgetMode::default(),
        };
        self.widgets_mut(section).push(WidgetConfig { kind, mode });
        true
    }

    pub fn is_present(&self, kind: &WidgetRef) -> bool {
        SECTIONS.iter().any(|&section| {
            self.widgets(section)
                .iter()
                .any(|widget| widget.kind == *kind)
        })
    }

    /// Drop the placements of custom widgets whose folders just went (the
    /// runner calls this when discovery loses one). Only those: a name
    /// nobody has seen may be a newer version's own widget (#182).
    pub fn prune_custom(&mut self, gone: &[String], cx: &mut Context<Self>) {
        if self.prune_custom_impl(gone) {
            self.commit(cx);
        }
    }

    fn prune_custom_impl(&mut self, gone: &[String]) -> bool {
        let mut changed = false;
        for section in SECTIONS {
            let before = self.widgets(section).len();
            self.widgets_mut(section)
                .retain(|placement| match &placement.kind {
                    WidgetRef::Custom(id) => !gone.contains(id),
                    WidgetRef::Builtin(_) => true,
                });
            changed |= self.widgets(section).len() != before;
        }
        changed
    }

    pub fn missing_kinds(&self) -> Vec<WidgetKind> {
        WIDGETS
            .iter()
            .map(|spec| spec.kind)
            .filter(|kind| !self.is_present(&WidgetRef::Builtin(*kind)))
            .collect()
    }

    /// Where a placement sits on the bar, if it does: the widgets page's
    /// enabled rows consult this for their mode control.
    pub fn position(&self, kind: &WidgetRef) -> Option<(Section, usize)> {
        SECTIONS.iter().find_map(|&section| {
            self.widgets(section)
                .iter()
                .position(|widget| widget.kind == *kind)
                .map(|index| (section, index))
        })
    }
    pub fn set_height(&mut self, height: f32, cx: &mut Context<Self>) {
        self.bar.height = height;
        self.commit(cx);
    }

    pub fn set_offset_top(&mut self, offset: f32, cx: &mut Context<Self>) {
        self.bar.offset_top = offset;
        self.commit(cx);
    }

    pub fn set_twelve_hour(&mut self, on: bool, cx: &mut Context<Self>) {
        self.clock.twelve_hour = on;
        self.commit(cx);
    }

    pub fn toggle_attach_panels(&mut self, cx: &mut Context<Self>) {
        self.bar.attach_panels = !self.bar.attach_panels;
        self.commit(cx);
    }

    pub fn toggle_quick_settings(&mut self, cx: &mut Context<Self>) {
        self.bar.quick_settings = !self.bar.quick_settings;
        self.commit(cx);
    }

    pub fn toggle_search_settings(&mut self, cx: &mut Context<Self>) {
        self.launcher.settings = !self.launcher.settings;
        self.commit(cx);
    }

    pub fn set_width(&mut self, width: BarWidth, cx: &mut Context<Self>) {
        self.bar.width = width;
        self.commit(cx);
    }

    pub fn set_align(&mut self, align: BarAlign, cx: &mut Context<Self>) {
        self.bar.align = align;
        self.commit(cx);
    }

    pub fn set_position(&mut self, position: BarPosition, cx: &mut Context<Self>) {
        self.bar.position = position;
        self.part_edges();
        self.commit(cx);
    }

    pub fn set_radius(&mut self, radius: BarRadius, cx: &mut Context<Self>) {
        self.bar.radius = radius;
        self.commit(cx);
    }

    pub fn toggle_corner(&mut self, corner: Corner, cx: &mut Context<Self>) {
        let corners = &mut self.bar.corners;
        match corner {
            Corner::TopLeft => corners.top_left = !corners.top_left,
            Corner::TopRight => corners.top_right = !corners.top_right,
            Corner::BottomLeft => corners.bottom_left = !corners.bottom_left,
            Corner::BottomRight => corners.bottom_right = !corners.bottom_right,
        }
        self.commit(cx);
    }

    pub fn set_background(&mut self, name: String, cx: &mut Context<Self>) {
        self.background.current = name;
        self.commit(cx);
        self.refresh_theme(cx);
    }

    pub fn set_theme_derived(&mut self, derived: bool, cx: &mut Context<Self>) {
        self.theme.wallpaper_derived = derived;
        self.commit(cx);
        self.refresh_theme(cx);
    }

    /// The derivation's flavor. Stored even while wallpaper-derived
    /// theming is off (the choice waits for the flag to come back);
    /// a no-op re-derivation is harmless.
    pub fn set_theme_flavor(&mut self, flavor: crate::palette::Flavor, cx: &mut Context<Self>) {
        if self.theme.flavor == flavor {
            return;
        }
        self.theme.flavor = flavor;
        self.commit(cx);
        self.refresh_theme(cx);
    }

    pub fn set_night_light_enabled(&mut self, on: bool, cx: &mut Context<Self>) {
        self.night_light.enabled = on;
        self.commit(cx);
    }

    pub fn set_night_light_kelvin(&mut self, kelvin: u32, cx: &mut Context<Self>) {
        self.night_light.kelvin = kelvin.clamp(2500, 6500);
        self.commit(cx);
    }

    /// Show a temperature without saving it, while its slider moves.
    pub fn preview_night_light_kelvin(&mut self, kelvin: u32, cx: &mut Context<Self>) {
        self.night_light.kelvin = kelvin.clamp(2500, 6500);
        cx.notify();
    }

    /// Set the window ends as given. One end without the other is
    /// stored but stays inactive (window() needs both); an empty
    /// commit clears just the edited end.
    pub fn set_night_light_window(
        &mut self,
        start: Option<String>,
        end: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.night_light.window_start = start;
        self.night_light.window_end = end;
        self.commit(cx);
    }

    /// The window card's Always/Scheduled switch. The schema already
    /// reads a missing window as "tint whenever enabled", so Always is
    /// the empty window; Scheduled without a stored window (a fresh
    /// config, or a return from Always) lands on the default
    /// evening span. The remember-the-times-you-left job belongs to
    /// the settings view; this only writes what the config says.
    pub fn set_night_light_scheduled(&mut self, scheduled: bool, cx: &mut Context<Self>) {
        let (start, end) = self.night_light.resolve_scheduled_window(scheduled);
        self.set_night_light_window(start, end, cx);
    }

    /// Re-derive the palette from the current wallpaper when
    /// wallpaper-derived theming is on: decode, seed, generate, swap
    /// the live theme. A failure at any step keeps the previous
    /// palette (the defaults ultimately backstop); turning the flag
    /// off restores the constants outright. Surfaces pick the swap up
    /// on their next render.
    pub fn refresh_theme(&self, cx: &mut Context<Self>) {
        if !self.theme.wallpaper_derived {
            crate::theme::set_current(crate::theme::Theme::default());
            self.publish_palette();
            return;
        }
        let path = self.background.current_path();
        let flavor = self.theme.flavor;
        cx.spawn(async move |this, cx| {
            let derived = cx
                .background_executor()
                .spawn(async move {
                    crate::imaging::decode_sampled(&path)
                        .map(|sample| crate::palette::palette(&sample, flavor))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(theme) = derived {
                    crate::theme::set_current(theme);
                }
                this.publish_palette();
                cx.notify();
            });
        })
        .detach();
    }

    /// Publish the live palette for session neighbors (kuma-files and
    /// friends): a key=value file in the runtime dir, written
    /// atomically so a reader never sees a half file. Absent or
    /// unreadable on either side is fine; the built-ins backstop.
    pub fn publish_palette(&self) {
        let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") else {
            return;
        };
        let dir = PathBuf::from(runtime).join("kuma-shell");
        if let Err(err) = std::fs::create_dir_all(&dir) {
            log::error!("palette dir: {err}");
            return;
        }
        let theme = crate::theme::current();
        if let Err(err) = kuma_platform::files::write_atomic(
            &dir.join("palette"),
            crate::theme::palette_text(&theme).as_bytes(),
        ) {
            log::error!("palette write: {err}");
        }
    }

    pub fn set_background_rotate(&mut self, minutes: u32, cx: &mut Context<Self>) {
        self.background.rotate_minutes = minutes;
        self.commit(cx);
    }

    pub fn set_background_folder(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        self.background.folder = folder;
        self.background.current = "default".to_string();
        self.commit(cx);
        self.refresh_theme(cx);
    }

    pub fn set_notifications_dnd(&mut self, dnd: bool, cx: &mut Context<Self>) {
        self.notifications.dnd = dnd;
        self.commit(cx);
    }

    pub fn set_quiet_hours(&mut self, from: Option<u8>, to: Option<u8>, cx: &mut Context<Self>) {
        self.notifications.quiet_from = from;
        self.notifications.quiet_to = to;
        self.commit(cx);
    }

    pub fn set_quiet_urgent(&mut self, urgent: bool, cx: &mut Context<Self>) {
        self.notifications.quiet_urgent = urgent;
        self.commit(cx);
    }

    pub fn set_dock_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.dock.enabled = enabled;
        self.part_edges();
        self.commit(cx);
    }

    pub fn set_dock_size(&mut self, size: DockSize, cx: &mut Context<Self>) {
        self.dock.size = size;
        self.commit(cx);
    }

    pub fn set_dock_auto_hide(&mut self, auto_hide: bool, cx: &mut Context<Self>) {
        self.dock.auto_hide = auto_hide;
        self.commit(cx);
    }

    pub fn set_dock_this_workspace(&mut self, this_workspace: bool, cx: &mut Context<Self>) {
        self.dock.this_workspace = this_workspace;
        self.commit(cx);
    }

    /// None is every screen.
    pub fn set_dock_screens(&mut self, screens: Option<Vec<String>>, cx: &mut Context<Self>) {
        self.dock.screens = screens;
        self.commit(cx);
    }

    pub fn toggle_dock_screen(
        &mut self,
        screen: &str,
        connected: &[String],
        cx: &mut Context<Self>,
    ) {
        if self.dock.toggle_screen(screen, connected) {
            self.commit(cx);
        }
    }

    pub fn set_dock_launcher(&mut self, launcher: bool, cx: &mut Context<Self>) {
        self.dock.launcher = launcher;
        self.commit(cx);
    }

    /// The bar's edge is taken: choosing it does nothing.
    pub fn set_dock_position(&mut self, position: DockPosition, cx: &mut Context<Self>) {
        if position.is_bars(self.bar.position) {
            return;
        }
        self.dock.position = position;
        self.commit(cx);
    }

    pub fn set_idle_lock_timeout(&mut self, seconds: u64, cx: &mut Context<Self>) {
        self.idle.lock_timeout = seconds;
        self.commit(cx);
    }

    pub fn set_idle_screen_off_timeout(&mut self, seconds: u64, cx: &mut Context<Self>) {
        self.idle.screen_off_timeout = seconds;
        self.commit(cx);
    }

    pub fn set_idle_lock_before_suspend(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.idle.lock_before_suspend = enabled;
        self.commit(cx);
    }

    /// The weather location: the query text and its resolved match
    /// land together, so a stale label never outlives its coordinates.
    /// A cleared query drops the resolve too.
    pub fn set_weather_location(
        &mut self,
        query: String,
        resolved: Option<ResolvedLocation>,
        cx: &mut Context<Self>,
    ) {
        self.weather.query = query;
        self.weather.resolved = resolved;
        self.commit(cx);
    }

    pub fn set_weather_fahrenheit(&mut self, fahrenheit: bool, cx: &mut Context<Self>) {
        self.weather.fahrenheit = fahrenheit;
        self.commit(cx);
    }

    /// Pin an app at the end. `shown` is the pins on show (see
    /// [`DockSettings::shown_pins`]), here and below.
    /// The workspace an app opens on, if one was chosen. Case never
    /// matters, as with pins.
    pub fn app_workspace(&self, id: &str) -> Option<&WorkspacePick> {
        self.dock
            .workspaces
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(id))
            .map(|(_, pick)| pick)
    }

    /// Choose the workspace an app opens on, or None for wherever you
    /// are.
    pub fn set_app_workspace(
        &mut self,
        id: &str,
        pick: Option<WorkspacePick>,
        cx: &mut Context<Self>,
    ) {
        let before = self.dock.workspaces.clone();
        self.dock
            .workspaces
            .retain(|key, _| !key.eq_ignore_ascii_case(id));
        if let Some(pick) = pick {
            self.dock.workspaces.insert(id.to_string(), pick);
        }
        if self.dock.workspaces != before {
            self.commit(cx);
        }
    }

    /// The icon a named workspace wears, by its key. Case never
    /// matters, as niri's names don't.
    pub fn workspace_icon(&self, name: &str) -> Option<&str> {
        self.workspaces
            .icons
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, icon)| icon.as_str())
    }

    /// Whether a named workspace shows only its icon on the bar.
    pub fn workspace_icon_only(&self, name: &str) -> bool {
        self.workspaces
            .icon_only
            .iter()
            .any(|only| only.eq_ignore_ascii_case(name))
    }

    /// A workspace was named, renamed or lost its name: `old` is the
    /// name it had and `new` the one it has now. The icon, and whether
    /// the bar shows only the icon, go with the new name, or nowhere
    /// when there is none.
    pub fn name_workspace_icon(
        &mut self,
        old: Option<&str>,
        new: Option<&str>,
        icon: Option<&str>,
        icon_only: bool,
        cx: &mut Context<Self>,
    ) {
        if name_icon_in(&mut self.workspaces, old, new, icon, icon_only) {
            self.commit(cx);
        }
    }

    /// How the workspaces widget shows its buttons: the first one
    /// placed on the bar, as the card can't tell which bar it is under.
    pub fn workspaces_mode(&self) -> Option<WidgetMode> {
        self.bar
            .left
            .iter()
            .chain(&self.bar.center)
            .chain(&self.bar.right)
            .find(|config| config.kind.builtin() == Some(WidgetKind::Workspaces))
            .map(|config| config.mode)
    }

    /// Every app that opens on `from` opens on `to` from now on: a
    /// workspace got a name, or a new one.
    pub fn follow_workspace(
        &mut self,
        from: &WorkspacePick,
        to: &WorkspacePick,
        apps: &[String],
        cx: &mut Context<Self>,
    ) {
        let mut changed = false;
        for (id, pick) in &mut self.dock.workspaces {
            if pick == from && apps.iter().any(|app| app.eq_ignore_ascii_case(id)) {
                *pick = to.clone();
                changed = true;
            }
        }
        if changed {
            self.commit(cx);
        }
    }

    pub fn dock_pin(&mut self, id: &str, shown: &[String], cx: &mut Context<Self>) {
        let pin = |pins: &mut Vec<String>| {
            if pin_index(pins, id).is_none() {
                pins.push(id.to_string());
            }
        };
        if self.dock.edit_pins(shown, pin) {
            self.commit(cx);
        }
    }

    pub fn dock_unpin(&mut self, id: &str, shown: &[String], cx: &mut Context<Self>) {
        if self.dock.edit_pins(shown, |pins| {
            pins.retain(|pin| !pin.eq_ignore_ascii_case(id))
        }) {
            self.commit(cx);
        }
    }

    /// Put an app at a place among the pins, pinning it if it is not.
    pub fn dock_place(&mut self, id: &str, place: usize, shown: &[String], cx: &mut Context<Self>) {
        if self
            .dock
            .edit_pins(shown, |pins| place_pin(pins, id, place))
        {
            self.commit(cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // #201: a config written by a newer shell, read by this one
    const NEWER: &str = "[bar]\nheight = 40.0\nwidth = \"two_fifths\"\nfuture_knob = 3\n\n[[bar.left]]\nkind = \"clock\"\nmode = \"sideways\"\n\n[dock]\nsize = \"huge\"\nenabled = true\n\n[future_section]\nanswer = \"yes\"\n";

    #[test]
    fn an_unknown_choice_falls_back_alone() {
        let settings = Settings::from_text(NEWER).expect("a newer config still loads");
        assert_eq!(settings.bar.height, 40.0, "the rest of the file is kept");
        assert_eq!(settings.bar.width, BarWidth::default());
        assert_eq!(settings.dock.size, DockSize::default());
        assert!(settings.dock.enabled);
        assert!(
            WidgetKind::Clock
                .modes()
                .contains(&settings.bar.left[0].mode)
        );
    }

    #[test]
    fn app_workspaces_keep_names_and_numbers() {
        let text =
            "[dock.workspaces]\nfirefox = \"Web\"\nkuma-term = 3\nodd = true\nblank = \"\"\n";
        let mut settings = Settings::from_text(text).expect("loads");
        assert_eq!(
            settings.app_workspace("Firefox"),
            Some(&WorkspacePick::Name("Web".into()))
        );
        assert_eq!(
            settings.app_workspace("kuma-term"),
            Some(&WorkspacePick::Number(3))
        );
        // what this version can't read is left out, not the file
        assert_eq!(settings.dock.workspaces.len(), 2);
        settings.dock.workspaces.remove("firefox");
        let dock = saved(&settings)["dock"]["workspaces"].clone();
        assert_eq!(dock.get("kuma-term"), Some(&toml::Value::Integer(3)));
        assert!(dock.get("firefox").is_none());
    }

    fn saved(settings: &Settings) -> toml::Table {
        toml::from_str(&settings.merged().unwrap().1).unwrap()
    }

    #[test]
    fn a_workspace_icon_goes_with_its_name() {
        let text = "[workspaces]\nlayout = \"rows\"\nicon_only = [\"Dev\", 4]\n\n[workspaces.icons]\nDev = \"code\"\nWeb = \"rocket\"\nodd = 3\n";
        let mut settings = Settings::from_text(text).expect("loads");
        assert_eq!(settings.workspace_icon("dev"), Some("code"));
        assert!(settings.workspace_icon_only("DEV"));
        assert!(!settings.workspace_icon_only("Web"));
        // a newer version's icon is kept, though this one can't draw it
        assert_eq!(settings.workspace_icon("Web"), Some("rocket"));
        assert_eq!(settings.workspaces.icons.len(), 2);
        assert_eq!(settings.workspaces.icon_only, ["Dev"]);

        let workspaces = &mut settings.workspaces;
        // a rename takes it along, and only one name ever has it
        assert!(name_icon_in(
            workspaces,
            Some("dev"),
            Some("Code"),
            Some("code"),
            true
        ));
        assert!(!name_icon_in(
            workspaces,
            Some("Code"),
            Some("Code"),
            Some("code"),
            true
        ));
        assert_eq!(settings.workspace_icon("code"), Some("code"));
        assert!(settings.workspace_icon_only("Code"));
        assert_eq!(settings.workspace_icon("Dev"), None);
        assert!(!settings.workspace_icon_only("Dev"));
        let saved_now = saved(&settings);
        assert_eq!(
            saved_now["workspaces"]["icons"]["Code"].as_str(),
            Some("code")
        );
        assert!(saved_now["workspaces"]["icons"].get("Dev").is_none());
        assert_eq!(
            saved_now["workspaces"]["icon_only"][0].as_str(),
            Some("Code")
        );

        // the name shows again
        let workspaces = &mut settings.workspaces;
        assert!(name_icon_in(
            workspaces,
            Some("Code"),
            Some("Code"),
            Some("code"),
            false
        ));
        assert!(!settings.workspace_icon_only("Code"));

        // a name removed takes its icon, and what a newer version keeps
        // beside the icons stays
        let workspaces = &mut settings.workspaces;
        assert!(name_icon_in(
            workspaces,
            Some("Code"),
            None,
            Some("code"),
            true
        ));
        assert!(name_icon_in(
            workspaces,
            Some("Web"),
            Some("Web"),
            None,
            true
        ));
        assert!(settings.workspaces.icons.is_empty());
        assert!(settings.workspaces.icon_only.is_empty());
        let saved_now = saved(&settings);
        assert_eq!(saved_now["workspaces"]["layout"].as_str(), Some("rows"));
        assert!(saved_now["workspaces"].get("icons").is_none());
        assert!(saved_now["workspaces"].get("icon_only").is_none());

        // a file without icons gains no section
        let plain = Settings::from_text("").expect("loads");
        assert!(saved(&plain).get("workspaces").is_none());
    }

    #[test]
    fn a_save_keeps_what_this_version_does_not_know() {
        let mut settings = Settings::from_text(NEWER).unwrap();
        settings.bar.height = 36.0;
        let saved = saved(&settings);
        assert_eq!(saved["bar"]["height"].as_float(), Some(36.0));
        assert_eq!(saved["bar"]["width"].as_str(), Some("two_fifths"));
        assert_eq!(saved["bar"]["future_knob"].as_integer(), Some(3));
        assert_eq!(saved["bar"]["left"][0]["mode"].as_str(), Some("sideways"));
        assert_eq!(saved["dock"]["size"].as_str(), Some("huge"));
        assert_eq!(saved["future_section"]["answer"].as_str(), Some("yes"));
    }

    #[test]
    fn a_save_with_no_changes_rewrites_nothing() {
        let settings = Settings::from_text(NEWER).unwrap();
        let file: toml::Table = toml::from_str(NEWER).unwrap();
        assert_eq!(saved(&settings), file);
    }

    #[test]
    fn a_changed_choice_is_written() {
        let mut settings = Settings::from_text(NEWER).unwrap();
        settings.bar.width = BarWidth::Half;
        settings.dock.size = DockSize::Large;
        let saved = saved(&settings);
        assert_eq!(saved["bar"]["width"].as_str(), Some("half"));
        assert_eq!(saved["dock"]["size"].as_str(), Some("large"));
        assert_eq!(saved["bar"]["future_knob"].as_integer(), Some(3));
    }

    #[test]
    fn a_changed_widget_list_is_written_whole() {
        let mut settings = Settings::from_text(NEWER).unwrap();
        settings.bar.left.push(WidgetConfig {
            kind: WidgetRef::Builtin(WidgetKind::Volume),
            mode: WidgetMode::Icon,
        });
        let saved = saved(&settings);
        let left = saved["bar"]["left"].as_array().unwrap();
        assert_eq!(left.len(), 2);
        assert_ne!(
            left[0]["mode"].as_str(),
            Some("sideways"),
            "the list is this version's now"
        );
    }

    #[test]
    fn a_config_from_v0_3_still_loads() {
        let text = include_str!("../testdata/config-v0.3.0.toml");
        let settings = Settings::from_text(text).unwrap();
        // two things read another way: the dock's old list of files, and
        // the clock, which has had modes of its own since v0.5.0
        assert_eq!(settings.dock.pins, Some(vec!["firefox".to_string()]));
        assert_eq!(settings.bar.center[0].mode, WidgetMode::DateTime);
        // everything else means what it meant: nothing is left unread
        let mut file: toml::Table = toml::from_str(text).unwrap();
        file["dock"].as_table_mut().unwrap().remove("pinned");
        file["bar"].as_table_mut().unwrap().remove("center");
        assert_read(&file, &settings.table().unwrap(), "");
    }

    /// The format 1.0 promises to keep reading. A setting renamed,
    /// dropped or given other values fails here: read the old one too.
    #[test]
    fn every_setting_of_v0_17_is_still_read() {
        let text = include_str!("../testdata/config-v0.17.0.toml");
        let settings = Settings::from_text(text).unwrap();
        let file: toml::Table = toml::from_str(text).unwrap();
        assert_read(&file, &settings.table().unwrap(), "");
        assert_eq!(saved(&settings), file);
    }

    /// The same for v0.19.0, which added the workspace each app opens
    /// on and the workspaces' icons: the newest format 1.0 promises.
    #[test]
    fn every_setting_of_v0_19_is_still_read() {
        let text = include_str!("../testdata/config-v0.19.0.toml");
        let settings = Settings::from_text(text).unwrap();
        assert_eq!(
            settings.dock.workspaces.get("firefox"),
            Some(&WorkspacePick::Name("Web".into()))
        );
        assert_eq!(settings.workspaces.icon_only, vec!["Web".to_string()]);
        let file: toml::Table = toml::from_str(text).unwrap();
        assert_read(&file, &settings.table().unwrap(), "");
        assert_eq!(saved(&settings), file);
    }

    fn assert_read(file: &toml::Table, read: &toml::Table, at: &str) {
        for (key, value) in file {
            let name = format!("{at}{key}");
            match (value, read.get(key)) {
                (toml::Value::Table(file), Some(toml::Value::Table(read))) => {
                    assert_read(file, read, &format!("{name}."))
                }
                (value, read) => assert_eq!(read, Some(value), "{name}"),
            }
        }
    }

    /// Every choice in the file, swapped for one no version knows: the
    /// rest of the file still loads, and a save keeps the odd one out.
    #[test]
    fn no_unknown_choice_fails_the_file() {
        fn texts(table: &toml::Table, at: &[String], out: &mut Vec<Vec<String>>) {
            for (key, value) in table {
                let mut path = at.to_vec();
                path.push(key.clone());
                match value {
                    toml::Value::String(_) => out.push(path),
                    toml::Value::Table(inner) => texts(inner, &path, out),
                    _ => {}
                }
            }
        }
        let whole = Settings::default().table().unwrap();
        let mut paths = Vec::new();
        texts(&whole, &[], &mut paths);
        assert!(paths.len() >= 8, "the choices were not found: {paths:?}");
        for path in paths {
            let mut file = whole.clone();
            let (last, parents) = path.split_last().unwrap();
            let mut table = &mut file;
            for key in parents {
                table = table[key].as_table_mut().unwrap();
            }
            table.insert(last.clone(), "from_the_future".into());
            let text = toml::to_string_pretty(&file).unwrap();
            let settings =
                Settings::from_text(&text).unwrap_or_else(|err| panic!("{path:?}: {err:#}"));
            assert_eq!(saved(&settings), file, "{path:?}");
        }
    }

    #[test]
    fn a_setting_changed_back_stays_as_chosen() {
        let mut settings = Settings::from_text("[theme]\nflavor = \"later\"\n").unwrap();
        settings.theme.flavor = crate::palette::Flavor::Vibrant;
        let (merged, _) = settings.merged().unwrap();
        settings.saved_as(merged).unwrap();
        // back to what this version first made of the file
        settings.theme.flavor = crate::palette::Flavor::Faithful;
        assert_eq!(
            saved(&settings)["theme"]["flavor"].as_str(),
            Some("faithful")
        );
    }

    #[test]
    fn a_widget_this_version_does_not_know_stays_on_the_bar() {
        let text = "[[bar.right]]\nkind = \"a_later_builtin\"\n\n[[bar.right]]\nkind = \"mine\"\n";
        let mut settings = Settings::from_text(text).unwrap();
        // the folder of another widget went, which says nothing about it
        assert!(settings.prune_custom_impl(&["mine".to_string()]));
        let saved = saved(&settings);
        let right = saved["bar"]["right"].as_array().unwrap();
        assert_eq!(right.len(), 1);
        assert_eq!(right[0]["kind"].as_str(), Some("a_later_builtin"));
    }

    #[test]
    fn a_setting_cleared_leaves_the_file() {
        let mut settings = Settings::from_text("[dock]\nscreens = [\"DP-1\"]\n").unwrap();
        settings.dock.screens = None;
        assert!(saved(&settings)["dock"].get("screens").is_none());
    }

    #[test]
    fn a_first_save_writes_every_setting() {
        let settings = Settings::default();
        let everything: toml::Table =
            toml::from_str(&toml::to_string_pretty(&settings).unwrap()).unwrap();
        assert_eq!(saved(&settings), everything);
    }

    #[test]
    fn the_dock_is_never_left_without_a_screen() {
        let names = |names: &[&str]| {
            names
                .iter()
                .map(|name| name.to_string())
                .collect::<Vec<_>>()
        };
        let both = names(&["eDP-1", "DP-1"]);
        let mut dock = DockSettings::default();
        assert!(dock.shows_on("eDP-1", &both));

        assert!(dock.toggle_screen("eDP-1", &both));
        assert_eq!(dock.screens, Some(names(&["DP-1"])));
        assert!(!dock.shows_on("eDP-1", &both) && dock.shows_on("DP-1", &both));
        // the last one stays
        assert!(!dock.toggle_screen("DP-1", &both));
        assert_eq!(dock.screens, Some(names(&["DP-1"])));

        // unplugged, the dock moves to what is left, and comes back
        let laptop = names(&["eDP-1"]);
        assert!(dock.shows_on("eDP-1", &laptop));
        assert!(!dock.shows_on("eDP-1", &both));
        // one that is gone can always be dropped
        assert!(dock.toggle_screen("DP-1", &laptop));
        assert_eq!(dock.screens, None);
    }

    #[test]
    fn placed_builtin_kinds_dedupe_across_sections() {
        // a bar with none of the sysmon-fed widgets
        let mut settings = Settings::default();
        for section in [
            &mut settings.bar.left,
            &mut settings.bar.center,
            &mut settings.bar.right,
        ] {
            section.retain(|config| {
                !matches!(
                    config.kind,
                    WidgetRef::Builtin(
                        WidgetKind::Cpu
                            | WidgetKind::Ram
                            | WidgetKind::Temp
                            | WidgetKind::Disk
                            | WidgetKind::Battery
                            | WidgetKind::Internet
                            | WidgetKind::Vpn
                            | WidgetKind::Bluetooth
                            | WidgetKind::Media
                            | WidgetKind::PowerProfile
                    )
                )
            });
        }
        // the kinds dedupe across sections, and a placed cpu feeds
        // the sysmon passes again (the retained default bar holds
        // seven distinct kinds: the default's media chip rode out
        // with the sysmon-fed pruning)
        assert_eq!(settings.placed_builtin_kinds().len(), 7);
        settings.bar.left.push(WidgetConfig {
            kind: WidgetRef::Builtin(WidgetKind::Cpu),
            mode: Default::default(),
        });
        settings.bar.left.push(WidgetConfig {
            kind: WidgetRef::Builtin(WidgetKind::Cpu),
            mode: Default::default(),
        });
        settings.bar.right.push(WidgetConfig {
            kind: WidgetRef::Builtin(WidgetKind::Cpu),
            mode: Default::default(),
        });
        assert_eq!(settings.placed_builtin_kinds().len(), 8);
    }

    #[test]
    fn only_a_config_that_is_not_there_is_missing() {
        let dir = std::env::temp_dir().join(format!("kuma-config-missing-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        assert!(is_missing(&path));
        assert!(is_missing(&dir.join("no-folder/config.toml")));
        // a link to nothing is broken, not missing
        std::os::unix::fs::symlink(dir.join("gone"), &path).unwrap();
        assert!(!is_missing(&path));
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, "this is not toml [[").unwrap();
        assert!(!is_missing(&path));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_unreadable_config_backs_up_beside_itself() {
        // no tempfile dependency, so the tests build their own path
        let dir = std::env::temp_dir().join(format!("kuma-config-backup-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");

        // no file: nothing to back up (a first boot)
        assert_eq!(backup_unreadable_config(&path), None);

        // an unreadable file: the bytes survive under the invalid name
        std::fs::write(&path, "this is not toml [[").unwrap();
        let backup = backup_unreadable_config(&path).expect("backup for an existing file");
        assert!(
            backup
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("config.toml.invalid-"))
        );
        assert_eq!(
            std::fs::read_to_string(&backup).unwrap(),
            "this is not toml [["
        );

        // the backup never clobbers the live path's name
        assert_ne!(backup, path);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn window_start_equal_end_is_the_whole_day() {
        // pinned: start == end means the whole day, not an empty window
        assert!(window_contains((22, 0), (22, 0), (3, 0)));
        assert!(window_contains((22, 0), (22, 0), (12, 0)));
        assert!(window_contains((22, 0), (22, 0), (22, 0)));
    }

    #[test]
    fn theme_flavor_defaults_to_faithful_and_roundtrips() {
        // an old config (no flavor line at all) reads as Faithful, the
        // flavor that was hardcoded before the choice existed
        let settings: Settings = toml::from_str("").unwrap();
        assert_eq!(settings.theme.flavor, crate::palette::Flavor::Faithful);

        // the choice survives the write-read loop, lowercase in the file
        let settings: Settings = toml::from_str("[theme]\nflavor = \"vibrant\"\n").unwrap();
        assert_eq!(settings.theme.flavor, crate::palette::Flavor::Vibrant);
        let text = toml::to_string_pretty(&settings).unwrap();
        assert!(text.contains("vibrant"));
        let reread: Settings = toml::from_str(&text).unwrap();
        assert_eq!(reread.theme.flavor, crate::palette::Flavor::Vibrant);
    }

    #[test]
    fn window_start_after_end_spans_midnight() {
        // pinned: 21:00 to 07:00 covers the night on both sides
        assert!(window_contains((21, 0), (7, 0), (23, 30)));
        assert!(window_contains((21, 0), (7, 0), (2, 15)));
        assert!(!window_contains((21, 0), (7, 0), (12, 0)));
        // the boundary belongs to the start, not the end
        assert!(window_contains((21, 0), (7, 0), (21, 0)));
        assert!(!window_contains((21, 0), (7, 0), (7, 0)));
    }

    #[test]
    fn window_start_before_end_is_the_ordinary_day_range() {
        assert!(window_contains((9, 0), (17, 30), (12, 0)));
        assert!(!window_contains((9, 0), (17, 30), (8, 59)));
        assert!(!window_contains((9, 0), (17, 30), (17, 30)));
    }

    #[test]
    fn active_now_needs_the_toggle_and_the_window() {
        let mut config = NightLightConfig::default();
        assert!(!config.active_now((23, 0)), "toggle off");
        config.enabled = true;
        assert!(config.active_now((23, 0)), "no window: always on");
        config.window_start = Some("21:00".into());
        config.window_end = Some("07:00".into());
        assert!(config.active_now((2, 0)));
        assert!(!config.active_now((12, 0)));
        // an unparsable endpoint degrades to no window, not to off
        config.window_end = Some("garbage".into());
        assert!(config.active_now((12, 0)));
    }

    #[test]
    fn kelvin_ramp_is_identity_at_6500_and_red_heated_below() {
        let ramp = kelvin_ramp(6500, 256);
        assert_eq!(ramp.len(), 256);
        assert_eq!(ramp[255], [65535, 65535, 65535], "6500K is white");
        assert_eq!(ramp[0], [0; 3], "black stays black");
        let warm = kelvin_ramp(2700, 256);
        assert_eq!(warm[255][0], 65535, "red full");
        assert!(
            warm[255][2] < 25000,
            "blue starved at 2700K: {}",
            warm[255][2]
        );
        // below the slider floor the clamp holds: the approximation's
        // red stays pinned at full scale, nothing wraps or overflows
        let floor = kelvin_ramp(2500, 256);
        assert_eq!(floor[255][0], 65535, "red full at the floor");
    }

    #[test]
    fn parse_hhmm_rules() {
        assert_eq!(parse_hhmm("21:30"), Some((21, 30)));
        assert_eq!(parse_hhmm(" 7:05 "), Some((7, 5)));
        assert_eq!(parse_hhmm("24:00"), None);
        assert_eq!(parse_hhmm("12:60"), None);
        assert_eq!(parse_hhmm("nope"), None);
    }

    #[test]
    fn times_show_as_the_clock_setting_asks() {
        let both = |hour, minute| {
            (
                format_time(hour, minute, false),
                format_time(hour, minute, true),
            )
        };
        assert_eq!(both(0, 5), ("00:05".into(), "12:05 AM".into()));
        assert_eq!(both(9, 0), ("09:00".into(), "9:00 AM".into()));
        assert_eq!(both(12, 0), ("12:00".into(), "12:00 PM".into()));
        assert_eq!(both(23, 59), ("23:59".into(), "11:59 PM".into()));
        // a config from before the setting keeps its 24-hour clock
        let old: Settings = toml::from_str("").unwrap();
        assert!(!old.clock.twelve_hour);
    }

    #[test]
    fn missing_kinds_lists_absent_widgets() {
        let settings = Settings::default();
        let missing = settings.missing_kinds();
        assert!(missing.contains(&WidgetKind::Bluetooth));
        assert!(missing.contains(&WidgetKind::Cpu));
        assert!(!missing.contains(&WidgetKind::Internet));
    }

    #[test]
    fn move_widget_crosses_sections_and_reorders() {
        let mut settings = Settings::default();
        // left: [Apps, Workspaces, ...]; center: [Clock]
        assert!(settings.move_widget_impl(Section::Left, 0, Section::Center, 0));
        assert_eq!(settings.widgets(Section::Left).len(), 1);
        assert_eq!(
            settings.widgets(Section::Left)[0].kind,
            WidgetRef::Builtin(WidgetKind::Workspaces)
        );
        assert_eq!(
            settings.widgets(Section::Center)[0].kind,
            WidgetRef::Builtin(WidgetKind::Apps)
        );

        // within a section: dropping two chips down moves past one;
        // dropping on the immediately next chip would be a no-op
        assert!(!settings.move_widget_impl(Section::Right, 0, Section::Right, 1));
        assert!(settings.move_widget_impl(Section::Right, 0, Section::Right, 2));
        assert_eq!(
            settings.widgets(Section::Right)[0].kind,
            WidgetRef::Builtin(WidgetKind::Notifications)
        );
        assert_eq!(
            settings.widgets(Section::Right)[1].kind,
            WidgetRef::Builtin(WidgetKind::Tray)
        );

        // out-of-bounds source does nothing
        assert!(!settings.move_widget_impl(Section::Left, 5, Section::Right, 0));
    }

    #[test]
    fn move_widget_self_drops_are_no_ops() {
        let mut settings = Settings::default();
        // dropping on yourself, or just after yourself, changes nothing
        assert!(!settings.move_widget_impl(Section::Right, 1, Section::Right, 1));
        assert!(!settings.move_widget_impl(Section::Right, 1, Section::Right, 2));
        // a real same-section move still works
        assert!(settings.move_widget_impl(Section::Right, 0, Section::Right, 3));
        assert_eq!(
            settings.widgets(Section::Right)[2].kind,
            WidgetRef::Builtin(WidgetKind::Tray)
        );
    }

    #[test]
    fn a_widget_is_added_to_the_end_of_its_section() {
        let mut settings = Settings::default();
        let cpu = WidgetRef::Builtin(WidgetKind::Cpu);
        assert!(settings.add_impl(cpu.clone(), Section::Left));
        assert_eq!(settings.widgets(Section::Left).last().unwrap().kind, cpu);
        // and only once, whichever section asks
        assert!(!settings.add_impl(cpu, Section::Center));
    }

    #[test]
    fn remove_and_add_round_trip() {
        let mut settings = Settings::default();
        assert!(settings.remove_impl(Section::Right, 0)); // Tray
        assert!(!settings.is_present(&WidgetRef::Builtin(WidgetKind::Tray)));
        assert!(settings.missing_kinds().contains(&WidgetKind::Tray));

        assert!(settings.add_impl(WidgetRef::Builtin(WidgetKind::Tray), Section::Right));
        assert!(settings.is_present(&WidgetRef::Builtin(WidgetKind::Tray)));
        // adding a present widget is a no-op
        assert!(!settings.add_impl(WidgetRef::Builtin(WidgetKind::Tray), Section::Right));
        assert_eq!(
            settings
                .widgets(Section::Right)
                .iter()
                .filter(|w| w.kind == WidgetRef::Builtin(WidgetKind::Tray))
                .count(),
            1
        );
        // the same rule for a user-made widget: the ref, not the enum
        let custom = WidgetRef::Custom("weather-station".to_string());
        assert!(settings.add_impl(custom.clone(), Section::Right));
        assert!(settings.is_present(&custom));
        assert!(!settings.add_impl(custom.clone(), Section::Right));
        // adds append to Right's end: remove the custom from there
        let last = settings.widgets(Section::Right).len() - 1;
        assert!(settings.remove_impl(Section::Right, last));
        assert!(!settings.is_present(&custom));
    }

    #[test]
    fn a_custom_placement_round_trips() {
        // a config naming a user-made widget: it parses as a custom ref
        // and serializes back unchanged
        let config = "\
[[bar.right]]
kind = \"weather-station\"
mode = \"text\"

[[bar.right]]
kind = \"volume\"
";
        let settings: Settings = toml::from_str(config).unwrap();
        let right = settings.widgets(Section::Right);
        assert_eq!(right[0].kind.custom(), Some("weather-station"));
        assert_eq!(right[0].mode, WidgetMode::Text);
        assert_eq!(right[1].kind.builtin(), Some(WidgetKind::Volume));

        // the round trip is byte-stable: the built-in spelling did not
        // grow annotations, the custom spelling did not become an enum
        let out = toml::to_string_pretty(&settings.bar).unwrap();
        assert!(out.contains("kind = \"weather-station\""), "{out}");
        assert!(out.contains("kind = \"volume\""), "{out}");
    }

    #[test]
    fn modes_clamp_to_the_widget_dial() {
        let mut settings = Settings::default();
        // the clock's dial is date+time/time; a stored mode outside it
        // (the old icon grammar) falls back to the kind's default,
        // in memory only
        settings.widgets_mut(Section::Center)[0].mode = WidgetMode::Icon;
        settings.clamp_modes();
        assert_eq!(
            settings.widgets(Section::Center)[0].mode,
            WidgetMode::DateTime
        );

        // a chip cannot go bare text: its text alone is cryptic, so
        // the dial clamps back to the icon+text default
        settings.widgets_mut(Section::Right)[1].kind = WidgetRef::Builtin(WidgetKind::Vpn);
        settings.widgets_mut(Section::Right)[1].mode = WidgetMode::Text;
        settings.clamp_modes();
        assert_eq!(
            settings.widgets(Section::Right)[1].mode,
            WidgetMode::IconText
        );

        // a mode the widget does offer stays put
        settings.widgets_mut(Section::Right)[1].mode = WidgetMode::Icon;
        settings.clamp_modes();
        assert_eq!(settings.widgets(Section::Right)[1].mode, WidgetMode::Icon);

        // the icon alone used to hide these counts
        settings.widgets_mut(Section::Right)[1].kind =
            WidgetRef::Builtin(WidgetKind::Notifications);
        settings.clamp_modes();
        assert_eq!(
            settings.widgets(Section::Right)[1].mode,
            WidgetMode::IconText
        );
    }

    #[test]
    fn pruning_drops_placements_whose_widget_vanished_and_keeps_the_rest() {
        let config = "\
[[bar.right]]
kind = \"weather-station\"

[[bar.right]]
kind = \"volume\"

[[bar.left]]
kind = \"clock\"

[[bar.left]]
kind = \"nostr\"
";
        let mut settings: Settings = toml::from_str(config).unwrap();
        let custom = WidgetRef::Custom("weather-station".to_string());
        let gone = ["weather-station".to_string()];
        // its folder went: it goes, and the built-ins stay
        assert!(settings.prune_custom_impl(&gone));
        assert!(!settings.is_present(&custom));
        assert!(settings.is_present(&WidgetRef::Builtin(WidgetKind::Volume)));
        assert!(settings.is_present(&WidgetRef::Builtin(WidgetKind::Clock)));
        assert!(settings.is_present(&WidgetRef::Builtin(WidgetKind::Nostr)));
        // a second prune with nothing to drop is not a change
        assert!(!settings.prune_custom_impl(&gone));
        // another widget's folder going leaves it alone
        let mut settings: Settings = toml::from_str(config).unwrap();
        assert!(!settings.prune_custom_impl(&["another".to_string()]));
        assert!(settings.is_present(&custom));
    }

    #[test]
    fn an_ungrouped_kind_string_cannot_shadow_a_builtin() {
        // a user-made widget may not take a built-in's name (the widget
        // registry rejects the stem), so a ref that parses as a built-in
        // always is one: the custom variant never wins the parse
        let settings: Settings = toml::from_str("[[bar.right]]\nkind = \"volume\"\n").unwrap();
        assert_eq!(
            settings.widgets(Section::Right)[0].kind,
            WidgetRef::Builtin(WidgetKind::Volume)
        );
    }

    #[test]
    fn a_pin_can_move_to_every_place() {
        let order = |id: &str, place| {
            let mut dock = DockSettings {
                pins: Some(["a", "b", "c", "d"].map(String::from).to_vec()),
                ..DockSettings::default()
            };
            let moved = dock.edit_pins(&[], |pins| place_pin(pins, id, place));
            (moved, dock.pins.unwrap().concat())
        };
        // one to the right, to the end, one to the left, to the start
        assert_eq!(order("a", 2), (true, "bacd".into()));
        assert_eq!(order("a", 4), (true, "bcda".into()));
        assert_eq!(order("c", 1), (true, "acbd".into()));
        assert_eq!(order("d", 0), (true, "dabc".into()));
        // the gaps on either side of an app leave it where it is
        assert_eq!(order("b", 1), (false, "abcd".into()));
        assert_eq!(order("b", 2), (false, "abcd".into()));
        // a new app lands where it is put, and past the end is the end
        assert_eq!(order("x", 1), (true, "axbcd".into()));
        assert_eq!(order("x", 99), (true, "abcdx".into()));
        // the same app in another case moves, and is never pinned twice
        assert_eq!(order("A", 4), (true, "bcda".into()));
    }

    #[test]
    fn the_dock_makes_way_for_the_bar() {
        use DockPosition::{Bottom, Left, Right, Top};
        let parted = |enabled, dock, bar| {
            let mut settings = Settings::default();
            settings.dock.enabled = enabled;
            settings.dock.position = dock;
            settings.bar.position = bar;
            settings.part_edges();
            // the bar never moves
            assert_eq!(settings.bar.position, bar);
            settings.dock.position
        };
        assert_eq!(parted(true, Top, BarPosition::Top), Bottom);
        assert_eq!(parted(true, Bottom, BarPosition::Bottom), Top);
        // a dock on another edge stays, and so does one that is off
        assert_eq!(parted(true, Bottom, BarPosition::Top), Bottom);
        assert_eq!(parted(true, Left, BarPosition::Top), Left);
        assert_eq!(parted(true, Right, BarPosition::Bottom), Right);
        assert_eq!(parted(false, Top, BarPosition::Top), Top);
    }

    fn read_dock(text: &str) -> DockSettings {
        let mut dock: DockSettings = toml::from_str(text).unwrap();
        dock.adopt_old_pins();
        dock
    }

    #[test]
    fn old_paths_become_ids_and_none_is_lost() {
        let dock = read_dock(
            r#"pinned = [
                "/var/lib/flatpak/exports/share/applications/app.zen_browser.zen.desktop",
                "/usr/share/applications/gone.desktop",
                "/home/a/.local/share/applications/kuma-term.desktop",
                "/usr/share/applications/Kuma-Term.desktop",
            ]"#,
        );
        let ids = ["app.zen_browser.zen", "gone", "kuma-term"]
            .map(String::from)
            .to_vec();
        assert_eq!(dock.pins, Some(ids));
        // saved under the new key only, and read back the same
        let text = toml::to_string(&dock).unwrap();
        assert!(!text.contains("pinned"), "{text}");
        assert_eq!(read_dock(&text), dock);
    }

    #[test]
    fn only_a_list_nobody_chose_is_automatic() {
        // no list at all, and an old empty one with the dock off
        assert_eq!(read_dock("enabled = true").pins, None);
        assert_eq!(read_dock("pinned = []").pins, None);
        // an old empty list on a dock in use was emptied
        assert_eq!(read_dock("enabled = true\npinned = []").pins, Some(vec![]));
        // a list emptied since stays empty, with the dock off too
        let dock = DockSettings {
            pins: Some(vec![]),
            ..DockSettings::default()
        };
        assert_eq!(read_dock(&toml::to_string(&dock).unwrap()), dock);
        // and an automatic one stays automatic
        let dock = DockSettings {
            enabled: true,
            ..DockSettings::default()
        };
        assert_eq!(read_dock(&toml::to_string(&dock).unwrap()), dock);
    }

    #[test]
    fn default_pins_follow_what_is_installed_until_the_first_edit() {
        let apps = |ids: &[&str]| -> Vec<AppEntry> {
            ids.iter()
                .map(|id| AppEntry {
                    id: id.to_string(),
                    ..AppEntry::default()
                })
                .collect()
        };
        let mut dock = DockSettings::default();
        assert!(dock.shown_pins(&[]).is_empty());
        let first = apps(&["kuma-files", "firefox", "kuma-term"]);
        assert_eq!(
            dock.shown_pins(&first),
            ["kuma-term", "firefox", "kuma-files"]
        );
        // Zen arrives later, and takes the browser's place
        let later = apps(&["kuma-files", "firefox", "kuma-term", "app.zen_browser.zen"]);
        let shown = dock.shown_pins(&later);
        assert_eq!(shown, ["kuma-term", "app.zen_browser.zen", "kuma-files"]);

        // an edit that changes nothing keeps them automatic
        assert!(!dock.edit_pins(&shown, |pins| place_pin(pins, "kuma-term", 1)));
        assert_eq!(dock.pins, None);
        // a real one saves what was on show, and the list is theirs
        assert!(dock.edit_pins(&shown, |pins| pins.push("mine".into())));
        let mine = ["kuma-term", "app.zen_browser.zen", "kuma-files", "mine"];
        assert_eq!(dock.shown_pins(&first), mine);
    }

    #[test]
    fn registry_owns_icon_decisions() {
        // the battery icon is generated at render time, not a themed asset
        assert_eq!(
            WidgetKind::Battery.icon_spec(),
            Some(WidgetIconSpec::Generated)
        );
        assert_eq!(
            WidgetKind::Cpu.icon_spec(),
            Some(WidgetIconSpec::Path("icons/cpu.svg"))
        );
        assert_eq!(WIDGETS.len(), 25);

        // every widget's default mode is one its own dial offers, and
        // the dials read as designed: the apps button is icon-only
        // (an action, not a readout), the clock's dial is what it
        // says, never how
        for spec in WIDGETS {
            assert!(
                spec.modes.is_empty() || spec.modes.contains(&spec.kind.default_mode()),
                "{} defaults to a mode its dial does not offer",
                spec.label
            );
        }
        assert_eq!(WidgetKind::Apps.modes(), &[WidgetMode::Icon]);
        // System is quiet unless its numbers are asked for
        assert_eq!(WidgetKind::System.default_mode(), WidgetMode::Icon);
        assert_eq!(
            WidgetKind::System.modes(),
            &[WidgetMode::Icon, WidgetMode::IconText]
        );
        assert_eq!(
            WidgetKind::Clock.modes(),
            &[WidgetMode::DateTime, WidgetMode::Time, WidgetMode::Date]
        );
        assert_eq!(WidgetKind::Workspaces.modes(), MODES_DATA);
    }

    #[test]
    fn idle_defaults_carry_the_swayidle_contract() {
        // the three clauses of the line noctalia replaced: lock at 15
        // minutes, monitors off a minute later, lock before sleep
        let settings = Settings::default();
        assert_eq!(settings.idle.lock_timeout, 900);
        assert_eq!(settings.idle.screen_off_timeout, 960);
        assert!(settings.idle.lock_before_suspend);
    }

    #[test]
    fn the_quick_settings_button_makes_way_for_the_status_widget() {
        let mut settings = Settings::default();
        assert!(settings.shows_quick_settings());
        settings.bar.left.push(WidgetConfig {
            kind: WidgetRef::Builtin(WidgetKind::Status),
            mode: WidgetMode::Icon,
        });
        assert!(!settings.shows_quick_settings());
        // and returns when the widget goes, unless it was turned off
        settings.bar.left.pop();
        assert!(settings.shows_quick_settings());
        settings.bar.quick_settings = false;
        assert!(!settings.shows_quick_settings());
    }

    #[test]
    fn panels_stay_attached_until_it_is_turned_off() {
        let old: BarConfig = toml::from_str("height = 36.0\n").unwrap();
        assert!(old.attach_panels);
        assert!(Settings::default().bar.attach_panels);
    }

    #[test]
    fn the_quick_settings_button_stays_until_it_is_turned_off() {
        // a config from before the setting keeps its button
        let old: BarConfig = toml::from_str("height = 36.0\n").unwrap();
        assert!(old.quick_settings);
        // and turning it off survives a save, widgets and all
        let off = BarConfig {
            quick_settings: false,
            center: vec![WidgetConfig {
                kind: WidgetRef::Builtin(WidgetKind::Clock),
                mode: WidgetMode::DateTime,
            }],
            ..BarConfig::default()
        };
        let saved = toml::to_string(&off).unwrap();
        assert_eq!(toml::from_str::<BarConfig>(&saved).unwrap(), off);
    }

    #[test]
    fn idle_section_survives_a_partial_config() {
        // a machine's config.toml that predates the idle section (or
        // omits it) keeps the defaults; explicit values win
        let partial: Settings = toml::from_str("[background]\ncurrent = \"default\"\n").unwrap();
        assert_eq!(partial.idle.lock_timeout, 900);

        let explicit: Settings = toml::from_str(
            "[idle]\nlock_timeout = 600\nscreen_off_timeout = 0\nlock_before_suspend = false\n",
        )
        .unwrap();
        assert_eq!(explicit.idle.lock_timeout, 600);
        assert_eq!(explicit.idle.screen_off_timeout, 0);
        assert!(!explicit.idle.lock_before_suspend);
    }

    #[test]
    fn quiet_window_matches_wrap_and_bounds() {
        // a same-day window is a straight range
        assert!(in_quiet_window(13 * 60 + 30, 13, 14));
        assert!(!in_quiet_window(14 * 60, 13, 14));
        // the common case: 22 to 7 crosses midnight
        assert!(in_quiet_window(23 * 60, 22, 7));
        assert!(in_quiet_window(5 * 60, 22, 7));
        assert!(!in_quiet_window(12 * 60, 22, 7));
        assert!(!in_quiet_window(21 * 60 + 59, 22, 7));
        assert!(in_quiet_window(22 * 60, 22, 7));
        // equal ends mean always-on
        assert!(in_quiet_window(0, 9, 9));
        assert!(in_quiet_window(23 * 60 + 59, 9, 9));
    }

    #[test]
    fn next_background_walks_and_wraps() {
        let entries = [
            ("a.jpg".to_string(), PathBuf::from("a")),
            ("b.jpg".to_string(), PathBuf::from("b")),
            ("c.jpg".to_string(), PathBuf::from("c")),
        ];
        assert_eq!(next_background(&entries, "a.jpg").as_deref(), Some("b.jpg"));
        assert_eq!(next_background(&entries, "c.jpg").as_deref(), Some("a.jpg"));
        // a current the folder doesn't know falls to the first
        assert_eq!(next_background(&entries, "zzz").as_deref(), Some("a.jpg"));
        assert_eq!(next_background(&[], "a.jpg"), None);
    }

    #[test]
    fn idle_clocks_are_independent() {
        // the clocks are documented, not enforced: a config whose
        // screens would blank before the lock engages round-trips
        // unchanged, no clamping
        let inverted: Settings = toml::from_str(
            "[idle]\nlock_timeout = 900\nscreen_off_timeout = 300\nlock_before_suspend = true\n",
        )
        .unwrap();
        assert_eq!(inverted.idle.lock_timeout, 900);
        assert_eq!(inverted.idle.screen_off_timeout, 300);
    }

    #[test]
    fn the_night_light_schedule_speaks_always_and_scheduled() {
        let mut config = NightLightConfig::default();
        config.enabled = true;
        // the schema's default (no window) is already the always-on
        // state the switch names out loud
        assert!(config.active_now((15, 0)));

        // Scheduled from an empty window lands on the default span
        let (start, end) = config.resolve_scheduled_window(true);
        assert_eq!(start.as_deref(), Some("21:00"));
        assert_eq!(end.as_deref(), Some("07:00"));
        config.window_start = start;
        config.window_end = end;
        assert_eq!(config.window(), Some(((21, 0), (7, 0))));
        assert!(!config.active_now((15, 0)));
        assert!(config.active_now((23, 30)));
        assert!(config.active_now((5, 0)));

        // a stored window survives the switch back and forth
        config.window_start = Some("22:30".into());
        config.window_end = Some("06:00".into());
        let (start, end) = config.resolve_scheduled_window(true);
        assert_eq!(start.as_deref(), Some("22:30"));
        assert_eq!(end.as_deref(), Some("06:00"));

        // Always is the empty window, whatever was stored
        assert_eq!(config.resolve_scheduled_window(false), (None, None));
        config.window_start = None;
        config.window_end = None;
        assert!(config.active_now((15, 0)));
    }
}
