use std::borrow::Cow;

use gpui::{AssetSource, SharedString};

pub struct KumaAssets;

impl AssetSource for KumaAssets {
    fn load(&self, path: &str) -> anyhow::Result<Option<Cow<'static, [u8]>>> {
        let bytes: Option<&'static [u8]> = match path {
            "icons/cpu.svg" => Some(include_bytes!("../icons/cpu.svg").as_slice()),
            "icons/volume.svg" => Some(include_bytes!("../icons/volume.svg").as_slice()),
            "icons/clock.svg" => Some(include_bytes!("../icons/clock.svg").as_slice()),
            "icons/calendar.svg" => Some(include_bytes!("../icons/calendar.svg").as_slice()),
            "icons/gear.svg" => Some(include_bytes!("../icons/gear.svg").as_slice()),
            "icons/apps.svg" => Some(include_bytes!("../icons/apps.svg").as_slice()),
            "icons/wifi-off.svg" => Some(include_bytes!("../icons/wifi-off.svg").as_slice()),
            "icons/wired.svg" => Some(include_bytes!("../icons/wired.svg").as_slice()),
            "icons/volume-muted.svg" => {
                Some(include_bytes!("../icons/volume-muted.svg").as_slice())
            }
            "icons/system.svg" => Some(include_bytes!("../icons/system.svg").as_slice()),
            "icons/media.svg" => Some(include_bytes!("../icons/media.svg").as_slice()),
            "icons/play.svg" => Some(include_bytes!("../icons/play.svg").as_slice()),
            "icons/pause.svg" => Some(include_bytes!("../icons/pause.svg").as_slice()),
            "icons/next.svg" => Some(include_bytes!("../icons/next.svg").as_slice()),
            "icons/previous.svg" => Some(include_bytes!("../icons/previous.svg").as_slice()),
            "icons/brightness.svg" => Some(include_bytes!("../icons/brightness.svg").as_slice()),
            "icons/sliders.svg" => Some(include_bytes!("../icons/sliders.svg").as_slice()),
            "icons/bell.svg" => Some(include_bytes!("../icons/bell.svg").as_slice()),
            "icons/power-profile.svg" => {
                Some(include_bytes!("../icons/power-profile.svg").as_slice())
            }
            "icons/dock.svg" => Some(include_bytes!("../icons/dock.svg").as_slice()),
            "icons/monitor.svg" => Some(include_bytes!("../icons/monitor.svg").as_slice()),
            "icons/bluetooth.svg" => Some(include_bytes!("../icons/bluetooth.svg").as_slice()),
            "icons/wifi.svg" => Some(include_bytes!("../icons/wifi.svg").as_slice()),
            "icons/bar.svg" => Some(include_bytes!("../icons/bar.svg").as_slice()),
            "icons/widgets.svg" => Some(include_bytes!("../icons/widgets.svg").as_slice()),
            "icons/image.svg" => Some(include_bytes!("../icons/image.svg").as_slice()),
            "icons/shield.svg" => Some(include_bytes!("../icons/shield.svg").as_slice()),
            "icons/cup.svg" => Some(include_bytes!("../icons/cup.svg").as_slice()),
            "icons/moon.svg" => Some(include_bytes!("../icons/moon.svg").as_slice()),
            "icons/shield-lock.svg" => Some(include_bytes!("../icons/shield-lock.svg").as_slice()),
            "icons/shield-check.svg" => {
                Some(include_bytes!("../icons/shield-check.svg").as_slice())
            }
            "icons/shield-off.svg" => Some(include_bytes!("../icons/shield-off.svg").as_slice()),
            "icons/lock.svg" => Some(include_bytes!("../icons/lock.svg").as_slice()),
            "icons/key.svg" => Some(include_bytes!("../icons/key.svg").as_slice()),
            "icons/eye.svg" => Some(include_bytes!("../icons/eye.svg").as_slice()),
            "icons/eye-off.svg" => Some(include_bytes!("../icons/eye-off.svg").as_slice()),
            "icons/pin.svg" => Some(include_bytes!("../icons/pin.svg").as_slice()),
            "icons/workspaces.svg" => Some(include_bytes!("../icons/workspaces.svg").as_slice()),
            "icons/title.svg" => Some(include_bytes!("../icons/title.svg").as_slice()),
            "icons/tray.svg" => Some(include_bytes!("../icons/tray.svg").as_slice()),
            "icons/battery.svg" => Some(include_bytes!("../icons/battery.svg").as_slice()),
            "icons/plus.svg" => Some(include_bytes!("../icons/plus.svg").as_slice()),
            "icons/pencil.svg" => Some(include_bytes!("../icons/pencil.svg").as_slice()),
            "icons/refresh.svg" => Some(include_bytes!("../icons/refresh.svg").as_slice()),
            "icons/logout.svg" => Some(include_bytes!("../icons/logout.svg").as_slice()),
            "icons/power.svg" => Some(include_bytes!("../icons/power.svg").as_slice()),
            "icons/memory.svg" => Some(include_bytes!("../icons/memory.svg").as_slice()),
            "icons/temp.svg" => Some(include_bytes!("../icons/temp.svg").as_slice()),
            "icons/drive.svg" => Some(include_bytes!("../icons/drive.svg").as_slice()),
            "icons/check.svg" => Some(include_bytes!("../icons/check.svg").as_slice()),
            "icons/layers.svg" => Some(include_bytes!("../icons/layers.svg").as_slice()),
            "icons/package.svg" => Some(include_bytes!("../icons/package.svg").as_slice()),
            "icons/circle-check.svg" => {
                Some(include_bytes!("../icons/circle-check.svg").as_slice())
            }
            "icons/x.svg" => Some(include_bytes!("../icons/x.svg").as_slice()),
            "icons/chevron-right.svg" => {
                Some(include_bytes!("../icons/chevron-right.svg").as_slice())
            }
            "icons/arrow-left.svg" => Some(include_bytes!("../icons/arrow-left.svg").as_slice()),
            "icons/history.svg" => Some(include_bytes!("../icons/history.svg").as_slice()),
            "icons/link.svg" => Some(include_bytes!("../icons/link.svg").as_slice()),
            "icons/puzzle.svg" => Some(include_bytes!("../icons/puzzle.svg").as_slice()),
            "icons/grip.svg" => Some(include_bytes!("../icons/grip.svg").as_slice()),
            "icons/bell-off.svg" => Some(include_bytes!("../icons/bell-off.svg").as_slice()),
            "icons/keyboard.svg" => Some(include_bytes!("../icons/keyboard.svg").as_slice()),
            "icons/arrow-up.svg" => Some(include_bytes!("../icons/arrow-up.svg").as_slice()),
            "icons/download.svg" => Some(include_bytes!("../icons/download.svg").as_slice()),
            "icons/mic.svg" => Some(include_bytes!("../icons/mic.svg").as_slice()),
            "icons/trash.svg" => Some(include_bytes!("../icons/trash.svg").as_slice()),
            "icons/undo.svg" => Some(include_bytes!("../icons/undo.svg").as_slice()),
            "icons/copy.svg" => Some(include_bytes!("../icons/copy.svg").as_slice()),
            "icons/sun.svg" => Some(include_bytes!("../icons/sun.svg").as_slice()),
            "icons/cloud.svg" => Some(include_bytes!("../icons/cloud.svg").as_slice()),
            "icons/cloud-sun.svg" => Some(include_bytes!("../icons/cloud-sun.svg").as_slice()),
            "icons/cloud-fog.svg" => Some(include_bytes!("../icons/cloud-fog.svg").as_slice()),
            "icons/cloud-drizzle.svg" => {
                Some(include_bytes!("../icons/cloud-drizzle.svg").as_slice())
            }
            "icons/cloud-rain.svg" => Some(include_bytes!("../icons/cloud-rain.svg").as_slice()),
            "icons/cloud-snow.svg" => Some(include_bytes!("../icons/cloud-snow.svg").as_slice()),
            "icons/cloud-lightning.svg" => {
                Some(include_bytes!("../icons/cloud-lightning.svg").as_slice())
            }
            "icons/wifi-mid.svg" => Some(include_bytes!("../icons/wifi-mid.svg").as_slice()),
            "icons/wifi-low.svg" => Some(include_bytes!("../icons/wifi-low.svg").as_slice()),
            "icons/search.svg" => Some(include_bytes!("../icons/search.svg").as_slice()),
            "icons/arrow-down.svg" => Some(include_bytes!("../icons/arrow-down.svg").as_slice()),
            "icons/chevron-left.svg" => {
                Some(include_bytes!("../icons/chevron-left.svg").as_slice())
            }
            "icons/enter.svg" => Some(include_bytes!("../icons/enter.svg").as_slice()),
            "icons/terminal.svg" => Some(include_bytes!("../icons/terminal.svg").as_slice()),
            "icons/updates.svg" => Some(include_bytes!("../icons/updates.svg").as_slice()),
            "icons/arrow-right.svg" => Some(include_bytes!("../icons/arrow-right.svg").as_slice()),
            "icons/chevron-down.svg" => {
                Some(include_bytes!("../icons/chevron-down.svg").as_slice())
            }
            "icons/caps-lock.svg" => Some(include_bytes!("../icons/caps-lock.svg").as_slice()),
            "icons/fingerprint.svg" => Some(include_bytes!("../icons/fingerprint.svg").as_slice()),
            "icons/alert.svg" => Some(include_bytes!("../icons/alert.svg").as_slice()),
            "icons/calc.svg" => Some(include_bytes!("../icons/calc.svg").as_slice()),
            "icons/info.svg" => Some(include_bytes!("../icons/info.svg").as_slice()),
            _ => crate::workspace_icons::bytes(path),
        };
        Ok(bytes.map(Cow::Borrowed))
    }

    fn list(&self, _path: &str) -> anyhow::Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One that is missing draws nothing, without an error.
    #[test]
    fn every_icon_the_code_names_is_included() {
        let mut named = 0;
        let mut folders = vec![std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                    continue;
                }
                let code = std::fs::read_to_string(&path).unwrap_or_default();
                for rest in code.split("\"icons/").skip(1) {
                    let name = rest.split('"').next().unwrap_or_default();
                    if name.ends_with(".svg") {
                        let icon = format!("icons/{name}");
                        let found = KumaAssets.load(&icon).unwrap().is_some();
                        assert!(found, "{icon}, in {}", path.display());
                        named += 1;
                    }
                }
            }
        }
        assert!(named > 50);
    }
}
