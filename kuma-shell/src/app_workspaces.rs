//! Apps that open on a chosen workspace (#165). Each new window of such
//! an app goes there, however the app was opened; opening it from the
//! dock or the launcher also takes you there. Windows that were open
//! when the shell started stay where they are.
//!
//! A pick is a workspace's name where it has one, so it holds when
//! workspaces come and go, and its number where it has none. When a
//! workspace picked by number gets a name, or a named one gets a new
//! one, the pick follows while the shell is running to see it. A pick
//! whose workspace is not there leaves the window where it opened.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Mutex,
    time::{Duration, Instant},
};

use gpui::{App, AppContext, Entity};

use crate::{
    dock::match_app,
    launcher::{AppEntry, load_apps_by_id},
    session::{SessionState, SessionWindow, Workspace},
    settings::{Settings, WorkspacePick},
};

/// How long after the dock or launcher opens an app its new window
/// still takes you along. Some apps take a while to start.
const FOLLOW_LAUNCH: Duration = Duration::from_secs(30);
/// The least time between two reads of the installed apps, for windows
/// whose app is not in the list.
const RESCAN_AFTER: Duration = Duration::from_secs(30);

/// Apps the dock or the launcher just opened, by desktop ID.
static LAUNCHED: Mutex<Vec<(String, Instant)>> = Mutex::new(Vec::new());
/// Workspaces picked by number this session: their id and number, so
/// the pick can follow when the workspace gets a name.
static BOUND: Mutex<Vec<(u64, u8)>> = Mutex::new(Vec::new());

/// The dock or the launcher opened an app: its next window takes you to
/// its workspace.
pub fn launched(id: &str) {
    if let Ok(mut launched) = LAUNCHED.lock() {
        launched.retain(|(_, at)| at.elapsed() < FOLLOW_LAUNCH);
        launched.push((id.to_string(), Instant::now()));
    }
}

/// Whether an app was just opened from the dock or launcher. Each
/// launch takes you along once.
fn take_launch(id: &str) -> bool {
    let Ok(mut launched) = LAUNCHED.lock() else {
        return false;
    };
    launched.retain(|(_, at)| at.elapsed() < FOLLOW_LAUNCH);
    match launched
        .iter()
        .position(|(app, _)| app.eq_ignore_ascii_case(id))
    {
        Some(index) => {
            launched.remove(index);
            true
        }
        None => false,
    }
}

/// Remember which workspace a number stood for.
pub fn bind(workspace: u64, number: u8) {
    if let Ok(mut bound) = BOUND.lock() {
        bound.retain(|(id, _)| *id != workspace);
        bound.push((workspace, number));
    }
}

/// What to pick for a workspace: its name, or its number when it has
/// none.
pub fn pick_for(workspace: &Workspace) -> WorkspacePick {
    match workspace.own_name() {
        Some(name) => WorkspacePick::Name(name.to_string()),
        None => WorkspacePick::Number(workspace.idx),
    }
}

/// What the dock's and the launcher's lists say under the workspaces
/// when one has no name.
pub const NAME_TO_KEEP: &str = "Right-click a workspace on the bar to name it. Names stay, numbers change when workspaces come and go.";

/// One row of the list of workspaces an app can open on.
#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub label: String,
    /// The workspace's number, or nothing.
    pub lead: String,
    /// None is any workspace: wherever you are.
    pub pick: Option<WorkspacePick>,
    /// The workspace's id, where it is on the screen.
    pub workspace: Option<u64>,
    pub current: bool,
    /// The icon the workspace wears, as an asset path.
    pub icon: Option<&'static str>,
}

/// The icon a workspace wears, as an asset path: one named, with an
/// icon this version knows.
pub fn icon_of(settings: &Settings, workspace: &Workspace) -> Option<&'static str> {
    let key = settings.workspace_icon(workspace.own_name()?)?;
    crate::workspace_icons::find(key).map(|icon| icon.path)
}

/// The list: any workspace, then each on the screen in order. A pick
/// that is not on the screen comes after them, so the list still says
/// what is chosen.
pub fn choices(
    pick: Option<&WorkspacePick>,
    workspaces: &[&Workspace],
    icon: impl Fn(&Workspace) -> Option<&'static str>,
) -> Vec<Choice> {
    let mut list = vec![Choice {
        label: "Any workspace".into(),
        lead: String::new(),
        pick: None,
        workspace: None,
        current: pick.is_none(),
        icon: None,
    }];
    for workspace in workspaces {
        let this = pick_for(workspace);
        list.push(Choice {
            label: this.label(),
            lead: workspace.idx.to_string(),
            current: pick == Some(&this),
            pick: Some(this),
            workspace: Some(workspace.id),
            icon: icon(workspace),
        });
    }
    if let Some(pick) = pick
        && !list.iter().any(|choice| choice.current)
    {
        list.push(Choice {
            label: pick.label(),
            lead: String::new(),
            pick: Some(pick.clone()),
            workspace: None,
            current: true,
            icon: None,
        });
    }
    list
}

/// Whether the list needs [`NAME_TO_KEEP`].
pub fn note_needed(workspaces: &[&Workspace]) -> bool {
    workspaces
        .iter()
        .any(|workspace| workspace.own_name().is_none())
}

/// The workspaces on a screen, in order: the one in use when none is
/// given.
pub fn screen_workspaces<'a>(
    session: &'a SessionState,
    output: Option<&str>,
) -> Vec<&'a Workspace> {
    let mut workspaces: Vec<&Workspace> = match output.or(session.focused_output()) {
        Some(output) => session.workspaces_on(output),
        None => session.workspaces().iter().collect(),
    };
    workspaces.sort_by_key(|workspace| workspace.idx);
    workspaces
}

/// Save a choice from the list for an app.
pub fn choose(settings: &Entity<Settings>, app: &str, choice: &Choice, cx: &mut App) {
    if let (Some(WorkspacePick::Number(number)), Some(workspace)) = (&choice.pick, choice.workspace)
    {
        bind(workspace, *number);
    }
    let pick = choice.pick.clone();
    settings.update(cx, |settings, cx| settings.set_app_workspace(app, pick, cx));
}

/// The workspace a pick stands for now, if it is there. A name can be
/// on any screen, the one in use first; a number counts on the screen
/// in use.
pub fn resolve<'a>(
    pick: &WorkspacePick,
    workspaces: &'a [Workspace],
    output: Option<&str>,
) -> Option<&'a Workspace> {
    let here = |workspace: &&Workspace| output.is_none() || workspace.output.as_deref() == output;
    match pick {
        WorkspacePick::Name(name) => {
            let named = |workspace: &&Workspace| workspace.own_name() == Some(name.as_str());
            workspaces
                .iter()
                .filter(named)
                .find(here)
                .or_else(|| workspaces.iter().find(named))
        }
        WorkspacePick::Number(number) => workspaces
            .iter()
            .filter(here)
            .find(|workspace| workspace.idx == *number),
    }
}

/// A pick that should become another: a workspace got a name, or a new
/// one.
#[derive(Debug, PartialEq)]
struct Follow {
    from: WorkspacePick,
    to: WorkspacePick,
}

/// Names that changed since the last look: workspaces named for the
/// first time, and renamed ones. `names` is each workspace's name as
/// last seen, and is brought up to date.
fn renames(
    names: &mut HashMap<u64, Option<String>>,
    workspaces: &[Workspace],
    bound: &mut Vec<(u64, u8)>,
) -> Vec<Follow> {
    let mut follows = Vec::new();
    for workspace in workspaces {
        let now = workspace.own_name().map(str::to_string);
        let before = names.insert(workspace.id, now.clone());
        let Some(now) = now else {
            continue;
        };
        match before {
            Some(Some(old)) if old != now => follows.push(Follow {
                from: WorkspacePick::Name(old),
                to: WorkspacePick::Name(now.clone()),
            }),
            _ => {}
        }
        if let Some(index) = bound.iter().position(|(id, _)| *id == workspace.id) {
            let (_, number) = bound.remove(index);
            follows.push(Follow {
                from: WorkspacePick::Number(number),
                to: WorkspacePick::Name(now),
            });
        }
    }
    names.retain(|id, _| workspaces.iter().any(|workspace| workspace.id == *id));
    follows
}

/// Watches the session for new windows and puts them where their app
/// opens.
struct Placer {
    /// The full window lists seen: a new one means every window in it
    /// was open already.
    lists: u64,
    /// Windows already seen to: placed, left alone, or open before.
    judged: HashSet<u64>,
    names: HashMap<u64, Option<String>>,
    apps: Vec<AppEntry>,
    scanned: Option<Instant>,
    scanning: bool,
}

/// A window's app and its pick, if it has one. None when the app is
/// not among `apps`.
fn pick_of<'a>(
    window: &SessionWindow,
    apps: &[AppEntry],
    picks: &'a BTreeMap<String, WorkspacePick>,
) -> Option<(String, Option<&'a WorkspacePick>)> {
    let app_id = window.app_id.as_deref().filter(|id| !id.is_empty())?;
    let find = |id: &str| {
        picks
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(id))
            .map(|(_, pick)| pick)
    };
    // most apps' windows carry their desktop ID
    if let Some(pick) = find(app_id) {
        return Some((app_id.to_string(), Some(pick)));
    }
    let app = match_app(apps, app_id)?;
    Some((app.id.clone(), find(&app.id)))
}

pub fn run(session: Entity<SessionState>, settings: Entity<Settings>, cx: &mut App) {
    let placer = cx.new(|_| Placer {
        lists: 0,
        judged: HashSet::new(),
        names: HashMap::new(),
        apps: Vec::new(),
        scanned: None,
        scanning: false,
    });
    let look = {
        let session = session.clone();
        let settings = settings.clone();
        let placer = placer.clone();
        move |cx: &mut App| look(&placer, &session, &settings, cx)
    };
    cx.observe(&session, {
        let look = look.clone();
        move |_, cx| look(cx)
    })
    .detach();
    cx.observe(&settings, move |_, cx| look(cx)).detach();
}

fn look(
    placer: &Entity<Placer>,
    session: &Entity<SessionState>,
    settings: &Entity<Settings>,
    cx: &mut App,
) {
    let state = session.read(cx);
    let workspaces = state.workspaces().to_vec();
    let output = state.focused_output().map(str::to_string);
    let lists = state.window_lists();
    let windows: Vec<SessionWindow> = state.windows().into_iter().cloned().collect();

    // a workspace that got a name, or a new one
    let follows = {
        let mut bound = BOUND.lock().map(|bound| bound.clone()).unwrap_or_default();
        let follows = placer.update(cx, |placer, _| {
            renames(&mut placer.names, &workspaces, &mut bound)
        });
        if let Ok(mut shared) = BOUND.lock() {
            *shared = bound;
        }
        follows
    };
    for follow in follows {
        // a renamed workspace keeps its icon; the naming card moves it
        // itself, so this only acts where the old name still has one
        if let (WorkspacePick::Name(old), WorkspacePick::Name(new)) = (&follow.from, &follow.to) {
            settings.update(cx, |settings, cx| {
                if let Some(icon) = settings.workspace_icon(old).map(str::to_string) {
                    let only = settings.workspace_icon_only(old);
                    settings.name_workspace_icon(Some(old), Some(new), Some(&icon), only, cx);
                }
            });
        }
        settings.update(cx, |settings, cx| {
            let apps: Vec<String> = settings
                .dock
                .workspaces
                .iter()
                .filter(|(_, pick)| **pick == follow.from)
                .map(|(id, _)| id.clone())
                .collect();
            if !apps.is_empty() {
                log::info!(
                    "workspaces: {} now open on {}",
                    apps.join(", "),
                    follow.to.label()
                );
                settings.follow_workspace(&follow.from, &follow.to, &apps, cx);
            }
        });
    }

    let picks = settings.read(cx).dock.workspaces.clone();
    let mut rescan = false;
    let moves = placer.update(cx, |placer, _| {
        placer
            .judged
            .retain(|id| windows.iter().any(|window| window.id == *id));
        // no list yet: nothing is known to be new
        if lists == 0 {
            return Vec::new();
        }
        // a full list: whatever is in it was open already
        if lists != placer.lists {
            placer.lists = lists;
            placer.judged.extend(windows.iter().map(|window| window.id));
            return Vec::new();
        }
        let mut moves = Vec::new();
        for window in &windows {
            if placer.judged.contains(&window.id) {
                continue;
            }
            // an app can name its window a moment after it opens
            if window.app_id.as_deref().is_none_or(str::is_empty) {
                continue;
            }
            if picks.is_empty() {
                placer.judged.insert(window.id);
                continue;
            }
            let Some((app, pick)) = pick_of(window, &placer.apps, &picks) else {
                // installed since the last read, perhaps
                if placer.scanning {
                    continue;
                }
                if placer.scanned.is_none_or(|at| at.elapsed() >= RESCAN_AFTER) {
                    rescan = true;
                    continue;
                }
                placer.judged.insert(window.id);
                continue;
            };
            placer.judged.insert(window.id);
            let Some(pick) = pick else {
                continue;
            };
            let follow = take_launch(&app);
            let Some(target) = resolve(pick, &workspaces, output.as_deref()) else {
                log::info!(
                    "workspaces: {} is not there, {app} opens where you are",
                    pick.label()
                );
                continue;
            };
            if let WorkspacePick::Number(number) = pick {
                bind(target.id, *number);
            }
            if window.workspace_id != Some(target.id) {
                moves.push((window.id, target.id, follow));
            }
        }
        if rescan {
            placer.scanning = true;
        }
        moves
    });

    if rescan {
        let placer = placer.clone();
        let session = session.clone();
        let settings = settings.clone();
        cx.spawn(async move |cx| {
            let apps = cx.background_spawn(async { load_apps_by_id() }).await;
            cx.update(|cx| {
                placer.update(cx, |placer, _| {
                    placer.apps = apps;
                    placer.scanned = Some(Instant::now());
                    placer.scanning = false;
                });
                look(&placer, &session, &settings, cx);
            });
        })
        .detach();
    }

    if moves.is_empty() {
        return;
    }
    cx.background_spawn(async move {
        for (window, workspace, follow) in moves {
            log::info!("workspaces: window {window} goes to workspace {workspace}");
            if let Err(err) = crate::session::move_window_to_workspace(window, workspace) {
                log::error!("move-window-to-workspace failed: {err:#}");
                continue;
            }
            if follow && let Err(err) = crate::session::focus_window(window) {
                log::error!("focus-window failed: {err:#}");
            }
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace(id: u64, idx: u8, name: Option<&str>, output: &str) -> Workspace {
        Workspace {
            id,
            idx,
            name: name.map(str::to_string),
            output: Some(output.to_string()),
            ..Workspace::default()
        }
    }

    #[test]
    fn a_name_holds_on_any_screen_and_a_number_on_the_one_in_use() {
        let workspaces = [
            workspace(1, 1, Some("Mail"), "eDP-1"),
            workspace(2, 2, None, "eDP-1"),
            workspace(3, 1, Some("Web"), "HDMI-A-1"),
            workspace(4, 2, None, "HDMI-A-1"),
        ];
        let at = |pick: WorkspacePick| {
            resolve(&pick, &workspaces, Some("eDP-1")).map(|workspace| workspace.id)
        };
        assert_eq!(at(WorkspacePick::Name("Web".into())), Some(3));
        assert_eq!(at(WorkspacePick::Name("Mail".into())), Some(1));
        assert_eq!(at(WorkspacePick::Number(2)), Some(2));
        // missing: the window opens where you are
        assert_eq!(at(WorkspacePick::Name("Music".into())), None);
        assert_eq!(at(WorkspacePick::Number(5)), None);
    }

    #[test]
    fn a_sway_name_that_is_only_its_number_is_no_name() {
        let numbered = workspace(7, 3, Some("3"), "HEADLESS-1");
        assert_eq!(pick_for(&numbered), WorkspacePick::Number(3));
        let named = workspace(8, 4, Some("4:web"), "HEADLESS-1");
        assert_eq!(pick_for(&named), WorkspacePick::Name("4:web".into()));
    }

    #[test]
    fn a_number_follows_its_workspace_when_it_gets_a_name() {
        let mut names = HashMap::new();
        let mut bound = vec![(2, 2)];
        let before = [
            workspace(1, 1, Some("Mail"), "eDP-1"),
            workspace(2, 2, None, "eDP-1"),
        ];
        assert!(renames(&mut names, &before, &mut bound).is_empty());

        let after = [
            workspace(1, 1, Some("Inbox"), "eDP-1"),
            workspace(2, 2, Some("Web"), "eDP-1"),
        ];
        assert_eq!(
            renames(&mut names, &after, &mut bound),
            vec![
                Follow {
                    from: WorkspacePick::Name("Mail".into()),
                    to: WorkspacePick::Name("Inbox".into()),
                },
                Follow {
                    from: WorkspacePick::Number(2),
                    to: WorkspacePick::Name("Web".into()),
                },
            ]
        );
        assert!(bound.is_empty());
        // nothing changed since
        assert!(renames(&mut names, &after, &mut bound).is_empty());
    }

    #[test]
    fn a_launch_takes_you_along_once() {
        launched("org.example.Once");
        assert!(take_launch("org.example.once"));
        assert!(!take_launch("org.example.Once"));
    }
}
