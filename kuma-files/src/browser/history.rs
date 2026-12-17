//! Recent operations (#125): one record per operation the queue ran,
//! grouped undo steps, and the popover over the status bar that lists
//! them.

use super::*;

/// How many operations the popover keeps, newest first. This session
/// only: nothing is saved.
pub(super) const HISTORY_MAX: usize = 20;

/// One operation as the popover shows it.
pub(super) struct OpRecord {
    pub(super) id: u64,
    pub(super) title: String,
    pub(super) at: Instant,
    /// bytes moved, once the run is done
    pub(super) bytes: u64,
    pub(super) outcome: Outcome,
    pub(super) undo: UndoState,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Running,
    Done,
    /// stopped by Cancel after this many of the run's steps
    Cancelled {
        ran: usize,
        of: usize,
    },
    Failed(String),
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum UndoState {
    /// still running, or ran nothing that can be reversed yet
    None,
    Undoable,
    Undone,
    /// pushed out of the undo memory by newer operations
    Expired,
    /// the undo itself stopped partway
    UndoFailed,
}

/// One operation's inverse: everything Undo, or Ctrl+Z, reverses in
/// one go.
pub(super) struct UndoStep {
    pub(super) record: u64,
    pub(super) ops: Vec<Op>,
}

/// What started a queue run.
#[derive(Clone, Copy)]
pub(super) enum RunOrigin {
    /// the user did something: it gets a record and an undo step
    User,
    /// the undo of the record with this id: it gets neither, and marks
    /// that record undone
    Undo(u64),
}

/// The record's one-line sentence: "Moved 3 files to Documents",
/// "Renamed notes.txt to draft.txt", "Trashed 12 files".
pub(super) fn describe(ops: &[Op]) -> String {
    fn name(path: &Path) -> String {
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string())
    }
    fn things(paths: &[&Path]) -> String {
        match paths {
            [one] => name(one),
            _ => {
                let dirs = paths.iter().filter(|p| p.is_dir()).count();
                let noun = if dirs == paths.len() {
                    "folders"
                } else if dirs == 0 {
                    "files"
                } else {
                    "items"
                };
                format!("{} {noun}", paths.len())
            }
        }
    }
    let into = |to: &Path| to.parent().map(name).unwrap_or_default();
    match ops {
        [] => "Nothing".into(),
        [Op::Move { from, to, .. }] if from.parent() == to.parent() => {
            format!("Renamed {} to {}", name(from), name(to))
        }
        _ if ops.iter().all(|op| matches!(op, Op::Copy { .. })) => {
            let froms: Vec<&Path> = ops
                .iter()
                .filter_map(|op| match op {
                    Op::Copy { from, .. } => Some(from.as_path()),
                    _ => None,
                })
                .collect();
            let Op::Copy { to, .. } = &ops[0] else {
                unreachable!()
            };
            format!("Copied {} to {}", things(&froms), into(to))
        }
        _ if ops.iter().all(|op| matches!(op, Op::Move { .. })) => {
            let tos: Vec<&Path> = ops
                .iter()
                .filter_map(|op| match op {
                    Op::Move { to, .. } => Some(to.as_path()),
                    _ => None,
                })
                .collect();
            let Op::Move { to, .. } = &ops[0] else {
                unreachable!()
            };
            format!("Moved {} to {}", things(&tos), into(to))
        }
        [Op::Trash { paths }] => {
            let paths: Vec<&Path> = paths.iter().map(PathBuf::as_path).collect();
            format!("Trashed {}", things(&paths))
        }
        [Op::Restore { items }] => match items.as_slice() {
            [one] => format!("Restored {} from the trash", one.name.to_string_lossy()),
            _ => format!("Restored {} items from the trash", items.len()),
        },
        [Op::Purge { items }] => match items.as_slice() {
            [one] => format!("Deleted {} permanently", one.name.to_string_lossy()),
            _ => format!("Deleted {} items permanently", items.len()),
        },
        [Op::Extract { archive, .. }] => format!("Extracted {}", name(archive)),
        [Op::Compress { files, archive }] => {
            let files: Vec<&Path> = files.iter().map(PathBuf::as_path).collect();
            format!("Compressed {} into {}", things(&files), name(archive))
        }
        _ => format!("{} file operations", ops.len()),
    }
}

/// "Just now", "2 min ago", "3 h ago".
/// Delete the old targets a step's replaces set aside: once the step
/// can't be undone they are only clutter beside the new files.
pub(super) fn clear_asides(ops: &[Op]) {
    for aside in ops.iter().filter_map(Op::aside) {
        let cleared = match std::fs::symlink_metadata(aside) {
            Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(aside),
            Ok(_) => std::fs::remove_file(aside),
            Err(_) => Ok(()),
        };
        if let Err(err) = cleared {
            log::warn!("clearing {}: {err}", aside.display());
        }
    }
}

pub(super) fn ago(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    match secs {
        0..60 => "Just now".into(),
        60..3600 => format!("{} min ago", secs / 60),
        _ => format!("{} h ago", secs / 3600),
    }
}

impl Browser {
    /// A user run starts: give it a record at the top of the history.
    pub(super) fn open_record(&mut self, ops: &[Op]) -> u64 {
        self.next_record += 1;
        let id = self.next_record;
        self.history.push_front(OpRecord {
            id,
            title: describe(ops),
            at: Instant::now(),
            bytes: 0,
            outcome: Outcome::Running,
            undo: UndoState::None,
        });
        self.history.truncate(HISTORY_MAX);
        id
    }

    pub(super) fn record_mut(&mut self, id: u64) -> Option<&mut OpRecord> {
        self.history.iter_mut().find(|record| record.id == id)
    }

    /// Keep the undo memory to its bound, counted in file operations:
    /// past it the oldest steps go, and their records say so.
    pub(super) fn trim_undo(&mut self) {
        let mut total: usize = self.undo.iter().map(|step| step.ops.len()).sum();
        while total > UNDO_MAX_OPS && !self.undo.is_empty() {
            let step = self.undo.remove(0);
            total -= step.ops.len();
            clear_asides(&step.ops);
            if let Some(record) = self.record_mut(step.record) {
                record.undo = UndoState::Expired;
            }
        }
    }

    /// Koguma is quitting: no undo will put the replaced files back.
    pub(super) fn clear_all_asides(&mut self) {
        for step in &self.undo {
            clear_asides(&step.ops);
        }
    }

    /// The record whose step Ctrl+Z would undo next.
    pub(super) fn next_undo(&self) -> Option<u64> {
        self.undo.last().map(|step| step.record)
    }

    pub(super) fn toggle_history(&mut self, cx: &mut Context<Self>) {
        self.history_open = !self.history_open;
        cx.notify();
    }

    /// The status bar's history button.
    pub(super) fn history_button(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let lit = self.history_open || self.busy;
        div()
            .id("history-button")
            .debug_selector(|| "history-button".into())
            .flex_none()
            .flex()
            .items_center()
            .gap_1p5()
            .px_2()
            .rounded_sm()
            .cursor_pointer()
            .bg(if self.history_open {
                theme::row_selected()
            } else {
                theme::clear()
            })
            .text_color(if lit {
                theme::accent()
            } else {
                theme::text_dim()
            })
            .hover(|this| this.text_color(theme::text()))
            .on_click(cx.listener(|this, _, _, cx| this.toggle_history(cx)))
            .child(
                svg()
                    .path("icons/history.svg")
                    .size(px(14.))
                    .text_color(if lit {
                        theme::accent()
                    } else {
                        theme::text_dim()
                    }),
            )
            .when(self.busy, |this| this.child("1 running"))
    }

    /// The popover over the status bar's right end.
    pub(super) fn history_overlay(&self, cx: &mut Context<Self>) -> Option<Div> {
        if !self.history_open {
            return None;
        }
        let backdrop = div().absolute().inset_0().on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _: &MouseDownEvent, _, cx| {
                this.history_open = false;
                cx.notify();
            }),
        );
        let next_undo = self.next_undo();
        let mut panel = div()
            .id("history-popover")
            .absolute()
            .right(px(12.))
            .bottom(px(30.))
            .w(px(380.))
            .max_h(px(480.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_0p5()
            .p(px(10.))
            .rounded_md()
            .bg(theme::sidebar())
            .border_1()
            .border_color(theme::border())
            .shadow_lg()
            .text_size(px(13.))
            .text_color(theme::text())
            // clicks inside stay inside
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .justify_between()
                    .px_1()
                    .pb_1p5()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Recent operations"),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(theme::text_dim())
                            .child("this session"),
                    ),
            );
        if self.history.is_empty() {
            panel = panel.child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1p5()
                    .pt(px(24.))
                    .pb(px(20.))
                    .text_color(theme::text_dim())
                    .child(
                        svg()
                            .path("icons/history.svg")
                            .size(px(28.))
                            .text_color(theme::text_dim()),
                    )
                    .child("Nothing yet this session")
                    .child(
                        div()
                            .text_size(px(12.))
                            .child("Copies, moves, renames and deletes show up here"),
                    ),
            );
        }
        for record in &self.history {
            panel = panel.child(self.history_entry(record, next_undo, cx));
        }
        Some(div().absolute().inset_0().child(backdrop).child(panel))
    }

    fn history_entry(
        &self,
        record: &OpRecord,
        next_undo: Option<u64>,
        cx: &mut Context<Self>,
    ) -> Div {
        let small = |text: String, color: Rgba| {
            div()
                .flex_none()
                .text_size(px(12.))
                .text_color(color)
                .child(text)
        };
        if record.outcome == Outcome::Running {
            let state = self.run_state.as_ref();
            let fraction = state
                .map(|state| {
                    let total = state.total.load(Ordering::Relaxed);
                    let done = state.done.load(Ordering::Relaxed);
                    if total > 0 {
                        (done as f32 / total as f32).min(1.)
                    } else {
                        let count = state.count.load(Ordering::Relaxed).max(1);
                        state.ix.load(Ordering::Relaxed) as f32 / count as f32
                    }
                })
                .unwrap_or(0.);
            return div()
                .flex()
                .flex_col()
                .gap_2()
                .p(px(10.))
                .mb_1()
                .rounded_md()
                .bg(theme::row())
                .border_1()
                .border_color(theme::border())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(div().truncate().child(record.title.clone()))
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(12.))
                                        .text_color(theme::text_dim())
                                        .child(self.progress.clone()),
                                ),
                        )
                        .child(
                            div()
                                .id("history-cancel")
                                .flex_none()
                                .px_2()
                                .rounded_sm()
                                .border_1()
                                .border_color(theme::border())
                                .bg(theme::bg())
                                .text_size(px(12.))
                                .cursor_pointer()
                                .hover(|this| this.bg(theme::row_hover()))
                                .on_click(cx.listener(|this, _, _, cx| this.cancel_ops(cx)))
                                .child("Cancel"),
                        ),
                )
                .child(
                    div().h(px(4.)).rounded_sm().bg(theme::bg()).child(
                        div()
                            .h(px(4.))
                            .w(relative(fraction))
                            .rounded_sm()
                            .bg(theme::accent()),
                    ),
                );
        }

        let mut when = ago(record.at.elapsed());
        if record.bytes > 0 {
            when = format!("{when} · {}", human_size(record.bytes));
        }
        let detail = match &record.outcome {
            Outcome::Cancelled { ran, of } => format!("Cancelled after {ran} of {of} · {when}"),
            Outcome::Failed(err) => err.clone(),
            _ => when,
        };
        let failed = matches!(record.outcome, Outcome::Failed(_));
        let state: AnyElement = match record.undo {
            UndoState::Undoable if next_undo == Some(record.id) && !self.busy => div()
                .id("history-undo")
                .debug_selector(|| "history-undo".into())
                .flex_none()
                .px(px(10.))
                .rounded_sm()
                .border_1()
                .border_color(theme::border())
                .bg(theme::row_selected())
                .text_size(px(12.))
                .cursor_pointer()
                .hover(|this| this.bg(theme::row_hover()))
                .on_click(cx.listener(|this, _, _, cx| this.undo_last(cx)))
                .child("Undo")
                .into_any_element(),
            UndoState::Undoable if next_undo == Some(record.id) => {
                small("Undo".into(), theme::text_dim()).into_any_element()
            }
            UndoState::Undoable => small("Undo newer first".into(), theme::text_dim())
                .opacity(0.75)
                .into_any_element(),
            UndoState::Undone => small("Undone".into(), theme::text_dim()).into_any_element(),
            UndoState::Expired => small("Expired".into(), theme::text_dim()).into_any_element(),
            UndoState::UndoFailed => small("Undo failed".into(), theme::error()).into_any_element(),
            UndoState::None => match record.outcome {
                Outcome::Cancelled { .. } => small("Cancelled".into(), theme::error()),
                Outcome::Failed(_) => small("Failed".into(), theme::error()),
                _ => small("Can't undo".into(), theme::text_dim()),
            }
            .into_any_element(),
        };
        div()
            .flex()
            .items_center()
            .gap(px(10.))
            .px(px(10.))
            .py_2()
            .rounded_sm()
            .when(record.undo == UndoState::Undone, |this| this.opacity(0.6))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(div().truncate().child(record.title.clone()))
                    .child(
                        div()
                            .truncate()
                            .text_size(px(12.))
                            .text_color(if failed {
                                theme::error()
                            } else {
                                theme::text_dim()
                            })
                            .child(detail),
                    ),
            )
            .child(state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_describe_what_happened() {
        let p = PathBuf::from;
        assert_eq!(
            describe(&[Op::Move {
                from: p("/d/notes.txt"),
                to: p("/d/draft.txt"),
                replace: false
            }]),
            "Renamed notes.txt to draft.txt"
        );
        assert_eq!(
            describe(&[Op::Move {
                from: p("/d/a.txt"),
                to: p("/home/Documents/a.txt"),
                replace: false
            }]),
            "Moved a.txt to Documents"
        );
        let copies: Vec<Op> = ["a", "b", "c"]
            .iter()
            .map(|n| Op::Copy {
                from: PathBuf::from(format!("/nonexistent/{n}.txt")),
                to: PathBuf::from(format!("/home/Videos/{n}.txt")),
                replace: false,
            })
            .collect();
        assert_eq!(describe(&copies), "Copied 3 files to Videos");
        assert_eq!(
            describe(&[Op::Trash {
                paths: vec![p("/nonexistent/a"), p("/nonexistent/b")]
            }]),
            "Trashed 2 files"
        );
        assert_eq!(
            describe(&[Op::Compress {
                files: vec![p("/d/x.png")],
                archive: p("/d/photos.zip")
            }]),
            "Compressed x.png into photos.zip"
        );
    }

    #[test]
    fn ages_read_as_people_say_them() {
        assert_eq!(ago(Duration::from_secs(5)), "Just now");
        assert_eq!(ago(Duration::from_secs(150)), "2 min ago");
        assert_eq!(ago(Duration::from_secs(3 * 3600 + 5)), "3 h ago");
    }

    /// One Ctrl+Z reverses a whole multi-file paste, the record says
    /// so, and the undo itself leaves no step behind (a second Ctrl+Z
    /// reaches further back instead of redoing).
    #[test]
    fn one_undo_reverses_a_whole_operation() {
        let lab = Lab::new("history-undo");
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        let sub = lab.dir.join("sub");
        window.update(|browser, _, cx| {
            browser.set_clipboard(Some((
                true,
                vec![lab.src.join("a.txt"), lab.src.join("b.txt")],
            )));
            browser.paste_into(sub.clone(), cx);
        });
        app.run_until_parked();
        assert!(sub.join("a.txt").exists() && sub.join("b.txt").exists());
        window.update(|browser, _, cx| {
            assert_eq!(browser.history.len(), 1);
            let record = &browser.history[0];
            assert_eq!(record.title, "Copied 2 files to sub");
            assert_eq!(record.outcome, Outcome::Done);
            assert_eq!(record.undo, UndoState::Undoable);
            assert_eq!(browser.undo.len(), 1, "one step for the whole paste");
            browser.undo_last(cx);
        });
        app.run_until_parked();
        assert!(!sub.join("a.txt").exists() && !sub.join("b.txt").exists());
        window.update(|browser, _, _| {
            assert_eq!(browser.history.len(), 1, "an undo is no new entry");
            assert_eq!(browser.history[0].undo, UndoState::Undone);
            assert!(browser.undo.is_empty(), "undoing leaves nothing to redo");
        });
    }

    #[test]
    fn old_steps_expire_past_the_bound() {
        let lab = Lab::new("history-expire");
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, _| {
            let old = browser.open_record(&[Op::Nop]);
            let new = browser.open_record(&[Op::Nop]);
            for id in [old, new] {
                browser.record_mut(id).unwrap().undo = UndoState::Undoable;
            }
            let op = || Op::Trash {
                paths: vec![PathBuf::from("/nonexistent")],
            };
            // the old step replaced a file: its aside goes with the step
            let aside = lab.dir.join("notes.txt.kuma-old-1");
            std::fs::write(&aside, "the replaced text").unwrap();
            let mut old_ops: Vec<Op> = (1..UNDO_MAX_OPS).map(|_| op()).collect();
            old_ops.push(Op::Unreplace {
                to: lab.dir.join("notes.txt"),
                aside: aside.clone(),
                back: None,
            });
            browser.undo.push(UndoStep {
                record: old,
                ops: old_ops,
            });
            browser.undo.push(UndoStep {
                record: new,
                ops: vec![op()],
            });
            browser.trim_undo();
            assert_eq!(browser.undo.len(), 1);
            assert_eq!(browser.record_mut(old).unwrap().undo, UndoState::Expired);
            assert_eq!(browser.next_undo(), Some(new));
            assert!(!aside.exists(), "an expired step left its aside behind");
        });
    }
}
