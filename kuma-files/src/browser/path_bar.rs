//! The path bar: its crumbs, and editing a path by hand with
//! suggestions and an inline completion.

use super::*;

impl Browser {
    /// The path bar as clickable crumbs: every ancestor is a jump
    /// target, the current segment opens the path editor. A
    /// home-prefixed path renders from ~ onward.
    pub(super) fn path_crumbs(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let Some(dir) = self.tab().current_dir().map(Path::to_path_buf) else {
            return div()
                .id("path-bar")
                .flex_1()
                .min_w_0()
                .text_color(theme::text())
                .child(self.tab().source.label());
        };

        let home = dirs::home_dir();
        let display = match home.as_ref() {
            Some(home) if dir.as_path() == home.as_path() => Some(PathBuf::from("~")),
            Some(home) if dir.starts_with(home) => dir
                .strip_prefix(home)
                .ok()
                .map(|rest| PathBuf::from("~").join(rest)),
            _ => None,
        }
        .unwrap_or_else(|| dir.clone());
        let home_rel = display.starts_with("~");

        let mut row = div()
            .id("path-bar")
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .overflow_hidden()
            .text_color(theme::text());

        let count = display.components().count();
        let mut acc = PathBuf::new();
        for (ix, component) in display.components().enumerate() {
            let last = ix + 1 == count;
            let seg = component.as_os_str().to_string_lossy().into_owned();
            acc.push(component.as_os_str());

            // the absolute location this crumb jumps to
            let target = if home_rel {
                match (home.as_ref(), acc.strip_prefix("~")) {
                    (Some(home), Ok(rest)) => home.join(rest),
                    (Some(home), Err(_)) => home.clone(),
                    _ => acc.clone(),
                }
            } else {
                acc.clone()
            };

            let is_edit = last;
            let mut crumb = div()
                .id(format!("crumb-{ix}"))
                .flex_none()
                .cursor_pointer()
                .text_color(if last {
                    theme::text()
                } else {
                    theme::text_dim()
                })
                .hover(|this| this.text_color(theme::accent()))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if is_edit {
                        this.start_path_edit(cx);
                    } else {
                        this.load_source(Source::Dir(target.clone()), cx);
                    }
                }));
            if last {
                crumb = crumb.truncate();
            }
            row = row.child(crumb.child(seg));
            if !last {
                row = row.child(
                    div()
                        .flex_none()
                        .px_1()
                        .text_color(theme::text_dim())
                        .child("/"),
                );
            }
        }
        row
    }

    pub(super) fn start_path_edit(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.tab().current_dir().map(Path::to_path_buf) else {
            return;
        };
        self.path_editing = true;
        self.path_field = input::Field::new(dir.display().to_string());
        self.refresh_path_matches();
        cx.notify();
    }

    pub(super) fn cancel_path_edit(&mut self, cx: &mut Context<Self>) {
        self.path_editing = false;
        cx.notify();
    }

    /// Enter in the path bar: ~ expands home, relative paths land
    /// where the tab is looking (not wherever the process was started
    /// from), existing dirs navigate.
    pub(super) fn commit_path_edit(&mut self, cx: &mut Context<Self>) {
        self.path_editing = false;
        let mut target = self.path_field.text().trim().to_string();
        if target.is_empty() {
            // nothing typed: an Enter on the empty bar just closes it
            cx.notify();
            return;
        }
        if target == "~" {
            target = dirs::home_dir()
                .map(|home| home.display().to_string())
                .unwrap_or(target);
        } else if let Some(rest) = target.strip_prefix("~/").or_else(|| target.strip_prefix("~")) {
            if let Some(home) = dirs::home_dir() {
                target = home.join(rest).display().to_string();
            }
        }
        let mut path = PathBuf::from(target);
        if let Some(dir) = self.tab().current_dir().map(Path::to_path_buf)
            && !path.is_absolute()
        {
            path = dir.join(path);
        }
        match fs::metadata(&path) {
            Ok(meta) if meta.is_dir() => self.load_source(Source::Dir(path), cx),
            Ok(_) => {
                self.status = format!("{} is not a folder", path.display());
                cx.notify();
            }
            Err(err) => {
                self.status = format!("no such folder: {err}");
                cx.notify();
            }
        }
    }

    /// Fish-style location-bar completion, filesystem only. From the
    /// typed text take the directory part (kept in the typed form, so
    /// a `~` stays a `~`) and the partial name, and list the child
    /// directories that extend the partial case-insensitively. Files
    /// never suggest: committing one would only bounce off "is not a
    /// folder". Candidates carry a trailing slash so an accepted one
    /// reads as a directory to keep typing into.
    pub(super) fn path_suggestions(
        typed: &str,
        base: Option<&Path>,
        home: Option<&Path>,
        show_hidden: bool,
    ) -> Vec<String> {
        // a bare "~" behaves like the "~/" prefix; every other form
        // splits at the last slash into directory part + partial name
        let (dir_form, partial) = if typed == "~" {
            ("~/".to_string(), "")
        } else {
            match typed.rfind('/') {
                Some(at) => (typed[..=at].to_string(), &typed[at + 1..]),
                None => (String::new(), typed),
            }
        };
        let root = if dir_form.is_empty() {
            // a bare name or relative path reads against the tab's
            // current folder
            match base {
                Some(base) => base.to_path_buf(),
                None => return Vec::new(),
            }
        } else if dir_form.starts_with('~') {
            let Some(home) = home else {
                return Vec::new();
            };
            home.join(dir_form.trim_start_matches('~').trim_start_matches('/'))
        } else {
            PathBuf::from(&dir_form)
        };
        let Ok(read) = fs::read_dir(&root) else {
            return Vec::new();
        };
        let partial_lc = partial.to_lowercase();
        let mut out: Vec<(bool, String)> = Vec::new();
        for entry in read.flatten() {
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if !show_hidden && name.starts_with('.') {
                continue;
            }
            if !name.to_lowercase().starts_with(&partial_lc) {
                continue;
            }
            // dirs only, symlinks to dirs included
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let is_dir = kind.is_dir()
                || (kind.is_symlink()
                    && fs::metadata(entry.path()).is_ok_and(|meta| meta.is_dir()));
            if !is_dir {
                continue;
            }
            // exact-case prefixes sort ahead of case-folded ones
            out.push((!name.starts_with(partial), format!("{dir_form}{name}/")));
        }
        out.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        out.truncate(100);
        out.into_iter().map(|(_, candidate)| candidate).collect()
    }

    /// Recompute the suggestions from the field's current text; the
    /// cycle index resets to the best match.
    pub(super) fn refresh_path_matches(&mut self) {
        let base = self.tab().current_dir().map(Path::to_path_buf);
        let home = dirs::home_dir();
        let show_hidden = self.show_hidden;
        self.path_matches = Browser::path_suggestions(
            self.path_field.text(),
            base.as_deref(),
            home.as_deref(),
            show_hidden,
        );
        self.path_match_ix = 0;
        self.refresh_path_ghost();
    }

    /// The shown match's dim tail past what is typed. A candidate
    /// whose case differs from the typed partial still completes the
    /// word (the tail re-renders the name in its real case on accept);
    /// one that cannot be sliced at the typed length simply shows no
    /// ghost.
    pub(super) fn refresh_path_ghost(&mut self) {
        self.path_field.ghost = self
            .path_matches
            .get(self.path_match_ix)
            .and_then(|candidate| candidate.get(self.path_field.text().len()..))
            .map(str::to_string);
    }

    /// Whether Right/End may land the ghost: the caret at the end of
    /// the text with nothing selected, exactly when the ghost paints.
    pub(super) fn path_ghost_landable(&self) -> bool {
        self.path_field.ghost.is_some()
            && self.path_field.sel.is_none()
            && self.path_field.cursor >= self.path_field.buf.len()
    }

    /// The shown match becomes the field's whole text, and the
    /// suggestions recompute from there (the accepted directory's own
    /// children suggest next).
    pub(super) fn accept_path_suggestion(&mut self, cx: &mut Context<Self>) {
        let Some(candidate) = self.path_matches.get(self.path_match_ix).cloned() else {
            return;
        };
        self.path_field = input::Field::new(candidate);
        self.refresh_path_matches();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_suggestions_list_child_dirs_only() {
        let lab = Lab::new("path-suggest");
        fs::create_dir_all(lab.dir.join("Documents")).unwrap();
        fs::create_dir_all(lab.dir.join("Downloads")).unwrap();
        fs::create_dir_all(lab.dir.join("docs_old")).unwrap();
        fs::create_dir_all(lab.dir.join(".secret")).unwrap();
        fs::write(lab.dir.join("notes.txt"), "x").unwrap();

        // the partial extends case-insensitively, exact-case first;
        // files and hidden dirs never suggest
        let got =
            Browser::path_suggestions(&format!("{}/Do", lab.dir.display()), None, None, false);
        assert_eq!(
            got,
            vec![
                format!("{}/Documents/", lab.dir.display()),
                format!("{}/Downloads/", lab.dir.display()),
                format!("{}/docs_old/", lab.dir.display()),
            ]
        );

        // a trailing slash lists the directory: every visible child
        // dir, nothing else (Lab ships one of its own, sub)
        let got =
            Browser::path_suggestions(&format!("{}/", lab.dir.display()), None, None, false);
        assert_eq!(
            got,
            vec![
                format!("{}/Documents/", lab.dir.display()),
                format!("{}/Downloads/", lab.dir.display()),
                format!("{}/docs_old/", lab.dir.display()),
                format!("{}/sub/", lab.dir.display()),
            ]
        );

        // hidden dirs ride along only when show_hidden is set
        assert!(Browser::path_suggestions(
            &format!("{}/.s", lab.dir.display()),
            None,
            None,
            false
        )
        .is_empty());
        assert_eq!(
            Browser::path_suggestions(&format!("{}/.s", lab.dir.display()), None, None, true),
            vec![format!("{}/.secret/", lab.dir.display())]
        );

        // ~ keeps its typed form in the candidates
        let got = Browser::path_suggestions("~/Do", Some(&lab.dir), Some(&lab.dir), false);
        assert_eq!(got, vec!["~/Documents/", "~/Downloads/", "~/docs_old/"]);

        // a bare ~ lists home's child dirs as ~-form candidates
        let got = Browser::path_suggestions("~", Some(&lab.dir), Some(&lab.dir), false);
        assert_eq!(
            got,
            vec![
                "~/Documents/",
                "~/Downloads/",
                "~/docs_old/",
                "~/sub/",
            ]
        );

        // relative partials suggest bare names off the tab's base
        let got = Browser::path_suggestions("Do", Some(&lab.dir), None, false);
        assert_eq!(got, vec!["Documents/", "Downloads/", "docs_old/"]);

        // a directory that does not exist suggests nothing
        assert!(Browser::path_suggestions("/no/such/dir/x", None, None, false).is_empty());
    }

    #[test]
    fn path_bar_ghost_completes_and_the_keys_land_it() {
        let lab = Lab::new("path-complete");
        fs::create_dir_all(lab.dir.join("Documents")).unwrap();
        fs::create_dir_all(lab.dir.join("Downloads")).unwrap();
        fs::write(lab.dir.join("notes.txt"), "x").unwrap();
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            browser.start_path_edit(cx);
            // the field then reads a partial path the way a paste or
            // a select-all-then-type leaves it
            browser.path_field = input::Field::new(lab.dir.join("D").display().to_string());
            browser.refresh_path_matches();
            assert_eq!(
                browser.path_field.ghost.as_deref(),
                Some("ocuments/"),
                "the best match rides the field as a ghost tail"
            );
            // Tab cycles the matches and never touches the typed text
            browser.route_key(&key("tab"), cx);
            assert_eq!(browser.path_field.ghost.as_deref(), Some("ownloads/"));
            assert_eq!(
                browser.path_field.text(),
                lab.dir.join("D").display().to_string()
            );
            // Right lands the shown match into the field
            browser.route_key(&key("right"), cx);
            assert_eq!(
                browser.path_field.text(),
                format!("{}/Downloads/", lab.dir.display())
            );
            // and Enter commits it: the tab navigates
            browser.route_key(&key("enter"), cx);
            let expected = lab.dir.join("Downloads");
            assert_eq!(browser.tab().current_dir(), Some(expected.as_path()));
        });
        app.run_until_parked();
    }
}
