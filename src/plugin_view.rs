//! The window of the plugins: the list of those in the config folder, and
//! the table of one (docs/plugins.md 4). Everything that reads the disk or
//! starts a program runs on a worker; the app asks the user (the question of
//! [`Question`]) and draws.

mod draw;
mod table;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Instant;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::i18n::t;
use crate::keymap::{Action, Context, Keymap};
use crate::plugin::find::{self, Found, Plugin};
use crate::plugin::run::{Env, Runner};
use crate::ports_view::is_cursor_action;

pub use draw::render;
use table::Table;

/// What a key asks of the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    None,
    Close,
    /// A message for the status line.
    Notice(String),
}

/// What the user has to allow before a plugin runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub title: String,
    pub dir: PathBuf,
    pub print: String,
    /// `list` and every `run`, as they may be drawn.
    pub commands: Vec<String>,
}

/// What [`PluginPane::tick`] found.
#[derive(Debug, Default)]
pub struct Tick {
    pub changed: bool,
    /// The title of a plugin and why its list failed, for the failure log:
    /// once for a failure that stays.
    pub failure: Option<(String, String)>,
    pub notice: Option<String>,
}

pub struct PluginPane {
    /// Full screen asked for.
    pub full: bool,
    /// Tells this window from one opened later (a question may be left over).
    pub serial: u64,
    config_dir: Option<PathBuf>,
    runner: Arc<dyn Runner>,
    /// A clone for each worker, so that quitting can wait for them.
    readers: Arc<()>,
    env: Env,
    found: Found,
    finding: Option<Receiver<Found>>,
    /// The list's.
    cursor: usize,
    top: usize,
    page: usize,
    open: Option<Table>,
}

impl PluginPane {
    pub fn open(
        serial: u64,
        config_dir: Option<PathBuf>,
        runner: Arc<dyn Runner>,
        readers: &Arc<()>,
    ) -> Self {
        let mut pane = Self {
            full: false,
            serial,
            config_dir,
            runner,
            readers: Arc::clone(readers),
            env: Env::default(),
            found: Found::default(),
            finding: None,
            cursor: 0,
            top: 0,
            page: 10,
            open: None,
        };
        pane.scan();
        pane
    }

    fn scan(&mut self) {
        let Some(dir) = self.config_dir.clone() else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        let alive = Arc::clone(&self.readers);
        std::thread::spawn(move || {
            let _alive = alive;
            let _ = tx.send(find::find(&dir));
        });
        self.finding = Some(rx);
    }

    /// What the next run is told: where the files are now.
    pub fn set_env(&mut self, env: Env) {
        self.env = env;
    }

    /// Take what the workers sent, and read again when it is due.
    /// `may_refresh`: nothing is asked and somebody is there.
    pub fn tick(&mut self, now: Instant, may_refresh: bool) -> Tick {
        let mut tick = Tick::default();
        if let Some(rx) = &self.finding {
            match rx.try_recv() {
                Ok(found) => {
                    let on = self.found.plugins.get(self.cursor).map(|p| p.dir.clone());
                    let at = on.and_then(|d| found.plugins.iter().position(|p| p.dir == d));
                    self.cursor = at
                        .unwrap_or(self.cursor)
                        .min(found.plugins.len().saturating_sub(1));
                    self.found = found;
                    self.finding = None;
                    tick.changed = true;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.finding = None;
                    tick.changed = true;
                }
            }
        }
        let due = self.open.as_mut().is_some_and(|table| {
            table.tick(now, &mut tick);
            may_refresh && table.due(now)
        });
        if due {
            self.start(None);
            tick.changed = true;
        }
        tick
    }

    /// Read the open plugin's list; `approve`: the user has just said yes.
    fn start(&mut self, approve: Option<String>) {
        if let (Some(table), Some(config)) = (self.open.as_mut(), self.config_dir.as_ref()) {
            table.start(config, &self.env, approve, &self.runner, &self.readers);
        }
    }

    /// A question that waits to be asked.
    pub fn take_question(&mut self) -> Option<Question> {
        self.open.as_mut()?.take_question()
    }

    pub fn has_question(&self) -> bool {
        self.open.as_ref().is_some_and(Table::has_question)
    }

    /// The user's answer to the question about `dir` and `print`.
    pub fn answer(&mut self, dir: &Path, print: String, yes: bool) {
        let Some(table) = self.open.as_mut().filter(|t| t.dir == dir) else {
            return;
        };
        if table.answered(yes) {
            self.start(Some(print));
        }
    }

    /// The open plugin's title.
    pub fn title(&self) -> Option<&str> {
        self.open.as_ref().map(|t| t.title.as_str())
    }

    /// Keys go into the filter.
    pub fn typing(&self) -> bool {
        self.open.as_ref().is_some_and(|t| t.typing)
    }

    /// A worker is awaited.
    pub fn busy(&self) -> bool {
        self.finding.is_some() || self.open.as_ref().is_some_and(Table::reading)
    }

    /// The id of the row under the cursor.
    pub fn selected_id(&self) -> Option<&str> {
        Some(self.open.as_ref()?.selected()?.id.as_str())
    }

    pub fn key(&mut self, key: KeyEvent, km: &Keymap) -> Outcome {
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if let Some(table) = self.open.as_mut()
            && table.typing
            && table.typing_key(&key, plain)
        {
            return Outcome::None;
        }
        if plain && let Some(out) = self.command_key(key.code) {
            return out;
        }
        let action = km.lookup(Context::Panel, &key);
        let used = is_cursor_action(action)
            || matches!(
                action,
                Some(Action::Enter | Action::Cancel | Action::Quit | Action::Plugins)
            );
        match key.code {
            KeyCode::Char(c) if plain && !used && !c.is_control() => {
                Outcome::Notice(crate::toolwin::no_such_key(c))
            }
            _ => action.map_or(Outcome::None, |a| self.act(a)),
        }
    }

    fn command_key(&mut self, code: KeyCode) -> Option<Outcome> {
        match code {
            KeyCode::Char('f') => self.full = !self.full,
            KeyCode::Char('q') => return Some(Outcome::Close),
            KeyCode::Esc => return Some(self.back()),
            KeyCode::Char('r') => return Some(self.reload()),
            KeyCode::Char(c @ ('/' | '<' | '>' | '=')) => {
                // the list of plugins has nothing to filter or sort
                self.open.as_mut()?.command(c);
            }
            _ => return None,
        }
        Some(Outcome::None)
    }

    fn reload(&mut self) -> Outcome {
        match self.open.as_mut() {
            None => self.scan(),
            Some(table) if table.reading() => {
                return Outcome::Notice(t("아직 읽는 중", "Still reading").into());
            }
            Some(table) => {
                table.ask_again();
                self.start(None);
            }
        }
        Outcome::None
    }

    fn act(&mut self, action: Action) -> Outcome {
        let page = self.open.as_ref().map_or(self.page, |t| t.page).max(1) as isize;
        let delta = match action {
            Action::CursorUp => -1,
            Action::CursorDown => 1,
            Action::PageUp => -page,
            Action::PageDown => page,
            Action::Home => isize::MIN,
            Action::End => isize::MAX,
            Action::Enter if self.open.is_none() => return self.enter(),
            Action::Quit | Action::Plugins => return Outcome::Close,
            Action::Cancel => return self.back(),
            _ => return Outcome::None,
        };
        match self.open.as_mut() {
            Some(table) => table.move_by(delta),
            None => {
                let last = self.found.plugins.len().saturating_sub(1);
                self.cursor = self.cursor.saturating_add_signed(delta).min(last);
            }
        }
        Outcome::None
    }

    fn enter(&mut self) -> Outcome {
        let Some(plugin) = self.found.plugins.get(self.cursor) else {
            return Outcome::None;
        };
        match &plugin.manifest {
            Err(why) => Outcome::Notice(why.clone()),
            Ok(_) => {
                self.open = Some(Table::new(plugin));
                self.start(None);
                Outcome::None
            }
        }
    }

    /// Esc: the filter, then the list, then the window.
    fn back(&mut self) -> Outcome {
        match self.open.as_mut() {
            Some(table) if !table.filter.is_empty() => table.set_filter(String::new()),
            // (dropping the table cancels its run)
            Some(_) => self.open = None,
            None => return Outcome::Close,
        }
        Outcome::None
    }

    pub fn hint(&self, width: usize) -> String {
        let mut items = vec![
            (2, "r".into(), t("새로고침", "refresh")),
            (4, "f".into(), t("전체", "full")),
        ];
        if self.open.is_some() {
            items.insert(0, (1, "/".into(), t("거르기", "filter")));
            items.insert(1, (3, "< > =".into(), t("정렬", "sort")));
            items.push((0, "Esc".into(), t("위로", "up")));
        } else {
            items.insert(0, (1, "Enter".into(), t("열기", "open")));
            items.push((0, "Esc".into(), t("닫기", "close")));
        }
        crate::toolwin::hint_line(&items, width, true)
    }

    /// Why the list shows nothing, and where plugins go.
    fn nothing(&self) -> (String, Option<PathBuf>) {
        match &self.config_dir {
            None => (
                t("설정 폴더를 알 수 없음", "There is no config folder").into(),
                None,
            ),
            Some(_) if self.finding.is_some() => (t("읽는 중…", "Loading…").into(), None),
            Some(dir) => (
                t("플러그인이 없음", "No plugins").into(),
                Some(dir.join("plugins")),
            ),
        }
    }

    fn plugins(&self) -> &[Plugin] {
        &self.found.plugins
    }
}
