//! One plugin's table: its rows, filter, sort and cursor, and the worker that
//! reads them.

use std::cmp::Ordering as Order;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{KeyCode, KeyEvent};
use unicode_width::UnicodeWidthStr;

use super::{Question, Tick};
use crate::i18n::t;
use crate::plugin::find::Plugin;
use crate::plugin::install::InUse;
use crate::plugin::manifest::Action;
use crate::plugin::output::{Listing, Row};
use crate::plugin::run::{self, Answer, Env, Job, Order as Chosen, Reply, Runner};

/// `{at}` is not made longer than this.
const MAX_AT: usize = 4096;

/// A place that was gone into from, as it was left: for the way up.
struct Kept {
    at: String,
    listing: Option<Listing>,
    order: Vec<usize>,
    widths: Vec<usize>,
    cursor: usize,
    top: usize,
    filter: String,
    sort: Option<usize>,
    reverse: bool,
    error: Option<String>,
    stale: bool,
}

struct Reading {
    rx: Receiver<Reply>,
    cancel: Arc<AtomicBool>,
    approve: Option<String>,
}

/// The actions of one row, listed: the row and they as they were when Enter
/// was pressed.
pub(super) struct Menu {
    pub actions: Vec<Action>,
    pub cursor: usize,
    pub top: usize,
    /// `None`: no row was there.
    pub row: Option<Row>,
    at: String,
}

pub(super) struct Table {
    pub dir: PathBuf,
    pub title: String,
    pub columns: Vec<String>,
    /// What the manifest was warned about.
    pub warnings: Vec<String>,
    pub actions: Vec<Action>,
    pub menu: Option<Menu>,
    /// Rows whose id ends with `/` can be gone into.
    places: bool,
    /// The place one is in; empty at the top.
    pub at: String,
    /// The places above, the top first.
    back: Vec<Kept>,
    refresh: Option<Duration>,
    pub listing: Option<Listing>,
    /// Indexes into the rows that pass the filter, in the order shown.
    pub order: Vec<usize>,
    /// Display width of each column, header included.
    pub widths: Vec<usize>,
    pub cursor: usize,
    pub top: usize,
    pub page: usize,
    pub filter: String,
    pub typing: bool,
    /// The column sorted by; `None`: the plugin's order.
    pub sort: Option<usize>,
    pub reverse: bool,
    reading: Option<Reading>,
    /// When the last run ended.
    finished: Option<Instant>,
    pub error: Option<String>,
    /// The rows are from before what went wrong since.
    pub stale: bool,
    question: Option<Question>,
    /// The question is on screen.
    asked: bool,
    pub declined: bool,
    /// The fingerprint said yes to in this window.
    pub session: Option<String>,
    /// The failure that is in the log already, by place.
    logged: HashMap<String, String>,
    /// Why the last run had no data folder, as it was told.
    no_data: Option<String>,
    /// From before the plugin is read until the table is closed.
    pub held: Option<InUse>,
}

impl Drop for Table {
    /// The command and what it started are killed.
    fn drop(&mut self) {
        if let Some(r) = &self.reading {
            r.cancel.store(true, Ordering::SeqCst);
        }
    }
}

impl Table {
    pub fn new(plugin: &Plugin, held: Option<InUse>) -> Self {
        let mut table = Table {
            dir: plugin.dir.clone(),
            title: plugin.name.clone(),
            columns: Vec::new(),
            warnings: Vec::new(),
            actions: Vec::new(),
            menu: None,
            places: false,
            at: String::new(),
            back: Vec::new(),
            refresh: None,
            listing: None,
            order: Vec::new(),
            widths: Vec::new(),
            cursor: 0,
            top: 0,
            page: 10,
            filter: String::new(),
            typing: false,
            sort: None,
            reverse: false,
            reading: None,
            finished: None,
            error: None,
            stale: false,
            question: None,
            asked: false,
            declined: false,
            session: None,
            logged: HashMap::new(),
            no_data: None,
            held,
        };
        table.learn(plugin);
        table
    }

    /// What the `plugin.toml` says now.
    fn learn(&mut self, plugin: &Plugin) {
        self.warnings.clone_from(&plugin.warnings);
        if let Ok(m) = &plugin.manifest {
            self.title.clone_from(&m.title);
            self.columns.clone_from(&m.columns);
            self.actions.clone_from(&m.actions);
            self.places = m.places;
            if !m.places && !self.back.is_empty() {
                let top = self.back.swap_remove(0);
                self.back.clear();
                self.restore(top);
            }
            self.refresh = (m.refresh_secs > 0).then(|| Duration::from_secs(m.refresh_secs));
        }
    }

    pub fn reading(&self) -> bool {
        self.reading.is_some()
    }

    /// One run at a time.
    pub fn start(
        &mut self,
        config_dir: &Path,
        env: &Env,
        approve: Option<String>,
        runner: &Arc<dyn Runner>,
        readers: &Arc<()>,
    ) {
        if self.reading.is_some() {
            return;
        }
        let job = Job {
            config_dir: config_dir.to_path_buf(),
            plugin_dir: self.dir.clone(),
            env: env.clone(),
            at: self.at.clone(),
            approve: approve.clone(),
            session: self.session.clone(),
            search: std::env::var_os("PATH"),
            held: self.held.clone(),
            journal: false,
        };
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (stop, runner, alive) = (cancel.clone(), Arc::clone(runner), Arc::clone(readers));
        std::thread::spawn(move || {
            let _alive = alive;
            let reply = run::read(&job, &*runner, &stop);
            // (let go before the reply is seen)
            drop(job);
            let _ = tx.send(reply);
        });
        self.reading = Some(Reading {
            rx,
            cancel,
            approve,
        });
    }

    pub fn tick(&mut self, now: Instant, tick: &mut Tick) {
        let Some(reading) = &self.reading else {
            return;
        };
        let reply = match reading.rx.try_recv() {
            Ok(reply) => Some(reply),
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => None,
        };
        let approve = self.reading.take().and_then(|r| r.approve.clone());
        self.finished = Some(now);
        tick.changed = true;
        let Some(reply) = reply else {
            let why = t("실행 중 내부 오류", "internal error while running it");
            self.fail(why.into(), tick);
            return;
        };
        self.learn(&reply.plugin);
        // (a list that is read every few seconds says it once)
        let no_data = (reply.no_data.clone()).filter(|why| self.no_data.as_ref() != Some(why));
        self.no_data = reply.no_data;
        let why: Vec<String> = reply.unsaved.into_iter().chain(no_data).collect();
        if !why.is_empty() {
            tick.notice = Some(why.join(" · "));
        }
        if approve.is_some() && !matches!(reply.answer, Answer::Ask { .. }) {
            self.session = approve;
        }
        match reply.answer {
            Answer::Ask { print, commands } => {
                self.error = None;
                self.ask(print, commands);
            }
            Answer::Listed(listing) => {
                self.error = None;
                self.logged.remove(&self.at);
                self.stale = false;
                self.apply(listing);
            }
            Answer::Failed(why) => self.fail(why, tick),
        }
    }

    fn fail(&mut self, why: String, tick: &mut Tick) {
        self.stale = self.listing.is_some();
        if self.logged.get(&self.at) != Some(&why) {
            self.logged.insert(self.at.clone(), why.clone());
            tick.failure = Some((self.title.clone(), why.clone()));
        }
        self.error = Some(why);
    }

    /// Time to read again by itself.
    pub fn due(&self, now: Instant) -> bool {
        let waits = self.question.is_some() || self.asked || self.declined || self.menu.is_some();
        match (self.refresh, self.finished) {
            (Some(every), Some(at)) if self.reading.is_none() && !waits => {
                now.saturating_duration_since(at) >= every
            }
            _ => false,
        }
    }

    /// Something asks to be allowed (also found before an action).
    pub fn ask(&mut self, print: String, commands: Vec<String>) {
        self.stale = self.listing.is_some();
        self.menu = None;
        self.question = Some(Question {
            title: self.title.clone(),
            dir: self.dir.clone(),
            print,
            commands,
        });
    }

    /// The action `action` on the row `row`, where one is.
    fn order(&self, action: &Action, at: &str, row: Option<&Row>) -> Chosen {
        Chosen {
            action: action.clone(),
            id: row.map(|r| r.id.clone()),
            cells: row.map_or_else(Vec::new, |r| r.cells.clone()),
            at: at.to_string(),
            path: row.and_then(|r| r.path.clone()),
            files: Vec::new(),
            confirmed: None,
            answers: Vec::new(),
        }
    }

    /// The action of the key `c`, if there is what it needs.
    pub fn keyed(&self, c: char) -> Option<Chosen> {
        let action = self.actions.iter().find(|a| a.key == Some(c))?;
        let row = self.selected();
        (row.is_some() || !action.needs_row()).then(|| self.order(action, &self.at, row))
    }

    /// Whether there is an action (of the key `c`, if given) but no row for it.
    pub fn wants_row(&self, c: Option<char>) -> bool {
        let mut actions = self.actions.iter();
        self.selected().is_none() && actions.any(|a| c.is_none() || a.key == c)
    }

    /// Enter on a row: the only action at once, else the list of them. With
    /// no row, those that need none.
    pub fn enter(&mut self) -> Option<Chosen> {
        if let [only] = self.actions.as_slice() {
            let fits = !self.fitting().is_empty();
            return fits.then(|| self.order(only, &self.at, self.selected()));
        }
        self.list_actions();
        None
    }

    /// The actions that can be done here: without a row, those that need none.
    pub fn fitting(&self) -> Vec<Action> {
        let row = self.selected().is_some();
        // (nothing is known of a list that is still being read)
        if !row && self.listing.is_none() && self.reading() {
            return Vec::new();
        }
        let fits = |a: &&Action| row || !a.needs_row();
        self.actions.iter().filter(fits).cloned().collect()
    }

    /// Choose from them, on the row the cursor is on now.
    pub fn list_actions(&mut self) {
        let actions = self.fitting();
        let row = self.selected().cloned();
        if !actions.is_empty() {
            self.menu = Some(Menu {
                actions,
                cursor: 0,
                top: 0,
                row,
                at: self.at.clone(),
            });
        }
    }

    /// The id of the row under the cursor, if it can be gone into.
    pub fn place(&self) -> Option<&str> {
        let id = &self.selected().filter(|_| self.places)?.id;
        id.ends_with('/').then_some(id)
    }

    pub fn has_places(&self) -> bool {
        self.places
    }

    /// The list being read is ended, so that its reply lands nowhere. The yes
    /// it carried, for the next one.
    fn stop_reading(&mut self) -> Option<String> {
        let reading = self.reading.take()?;
        reading.cancel.store(true, Ordering::SeqCst);
        reading.approve
    }

    /// Into the place under the cursor; the list of it is still to be read.
    /// `Ok`: the yes of a read that was ended.
    pub fn go_in(&mut self) -> Result<Option<String>, String> {
        let Some(id) = self.place().map(str::to_string) else {
            return Ok(None);
        };
        if self.at.len() + id.len() > MAX_AT {
            return Err(crate::tr!(
                "{MAX_AT}바이트보다 깊이 들어갈 수 없음",
                "cannot go deeper than {MAX_AT} bytes"
            ));
        }
        let approve = self.stop_reading();
        self.back.push(Kept {
            at: self.at.clone(),
            listing: self.listing.take(),
            order: std::mem::take(&mut self.order),
            widths: std::mem::take(&mut self.widths),
            cursor: std::mem::take(&mut self.cursor),
            top: std::mem::take(&mut self.top),
            filter: std::mem::take(&mut self.filter),
            sort: self.sort.take(),
            reverse: std::mem::take(&mut self.reverse),
            error: self.error.take(),
            stale: std::mem::take(&mut self.stale),
        });
        self.at.push_str(&id);
        self.finished = None;
        Ok(approve)
    }

    /// Back to the place above, as it was left. `None`: this is the top.
    pub fn go_up(&mut self) -> Option<Option<String>> {
        let kept = self.back.pop()?;
        let approve = self.stop_reading();
        self.restore(kept);
        self.finished = None;
        Some(approve)
    }

    pub fn inside(&self) -> bool {
        !self.back.is_empty()
    }

    fn restore(&mut self, kept: Kept) {
        self.menu = None;
        self.typing = false;
        self.at = kept.at;
        self.listing = kept.listing;
        self.order = kept.order;
        self.widths = kept.widths;
        self.cursor = kept.cursor;
        self.top = kept.top;
        self.filter = kept.filter;
        self.sort = kept.sort;
        self.reverse = kept.reverse;
        self.error = kept.error;
        self.stale = kept.stale;
    }

    /// The action picked in the list, by its place or its key; closes it.
    pub fn pick(&mut self, key: Option<char>) -> Option<Chosen> {
        let menu = self.menu.as_ref()?;
        let at = match key {
            None => menu.cursor,
            Some(c) => menu.actions.iter().position(|a| a.key == Some(c))?,
        };
        let menu = self.menu.take()?;
        let action = menu.actions.get(at)?;
        Some(self.order(action, &menu.at, menu.row.as_ref()))
    }

    pub fn move_menu(&mut self, delta: isize) {
        if let Some(menu) = self.menu.as_mut() {
            let last = menu.actions.len().saturating_sub(1);
            menu.cursor = menu.cursor.saturating_add_signed(delta).min(last);
        }
    }

    pub fn has_question(&self) -> bool {
        self.question.is_some()
    }

    pub fn take_question(&mut self) -> Option<Question> {
        let question = self.question.take()?;
        self.asked = true;
        Some(question)
    }

    /// True: go on and run.
    pub fn answered(&mut self, yes: bool) -> bool {
        self.asked = false;
        self.declined = !yes;
        yes
    }

    /// `r`: a no is not for good.
    pub fn ask_again(&mut self) {
        self.question = None;
        self.asked = false;
        self.declined = false;
    }

    fn apply(&mut self, listing: Listing) {
        let keep = self.selected().map(|r| r.id.clone());
        let count = listing.rows.iter().map(|r| r.cells.len()).max();
        let count = count.unwrap_or(0).max(self.columns.len());
        let mut widths: Vec<usize> = (0..count)
            .map(|i| self.columns.get(i).map_or(0, |c| c.width()))
            .collect();
        for row in &listing.rows {
            for (width, cell) in widths.iter_mut().zip(&row.cells) {
                *width = (*width).max(cell.width());
            }
        }
        self.widths = widths;
        self.sort = self.sort.filter(|&i| i < count);
        self.listing = Some(listing);
        self.rebuild(keep);
    }

    pub fn rows(&self) -> &[Row] {
        self.listing.as_ref().map_or(&[], |l| &l.rows)
    }

    pub fn selected(&self) -> Option<&Row> {
        self.order.get(self.cursor).map(|&i| &self.rows()[i])
    }

    /// Filter and sort; the cursor stays on the row with the id `keep`.
    fn rebuild(&mut self, keep: Option<String>) {
        let needle = self.filter.to_lowercase();
        let rows = self.rows();
        let mut order: Vec<usize> = (0..rows.len())
            .filter(|&i| {
                needle.is_empty()
                    || rows[i]
                        .cells
                        .iter()
                        .any(|c| c.to_lowercase().contains(&needle))
            })
            .collect();
        match self.sort {
            // (stable: equal cells keep the plugin's order, either way)
            Some(column) => {
                let cell = |i: usize| rows[i].cells.get(column).map_or("", String::as_str);
                // (each cell is read once, not at every comparison)
                if self.reverse {
                    order.sort_by_cached_key(|&i| std::cmp::Reverse(sort_key(cell(i))));
                } else {
                    order.sort_by_cached_key(|&i| sort_key(cell(i)));
                }
            }
            None if self.reverse => order.reverse(),
            None => {}
        }
        let at = keep.and_then(|id| order.iter().position(|&i| rows[i].id == id));
        self.cursor = at.unwrap_or(self.cursor).min(order.len().saturating_sub(1));
        self.order = order;
    }

    pub fn set_filter(&mut self, filter: String) {
        let keep = self.selected().map(|r| r.id.clone());
        self.filter = filter;
        self.rebuild(keep);
    }

    pub fn move_by(&mut self, delta: isize) {
        let last = self.order.len().saturating_sub(1);
        self.cursor = self.cursor.saturating_add_signed(delta).min(last);
    }

    /// `/`, `<`, `>`, `=`.
    pub fn command(&mut self, c: char) {
        if c == '/' {
            self.typing = true;
            return;
        }
        let keep = self.selected().map(|r| r.id.clone());
        // the plugin's order is one stop among the columns
        let stops = self.widths.len() + 1;
        let at = self.sort.map_or(0, |i| i + 1);
        match c {
            '=' => self.reverse = !self.reverse,
            _ => {
                let by = if c == '>' { 1 } else { stops - 1 };
                self.sort = ((at + by) % stops).checked_sub(1);
                self.reverse = false;
            }
        }
        self.rebuild(keep);
    }

    /// A key while the filter is typed; false: not one of the input's.
    pub fn typing_key(&mut self, key: &KeyEvent, plain: bool) -> bool {
        match key.code {
            KeyCode::Esc => {
                self.typing = false;
                self.set_filter(String::new());
            }
            KeyCode::Enter => self.typing = false,
            KeyCode::Backspace => {
                let mut filter = self.filter.clone();
                if filter.pop().is_none() {
                    self.typing = false;
                }
                self.set_filter(filter);
            }
            KeyCode::Char(c) if plain && !c.is_control() => {
                let filter = format!("{}{c}", self.filter);
                self.set_filter(filter);
            }
            code => return crate::toolwin::end_typing(&mut self.typing, code),
        }
        true
    }
}

/// Numbers as numbers, before texts; texts without regard to case.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum SortKey<'a> {
    Number(Finite),
    Text(String, &'a str),
}

#[derive(PartialEq)]
struct Finite(f64);

impl Eq for Finite {}

impl PartialOrd for Finite {
    fn partial_cmp(&self, other: &Self) -> Option<Order> {
        Some(self.cmp(other))
    }
}

impl Ord for Finite {
    fn cmp(&self, other: &Self) -> Order {
        self.0.total_cmp(&other.0)
    }
}

fn sort_key(cell: &str) -> SortKey<'_> {
    match cell.trim().parse::<f64>().ok().filter(|n| n.is_finite()) {
        // (`+ 0.0`: minus nothing is nothing)
        Some(n) => SortKey::Number(Finite(n + 0.0)),
        None => SortKey::Text(cell.to_lowercase(), cell),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_compare_as_numbers_and_stand_before_texts() {
        let mut v = vec!["b", "10", "A", "9", "", "-1.5"];
        v.sort_by_cached_key(|c| sort_key(c));
        assert_eq!(v, ["-1.5", "9", "10", "", "A", "b"]);
    }

    /// A read that ends while the actions are listed may bring other ones.
    #[test]
    fn the_action_picked_is_the_one_that_was_listed() {
        let tmp = tempfile::tempdir().unwrap();
        let load = |title: &str| {
            let toml = format!(
                "api = 1\ntitle = \"p\"\nlist = [\"x\"]\n[[actions]]\ntitle = \"{title}\"\nrun = [\"x\"]\n\
                 [[actions]]\nkey = \"b\"\ntitle = \"b\"\nrun = [\"x\"]\n"
            );
            std::fs::write(tmp.path().join("plugin.toml"), toml).unwrap();
            crate::plugin::find::load(tmp.path(), "p".as_ref())
        };
        let mut table = Table::new(&load("first"), None);
        let rows = crate::plugin::output::parse(b"one\n", false, Default::default());
        table.apply(rows.unwrap());
        assert!(table.enter().is_none() && table.menu.is_some());
        table.learn(&load("other"));
        assert_eq!(table.pick(None).unwrap().action.title, "first");
    }

    #[test]
    fn a_sorted_column_goes_by_number_then_text_and_back() {
        let tmp = tempfile::tempdir().unwrap();
        let toml = "api = 1\ntitle = \"p\"\nlist = [\"x\"]\n";
        std::fs::write(tmp.path().join("plugin.toml"), toml).unwrap();
        let mut table = Table::new(&crate::plugin::find::load(tmp.path(), "p".as_ref()), None);
        let text = b"b\t1\n10\t2\nA\t3\n9\t4\na\t5\n9.0\t6\n";
        let rows = crate::plugin::output::parse(text, false, Default::default());
        table.apply(rows.unwrap());
        let ids = |t: &Table| -> String {
            let rows = t.order.iter().map(|&i| t.rows()[i].cells[1].as_str());
            rows.collect()
        };
        table.command('>');
        assert_eq!(ids(&table), "462351");
        // equal ones keep the plugin's order both ways
        table.command('=');
        assert_eq!(ids(&table), "153246");
    }
}
