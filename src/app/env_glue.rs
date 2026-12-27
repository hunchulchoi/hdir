//! The `.env` tool window in the app (`HDIR-439`): opening it for the active
//! local folder, routing keys/leader commands/form input, confirming deletes,
//! copying safely without ever leaking values into status or failure logs, and
//! polling background reads/writes.

use super::*;
use crate::env_run::{EnvRunner, LocalEnvRunner};
use crate::env_view::{self, Change, DeleteAsk, Done, FormEvent, Outcome};
use crate::i18n::t;
use crate::toolwin::Kind;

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

    /// Open the `.env` window beside the files for the active local folder,
    /// focus it, or close it.
    pub(super) fn toggle_env(&mut self) {
        if self.tool_toggles(Kind::Env) {
            return;
        }
        if let Some(why) = self.why_not(Context::Panel, Action::Env) {
            self.status = Some(why);
            return;
        }
        let dir = self.active_panel().cwd.clone();
        let runner: Arc<dyn EnvRunner> = self
            .env_local
            .clone()
            .unwrap_or_else(|| Arc::new(LocalEnvRunner));
        self.status = None;
        self.close_tools();
        self.env = Some(EnvPane::open(dir, runner));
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
        let Some(pane) = self.env.as_mut() else {
            return;
        };
        let out = pane.key(key, &self.settings.keymap);
        self.env_outcome(out);
    }

    /// An entry of the `.env` pane's leader menu: an action or an F key.
    pub(super) fn env_command(&mut self, cmd: crate::leader::Cmd) {
        use crate::leader::Cmd;
        let Some(pane) = self.env.as_mut() else {
            return;
        };
        let out = match cmd {
            Cmd::Action(a) => pane.act(a),
            Cmd::Key(n) => pane.key(
                KeyEvent::new(KeyCode::F(n), KeyModifiers::NONE),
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
                self.status = None;
                self.env_form = Some(form);
            }
            Outcome::AskDelete(ask) => self.ask_env_delete(ask),
            // Never place the copied secret value in the status line.
            Outcome::Copy(text) => {
                self.copy_raw_text(&text, t("복사함", "Copied").into());
            }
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

    /// Start a background write on the open `.env` pane.
    pub(super) fn run_env_write(&mut self, change: Change) {
        if let Some(pane) = self.env.as_mut()
            && !pane.start_write(change)
        {
            self.status = Some(env_view::busy().into());
        }
    }

    pub(super) fn handle_env_form_key(&mut self, key: KeyEvent) {
        // Ignore a pasted Enter on the last field so a paste burst never saves by accident.
        if self.burst
            && key.code == KeyCode::Enter
            && self.env_form.as_ref().is_some_and(EnvForm::on_last_field)
        {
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
                    Ok(change) => {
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
        changed |= orphaned;
        if let Some(done) = done {
            changed = true;
            self.env_done(done);
        }
        changed
    }

    fn tick_env_orphans(&mut self) -> bool {
        let mut ended = Vec::new();
        self.env_orphans.retain(|rx| match rx.try_recv() {
            Ok(done) => {
                ended.push(done);
                false
            }
            Err(TryRecvError::Empty) => true,
            Err(TryRecvError::Disconnected) => false,
        });
        let changed = !ended.is_empty();
        for done in ended {
            self.tell_env(&done);
            if let Some(pane) = self.env.as_mut() {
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
        match &done.result {
            Ok(_) => self.status = Some(done.verb.done(&done.key)),
            Err(why) => {
                let msg = crate::compare_view::sanitize(&why.message());
                self.tell_item_failure(
                    t(".env 저장 실패", ".env save failed"),
                    &crate::compare_view::sanitize(&done.key),
                    &msg,
                );
                self.status = Some(msg);
            }
        }
    }
}
