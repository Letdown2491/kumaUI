//! The wall clock and the names on it: local time, and month and weekday
//! names in the system's language.

use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{Timestamp, Zoned};
pub use pure_rust_locales::Locale;
use pure_rust_locales::locale_match;

const LOCALTIME: &str = "/etc/localtime";

/// The local time now.
pub fn now() -> Zoned {
    local(Timestamp::now())
}

/// A moment, in local time.
pub fn local(at: Timestamp) -> Zoned {
    at.to_zoned(zone())
}

/// The system's time zone. jiff keeps its own answer for five minutes,
/// which would leave every clock wrong for that long after the zone is
/// changed. This one is read again as soon as the file is replaced.
fn zone() -> TimeZone {
    static ZONE: Mutex<Option<(SystemTime, TimeZone)>> = Mutex::new(None);
    // TZ wins over the file, and cannot change while we run
    if std::env::var_os("TZ").is_some() {
        return TimeZone::system();
    }
    let path = Path::new(LOCALTIME);
    // of the link itself: the zone files it points to are all old
    let Ok(changed) = path.symlink_metadata().and_then(|meta| meta.modified()) else {
        return TimeZone::system();
    };
    let mut held = ZONE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some((read_at, zone)) = held.as_ref()
        && *read_at == changed
    {
        return zone.clone();
    }
    let zone = read_zone(path).unwrap_or_else(|| {
        log::warn!("clock: {LOCALTIME} is not a time zone, using jiff's answer");
        TimeZone::system()
    });
    *held = Some((changed, zone.clone()));
    zone
}

fn read_zone(path: &Path) -> Option<TimeZone> {
    TimeZone::tzif("Local", &std::fs::read(path).ok()?).ok()
}

/// "15:05" or "3:05 PM".
pub fn time_label(at: &Zoned, twelve_hour: bool) -> String {
    crate::settings::format_time(at.hour() as u32, at.minute() as u32, twelve_hour)
}

/// "15:05", whatever the clock setting.
pub fn hhmm(at: &Zoned) -> String {
    time_label(at, false)
}

pub fn month_name(date: Date, locale: Locale) -> &'static str {
    locale_match!(locale => LC_TIME::MON)[date.month() as usize - 1]
}

fn month_short(date: Date, locale: Locale) -> &'static str {
    locale_match!(locale => LC_TIME::ABMON)[date.month() as usize - 1]
}

fn weekday_name(date: Date, locale: Locale) -> &'static str {
    locale_match!(locale => LC_TIME::DAY)[date.weekday().to_sunday_zero_offset() as usize]
}

pub fn weekday_short(date: Date, locale: Locale) -> &'static str {
    locale_match!(locale => LC_TIME::ABDAY)[date.weekday().to_sunday_zero_offset() as usize]
}

/// "Saturday, December 13".
pub fn long_date(date: Date, locale: Locale) -> String {
    let (weekday, month) = (weekday_name(date, locale), month_name(date, locale));
    format!("{weekday}, {month} {}", date.day())
}

/// "Sat Dec 13".
pub fn short_date(date: Date, locale: Locale) -> String {
    let (weekday, month) = (weekday_short(date, locale), month_short(date, locale));
    format!("{weekday} {month} {}", date.day())
}

/// The system locale for date names, resolved once: `LC_ALL`, then
/// `LC_TIME`, then `LANG` (glibc's precedence), the value cut to its
/// language_country tag. Undetected or unknown, the English names.
pub fn locale() -> Locale {
    static LOCALE: OnceLock<Locale> = OnceLock::new();
    *LOCALE.get_or_init(|| {
        let raw = ["LC_ALL", "LC_TIME", "LANG"]
            .iter()
            .find_map(|key| std::env::var(key).ok().filter(|value| !value.is_empty()))
            .unwrap_or_default();
        locale_from_name(locale_tag(&raw))
    })
}

/// The locale tag inside a locale string: the encoding ("de_DE.UTF-8")
/// and the modifier ("de_DE@euro") name the same date vocabulary.
fn locale_tag(raw: &str) -> &str {
    let tag = raw.split('.').next().unwrap_or(raw);
    tag.split('@').next().unwrap_or(tag)
}

/// A locale tag to its locale, English when unknown. Total, so the clock
/// can never fail on a strange value of LANG.
fn locale_from_name(tag: &str) -> Locale {
    tag.parse().unwrap_or(Locale::en_US)
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::date;

    #[test]
    fn dates_read_in_the_locale() {
        let day = date(2026, 3, 2);
        assert_eq!(long_date(day, Locale::en_US), "Monday, March 2");
        assert_eq!(short_date(day, Locale::en_US), "Mon Mar 2");
        assert_eq!(long_date(day, Locale::de_DE), "Montag, März 2");
        assert_eq!(short_date(day, Locale::de_DE), "Mo Mär 2");
        // the names count from Sunday
        assert_eq!(weekday_short(date(2026, 3, 1), Locale::en_US), "Sun");
        assert_eq!(weekday_short(date(2026, 3, 7), Locale::en_US), "Sat");
    }

    #[test]
    fn a_zone_file_is_read_with_its_summer_time() {
        let zone = read_zone(Path::new("/usr/share/zoneinfo/Europe/Berlin")).unwrap();
        let at = |utc: &str| hhmm(&utc.parse::<Timestamp>().unwrap().to_zoned(zone.clone()));
        assert_eq!(at("2026-01-15T12:00:00Z"), "13:00");
        assert_eq!(at("2026-07-15T12:00:00Z"), "14:00");
        assert!(read_zone(Path::new("/etc/passwd")).is_none());
        assert!(read_zone(Path::new("/nonexistent")).is_none());
    }

    #[test]
    fn times_follow_the_clock_setting() {
        let at = date(2026, 11, 30).at(15, 5, 0, 0);
        let at = at.to_zoned(TimeZone::UTC).unwrap();
        assert_eq!(time_label(&at, true), "3:05 PM");
        assert_eq!(time_label(&at, false), "15:05");
        assert_eq!(hhmm(&at), "15:05");
    }

    #[test]
    fn locale_tags_cut_encoding_and_modifier() {
        assert_eq!(locale_tag("de_DE.UTF-8"), "de_DE");
        assert_eq!(locale_tag("fr_FR@euro"), "fr_FR");
        assert_eq!(locale_tag("pt_BR.utf8"), "pt_BR");
        assert_eq!(locale_tag("C"), "C");
    }

    #[test]
    fn locale_names_resolve_and_unknown_falls_back_to_english() {
        assert_eq!(locale_from_name("de_DE"), Locale::de_DE);
        assert_eq!(locale_from_name("nonsense"), Locale::en_US);
        assert_eq!(locale_from_name("C"), Locale::en_US);
    }
}
