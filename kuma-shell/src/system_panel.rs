//! The System widget's panel: CPU, memory and disk in one place, with
//! whatever needs attention at the top.

use std::path::PathBuf;

use gpui::{
    Context, Div, Entity, FontWeight, Render, SharedString, Window, div, prelude::*, px, relative,
    rgb,
};
use kuma_platform::design;

use crate::panel_kit as kit;
use crate::sysmon::{HISTORY_LEN, SysMon};
use crate::system_alert::Metric;

pub struct SystemPanelView {
    sysmon: Entity<SysMon>,
    geometry: crate::panel::PanelGeometry,
    /// The system monitor, when there is one to open.
    monitor: Option<PathBuf>,
}

impl SystemPanelView {
    pub fn new(
        sysmon: Entity<SysMon>,
        cx: &mut Context<Self>,
        geometry: crate::panel::PanelGeometry,
    ) -> Self {
        cx.observe(&sysmon, |_, _, cx| cx.notify()).detach();
        Self {
            sysmon,
            geometry,
            monitor: find_monitor(),
        }
    }
}

fn find_monitor() -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join("kuma-monitor"))
        .find(|path| path.is_file())
}

fn color(warns: bool) -> u32 {
    if warns {
        crate::theme::WARNING
    } else {
        crate::theme::current().accent
    }
}

/// A card's first line: what it is, and the number that matters.
fn heading(name: &str, value: String, warns: bool) -> Div {
    let theme = crate::theme::current();
    div()
        .flex()
        .items_center()
        .justify_between()
        .child(kit::card_title(name))
        .child(
            div()
                .text_size(px(if warns {
                    design::TEXT_TITLE
                } else {
                    design::TEXT_HEADING
                }))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(if warns {
                    crate::theme::WARNING
                } else {
                    theme.text
                }))
                .child(value),
        )
}

fn level(percent: u32, warns: bool) -> Div {
    div()
        .h(px(design::TRACK))
        .w_full()
        .rounded_full()
        .overflow_hidden()
        .bg(rgb(crate::theme::current().inset))
        .child(
            div()
                .h_full()
                .rounded_full()
                .w(relative(percent.min(100) as f32 / 100.))
                .bg(rgb(color(warns))),
        )
}

fn detail(name: &str, value: String, warns: bool) -> Div {
    let theme = crate::theme::current();
    div()
        .flex()
        .justify_between()
        .text_size(px(design::TEXT_BODY))
        .child(
            div()
                .text_color(rgb(theme.text_dim))
                .child(name.to_string()),
        )
        .child(
            div()
                .text_color(rgb(if warns {
                    crate::theme::WARNING
                } else {
                    theme.text
                }))
                .child(value),
        )
}

fn note(text: String) -> Div {
    div()
        .text_size(px(design::TEXT_BODY))
        .text_color(rgb(crate::theme::current().text))
        .child(text)
}

/// The recent readings, newest on the right. Ones not taken yet keep
/// their room, so a new chart fills from the right, not by stretching.
fn history(samples: &[f32], warns: bool) -> Div {
    div()
        .flex()
        .items_end()
        .gap(px(1.))
        .h(px(40.))
        .children((samples.len()..HISTORY_LEN).map(|_| div().flex_1()))
        .children(samples.iter().map(|usage| {
            div()
                .flex_1()
                .h(relative(usage.clamp(0.04, 1.)))
                .rounded_sm()
                .bg(rgb(color(warns)))
        }))
}

fn uptime(secs: u64) -> String {
    let (days, hours, minutes) = (secs / 86_400, secs % 86_400 / 3600, secs % 3600 / 60);
    match (days, hours) {
        (0, 0) => format!("{minutes}m"),
        (0, _) => format!("{hours}h {minutes}m"),
        _ => format!("{days}d {hours}h"),
    }
}

impl Render for SystemPanelView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let sysmon = self.sysmon.read(cx);
        let warns = |metric| {
            sysmon
                .system_alerts
                .iter()
                .any(|alert| alert.metric == metric)
        };
        let used = |used: u64, total: u64| {
            let size = |mib: u64| kuma_platform::format::human_bytes(mib * 1024 * 1024);
            format!("{} of {} used", size(used), size(total))
        };

        let mut cards: Vec<(bool, gpui::Stateful<Div>)> = Vec::new();
        if sysmon.cpu.is_some() || sysmon.temp.is_some() {
            let (busy, hot) = (warns(Metric::Cpu), warns(Metric::Temperature));
            let percent = sysmon
                .cpu
                .map(|usage| format!("{}%", (usage * 100.).round() as u32))
                .unwrap_or_default();
            cards.push((
                busy || hot,
                kit::card("system-cpu")
                    .child(heading("CPU", percent, busy))
                    .child(history(&sysmon.cpu_history, busy))
                    .children(
                        sysmon
                            .temp
                            .map(|temp| detail("Temperature", format!("{temp}°C"), hot)),
                    )
                    .children(sysmon.loadavg.map(|(load, _)| {
                        let load = format!("{:.2}  {:.2}  {:.2}", load[0], load[1], load[2]);
                        detail("Load (1, 5, 15 min)", load, false)
                    }))
                    .children(
                        sysmon
                            .uptime
                            .map(|secs| detail("Uptime", uptime(secs), false)),
                    ),
            ));
        }
        if let Some(ram) = &sysmon.ram {
            let (over, percent) = (warns(Metric::Memory), u32::from(ram.percent));
            cards.push((
                over,
                kit::card("system-memory")
                    .child(heading("Memory", format!("{percent}%"), over))
                    .child(level(percent, over))
                    .child(note(used(ram.used_mib, ram.total_mib))),
            ));
        }
        if let Some(disk) = &sysmon.disk {
            let (over, percent) = (warns(Metric::Disk), u32::from(disk.percent));
            cards.push((
                over,
                kit::card("system-disk")
                    .child(heading("Disk", format!("{percent}%"), over))
                    .child(level(percent, over))
                    .child(note(used(disk.used_mib, disk.total_mib)))
                    .child(detail("Mount", disk.mount.clone(), false)),
            ));
        }
        // a stable sort: the rest keep their places
        cards.sort_by_key(|(over, _)| !over);

        let content = div()
            .flex()
            .flex_col()
            .p(px(design::SPACE_XL))
            .gap(px(design::SPACE_MD))
            .child(kit::pane_header("System"))
            .children(cards.into_iter().map(|(_, card)| card))
            .children(self.monitor.clone().map(|monitor| {
                kit::button(
                    SharedString::from("open-monitor"),
                    "Open system monitor",
                    None,
                    kit::ButtonVariant::Primary,
                    move |_, _, cx| {
                        let mut command = std::process::Command::new(&monitor);
                        let launched = kuma_platform::process::standard_handles_only(&mut command)
                            .spawn()
                            .map(|child| crate::launcher::scope_and_reap(child, "kuma-monitor"))
                            .map_err(Into::into);
                        crate::launcher::report_launch("System monitor", launched, cx);
                        crate::panel::close_panels(cx);
                    },
                )
                // the panel's one act, across its whole width
                .flex()
                .items_center()
                .justify_center()
                .h(px(44.))
                .rounded(px(design::RADIUS_INNER))
                .text_size(px(design::TEXT_BODY))
                .font_weight(FontWeight::SEMIBOLD)
            }));

        crate::panel::measured_chrome(
            self.geometry,
            content,
            |this| &mut this.geometry.height,
            window,
            cx,
        )
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn uptime_keeps_its_two_largest_parts() {
        assert_eq!(super::uptime(59 * 60), "59m");
        assert_eq!(super::uptime(3 * 3600 + 120), "3h 2m");
        assert_eq!(super::uptime(2 * 86_400 + 3600), "2d 1h");
    }
}
