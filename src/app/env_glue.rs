//! The `.env` tool window in the app (`HDIR-439`): opening it for the active
//! local folder, routing keys/leader commands/form input, confirming deletes,
//! copying safely without ever leaking values into status or failure logs, and
//! polling background reads/writes.

use super::*;
use crate::env_profile::{Ask as SwitchAsk, Job as SwitchJob};
use crate::env_run::{EnvRunner, LocalEnvRunner};
use crate::env_view::{
    self, AuxDone, Change, DeleteAsk, Done, FormEvent, GitignoreAsk, Outcome, PermsAsk, SyncAsk,
    Verb,
};
use crate::git_run::Reader;
use crate::i18n::t;
use crate::toolwin::Kind;

fn form_too_large() -> String {
    t(
        "화면이 작아 입력 창을 보일 수 없음",
        "The screen is too small for the input box",
    )
    .into()
}

impl App {
    pub(super) fn close_env(&mut self) {
        if let Some(rx) = self.env.take().and_then(|mut p| p.take_write()) {
            self.env_orphans.push(rx);
        }
        self.env_form = None;
    }

    /// A `.env` write whose end the app has not been told yet, open or closed.
    pub(super) fn env_writing(&self) -> bool {
        self.env.as_ref().is_some_and(EnvPane::busy) || !self.env_orphans.is_empty()
    }

    /// The folder was said to have no such file: read it again, for the next
    /// press. One may have come by another program, and a folder on a network
    /// is not watched.
    pub(super) fn look_for_env_file(&mut self) {
        let panel = self.active_panel();
        if panel.env_file == Some(false) && panel.loading.is_none() {
            self.reload_panel_quiet(self.active);
        }
    }

    /// Open the `.env` window beside the files for the active local folder,
    /// focus it, or close it.
    pub(super) fn toggle_env(&mut self) {
        if self.tool_toggles(Kind::Env) {
            return;
        }
        if let Some(why) = self.why_not(Context::Panel, Action::Env) {
            self.status = Some(why);
            self.look_for_env_file();
            return;
        }
        let dir = self.active_panel().cwd.clone();
        let runner: Arc<dyn EnvRunner> = self
            .env_local
            .clone()
            .unwrap_or_else(|| Arc::new(LocalEnvRunner));
        let git_reader = Arc::clone(
            self.git_reader
                .get_or_insert_with(|| Arc::new(Reader::system())),
        );
        let config_dir = self.config_dir.clone();
        self.status = None;
        self.close_tools();
        self.env = Some(EnvPane::open_with_git(dir, runner, git_reader, config_dir));
        self.tool_opened(Kind::Env);
    }

    pub(super) fn handle_env_key(&mut self, key: KeyEvent) {
        let typing = self.env.as_ref().is_some_and(EnvPane::typing);
        if !typing
            && self.settings.keymap.lookup(Context::Panel, &key).is_none()
            && self.open_leader(&key, Context::Env)
        {
            return;
        }
        // turns the line on or off in the file, and asks nothing
        if !typing && matches!(key.code, KeyCode::Char('t' | ' ')) && self.pasted_key_refused() {
            return;
        }
        let Some(pane) = self.env.as_mut() else {
            return;
        };
        let out = pane.key(key, &self.settings.keymap);
        self.env_outcome(out);
    }

    /// An entry of the `.env` pane's leader menu: an action, an F key or a
    /// letter.
    pub(super) fn env_command(&mut self, cmd: crate::leader::Cmd) {
        use crate::leader::Cmd;
        if matches!(cmd, Cmd::Key(2) | Cmd::Letter('t')) && self.pasted_key_refused() {
            return;
        }
        let Some(pane) = self.env.as_mut() else {
            return;
        };
        let out = match cmd {
            Cmd::Action(a) => pane.act(a),
            Cmd::Key(n) => pane.key(
                KeyEvent::new(KeyCode::F(n), KeyModifiers::NONE),
                &self.settings.keymap,
            ),
            Cmd::Letter(c) => pane.key(
                KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE),
                &self.settings.keymap,
            ),
            _ => return,
        };
        self.env_outcome(out);
    }

    fn env_outcome(&mut self, out: Outcome) {
        match out {
            Outcome::None => {}
            Outcome::Close => self.tool_closes(Kind::Env),
            Outcome::Notice(msg) => self.status = Some(crate::compare_view::sanitize(&msg)),
            Outcome::OpenForm(form) => {
                if env_view::form_fits(self.term_width, self.term_height) {
                    self.status = None;
                    self.env_form = Some(form);
                } else {
                    self.status = Some(form_too_large());
                }
            }
            Outcome::AskDelete(ask) => self.ask_env_delete(ask),
            Outcome::AskSync(ask) => self.ask_env_sync(ask),
            Outcome::AskGitignore(ask) => self.ask_env_gitignore(ask),
            Outcome::AskPermissions(ask) => self.ask_env_permissions(ask),
            Outcome::Switch => self.look_env_switch(),
            // Never place the copied secret value in the status line.
            Outcome::Copy(text) => {
                self.copy_raw_text(&text, t("복사함", "Copied").into());
            }
        }
    }

    /// Why the key `c` does nothing in the `.env` window now.
    pub(super) fn env_why_not(&self, c: char) -> Option<String> {
        let pane = self.env.as_ref()?;
        // (also a write of a window that has been closed since)
        pane.why_not(c)
            .or_else(|| (c == 'u' && self.env_writing()).then(|| env_view::busy().into()))
    }

    /// `u`: read the files anew on a worker; the question comes after.
    fn look_env_switch(&mut self) {
        if self.env_writing() {
            self.status = Some(env_view::busy().into());
        } else if let Some(pane) = self.env.as_mut() {
            pane.ask_switch();
            self.status = Some(t("확인 중…", "Checking…").into());
        }
    }

    /// The question of `u`, which only `y` answers with yes.
    fn ask_env_switch(&mut self, ask: SwitchAsk) {
        // the answer comes by itself: not over what the user has opened since
        let free = self.leader.is_none()
            && !self.quit_block.is_open()
            && self.leader_view() == Some(Context::Env)
            && !self.env_writing();
        if !free {
            self.status = Some(
                t(
                    "다른 창이 열려 있어 묻지 않음: 다시 u",
                    "Something else is open: press u again",
                )
                .into(),
            );
            return;
        }
        let mut dialog = Dialog::choice_with_default(
            t("프로필 전환", "Switch profile"),
            ask.message,
            vec![
                t("전환(y)", "Switch(y)").into(),
                t("취소(n)", "Cancel(n)").into(),
            ],
            1,
        )
        .only_y()
        .guarded(dialog::SETTLE_MS)
        .reflow();
        dialog.note_key(self.mono_ms());
        self.status = None;
        self.dialog = Some((dialog, PendingAction::EnvSwitch(Box::new(ask.job))));
    }

    /// `y` on it.
    pub(super) fn run_env_switch(&mut self, job: SwitchJob) {
        if let Some(pane) = self.env.as_mut()
            && pane.dir == job.dir
            && pane.start_switch(job)
        {
            self.status = Some(env_view::busy().into());
        } else {
            self.status = Some(t("바꾸지 않음: 다시 u", "Not switched: press u again").into());
        }
    }

    /// Red delete confirmation where bare Enter cancels.
    fn ask_env_delete(&mut self, ask: DeleteAsk) {
        let dialog = Dialog::danger_choice(
            t(".env 항목 삭제", "Delete .env entry"),
            ask.message,
            t("삭제", "Delete"),
            t("취소", "Cancel"),
        )
        .reflow();
        self.status = None;
        self.dialog = Some((dialog, PendingAction::EnvDelete(Box::new(ask.change))));
    }

    /// Sync confirmation (`S`) where Cancel is default (bare Enter cancels).
    fn ask_env_sync(&mut self, ask: SyncAsk) {
        let dialog = Dialog::choice_with_default(
            &ask.title,
            ask.message,
            vec![ask.confirm_label, t("취소", "Cancel").into()],
            1,
        )
        .reflow();
        self.status = None;
        self.dialog = Some((dialog, PendingAction::EnvSync(Box::new(ask.change))));
    }

    /// `.gitignore` confirmation (`I`) where Cancel is default.
    fn ask_env_gitignore(&mut self, ask: GitignoreAsk) {
        let dialog = Dialog::choice_with_default(
            t(".gitignore에 추가", "Add to .gitignore"),
            ask.message,
            vec![t("추가", "Add").into(), t("취소", "Cancel").into()],
            1,
        )
        .reflow();
        self.status = None;
        self.dialog = Some((
            dialog,
            PendingAction::EnvGitignore {
                repo_top: ask.repo_top,
                rel: ask.rel,
            },
        ));
    }

    /// Permission tightening confirmation (`P`) where Cancel is default.
    fn ask_env_permissions(&mut self, ask: PermsAsk) {
        let dialog = Dialog::choice_with_default(
            t(".env 권한 변경", "Tighten .env permissions"),
            ask.message,
            vec![
                {
                    let now = ask.mode & 0o600;
                    crate::tr!("{now:04o}(으)로 변경", "Set {now:04o}")
                },
                t("취소", "Cancel").into(),
            ],
            1,
        )
        .reflow();
        self.status = None;
        let pending = PendingAction::EnvPermissions {
            path: ask.path,
            mode: ask.mode,
        };
        self.dialog = Some((dialog, pending));
    }

    /// Start a background write on the open `.env` pane.
    pub(super) fn run_env_write(&mut self, change: Change) {
        if let Some(pane) = self.env.as_mut()
            && !pane.start_write(change)
        {
            self.status = Some(env_view::busy().into());
        }
    }

    pub(super) fn run_env_gitignore(&mut self, repo_top: PathBuf, rel: PathBuf) {
        if let Some(pane) = self.env.as_mut()
            && !pane.start_gitignore(repo_top, rel)
        {
            self.status = Some(env_view::busy().into());
        }
    }

    pub(super) fn run_env_permissions(&mut self, path: PathBuf, mode: u32) {
        if let Some(pane) = self.env.as_mut()
            && !pane.start_permissions(path, mode)
        {
            self.status = Some(env_view::busy().into());
        }
    }

    /// `false`: the form is not open.
    pub(super) fn paste_into_env_form(&mut self, text: &str) -> bool {
        let fits = env_view::form_fits(self.term_width, self.term_height);
        let Some(form) = self.env_form.as_mut() else {
            return false;
        };
        match fits {
            true => form.paste(text),
            false => self.status = Some(form_too_large()),
        }
        true
    }

    pub(super) fn handle_env_form_key(&mut self, key: KeyEvent) {
        // an Enter that was pasted does not save, from either field
        if self.key_is_pasted() && key.code == KeyCode::Enter {
            return;
        }
        // the screen has become too small to show it: only the way out works
        let fits = env_view::form_fits(self.term_width, self.term_height);
        if !fits && key.code != KeyCode::Esc && self.env_form.is_some() {
            self.status = Some(form_too_large());
            return;
        }
        let Some(form) = self.env_form.as_mut() else {
            return;
        };
        match form.key(key) {
            FormEvent::Stay => {}
            FormEvent::Cancel => self.env_form = None,
            FormEvent::Submit {
                item_idx,
                key: env_key,
                value,
            } => {
                let Some(pane) = self.env.as_mut() else {
                    self.env_form = None;
                    return;
                };
                match pane.build_form_change(item_idx, &env_key, &value) {
                    Err(why) => form.error = Some(why),
                    Ok(None) => {
                        self.env_form = None;
                        self.status = Some(t("바뀐 것이 없음", "Nothing changed").into());
                    }
                    Ok(Some(change)) => {
                        if pane.start_write(change) {
                            form.saving = true;
                            form.error = None;
                        } else {
                            form.error = Some(env_view::busy().into());
                        }
                    }
                }
            }
        }
    }

    /// Poll background `.env` reads/writes (both open pane and orphaned writes).
    pub(super) fn tick_env(&mut self) -> bool {
        let orphaned = self.tick_env_orphans();
        let Some(pane) = self.env.as_mut() else {
            return orphaned;
        };
        let (mut changed, done) = pane.tick();
        let aux = pane.take_aux();
        let replaced = pane.take_replaced();
        let switch = pane.take_switch();
        changed |= orphaned;
        if let Some(done) = done {
            changed = true;
            self.env_done(done);
        }
        if let Some(aux) = aux {
            changed = true;
            self.env_aux_done(aux);
        }
        if replaced {
            self.drop_env_questions();
        }
        match switch {
            Some(Ok(ask)) => self.ask_env_switch(ask),
            Some(Err(why)) => self.status = Some(crate::compare_view::sanitize(&why)),
            None => {}
        }
        changed
    }

    fn env_aux_done(&mut self, aux: AuxDone) {
        match aux.status {
            Ok(msg) => {
                self.status = Some(crate::compare_view::sanitize(&msg));
                if aux.reload_panels {
                    self.reload_both();
                }
            }
            Err(why) => {
                let msg = crate::compare_view::sanitize(&why);
                let what = self
                    .env
                    .as_ref()
                    .map(EnvPane::current_file_name)
                    .unwrap_or_else(|| ".env".into());
                self.tell_item_failure(
                    t(".env 작업 실패", ".env action failed"),
                    &crate::compare_view::sanitize(&what),
                    &msg,
                );
                self.status = Some(msg);
            }
        }
    }

    /// The form and pending questions are about what was on disk before reload.
    fn drop_env_questions(&mut self) {
        let form = self.env_form.take().is_some();
        let asks = matches!(
            self.dialog,
            Some((
                _,
                PendingAction::EnvDelete(_)
                    | PendingAction::EnvSync(_)
                    | PendingAction::EnvSwitch(_)
                    | PendingAction::EnvGitignore { .. }
                    | PendingAction::EnvPermissions { .. }
            ))
        );
        if asks {
            self.dialog = None;
        }
        if form || asks {
            self.status = Some(
                t(
                    "파일이 바뀌어 입력 창을 닫음",
                    "The file has changed: the box was closed",
                )
                .into(),
            );
        }
    }

    fn tick_env_orphans(&mut self) -> bool {
        let mut ended = Vec::new();
        self.env_orphans.retain(|write| match write.poll() {
            Some(done) => {
                ended.push(done);
                false
            }
            None => true,
        });
        let changed = !ended.is_empty();
        for done in ended {
            self.tell_env(&done);
            if done.verb == Verb::Switch && matches!(&done.result, Ok(w) if w.created) {
                self.reload_both();
            }
            if done.verb == Verb::Move
                && done.result.is_ok()
                && let Some(view) = self.env_compare.as_mut()
            {
                view.written(&done.path, &done.key);
            }
            if let Some(pane) = self.env.as_mut()
                && done.path.parent() == Some(pane.dir.as_path())
            {
                pane.start_load(Some(pane.current_file_name()));
            }
        }
        changed
    }

    fn env_done(&mut self, done: Done) {
        let created = matches!(&done.result, Ok(w) if w.created);
        if self.env_form.as_ref().is_some_and(|f| f.saving) {
            match &done.result {
                Ok(_) => {
                    self.env_form = None;
                    self.status = Some(done.verb.done(&done.key));
                }
                Err(why) => {
                    let msg = crate::compare_view::sanitize(&why.message());
                    if let Some(form) = self.env_form.as_mut() {
                        form.saving = false;
                        form.error = Some(msg.clone());
                    }
                    self.status = Some(msg);
                }
            }
        } else {
            self.tell_env(&done);
        }
        if created {
            self.reload_both();
        }
    }

    /// Update status and failure log using ONLY the key name and error reason (never values).
    fn tell_env(&mut self, done: &Done) {
        // a window that shows another folder (or none) would not say which file
        let here = self
            .env
            .as_ref()
            .is_some_and(|p| done.path.parent() == Some(p.dir.as_path()));
        // (a comparison has two files: which one is always said)
        let moved = done.verb == Verb::Move;
        let what = if here && !moved {
            done.key.clone()
        } else {
            format!("{} ({})", done.key, done.path.display())
        };
        match &done.result {
            Ok(_) if moved => {
                let file = crate::dialog::middle(&crate::ui::tilde_path(&done.path), 40);
                self.status = Some(done.verb.done(&format!("{} → {file}", done.key)));
            }
            Ok(_) => {
                let note = done.switched.as_ref().map(env_view::SwitchNote::told);
                self.status = Some(done.verb.done(&what) + &note.unwrap_or_default());
            }
            Err(why) => {
                let msg = crate::compare_view::sanitize(&why.message());
                self.tell_item_failure(
                    t(".env 저장 실패", ".env save failed"),
                    &crate::compare_view::sanitize(&what),
                    &msg,
                );
                self.status = Some(msg);
            }
        }
    }
}
