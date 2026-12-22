//! The weather widget's state and transport: one slow curl to
//! open-meteo for current conditions and the daily outlook, and one
//! Nominatim lookup when a location query is resolved. No API keys,
//! no new dependencies: the fetch is a curl subprocess (the nostr
//! panel's pattern) and the parse is serde.
//!
//! Coordinates come from the settings' cached resolve, so the poll
//! never geocodes. A failed fetch leaves the last-known snapshot in
//! place with the stale flag up: an old temperature beats a dash, and
//! the widget dims so it never reads as fresh.

use std::time::{Duration, Instant};

use anyhow::Context as _;
use gpui::{App, AppContext, Context, Entity};
use serde::Deserialize;

use crate::settings::{ResolvedLocation, Settings};

/// The weather's cadence: open-meteo's current conditions move on the
/// order of minutes, so 15 minutes costs nothing and stays honest.
const POLL: Duration = Duration::from_secs(15 * 60);
/// Older than this and the widget dims: two missed polls mean the
/// network or the service is gone, and the number is no longer fresh.
const STALE_AFTER: Duration = Duration::from_secs(31 * 60);

/// Current conditions plus today's range, one open-meteo response.
#[derive(Clone, Debug, PartialEq)]
pub struct Current {
    /// The raw Celsius values open-meteo returns; display converts.
    pub temp_c: f32,
    pub feels_c: f32,
    /// Today's range, read from the daily block.
    pub hi_c: f32,
    pub lo_c: f32,
    pub code: u8,
    /// The wind at 10m, km/h: the panel shows it, the bar doesn't.
    pub wind_kph: f32,
}

/// One forecast day: what the panel's strip shows.
#[derive(Clone, Debug, PartialEq)]
pub struct ForecastDay {
    /// Short weekday name ("Mon"), resolved from the date.
    pub day: String,
    pub code: u8,
    pub hi_c: f32,
    pub lo_c: f32,
    /// Rain chance, percent (open-meteo's precipitation_probability_max).
    pub rain: u8,
}

#[derive(Default)]
pub struct WeatherState {
    pub current: Option<Current>,
    pub forecast: Vec<ForecastDay>,
    /// When the snapshot was fetched; drives the stale flag.
    updated: Option<Instant>,
    /// Where the snapshot is for, and what the next fetch asks about.
    location: Option<ResolvedLocation>,
    /// The last fetch got no answer.
    pub failed: bool,
    /// Keeps the snapshot fresh. Dropping it stops the fetches.
    poll: Option<gpui::Task<()>>,
}

impl WeatherState {
    /// The snapshot's age as a stale verdict: a fetch older than two
    /// poll gaps is no longer trustworthy.
    pub fn stale(&self) -> bool {
        self.updated
            .map(|at| at.elapsed() > STALE_AFTER)
            .unwrap_or(true)
    }

    /// The condition's short name and glyph for a WMO weather code.
    pub fn condition(code: u8) -> (&'static str, &'static str) {
        match code {
            0 => ("Clear", "icons/sun.svg"),
            1 | 2 => ("Partly cloudy", "icons/cloud-sun.svg"),
            3 => ("Overcast", "icons/cloud.svg"),
            45 | 48 => ("Fog", "icons/cloud-fog.svg"),
            51..=57 => ("Drizzle", "icons/cloud-drizzle.svg"),
            61..=67 | 80..=82 => ("Rain", "icons/cloud-rain.svg"),
            71..=77 | 85 | 86 => ("Snow", "icons/cloud-snow.svg"),
            95..=99 => ("Storm", "icons/cloud-lightning.svg"),
            _ => ("Unknown", "icons/cloud.svg"),
        }
    }

    /// A temperature in the settings' unit, no decimals: the bar and
    /// the panel share the one formatter.
    pub fn format_temp(fahrenheit: bool, celsius: f32) -> String {
        let value = if fahrenheit {
            celsius * 9.0 / 5.0 + 32.0
        } else {
            celsius
        };
        format!("{}°{}", value.round(), if fahrenheit { "F" } else { "C" })
    }

    /// A wind speed, in the unit that goes with the temperature's.
    pub fn format_wind(fahrenheit: bool, kph: f32) -> String {
        if fahrenheit {
            format!("{:.0} mph", kph / 1.609_344)
        } else {
            format!("{kph:.0} km/h")
        }
    }

    /// Move to a new place. The old one's weather goes with it, so it
    /// never shows under the new name. False when nothing changed.
    fn set_location(&mut self, location: Option<ResolvedLocation>) -> bool {
        if self.location == location {
            return false;
        }
        *self = Self {
            location,
            ..Self::default()
        };
        true
    }

    /// Move to a place and keep its weather fresh, or stop for none.
    fn follow(&mut self, location: Option<ResolvedLocation>, cx: &mut Context<Self>) {
        // the old place's poll ends with its weather
        if !self.set_location(location) {
            return;
        }
        if self.location.is_some() {
            self.poll = Some(cx.spawn(async move |this, cx| {
                // the first fetch happens now, not one POLL from now: a
                // cached location should not cost a quarter hour of an
                // empty widget after every boot
                while this.update(cx, |state, cx| state.fetch(cx)).is_ok() {
                    cx.background_executor().timer(POLL).await;
                }
            }));
        }
        cx.notify();
    }

    /// Take a fetch's answer. One that arrives after the place changed
    /// is for the old place and is dropped.
    fn arrived(
        &mut self,
        asked: &ResolvedLocation,
        result: anyhow::Result<(Current, Vec<ForecastDay>)>,
    ) {
        if self.location.as_ref() != Some(asked) {
            return;
        }
        self.failed = result.is_err();
        match result {
            Ok((current, forecast)) => {
                self.current = Some(current);
                self.forecast = forecast;
                self.updated = Some(Instant::now());
            }
            Err(err) => log::info!("weather fetch failed: {err:#}"),
        }
    }

    /// One fetch, in flight or not: a background curl, the parse, and
    /// a notify. A failure keeps the old snapshot and its age, which
    /// is how stale happens.
    fn fetch(&mut self, cx: &mut Context<Self>) {
        let Some(location) = self.location.clone() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let asked = location.clone();
            let result = cx
                .background_spawn(async move { fetch_weather(&location) })
                .await;
            let _ = this.update(cx, |state, cx| {
                state.arrived(&asked, result);
                cx.notify();
            });
        })
        .detach();
    }
}

/// The open-meteo forecast response: only the fields we read. The URL
/// pins `timezone=auto` so daily names land in local time, and the
/// metric units open-meteo defaults to (display converts).
#[derive(Deserialize)]
struct OpenMeteo {
    current: Option<OpenMeteoCurrent>,
    daily: Option<OpenMeteoDaily>,
}

#[derive(Deserialize)]
struct OpenMeteoCurrent {
    temperature_2m: f32,
    apparent_temperature: f32,
    weather_code: u8,
    wind_speed_10m: f32,
}

#[derive(Deserialize)]
struct OpenMeteoDaily {
    time: Vec<String>,
    weather_code: Vec<u8>,
    temperature_2m_max: Vec<f32>,
    temperature_2m_min: Vec<f32>,
    precipitation_probability_max: Vec<u8>,
}

/// A place a search found.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    /// Its region and country, to tell it from others of its name.
    pub detail: String,
    pub location: ResolvedLocation,
}

/// One Nominatim match. The coordinates are strings because that is
/// how Nominatim sends them.
#[derive(Deserialize)]
struct NominatimMatch {
    display_name: String,
    /// The city for a city search, the code for a postal one.
    #[serde(default)]
    name: String,
    lat: String,
    lon: String,
    #[serde(default)]
    importance: f32,
    #[serde(default)]
    addresstype: String,
    #[serde(default)]
    address: NominatimAddress,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct NominatimAddress {
    city: Option<String>,
    town: Option<String>,
    village: Option<String>,
    municipality: Option<String>,
    county: Option<String>,
    state: Option<String>,
    country: Option<String>,
}

impl NominatimMatch {
    fn place(self, with_county: bool) -> Place {
        let address = self.address;
        let label = if self.name.is_empty() || self.addresstype == "postcode" {
            // a postal code's own name is the code: show its city
            address
                .city
                .or(address.town)
                .or(address.village)
                .or(address.municipality)
                .or_else(|| self.display_name.split(", ").nth(1).map(str::to_owned))
                .unwrap_or(self.display_name)
        } else {
            self.name
        };
        let county = address.county.filter(|_| with_county);
        let detail = [county, address.state, address.country]
            .into_iter()
            .flatten()
            .filter(|part| !part.is_empty() && *part != label)
            .collect::<Vec<_>>()
            .join(", ");
        Place {
            detail,
            location: ResolvedLocation {
                label,
                lat: self.lat,
                lon: self.lon,
            },
        }
    }
}

/// The places in a Nominatim answer, the best known first. Its own
/// order can put an obscure namesake at the top.
fn parse_places(json: &[u8]) -> anyhow::Result<Vec<Place>> {
    let read = || -> anyhow::Result<Vec<NominatimMatch>> {
        let mut matches: Vec<NominatimMatch> = serde_json::from_slice(json)?;
        matches.sort_by(|a, b| b.importance.total_cmp(&a.importance));
        Ok(matches)
    };
    let same = |a: &Place, b: &Place| a.location.label == b.location.label && a.detail == b.detail;
    let short: Vec<Place> = read()?
        .into_iter()
        .map(|found| found.place(false))
        .collect();
    let mut places: Vec<Place> = Vec::new();
    for (found, plain) in read()?.into_iter().zip(&short) {
        // two of one name in one region differ by their county
        let shared = short.iter().filter(|other| same(other, plain)).count() > 1;
        let place = if shared {
            found.place(true)
        } else {
            plain.clone()
        };
        if !places.iter().any(|seen| same(seen, &place)) {
            places.push(place);
        }
    }
    Ok(places)
}

/// curl's flags for every weather fetch, as the album art's: `-q` first
/// (or curl reads the user's config), and https only, redirects too, so
/// a redirect can't carry the location to plain http.
const CURL_SAFE: [&str; 5] = ["-q", "--proto", "=https", "--proto-redir", "=https"];

/// The places that match a city or postal code, possibly none.
/// Blocking on purpose: the caller runs it inside `background_spawn`.
pub fn find_places(query: &str) -> anyhow::Result<Vec<Place>> {
    let output = std::process::Command::new("curl")
        .args(CURL_SAFE)
        .args([
            "-fsSL",
            "--max-time",
            "15",
            // the reply is five JSON matches: bound the body too, so a
            // broken mirror streaming forever cannot fill memory
            "--max-filesize",
            "1000000",
            "-A",
            "kuma-shell/1.0 (desktop shell weather widget)",
        ])
        .arg(format!(
            "https://nominatim.openstreetmap.org/search?q={}&format=jsonv2&addressdetails=1&limit=5",
            urlencode(query)
        ))
        .output()?;
    anyhow::ensure!(output.status.success(), "nominatim search failed");
    parse_places(&output.stdout)
}

fn urlencode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            b' ' => out.push('+'),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// The forecast fetch: current conditions plus five forecast days in
/// one request, so the panel never opens a second one. Blocking on
/// purpose: the caller runs it inside `background_spawn`.
fn fetch_weather(location: &ResolvedLocation) -> anyhow::Result<(Current, Vec<ForecastDay>)> {
    let url = format!(
        "https://api.open-meteo.com/v1/forecast?latitude={}&longitude={}\
         &current=temperature_2m,apparent_temperature,weather_code,wind_speed_10m\
         &daily=weather_code,temperature_2m_max,temperature_2m_min,precipitation_probability_max\
         &forecast_days=5&timezone=auto",
        location.lat, location.lon
    );
    let output = std::process::Command::new("curl")
        .args(CURL_SAFE)
        .args(["-fsSL", "--max-time", "15", "--max-filesize", "1000000"])
        .arg(url)
        .output()?;
    anyhow::ensure!(output.status.success(), "open-meteo request failed");
    let doc: OpenMeteo = serde_json::from_slice(&output.stdout)?;
    let current = doc.current.context("no current block")?;
    let mut current = Current {
        temp_c: current.temperature_2m,
        feels_c: current.apparent_temperature,
        code: current.weather_code,
        wind_kph: current.wind_speed_10m,
        // filled from the daily block below; the temperature itself
        // when that block is missing
        hi_c: current.temperature_2m,
        lo_c: current.temperature_2m,
    };
    let mut forecast = Vec::new();
    if let Some(daily) = doc.daily {
        for index in 0..daily.time.len() {
            let Some(code) = daily.weather_code.get(index) else {
                break;
            };
            let (Some(hi), Some(lo), Some(rain)) = (
                daily.temperature_2m_max.get(index),
                daily.temperature_2m_min.get(index),
                daily.precipitation_probability_max.get(index),
            ) else {
                break;
            };
            // "2026-10-03" lands in local time (timezone=auto); the
            // weekday comes from the date alone
            let day = jiff::civil::Date::strptime("%Y-%m-%d", &daily.time[index])
                .map(|date| date.strftime("%a").to_string())
                .unwrap_or_default();
            forecast.push(ForecastDay {
                day,
                code: *code,
                hi_c: *hi,
                lo_c: *lo,
                rain: *rain,
            });
        }
        // today's hi/lo ride the current snapshot's tooltip
        if let (Some(hi), Some(lo)) = (
            daily.temperature_2m_max.first(),
            daily.temperature_2m_min.first(),
        ) {
            current.hi_c = *hi;
            current.lo_c = *lo;
        }
    }
    Ok((current, forecast))
}

/// The place to fetch weather for: none unless the widget is on the
/// bar, as nothing else shows it.
fn wanted(settings: &Settings) -> Option<ResolvedLocation> {
    settings
        .placed_builtin_kinds()
        .contains(&crate::settings::WidgetKind::Weather)
        .then(|| settings.weather.resolved.clone())
        .flatten()
}

/// Fetch while there is a place to fetch for. A new place, or the
/// widget coming back, fetches at once.
pub fn run(state: &Entity<WeatherState>, settings: &Entity<Settings>, cx: &mut App) {
    let location = wanted(settings.read(cx));
    state.update(cx, |state, cx| state.follow(location, cx));
    let state = state.downgrade();
    cx.observe(settings, move |settings, cx| {
        let location = wanted(settings.read(cx));
        let _ = state.update(cx, |state, cx| state.follow(location, cx));
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weather_is_wanted_only_with_its_widget_and_a_place() {
        use crate::settings::{WidgetConfig, WidgetKind, WidgetMode, WidgetRef};
        let mut settings = Settings::default();
        for section in [
            &mut settings.bar.left,
            &mut settings.bar.center,
            &mut settings.bar.right,
        ] {
            section.retain(|widget| widget.kind.builtin() != Some(WidgetKind::Weather));
        }
        let place = ResolvedLocation {
            label: "Here".to_string(),
            lat: "1".to_string(),
            lon: "2".to_string(),
        };
        settings.weather.resolved = Some(place.clone());
        assert!(wanted(&settings).is_none());

        settings.bar.right.push(WidgetConfig {
            kind: WidgetRef::Builtin(WidgetKind::Weather),
            mode: WidgetMode::Icon,
        });
        assert!(wanted(&settings) == Some(place));

        settings.weather.resolved = None;
        assert!(wanted(&settings).is_none());
    }

    #[test]
    fn wmo_codes_map_to_names_and_glyphs() {
        assert_eq!(WeatherState::condition(0), ("Clear", "icons/sun.svg"));
        assert_eq!(
            WeatherState::condition(2),
            ("Partly cloudy", "icons/cloud-sun.svg")
        );
        assert_eq!(WeatherState::condition(3), ("Overcast", "icons/cloud.svg"));
        assert_eq!(WeatherState::condition(45), ("Fog", "icons/cloud-fog.svg"));
        assert_eq!(
            WeatherState::condition(53),
            ("Drizzle", "icons/cloud-drizzle.svg")
        );
        assert_eq!(
            WeatherState::condition(63),
            ("Rain", "icons/cloud-rain.svg")
        );
        assert_eq!(
            WeatherState::condition(80),
            ("Rain", "icons/cloud-rain.svg")
        );
        assert_eq!(
            WeatherState::condition(75),
            ("Snow", "icons/cloud-snow.svg")
        );
        assert_eq!(
            WeatherState::condition(95),
            ("Storm", "icons/cloud-lightning.svg")
        );
        assert_eq!(WeatherState::condition(42), ("Unknown", "icons/cloud.svg"));
    }

    #[test]
    fn temps_format_in_the_settings_unit() {
        assert_eq!(WeatherState::format_temp(false, 18.4), "18°C");
        assert_eq!(WeatherState::format_temp(true, 18.4), "65°F");
        assert_eq!(WeatherState::format_temp(true, 0.0), "32°F");
        assert_eq!(WeatherState::format_temp(false, -5.6), "-6°C");
    }

    #[test]
    fn wind_goes_with_the_temperature_unit() {
        assert_eq!(WeatherState::format_wind(false, 10.0), "10 km/h");
        assert_eq!(WeatherState::format_wind(true, 10.0), "6 mph");
    }

    fn spot(label: &str) -> ResolvedLocation {
        ResolvedLocation {
            label: label.into(),
            lat: "1".into(),
            lon: "2".into(),
        }
    }

    fn answer(temp_c: f32) -> anyhow::Result<(Current, Vec<ForecastDay>)> {
        let current = Current {
            temp_c,
            feels_c: 0.,
            hi_c: 0.,
            lo_c: 0.,
            code: 0,
            wind_kph: 0.,
        };
        Ok((current, Vec::new()))
    }

    #[test]
    fn a_new_place_never_shows_the_old_ones_weather() {
        let mut state = WeatherState::default();
        assert!(state.set_location(Some(spot("Old"))));
        state.arrived(&spot("Old"), answer(5.));
        assert!(state.current.is_some() && !state.stale());

        // the same place again keeps its weather
        assert!(!state.set_location(Some(spot("Old"))));
        assert!(state.current.is_some());

        assert!(state.set_location(Some(spot("New"))));
        assert!(state.current.is_none() && state.stale());
        // answers to the old question, good or bad, change nothing
        state.arrived(&spot("Old"), answer(5.));
        state.arrived(&spot("Old"), Err(anyhow::anyhow!("offline")));
        assert!(state.current.is_none() && !state.failed);

        state.arrived(&spot("New"), answer(9.));
        // a failure keeps what there is
        state.arrived(&spot("New"), Err(anyhow::anyhow!("offline")));
        assert!(state.failed);
        assert_eq!(state.current.map(|current| current.temp_c), Some(9.));
    }

    #[test]
    fn places_show_where_they_are() {
        let json = br#"[
          {"display_name":"Springfield, Greene County, Missouri, United States",
           "name":"Springfield","lat":"37.2","lon":"-93.2","importance":0.5,
           "addresstype":"city",
           "address":{"city":"Springfield","state":"Missouri","country":"United States"}},
          {"display_name":"Springfield, Sangamon County, Illinois, United States",
           "name":"Springfield","lat":"39.8","lon":"-89.6","importance":0.6,
           "addresstype":"city",
           "address":{"city":"Springfield","state":"Illinois","country":"United States"}},
          {"display_name":"97123, Hillsboro, Oregon, United States",
           "name":"97123","lat":"45.4","lon":"-122.9",
           "addresstype":"postcode",
           "address":{"town":"Hillsboro","state":"Oregon","country":"United States"}},
          {"display_name":"Singapore","name":"Singapore","lat":"1.3","lon":"103.8",
           "importance":0.1,"address":{"country":"Singapore"}}
        ]"#;
        let found: Vec<_> = parse_places(json)
            .unwrap()
            .into_iter()
            .map(|place| (place.location.label, place.detail))
            .collect();
        let expected = [
            ("Springfield", "Illinois, United States"),
            ("Springfield", "Missouri, United States"),
            ("Singapore", ""),
            ("Hillsboro", "Oregon, United States"),
        ];
        assert_eq!(
            found,
            expected.map(|(name, at)| (name.to_owned(), at.to_owned()))
        );
        assert!(parse_places(b"[]").unwrap().is_empty());
        assert!(parse_places(b"<html>").is_err());
    }

    #[test]
    fn places_alike_in_name_and_region_show_their_county() {
        let json = br#"[
          {"display_name":"a","name":"Salem","lat":"1","lon":"1","addresstype":"town",
           "address":{"county":"Kent County","state":"Ohio","country":"US"}},
          {"display_name":"b","name":"Salem","lat":"2","lon":"2","addresstype":"town",
           "address":{"county":"Lake County","state":"Ohio","country":"US"}},
          {"display_name":"c","name":"Salem","lat":"3","lon":"3","addresstype":"town",
           "address":{"county":"Lake County","state":"Ohio","country":"US"}}
        ]"#;
        let found: Vec<_> = parse_places(json)
            .unwrap()
            .into_iter()
            .map(|place| place.detail)
            .collect();
        // nothing tells the last two apart, so one is enough
        assert_eq!(found, ["Kent County, Ohio, US", "Lake County, Ohio, US"]);
    }

    #[test]
    fn query_urlencoding() {
        assert_eq!(urlencode("Hillsboro, OR"), "Hillsboro%2C+OR");
        assert_eq!(urlencode("97123"), "97123");
        assert_eq!(urlencode("a&b=c"), "a%26b%3Dc");
    }
}
