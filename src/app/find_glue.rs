//! HDIR-148: finding files, and the found ones as a panel list.

use super::*;

impl App {
    /// Alt+F7: ask what to find under the active panel's folder.
    pub(super) fn open_find_files(&mut self) {
        // a remote panel searches on its server (`crate::grep_remote`)
        self.status = None;
        self.dialog = Some((
            Dialog::input_optional(
                crate::i18n::t("파일 찾기", "Find files"),
                crate::i18n::t(
                    "이름 (; 로 여러 개, 비우면 모두):",
                    "Name (; for several, empty = all):",
                ),
                "",
            ),
            PendingAction::FindName,
        ));
    }

    /// Ask which name to find on the whole computer.
    pub(super) fn open_find_computer(&mut self, text: &str) {
        self.status = None;
        self.dialog = Some((
            Dialog::input_optional(
                crate::i18n::t("컴퓨터 전체에서 찾기", "Find on the whole computer"),
                crate::i18n::t(
                    "이름 (; 로 여러 개, * ? 사용 가능):",
                    "Name (; for several, * and ? as wildcards):",
                ),
                text,
            ),
            PendingAction::FindComputer,
        ));
    }

    /// Ask the system's index and show the results page.
    pub(super) fn start_find_computer(&mut self, name: String) {
        if !crate::find_index::names_something(&crate::pattern::Matcher::new(&name)) {
            // back to the question, with what was typed
            self.open_find_computer(&name);
            self.status = Some(
                crate::i18n::t(
                    "찾을 이름을 적으세요 (모든 파일은 찾지 않음)",
                    "Type a name (not for every file there is)",
                )
                .into(),
            );
            return;
        }
        self.status = None;
        let slots = crate::search_view::Slots::new(Arc::clone(&self.walkers_live), TREE_WALKERS);
        let hidden = self.active_panel().show_hidden;
        let env = self.index_env.clone();
        let mut view = crate::search_view::SearchView::spawn_index(env, name, hidden, slots);
        view.results_left = self.active == 0;
        self.search = Some(view);
    }

    /// Start the search worker and show its results page.
    pub(super) fn start_search(&mut self, pattern: String, text: String) {
        let root = self.active_panel().cwd.clone();
        let text = (!text.is_empty()).then_some(text);
        // a remote panel: the search runs on its server
        let session = self.active_panel().location.session().cloned();
        self.status = None;
        self.spawn_search(root, pattern, text, session);
    }

    /// The results page of a search with the flags in use: here, or on the
    /// server of `session`.
    fn spawn_search(
        &mut self,
        root: PathBuf,
        pattern: String,
        text: Option<String>,
        session: Option<Arc<RemoteSession>>,
    ) {
        let hidden = self.active_panel().show_hidden;
        // the walker slots are the tree walks' too: a search that finds
        // them taken (a worker stuck on a dead mount) waits, and says so
        let slots = crate::search_view::Slots::new(Arc::clone(&self.walkers_live), TREE_WALKERS);
        let mut flags = self.search_flags;
        let regex_error = text
            .as_deref()
            .and_then(|t| crate::search::Needle::compile(t, flags.regex, flags.case).err());
        if regex_error.is_some() {
            // the regex flag kept from an earlier search must not lock the
            // text out: find it as text, and say so (Alt+R turns it back)
            flags.regex = false;
            self.search_flags.regex = false;
        }
        let results_left = self.active == 0;
        let mask_env = self.settings.mask_env;
        let spawned = match session {
            Some(s) => Ok(crate::search_view::SearchView::spawn_remote_env(
                s, root, pattern, text, hidden, flags, mask_env,
            )),
            None => crate::search_view::SearchView::spawn_flagged_env(
                root, pattern, text, hidden, flags, slots, mask_env,
            ),
        };
        match spawned {
            Ok(mut view) => {
                // the results where the active panel is, the preview beside
                view.results_left = results_left;
                self.search = Some(view);
            }
            // plain text always compiles; kept for safety
            Err(e) => self.status = Some(e),
        }
        if let Some(e) = regex_error {
            let e = crate::search_view::clean(&e.replace('\n', " "));
            self.status = Some(crate::tr!(
                "정규식 오류로 글자 그대로 찾음: {e}",
                "Not a regex (정규식), found as text: {e}"
            ));
        }
    }

    pub(super) fn tick_search(&mut self) -> bool {
        self.search.as_mut().is_some_and(|s| s.poll())
    }

    pub(super) fn handle_search_key(&mut self, key: KeyEvent) {
        match self.settings.keymap.lookup(Context::Search, &key) {
            Some(action) => self.search_action(action),
            None => {
                self.open_leader(&key, Context::Search);
            }
        }
    }

    /// What a key or a leader menu entry does on the search results.
    pub(super) fn search_action(&mut self, action: Action) {
        if let Some(why) = self.why_not_search(crate::leader::Cmd::Action(action)) {
            self.status = Some(why);
            return;
        }
        if action == Action::FeedPanel {
            self.feed_panel();
            return;
        }
        if matches!(action, Action::SearchRegex | Action::SearchCase) {
            self.toggle_search_flag(action);
            return;
        }
        if self.remote_search_key(action) {
            return;
        }
        let page = self.page_height.max(1) as isize;
        let Some(view) = self.search.as_mut() else {
            return;
        };
        match action {
            Action::CursorUp => view.move_by(-1),
            Action::CursorDown => view.move_by(1),
            Action::PageUp => view.move_by(-page),
            Action::PageDown => view.move_by(page),
            Action::Home => view.home(),
            Action::End => view.end(),
            Action::Cancel if view.running() => view.cancel(),
            Action::Cancel => self.search = None,
            Action::QuickView if view.preview_on => view.preview_full = !view.preview_full,
            // Enter on a line found: see it (as F3); on a name: go there
            Action::Enter | Action::ShowFolder
                if action == Action::ShowFolder
                    || view.current().is_none_or(|h| h.is_dir || h.line.is_none()) =>
            {
                let Some(hit) = view.current() else {
                    return;
                };
                let path = view.path_of(hit);
                self.search = None;
                self.go_to_found(&path);
            }
            Action::Enter | Action::View | Action::Edit => {
                let Some(hit) = view.current().filter(|h| !h.is_dir) else {
                    return;
                };
                let path = view.path_of(hit);
                let line = hit.line.as_ref().map(|l| l.0);
                let expect = hit.line.as_ref().map(|l| l.1.clone());
                // `n` in the viewer finds the text again (plain text only:
                // the viewer does not read a regex)
                let query = view.text.clone().filter(|_| !view.flags.regex);
                if action == Action::Edit {
                    self.edit_or_sudoedit_at(path, line);
                } else {
                    match line {
                        Some(n) => self.view_path_at(path, n, query, expect),
                        None => self.view_path(path),
                    }
                }
            }
            _ => {}
        }
    }

    /// Enter, F3, F4 and Alt+O on the results of a search on a server: the
    /// viewer reads the file over the session, the folder is the panel's on
    /// that server; the editor cannot open a server's file from here.
    /// Whether the key was taken.
    fn remote_search_key(&mut self, action: Action) -> bool {
        let Some(view) = self.search.as_ref() else {
            return false;
        };
        let Some(session) = view.session.clone() else {
            return false;
        };
        let Some(hit) = view.current() else {
            return matches!(
                action,
                Action::Enter | Action::View | Action::Edit | Action::ShowFolder
            );
        };
        let path = view.path_of(hit);
        let line = hit.line.as_ref().map(|l| l.0);
        let to_folder = action == Action::ShowFolder || (action == Action::Enter && line.is_none());
        match action {
            _ if to_folder => {
                self.search = None;
                self.go_remote_found(&session, &path);
            }
            Action::Enter | Action::View if !hit.is_dir => {
                let expect = hit.line.as_ref().map(|l| l.1.clone());
                let query = view.text.clone().filter(|_| !view.flags.regex);
                match line {
                    Some(n) => self.view_remote_at(session, path, n, query, expect),
                    None => self.view_remote(session, path),
                }
            }
            Action::Enter | Action::View => {}
            _ => return false,
        }
        true
    }

    /// Alt+R / Alt+C on the results: the same search again with the text
    /// read as a regular expression (or not), or with case mattering (or
    /// not). The choice holds for the next searches too. A text that is no
    /// regular expression keeps the results and says why.
    fn toggle_search_flag(&mut self, action: Action) {
        let Some(view) = self.search.as_ref() else {
            return;
        };
        if view.text.is_none() {
            return;
        }
        let mut flags = view.flags;
        if action == Action::SearchRegex {
            flags.regex = !flags.regex;
        } else {
            flags.case = !flags.case;
        }
        self.search_flags = flags;
        self.search_again();
    }

    /// The same text once more, with the flags and settings of now. Of the
    /// old page nothing stays: neither what it found nor its walk.
    pub(super) fn search_again(&mut self) {
        // (names alone show no line of a file)
        let Some(view) = self.search.take_if(|v| v.text.is_some()) else {
            return;
        };
        let (root, pattern) = (view.root.clone(), view.pattern.clone());
        let (text, session) = (view.text.clone(), view.session.clone());
        drop(view);
        self.spawn_search(root, pattern, text, session);
    }

    /// Why a command of the results does nothing now.
    pub(super) fn why_not_search(&self, cmd: crate::leader::Cmd) -> Option<String> {
        match cmd {
            crate::leader::Cmd::Action(Action::FeedPanel) => self.why_no_feed(),
            crate::leader::Cmd::Action(action) => self.search.as_ref()?.why_not(action),
            _ => None,
        }
    }

    /// Why the results cannot go to the panel as a list.
    fn why_no_feed(&self) -> Option<String> {
        use crate::search_view::State;
        let view = self.search.as_ref()?;
        let say = |ko, en| Some(crate::i18n::t(ko, en).into());
        if view.session.is_some() {
            return say(
                "서버에서 찾은 결과는 패널 목록으로 보낼 수 없음",
                "Results found on a server cannot go to a panel list",
            );
        }
        if matches!(view.state, State::Waiting | State::Running) {
            return say(
                "검색이 끝난 뒤에 보낼 수 있음 (Esc로 멈춤)",
                "Wait for the search to end (Esc stops it) before sending",
            );
        }
        if view.hits.is_empty() {
            return say("보낼 결과가 없음", "No results to send");
        }
        let panel = &self.panels[self.active];
        // only the folder that was searched: a panel that has moved on, a
        // server or an archive would show paths that are not its own
        let here = matches!(panel.location, Location::Local | Location::List(_))
            && (view.whole || panel.cwd == view.root)
            && self.trash_views[self.active].is_none();
        if !here {
            return say(
                "패널이 검색한 폴더에 있지 않아 보낼 수 없음",
                "The panel is not in the folder that was searched",
            );
        }
        None
    }

    /// Tab on the search results: show them in the active panel as a list
    /// of files from many folders, and close the page. The files are looked
    /// at again on a worker (sizes, times); nothing is searched again.
    fn feed_panel(&mut self) {
        use crate::search_view::State;
        let Some(view) = self.search.as_ref() else {
            return;
        };
        let idx = self.active;
        let panel = &self.panels[idx];
        let back_focus = match &panel.location {
            // a list fed from a list goes back to the same folder place
            Location::List(old) => old.back_focus.clone(),
            _ => panel.current().map(|e| e.os_name.clone()),
        };
        let query = match &view.text {
            Some(t) => format!("{} \"{t}\"", view.pattern),
            None => view.pattern.clone(),
        };
        let capped = !matches!(view.state, State::Done(s) if !s.capped);
        // the folder of the panel stays its folder: for a shell, the exit,
        // the next search and the way back
        let root = match view.whole {
            true => panel.cwd.clone(),
            false => view.root.clone(),
        };
        let entries = match view.whole {
            false => crate::feed::entries_from_hits(&view.hits),
            true => {
                let named = |h: &crate::search::Hit| {
                    let by = crate::panel::Names::Anywhere;
                    let rel = crate::panel::selection_key(by, &root, &h.rel)?.into();
                    Some(crate::search::Hit { rel, ..h.clone() })
                };
                let hits: Vec<_> = view.hits.iter().filter_map(named).collect();
                crate::feed::entries_from_hits(&hits)
            }
        };
        let session = Arc::new(crate::feed::ListSession {
            whole: view.whole,
            ..crate::feed::ListSession::new(root, query, capped, back_focus)
        });
        self.search = None;
        self.invalidate_probe();
        self.status = None;
        self.panels[idx].feed_list(session, entries);
        self.reload_panel(idx, None);
    }
}
