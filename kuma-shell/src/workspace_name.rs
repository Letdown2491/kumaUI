//! Naming a workspace from the bar (#165): a right-click on a workspace
//! opens this card under it. The name is set at once and kept in
//! niri's local.kdl, so it lasts after you log out. Apps chosen to open
//! on the workspace follow its new name.

use gpui::{
    App, Context, Entity, FocusHandle, FontWeight, KeyDownEvent, Render, Window, div, prelude::*,
    px, rgb,
};
use kuma_platform::design;

use crate::panel_kit as kit;
use crate::session::{SessionState, Workspace};
use crate::settings::{Settings, WorkspacePick};

/// The longest name the card takes, in characters: a bar button holds
/// about this much.
const MAX_NAME: usize = 32;

/// The workspace being named, as the bar saw it.
#[derive(Clone, Debug, PartialEq)]
pub struct NameTarget {
    pub id: u64,
    pub idx: u8,
    /// Its name now, if it has one.
    pub name: Option<String>,
    pub output: Option<String>,
}

impl NameTarget {
    pub fn of(workspace: &Workspace) -> Self {
        Self {
            id: workspace.id,
            idx: workspace.idx,
            name: workspace.own_name().map(str::to_string),
            output: workspace.output.clone(),
        }
    }

    /// What apps chose to open here are saved as.
    fn pick(&self) -> WorkspacePick {
        match &self.name {
            Some(name) => WorkspacePick::Name(name.clone()),
            None => WorkspacePick::Number(self.idx),
        }
    }
}

/// The name to save, or why not: None when there is nothing to say,
/// such as an empty field or the name it has already.
fn check(
    text: &str,
    target: &NameTarget,
    workspaces: &[Workspace],
) -> Result<String, Option<String>> {
    let name = text.trim();
    if name.is_empty() || target.name.as_deref() == Some(name) {
        return Err(None);
    }
    if name.chars().all(|c| c.is_ascii_digit()) {
        return Err(Some("Use at least one letter, as numbers change.".into()));
    }
    if !crate::displays::storable_name(name) {
        return Err(Some(
            "Quotes, backslashes and hidden characters can't go in a name.".into(),
        ));
    }
    if name.chars().count() > MAX_NAME {
        return Err(Some(format!("Use {MAX_NAME} characters at most.")));
    }
    if let Some(other) = workspaces.iter().find(|workspace| {
        workspace.id != target.id
            && workspace
                .own_name()
                .is_some_and(|other| other.eq_ignore_ascii_case(name))
    }) {
        return Err(Some(format!(
            "Another workspace is called {}.",
            other.own_name().unwrap_or(name)
        )));
    }
    Ok(name.to_string())
}

/// "Michi opens here", "Michi and Zen open here": the apps that open
/// on the workspace.
fn apps_open_here(names: &[String]) -> Option<String> {
    match names {
        [] => None,
        [one] => Some(format!("{one} opens here.")),
        [rest @ .., last] => Some(format!("{} and {last} open here.", rest.join(", "))),
    }
}

pub struct WorkspaceNameView {
    focus: FocusHandle,
    geometry: crate::panel::PanelGeometry,
    settings: Entity<Settings>,
    session: Entity<SessionState>,
    target: Option<NameTarget>,
    text: String,
    selected: bool,
    composing: Option<String>,
    error: Option<String>,
    /// Saving: the buttons wait.
    busy: bool,
    /// The installed apps' names, for the hint.
    apps: Vec<crate::launcher::AppEntry>,
}

impl WorkspaceNameView {
    pub fn new(
        target: Option<NameTarget>,
        settings: Entity<Settings>,
        session: Entity<SessionState>,
        window: &mut Window,
        cx: &mut Context<Self>,
        geometry: crate::panel::PanelGeometry,
    ) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        cx.observe(&session, |_, _, cx| cx.notify()).detach();
        cx.spawn(async move |this, cx| {
            let apps = cx
                .background_spawn(async { crate::launcher::load_apps_by_id() })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.apps = apps;
                cx.notify();
            });
        })
        .detach();
        Self {
            focus,
            geometry,
            settings,
            session,
            text: target
                .as_ref()
                .and_then(|target| target.name.clone())
                .unwrap_or_default(),
            target,
            selected: false,
            composing: None,
            error: None,
            busy: false,
            apps: Vec::new(),
        }
    }

    /// The apps chosen to open on the workspace, by name.
    fn apps_here(&self, target: &NameTarget, cx: &App) -> Vec<String> {
        let pick = target.pick();
        self.settings
            .read(cx)
            .dock
            .workspaces
            .iter()
            .filter(|(_, chosen)| **chosen == pick)
            .map(|(id, _)| {
                self.apps
                    .iter()
                    .find(|app| app.id.eq_ignore_ascii_case(id))
                    .map(|app| app.name.clone())
                    .unwrap_or_else(|| id.clone())
            })
            .collect()
    }

    /// Name it `name`, or take its name away.
    fn save(&mut self, name: Option<String>, cx: &mut Context<Self>) {
        let Some(target) = self.target.clone() else {
            return;
        };
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let saved = cx
                .background_spawn({
                    let target = target.clone();
                    let name = name.clone();
                    async move {
                        crate::session::name_workspace(
                            target.id,
                            target.name.as_deref(),
                            name.as_deref(),
                            target.output.as_deref(),
                        )
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                // apps chosen to open here follow it
                let from = target.pick();
                let to = match &name {
                    Some(name) => WorkspacePick::Name(name.clone()),
                    None => WorkspacePick::Number(target.idx),
                };
                // the name is set, even where the store failed
                if saved.is_ok() {
                    this.settings.update(cx, |settings, cx| {
                        let apps: Vec<String> = settings
                            .dock
                            .workspaces
                            .iter()
                            .filter(|(_, pick)| **pick == from)
                            .map(|(id, _)| id.clone())
                            .collect();
                        settings.follow_workspace(&from, &to, &apps, cx);
                    });
                }
                match saved {
                    Ok(Ok(())) => crate::panel::close_panels(cx),
                    Ok(Err(err)) => {
                        log::error!(
                            "naming workspace {}: local.kdl not changed: {err:#}",
                            target.id
                        );
                        this.error = Some(
                            "Named, but only until you log out: the name couldn't be saved.".into(),
                        );
                        cx.notify();
                    }
                    Err(err) => {
                        log::error!("naming workspace {} failed: {err:#}", target.id);
                        this.error = Some("The name couldn't be set. Try again.".into());
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let mut selected = std::mem::take(&mut self.selected);
        match event.keystroke.key.as_str() {
            "enter" => {
                cx.stop_propagation();
                let workspaces = self.session.read(cx).workspaces().to_vec();
                if let Some(target) = &self.target {
                    match check(&self.text, target, &workspaces) {
                        Ok(name) => self.save(Some(name), cx),
                        Err(Some(problem)) => {
                            self.error = Some(problem);
                            cx.notify();
                        }
                        Err(None) => {}
                    }
                }
            }
            "escape" => {
                cx.stop_propagation();
                crate::panel::close_panels(cx);
            }
            _ => {
                if crate::typing::edit(&mut self.text, &mut selected, &event.keystroke, cx) {
                    // typed here, so gpui doesn't type it again through
                    // the input method's handler
                    cx.stop_propagation();
                    self.error = None;
                    cx.notify();
                }
                self.selected = selected;
            }
        }
    }
}

impl kuma_platform::ime::ImeField for WorkspaceNameView {
    fn ime_state(&self, _: &App) -> Option<kuma_platform::ime::ImeState> {
        Some(kuma_platform::ime::ImeState {
            before: self.text.clone(),
            after: String::new(),
            composing: self.composing.clone(),
        })
    }

    fn ime_edit(
        &mut self,
        edit: kuma_platform::ime::ImeEdit,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if crate::typing::ime_edit(
            &mut self.text,
            &mut self.selected,
            &mut self.composing,
            edit,
        ) {
            self.error = None;
        }
        cx.notify();
    }
}

impl Render for WorkspaceNameView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = crate::theme::current();
        let Some(target) = self.target.clone() else {
            return crate::panel::measured_chrome(
                self.geometry,
                div(),
                |this| &mut this.geometry.height,
                window,
                cx,
            );
        };
        let workspaces = self.session.read(cx).workspaces().to_vec();
        let checked = check(&self.text, &target, &workspaces);
        let problem = self
            .error
            .clone()
            .or_else(|| checked.clone().err().flatten());
        let title = match &target.name {
            Some(name) => format!("Rename {name}"),
            None => format!("Name workspace {}", target.idx),
        };
        let hint = match apps_open_here(&self.apps_here(&target, cx)) {
            Some(apps) => format!("The name lasts after you log out. {apps}"),
            None => "The name lasts after you log out.".to_string(),
        };
        let focused = self.focus.is_focused(window);

        let field = div()
            .id("workspace-name-field")
            .h(px(36.))
            .px(px(design::SPACE_MD))
            .flex()
            .items_center()
            .overflow_hidden()
            .rounded(px(design::RADIUS_CONTROL))
            .bg(rgb(theme.inset))
            .border_2()
            .border_color(rgb(if problem.is_some() {
                crate::theme::URGENT
            } else if focused {
                theme.accent
            } else {
                theme.divider
            }))
            .cursor_text()
            .text_size(px(design::TEXT_BODY))
            .text_color(rgb(theme.text))
            .relative()
            .child(kuma_platform::ime::anchor(cx.entity(), self.focus.clone()))
            .child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .child(crate::typing::text(self.text.clone(), self.selected)),
            )
            .when_some(self.composing.clone(), |el, composing| {
                el.child(crate::typing::composing(composing))
            })
            .when(focused, |el| {
                el.child(div().flex_none().w(px(1.)).h(px(18.)).bg(rgb(theme.accent)))
            })
            .when(self.text.is_empty() && self.composing.is_none(), |el| {
                el.child(
                    div()
                        .flex_none()
                        .text_color(rgb(theme.text_dim))
                        .child("Name"),
                )
            });

        let ready = checked.clone().ok().filter(|_| !self.busy);
        let save_label = if target.name.is_some() {
            "Rename"
        } else {
            "Name"
        };
        let view = cx.entity();
        let save = kit::button(
            "workspace-name-save",
            save_label,
            None,
            kit::ButtonVariant::Primary,
            {
                let view = view.clone();
                move |_, _, cx| {
                    if let Some(name) = ready.clone() {
                        view.update(cx, |this, cx| this.save(Some(name), cx));
                    }
                }
            },
        )
        .when(checked.is_err() || self.busy, |el| {
            el.opacity(0.4).cursor_default()
        });
        let cancel = kit::button(
            "workspace-name-cancel",
            "Cancel",
            None,
            kit::ButtonVariant::Ghost,
            |_, _, cx| crate::panel::close_panels(cx),
        );
        let remove = target.name.is_some().then(|| {
            let view = view.clone();
            kit::button(
                "workspace-name-remove",
                "Remove name",
                None,
                kit::ButtonVariant::Ghost,
                move |_, _, cx| view.update(cx, |this, cx| this.save(None, cx)),
            )
        });

        let content = div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .flex()
            .flex_col()
            .p(px(design::SPACE_LG))
            .gap(px(design::SPACE_SM))
            .child(
                div()
                    .text_size(px(design::TEXT_BODY))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(theme.text))
                    .child(title),
            )
            .child(field)
            .when_some(problem, |el, problem| {
                el.child(
                    div()
                        .text_size(px(design::TEXT_SMALL))
                        .text_color(rgb(crate::theme::URGENT))
                        .child(problem),
                )
            })
            .child(
                div()
                    .text_size(px(design::TEXT_SMALL))
                    .text_color(rgb(theme.text_dim))
                    .child(hint),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(design::SPACE_SM))
                    .children(remove)
                    .child(cancel)
                    .child(save),
            );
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
    use super::*;

    fn workspace(id: u64, idx: u8, name: Option<&str>) -> Workspace {
        Workspace {
            id,
            idx,
            name: name.map(str::to_string),
            ..Workspace::default()
        }
    }

    #[test]
    fn a_name_must_be_new_and_its_own() {
        let workspaces = [workspace(1, 1, Some("Web")), workspace(5, 5, None)];
        let target = NameTarget::of(&workspaces[1]);
        assert_eq!(check(" Michi ", &target, &workspaces), Ok("Michi".into()));
        assert_eq!(check("  ", &target, &workspaces), Err(None));
        assert_eq!(
            check("web", &target, &workspaces),
            Err(Some("Another workspace is called Web.".into()))
        );
        assert!(check("12", &target, &workspaces).is_err());
        assert!(check("say \"hi\"", &target, &workspaces).is_err());
        assert!(check(&"x".repeat(MAX_NAME + 1), &target, &workspaces).is_err());
        // renaming: the same name is nothing to save, another case is
        let named = NameTarget::of(&workspaces[0]);
        assert_eq!(check("Web", &named, &workspaces), Err(None));
        assert_eq!(check("WEB", &named, &workspaces), Ok("WEB".into()));
    }

    #[test]
    fn the_apps_read_as_a_list() {
        let names =
            |list: &[&str]| apps_open_here(&list.iter().map(|n| n.to_string()).collect::<Vec<_>>());
        assert_eq!(names(&[]), None);
        assert_eq!(names(&["Michi"]), Some("Michi opens here.".into()));
        assert_eq!(
            names(&["Michi", "Zen", "Mail"]),
            Some("Michi, Zen and Mail open here.".into())
        );
    }
}
