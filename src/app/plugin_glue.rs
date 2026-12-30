//! The window of the plugins in the app: opening it, its keys, the question
//! before a plugin runs and the failure log. The window is `plugin_view`, the
//! rest `plugin`.

use super::*;
use crate::fail_box::Failure;
use crate::i18n::{Lang, t};
use crate::plugin::catalog::Trigger;
use crate::plugin::run::{Env, Runner, System};
use crate::plugin_view::{Outcome, PluginPane, Question};
use crate::toolwin::Kind;

impl App {
    /// The window beside the files, the keys to it, or close it.
    pub(super) fn toggle_plugins(&mut self) {
        let show = self.plugin_acts.show.take();
        if let Some(dir) = show.clone()
            && self.plugin.is_some()
        {
            // (`why_not` lets the key of an open window through: it only
            // closes it)
            if let Some(why) = self.why_no_plugins() {
                self.status = Some(why);
                return;
            }
            // to the one asked for, the window that is there
            if !self.tool_has_the_keys() {
                self.tool_toggles(Kind::Plugin);
            }
            if let Some(pane) = self.plugin.as_mut() {
                pane.show(dir);
            }
            return;
        }
        if self.tool_toggles(Kind::Plugin) {
            return;
        }
        if let Some(why) = self.why_not(Context::Panel, Action::Plugins) {
            self.status = Some(why);
            return;
        }
        let runner: Arc<dyn Runner> = self
            .plugin_runner
            .clone()
            .unwrap_or_else(|| Arc::new(System));
        self.plugin_serial += 1;
        self.status = None;
        self.close_tools();
        let pane = PluginPane::open(
            self.plugin_serial,
            self.config_dir.clone(),
            runner,
            &self.list_readers,
            self.plugin_registry_source(),
        );
        self.plugin = Some(pane);
        self.tool_opened(Kind::Plugin);
        self.tell_plugin_where();
        self.look_at_registry(Trigger::Open);
        // (before a plugin can be opened in it)
        self.tell_plugin_registry();
        if let (Some(dir), Some(pane)) = (show, self.plugin.as_mut()) {
            pane.show(dir);
        }
    }

    /// A plugin is told the folder on screen, so there has to be one.
    pub(super) fn why_no_plugins(&self) -> Option<String> {
        let panel = self.active_panel();
        let why = if self.trash_views[self.active].is_some() {
            t(
                "휴지통에서는 플러그인을 열 수 없음",
                "Cannot open plugins in the trash",
            )
        } else if panel.is_list() {
            t(
                "찾은 목록에서는 플러그인을 열 수 없음",
                "Cannot open plugins on search results",
            )
        } else if matches!(panel.location, Location::Archive { .. }) {
            t(
                "압축 파일 안에서는 플러그인을 열 수 없음",
                "Cannot open plugins inside an archive",
            )
        } else if panel.location.is_remote() {
            t(
                "서버 패널에서는 플러그인을 열 수 없음",
                "Cannot open plugins on a server panel",
            )
        } else {
            return None;
        };
        Some(why.into())
    }

    /// Where the files are, for the next run. While they are somewhere a
    /// plugin cannot be told of, it keeps the folder it had.
    fn tell_plugin_where(&mut self) {
        if self.plugin.is_none() || self.why_no_plugins().is_some() {
            return;
        }
        let panel = self.active_panel();
        let env = Env {
            dir: panel.cwd.clone(),
            file: panel
                .current()
                .filter(|e| e.kind != crate::panel::EntryKind::Parent)
                .map(|e| panel.cwd.join(&e.os_name)),
            offline: self.settings.offline,
            lang: match crate::i18n::lang() {
                Lang::Ko => "ko",
                Lang::En => "en",
            },
        };
        if let Some(pane) = self.plugin.as_mut() {
            pane.set_env(env);
        }
    }

    pub(super) fn handle_plugin_key(&mut self, key: KeyEvent) {
        if self.plugin_key_still_down(key.code) {
            return;
        }
        if self.leader_view() == Some(Context::Plugin)
            && self.settings.keymap.lookup(Context::Panel, &key).is_none()
            && self.open_leader(&key, Context::Plugin)
        {
            return;
        }
        self.tell_plugin_where();
        let Some(pane) = self.plugin.as_mut() else {
            return;
        };
        let out = pane.key(key, &self.settings.keymap);
        self.plugin_outcome(out, key.code);
    }

    /// An entry of the window's leader menu.
    pub(super) fn plugin_command(&mut self, cmd: crate::leader::Cmd) {
        self.tell_plugin_where();
        let Some(pane) = self.plugin.as_mut() else {
            return;
        };
        let out = pane.command(cmd);
        self.plugin_outcome(out, KeyCode::Null);
    }

    /// `code` chose an entry of the menu. Its repeats are not a key of the
    /// plugin in the list, the place or beside the action it brought.
    pub(super) fn hold_plugin_key(&mut self, code: KeyCode) {
        let choosing = self.plugin.as_ref().is_some_and(PluginPane::choosing);
        if choosing || self.plugin_acts.key.is_some() {
            self.plugin_acts.key = Some(HeldAnswer {
                code,
                last: (self.mono)(),
                repeating: false,
            });
        }
    }

    /// `code`: the key that brought it about.
    fn plugin_outcome(&mut self, out: Outcome, code: KeyCode) {
        match out {
            Outcome::None => {}
            Outcome::Close => self.tool_closes(Kind::Plugin),
            Outcome::Stop => self.ask_plugin_stop(),
            Outcome::Notice(said) => self.status = Some(said),
            Outcome::Act(dir, order) => {
                self.plugin_acts.key = Some(HeldAnswer {
                    code,
                    last: (self.mono)(),
                    repeating: false,
                });
                self.start_plugin_action(dir, *order)
            }
            Outcome::Copy(text) => {
                let shown = crate::search_view::escaped(&text);
                let done = crate::tr!("복사함: {shown}", "Copied: {shown}");
                self.copy_raw_text(&text, done);
            }
            Outcome::WentIn => {
                self.plugin_acts.key = Some(HeldAnswer {
                    code,
                    last: (self.mono)(),
                    repeating: false,
                });
            }
            Outcome::GoTo(path) => self.go_to_plugin_path(path),
            Outcome::Lookup => self.look_at_registry(Trigger::Press),
            Outcome::Install(row) => self.ask_plugin_install(*row),
            Outcome::Update(name) => self.update_plugin(name),
            Outcome::Remove(name) => self.plan_plugin_removal(name),
        }
    }

    /// A worker of the plugins is awaited.
    #[cfg(test)]
    pub(super) fn plugin_busy(&self) -> bool {
        self.plugin.as_ref().is_some_and(PluginPane::busy) || self.plugin_acts.busy()
    }

    pub(super) fn plugin_takes_keys(&self) -> bool {
        self.tool_window() == Some(Kind::Plugin)
    }

    /// A question that opens by itself waits until the window has the keys
    /// and nothing is over it.
    pub(super) fn plugin_may_ask(&self) -> bool {
        self.plugin_takes_keys()
            && self.tool_has_the_keys()
            && self.calm()
            && !self.quit_asking()
            && self.leader.is_none()
            && self.tool_lead.is_none()
            && self.hangul_notice.is_none()
            && self.fail_box.is_empty()
    }

    /// Cancel is where a bare Enter goes, and what was typed ahead does not
    /// answer. Not red: a red question cuts long lines, and a command must be
    /// read whole before it is allowed (`shows_whole`).
    fn ask_plugin(&mut self, serial: u64, question: Question) {
        let folder = crate::search_view::escaped(&question.dir.to_string_lossy());
        let mut message = vec![
            crate::tr!("플러그인: {}", "Plugin: {}", question.title),
            t(
                "이 명령들은 내 권한으로 실행되며 hdir는 가두지 않습니다. 파일이 바뀌면 다시 묻습니다.",
                "These commands run with your rights, hdir does not confine them. It asks again when the files change.",
            )
            .into(),
            folder,
        ];
        message.extend(question.commands.iter().map(|c| format!("  {c}")));
        // from the folder on, not a space is lost
        let exact = (2..message.len()).collect();
        let options = [t("실행", "Run"), t("취소", "Cancel")];
        let mut dialog = Dialog::choice_with_default(
            t("플러그인 실행", "Run a plugin"),
            message,
            options.map(String::from).to_vec(),
            1,
        )
        .cut_lines(vec![0])
        .exact_lines(exact)
        // no letter of a button presses it
        .yes_by_y()
        .guarded(dialog::ALIAS_SETTLE_MS);
        dialog.note_key(self.mono_ms());
        self.status = None;
        let action = PendingAction::PluginRun {
            serial,
            dir: question.dir,
            print: question.print,
        };
        self.dialog = Some((dialog, action));
        self.guard_new_question(KeyCode::Enter);
        self.palette_guard_until = Some(Instant::now() + self.palette_settle);
    }

    pub(super) fn answer_plugin(&mut self, serial: u64, dir: PathBuf, print: String, yes: bool) {
        self.tell_plugin_where();
        if let Some(pane) = self.plugin.as_mut().filter(|p| p.serial == serial) {
            pane.answer(&dir, print, yes);
        }
    }

    pub(super) fn tick_plugins(&mut self) -> bool {
        let acted = self.tick_plugin_actions();
        if self.plugin.is_none() {
            return acted;
        }
        self.tell_plugin_where();
        let asked = self.dialog.is_some() || self.plugin_acts.form.is_some();
        let may_refresh = !asked && !self.rests() && !self.plugin_acts.acting();
        let now = (self.mono)();
        let running = self.plugin_acts.running_title();
        let Some(pane) = self.plugin.as_mut() else {
            return false;
        };
        pane.set_running(running);
        let tick = pane.tick(now, may_refresh);
        if let Some(titles) = tick.titles {
            self.plugin_acts.learn(titles);
        }
        if let Some(said) = tick.notice {
            self.status = Some(said);
        }
        if let Some((title, why)) = tick.failure {
            self.record_failure(&Failure::new(
                t("플러그인 목록 실패", "A plugin's list failed"),
                title,
                vec![why],
            ));
        }
        let mut changed = acted | tick.changed;
        if self.plugin.as_ref().is_some_and(PluginPane::has_question)
            && self.plugin_may_ask()
            && let Some(pane) = self.plugin.as_mut()
        {
            let serial = pane.serial;
            if let Some(question) = pane.take_question() {
                self.ask_plugin(serial, question);
                changed = true;
            }
        }
        changed
    }
}
