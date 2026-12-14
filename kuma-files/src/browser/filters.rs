//! Search filters (#120): narrow the listing by type, size, and date
//! modified. A row of chips under the toolbar holds them; they combine
//! with the type-in filter and the subfolder and content searches, and
//! reset when the folder changes.

use super::*;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(super) enum TypeGroup {
    Folders,
    Images,
    Documents,
    Audio,
    Video,
    Archives,
    Text,
}

impl TypeGroup {
    pub(super) const ALL: [TypeGroup; 7] = [
        TypeGroup::Folders,
        TypeGroup::Images,
        TypeGroup::Documents,
        TypeGroup::Audio,
        TypeGroup::Video,
        TypeGroup::Archives,
        TypeGroup::Text,
    ];

    pub(super) fn label(self) -> &'static str {
        match self {
            TypeGroup::Folders => "Folders",
            TypeGroup::Images => "Images",
            TypeGroup::Documents => "Documents",
            TypeGroup::Audio => "Audio",
            TypeGroup::Video => "Video",
            TypeGroup::Archives => "Archives",
            TypeGroup::Text => "Text and code",
        }
    }

    /// The group an entry belongs to: the extension first (the mime
    /// table leaves out office formats and the rarer image ones), then
    /// the sniffed or mapped mime. `None` for anything else.
    pub(super) fn of(entry: &Entry) -> Option<TypeGroup> {
        if entry.is_dir {
            return Some(TypeGroup::Folders);
        }
        let by_ext = match ext_of(&entry.name).as_str() {
            "bmp" | "ico" | "tif" | "tiff" | "avif" | "heic" | "heif" | "jxl" | "raw" | "cr2"
            | "nef" | "dng" => Some(TypeGroup::Images),
            "pdf" | "odt" | "ods" | "odp" | "odg" | "doc" | "docx" | "xls" | "xlsx" | "ppt"
            | "pptx" | "rtf" | "epub" | "djvu" => Some(TypeGroup::Documents),
            "aac" | "aiff" | "wma" | "mka" => Some(TypeGroup::Audio),
            "m4v" | "mpg" | "mpeg" | "wmv" | "flv" | "3gp" => Some(TypeGroup::Video),
            "zst" | "lz" | "lzma" | "tgz" | "tbz2" | "txz" | "iso" | "deb" | "rpm" => {
                Some(TypeGroup::Archives)
            }
            "go" | "ts" | "tsx" | "jsx" | "java" | "kt" | "rb" | "lua" | "zig" | "nix" | "fish"
            | "zsh" | "sql" => Some(TypeGroup::Text),
            _ => None,
        };
        if by_ext.is_some() {
            return by_ext;
        }
        match kind_of_mime(mime_for_type(entry)) {
            "image" => Some(TypeGroup::Images),
            "pdf" => Some(TypeGroup::Documents),
            "audio" => Some(TypeGroup::Audio),
            "video" => Some(TypeGroup::Video),
            "archive" => Some(TypeGroup::Archives),
            "text" | "config" => Some(TypeGroup::Text),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) enum SizeRange {
    #[default]
    Any,
    Under1M,
    M1To100,
    Over100M,
    Over1G,
}

const MB: u64 = 1024 * 1024;

impl SizeRange {
    pub(super) const ALL: [SizeRange; 5] = [
        SizeRange::Any,
        SizeRange::Under1M,
        SizeRange::M1To100,
        SizeRange::Over100M,
        SizeRange::Over1G,
    ];

    pub(super) fn label(self) -> &'static str {
        match self {
            SizeRange::Any => "Any size",
            SizeRange::Under1M => "Under 1 MB",
            SizeRange::M1To100 => "1 to 100 MB",
            SizeRange::Over100M => "Over 100 MB",
            SizeRange::Over1G => "Over 1 GB",
        }
    }

    /// Folders have no size, so any size range leaves them out.
    fn matches(self, size: Option<u64>) -> bool {
        let Some(size) = size else {
            return self == SizeRange::Any;
        };
        match self {
            SizeRange::Any => true,
            SizeRange::Under1M => size < MB,
            SizeRange::M1To100 => (MB..=100 * MB).contains(&size),
            SizeRange::Over100M => size > 100 * MB,
            SizeRange::Over1G => size > 1024 * MB,
        }
    }
}

/// Dates are local day numbers: days since 1970-01-01 in this
/// computer's time zone, so "Today" starts at local midnight.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) enum DateRange {
    #[default]
    Any,
    Today,
    Last7,
    Last30,
    ThisYear,
    /// both ends included
    Custom {
        from: i64,
        to: i64,
    },
}

impl DateRange {
    pub(super) const PRESETS: [DateRange; 5] = [
        DateRange::Any,
        DateRange::Today,
        DateRange::Last7,
        DateRange::Last30,
        DateRange::ThisYear,
    ];

    pub(super) fn label(self) -> String {
        match self {
            DateRange::Any => "Any time".into(),
            DateRange::Today => "Today".into(),
            DateRange::Last7 => "Last 7 days".into(),
            DateRange::Last30 => "Last 30 days".into(),
            DateRange::ThisYear => "This year".into(),
            DateRange::Custom { from, to } if from == to => short_date(from),
            DateRange::Custom { from, to } => {
                format!("{} to {}", short_date(from), short_date(to))
            }
        }
    }

    fn matches(self, day: Option<i64>, today: i64) -> bool {
        let Some(day) = day else {
            return self == DateRange::Any;
        };
        match self {
            DateRange::Any => true,
            DateRange::Today => day == today,
            DateRange::Last7 => day > today - 7 && day <= today,
            DateRange::Last30 => day > today - 30 && day <= today,
            DateRange::ThisYear => civil(day).0 == civil(today).0,
            DateRange::Custom { from, to } => (from..=to).contains(&day),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub(super) struct Filters {
    pub(super) types: std::collections::BTreeSet<TypeGroup>,
    pub(super) size: SizeRange,
    pub(super) date: DateRange,
}

impl Filters {
    pub(super) fn is_active(&self) -> bool {
        !self.types.is_empty() || self.size != SizeRange::Any || self.date != DateRange::Any
    }

    pub(super) fn matches(&self, entry: &Entry, today: i64) -> bool {
        self.matches_but_type(entry, today)
            && (self.types.is_empty()
                || TypeGroup::of(entry).is_some_and(|group| self.types.contains(&group)))
    }

    /// Everything but the type: what the Type menu counts against, so
    /// its numbers say what picking a type would show.
    pub(super) fn matches_but_type(&self, entry: &Entry, today: i64) -> bool {
        self.size
            .matches(if entry.is_dir { None } else { entry.size })
            && self.date.matches(entry.modified.map(day_of), today)
    }

    /// The Type chip's value: "Images", "Images, Documents", "3 types".
    pub(super) fn types_label(&self) -> Option<String> {
        match self.types.len() {
            0 => None,
            1 | 2 => Some(
                self.types
                    .iter()
                    .map(|group| group.label())
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
            n => Some(format!("{n} types")),
        }
    }
}

/// Which chip's menu is open. The Modified menu carries its calendar:
/// the month on show and the days clicked so far.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) enum FilterMenu {
    Type,
    Size,
    Modified {
        calendar: bool,
        month: (i64, u32),
        start: Option<i64>,
        end: Option<i64>,
    },
}

/// This computer's offset from UTC at one moment, in seconds. It is
/// asked per moment, not once: across a daylight-saving change, a file
/// saved the night before has the old offset, and today's would put it
/// on the wrong day.
pub(super) fn offset_at(secs: i64) -> i64 {
    let at = secs as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: localtime_r writes only into the tm it is given
    if unsafe { libc::localtime_r(&at, &mut tm) }.is_null() {
        return 0;
    }
    tm.tm_gmtoff
}

/// The local day a moment falls on, in this computer's time zone as it
/// was at that moment.
pub(super) fn day_of(secs: i64) -> i64 {
    local_day(secs, offset_at(secs))
}

/// Today's local day number.
pub(super) fn today() -> i64 {
    day_of(now_secs())
}

pub(super) fn local_day(secs: i64, offset: i64) -> i64 {
    (secs + offset).div_euclid(86_400)
}

/// Day number to (year, month, day) (Howard Hinnant's civil_from_days).
pub(super) fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

/// (year, month, day) to a day number (days_from_civil).
pub(super) fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// "Dec 8", with the year only when it is not this one.
fn short_date(day: i64) -> String {
    let (y, m, d) = civil(day);
    let this_year = civil(today()).0;
    let month = &MONTHS[m as usize - 1][..3];
    if y == this_year {
        format!("{month} {d}")
    } else {
        format!("{month} {d}, {y}")
    }
}

fn month_step((y, m): (i64, u32), forward: bool) -> (i64, u32) {
    match (m, forward) {
        (12, true) => (y + 1, 1),
        (1, false) => (y - 1, 12),
        (m, true) => (y, m + 1),
        (m, false) => (y, m - 1),
    }
}

impl Browser {
    /// Clear every filter; called on navigation and by Clear all.
    pub(super) fn clear_filters(&mut self) {
        self.filters = Filters::default();
        self.filter_menu = None;
    }

    fn set_filters(&mut self, change: impl FnOnce(&mut Filters), cx: &mut Context<Self>) {
        change(&mut self.filters);
        // the cursor may now sit on a hidden row
        self.tab_mut().cursor = None;
        cx.notify();
    }

    pub(super) fn toggle_filter_bar(&mut self, cx: &mut Context<Self>) {
        self.filter_bar = !self.filter_bar;
        if !self.filter_bar {
            self.filter_menu = None;
        }
        cx.notify();
    }

    fn open_filter_menu(&mut self, menu: FilterMenu, cx: &mut Context<Self>) {
        let same = std::mem::discriminant(&menu)
            == self
                .filter_menu
                .as_ref()
                .map_or(std::mem::discriminant(&menu), std::mem::discriminant)
            && self.filter_menu.is_some();
        self.filter_menu = if same { None } else { Some(menu) };
        cx.notify();
    }

    /// The toolbar's funnel: shows or hides the chip row.
    pub(super) fn filter_button(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let lit = self.filter_bar || self.filters.is_active();
        div()
            .id("filter-toggle")
            .debug_selector(|| "filter-toggle".into())
            .px_2()
            .py_0p5()
            .rounded_sm()
            .cursor_pointer()
            .bg(if lit { theme::row() } else { theme::clear() })
            .on_click(cx.listener(|this, _, _, cx| this.toggle_filter_bar(cx)))
            .child(
                svg()
                    .path("icons/filter.svg")
                    .size(px(14.))
                    .text_color(if lit {
                        theme::accent()
                    } else {
                        theme::text_dim()
                    }),
            )
    }

    /// The chip row: shown while the funnel is on or any filter is set.
    pub(super) fn filter_row(&self, cx: &mut Context<Self>) -> Option<Div> {
        if !self.filter_bar && !self.filters.is_active() {
            return None;
        }
        let total = self.tab().entries.len();
        let shown = self.visible_indices().len();
        let types = self.filters.types_label();
        let size =
            (self.filters.size != SizeRange::Any).then(|| self.filters.size.label().to_string());
        let date = (self.filters.date != DateRange::Any).then(|| self.filters.date.label());
        let open = |kind: u8| {
            matches!(
                (&self.filter_menu, kind),
                (Some(FilterMenu::Type), 0)
                    | (Some(FilterMenu::Size), 1)
                    | (Some(FilterMenu::Modified { .. }), 2)
            )
        };
        let type_chip = self
            .chip(
                "filter-type",
                "Type",
                types,
                open(0),
                cx,
                |this, cx| this.open_filter_menu(FilterMenu::Type, cx),
                |this, cx| this.set_filters(|f| f.types.clear(), cx),
            )
            .children(open(0).then(|| self.type_menu(cx)));
        let size_chip = self
            .chip(
                "filter-size",
                "Size",
                size,
                open(1),
                cx,
                |this, cx| this.open_filter_menu(FilterMenu::Size, cx),
                |this, cx| this.set_filters(|f| f.size = SizeRange::Any, cx),
            )
            .children(open(1).then(|| self.size_menu(cx)));
        let date_chip = self
            .chip(
                "filter-date",
                "Modified",
                date,
                open(2),
                cx,
                |this, cx| {
                    let today = today();
                    let (y, m, _) = civil(today);
                    let menu = match this.filters.date {
                        DateRange::Custom { from, to } => {
                            let (fy, fm, _) = civil(from);
                            FilterMenu::Modified {
                                calendar: true,
                                month: (fy, fm),
                                start: Some(from),
                                end: Some(to),
                            }
                        }
                        _ => FilterMenu::Modified {
                            calendar: false,
                            month: (y, m),
                            start: None,
                            end: None,
                        },
                    };
                    this.open_filter_menu(menu, cx)
                },
                |this, cx| this.set_filters(|f| f.date = DateRange::Any, cx),
            )
            .children(open(2).then(|| self.date_menu(cx)));
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_2()
                .px_3()
                .py(px(7.))
                .border_b_1()
                .border_color(theme::border())
                .text_size(px(12.))
                .child(type_chip)
                .child(size_chip)
                .child(date_chip)
                .child(div().flex_1())
                .when(self.filters.is_active(), |row| {
                    row.child(
                        div()
                            .debug_selector(|| "filter-count".into())
                            .text_color(theme::text_dim())
                            .child(format!("{shown} of {total}")),
                    )
                    .child(
                        div()
                            .id("filter-clear-all")
                            .px_1()
                            .cursor_pointer()
                            .text_color(theme::accent())
                            .hover(|this| this.text_color(theme::text()))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.clear_filters();
                                this.tab_mut().cursor = None;
                                cx.notify();
                            }))
                            .child("Clear all"),
                    )
                }),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn chip(
        &self,
        id: &'static str,
        label: &'static str,
        value: Option<String>,
        open: bool,
        cx: &mut Context<Self>,
        on_open: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        on_clear: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> Div {
        let set = value.is_some();
        let mut chip = div()
            .id(id)
            .debug_selector(move || id.into())
            .flex()
            .items_center()
            .gap_1p5()
            .h(px(26.))
            .pl(px(10.))
            .pr(px(if set { 6. } else { 10. }))
            .rounded(px(13.))
            .border_1()
            .border_color(if open {
                theme::accent()
            } else if set {
                theme::row_selected()
            } else {
                theme::border()
            })
            .bg(if set {
                theme::row_selected()
            } else if open {
                theme::row()
            } else {
                theme::clear()
            })
            .text_color(if set || open {
                theme::text()
            } else {
                theme::text_dim()
            })
            .cursor_pointer()
            .hover(|this| this.text_color(theme::text()))
            .on_click(cx.listener(move |this, _, _, cx| on_open(this, cx)));
        chip = match &value {
            Some(value) => chip
                .child(
                    div()
                        .text_color(theme::text_dim())
                        .child(format!("{label}:")),
                )
                .child(value.clone()),
            None => chip.child(label),
        };
        chip = chip.child(
            svg()
                .path("icons/chevron_down.svg")
                .size(px(12.))
                .text_color(theme::text_dim()),
        );
        if set {
            chip = chip.child(
                div()
                    .id(format!("{id}-clear"))
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(16.))
                    .rounded(px(8.))
                    .bg(theme::row_hover())
                    .hover(|this| this.bg(theme::row()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        on_clear(this, cx)
                    }))
                    .child("×"),
            );
        }
        // the menu hangs under its chip; `deferred` paints it after the
        // listing, which would otherwise draw over it
        div().relative().flex_none().child(chip)
    }

    fn menu_panel(&self, width: f32, cx: &mut Context<Self>) -> Div {
        div()
            .absolute()
            .top(px(30.))
            .left_0()
            .w(px(width))
            .flex()
            .flex_col()
            .gap_px()
            .p(px(6.))
            .rounded_md()
            .bg(theme::sidebar())
            .border_1()
            .border_color(theme::border())
            .shadow_lg()
            .text_size(px(13.))
            .text_color(theme::text())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                this.filter_menu = None;
                cx.notify();
            }))
    }

    fn type_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let today = today();
        let mut counts = [0usize; 7];
        for entry in self.tab().entries.iter() {
            if self.filters.matches_but_type(entry, today)
                && let Some(group) = TypeGroup::of(entry)
            {
                counts[group as usize] += 1;
            }
        }
        let mut panel = self.menu_panel(240., cx);
        for group in TypeGroup::ALL {
            let on = self.filters.types.contains(&group);
            let count = counts[group as usize];
            let none = count == 0 && !on;
            panel = panel.child(
                div()
                    .id(SharedString::from(format!(
                        "filter-type-{}",
                        group as usize
                    )))
                    .debug_selector(move || format!("filter-type-{}", group.label()))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .h(px(30.))
                    .px_2()
                    .rounded_sm()
                    .when(none, |this| this.opacity(0.4))
                    .when(!none, |this| {
                        this.cursor_pointer()
                            .hover(|this| this.bg(theme::row_hover()))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_filters(
                                    |f| {
                                        if !f.types.remove(&group) {
                                            f.types.insert(group);
                                        }
                                    },
                                    cx,
                                )
                            }))
                    })
                    .child(check_box(on))
                    .child(div().flex_1().child(group.label()))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(theme::text_dim())
                            .child(count.to_string()),
                    ),
            );
        }
        gpui::deferred(panel).with_priority(1).into_any_element()
    }

    fn size_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut panel = self.menu_panel(200., cx);
        for (i, range) in SizeRange::ALL.into_iter().enumerate() {
            let on = self.filters.size == range;
            panel = panel.child(
                radio_row(
                    SharedString::from(format!("filter-size-{i}")),
                    range.label().into(),
                    on,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.filter_menu = None;
                    this.set_filters(|f| f.size = range, cx)
                })),
            );
        }
        gpui::deferred(panel).with_priority(1).into_any_element()
    }

    fn date_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(FilterMenu::Modified {
            calendar,
            month,
            start,
            end,
        }) = self.filter_menu.clone()
        else {
            return div().into_any_element();
        };
        let mut panel = self.menu_panel(280., cx);
        for (i, range) in DateRange::PRESETS.into_iter().enumerate() {
            let on = self.filters.date == range && !calendar;
            panel = panel.child(
                radio_row(
                    SharedString::from(format!("filter-date-{i}")),
                    range.label().into(),
                    on,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.filter_menu = None;
                    this.set_filters(|f| f.date = range, cx)
                })),
            );
        }
        let custom_on = calendar || matches!(self.filters.date, DateRange::Custom { .. });
        panel = panel.child(
            radio_row(
                "filter-date-custom".into(),
                "Custom range…".into(),
                custom_on,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(FilterMenu::Modified { calendar, .. }) = &mut this.filter_menu {
                    *calendar = true;
                }
                cx.notify();
            })),
        );
        if calendar {
            panel = panel.child(self.calendar(month, start, end, cx));
        }
        gpui::deferred(panel).with_priority(1).into_any_element()
    }

    fn calendar(
        &self,
        (y, m): (i64, u32),
        start: Option<i64>,
        end: Option<i64>,
        cx: &mut Context<Self>,
    ) -> Div {
        let first = days_from_civil(y, m, 1);
        let (ny, nm) = month_step((y, m), true);
        let len = days_from_civil(ny, nm, 1) - first;
        // 1970-01-01 was a Thursday: Monday-first weekday 3
        let lead = (first + 3).rem_euclid(7);
        let today = today();
        let lo = start;
        let hi = end.or(start);
        let step = |forward: bool| {
            cx.listener(move |this: &mut Self, _: &ClickEvent, _, cx| {
                if let Some(FilterMenu::Modified { month, .. }) = &mut this.filter_menu {
                    *month = month_step(*month, forward);
                }
                cx.notify();
            })
        };
        let mut grid = div().flex().flex_wrap().w_full();
        for name in ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"] {
            grid = grid.child(
                div()
                    .w(relative(1. / 7.))
                    .flex()
                    .justify_center()
                    .text_size(px(11.))
                    .text_color(theme::text_dim())
                    .child(name),
            );
        }
        for _ in 0..lead {
            grid = grid.child(div().w(relative(1. / 7.)).h(px(26.)));
        }
        for d in 0..len {
            let day = first + d;
            let edge = Some(day) == lo || Some(day) == hi;
            let inside = lo.is_some_and(|lo| hi.is_some_and(|hi| (lo..=hi).contains(&day)));
            grid = grid.child(
                div()
                    .id(SharedString::from(format!("cal-{day}")))
                    .debug_selector(move || format!("cal-{}", d + 1))
                    .w(relative(1. / 7.))
                    .h(px(26.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_sm()
                    .text_size(px(12.))
                    .cursor_pointer()
                    .bg(if edge {
                        theme::accent()
                    } else if inside {
                        theme::row_selected()
                    } else {
                        theme::clear()
                    })
                    .text_color(if edge {
                        theme::text()
                    } else if day > today {
                        theme::text_dim()
                    } else {
                        theme::text()
                    })
                    .hover(|this| this.bg(theme::row_hover()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(FilterMenu::Modified { start, end, .. }) = &mut this.filter_menu
                        {
                            match (*start, *end) {
                                (Some(s), None) => {
                                    *start = Some(s.min(day));
                                    *end = Some(s.max(day));
                                }
                                _ => {
                                    *start = Some(day);
                                    *end = None;
                                }
                            }
                        }
                        cx.notify();
                    }))
                    .child((d + 1).to_string()),
            );
        }
        let picked = match (lo, hi) {
            (Some(lo), Some(hi)) => DateRange::Custom { from: lo, to: hi }.label(),
            _ => "Click a start and an end day".into(),
        };
        div()
            .flex()
            .flex_col()
            .gap_1p5()
            .p_2()
            .mt_1()
            .border_t_1()
            .border_color(theme::border())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .id("cal-prev")
                            .cursor_pointer()
                            .on_click(step(false))
                            .child(
                                svg()
                                    .path("icons/chevron_left.svg")
                                    .size(px(14.))
                                    .text_color(theme::text_dim()),
                            ),
                    )
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("{} {y}", MONTHS[m as usize - 1])),
                    )
                    .child(
                        div()
                            .id("cal-next")
                            .cursor_pointer()
                            .on_click(step(true))
                            .child(
                                svg()
                                    .path("icons/chevron_right.svg")
                                    .size(px(14.))
                                    .text_color(theme::text_dim()),
                            ),
                    ),
            )
            .child(grid)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_size(px(12.))
                    .text_color(theme::text_dim())
                    .child(picked)
                    .when(lo.is_some(), |row| {
                        row.child(
                            div()
                                .id("cal-apply")
                                .debug_selector(|| "cal-apply".into())
                                .px(px(10.))
                                .rounded_sm()
                                .border_1()
                                .border_color(theme::border())
                                .bg(theme::row_selected())
                                .text_color(theme::text())
                                .cursor_pointer()
                                .hover(|this| this.bg(theme::row_hover()))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let (Some(from), Some(to)) = (lo, hi) else {
                                        return;
                                    };
                                    this.filter_menu = None;
                                    this.set_filters(
                                        |f| f.date = DateRange::Custom { from, to },
                                        cx,
                                    )
                                }))
                                .child("Apply"),
                        )
                    }),
            )
    }

    /// The listing's message when the filters hide every row.
    pub(super) fn filter_empty_state(&self, cx: &mut Context<Self>) -> Option<Div> {
        if !self.filters.is_active()
            || self.tab().entries.is_empty()
            || !self.visible_indices().is_empty()
        {
            return None;
        }
        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(10.))
                .text_color(theme::text_dim())
                .child(
                    svg()
                        .path("icons/filter.svg")
                        .size(px(32.))
                        .text_color(theme::text_dim()),
                )
                .child(
                    div()
                        .text_size(px(15.))
                        .text_color(theme::text())
                        .child("No files match these filters"),
                )
                .child(
                    div()
                        .id("filter-empty-clear")
                        .debug_selector(|| "filter-empty-clear".into())
                        .mt_1()
                        .px(px(14.))
                        .py_1()
                        .rounded_sm()
                        .border_1()
                        .border_color(theme::border())
                        .bg(theme::row_selected())
                        .text_color(theme::text())
                        .cursor_pointer()
                        .hover(|this| this.bg(theme::row_hover()))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.clear_filters();
                            cx.notify();
                        }))
                        .child("Clear filters"),
                ),
        )
    }
}

fn check_box(on: bool) -> Div {
    div()
        .flex_none()
        .size(px(16.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .border_1()
        .border_color(if on { theme::accent() } else { theme::border() })
        .bg(if on { theme::accent() } else { theme::clear() })
        .when(on, |this| {
            this.child(
                svg()
                    .path("icons/check.svg")
                    .size(px(11.))
                    .text_color(theme::text()),
            )
        })
}

fn radio_row(id: SharedString, label: SharedString, on: bool) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap(px(10.))
        .h(px(30.))
        .px_2()
        .rounded_sm()
        .cursor_pointer()
        .bg(if on { theme::row() } else { theme::clear() })
        .hover(|this| this.bg(theme::row_hover()))
        .child(
            div()
                .flex_none()
                .size(px(16.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(8.))
                .border_1()
                .border_color(if on { theme::accent() } else { theme::border() })
                .when(on, |this| {
                    this.child(div().size(px(8.)).rounded(px(4.)).bg(theme::accent()))
                }),
        )
        .child(label)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, is_dir: bool, size: Option<u64>, modified: Option<i64>) -> Entry {
        Entry {
            key: PathBuf::from(name),
            path: PathBuf::from(name),
            name: name.into(),
            is_dir,
            size,
            modified,
            item: None,
            rel: None,
            mime: None,
            content_hit: false,
            hit_line: None,
        }
    }

    #[test]
    fn dates_round_trip() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(
            days_from_civil(2026, 12, 9),
            days_from_civil(2026, 12, 1) + 8
        );
        for day in [-800, 0, 59, 365, 20_000, 20_796] {
            let (y, m, d) = civil(day);
            assert_eq!(days_from_civil(y, m, d), day);
        }
        // 2026-12-01 is a Tuesday: Monday-first weekday 1
        assert_eq!((days_from_civil(2026, 12, 1) + 3).rem_euclid(7), 1);
    }

    #[test]
    fn types_group_by_extension_and_mime() {
        let group = |name: &str| TypeGroup::of(&entry(name, false, Some(1), None));
        assert_eq!(group("beach.jpg"), Some(TypeGroup::Images));
        assert_eq!(group("IMG_2044.heic"), Some(TypeGroup::Images));
        assert_eq!(group("ticket.pdf"), Some(TypeGroup::Documents));
        assert_eq!(group("budget.ods"), Some(TypeGroup::Documents));
        assert_eq!(group("song.flac"), Some(TypeGroup::Audio));
        assert_eq!(group("clip.mkv"), Some(TypeGroup::Video));
        assert_eq!(group("photos.zip"), Some(TypeGroup::Archives));
        assert_eq!(group("main.rs"), Some(TypeGroup::Text));
        assert_eq!(group("mystery.bin"), None);
        assert_eq!(
            TypeGroup::of(&entry("Screenshots", true, None, None)),
            Some(TypeGroup::Folders)
        );
    }

    #[test]
    fn filters_combine() {
        let day = 86_400;
        let today = 20_000;
        // noon UTC lands on the same local day in any time zone, since
        // a file's day is now worked out in this computer's own zone
        let noon = |d: i64| d * day + 12 * 3600;
        let mut filters = Filters::default();
        let photo = entry("a.png", false, Some(3 * MB), Some(noon(today - 3)));
        let old_pdf = entry("b.pdf", false, Some(80_000), Some(noon(today - 40)));
        let folder = entry("dir", true, None, Some(noon(today)));
        assert!(!filters.is_active());
        assert!(filters.matches(&folder, today));

        filters.types.insert(TypeGroup::Images);
        filters.types.insert(TypeGroup::Documents);
        assert!(filters.matches(&photo, today) && filters.matches(&old_pdf, today));
        assert!(!filters.matches(&folder, today));
        assert_eq!(filters.types_label().as_deref(), Some("Images, Documents"));

        filters.date = DateRange::Last7;
        assert!(filters.matches(&photo, today));
        assert!(!filters.matches(&old_pdf, today));

        filters.size = SizeRange::Under1M;
        assert!(!filters.matches(&photo, today), "3 MB is not under 1 MB");
        filters.size = SizeRange::M1To100;
        assert!(filters.matches(&photo, today));

        filters.date = DateRange::Custom {
            from: today - 40,
            to: today - 40,
        };
        filters.size = SizeRange::Any;
        assert!(filters.matches(&old_pdf, today) && !filters.matches(&photo, today));
        // a size range leaves folders out: they have no size
        let mut sized = Filters::default();
        sized.size = SizeRange::Under1M;
        assert!(!sized.matches(&folder, today));
    }

    #[test]
    fn the_day_turns_at_local_midnight() {
        // 23:30 UTC is already the next day two hours east
        let secs = 20_000 * 86_400 + 23 * 3600 + 1800;
        assert_eq!(local_day(secs, 0), 20_000);
        assert_eq!(local_day(secs, 2 * 3600), 20_001);
    }

    /// The listing shows only what the filters let through, the type
    /// menu's counts follow, and a navigation clears them.
    #[test]
    fn filters_narrow_the_listing_and_reset_on_navigation() {
        let lab = Lab::new("filters");
        std::fs::write(lab.dir.join("photo.png"), b"x").unwrap();
        std::fs::write(lab.dir.join("doc.pdf"), b"x").unwrap();
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        app.run_until_parked();
        window.update(|browser, _, cx| {
            let all = browser.visible_indices().len();
            browser.set_filters(
                |f| {
                    f.types.insert(TypeGroup::Images);
                },
                cx,
            );
            let names: Vec<String> = browser
                .visible_indices()
                .iter()
                .map(|&ix| browser.tab().entries[ix].name.clone())
                .collect();
            assert_eq!(names, vec!["photo.png".to_string()], "out of {all}");
            browser.set_filters(|f| f.size = SizeRange::Over1G, cx);
            assert!(browser.visible_indices().is_empty());
            assert!(browser.filter_empty_state(cx).is_some());
            browser.load_source(Source::Dir(lab.dir.join("sub")), cx);
            assert!(
                !browser.filters.is_active(),
                "a new folder starts unfiltered"
            );
        });
    }

    /// Every menu draws, the calendar picks a range, and Apply sets it.
    #[test]
    fn the_menus_draw_and_the_calendar_applies_a_range() {
        let lab = Lab::new("filter-menus");
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| browser.toggle_filter_bar(cx));
        app.run_until_parked();
        for menu in [FilterMenu::Type, FilterMenu::Size] {
            window.update(|browser, _, cx| browser.open_filter_menu(menu.clone(), cx));
            app.run_until_parked();
        }
        let first = days_from_civil(2026, 12, 1);
        window.update(|browser, _, cx| {
            browser.open_filter_menu(
                FilterMenu::Modified {
                    calendar: true,
                    month: (2026, 12),
                    start: None,
                    end: None,
                },
                cx,
            )
        });
        app.run_until_parked();
        for day in [8, 1] {
            let selector = format!("cal-{day}");
            let bounds = window
                .update(|_, window, _| window.debug_element_bounds(&selector))
                .expect("the calendar draws its days");
            window.simulate_click(bounds.center(), MouseButton::Left);
            app.run_until_parked();
        }
        let apply = window
            .update(|_, window, _| window.debug_element_bounds("cal-apply"))
            .expect("Apply shows once a day is picked");
        window.simulate_click(apply.center(), MouseButton::Left);
        app.run_until_parked();
        window.update(|browser, _, _| {
            assert_eq!(
                browser.filters.date,
                DateRange::Custom {
                    from: first,
                    to: first + 7
                }
            );
            assert!(browser.filter_menu.is_none());
        });
    }
}
