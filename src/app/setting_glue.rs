//! The settings window in the app (HDIR-492): its keys, the lists and boxes a
//! value is picked in, and what follows once it is saved. The window is
//! `setting_view`, the settings `setting_table`.

use super::*;
use crate::i18n::t;
use crate::setting_table::{self as table, Kind as Takes, Origin, Row, V};
use crate::setting_text::Key;
use crate::setting_view::{self, Change, Outcome, SettingsPane};
use crate::toolwin::Kind;
use toml::Value;

impl App {
    /// The window over the panels, or close it.
    pub(crate) fn toggle_settings(&mut self) {
        if self.tool_toggles(Kind::Settings) {
            return;
        }
        self.status = None;
        self.close_tools();
        let threads = Arc::clone(&self.setting_threads);
        self.setting_win = Some(SettingsPane::new(self.config_dir.clone(), threads));
        self.tool_opened(Kind::Settings);
        self.read_setting_win();
    }

    /// Read the file again; nothing when the window is not open.
    pub(super) fn read_setting_win(&mut self) {
        self.work_on_settings(None);
    }

    /// `false`: another worker is at it.
    fn work_on_settings(&mut self, change: Option<Change>) -> bool {
        let now = (self.mono)();
        let themes = self.settings.user_themes.iter();
        let themes = themes.map(|t| t.name.clone()).collect();
        let writes = change.is_some();
        let Some(pane) = self.setting_win.as_mut() else {
            return false;
        };
        let Some(work) = pane.work(change, themes, now) else {
            return false;
        };
        if writes {
            // (quitting waits for it)
            self.write_answer(work);
        } else {
            // without a thread the window says that reading stopped
            let name = "hdir-settings".to_string();
            drop(std::thread::Builder::new().name(name).spawn(work));
        }
        true
    }

    pub(super) fn handle_setting_key(&mut self, key: KeyEvent) {
        let Some(pane) = self.setting_win.as_mut() else {
            return;
        };
        match pane.key(key, &self.settings.keymap) {
            Outcome::None => {}
            Outcome::Close => self.tool_closes(Kind::Settings),
            Outcome::Reload => {
                self.status = None;
                self.read_setting_win();
            }
            Outcome::Edit => {
                // (an editor waits until no window is over the panels)
                self.close_tool(Kind::Settings);
                self.panel_action(Action::EditConfig);
            }
            Outcome::Change(row) => self.change_setting(row),
            Outcome::Flip(row) => self.flip_setting(row),
        }
    }

    /// Why no setting can be changed now.
    fn no_setting_change(&self) -> Option<String> {
        let pane = self.setting_win.as_ref()?;
        if let Some(why) = pane.problem() {
            return Some(why.to_string());
        }
        if self.settings.unread || self.start_settings_unread() {
            let why = t(
                "설정 파일을 읽지 못한 채 켜져 있어 저장하지 않음. 먼저 F9 메뉴의 설정 다시 읽기",
                "hdir runs without having read the config file: nothing is saved. First reload the config (F9 menu)",
            );
            return Some(why.into());
        }
        // (the offline mode and a theme are saved past the window, as is what a closed one
        // still saves: until then this one does not show what was picked)
        let past =
            self.offline_mode_saving() || !self.setting_left.is_empty() || self.theme_saving();
        (pane.loading() || pane.stale() || pane.report().is_none() || past)
            .then(|| t("설정 파일을 읽거나 쓰는 중", "The config file is in use").into())
    }

    /// The theme menu is writing the file.
    fn theme_saving(&self) -> bool {
        (self.task.as_ref()).is_some_and(|t| t.kind.saves_a_theme())
    }

    /// Enter on `row`: the list or the box to pick a value in.
    fn change_setting(&mut self, row: &'static Row) {
        self.status = None;
        if row.kind == Takes::Shown {
            self.status = Some(
                t(
                    "여기서는 바꾸지 않음. e: 편집기로 고치기",
                    "Not changed here. e: change it in the editor",
                )
                .into(),
            );
            return;
        }
        if let Some(why) = self.no_setting_change() {
            self.status = Some(why);
            return;
        }
        let Some(report) = self.setting_win.as_ref().and_then(|p| p.report()) else {
            return;
        };
        let Some(state) = report.state(row.key) else {
            return;
        };
        let values: Vec<Value> = match row.kind {
            Takes::Choice(choices) => choices.iter().map(|c| c.value.toml()).collect(),
            Takes::Theme => report.themes.iter().cloned().map(Value::String).collect(),
            _ => {
                let typed = match &state.raw {
                    Some(Value::String(s)) => crate::compare_view::sanitize(s),
                    Some(Value::Integer(n)) => n.to_string(),
                    _ => String::new(),
                };
                self.ask_setting(row, &typed, None);
                return;
            }
        };
        let default = report.default(row.key);
        let mut items: Vec<String> = values.iter().map(|v| row.label(v)).collect();
        let notes = values.iter().map(|v| match default == Some(v) {
            true => t("기본", "default").to_string(),
            false => String::new(),
        });
        let notes = notes.collect();
        let at = values.iter().position(|v| state.value.as_ref() == Some(v));
        let mut values: Vec<Option<Value>> = values.into_iter().map(Some).collect();
        if state.raw.is_some() {
            items.push(t("기본값으로", "Back to the default").into());
            values.push(None);
        }
        let mut menu = Menu::new(row.name(), items, at.unwrap_or(0));
        menu.notes = notes;
        self.menu = Some(OpenMenu {
            menu,
            kind: MenuKind::Setting(row.key, values),
        });
    }

    /// The box for a number or a colour. `wrong`: why what was typed is none.
    fn ask_setting(&mut self, row: &Row, typed: &str, wrong: Option<String>) {
        let what = match row.kind {
            Takes::Number { min, max } => format!("{min}~{max}"),
            _ => t("red, #AA0000, 0~255", "red, #AA0000, 0 to 255").to_string(),
        };
        let prompt = wrong.unwrap_or_else(|| {
            crate::tr!("{what} (비우면 기본값):", "{what} (empty: the default):")
        });
        self.dialog = Some((
            Dialog::input_optional(row.name(), &prompt, typed),
            PendingAction::Setting(row.key),
        ));
    }

    /// What was typed in that box.
    pub(super) fn setting_typed(&mut self, key: Key, typed: &str) {
        let Some(row) = table::row(key) else {
            return;
        };
        if typed.trim().is_empty() {
            self.pick_setting(key, None);
            return;
        }
        match row.typed(typed) {
            Ok(value) => self.pick_setting(key, Some(value)),
            Err(why) => self.ask_setting(row, typed, Some(why)),
        }
    }

    /// Space: on or off, whichever it is not; a list for what has more.
    fn flip_setting(&mut self, row: &'static Row) {
        let on = |choices: &[table::Choice]| {
            choices.len() == 2 && choices.iter().all(|c| matches!(c.value, V::Bool(_)))
        };
        let state = self.setting_win.as_ref().and_then(|p| p.state(row.key));
        match (row.kind, state.and_then(|s| s.value.as_ref())) {
            (Takes::Choice(choices), Some(Value::Boolean(is))) if on(choices) => {
                let value = Value::Boolean(!is);
                if let Some(why) = self.no_setting_change() {
                    self.status = Some(why);
                    return;
                }
                self.pick_setting(row.key, Some(value));
            }
            _ => self.change_setting(row),
        }
    }

    /// `value` was picked for `key`; `None`: the default.
    pub(crate) fn pick_setting(&mut self, key: Key, value: Option<Value>) {
        // (the window may have been read again under the list)
        if let Some(why) = self.no_setting_change() {
            self.status = Some(why);
            return;
        }
        let state = self.setting_win.as_ref().and_then(|p| p.state(key));
        let Some(state) = state.cloned() else {
            return;
        };
        let wrong = matches!(state.from, Origin::Wrong(..));
        // (the default is not written where it counts already)
        let same = state.raw == value || (value.is_some() && state.value == value && !wrong);
        let value = if same { state.raw.clone() } else { value };
        if key == OFFLINE && !same && value == Some(Value::Boolean(true)) {
            self.offline_mode_chosen();
            return;
        }
        let change = Change {
            key,
            shown: state.raw,
            value,
        };
        self.status = Some(if self.work_on_settings(Some(change)) {
            t("저장 중…", "Saving…").into()
        } else {
            t(
                "저장하지 않음: 설정 폴더가 답하지 않음",
                "Not saved: the config folder does not answer",
            )
            .into()
        });
    }

    /// The window goes; what it is saving is still followed.
    pub(super) fn leave_setting_win(&mut self) {
        let pane = self.setting_win.take();
        self.setting_left.extend(pane.filter(|p| p.saving()));
    }

    /// Why a change could not be written, where nothing told so yet: for the
    /// end of the program.
    pub(crate) fn setting_unsaved(&mut self) -> Option<String> {
        let panes = self.setting_left.iter_mut().chain(&mut self.setting_win);
        let changes = panes.filter_map(|p| p.tick()?.change);
        changes.filter_map(|(_, saved)| saved.err()).last()
    }

    fn setting_done(&mut self, done: Option<setting_view::Done>) {
        match done.and_then(|d| d.change) {
            None => {}
            Some((change, Ok(()))) if change.stays() => {
                self.end_setting_override(change.key);
                let row = table::row(change.key);
                if row.is_some_and(|row| self.setting_now(row).is_some()) {
                    // the file was changed since hdir read it
                    self.config_reread = true;
                }
                self.status = Some(t("이미 그 값", "It is that already").into());
            }
            Some((change, Ok(()))) => self.setting_saved(&change),
            Some((_, Err(why))) => {
                let why = crate::compare_view::sanitize(&why);
                self.status = Some(crate::tr!("저장하지 않음: {why}", "Not saved: {why}"));
            }
        }
    }

    pub(super) fn tick_setting_win(&mut self) -> bool {
        let left: Vec<_> = self.setting_left.iter_mut().map(|p| p.tick()).collect();
        self.setting_left.retain(|p| p.saving());
        let told = left.iter().any(Option::is_some);
        for done in left {
            self.setting_done(done);
        }
        if told {
            // (one opened meanwhile may have read what was there before)
            self.read_setting_win();
        }
        self.tick_open_setting_win() | told
    }

    fn tick_open_setting_win(&mut self) -> bool {
        let now = (self.mono)();
        let Some(pane) = self.setting_win.as_mut() else {
            return false;
        };
        let slow = pane.turned_slow(now);
        let done = pane.tick();
        let changed = done.is_some() || slow;
        self.setting_done(done);
        let again = self.setting_win.as_mut().is_some_and(|p| p.take_stale());
        if again {
            self.read_setting_win();
        }
        changed || again
    }

    /// The file has it: hdir reads its settings again, as after an edit.
    fn setting_saved(&mut self, change: &Change) {
        self.end_setting_override(change.key);
        let Some(row) = table::row(change.key) else {
            return;
        };
        let name = row.name();
        let value = match &change.value {
            Some(value) => row.label(value),
            None => t("기본값", "default").into(),
        };
        let when = match row.when {
            table::When::Now => String::new(),
            later => format!(" ({})", later.text()),
        };
        self.config_note = Some(crate::tr!(
            "저장함: {name} = {value}{when}",
            "Saved: {name} = {value}{when}"
        ));
        self.config_reread = true;
    }

    /// What was changed for this run only gives way to what is picked here.
    fn end_setting_override(&mut self, key: Key) {
        if key == OFFLINE {
            self.offline_mode_let_go();
        } else if key == MOUSE {
            self.mouse_as_set();
        } else if key == COLUMN || key == COLUMN_WIDTH {
            self.third_override = None;
        } else if key == ONE_PANEL {
            self.panel_count = Default::default();
        } else if key.table == Some("space_notice") {
            self.space_as_set(key.name);
        }
    }

    /// What counts for `row` where that is not what the file says: changed
    /// for this run, or the file was written since hdir read it.
    fn setting_now(&self, row: &Row) -> Option<String> {
        use crate::panels_layout::Override;
        let state = self.setting_win.as_ref()?.state(row.key)?;
        let value = state.value.as_ref()?;
        let on = |on: bool| Some(row.label(&Value::Boolean(on)));
        if row.key == MOUSE && self.mouse_is_on() != self.settings.mouse {
            return on(self.mouse_is_on());
        }
        if row.key == COLUMN
            && let Some(shown) = self.third_override
        {
            return on(shown);
        }
        if row.key.table == Some("space_notice")
            && value.as_bool() == Some(true)
            && self.space_off_for_now(row.key.name)
        {
            return on(false);
        }
        if row.key == ONE_PANEL {
            match self.panel_count {
                Override::Auto => {}
                Override::One => return Some(t("늘 한 패널", "one panel").into()),
                Override::Two => return Some(t("늘 두 패널", "two panels").into()),
            }
        }
        // (it is about to be read again)
        if self.config_reread || self.task.is_some() {
            return None;
        }
        let now = row.now(&self.settings);
        (now != *value).then(|| setting_view::shown(row, &now))
    }

    pub(super) fn setting_win_takes_keys(&self) -> bool {
        self.tool_window() == Some(Kind::Settings)
    }

    pub(super) fn draw_setting_win(
        &mut self,
        frame: &mut Frame,
        area: ratatui::layout::Rect,
        hint: &str,
    ) {
        let now: Vec<_> = table::rows().map(|r| self.setting_now(r)).collect();
        let at = (self.mono)();
        if let Some(p) = self.setting_win.as_mut() {
            setting_view::render(frame, area, p, &self.theme, hint, &now, at);
        }
    }
}

const OFFLINE: Key = Key::top("offline_mode");
const MOUSE: Key = Key::top("mouse");
const COLUMN: Key = Key::of("ui", "third_column");
const COLUMN_WIDTH: Key = Key::of("ui", "third_column_min_width");
const ONE_PANEL: Key = Key::of("ui", "single_panel_width");
