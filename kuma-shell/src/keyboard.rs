//! Short codes for keyboard layouts: "EN" for "English (US)". The
//! compositor only gives the full names, and the system's layout list
//! pairs each one with its code.

use std::collections::HashMap;
use std::sync::OnceLock;

const LAYOUTS: &str = "/usr/share/X11/xkb/rules/evdev.xml";

/// A code for each layout, in order. Layouts that share one are
/// numbered, or switching between them would change nothing.
pub fn codes(names: &[String]) -> Vec<String> {
    // read once, the first time there is more than one layout
    static KNOWN: OnceLock<HashMap<String, String>> = OnceLock::new();
    let known = KNOWN.get_or_init(|| parse(&std::fs::read_to_string(LAYOUTS).unwrap_or_default()));
    codes_from(names, known)
}

fn codes_from(names: &[String], known: &HashMap<String, String>) -> Vec<String> {
    let codes: Vec<String> = names
        .iter()
        .map(|name| match known.get(name) {
            Some(code) => code.to_uppercase(),
            // two letters would look like a code, and often the wrong one
            None => name.chars().take(3).collect::<String>().to_uppercase(),
        })
        .collect();
    codes
        .iter()
        .enumerate()
        .map(|(index, code)| {
            let same = |codes: &[String]| codes.iter().filter(|other| *other == code).count();
            if same(&codes) > 1 {
                format!("{code}{}", same(&codes[..=index]))
            } else {
                code.clone()
            }
        })
        .collect()
}

/// Each layout's and variant's name, with its code. A variant without
/// one has its layout's.
fn parse(list: &str) -> HashMap<String, String> {
    let mut known = HashMap::new();
    for layout in list.split("<layout>").skip(1) {
        let layout = layout.split("</layout>").next().unwrap_or_default();
        let mut layout_code = None;
        for item in layout.split("<configItem").skip(1) {
            let item = item.split("</configItem>").next().unwrap_or_default();
            let code = tag(item, "shortDescription");
            layout_code = layout_code.or(code);
            if let (Some(name), Some(code)) = (tag(item, "description"), code.or(layout_code)) {
                known
                    .entry(name.to_string())
                    .or_insert_with(|| code.to_string());
            }
        }
    }
    known
}

fn tag<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let (_, rest) = text.split_once(&format!("<{name}>"))?;
    rest.split_once(&format!("</{name}>"))
        .map(|(value, _)| value)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = "<modelList><configItem><description>Generic</description></configItem>
        </modelList><layoutList>
        <layout><configItem><name>us</name><shortDescription>en</shortDescription>
            <description>English (US)</description></configItem>
          <variantList>
            <variant><configItem><name>dvorak</name>
                <description>English (Dvorak)</description></configItem></variant>
            <variant><configItem><name>chr</name><shortDescription>chr</shortDescription>
                <description>Cherokee</description></configItem></variant>
          </variantList></layout>
        <layout><configItem popularity=\"standard\"><shortDescription>de</shortDescription>
            <description>German</description></configItem></layout>
        </layoutList>";

    fn codes(names: &[&str]) -> Vec<String> {
        let names: Vec<String> = names.iter().map(|name| name.to_string()).collect();
        codes_from(&names, &parse(LIST))
    }

    #[test]
    fn layouts_and_variants_have_codes() {
        assert_eq!(codes(&["English (US)", "German"]), ["EN", "DE"]);
        assert_eq!(codes(&["Cherokee", "English (Dvorak)"]), ["CHR", "EN"]);
        // one it does not know
        assert_eq!(codes(&["Klingon"]), ["KLI"]);
    }

    #[test]
    fn layouts_that_share_a_code_are_numbered() {
        assert_eq!(
            codes(&["English (US)", "German", "English (Dvorak)"]),
            ["EN1", "DE", "EN2"]
        );
    }
}
