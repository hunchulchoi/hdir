//! Dialogs: their keys, and what an answer starts.

use super::*;

pub(super) fn server_link_end(r: Result<(), String>, name: &str) -> PermResult {
    match r {
        Ok(()) => Ok(PermEnd::Done(crate::tr!(
            "심볼릭 링크 생성 완료: {name}",
            "Created symlink: {name}"
        ))),
        Err(e) if e == crate::session::cancelled_msg() => Ok(PermEnd::Cancelled(crate::tr!(
            "심볼릭 링크 생성 취소됨: 서버에는 만들어졌을 수 있음: {name}",
            "Symlink cancelled: it may have been made on the server: {name}"
        ))),
        Err(e) => Err(e),
    }
}

/// What a key means to the job question on screen.
enum QuestionKey {
    /// Esc: the question waits, the job goes on waiting.
    Later,
    /// Taken as part of typing: nothing happens, the guard restarts.
    Swallow,
    /// For the question itself.
    Dialog,
    /// Not for the question: it waits and the key goes on underneath.
    Elsewhere,
}

/// Purge only the `wanted` items that a fresh listing still contains (matched
/// by id); the rest are skipped, never purged.
fn purge_verified(store: &dyn TrashBackend, wanted: &[TrashEntry]) -> PurgeReport {
    let fresh = match store.list() {
        Ok(f) => f,
        Err(e) => {
            return PurgeReport {
                error: Some(e),
                ..Default::default()
            };
        }
    };
    let (keep, skipped) = trash::match_fresh(wanted, &fresh);
    if keep.is_empty() {
        return PurgeReport {
            skipped,
            ..Default::default()
        };
    }
    let tried: Vec<PathBuf> = keep
        .iter()
        .map(|e| e.original_path().unwrap_or_else(|| e.name().into()))
        .collect();
    match store.purge(&keep) {
        Ok(()) => PurgeReport {
            purged: keep.len(),
            skipped,
            error: None,
            tried,
        },
        Err(e) => PurgeReport {
            skipped,
            error: Some(e),
            tried,
            ..Default::default()
        },
    }
}

/// Said when a question that opened by itself passes a key over.
fn just_came() -> String {
    crate::i18n::t(
        "창이 막 떠서 키를 넘김 · 잠시 뒤 다시 누르세요",
        "Key ignored: the window has just come · press it again in a moment",
    )
    .into()
}

impl App {
    pub(super) fn handle_dialog_key(&mut self, key: KeyEvent) {
        if self.theme_paste_is_open() {
            return self.theme_paste_key(key);
        }
        if matches!(
            self.dialog,
            Some((_, PendingAction::Conflict | PendingAction::ExtractLarge))
        ) {
            match self.question_key(&key) {
                QuestionKey::Swallow => return,
                QuestionKey::Later => {
                    self.question_back_to_waiting();
                    self.ask_put_aside = true;
                    return;
                }
                QuestionKey::Elsewhere => {
                    // not for the question: it waits, and the key does what
                    // it does on whatever is underneath. Within the guard it
                    // was typed before the question could be read, so only
                    // later does it put the question aside for good
                    let now = (self.mono)();
                    self.ask_put_aside = self.ask_ignore_until.is_none_or(|u| now >= u);
                    self.question_back_to_waiting();
                    if self.jobwin.is_open()
                        || self.quit_block.is_open()
                        || self.tool_window().is_some()
                    {
                        // never on into the window under it, where Del
                        // cancels or removes; nor do the repeats of a key
                        // held down
                        self.ask_held = Some(HeldAnswer {
                            code: key.code,
                            last: now,
                            repeating: false,
                        });
                    } else {
                        self.handle_key_inner(key);
                    }
                    return;
                }
                QuestionKey::Dialog => {}
            }
        }
        // a held key repeats: it never answers the quit question
        if self.quit_asking() && key.kind != KeyEventKind::Press {
            return;
        }
        if self.quit_guarded(&key) {
            return;
        }
        // the delete question lies on the servers list: ← goes back to it,
        // as Esc does (the buttons are reached with →, Tab or `y`)
        let key = match self.dialog {
            Some((_, PendingAction::ServerDelete { .. }))
                if key.code == KeyCode::Left && key.modifiers.is_empty() =>
            {
                KeyEvent {
                    code: KeyCode::Esc,
                    ..key
                }
            }
            _ => key,
        };
        if matches!(self.dialog, Some((_, PendingAction::SelectPattern { .. })))
            && self.filter_dialog_complete_key(key)
        {
            return;
        }
        let before = self.ask_answered;
        self.dispatch_dialog_key(key);
        if self.ask_answered != before {
            let now = (self.mono)();
            self.ask_held = Some(HeldAnswer {
                code: key.code,
                last: now,
                repeating: false,
            });
        }
        self.open_pending_conflict();
    }

    /// What a key does to the job question on screen.
    ///
    /// Only the keys the question has use for count: Esc, Enter, Tab and the
    /// arrows, and plain letters. Anything else (Ctrl/Alt chords, F-keys,
    /// Backspace, ...) is no answer and no part of answering: it sends the
    /// question back to waiting. The guard slides: every key it swallows
    /// restarts it, so typing (even into a window the key opened) never gets
    /// to answer. After the guard a plain letter that is not an answer is
    /// taken for typing as well and restarts it, so "foo" cannot end in the
    /// `o` of Overwrite. A letter that is an answer, after a pause, answers a
    /// question the user asked for or just confirmed; in one that came by
    /// itself after a pause (and its follow-ups) it only moves the choice.
    /// Esc is "later", never "cancel".
    fn question_key(&mut self, key: &KeyEvent) -> QuestionKey {
        let now = (self.mono)();
        let mapped = self.dialog_key(*key);
        let chord = mapped
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        // Tab moves the choice only in a question the user asked for; in
        // one that opened by itself it is the key that switches panels
        let tab = matches!(mapped.code, KeyCode::Tab | KeyCode::BackTab);
        let for_question = !chord
            && matches!(
                mapped.code,
                KeyCode::Esc | KeyCode::Enter | KeyCode::Left | KeyCode::Right | KeyCode::Char(_)
            )
            || tab && !chord && self.ask_by_user;
        if !for_question {
            return QuestionKey::Elsewhere;
        }
        let len = self.ask_guard;
        let guarded = self.ask_ignore_until.is_some_and(|u| now < u);
        // a trial on a copy: which option does this letter pick?
        let picks = match (mapped.code, &self.dialog) {
            (KeyCode::Char(_), Some((d, _))) => match d.clone().handle_key(mapped) {
                DialogResult::Chosen(i) => Some(i),
                _ => None,
            },
            _ => None,
        };
        let answer_letter = picks.is_some();
        // a plain key the panel has a use for (`:`, `+`, Space, vim's j/k, ...)
        // is no typing for the question: it does its own work, like a chord
        if matches!(mapped.code, KeyCode::Char(_))
            && !answer_letter
            && self.settings.keymap.lookup(Context::Panel, key).is_some()
        {
            return QuestionKey::Elsewhere;
        }
        // a held key never decides: the terminal says that it is held, or
        // (where no repeat is reported) the timing tells
        let decides = matches!(mapped.code, KeyCode::Enter | KeyCode::Esc) || answer_letter;
        let too_soon =
            mapped.code == KeyCode::Enter && self.ask_enter_after.is_some_and(|u| now < u);
        if self.ask_repeat || too_soon || (decides && key.kind == KeyEventKind::Repeat) {
            return QuestionKey::Swallow;
        }
        let typing = matches!(mapped.code, KeyCode::Char(_)) && !answer_letter;
        if guarded || typing {
            self.ask_ignore_until = (!len.is_zero()).then(|| now + len);
            return QuestionKey::Swallow;
        }
        self.ask_ignore_until = None;
        if mapped.code == KeyCode::Esc {
            return QuestionKey::Later;
        }
        // (a letter of a paste chooses nothing either: the question refuses it)
        let pasted = self.key_is_pasted();
        if let Some(i) = picks
            && !pasted
            && self.ask_unasked.is_some()
            && self.ask_unasked == self.ask_job
            && let Some((Dialog::Choice { selected, .. }, _)) = &mut self.dialog
        {
            // one letter is too little to overwrite on: Enter answers, and
            // not one that comes with it
            *selected = i;
            self.ask_enter_after = (!len.is_zero()).then(|| now + len);
            return QuestionKey::Swallow;
        }
        QuestionKey::Dialog
    }

    /// Take the job question off the screen without answering it: the job
    /// stays blocked (and can be cancelled), the question is listed as
    /// waiting and opens again from the job list.
    pub(super) fn question_back_to_waiting(&mut self) {
        if let Some(asked) = self.ask_open.take() {
            match asked {
                Asked::Conflict(dest) => self.pending_conflict = Some(dest),
                Asked::Large(bytes) => self.pending_large = Some(bytes),
            }
        }
        self.dialog = None;
        self.ask_job = None;
        self.ask_fresh = None;
        self.ask_wanted = None;
        self.ask_ignore_until = None;
    }

    /// Map a key through the dialog context: bound confirm/cancel keys become
    /// Enter/Esc. In text inputs, plain characters are always text.
    fn dialog_key(&self, key: KeyEvent) -> KeyEvent {
        let Some((dlg, _)) = self.dialog.as_ref() else {
            return key;
        };
        let plain_char = matches!(key.code, KeyCode::Char(_))
            && !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if matches!(dlg, Dialog::Input { .. }) && plain_char {
            return key;
        }
        let code = match self.settings.keymap.lookup(Context::Dialog, &key) {
            Some(Action::Confirm) => KeyCode::Enter,
            Some(Action::Cancel) => KeyCode::Esc,
            _ => return key,
        };
        KeyEvent::new_with_kind(code, KeyModifiers::NONE, key.kind)
    }

    /// While the quit question shows, a quit key (as bound in the table the
    /// question was opened from) answers yes and its own cd choice wins: it is the latest thing
    /// the user said. A held key (Repeat) does not count, and the keys that
    /// already mean yes/no keep that meaning.
    /// The quit question opened by typing: every key but Esc / `n` is
    /// swallowed and restarts the guard (a typist is not answering).
    fn quit_guarded(&mut self, key: &KeyEvent) -> bool {
        let Some(until) = self.quit_guard else {
            return false;
        };
        if !self.quit_asking() && !self.cancel_all_asking() {
            self.quit_guard = None;
            return false;
        }
        let now = (self.mono)();
        if now >= until {
            self.quit_guard = None;
            return false;
        }
        let cancel = matches!(
            self.dialog_key(*key).code,
            KeyCode::Esc | KeyCode::Char('n' | 'N')
        ) && !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if cancel {
            return false;
        }
        self.quit_guard = Some(now + self.ask_guard);
        true
    }

    fn quit_key_answers_yes(&mut self, key: &KeyEvent) -> bool {
        // (never "end by force?": only its button answers that)
        let Some((Dialog::Confirm { .. }, PendingAction::Quit { ctx, .. })) = self.dialog else {
            return false;
        };
        if key.kind != KeyEventKind::Press
            || (matches!(
                key.code,
                KeyCode::Enter | KeyCode::Esc | KeyCode::Char('y' | 'Y' | 'n' | 'N')
            ) && !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT))
            // a cancel key of the user's own is an answer too, and it wins
            || self.settings.keymap.lookup(Context::Dialog, key) == Some(Action::Cancel)
        {
            return false;
        }
        match self.settings.keymap.lookup(ctx, key).and_then(Leaving::of) {
            Some(_) if self.key_is_pasted() => {
                self.status = Some(pasted_glue::came_together());
                true
            }
            Some(how) => {
                self.dialog = None;
                self.quit_unless_refused(how, ctx);
                true
            }
            _ => false,
        }
    }

    fn dispatch_dialog_key(&mut self, key: KeyEvent) {
        if self.quit_key_answers_yes(&key) {
            return;
        }
        let key = self.dialog_key(key);
        let perm_ready = self.perm_ready();
        // monotonic: a wall clock set back or forward changes nothing here
        let now_ms = self.mono_ms();
        let burst = self.key_is_pasted();
        let Some((dlg, act)) = self.dialog.as_mut() else {
            return;
        };
        // reading on is no answer, and no key that the ones below wait for
        if dlg.scroll_key(&key) {
            return;
        }
        // a question nobody asked for: what is typed as it comes is no answer
        if let Some(ready) = self.purge_ready
            && matches!(act, PendingAction::DeletePermanent { .. })
            && key.code != KeyCode::Esc
            && key.kind != KeyEventKind::Release
            && (burst || now_ms < ready)
        {
            self.purge_ready = Some(ready.max(now_ms.saturating_add(dialog::SETTLE_MS)));
            return;
        }
        let unasked = match act {
            PendingAction::NewVersion(new) => Some((&mut new.guard, update_glue::LETTERS)),
            PendingAction::OfflineMode(guard) => Some((guard, offline_offer_glue::LETTERS)),
            PendingAction::Space(ask) => Some((&mut ask.guard, space_glue::LETTERS)),
            PendingAction::News(guard) => Some((guard, news_glue::LETTERS)),
            PendingAction::RecipeConfirm(Some(guard)) | PendingAction::RecipeSudo(guard) => {
                // Tab and the arrows go about the panels, and Enter behind
                // them opens a folder there. (An arrow picks a button all the
                // same; Tab does only where the person asked for the question)
                let letters = recipe_glue::LETTERS;
                let about = !matches!(key.code, KeyCode::Enter | KeyCode::Esc | KeyCode::Char(_));
                if about && key.kind != KeyEventKind::Release {
                    let tab = matches!(key.code, KeyCode::Tab | KeyCode::BackTab);
                    let taken = guard.takes(&key, now_ms, burst, letters) && !tab;
                    guard.was_for_the_panels(now_ms);
                    if !taken {
                        self.status = Some(just_came());
                        return;
                    }
                }
                (!about).then_some((guard, letters))
            }
            _ => None,
        };
        if let Some((guard, letters)) = unasked
            && !guard.takes(&key, now_ms, burst, letters)
        {
            // (what is only typed on needs no word)
            if !burst && update_glue::Unasked::answers(&key, letters) {
                self.status = Some(just_came());
            }
            return;
        }
        // a key read together with others (the rest of a paste), one that is
        // held, and one pressed before the question was seen are no answer to
        // a drop: that starts a job
        if let PendingAction::Dropped { ready, .. } = act
            && key.code != KeyCode::Esc
            && key.kind != KeyEventKind::Release
        {
            let now = (self.mono)();
            let early = now < *ready;
            if early {
                // (who types on goes on typing)
                *ready = now + self.ask_guard;
            }
            if early || burst || key.kind == KeyEventKind::Repeat {
                // (what is only typed on needs no word)
                if early && !burst {
                    self.status = Some(just_came());
                }
                return;
            }
        }
        let is_perm = matches!(act, PendingAction::DeletePermanent { .. });
        let is_update = matches!(act, PendingAction::Update(_));
        // a key read together with others is part of a paste, not a decision
        if burst {
            dlg.note_key(now_ms);
        }
        let button = pasted_glue::button(dlg);
        let mut result = dlg.handle_key_at(key, Some(now_ms));
        if burst {
            pasted_glue::keep_button(dlg, button, &key);
        }
        if burst && pasted_glue::answers_at_once(dlg, &result) {
            self.status = Some(pasted_glue::came_together());
            return;
        }
        if matches!(result, DialogResult::Submitted(_)) && self.pasted.refuses_enter(burst) {
            self.status = Some(pasted_glue::came_together());
            return;
        }
        // an Enter on Delete that was passed over: say so
        if result == DialogResult::Pending
            && key.code == KeyCode::Enter
            && key.kind == KeyEventKind::Press
            && matches!(
                dlg,
                Dialog::Choice {
                    danger: true,
                    selected: 0,
                    ..
                } | Dialog::Choice {
                    guarded: Some(_),
                    selected: 0,
                    ..
                }
            )
        {
            self.status = Some(crate::tr!(
                "방금 다른 키가 눌려 Enter를 무시함 · 잠시 뒤 다시 누르세요",
                "Enter ignored: another key was just pressed · press it again in a moment"
            ));
        }
        // the identities of the items are taken off the UI thread: until
        // they are in, Delete is not accepted (n / Esc still cancel)
        if result == DialogResult::Chosen(0) && is_perm && !perm_ready {
            result = DialogResult::Pending;
            self.status = Some(perm_checking_msg());
        }
        // a red question, or the commands of an update, that the terminal is
        // too small to show whole is not answered with "yes" (Esc / n still
        // cancel)
        let seen = ratatui::layout::Rect::new(0, 0, self.term_width, self.term_height);
        let red_yes =
            result == DialogResult::Chosen(0) && matches!(dlg, Dialog::Choice { danger: true, .. });
        // nor is a command of which only a part shows
        let cut_command = result == DialogResult::Chosen(0)
            && match act {
                // what is allowed to run must have been read whole
                PendingAction::RunAlias { .. }
                | PendingAction::PluginRun { .. }
                | PendingAction::PluginAct(_)
                | PendingAction::Update(_) => true,
                PendingAction::NewVersion(new) => new.runs(),
                _ => false,
            }
            && !dialog::shows_whole(dlg, seen);
        if (red_yes || (is_update && result == DialogResult::Confirmed))
            && !dialog::can_answer_in(dlg, seen)
            || cut_command
        {
            result = DialogResult::Pending;
            self.status = Some(crate::tr!(
                "터미널이 너무 작아 확인할 수 없음: 창을 키우세요",
                "Terminal too small to confirm: make the window bigger"
            ));
        }
        // nor one about packages that was not made for this screen
        if result == DialogResult::Chosen(0)
            && matches!(&self.dialog, Some((_, PendingAction::Packages(job))) if self.packages_unseen(job))
        {
            result = DialogResult::Pending;
        }
        // nor a push or a fetch, on a screen that may no longer show where
        if result == DialogResult::Chosen(0)
            && let Some((_, PendingAction::GitPush(_, size))) = &self.dialog
            && (self.term_width < size.0 || self.term_height < size.1)
        {
            result = DialogResult::Pending;
            self.status = Some(crate::tr!(
                "터미널이 너무 작아 확인할 수 없음: 창을 키우세요",
                "Terminal too small to confirm: make the window bigger"
            ));
        }
        if result == DialogResult::Pending {
            return;
        }
        let Some((_, action)) = self.dialog.take() else {
            return;
        };
        // no to the question nobody asked for: the failure box left these out
        if let PendingAction::DeletePermanent { targets, .. } = &action
            && self.purge_ready.take().is_some()
            && matches!(result, DialogResult::Cancelled | DialogResult::Chosen(1))
        {
            let n = targets.len();
            self.status = Some(super::delete_glue::purge_left(n, cfg!(windows)));
        }
        if is_perm {
            self.perm_records = None;
            if self.status.as_deref() == Some(perm_checking_msg().as_str()) {
                self.status = None;
            }
        }
        if matches!(action, PendingAction::Quit { .. })
            && !matches!(result, DialogResult::Confirmed | DialogResult::Chosen(0))
            && !self.ask_guard.is_zero()
            && (self.queue.running().is_some() || self.under_quit.is_some())
        {
            // Esc / n closed it: a held key must not reach the job, or what
            // the question covered, next
            self.esc_guard = Some((self.mono)() + self.ask_guard);
        }
        match (action, result) {
            (PendingAction::RunAlias { cmd, at }, DialogResult::Chosen(0)) => {
                if at == self.panels_at() {
                    self.run_expanded(&cmd);
                } else {
                    self.status = Some(panels_changed_msg().into());
                }
            }
            (PendingAction::RunAlias { .. }, _) => {}
            (PendingAction::Dropped { files, at, .. }, DialogResult::Chosen(n @ (0 | 1))) => {
                let kind = if n == 0 { JobKind::Copy } else { JobKind::Move };
                self.put_dropped(kind, files, &at);
            }
            (PendingAction::Dropped { .. }, _) => {}
            (PendingAction::Mkdir { at }, DialogResult::Submitted(_))
            | (PendingAction::NewFile { at }, DialogResult::Submitted(_))
            | (PendingAction::Rename { at, .. }, DialogResult::Submitted(_))
            | (PendingAction::Transfer { at, .. }, DialogResult::Submitted(_))
                if at != self.panels_at() =>
            {
                self.status = Some(panels_changed_msg().into());
            }
            (PendingAction::GoToPath, DialogResult::Submitted(text)) => self.run_go_to_path(&text),
            (PendingAction::Setting(key), DialogResult::Submitted(text)) => {
                self.setting_typed(key, &text);
            }
            (PendingAction::TrashSelectOlder { panel }, DialogResult::Submitted(text)) => {
                self.select_trash_older(panel, &text);
            }
            (PendingAction::FindName, DialogResult::Submitted(pattern)) => {
                let pattern = if pattern.trim().is_empty() {
                    "*".to_string()
                } else {
                    pattern
                };
                self.dialog = Some((
                    Dialog::input_optional(
                        crate::i18n::t("파일 찾기", "Find files"),
                        crate::i18n::t(
                            "찾을 글자 (비우면 이름만 찾음):",
                            "Text to find in files (empty = names only):",
                        ),
                        "",
                    ),
                    PendingAction::FindText { pattern },
                ));
            }
            (PendingAction::FindComputer, DialogResult::Submitted(name)) => {
                self.start_find_computer(name);
            }
            (PendingAction::FindText { pattern }, DialogResult::Submitted(text)) => {
                self.start_search(pattern, text);
            }
            (PendingAction::SelectPattern { select }, DialogResult::Submitted(text)) => {
                let now = (self.clock)();
                match self.active_panel_mut().select_matching(&text, select, now) {
                    Ok(_) => self.selection_status(),
                    Err(msg) => {
                        // back to the input with the text, to fix it
                        self.show_select_pattern(select, &text);
                        self.status = Some(msg);
                    }
                }
            }
            (PendingAction::Mkdir { .. }, DialogResult::Submitted(name)) => {
                if self.busy() {
                    self.status =
                        Some(crate::i18n::t("작업 진행 중", "Operation in progress").into());
                    return;
                }
                let parent = self.active_panel().cwd.clone();
                let (p, n) = (parent.clone(), name.clone());
                if let Some(session) = self.active_panel().location.session().cloned() {
                    let sess = Arc::clone(&session);
                    let journaled = self.journal_on();
                    self.task = Some(BgTask::spawn(
                        BgKind::RemoteMkdir {
                            panel: self.active,
                            parent,
                            name,
                            session,
                        },
                        move || {
                            let made = remote_ops::mkdir(&sess, &p, &n);
                            BgResult::RemoteMkdir(seen_there(&sess, journaled, made))
                        },
                    ));
                    self.status = Some(crate::i18n::t("폴더 생성 중…", "Creating folder…").into());
                    return;
                }
                self.task = Some(BgTask::spawn(
                    BgKind::Mkdir {
                        panel: self.active,
                        parent,
                        name,
                    },
                    move || BgResult::Mkdir(fs_ops::make_dir(&p, &n)),
                ));
                self.status = Some(crate::i18n::t("폴더 생성 중…", "Creating folder…").into());
            }
            (PendingAction::NewFile { .. }, DialogResult::Submitted(name)) => {
                if self.busy() {
                    self.status =
                        Some(crate::i18n::t("작업 진행 중", "Operation in progress").into());
                    return;
                }
                let parent = self.active_panel().cwd.clone();
                let session = self.active_panel().location.session().cloned();
                let (p, n, sess) = (parent.clone(), name.clone(), session.clone());
                let journaled = self.journal_on();
                self.task = Some(BgTask::spawn(
                    BgKind::NewFile {
                        panel: self.active,
                        parent,
                        name,
                        session,
                    },
                    move || {
                        BgResult::NewFile(match sess {
                            Some(s) => {
                                let made = remote_ops::new_file(&s, &p, &n);
                                seen_there(&s, journaled, made)
                            }
                            None => fs_ops::make_file(&p, &n)
                                .map(|path| (path, None))
                                .map_err(|e| e.to_string()),
                        })
                    },
                ));
                self.status = Some(crate::i18n::t("파일 생성 중…", "Creating file…").into());
            }
            (PendingAction::Rename { from, .. }, DialogResult::Submitted(name)) => {
                if self.busy() {
                    self.status =
                        Some(crate::i18n::t("작업 진행 중", "Operation in progress").into());
                    return;
                }
                let (f, n) = (from.clone(), name.clone());
                if let Some(session) = self.active_panel().location.session().cloned() {
                    if let Some(why) = self.saving_in(&session, std::slice::from_ref(&from)) {
                        self.status = Some(why);
                        return;
                    }
                    let sess = Arc::clone(&session);
                    let journaled = self.journal_on();
                    self.task = Some(BgTask::spawn(
                        BgKind::RemoteRename {
                            panel: self.active,
                            from,
                            name,
                            session,
                        },
                        move || {
                            let made = remote_ops::rename(&sess, &f, &n);
                            BgResult::RemoteRename(seen_there(&sess, journaled, made))
                        },
                    ));
                    self.status = Some(crate::i18n::t("이름 변경 중…", "Renaming…").into());
                    return;
                }
                self.task = Some(BgTask::spawn(
                    BgKind::Rename {
                        panel: self.active,
                        from,
                        name,
                    },
                    move || {
                        BgResult::Rename(fs_ops::rename(&f, &n).map(|to| {
                            let mut marks = crate::mark::Marks::default();
                            marks.note(&to);
                            (to, marks)
                        }))
                    },
                ));
                self.status = Some(crate::i18n::t("이름 변경 중…", "Renaming…").into());
            }
            (
                PendingAction::CleanupTrash { items },
                DialogResult::Confirmed | DialogResult::Chosen(0),
            ) => {
                self.confirm_cleanup_delete(items);
            }
            (PendingAction::CleanupTrashAfterProblem { items, asked }, DialogResult::Chosen(1)) => {
                self.queue_cleanup_delete(items, &asked);
            }
            (PendingAction::Trash { paths }, DialogResult::Confirmed | DialogResult::Chosen(0)) => {
                if let Some((asked, msg)) = self.earlier_problem(&paths, None) {
                    self.dialog = Some((
                        Self::ask_again_dialog(msg),
                        PendingAction::TrashAfterProblem { paths, asked },
                    ));
                } else {
                    self.queue_trash(paths, &[]);
                }
            }
            (PendingAction::TrashAfterProblem { paths, asked }, DialogResult::Chosen(1)) => {
                self.queue_trash(paths, &asked);
            }
            (
                PendingAction::Unpack {
                    archives,
                    base,
                    suggested,
                },
                DialogResult::Submitted(raw),
            ) => self.start_unpack(archives, &base, &suggested, &raw),
            (PendingAction::Pack { sources, dest_dir }, DialogResult::Submitted(raw)) => {
                let raw = raw.trim();
                let p = PathBuf::from(raw);
                let dest = if p.is_absolute() { p } else { dest_dir.join(p) };
                let name = dest.file_name().and_then(|n| n.to_str()).unwrap_or(raw);
                let Some(kind) = crate::archive::pack_kind_of(name) else {
                    let why = match crate::archive::kind_of(name) {
                        Some(crate::archive::Kind::Egg) => {
                            crate::i18n::t("EGG는 풀기만 됨", "EGG archives can only be opened")
                        }
                        _ => crate::i18n::t(
                            "지원하지 않는 압축 형식 (.zip, .tar.gz, .7z만 가능)",
                            "Unsupported archive format (use .zip, .tar.gz or .7z)",
                        ),
                    };
                    self.status = Some(why.into());
                    return;
                };
                if dest.is_dir() {
                    self.status = Some(
                        crate::i18n::t(
                            "대상 경로가 폴더임: 파일 이름을 지정하세요",
                            "Destination is a folder: specify a file name",
                        )
                        .into(),
                    );
                    return;
                }
                if dest.exists() {
                    self.dialog = Some((
                        // starts on Cancel: the Enter that accepted the name
                        // must not go on to replace a file for good
                        Dialog::danger_choice(
                            crate::i18n::t("덮어쓰기 확인", "Overwrite archive?"),
                            vec![crate::tr!(
                                "이미 있는 파일을 덮어씁니다 · 되돌릴 수 없습니다: {}",
                                "An existing file will be replaced · cannot be undone: {}",
                                dest.display()
                            )],
                            crate::i18n::t("덮어쓰기", "Overwrite"),
                            crate::i18n::t("취소", "Cancel"),
                        ),
                        PendingAction::PackOverwrite {
                            sources,
                            dest,
                            kind,
                        },
                    ));
                } else {
                    self.start_pack(sources, dest, kind, false);
                }
            }
            (
                PendingAction::PackOverwrite {
                    sources,
                    dest,
                    kind,
                },
                DialogResult::Chosen(0),
            ) => {
                self.start_pack(sources, dest, kind, true);
            }
            (PendingAction::Chmod { paths, remote }, DialogResult::Submitted(raw)) => {
                let spec = match crate::perms::parse_chmod_input(&raw) {
                    Ok(s) => s,
                    Err(e) => {
                        self.status = Some(e);
                        return;
                    }
                };
                if self.perm_waits_for_a_save(remote.as_deref(), &paths) {
                    return;
                }
                let n = paths.len();
                let mode = spec.mode;
                let rec = spec.recursive;
                let what = perm_what(&format!("chmod {mode:04o}"), &paths);
                let log = Arc::clone(&self.perm_failed);
                let noted = Arc::clone(&self.perm_noted);
                let journaled = self.journal_on();
                self.spawn_perm(
                    crate::tr!(
                        "권한 변경 중 ({:04o})…",
                        "Changing permissions ({:04o})…",
                        mode
                    ),
                    what,
                    move |cancel| match remote {
                        Some(sess) => server_perm_end(
                            crate::perm_journal::noted_server_looked(
                                &noted,
                                crate::journal::Op::Chmod,
                                &sess.name,
                                &paths,
                                rec,
                                &|| {
                                    crate::perm_journal::look_server(
                                        &sess, &paths, journaled, &cancel,
                                    )
                                },
                                || crate::remote_ops::chmod(&sess, mode, rec, &paths, &cancel),
                            ),
                            "권한 변경",
                            "chmod",
                            crate::tr!(
                                "권한 변경 완료 ({:04o}, {n}개)",
                                "Changed permissions ({:04o}, {n} item(s))",
                                mode
                            ),
                        ),
                        None => local_perm_end(
                            fail_glue::keep_failed(
                                &log,
                                crate::perm_journal::noted(
                                    &noted,
                                    crate::journal::Op::Chmod,
                                    &paths,
                                    rec,
                                    || crate::perms::local_chmod(&paths, mode, rec, &cancel),
                                )?,
                            ),
                            "권한 변경",
                            "chmod",
                        ),
                    },
                );
            }
            (PendingAction::Chown { paths, remote }, DialogResult::Submitted(raw)) => {
                let spec = match crate::perms::parse_chown_input(&raw) {
                    Ok(s) => s,
                    Err(e) => {
                        self.status = Some(e);
                        return;
                    }
                };
                if self.perm_waits_for_a_save(remote.as_deref(), &paths) {
                    return;
                }
                let arg = spec.to_arg();
                let rec = spec.recursive;
                let n = paths.len();
                let what = perm_what(&format!("chown {arg}"), &paths);
                let log = Arc::clone(&self.perm_failed);
                let noted = Arc::clone(&self.perm_noted);
                let journaled = self.journal_on();
                self.spawn_perm(
                    crate::tr!("소유자 변경 중 ({arg})…", "Changing owner ({arg})…"),
                    what,
                    move |cancel| match remote {
                        Some(sess) => server_perm_end(
                            crate::perm_journal::noted_server_looked(
                                &noted,
                                crate::journal::Op::Chown,
                                &sess.name,
                                &paths,
                                rec,
                                &|| {
                                    crate::perm_journal::look_server(
                                        &sess, &paths, journaled, &cancel,
                                    )
                                },
                                || crate::remote_ops::chown(&sess, &arg, rec, &paths, &cancel),
                            ),
                            "소유자 변경",
                            "chown",
                            crate::tr!(
                                "소유자 변경 완료 ({arg}, {n}개)",
                                "Changed owner ({arg}, {n} item(s))"
                            ),
                        ),
                        None => local_perm_end(
                            fail_glue::keep_failed(
                                &log,
                                crate::perm_journal::noted(
                                    &noted,
                                    crate::journal::Op::Chown,
                                    &paths,
                                    rec,
                                    || crate::perms::local_chown(&paths, &spec, &cancel),
                                )?,
                            ),
                            "소유자 변경",
                            "chown",
                        ),
                    },
                );
            }
            (
                PendingAction::MakeSymlink {
                    target,
                    dest_dir,
                    remote,
                },
                DialogResult::Submitted(raw),
            ) => {
                let name = raw.trim();
                if let Err(e) = crate::perms::validate_link_name(name) {
                    self.status = Some(e);
                    return;
                }
                let link_path = if remote.is_some() {
                    crate::clipboard::full_path(&dest_dir, std::ffi::OsStr::new(name), true)
                } else {
                    dest_dir.join(name)
                };
                let name_owned = name.to_string();
                self.spawn_perm(
                    crate::tr!("심볼릭 링크 생성 중: {name}…", "Creating symlink: {name}…"),
                    format!("ln -s {name}"),
                    move |cancel| match remote {
                        Some(sess) => server_link_end(
                            crate::remote_ops::symlink(&sess, &target, &link_path, &cancel),
                            &name_owned,
                        ),
                        None => {
                            crate::perms::local_symlink(&target, &link_path)?;
                            Ok(PermEnd::Done(crate::tr!(
                                "심볼릭 링크 생성 완료: {name_owned}",
                                "Created symlink: {name_owned}"
                            )))
                        }
                    },
                );
            }
            (PendingAction::Checksum { sha256, md5: _ }, DialogResult::Chosen(0)) => {
                self.copy_raw_text(
                    &sha256,
                    crate::i18n::t("SHA-256 복사됨", "SHA-256 copied").into(),
                );
            }
            (PendingAction::Checksum { sha256: _, md5 }, DialogResult::Chosen(1)) => {
                self.copy_raw_text(&md5, crate::i18n::t("MD5 복사됨", "MD5 copied").into());
            }
            (PendingAction::Checksum { .. }, _) => {}
            (PendingAction::KillProcess { pid, name }, DialogResult::Chosen(0)) => {
                self.run_kill(pid, &name)
            }
            (PendingAction::SudoEdit { path, session }, DialogResult::Chosen(0)) => {
                self.run_sudoedit(path, session)
            }
            (PendingAction::SudoEdit { .. }, _) => {}
            (PendingAction::SudoDelete { exe, targets }, DialogResult::Chosen(0)) => {
                self.run_sudo_delete(exe, targets)
            }
            (PendingAction::SudoDelete { .. }, _) => {}
            (PendingAction::CronDelete(change), DialogResult::Chosen(0)) => {
                self.run_cron_write(*change)
            }
            (PendingAction::CronDelete(_), _) => {}
            (PendingAction::EnvDelete(change), DialogResult::Chosen(0)) => {
                self.run_env_write(*change)
            }
            (PendingAction::EnvDelete(_), _) => {}
            (PendingAction::EnvSync(change), DialogResult::Chosen(0)) => {
                self.run_env_write(*change)
            }
            (PendingAction::EnvSync(_), _) => {}
            (PendingAction::EnvSwitch(job), DialogResult::Chosen(0)) => self.run_env_switch(*job),
            (PendingAction::EnvSwitch(_), _) => {}
            (PendingAction::EnvMove(change), DialogResult::Chosen(0)) => self.run_env_move(*change),
            (PendingAction::EnvMove(_), _) => {}
            (PendingAction::WikiDelete(target), DialogResult::Chosen(0)) => {
                self.run_wiki_delete(*target)
            }
            (PendingAction::WikiDelete(_), _) => {}
            (PendingAction::EnvGitignore { repo_top, rel }, DialogResult::Chosen(0)) => {
                self.run_env_gitignore(repo_top, rel)
            }
            (PendingAction::EnvGitignore { .. }, _) => {}
            (PendingAction::EnvPermissions { path, mode }, DialogResult::Chosen(0)) => {
                self.run_env_permissions(path, mode)
            }
            (PendingAction::EnvPermissions { .. }, _) => {}
            (PendingAction::RecipeAllow, DialogResult::Chosen(0)) => self.allow_recipes(),
            (PendingAction::RecipeAllow, _) => {}
            (PendingAction::RecipeStart, DialogResult::Chosen(0)) => self.run_recipe(),
            (PendingAction::RecipeStart, _) => {}
            (PendingAction::RecipeEnd, DialogResult::Chosen(0)) => self.end_recipe(),
            (PendingAction::RecipeEnd, _) => {}
            (PendingAction::RecipeConfirm(_), answer) => self.recipe_answered(match answer {
                DialogResult::Chosen(0) => Some(true),
                DialogResult::Chosen(_) => Some(false),
                _ => None,
            }),
            (PendingAction::RecipeSudo(_), answer) => {
                self.recipe_may_ask(answer == DialogResult::Chosen(0))
            }
            (PendingAction::FailLogClear(seen), DialogResult::Chosen(0)) => {
                self.clear_failures(seen)
            }
            (PendingAction::FailLogClear(_), _) => {}
            (PendingAction::FailLogRemove(entry), DialogResult::Chosen(0)) => {
                self.remove_failure(entry)
            }
            (PendingAction::FailLogRemove(_), _) => {}
            (PendingAction::JournalClear(seen), DialogResult::Chosen(0)) => {
                self.clear_journal(seen)
            }
            (PendingAction::JournalClear(_), _) => {}
            (PendingAction::JournalRemove(id), DialogResult::Chosen(0)) => self.remove_record(id),
            (PendingAction::JournalRemove(_), _) => {}
            (PendingAction::JournalUndo(ask), DialogResult::Chosen(0)) => self.undo_record(*ask),
            (PendingAction::JournalUndo(_), _) => {}
            (PendingAction::PluginStop(id), answer) => {
                self.answer_plugin_stop(id, answer == DialogResult::Chosen(0))
            }
            (PendingAction::PluginInstall(row), answer) => {
                self.answer_plugin_install(*row, answer == DialogResult::Chosen(0))
            }
            (PendingAction::PluginOverwrite(name), answer) => {
                self.answer_plugin_overwrite(name, answer == DialogResult::Chosen(0))
            }
            (PendingAction::PluginRemove(asked), answer) => {
                self.answer_plugin_removal(*asked, answer)
            }
            (PendingAction::PluginRemoveData(name), answer) => {
                self.answer_data_removal(name, answer == DialogResult::Chosen(0))
            }
            (PendingAction::PluginAct(pending), answer) => {
                self.answer_plugin_action(*pending, answer == DialogResult::Chosen(0))
            }
            (PendingAction::PluginRun { serial, dir, print }, answer) => {
                self.answer_plugin(serial, dir, print, answer == DialogResult::Chosen(0))
            }
            (PendingAction::GitTrust(yes), DialogResult::Chosen(0)) => {
                if let Some(pane) = self.git.as_mut() {
                    pane.trust(yes.0, yes.1);
                }
            }
            (PendingAction::GitTrust(_), _) => {}
            (PendingAction::GitEdit(path), DialogResult::Chosen(0)) => self.edit_or_sudoedit(path),
            (PendingAction::GitEdit(_), _) => {}
            (PendingAction::GitWrite(order), DialogResult::Chosen(0)) => {
                self.start_git_write(*order)
            }
            (PendingAction::GitPush(order, _), DialogResult::Chosen(0)) => {
                self.start_git_write(*order)
            }
            (PendingAction::GitRemote(mut order, names), DialogResult::Chosen(i))
                if i < names.len() =>
            {
                let remote = names.into_iter().nth(i);
                match (&mut order.push, &mut order.fetch) {
                    (Some(push), _) => push.remote = remote,
                    (_, Some(fetch)) => fetch.remote = remote,
                    _ => {}
                }
                self.start_git_write(*order);
            }
            (PendingAction::GitTalk, DialogResult::Chosen(i @ 0..=2)) => {
                use crate::git_do::Order;
                let fetch = crate::git_fetch::Fetch {
                    pull: i == 1,
                    ..Default::default()
                };
                self.start_git_write(match i {
                    2 => Order::push(Default::default()),
                    _ => Order::fetch(fetch),
                });
            }
            (PendingAction::GitRemote(..) | PendingAction::GitTalk, _) => {
                self.status = Some(crate::i18n::t("취소", "Cancelled").into());
            }
            (PendingAction::GitPush(order, _) | PendingAction::GitWrite(order), _)
                if order.fetch.is_some() =>
            {
                self.status =
                    Some(crate::i18n::t("취소: 받지 않음", "Cancelled: not fetched").into());
            }
            (PendingAction::GitPush(order, _), _) if order.clone.is_some() => {
                self.status =
                    Some(crate::i18n::t("취소: clone하지 않음", "Cancelled: not cloned").into());
            }
            (PendingAction::GitPush(..), _) => {
                self.status =
                    Some(crate::i18n::t("취소: push하지 않음", "Cancelled: not pushed").into());
            }
            (PendingAction::GitWrite(order), _) if order.merge.is_some() => {
                self.status = Some(
                    crate::i18n::t(
                        "취소: 받았지만 합치지 않음",
                        "Cancelled: fetched, but not merged",
                    )
                    .into(),
                );
            }
            (PendingAction::GitWrite(_), _) => {
                self.status =
                    Some(crate::i18n::t("취소: 바꾸지 않음", "Cancelled: not changed").into());
            }
            (PendingAction::GitCloneFrom { into }, DialogResult::Submitted(typed)) => {
                self.clone_from(typed, into);
            }
            (PendingAction::GitCloneTo { address, into }, DialogResult::Submitted(name)) => {
                self.clone_to(address, into, name);
            }
            (PendingAction::GitCloneFrom { .. } | PendingAction::GitCloneTo { .. }, _) => {}
            (PendingAction::GitBranch(top), DialogResult::Submitted(name)) => {
                self.make_git_branch(&top, name);
            }
            (PendingAction::GitBranch(_), _) => {}
            (PendingAction::GitStash(top, ask), DialogResult::Submitted(message)) => {
                if ask {
                    self.ask_git_stash_what(top, message);
                } else {
                    self.make_git_stash(&top, message, false);
                }
            }
            (PendingAction::GitStash(..), _) => {}
            (PendingAction::GitStashWhat(top, message), DialogResult::Chosen(n @ (0 | 1))) => {
                self.make_git_stash(&top, message, n == 1);
            }
            (PendingAction::GitStashWhat(..), _) => {}
            (PendingAction::GitStop, DialogResult::Chosen(0)) => self.stop_git_write(),
            (PendingAction::GitStop, _) => {}
            (PendingAction::ServiceOp { op, scope, unit }, DialogResult::Chosen(0)) => {
                self.run_services_op(op, scope, &unit)
            }
            (PendingAction::DockerOp { op, id, name }, DialogResult::Chosen(0)) => {
                self.run_docker_op(op, &id, &name)
            }
            (
                PendingAction::RemoteDelete {
                    panel,
                    session,
                    cwd,
                    names,
                },
                DialogResult::Chosen(0),
            ) => {
                let paths: Vec<PathBuf> = names.iter().map(|n| cwd.join(n)).collect();
                if let Some((_, msg)) = self.earlier_problem(&paths, Some(&session)) {
                    self.dialog = Some((
                        Self::remote_delete_dialog(&session.name, &names, &msg),
                        PendingAction::RemoteDeleteAfterProblem {
                            panel,
                            session,
                            cwd,
                            names,
                        },
                    ));
                } else {
                    self.run_remote_delete(panel, session, cwd, names);
                }
            }
            (PendingAction::DeletePermanent { targets, .. }, DialogResult::Chosen(0)) => {
                let paths: Vec<PathBuf> = targets.iter().map(|t| t.path.clone()).collect();
                let problem = self.earlier_problem(&paths, None);
                match problem {
                    // (the trash job that refused them needs no second word)
                    Some((asked, msg)) if !asked.iter().all(|j| self.purge_despite.contains(j)) => {
                        self.dialog = Some((
                            Self::ask_again_dialog(msg),
                            PendingAction::DeletePermanentAfterProblem { targets, asked },
                        ));
                    }
                    over => {
                        let asked = over.map(|(asked, _)| asked).unwrap_or_default();
                        self.run_permanent_delete(targets, &asked);
                    }
                }
            }
            (
                PendingAction::DeletePermanentAfterProblem { targets, asked },
                DialogResult::Chosen(1),
            ) => {
                self.run_permanent_delete(targets, &asked);
            }
            (
                PendingAction::RemoteDeleteAfterProblem {
                    panel,
                    session,
                    cwd,
                    names,
                },
                DialogResult::Chosen(0),
            ) => self.run_remote_delete(panel, session, cwd, names),
            (PendingAction::TrashPurge { panel, entries }, DialogResult::Chosen(0)) => {
                if self.busy() {
                    self.status =
                        Some(crate::i18n::t("작업 진행 중", "Operation in progress").into());
                    return;
                }
                let store = Arc::clone(&self.trash);
                self.task = Some(BgTask::spawn(BgKind::TrashPurge { panel }, move || {
                    BgResult::TrashPurge(purge_verified(&*store, &entries), store.list())
                }));
                self.status = Some(crate::i18n::t("영구 삭제 중…", "Deleting permanently…").into());
            }
            (
                PendingAction::DirApply {
                    left,
                    right,
                    batches,
                },
                DialogResult::Confirmed,
            ) => self.start_dircmp_copy(left, right, batches),
            (PendingAction::Transfer { kind, sources, .. }, DialogResult::Submitted(input)) => {
                self.start_job(kind, sources, &input);
            }
            (PendingAction::Quit { cd, ctx }, DialogResult::Confirmed) => {
                self.quit_unless_refused(cd, ctx);
            }
            // "end by force"
            (PendingAction::Quit { cd, ctx }, DialogResult::Chosen(0)) => {
                self.quit_block.force();
                self.quit_unless_refused(cd, ctx);
            }
            // not ended: what the question held back goes on
            (PendingAction::Quit { .. }, _) => {
                // (the wish to cancel all went with the answer)
                self.quit_block.forget_cancel_all();
                self.pump_queue();
            }
            (PendingAction::CancelAllQuit { cd, ctx }, DialogResult::Chosen(0)) => {
                self.cancel_all_and_quit(cd, ctx);
            }
            (PendingAction::CancelAllQuit { .. }, _) => self.pump_queue(),
            (PendingAction::EndShell, DialogResult::Chosen(0)) => self.end_shell(),
            (PendingAction::EndShell, _) => {}
            (PendingAction::Update(way), DialogResult::Confirmed | DialogResult::Chosen(0)) => {
                self.start_update(way);
            }
            (PendingAction::NewVersion(new), result) => self.answer_new_version(new, &result),
            (PendingAction::OfflineMode(_), result) => self.answer_offline_mode(&result),
            (PendingAction::Space(ask), result) => self.answer_space(ask, &result),
            (PendingAction::Packages(job), DialogResult::Chosen(0)) => self.confirm_packages(*job),
            (PendingAction::Packages(_), _) => {}
            (PendingAction::ExtractLarge, result) => {
                self.answer_job(if result == DialogResult::Chosen(1) {
                    ConflictAnswer::Overwrite
                } else {
                    ConflictAnswer::Cancel
                });
            }
            (PendingAction::FavoriteAdd { path, .. }, DialogResult::Submitted(label)) => {
                if self.add_favorite_path(&path, Some(&label)) {
                    // back to the list, on the new entry
                    let said = self.status.take();
                    let row = self
                        .favorites
                        .entries()
                        .iter()
                        .position(|e| e.path() == Some(path.as_path()))
                        .map_or(0, |i| i + 1);
                    self.open_favorites(row);
                    self.status = said;
                }
            }
            (
                PendingAction::FavoritePairAdd { left, right, row },
                DialogResult::Submitted(label),
            ) => {
                if self.add_favorite_pair_paths(&left, &right, Some(&label)) {
                    let said = self.status.take();
                    let row = self
                        .favorites
                        .entries()
                        .iter()
                        .position(|e| e.pair_paths() == Some((left.as_path(), right.as_path())))
                        .map_or(0, |i| i + 1);
                    self.open_favorites(row);
                    self.status = said;
                } else {
                    // already there (added meanwhile): back to the list
                    let said = self.status.take();
                    self.open_favorites(row);
                    self.status = said;
                }
            }
            (
                PendingAction::FavoriteAdd { row, .. }
                | PendingAction::FavoritePairAdd { row, .. }
                | PendingAction::FavoriteLabel { row, .. },
                DialogResult::Cancelled,
            ) => self.open_favorites(row),
            (PendingAction::FavoriteLabel { target, row }, DialogResult::Submitted(label)) => {
                let at = self.favorites.position_of(&target);
                match at {
                    Some(i) if self.favorites.set_label(i, Some(&label)) => {
                        self.open_favorites(i + 1);
                        self.save_favorites();
                    }
                    Some(_) => {}
                    None => {
                        self.open_favorites(row.min(self.favorites.len()));
                        self.status = Some(
                            crate::i18n::t(
                                "이름을 붙일 즐겨찾기가 없어져 저장하지 않음",
                                "Label not saved: that favorite is gone",
                            )
                            .into(),
                        );
                    }
                }
            }
            (PendingAction::AliasDelete { name }, DialogResult::Chosen(0)) => {
                self.delete_alias(&name);
            }
            (PendingAction::AliasDelete { .. }, _) => {}
            (
                PendingAction::ServerDelete {
                    panel,
                    name,
                    file,
                    seen,
                },
                result,
            ) => {
                let delete = result == DialogResult::Chosen(0);
                self.answer_server_delete(panel, name, file, seen, delete);
            }
            (PendingAction::Conflict, result) => {
                let answer = match result {
                    DialogResult::Chosen(0) => ConflictAnswer::Skip,
                    DialogResult::Chosen(1) => ConflictAnswer::SkipAll,
                    DialogResult::Chosen(3) => ConflictAnswer::Overwrite,
                    DialogResult::Chosen(4) => ConflictAnswer::OverwriteAll,
                    _ => ConflictAnswer::Cancel,
                };
                self.answer_job(answer);
            }
            _ => {}
        }
    }
}
