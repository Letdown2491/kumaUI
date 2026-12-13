//! The Widgets page: what is on the bar, in order. Widgets are added
//! to a section, dragged between them, and removed.

use std::sync::Arc;

use gpui::{
    ClickEvent, Context, DragMoveEvent, Entity, FocusHandle, FontWeight, Render, SharedString,
    Stateful, Window, div, img, prelude::*, px, rgb, svg,
};
use kuma_platform::design;

use super::{Page, SettingsView};
use crate::imaging::IconImage;
use crate::keys::{Follow, KeyTarget as _};
use crate::panel_kit as kit;
use crate::settings::{
    MODES_DATA, SECTIONS, Section, Settings, WIDGETS, WidgetConfig, WidgetKind, WidgetMode,
    WidgetRef,
};
use crate::widgets::CustomWidget;

/// The list of widgets to add: its width, how tall it may grow before
/// it scrolls, and its rows.
const ADD_WIDTH: f32 = 308.;
const ADD_MAX: f32 = 360.;
const ADD_ROW: f32 = 36.;
const ADD_ROW_NOTED: f32 = 48.;

/// The gap a dragged widget would land in.
type Gap = (Section, usize);

/// The page's own state, kept by the settings view.
#[derive(Default)]
pub(super) struct WidgetsPage {
    drop: Option<Gap>,
    /// The widget being dragged. Only meaningful during a drag.
    dragged: Option<WidgetRef>,
    /// The section being added to, and how far down the page its
    /// button was clicked.
    adding: Option<(Section, f32)>,
    /// On the Add list while it is open, so that the next key goes
    /// into it.
    menu_focus: Option<FocusHandle>,
    menu_follow: Follow,
    /// Where the page is on the screen, as last drawn.
    top: crate::controls::TrackStash,
}

impl WidgetsPage {
    pub(super) fn close_menu(&mut self) {
        self.adding = None;
        self.menu_focus = None;
    }
}

struct WidgetDrag {
    from: Section,
    index: usize,
}

/// What follows the pointer during a drag.
struct Ghost {
    icon: RowIcon,
    label: String,
}

impl Render for Ghost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let theme = crate::theme::current();
        div()
            .flex()
            .items_center()
            .gap(px(design::SPACE_MD))
            .h(px(44.))
            .px(px(design::SPACE_MD))
            .rounded(px(design::RADIUS_INNER))
            .bg(rgb(theme.surface_hover))
            .shadow_lg()
            .text_size(px(design::TEXT_BODY))
            .text_color(rgb(theme.text))
            .child(grip())
            .child(self.icon.element())
            .child(self.label.clone())
    }
}

#[derive(Clone)]
enum RowIcon {
    Path(&'static str),
    Image(Arc<IconImage>),
}

impl RowIcon {
    fn element(&self) -> gpui::AnyElement {
        let color = rgb(crate::theme::current().text);
        let of = |icon: gpui::Svg| icon.size(px(16.)).flex_none().text_color(color);
        match self {
            RowIcon::Path(path) => of(svg().path(*path)).into_any_element(),
            RowIcon::Image(image) => match &**image {
                IconImage::Raster(raster) => img(gpui::ImageSource::Render(raster.clone()))
                    .size(px(16.))
                    .flex_none()
                    .into_any_element(),
                IconImage::Svg(bytes) => of(svg().data(bytes)).into_any_element(),
            },
        }
    }
}

fn grip() -> gpui::Svg {
    svg()
        .path("icons/grip.svg")
        .size(px(16.))
        .flex_none()
        .text_color(rgb(crate::theme::current().text_dim))
}

fn custom_icon(widget: &CustomWidget) -> RowIcon {
    widget
        .icon
        .as_ref()
        .and_then(|icon| {
            let key = crate::widgets::icon_key(icon, &widget.dir);
            // an svg takes the text's color, a raster keeps its own
            crate::imaging::resolve_svg(&key).or_else(|| crate::imaging::resolve(&key, 16))
        })
        .map_or(RowIcon::Path("icons/puzzle.svg"), RowIcon::Image)
}

/// A widget that can be added.
struct Choice {
    widget: WidgetRef,
    icon: RowIcon,
    label: String,
    note: Option<&'static str>,
}

impl Choice {
    fn height(&self) -> f32 {
        if self.note.is_some() {
            ADD_ROW_NOTED
        } else {
            ADD_ROW
        }
    }
}

/// Where the list goes: just under the click, or as far up as it must
/// to fit on the page.
fn menu_top(click: f32, height: f32, page: f32) -> f32 {
    (click + design::SPACE_LG).min(page - height).max(0.)
}

impl SettingsView {
    /// Widgets that are not on the bar, by name.
    fn choices(&self, cx: &Context<Self>) -> Vec<Choice> {
        let settings = self.settings.read(cx);
        let builtin = WIDGETS
            .iter()
            .map(|spec| spec.kind)
            // kumaOS's own: it can do nothing anywhere else
            .filter(|&kind| kind != WidgetKind::Updates || crate::updates::kuma_available())
            .map(|kind| Choice {
                widget: WidgetRef::Builtin(kind),
                icon: RowIcon::Path(kind.list_icon()),
                label: kind.label().to_string(),
                note: kind.shows_when(),
            });
        let custom = self.installed(cx).map(|widget| Choice {
            widget: WidgetRef::Custom(widget.id.clone()),
            icon: custom_icon(widget),
            label: widget.label.clone(),
            note: None,
        });
        let mut choices: Vec<Choice> = builtin
            .chain(custom)
            .filter(|choice| !settings.is_present(&choice.widget))
            .collect();
        choices.sort_by_key(|choice| choice.label.to_lowercase());
        choices
    }

    fn installed<'a>(&self, cx: &'a Context<Self>) -> impl Iterator<Item = &'a CustomWidget> {
        let user = crate::widgets::user_dir();
        let widgets = self.widgets.read(cx).widgets().iter();
        widgets.filter(move |widget| widget.dir.starts_with(&user))
    }

    /// Takes `height` of the panel, which is all a list can open over.
    pub(super) fn widgets_page(&self, height: f32, cx: &mut Context<Self>) -> Stateful<gpui::Div> {
        let user = crate::widgets::user_dir();
        let pool: Vec<CustomWidget> = self
            .widgets
            .read(cx)
            .widgets()
            .iter()
            .filter(|widget| !widget.dir.starts_with(&user))
            .cloned()
            .collect();
        let sections = SECTIONS.map(|section| self.widget_section(section, cx));
        let top = self.widgets_page.top.clone();
        let list = self.follow[Page::Widgets as usize].keep(
            div()
                .id("widgets-list")
                .size_full()
                .flex()
                .flex_col()
                .gap(px(design::SPACE_MD))
                .overflow_y_scroll()
                .child(kit::card_note(
                    "Drag to reorder, or to move between sections.",
                ))
                .children(sections)
                .when(!pool.is_empty(), |el| {
                    el.child(kit::card_title("Available to install"))
                        .children(pool.iter().map(|widget| self.pool_row(widget, cx)))
                }),
        );
        div()
            .id("page-widgets")
            .relative()
            .flex_none()
            .h(px(height))
            .on_mouse_up(
                gpui::MouseButton::Left,
                cx.listener(|this, _, _, _| this.widgets_page.drop = None),
            )
            .child(
                gpui::canvas(move |bounds, _, _| top.set(Some(bounds)), |_, _, _, _| {})
                    .absolute()
                    .size_full(),
            )
            .child(list)
            .children(
                self.widgets_page
                    .adding
                    .map(|(section, click)| self.add_menu(section, click, height, cx)),
            )
    }

    fn widget_section(&self, section: Section, cx: &mut Context<Self>) -> Stateful<gpui::Div> {
        let theme = crate::theme::current();
        let widgets = self.settings.read(cx).widgets(section).to_vec();
        let count = widgets.len();
        let drop = self.widgets_page.drop.filter(|_| cx.has_active_drag());
        let line = || {
            div()
                .w_full()
                .h(px(3.))
                .rounded_full()
                .bg(rgb(theme.accent))
        };
        let mut rows = Vec::new();
        for (index, widget) in widgets.into_iter().enumerate() {
            if drop == Some((section, index)) {
                rows.push(line().into_any_element());
            }
            rows.push(
                self.placed_row(section, index, widget, cx)
                    .into_any_element(),
            );
        }
        if drop == Some((section, count)) {
            rows.push(line().into_any_element());
        }
        let open = matches!(self.widgets_page.adding, Some((adding, _)) if adding == section);
        let add = div()
            .id(SharedString::from(format!("add-{section:?}")))
            .flex()
            .items_center()
            .gap(px(6.))
            .h(px(32.))
            .px(px(10.))
            .rounded(px(design::RADIUS_CONTROL))
            .when(open, |el| el.bg(rgb(theme.surface)))
            .hover(|el| el.bg(rgb(crate::theme::current().surface)))
            .cursor_pointer()
            .text_size(px(design::TEXT_BODY))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(theme.accent))
            .child(
                svg()
                    .path("icons/plus.svg")
                    .size(px(14.))
                    .text_color(rgb(theme.accent)),
            )
            .child("Add")
            .key_stop()
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                let focus = cx.focus_handle();
                focus.focus(window, cx);
                this.widgets_page.menu_focus = Some(focus);
                let page = this
                    .widgets_page
                    .top
                    .get()
                    .map_or(px(0.), |page| page.top());
                let click = f32::from(event.position().y - page);
                this.widgets_page.adding = Some((section, click));
                cx.notify();
            }));
        div()
            .id(SharedString::from(format!("section-{section:?}")))
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(kit::card_title(section.label()))
                    .child(add),
            )
            .children(rows)
            .when(count == 0, |el| {
                el.child(kit::card_note("Nothing here yet."))
            })
            // anywhere else in the section is its end. This hears the
            // move before the rows do, so a row under the pointer wins.
            // Every section hears every move, hence the bounds check
            .on_drag_move(
                cx.listener(move |this, event: &DragMoveEvent<WidgetDrag>, _, cx| {
                    if event.bounds.contains(&event.event.position) {
                        this.widgets_page.drop = Some((section, count));
                        cx.notify();
                    }
                }),
            )
            .on_drop(cx.listener(|this, drag: &WidgetDrag, _, cx| this.drop_widget(drag, cx)))
    }

    /// Put a dragged widget where the line is.
    fn drop_widget(&mut self, drag: &WidgetDrag, cx: &mut Context<Self>) {
        if let Some((to, at)) = self.widgets_page.drop.take() {
            self.settings.update(cx, |settings, cx| {
                settings.move_widget(drag.from, drag.index, to, at, cx);
            });
        }
        cx.notify();
    }

    fn placed_row(
        &self,
        section: Section,
        index: usize,
        widget: WidgetConfig,
        cx: &mut Context<Self>,
    ) -> Stateful<gpui::Div> {
        let theme = crate::theme::current();
        let WidgetConfig { kind, mode } = widget;
        let (icon, label, modes) = match &kind {
            WidgetRef::Builtin(builtin) => (
                RowIcon::Path(builtin.list_icon()),
                builtin.label().to_string(),
                builtin.modes(),
            ),
            WidgetRef::Custom(id) => match self.installed(cx).find(|widget| widget.id == *id) {
                Some(widget) => (custom_icon(widget), widget.label.clone(), MODES_DATA),
                None => (RowIcon::Path("icons/puzzle.svg"), id.clone(), MODES_DATA),
            },
        };
        let builtin = kind.builtin();
        let key = kind.key();
        let faded = cx.has_active_drag() && self.widgets_page.dragged.as_ref() == Some(&kind);
        let choices = (modes.len() > 1).then(|| {
            self.segmented(
                &format!("mode-{key}"),
                modes,
                mode,
                move |mode| mode_label(builtin, mode).to_string(),
                move |settings: &mut Settings, mode, cx| {
                    settings.set_mode(section, index, mode, cx)
                },
            )
        });
        let remove = div()
            .id(SharedString::from(format!("remove-{key}")))
            .size(px(36.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(design::RADIUS_CONTROL))
            .cursor_pointer()
            .hover(|el| el.bg(rgb(crate::theme::current().surface_hover)))
            .tooltip(kit::text_tooltip(format!("Remove {label}").into()))
            .child(
                svg()
                    .path("icons/x.svg")
                    .size(px(16.))
                    .text_color(rgb(theme.text)),
            )
            .key_stop()
            .on_click(cx.listener(move |this, _, _, cx| {
                this.settings
                    .update(cx, |settings, cx| settings.remove(section, index, cx));
            }));
        let ghost = (icon.clone(), label.clone());
        let view: gpui::WeakEntity<Self> = cx.weak_entity();
        div()
            .id(SharedString::from(format!("widget-{key}")))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(design::SPACE_MD))
            .min_h(px(44.))
            .pl(px(design::SPACE_MD))
            .pr(px(design::SPACE_XS))
            .rounded(px(design::RADIUS_INNER))
            .bg(rgb(theme.surface))
            .when(faded, |el| el.opacity(0.4))
            .cursor_grab()
            .child(grip())
            .child(icon.element())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(design::TEXT_BODY))
                    .text_color(rgb(theme.text))
                    .child(div().truncate().child(label))
                    // one that is hidden now can look broken
                    .children(builtin.and_then(WidgetKind::shows_when).map(|when| {
                        div()
                            .pb(px(2.))
                            .text_size(px(design::TEXT_SMALL))
                            .text_color(rgb(theme.text_dim))
                            .truncate()
                            .child(when)
                    })),
            )
            .children(choices)
            .child(remove)
            .on_drag(
                WidgetDrag {
                    from: section,
                    index,
                },
                move |_, _, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.widgets_page.dragged = Some(kind.clone());
                        cx.notify();
                    });
                    let (icon, label) = ghost.clone();
                    let ghost: Entity<Ghost> = cx.new(|_| Ghost { icon, label });
                    ghost
                },
            )
            .on_drag_move(
                cx.listener(move |this, event: &DragMoveEvent<WidgetDrag>, _, cx| {
                    if event.bounds.contains(&event.event.position) {
                        // past its middle is the gap after it
                        let after = event.event.position.y > event.bounds.center().y;
                        this.widgets_page.drop = Some((section, index + usize::from(after)));
                        cx.notify();
                    }
                }),
            )
    }

    /// The list of widgets to add, over the page. The page behind it
    /// takes the click that closes it.
    fn add_menu(
        &self,
        section: Section,
        click: f32,
        page: f32,
        cx: &mut Context<Self>,
    ) -> Stateful<gpui::Div> {
        let theme = crate::theme::current();
        let choices = self.choices(cx);
        let rows: f32 = choices.iter().map(Choice::height).sum();
        let height = (rows.max(ADD_ROW) + 2. * design::SPACE_SM)
            .min(ADD_MAX)
            .min(page);
        let empty = choices.is_empty();
        let list = self.widgets_page.menu_follow.keep(
            div()
                .id("add-menu")
                .when_some(self.widgets_page.menu_focus.as_ref(), |el, focus| {
                    el.track_focus(focus)
                })
                .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                    // the list closes, and not the panel with it
                    if event.keystroke.key == "escape" {
                        this.widgets_page.close_menu();
                        cx.stop_propagation();
                        cx.notify();
                    }
                }))
                .occlude()
                .absolute()
                .right_0()
                .top(px(menu_top(click, height, page)))
                .w(px(ADD_WIDTH))
                .h(px(height))
                .p(px(design::SPACE_SM))
                .flex()
                .flex_col()
                .overflow_y_scroll()
                .rounded(px(design::RADIUS_INNER))
                .bg(rgb(theme.surface))
                .shadow_lg()
                .when(empty, |el| {
                    el.child(kit::card_note("Every widget is already on the bar."))
                })
                .children(choices.into_iter().map(|choice| {
                    let height = choice.height();
                    let Choice {
                        widget,
                        icon,
                        label,
                        note,
                    } = choice;
                    div()
                        .id(SharedString::from(format!("choose-{}", widget.key())))
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(design::SPACE_MD))
                        .h(px(height))
                        .px(px(design::SPACE_MD))
                        .rounded(px(design::RADIUS_CONTROL))
                        .cursor_pointer()
                        .hover(|el| el.bg(rgb(crate::theme::current().surface_hover)))
                        .child(icon.element())
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(design::TEXT_BODY))
                                .text_color(rgb(theme.text))
                                .child(div().truncate().child(label))
                                .children(note.map(|note| {
                                    div()
                                        .text_size(px(design::TEXT_SMALL))
                                        .text_color(rgb(theme.text_dim))
                                        .truncate()
                                        .child(note)
                                })),
                        )
                        .key_stop()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let widget = widget.clone();
                            this.settings
                                .update(cx, |settings, cx| settings.add(widget, section, cx));
                            this.widgets_page.close_menu();
                            cx.notify();
                        }))
                })),
        );
        div()
            .id("add-menu-page")
            .absolute()
            .inset_0()
            .occlude()
            .on_click(cx.listener(|this, _, _, cx| {
                this.widgets_page.close_menu();
                cx.notify();
            }))
            .child(list)
    }

    /// A widget that can be installed. Install copies its directory to
    /// the user's own, and it can be added like any other.
    fn pool_row(&self, widget: &CustomWidget, cx: &mut Context<Self>) -> Stateful<gpui::Div> {
        let id = widget.id.clone();
        kit::setting_row(
            &widget.label,
            kit::button(
                format!("widget-install-{id}"),
                "Install",
                Some("icons/download.svg"),
                kit::ButtonVariant::Primary,
                cx.listener(move |this, _, _, cx| {
                    this.widgets.update(cx, |state, _| {
                        if let Some(widget) = state.widgets().iter().find(|w| w.id == id)
                            && let Err(err) = crate::widgets::install(widget)
                        {
                            log::error!("installing widget {id:?} failed: {err}");
                        }
                    });
                }),
            ),
        )
    }
}

/// What a widget's choice of display is called. These two add numbers
/// rather than words.
fn mode_label(kind: Option<WidgetKind>, mode: WidgetMode) -> &'static str {
    match (kind, mode) {
        (Some(WidgetKind::System | WidgetKind::Status), WidgetMode::IconText) => "Icon and numbers",
        (_, mode) => mode.label(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_add_list_stays_on_the_page() {
        // under the button when there is room
        assert_eq!(menu_top(100., 200., 600.), 116.);
        // up to fit when there is not, but never off the top
        assert_eq!(menu_top(500., 200., 600.), 400.);
        assert_eq!(menu_top(50., 300., 250.), 0.);
    }

    #[test]
    fn displays_are_named_for_what_they_add() {
        let name = |kind| mode_label(kind, WidgetMode::IconText);
        assert_eq!(name(Some(WidgetKind::System)), "Icon and numbers");
        assert_eq!(name(Some(WidgetKind::Internet)), "Icon and text");
        assert_eq!(name(None), "Icon and text");
    }
}
