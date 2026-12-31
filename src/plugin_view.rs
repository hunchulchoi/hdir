//! The window of the plugins: the list of those in the config folder, and
//! the table of one (docs/plugins.md 4). Everything that reads the disk or
//! starts a program runs on a worker; the app asks the user (the question of
//! [`Question`]) and draws.

mod draw;
mod registry;
mod table;

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::i18n::t;
use crate::keymap::{Action, Context, Keymap};
use crate::leader::Cmd;
use crate::plugin::catalog::{self, Listing, Row, Source};
use crate::plugin::find::{self, Found};
use crate::plugin::install::{self, InUse};
use crate::plugin::run::{Env, Order, Runner};
use crate::ports_view::is_cursor_action;

pub use draw::render;
pub use registry::Told;
use table::Table;

/// What a key asks of the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    None,
    Close,
    /// Esc while an action that changes something runs.
    Stop,
    /// A message for the status line.
    Notice(String),
    /// An action of the plugin in this folder, with the row it is for.
    Act(PathBuf, Box<Order>),
    /// What a row gives, for the clipboard.
    Copy(String),
    /// A place was gone into: the key has to be pressed anew for the next.
    WentIn,
    /// Where a row's `path` is, for the panel.
    GoTo(PathBuf),
    /// `r` on the list: look at the registry now.
    Lookup,
    /// Ask, then install this one of the registry.
    Install(Box<Row>),
    /// Update the installed plugin of this name.
    Update(String),
    /// Ask, then remove the plugin of this folder name.
    Remove(String),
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
    /// The plugins were looked for: the titles of those that can be read.
    pub titles: Option<Vec<(PathBuf, String)>>,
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
    finding: Option<Receiver<(Found, Listing)>>,
    /// What mending after a kill had to say, not told yet. (Not sent with what
    /// was found: that is dropped when the folder is read anew.)
    mended: Arc<Mutex<Vec<String>>>,
    /// The registry; `None`: the window shows the installed plugins alone.
    source: Option<Source>,
    listing: Listing,
    registry: registry::Told,
    /// What `/` narrows the list to.
    list_filter: String,
    list_typing: bool,
    /// The list's: among the rows that the filter leaves.
    cursor: usize,
    top: usize,
    page: usize,
    open: Option<Table>,
    /// The plugin to open when the looking is done.
    wanted: Option<PathBuf>,
    /// The title of the action that runs, and whether it can be stopped.
    running: Option<(String, bool)>,
}

fn no_path() -> String {
    t(
        "이 행에는 경로가 없음 (절대 경로만)",
        "This row has no path (absolute only)",
    )
    .into()
}

impl PluginPane {
    pub fn open(
        serial: u64,
        config_dir: Option<PathBuf>,
        runner: Arc<dyn Runner>,
        readers: &Arc<()>,
        source: Option<Source>,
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
            mended: Arc::default(),
            source,
            listing: Listing::default(),
            registry: registry::Told::default(),
            list_filter: String::new(),
            list_typing: false,
            cursor: 0,
            top: 0,
            page: 10,
            open: None,
            wanted: None,
            running: None,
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
        let source = self.source.clone();
        let mended = Arc::clone(&self.mended);
        std::thread::spawn(move || {
            let _alive = alive;
            // (before anything of the folders is looked at)
            let warnings = install::mend(&dir);
            if let Ok(mut all) = mended.lock() {
                all.extend(warnings);
            }
            let found = find::find(&dir);
            // (it hashes what is installed: not for the UI thread)
            let listing = match source {
                Some(source) => catalog::listing(&source, &dir, &found),
                None => Listing {
                    rows: catalog::plain(&found),
                    ..Listing::default()
                },
            };
            let _ = tx.send((found, listing));
        });
        self.finding = Some(rx);
    }

    /// Open the table of the plugin in `dir`, looked for anew.
    pub fn show(&mut self, dir: PathBuf) {
        if self.open.as_ref().is_some_and(|t| t.dir == dir) {
            return;
        }
        self.open = None;
        self.wanted = Some(dir);
        self.scan();
    }

    /// The table of the plugin in `dir` is what it shows.
    pub fn shows(&self, dir: &Path) -> bool {
        self.open.as_ref().is_some_and(|t| t.dir == dir)
    }

    /// The actions of a row are listed.
    pub fn choosing(&self) -> bool {
        self.open.as_ref().is_some_and(|t| t.menu.is_some())
    }

    /// What a plugin is told now.
    pub fn env(&self) -> Env {
        self.env.clone()
    }

    /// The fingerprint said yes to in this window, of the open plugin.
    pub fn session(&self) -> Option<String> {
        self.open.as_ref()?.session.clone()
    }

    /// What the window says while an action runs.
    pub fn set_running(&mut self, running: Option<(String, bool)>) {
        self.running = running;
    }

    fn stoppable(&self) -> bool {
        self.running.as_ref().is_some_and(|r| r.1)
    }

    /// An action found that the plugin has to be allowed first.
    pub fn ask(&mut self, dir: &Path, print: String, commands: Vec<String>) {
        if let Some(table) = self.open.as_mut().filter(|t| t.dir == dir) {
            table.ask(print, commands);
        }
    }

    /// Read the list of the plugin in `dir` again, if it is the open one.
    pub fn reread(&mut self, dir: &Path) {
        if self.open.as_ref().is_some_and(|t| t.dir == dir) {
            self.start(None);
        }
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
                Ok((found, listing)) => {
                    let on = self.current().map(|r| r.name.clone());
                    self.found = found;
                    self.listing = listing;
                    let visible = self.visible();
                    let named = |i: &usize| Some(&self.listing.rows[*i].name) == on.as_ref();
                    let at = visible.iter().position(named);
                    self.cursor = at
                        .unwrap_or(self.cursor)
                        .min(visible.len().saturating_sub(1));
                    self.finding = None;
                    tick.changed = true;
                    tick.titles = Some(titles(&self.found));
                    if let Some(dir) = self.wanted.take() {
                        self.list_filter.clear();
                        self.list_typing = false;
                        let at =
                            (self.listing.rows.iter()).position(|r| r.dir.as_ref() == Some(&dir));
                        self.cursor = at.unwrap_or(self.cursor);
                        if at.is_some()
                            && let Outcome::Notice(why) = self.enter()
                        {
                            tick.notice = Some(why);
                        }
                    }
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
        // (the worker never holds it for longer than a push)
        if let Ok(mut all) = self.mended.lock()
            && !all.is_empty()
        {
            let mut said = std::mem::take(&mut *all);
            said.extend(tick.notice.take());
            tick.notice = Some(said.join(" · "));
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

    /// The table of the plugin in `dir` is open.
    pub fn opened(&self, dir: &Path) -> bool {
        self.open.as_ref().is_some_and(|t| t.dir == dir)
    }

    /// The open plugin's title.
    pub fn title(&self) -> Option<&str> {
        self.open.as_ref().map(|t| t.title.as_str())
    }

    /// Keys go into the filter.
    pub fn typing(&self) -> bool {
        match &self.open {
            Some(table) => table.typing,
            None => self.list_typing,
        }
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
        if self.choosing() {
            return self.menu_key(&key, plain, km);
        }
        if self.open.is_none() && self.list_typing && self.list_typing_key(&key, plain) {
            return Outcome::None;
        }
        if plain && let Some(out) = self.command_key(key.code) {
            return out;
        }
        let action = km.lookup(Context::Panel, &key);
        let parent =
            action == Some(Action::Parent) && self.open.as_ref().is_some_and(Table::has_places);
        let used = parent
            || is_cursor_action(action)
            || matches!(
                action,
                Some(Action::Enter | Action::Cancel | Action::Quit | Action::Plugins)
            );
        match key.code {
            KeyCode::Char(c) if plain && !used && !c.is_control() => {
                match self.open.as_ref().and_then(|t| t.keyed(c)) {
                    Some(order) => self.ordered(Some(order)),
                    None if self.wants_row(Some(c)) => Outcome::Notice(self.no_row()),
                    None => Outcome::Notice(crate::toolwin::no_such_key(c)),
                }
            }
            _ => action.map_or(Outcome::None, |a| self.act(a)),
        }
    }

    fn menu_key(&mut self, key: &KeyEvent, plain: bool, km: &Keymap) -> Outcome {
        let action = km.lookup(Context::Panel, key);
        let Some(table) = self.open.as_mut() else {
            return Outcome::None;
        };
        match action {
            _ if key.code == KeyCode::Esc => table.menu = None,
            _ if plain && key.code == KeyCode::Char('q') => table.menu = None,
            Some(Action::Cancel | Action::Quit) => table.menu = None,
            Some(Action::Enter) => {
                let order = table.pick(None);
                return self.ordered(order);
            }
            Some(Action::CursorUp) => table.move_menu(-1),
            Some(Action::CursorDown) => table.move_menu(1),
            Some(Action::Home | Action::PageUp) => table.move_menu(isize::MIN),
            Some(Action::End | Action::PageDown) => table.move_menu(isize::MAX),
            Some(Action::Plugins) => return Outcome::Close,
            _ => {
                if let KeyCode::Char(c) = key.code
                    && plain
                {
                    let order = table.pick(Some(c));
                    return self.ordered(order);
                }
            }
        }
        Outcome::None
    }

    /// An entry of the leader menu.
    pub fn command(&mut self, cmd: Cmd) -> Outcome {
        if let Some(why) = self.why_not(cmd) {
            return Outcome::Notice(why);
        }
        match cmd {
            Cmd::Key(8) => self.remove_row(),
            Cmd::Letter('a') => {
                if let Some(table) = self.open.as_mut() {
                    table.list_actions();
                }
                Outcome::None
            }
            Cmd::Letter(c) => self.command_key(KeyCode::Char(c)).unwrap_or(Outcome::None),
            Cmd::Action(a) => self.act(a),
            _ => Outcome::None,
        }
    }

    /// Why an entry of the leader menu does nothing now.
    pub fn why_not(&self, cmd: Cmd) -> Option<String> {
        let cmd = match cmd {
            Cmd::Key(8) => Cmd::Letter('d'),
            cmd => cmd,
        };
        let Cmd::Letter(c @ ('a' | '/' | '<' | '>' | '=' | 'y' | 'o' | 'i' | 'u' | 'd')) = cmd
        else {
            return None;
        };
        if matches!(c, 'i' | 'u' | 'd') {
            let inside = t("플러그인 목록에서만 됨", "Only on the list of plugins");
            if self.open.is_some() {
                return Some(inside.into());
            }
            return match self.remove_row() {
                Outcome::Notice(why) if c == 'd' => Some(why),
                _ => None,
            };
        }
        if c == '/' && self.open.is_none() {
            return None;
        }
        let Some(table) = &self.open else {
            return Some(t("플러그인을 먼저 열어야 함", "Open a plugin first").into());
        };
        let row = table.selected();
        match c {
            'a' if table.actions.is_empty() => Some(t("동작이 없음", "No actions").into()),
            'a' => table.fitting().is_empty().then(|| self.no_row()),
            'y' | 'o' if row.is_none() => Some(self.no_row()),
            'o' => row.is_some_and(|r| r.path.is_none()).then(no_path),
            _ => None,
        }
    }

    /// Why there is no row under the cursor.
    fn no_row(&self) -> String {
        let table = self.open.as_ref();
        let nothing_read = table.is_none_or(|t| t.rows().is_empty());
        if nothing_read && table.is_some_and(Table::reading) {
            t("아직 읽는 중", "Still reading").into()
        } else if !nothing_read && table.is_some_and(|t| !t.filter.is_empty()) {
            t("거르기에 맞는 행이 없음", "No row matches the filter").into()
        } else {
            t("고른 행이 없음", "No row is chosen").into()
        }
    }

    fn wants_row(&self, key: Option<char>) -> bool {
        self.open.as_ref().is_some_and(|t| t.wants_row(key))
    }

    fn ordered(&self, order: Option<Order>) -> Outcome {
        match (order, &self.open) {
            (Some(order), Some(table)) => Outcome::Act(table.dir.clone(), Box::new(order)),
            _ => Outcome::None,
        }
    }

    fn command_key(&mut self, code: KeyCode) -> Option<Outcome> {
        match code {
            KeyCode::Char('f') => self.full = !self.full,
            KeyCode::Char('q') => return Some(Outcome::Close),
            KeyCode::Esc => return Some(self.back()),
            KeyCode::Char('r') => return Some(self.reload()),
            KeyCode::Char('/') if self.open.is_none() => self.list_typing = true,
            // (in a table these are the plugin's own keys)
            KeyCode::Char('i') if self.open.is_none() => return Some(self.install_row()),
            KeyCode::Char('u') if self.open.is_none() => return Some(self.update_row()),
            KeyCode::Char('d') | KeyCode::F(8) | KeyCode::Delete if self.open.is_none() => {
                return Some(self.remove_row());
            }
            KeyCode::Char(c @ ('/' | '<' | '>' | '=')) => {
                // the list of plugins has nothing to sort
                self.open.as_mut()?.command(c);
            }
            KeyCode::Char('y') => {
                let table = self.open.as_ref()?;
                let Some(r) = table.selected() else {
                    return Some(Outcome::Notice(self.no_row()));
                };
                let joined = || format!("{}{}", table.at, r.id);
                return Some(Outcome::Copy(r.copy.clone().unwrap_or_else(joined)));
            }
            KeyCode::Char('o') => {
                let row = self.open.as_ref()?.selected();
                return Some(match row.map(|r| &r.path) {
                    Some(Some(path)) => Outcome::GoTo(path.clone()),
                    Some(None) => Outcome::Notice(no_path()),
                    None => Outcome::Notice(self.no_row()),
                });
            }
            _ => return None,
        }
        Some(Outcome::None)
    }

    fn reload(&mut self) -> Outcome {
        match self.open.as_mut() {
            None => {
                self.scan();
                if self.source.is_some() {
                    return Outcome::Lookup;
                }
            }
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
            Action::Enter => {
                let Some(table) = self.open.as_mut() else {
                    return Outcome::None;
                };
                if table.place().is_some() {
                    return self.go_in();
                }
                let none = table.actions.is_empty() && table.selected().is_some();
                let order = table.enter();
                let opened = table.menu.is_some();
                return match none {
                    true => Outcome::Notice(t("동작이 없음", "No actions").into()),
                    false if order.is_none() && !opened && self.wants_row(None) => {
                        Outcome::Notice(self.no_row())
                    }
                    false => self.ordered(order),
                };
            }
            Action::Quit | Action::Plugins => return Outcome::Close,
            Action::Cancel => return self.back(),
            Action::Parent => {
                self.go_up();
                return Outcome::None;
            }
            _ => return Outcome::None,
        };
        match self.open.as_mut() {
            Some(table) => table.move_by(delta),
            None => {
                let last = self.visible().len().saturating_sub(1);
                self.cursor = self.cursor.saturating_add_signed(delta).min(last);
            }
        }
        Outcome::None
    }

    fn enter(&mut self) -> Outcome {
        let Some(row) = self.current() else {
            return Outcome::None;
        };
        if let Some(why) = self.locked(&row.name) {
            return Outcome::Notice(why);
        }
        let found = row.dir.as_ref();
        let found = found.and_then(|d| self.found.plugins.iter().find(|p| p.dir == *d));
        let Some(plugin) = found else {
            return Outcome::Notice(
                t("설치되지 않음 (i로 설치)", "Not installed (i installs)").into(),
            );
        };
        match &plugin.manifest {
            Err(why) => Outcome::Notice(why.clone()),
            Ok(_) => {
                let held = match self.hold(&plugin.dir) {
                    Ok(held) => held,
                    Err(why) => return Outcome::Notice(why),
                };
                self.open = Some(Table::new(plugin, held));
                self.start(None);
                Outcome::None
            }
        }
    }

    /// The plugin in `dir` is taken in use, before it is read.
    fn hold(&self, dir: &Path) -> Result<Option<InUse>, String> {
        let name = dir.file_name().and_then(|n| n.to_str());
        match (&self.config_dir, name) {
            (Some(config), Some(name)) => install::using(config, name),
            _ => Ok(None),
        }
    }

    /// The hold on the open plugin, for a command of it.
    pub fn held(&self) -> Option<InUse> {
        self.open.as_ref()?.held.clone()
    }

    fn go_in(&mut self) -> Outcome {
        match self.open.as_mut().map(Table::go_in) {
            Some(Ok(approve)) => self.moved(approve),
            Some(Err(why)) => return Outcome::Notice(why),
            None => return Outcome::None,
        }
        Outcome::WentIn
    }

    /// False: there is no place above.
    fn go_up(&mut self) -> bool {
        let up = self.open.as_mut().and_then(Table::go_up);
        up.map(|approve| self.moved(approve)).is_some()
    }

    /// Read the place one has come to; a no stands until `r`.
    fn moved(&mut self, approve: Option<String>) {
        if approve.is_some() || self.open.as_ref().is_some_and(|t| !t.declined) {
            self.start(approve);
        }
    }

    /// Esc: the filter, the places, then the list, then the window.
    fn back(&mut self) -> Outcome {
        if self.stoppable() {
            return Outcome::Stop;
        }
        match self.open.as_mut() {
            Some(table) if !table.filter.is_empty() => table.set_filter(String::new()),
            Some(table) if table.inside() => {
                self.go_up();
            }
            // (dropping the table cancels its run)
            Some(_) => self.open = None,
            None if !self.list_filter.is_empty() => self.set_list_filter(String::new()),
            None => return Outcome::Close,
        }
        Outcome::None
    }

    /// `menu`: the key of the leader menu.
    pub fn hint(&self, width: usize, menu: Option<char>) -> String {
        if self.choosing() {
            let items = [
                (1, "Enter".into(), t("실행", "run")),
                (0, "Esc".into(), t("뒤로", "back")),
            ];
            return crate::toolwin::hint_line(&items, width, true);
        }
        let mut items = vec![
            (2, "r".into(), t("새로고침", "refresh")),
            (4, "f".into(), t("전체", "full")),
        ];
        if let Some(m) = menu {
            items.push((4, m.to_string(), t("메뉴", "menu")));
        }
        if let Some(table) = &self.open {
            items.insert(0, (1, "/".into(), t("거르기", "filter")));
            items.insert(1, (3, "< > =".into(), t("정렬", "sort")));
            let up = if self.stoppable() {
                t("중지", "stop")
            } else {
                t("위로", "up")
            };
            items.push((0, "Esc".into(), up));
            if table.place().is_some() {
                items.insert(0, (1, "Enter".into(), t("들어가기", "enter")));
            } else if !table.actions.is_empty() {
                items.insert(0, (1, "Enter".into(), t("동작", "actions")));
            }
            // the plugin's own after hdir's, as many as fit
            items.extend(
                table
                    .actions
                    .iter()
                    .filter_map(|a| Some((5, a.key?.to_string(), a.title.as_str()))),
            );
        } else {
            items.insert(0, (1, "Enter".into(), t("열기", "open")));
            items.insert(1, (3, "/".into(), t("찾기", "search")));
            if self.source.is_some() {
                items.insert(1, (1, "i".into(), t("설치", "install")));
                items.insert(2, (1, "u".into(), t("업데이트", "update")));
            }
            items.insert(1, (1, "d".into(), t("제거", "remove")));
            let close = if self.stoppable() {
                t("중지", "stop")
            } else {
                t("닫기", "close")
            };
            items.push((0, "Esc".into(), close));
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
            Some(_) if !self.list_filter.is_empty() => {
                (t("맞는 플러그인이 없음", "No plugin matches").into(), None)
            }
            Some(dir) => (
                t("플러그인이 없음", "No plugins").into(),
                Some(dir.join("plugins")),
            ),
        }
    }
}

/// The title of every plugin that can be read, with its folder.
pub fn titles(found: &Found) -> Vec<(PathBuf, String)> {
    let plugins = found.plugins.iter();
    plugins
        .filter_map(|p| Some((p.dir.clone(), p.manifest.as_ref().ok()?.title.clone())))
        .collect()
}
