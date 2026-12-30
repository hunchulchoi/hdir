//! Events and keys: who gets them.

use super::*;

impl App {
    fn handle_screen_key(&mut self, key: KeyEvent) {
        let action = self.settings.keymap.lookup(Context::Viewer, &key);
        let Some(scr) = self.screen.as_mut() else {
            return;
        };
        let outcome = if scr.is_modal() {
            scr.help_event(&key, action)
        } else if action.is_some_and(|a| scr.apply(a)) {
            screen::HelpOutcome::Close
        } else {
            screen::HelpOutcome::Stay
        };
        match outcome {
            screen::HelpOutcome::Stay => {}
            screen::HelpOutcome::Close => self.screen = None,
            screen::HelpOutcome::OpenReadmeViewer => {
                self.screen = None;
                self.open_bundled_readme();
            }
            screen::HelpOutcome::OpenReadmeBrowser => {
                self.screen = None;
                self.open_readme_in_browser();
            }
        }
    }

    /// Handle a terminal event; returns true when the screen needs a redraw.
    pub fn handle_event(&mut self, event: Event) -> bool {
        if crate::idle::is_input(&event) {
            self.note_input();
        }
        let ended = self.ends_choice(&event);
        self.note_pasted(&event);
        let changed = match self.drags(&event) {
            Some(changed) => changed,
            None => self.take_event(event),
        };
        self.event_is_over();
        ended | changed
    }

    fn take_event(&mut self, event: Event) -> bool {
        // (also a key for the program in the box, or one that is let go)
        if let Event::Key(key) = &event {
            self.note_key_down(key);
        }
        if let Some(changed) = self.box_event(&event) {
            return changed;
        }
        match event {
            // a modifier let go is a release the key list needs to see
            Event::Key(key)
                if key.kind != KeyEventKind::Release
                    || matches!(key.code, KeyCode::Modifier(_)) =>
            {
                // (the next question may look the same: it is another one)
                let moves = matches!(
                    key.code,
                    KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab
                );
                if self.dialog.is_some() && !moves {
                    self.forget_places();
                }
                self.handle_noted_key(key);
                true
            }
            // (nothing else is done with these, but they are the user's)
            Event::Paste(text) => {
                self.last_input = Some((self.mono)());
                // (asked for while the shell is typed into, and on a panel
                // for the paths a drop onto the terminal pastes)
                self.cancel_cd_on_click() | self.take_paste(&text)
            }
            Event::Mouse(m)
                if matches!(
                    m.kind,
                    MouseEventKind::Down(_)
                        | MouseEventKind::ScrollUp
                        | MouseEventKind::ScrollDown
                        | MouseEventKind::ScrollLeft
                        | MouseEventKind::ScrollRight
                ) =>
            {
                self.last_input = Some((self.mono)());
                self.cancel_cd_on_click() | self.mouse(m)
            }
            // a key let go is activity too: a red question counts it
            Event::Key(key) => {
                self.window_key_released(key.code);
                self.plugin_key_released(key.code);
                self.note_release();
                false
            }
            Event::Resize(..) => true,
            Event::FocusGained => {
                self.note_return();
                false
            }
            // no release will come for what was held: the bar goes plain
            Event::FocusLost => {
                self.release_modifiers();
                true
            }
            _ => false,
        }
    }

    /// A key that did not come as an event: a button stands for it.
    pub fn handle_key(&mut self, key: KeyEvent) {
        self.note_key_down(&key);
        self.handle_noted_key(key);
    }

    fn handle_noted_key(&mut self, key: KeyEvent) {
        let mut let_go = false;
        if key.kind != KeyEventKind::Release && !matches!(key.code, KeyCode::Modifier(_)) {
            self.last_input = Some((self.mono)());
            if key.code != KeyCode::Esc {
                self.drop_esc_hint();
            }
            match self.key_while_checked(key) {
                drop_glue::Waited::Kept => return,
                drop_glue::Waited::LetGo => let_go = true,
                drop_glue::Waited::No => {}
            }
        }
        let docker = self.docker_place_waits();
        // (a modifier alone does nothing yet)
        let cancelled = key.kind != KeyEventKind::Release
            && !matches!(key.code, KeyCode::Modifier(_))
            && !self.fail_box_takes(&key)
            && self.cancel_cd_on_input();
        // (Esc for the question of `o` is not for its window too)
        if cancelled && docker && key.code == KeyCode::Esc {
            return;
        }
        self.esc_spares_filter = cancelled || let_go;
        self.handle_user_key(key);
        self.esc_spares_filter = false;
        self.git_question_waits();
        self.keep_tool_size();
        if cancelled {
            self.say_cd_cancelled();
        }
        if let_go {
            self.say_paste_let_go();
        }
    }

    fn handle_user_key(&mut self, key: KeyEvent) {
        // the keyboard protocol reports some keys otherwise than the old way
        // did: bring them to the old form here, once
        // Ctrl+M/I/[ are Enter/Tab/Esc unless the user bound the chord (a
        // text field has no commands: there they stay Enter/Tab/Esc)
        let held_mods = key.modifiers;
        // Ctrl/Alt with a jamo from the Korean input source
        let key = self.hangul_chord(key);
        let key = if self.typing_text() || !self.bound_here(&key) {
            crate::key_hints::legacy_ctrl(key)
        } else {
            key
        };
        let key = crate::key_hints::shifted(key);
        let key = if self.typing_text() {
            crate::key_hints::altgr_text(key)
        } else {
            key
        };
        if self.hint_key(&key, held_mods) {
            return;
        }
        self.note_held(key.code);
        if self.window_key_still_down(key.code) {
            return;
        }
        self.keys_seen += 1;
        self.settle_splash();
        if self.splash.is_some() {
            match crate::splash::key_use(&key) {
                crate::splash::KeyUse::Ignore => return,
                crate::splash::KeyUse::Swallow => {
                    self.splash = None;
                    return;
                }
                crate::splash::KeyUse::Pass => self.splash = None,
            }
        }
        // also a key the box below takes is one between two closes
        self.close_again_quits = None;
        if self.fail_box_key(&key) || self.hangul_notice_key(&key) {
            return;
        }
        self.sync_filter();
        let was_asking = self.quit_asking();
        self.handle_key_inner(key);
        self.uncover_input(key.code);
        // a plain letter (`q`) opened the quit question while jobs run or
        // wait: what is typed next must not answer it
        if !was_asking
            && self.quit_asking()
            && matches!(key.code, KeyCode::Char(_))
            && !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
            && self.quit_cuts_short()
            && !self.ask_guard.is_zero()
        {
            self.quit_guard = Some((self.mono)() + self.ask_guard);
        }
        self.sync_filter();
        self.track_history();
        self.sync_leader();
        // Any overlay opened by this key supersedes a pending text probe.
        if self.dialog.is_some()
            || self.screen.is_some()
            || self.viewer.is_some()
            || self.follow_full()
            || self.tool_window().is_some()
            || self.cron_form.is_some()
            || self.env_form.is_some()
            || self.git_write.form.is_some()
            || self.plugin_acts.form.is_some()
            || self.menu.is_some()
            || self.search.is_some()
            || self.jump.is_some()
            || self.palette.is_some()
            || self.dir_jump.is_some()
            || self.alias_view.is_some()
            || self.server_ui.form.is_some()
            || self.compare.is_some()
            || self.env_compare.is_some()
            || self.dircmp.is_some()
            || self.cleanup.is_some()
            || self.rename.is_some()
        {
            self.invalidate_probe();
        }
    }

    /// Is this key the one before it, held on? Not every terminal tells a
    /// repeat from a press, nor when a key is let go; the window does.
    fn note_key_down(&mut self, key: &KeyEvent) {
        let code = crate::key_hints::legacy_ctrl(*key).code;
        if matches!(code, KeyCode::Modifier(_)) {
            return;
        }
        self.key_held = KeyHeld::No;
        if key.kind == KeyEventKind::Release {
            self.key_down.take_if(|down| down.code == code);
            return;
        }
        let now = (self.mono)();
        let held = (self.key_down.take())
            .filter(|down| down.code == code)
            .and_then(|down| down.again(now));
        self.key_held = if key.kind == KeyEventKind::Repeat {
            KeyHeld::Yes
        } else if held.is_some() && !self.ask_guard.is_zero() && !self.in_window {
            KeyHeld::Maybe
        } else {
            self.key_cleared = false;
            KeyHeld::No
        };
        self.key_down = held.or(Some(HeldAnswer {
            code,
            last: now,
            repeating: false,
        }));
    }

    /// A program had the keys until now: the Esc that it ended with may
    /// still be down.
    pub(super) fn esc_may_be_down(&mut self) {
        self.key_down = Some(HeldAnswer {
            code: KeyCode::Esc,
            last: (self.mono)(),
            repeating: false,
        });
    }

    /// A key arrived: is it still the one that answered a job's question?
    fn note_held(&mut self, code: KeyCode) {
        self.ask_repeat = false;
        // another key in between: it was let go
        let Some(held) = self.ask_held.take().filter(|h| h.code == code) else {
            return;
        };
        self.ask_held = held.again((self.mono)());
        self.ask_repeat = self.ask_held.is_some() && !self.ask_guard.is_zero();
    }

    /// Still the key that closed the pane beside the files, not let go since?
    fn side_closer_held(&mut self, code: KeyCode) -> bool {
        let held = self.side_closer.take().filter(|h| h.code == code);
        self.side_closer = held.and_then(|h| h.again((self.mono)()));
        self.side_closer.is_some()
    }

    pub(super) fn handle_key_inner(&mut self, key: KeyEvent) {
        if self.rest_of_theme(key) {
            return;
        }
        if key.kind == KeyEventKind::Release {
            return;
        }
        // no clock here: the first repeat of a held key can be a second away
        if key.kind == KeyEventKind::Repeat && self.held_no == Some(key.code) {
            return;
        }
        self.held_no = None;
        self.places.tree_wanted = false;
        if self.side_closer_held(key.code) {
            return;
        }
        if self.tool_jobs_key(&key) {
            // a key all the same: the job just confirmed waits for a pause too
            self.ask_fresh = None;
            return;
        }
        if self.leader.is_some() && self.leader_key(key) {
            return;
        }
        if let Some(until) = self.esc_guard.take() {
            let now = (self.mono)();
            let esc = key.code == KeyCode::Esc
                && !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
            // (in a dialog too: what the quit question covered may be back)
            if esc && now < until {
                self.esc_guard = Some(now + self.ask_guard);
                return;
            }
        }
        if self.dialog.is_none() {
            self.ask_fresh = None;
        }
        if self.palette_guard_drops(&key) {
            return;
        }
        if self.cmdline.is_some() {
            self.handle_cmdline_key(key);
            return;
        }
        if self.filter_input.is_some() {
            self.handle_filter_key(key);
            return;
        }
        if self.dialog.is_some() {
            self.handle_dialog_key(key);
            return;
        }
        if self.quit_block.is_open() {
            self.quit_block_key(key);
            return;
        }
        if self.jobwin.is_open() {
            self.job_window_key(key);
            return;
        }
        if self.server_ui.form.is_some() {
            self.handle_server_form_key(key);
            return;
        }
        if self.git_write.form.is_some() {
            self.handle_commit_form_key(key);
            return;
        }
        if self.plugin_acts.form.is_some() {
            self.handle_plugin_form_key(key);
            return;
        }
        if self.cron_form.is_some() {
            self.handle_cron_form_key(key);
            return;
        }
        if self.env_form.is_some() {
            self.handle_env_form_key(key);
            return;
        }
        // drawn over everything but a dialog, so it takes keys before the rest
        if self.palette.is_some() {
            self.handle_palette_key(key);
            return;
        }
        if self.job_list.is_some() {
            self.handle_job_list_key(key);
            return;
        }
        if self.alias_view.is_some() {
            self.handle_alias_key(key);
            return;
        }
        if self.props.open.is_some() {
            let toggle =
                self.settings.keymap.lookup(Context::Panel, &key) == Some(Action::Properties);
            self.props.handle_key(&key, toggle);
            return;
        }
        if self.tree_menu_open() {
            self.handle_menu_key(key);
            return;
        }
        if self.tree.is_some() {
            self.handle_tree_key(key);
            return;
        }
        if self.screen.is_some() {
            self.handle_screen_key(key);
            return;
        }
        if self.viewer.is_some() {
            self.handle_viewer_key(key);
            return;
        }
        if self.search.is_some() {
            self.handle_search_key(key);
            return;
        }
        if self.jump.is_some() {
            self.handle_jump_key(key);
            return;
        }
        if self.dir_jump.is_some() {
            self.handle_dir_jump_key(key);
            return;
        }
        if self.compare.is_some() {
            self.handle_compare_key(key);
            return;
        }
        if self.env_compare.is_some() {
            self.handle_env_compare_key(key);
            return;
        }
        if self.dircmp.is_some() {
            self.handle_dircmp_key(key);
            return;
        }
        if self.cleanup.is_some() {
            self.handle_cleanup_key(key);
            return;
        }
        if self.rename.is_some() {
            self.handle_rename_key(key);
            return;
        }
        if self.menu.is_some() {
            self.handle_menu_key(key);
            return;
        }
        if self.preview_full_key(&key) {
            return;
        }
        if self.pane_help_key(&key) {
            return;
        }
        if self.follow_takes_keys() {
            self.handle_follow_key(key);
            return;
        }
        if self.follow_focus_key(&key) || self.tool_focus_key(&key) {
            return;
        }
        // a tool window takes all keys until it is left or closed
        if let Some(kind) = self.tool_window() {
            self.handle_tool_key(kind, key);
            return;
        }
        if self.shell_takes_keys() {
            self.handle_shell_key(key);
            return;
        }
        if self.shell_focus_key(&key) {
            return;
        }
        if self.trash_views[self.active].is_some() {
            self.handle_trash_key(key);
            return;
        }
        let Some(action) = self.settings.keymap.lookup(Context::Panel, &key) else {
            if !self.open_leader(&key, Context::Panel) {
                self.hint_unbound(&key, Context::Panel);
            }
            return;
        };
        self.panel_action(action);
        // held on, it would go to and fro
        if action == Action::PreviewFull {
            self.held_no = Some(key.code);
        }
    }
}
