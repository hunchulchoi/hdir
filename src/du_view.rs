//! The disk usage pane on the screen: the rows the worker of `du` reports
//! (biggest first, with a bar and a share), the cursor, and its drawing.

use crate::spots;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::mpsc::TryRecvError;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::cloud::Skip;
use crate::compare_view::sanitize;
use crate::du::{self, Kind, Msg, Row, Scan};
use crate::i18n::t;
use crate::keymap::{Action, Context, Keymap};
use crate::session::RemoteSession;
use crate::theme::Theme;
use crate::ui::{fit_width, human_size, tail_width};

/// So many scans (dropped, or about to be) may still be stuck in a folder
/// that does not answer: no new one starts while that many are.
pub(crate) const MAX_STUCK: usize = 2;

/// Count threads alive at once, however new: a box or a pane closed and
/// opened again leaves its thread behind before that counts as stuck.
pub(crate) const MAX_LIVE: usize = MAX_STUCK + 2;

/// A count refused at the cap, to start once there is room.
enum Queued {
    /// The folder shown, again.
    Refresh,
    /// Another folder, with the name to put the cursor on.
    Move(PathBuf, Option<OsString>),
}

/// The local count threads alive, of the properties box and of every disk
/// usage pane given the same handle.
#[derive(Debug, Clone, Default)]
pub struct CountThreads(Arc<Mutex<Vec<Weak<()>>>>);

impl CountThreads {
    /// Remember a thread, alive as long as `live` is.
    pub(crate) fn add(&self, live: Weak<()>) {
        self.list().push(live);
    }

    /// Is there no room for another one?
    pub(crate) fn full(&self) -> bool {
        self.list().len() >= MAX_LIVE
    }

    fn list(&self) -> std::sync::MutexGuard<'_, Vec<Weak<()>>> {
        let mut list = self.0.lock().unwrap_or_else(|e| e.into_inner());
        list.retain(|live| live.strong_count() > 0);
        list
    }
}

/// A cancelled scan may run this long before it counts as stuck.
pub(crate) const STUCK_AFTER: Duration = Duration::from_secs(2);

/// One `tick` works about this long, so the screen keeps answering keys.
const TICK_BUDGET: Duration = Duration::from_millis(15);

/// Growing sizes change the order at most this often (a folder of 100k
/// entries takes a while to sort).
const SORT_EVERY: Duration = Duration::from_millis(100);

/// What a key asks of the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    None,
    Close,
    /// The active panel goes to this entry.
    Jump(PathBuf),
    /// Delete this entry (the app asks first).
    Delete(PathBuf),
}

/// Where the folder is.
#[derive(Clone)]
enum Source {
    Local,
    /// On the server of this session.
    Remote(Arc<RemoteSession>),
}

/// The list as it was when a refresh began: where the cursor goes when the
/// new rows arrive (the same rule as the file panels', see `keep`).
struct Before {
    /// Names in the order shown.
    names: Vec<OsString>,
    cursor: usize,
    top: usize,
}

pub struct DuPane {
    source: Source,
    /// The folder shown.
    pub root: PathBuf,
    /// Where the pane was opened: it does not go above.
    start: PathBuf,
    rows: Vec<Row>,
    /// Indexes into `rows`, biggest first.
    order: Vec<usize>,
    /// A position in `order`.
    cursor: usize,
    top: usize,
    /// Rows the last drawing showed (what PageUp / PageDown move by).
    page: usize,
    /// Put the cursor on this name when the rows arrive.
    keep: Option<OsString>,
    scan: Option<Scan>,
    running: bool,
    error: Option<String>,
    /// Entries of the folder itself that could not be read.
    root_errors: u32,
    /// The order is older than the sizes.
    needs_sort: bool,
    last_sort: Instant,
    /// The order follows growing sizes at most this often.
    sort_every: Duration,
    /// Where the cursor was when a refresh began (see [`Before`]).
    before: Option<Before>,
    /// The scroll to give the new rows: (cursor, top) before the refresh.
    rescroll: Option<(usize, usize)>,
    /// Scans that were dropped, whose threads may still run (stuck on a
    /// mount that does not answer).
    lingering: Vec<(std::sync::Weak<()>, Instant)>,
    /// A new scan was refused: an earlier one is stuck.
    stuck: bool,
    /// Count threads alive, shared with whoever else counts.
    threads: CountThreads,
    /// A new scan was refused: as many as may run are running.
    capped: bool,
    /// What was refused for that; the latest folder asked for wins.
    queued: Option<Queued>,
    /// Added to the clock (tests).
    #[cfg(test)]
    skew: Duration,
    /// New runs come from here (tests feed them).
    #[cfg(test)]
    make_scan: Option<Box<dyn FnMut(PathBuf) -> Scan>>,
    /// Full screen asked for (a narrow window shows it full anyway).
    pub full: bool,
}

impl DuPane {
    /// Count the children of `root` on a new worker thread.
    pub fn open(root: PathBuf, threads: CountThreads) -> Self {
        Self::open_with(root, threads, Scan::spawn)
    }

    /// [`DuPane::open`], with what starts the count (tests give their own).
    pub(crate) fn open_with(
        root: PathBuf,
        threads: CountThreads,
        start: impl FnOnce(PathBuf) -> Scan,
    ) -> Self {
        if threads.full() {
            let mut pane = Self::with_scan(root, Scan::detached(crate::du::channel().1));
            pane.threads = threads;
            (pane.scan, pane.running) = (None, false);
            (pane.capped, pane.queued) = (true, Some(Queued::Refresh));
            return pane;
        }
        let scan = start(root.clone());
        threads.add(scan.live());
        let mut pane = Self::with_scan(root, scan);
        pane.threads = threads;
        pane
    }

    /// Count the children of `root` on the server of `session`.
    pub fn open_remote(session: Arc<RemoteSession>, root: PathBuf) -> Self {
        let scan = crate::du_remote::spawn(Arc::clone(&session), root.clone());
        let mut pane = Self::with_scan(root, scan);
        pane.source = Source::Remote(session);
        pane
    }

    /// The server the folder is on (`None`: this computer).
    pub fn session(&self) -> Option<&Arc<RemoteSession>> {
        match &self.source {
            Source::Local => None,
            Source::Remote(s) => Some(s),
        }
    }

    /// A new run over `root` where this pane's folders are.
    fn scan_of(&mut self, root: PathBuf) -> Scan {
        #[cfg(test)]
        if let Some(make) = self.make_scan.as_mut() {
            return make(root);
        }
        match &self.source {
            Source::Local => Scan::spawn(root),
            Source::Remote(s) => crate::du_remote::spawn(Arc::clone(s), root),
        }
    }

    pub fn with_scan(root: PathBuf, scan: Scan) -> Self {
        Self {
            source: Source::Local,
            start: root.clone(),
            root,
            rows: Vec::new(),
            order: Vec::new(),
            cursor: 0,
            top: 0,
            page: 10,
            keep: None,
            before: None,
            rescroll: None,
            lingering: Vec::new(),
            stuck: false,
            threads: CountThreads::default(),
            capped: false,
            queued: None,
            #[cfg(test)]
            skew: Duration::ZERO,
            #[cfg(test)]
            make_scan: None,
            scan: Some(scan),
            running: true,
            error: None,
            root_errors: 0,
            needs_sort: false,
            last_sort: Instant::now(),
            sort_every: SORT_EVERY,
            full: false,
        }
    }

    /// Take what the worker has sent; true when something visible changed.
    pub fn tick(&mut self) -> bool {
        let mut changed = false;
        if (self.capped || self.queued.is_some()) && !self.threads.full() {
            changed = std::mem::take(&mut self.capped);
            if self.queued.is_some() && self.stuck_scans() >= MAX_STUCK {
                // it stays queued; say why once
                changed |= !std::mem::replace(&mut self.stuck, true);
            } else {
                self.run_queued();
                changed = true;
            }
        }
        let Some(scan) = self.scan.take() else {
            return changed;
        };
        let start = Instant::now();
        let mut sort_now = false;
        loop {
            match scan.rx.try_recv() {
                Ok(msg) => {
                    changed = true;
                    match &msg {
                        Msg::End { error, .. } => {
                            self.running = false;
                            self.error = error.clone();
                            sort_now = true;
                        }
                        Msg::Listed(list) => {
                            self.root_errors = 0;
                            sort_now = true;
                            self.settle_cursor(list);
                        }
                        Msg::Unreadable(n) => self.root_errors = *n,
                        Msg::Size { .. } => self.needs_sort = true,
                        Msg::Skipped { .. } => {}
                    }
                    du::apply_owned(&mut self.rows, msg);
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    // a worker that ended without saying so: what is shown
                    // is not the whole
                    if self.running {
                        self.running = false;
                        self.error = Some(t("중단됨", "interrupted").into());
                        changed = true;
                        sort_now = true;
                    }
                    break;
                }
            }
            if start.elapsed() >= TICK_BUDGET {
                break;
            }
        }
        self.scan = Some(scan);
        // a listing and an end are ordered at once; growing sizes now and
        // then, so a folder of 100k entries is not sorted on every tick
        if sort_now || (self.needs_sort && self.last_sort.elapsed() >= self.sort_every) {
            changed |= self.needs_sort;
            self.resort();
            if let Some((cursor, top)) = self.rescroll.take() {
                self.top = crate::keep::scroll(cursor, top, self.cursor);
            }
        }
        changed
    }

    /// A refresh's listing has arrived: it has every entry of the folder
    /// (only the sizes of folders follow), so the cursor can be placed for
    /// good with the file panels' rule: the entry it was on, else the next
    /// one below in the old order that is still there, else the nearest
    /// above. Placed on the name, it then stays on it while sizes reorder.
    fn settle_cursor(&mut self, list: &[Row]) {
        let Some(before) = self.before.take() else {
            return;
        };
        let old: Vec<&std::ffi::OsStr> = before.names.iter().map(OsString::as_os_str).collect();
        let new: Vec<&std::ffi::OsStr> = list.iter().map(|r| r.name.as_os_str()).collect();
        if new.is_empty() {
            return;
        }
        if self.cursor != before.cursor {
            // the user chose another row meanwhile: that choice stays (by
            // name; if that entry is gone too, the rows' own order decides)
            let chosen = self.selected().map(|r| r.name.clone());
            self.keep = chosen.filter(|n| new.contains(&n.as_os_str()));
            if self.keep.is_some() {
                return;
            }
            let at = crate::keep::cursor(&old, self.cursor, &new, 0);
            self.keep = Some(new[at].to_os_string());
            return;
        }
        let at = crate::keep::cursor(&old, before.cursor, &new, 0);
        self.keep = Some(new[at].to_os_string());
        self.rescroll = Some((before.cursor, before.top));
    }

    /// Order the rows again; the cursor stays on its name.
    fn resort(&mut self) {
        let want = match (&self.keep, self.rows.is_empty()) {
            (Some(_), false) => self.keep.take(),
            _ => self.selected().map(|r| r.name.clone()),
        };
        self.needs_sort = false;
        self.last_sort = Instant::now();
        self.order = du::sort_order(&self.rows);
        self.cursor = want
            .and_then(|n| self.order.iter().position(|&i| self.rows[i].name == n))
            .unwrap_or(self.cursor)
            .min(self.order.len().saturating_sub(1));
    }

    /// Esc leaves a folder gone into (not while its count is refused: the
    /// window must not be stuck).
    pub fn inside(&self) -> bool {
        self.root != self.start && self.queued.is_none()
    }

    pub fn key(&mut self, key: KeyEvent, km: &Keymap) -> Outcome {
        let plain = key.modifiers == KeyModifiers::NONE;
        // a symbol may come with Shift
        let chordless = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        // Esc is "cancel a job" in the panel's table: here it closes
        if plain && key.code == KeyCode::Char('f') {
            self.full = !self.full;
            return Outcome::None;
        }
        let action = if plain && key.code == KeyCode::Esc {
            Some(Action::Cancel)
        } else {
            km.lookup(Context::Panel, &key)
        };
        match action {
            Some(Action::CursorUp) => self.move_by(-1),
            Some(Action::CursorDown) => self.move_by(1),
            Some(Action::PageUp) => self.move_by(-(self.page.max(1) as isize)),
            Some(Action::PageDown) => self.move_by(self.page.max(1) as isize),
            Some(Action::Home) => self.cursor = 0,
            Some(Action::End) => self.cursor = self.order.len().saturating_sub(1),
            Some(Action::Enter) => {
                return match self.selected() {
                    Some(r) if r.kind == Kind::Dir => {
                        self.descend();
                        Outcome::None
                    }
                    _ => self.jump(),
                };
            }
            Some(Action::Edit) => return self.jump(),
            Some(Action::Parent) => self.parent(),
            // a folder gone into is left first (not while its count is
            // refused: the window must not be stuck)
            Some(Action::Cancel) if self.inside() => {
                self.parent();
            }
            Some(Action::Cancel | Action::Quit | Action::DiskUsage) => return Outcome::Close,
            Some(Action::Delete) => {
                return self.selected_path().map_or(Outcome::None, Outcome::Delete);
            }
            // (the letters every pane has: docs/keys.md)
            _ if plain && key.code == KeyCode::Char('o') => return self.jump(),
            _ if plain && key.code == KeyCode::Char('q') => return Outcome::Close,
            _ if plain && key.code == KeyCode::Char('r') => self.refresh(),
            // plain ways to F8, where function keys do not arrive
            _ if chordless && matches!(key.code, KeyCode::Char('d' | '!')) => {
                return self.selected_path().map_or(Outcome::None, Outcome::Delete);
            }
            _ => {}
        }
        Outcome::None
    }

    fn jump(&self) -> Outcome {
        self.selected_path().map_or(Outcome::None, Outcome::Jump)
    }

    fn move_by(&mut self, d: isize) {
        let last = self.order.len().saturating_sub(1);
        self.cursor = self.cursor.saturating_add_signed(d).min(last);
    }

    /// Count the folder under the cursor.
    fn descend(&mut self) {
        if let Some(path) = self.selected_path() {
            self.begin(path, None);
        }
    }

    /// Count the folder above, unless this is where the pane started.
    fn parent(&mut self) {
        if self.root == self.start {
            return;
        }
        if let Some(up) = self.root.parent().map(PathBuf::from) {
            let came_from = self.root.file_name().map(OsString::from);
            self.begin(up, came_from);
        }
    }

    /// Start what was queued; a move that is refused stays queued.
    fn run_queued(&mut self) {
        match self.queued.take() {
            Some(Queued::Refresh) => self.refresh(),
            Some(Queued::Move(root, keep)) if self.may_start() => self.enter(root, keep),
            refused => self.queued = refused,
        }
    }

    /// Go to another folder, if a count of it may start.
    fn begin(&mut self, root: PathBuf, keep: Option<OsString>) {
        if !self.may_start() {
            // over the cap it waits; a stuck folder is refused, as said,
            // and what was asked for before it is dropped
            self.queued = self.capped.then_some(Queued::Move(root, keep));
            return;
        }
        self.enter(root, keep);
    }

    /// A new folder: the old rows go, the old worker stops.
    fn enter(&mut self, root: PathBuf, keep: Option<OsString>) {
        self.queued = None;
        let scan = self.scan_of(root.clone());
        self.replace_scan(scan);
        self.before = None;
        self.rescroll = None;
        self.root = root;
        self.rows.clear();
        self.order.clear();
        self.cursor = 0;
        self.top = 0;
        self.keep = keep;
        self.running = true;
        self.error = None;
        self.root_errors = 0;
    }

    /// Dropped scans whose threads still run after [`STUCK_AFTER`] (a
    /// scan just cancelled needs a moment to wind down: that is no sign of
    /// a folder that does not answer).
    fn stuck_scans(&self) -> usize {
        #[cfg(test)]
        let now = Instant::now() + self.skew;
        #[cfg(not(test))]
        let now = Instant::now();
        self.lingering
            .iter()
            .filter(|(w, since)| {
                w.strong_count() > 0 && now.saturating_duration_since(*since) >= STUCK_AFTER
            })
            .count()
    }

    /// A new scan may start; else say why not (what is shown stays, and
    /// the title says it until a scan starts).
    fn may_start(&mut self) -> bool {
        self.stuck = self.stuck_scans() >= MAX_STUCK;
        self.capped = !self.stuck && self.threads.full();
        !(self.stuck || self.capped)
    }

    /// `new` is the pane's scan; the old one is cancelled, and remembered
    /// while its thread runs.
    fn replace_scan(&mut self, new: Scan) {
        self.threads.add(new.live());
        if let Some(old) = self.scan.replace(new)
            && old.thread_runs()
        {
            self.lingering.push((old.live(), Instant::now()));
        }
        self.lingering.retain(|(w, _)| w.strong_count() > 0);
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub fn selected(&self) -> Option<&Row> {
        self.order.get(self.cursor).and_then(|&i| self.rows.get(i))
    }

    pub fn selected_path(&self) -> Option<PathBuf> {
        self.selected().map(|r| self.root.join(&r.name))
    }

    pub fn total(&self) -> u64 {
        self.rows.iter().map(|r| r.size).sum()
    }

    pub fn running(&self) -> bool {
        self.running
    }

    /// Count the same folder again (after a delete or a move). The rows
    /// stay on screen until the new ones are listed.
    ///
    /// The cursor is placed when the new listing arrives: see
    /// [`Self::settle_cursor`].
    pub fn refresh(&mut self) {
        // a folder still asked for is counted afresh anyway
        if matches!(self.queued, Some(Queued::Move(..))) {
            return self.run_queued();
        }
        if !self.may_start() {
            // what already waits stays asked for
            if self.capped {
                self.queued = Some(Queued::Refresh);
            }
            return;
        }
        self.queued = None;
        self.keep = self.selected().map(|r| r.name.clone());
        self.before = (!self.order.is_empty()).then(|| Before {
            names: self
                .order
                .iter()
                .map(|&i| self.rows[i].name.clone())
                .collect(),
            cursor: self.cursor,
            top: self.top,
        });
        self.rescroll = None;
        let scan = self.scan_of(self.root.clone());
        self.replace_scan(scan);
        self.running = true;
        self.error = None;
        self.root_errors = 0;
    }
}

/// The key hint for the footer, from the live keymap: spelled out where it
/// fits in `width` columns, else closer together.
/// `inside`: a folder below the one it opened on, which Esc leaves.
pub fn hint(km: &Keymap, width: usize, inside: bool) -> String {
    let key = |a: Action| {
        if a == Action::Cancel {
            // the panel's table has Esc for jobs; here it closes
            return "Esc".to_string();
        }
        km.keys_for(Context::Panel, a)
            .first()
            .map(ToString::to_string)
            .unwrap_or_default()
    };
    // the plain keys for the two F keys
    let key = |a: Action| match (a, key(a)) {
        (Action::Delete, _) => "d".to_string(),
        (Action::View, _) => "f".to_string(),
        (_, k) => k,
    };
    let items = [
        (Action::Enter, t("하위", "into")),
        (Action::Parent, t("상위", "up")),
        (Action::Edit, t("이동", "go")),
        (Action::Delete, t("삭제", "del")),
        (Action::View, t("전체", "full")),
        (
            Action::Cancel,
            if inside {
                t("위로", "up")
            } else {
                t("닫기", "close")
            },
        ),
    ]
    .map(|(a, what)| (key(a), what));
    let long = items
        .iter()
        .map(|(k, what)| format!("{k} {what}"))
        .collect::<Vec<_>>()
        .join(" · ");
    if long.width() <= width {
        return long;
    }
    // too narrow: how to leave matters more than how to look around
    let mut short = String::new();
    for drop in [&[][..], &[2], &[1, 2], &[0, 1, 2], &[0, 1, 2, 3]] {
        short = items
            .iter()
            .enumerate()
            .filter(|(i, _)| !drop.contains(i))
            .map(|(_, (k, what))| format!("{k}:{what}"))
            .collect::<Vec<_>>()
            .join(" ");
        if short.width() <= width {
            break;
        }
    }
    short
}

/// What the markers in the rows mean, for those on the screen now.
pub fn legend(rows: &[Row]) -> String {
    let what = [
        ('!', t("오류", "errors")),
        ('@', t("다른 장치", "other device")),
        ('=', t("이미 센 폴더", "seen before")),
        ('~', t("세는 중", "counting")),
    ];
    what.iter()
        .filter(|(m, _)| rows.iter().any(|r| marker_of(r) == *m))
        .map(|(m, w)| format!("{m} {w}"))
        .collect::<Vec<_>>()
        .join(" · ")
}

/// `!` something unreadable, `@` another device (not entered), `=` a folder
/// seen before (not entered again), `~` still counting.
fn marker_of(row: &Row) -> char {
    if row.errors > 0 {
        '!'
    } else if row.other_dev {
        '@'
    } else if row.dup {
        '='
    } else if !row.done {
        '~'
    } else {
        ' '
    }
}

/// One row as text, exactly `width` columns: marker, name, size, share, bar.
/// The marker is [`marker_of`]'s.
pub fn row_text(row: &Row, total: u64, max: u64, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let marker = marker_of(row);
    let bar_w = width.saturating_sub(30).min(12);
    let bar = if bar_w > 0 {
        format!(" {}", du::bar_text(row.size, max, bar_w))
    } else {
        String::new()
    };
    let mut label = sanitize(&row.name.to_string_lossy());
    if row.kind == Kind::Dir {
        label.push('/');
    }
    if row.errors > 0 {
        label.push_str(&format!(" !{}", row.errors));
    }
    let inside = u64::from(row.cloud) + u64::from(row.away);
    if inside > 0 {
        label.push_str(&crate::tr!(" (제외 {inside})", " ({inside} skipped)"));
    }
    let mut tail = format!(
        " {:>7} {:>6}{bar}",
        human_size(row.size),
        du::percent_text(row.size, total)
    );
    // left out: its size is not known, so none is shown (not even zero)
    if let Some(why) = row.skip {
        let note = match why {
            Skip::Cloud => t("클라우드 (제외)", "cloud (skipped)"),
            Skip::NotDownloaded => t("내려받지 않음 (제외)", "not downloaded (skipped)"),
        };
        let wide = tail.width().max(note.width() + 1);
        tail = fit_width(&format!(" {note}"), wide);
    }
    let room = width.saturating_sub(1 + tail.width());
    fit_width(&format!("{marker}{}{tail}", fit_width(&label, room)), width)
}

/// How many folders the count left out, when it did.
fn left_out_text(rows: &[Row]) -> Option<String> {
    let count = |why: Skip, inside: fn(&Row) -> u32| {
        rows.iter()
            .map(|r| u64::from(inside(r)) + u64::from(r.skip == Some(why)))
            .sum::<u64>()
    };
    let cloud = count(Skip::Cloud, |r| r.cloud);
    let away = count(Skip::NotDownloaded, |r| r.away);
    let mut parts = Vec::new();
    if cloud > 0 {
        parts.push(crate::tr!(
            "클라우드 폴더 {cloud}개 제외",
            "{cloud} cloud folders skipped"
        ));
    }
    if away > 0 {
        parts.push(crate::tr!(
            "내려받지 않은 폴더 {away}개 제외",
            "{away} folders not downloaded, skipped"
        ));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// The words when as many counts as may run are running.
pub(crate) fn full_text() -> String {
    crate::tr!(
        "끝나지 않은 계산이 너무 많음 (응답 없는 드라이브일 수 있음)",
        "too many counts are still running (a drive may not be answering)"
    )
}

/// The title's words when new counts are refused.
pub(crate) fn stuck_text() -> String {
    t(
        "이전 계산이 멈춰 있음 (응답 없는 폴더?)",
        "an earlier count is stuck (a folder that does not answer?)",
    )
    .into()
}

fn title_text(p: &DuPane, width: usize) -> String {
    let kind = if du::ALLOCATED {
        t("할당 크기", "allocated")
    } else {
        t("실제 크기", "apparent")
    };
    let progress = if p.stuck {
        stuck_text()
    } else if p.capped {
        full_text()
    } else if p.running {
        let dirs = p
            .rows
            .iter()
            .filter(|r| r.kind == Kind::Dir && !r.other_dev && r.skip.is_none());
        let all = dirs.clone().count();
        let done = dirs.filter(|r| r.done).count();
        format!("{} {done}/{all}", t("계산 중", "counting"))
    } else if let Some(e) = &p.error {
        sanitize(e)
    } else {
        t("완료", "done").to_string()
    };
    let unreadable = if p.root_errors > 0 {
        format!(" · !{}", p.root_errors)
    } else {
        String::new()
    };
    let rest = format!(
        " · {kind} · {}{unreadable} · {progress} ",
        human_size(p.total())
    );
    let label = t("디스크 사용량", "Disk usage");
    let room = width
        .saturating_sub(label.width() + rest.width() + 2)
        .max(8);
    let at = match &p.source {
        Source::Local => String::new(),
        Source::Remote(s) => format!("{}:", s.name),
    };
    let path = tail_width(
        &format!("{}{}", sanitize(&at), sanitize(&p.root.to_string_lossy())),
        room,
    );
    format!(" {label}: {path}{rest}")
}

pub fn render(frame: &mut Frame, area: Rect, pane: &mut DuPane, theme: &Theme, hint: &str) {
    let area = area.intersection(frame.area());
    if area.width == 0 || area.height == 0 {
        return;
    }
    let base = Style::default().fg(theme.fg).bg(theme.preview_bg);
    let border_style = Style::default()
        .fg(theme.border_active)
        .bg(theme.preview_bg)
        .add_modifier(Modifier::BOLD);
    let title = fit_width(
        &title_text(pane, usize::from(area.width).saturating_sub(2)),
        usize::from(area.width).saturating_sub(2),
    );
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(border_style)
        .title(title.trim_end().to_string())
        .style(base);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let w = usize::from(inner.width);
    // a line of its own for what was left out, above the keys
    let left_out = left_out_text(&pane.rows).filter(|_| inner.height > 2);
    let body = usize::from(inner.height).saturating_sub(1 + usize::from(left_out.is_some()));
    pane.page = body.max(1);
    // no empty rows while there are entries above
    pane.top = crate::keep::end_scroll(pane.top, pane.order.len(), body);
    // keep the cursor on the screen
    if pane.cursor < pane.top {
        pane.top = pane.cursor;
    } else if body > 0 && pane.cursor >= pane.top + body {
        pane.top = pane.cursor + 1 - body;
    }
    let list = spots::rows(inner, 0, body);
    spots::note_lines(list, pane.top, pane.cursor, pane.order.len());
    let total = pane.total();
    let max = pane.rows.iter().map(|r| r.size).max().unwrap_or(0);
    let mut lines: Vec<Line> = Vec::with_capacity(inner.height.into());
    for pos in pane.top..(pane.top + body).min(pane.order.len()) {
        let r = &pane.rows[pane.order[pos]];
        let style = if pos == pane.cursor {
            Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg)
        } else if r.kind == Kind::Dir {
            base.fg(theme.dir)
        } else {
            base
        };
        lines.push(Line::styled(row_text(r, total, max, w), style));
    }
    while lines.len() < body {
        lines.push(Line::styled(" ".repeat(w), base));
    }
    let bar = Style::default().fg(theme.status_fg).bg(theme.status_bg);
    if let Some(text) = left_out {
        lines.push(Line::styled(fit_width(&format!(" {text}"), w), base));
    }
    let legend = legend(&pane.rows);
    let foot = if legend.is_empty() {
        format!(" {hint}")
    } else {
        format!(" {hint} · {legend}")
    };
    lines.push(Line::styled(fit_width(&foot, w), bar));
    lines.truncate(inner.height.into());
    frame.render_widget(Paragraph::new(lines), inner);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coalesce;
    use crate::du::{Kind, Msg};
    use crate::i18n::{Lang, with_lang};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{KeyCode, KeyModifiers};
    use std::fs;
    use unicode_width::UnicodeWidthStr;

    fn km() -> Keymap {
        Keymap::preset("mdir").unwrap()
    }

    fn th() -> Theme {
        crate::theme::builtin("mdir").unwrap()
    }

    fn row(name: &str, kind: Kind, size: u64, done: bool) -> Row {
        Row {
            name: name.into(),
            kind,
            size,
            errors: 0,
            done,
            other_dev: false,
            dup: false,
            skip: None,
            cloud: 0,
            away: 0,
        }
    }

    /// A pane fed by the returned sender instead of a worker.
    fn fed(root: &str) -> (DuPane, coalesce::Sender<Msg>) {
        let (tx, rx) = crate::du::channel();
        let mut p = DuPane::with_scan(root.into(), Scan::detached(rx));
        p.sort_every = Duration::ZERO;
        (p, tx)
    }

    fn names(p: &DuPane) -> Vec<String> {
        p.order
            .iter()
            .map(|&i| p.rows[i].name.to_string_lossy().into_owned())
            .collect()
    }

    fn press(p: &mut DuPane, code: KeyCode) -> Outcome {
        p.key(KeyEvent::new(code, KeyModifiers::NONE), &km())
    }

    fn listed(p: &mut DuPane, tx: &coalesce::Sender<Msg>) {
        tx.send(Msg::Listed(vec![
            row("small", Kind::File, 10, true),
            row("dir", Kind::Dir, 100, false),
            row("한글 파일.bin", Kind::File, 50, true),
        ]))
        .unwrap();
        assert!(p.tick());
    }

    fn skipped(name: &str, why: Skip) -> Row {
        Row {
            skip: Some(why),
            ..row(name, Kind::Dir, 0, true)
        }
    }

    /// A folder with two cloud folders and one not downloaded among its
    /// children, and some left out inside `work`.
    fn with_left_out() -> (DuPane, coalesce::Sender<Msg>) {
        let (mut p, tx) = fed("/x");
        tx.send(Msg::Listed(vec![
            skipped("OneDrive", Skip::Cloud),
            row("work", Kind::Dir, 4000, false),
            row("empty", Kind::Dir, 0, true),
            skipped("Dropbox", Skip::Cloud),
            skipped("old", Skip::NotDownloaded),
        ]))
        .unwrap();
        tx.send(Msg::Skipped {
            id: 1,
            cloud: 1,
            away: 2,
        })
        .unwrap();
        tx.send(Msg::Size {
            id: 1,
            size: 4000,
            errors: 0,
            done: true,
        })
        .unwrap();
        tx.send(Msg::End {
            cancelled: false,
            error: None,
        })
        .unwrap();
        p.tick();
        (p, tx)
    }

    #[test]
    fn what_was_left_out_comes_last_and_is_no_part_of_the_total() {
        let (p, _tx) = with_left_out();
        assert_eq!(names(&p), ["work", "empty", "Dropbox", "OneDrive", "old"]);
        assert_eq!(p.total(), 4000);
    }

    #[test]
    fn a_skipped_row_says_so_and_shows_no_size_share_or_bar() {
        for (lang, cloud, away) in [
            (Lang::Ko, "클라우드 (제외)", "내려받지 않음 (제외)"),
            (Lang::En, "cloud (skipped)", "not downloaded (skipped)"),
        ] {
            with_lang(lang, || {
                for width in [40, 58, 98] {
                    for (why, want) in [(Skip::Cloud, cloud), (Skip::NotDownloaded, away)] {
                        let text = row_text(&skipped("OneDrive - 회사", why), 4000, 4000, width);
                        assert_eq!(text.width(), width, "{text}");
                        assert!(text.contains(want), "{text}");
                        assert!(!text.contains('%') && !text.contains('░'), "{text}");
                        assert!(!text.contains("0B") && !text.contains(" 0 "), "{text}");
                        assert!(text.contains("OneDrive"), "{text}");
                    }
                }
            });
        }
    }

    #[test]
    fn a_folder_says_how_many_it_left_out_inside() {
        let inside = Row {
            cloud: 2,
            away: 1,
            ..row("work", Kind::Dir, 4000, true)
        };
        with_lang(Lang::En, || {
            let text = row_text(&inside, 4000, 4000, 70);
            assert!(text.contains("work/ (3 skipped)"), "{text}");
        });
        with_lang(Lang::Ko, || {
            let text = row_text(&inside, 4000, 4000, 70);
            assert!(text.contains("work/ (제외 3)"), "{text}");
        });
    }

    #[test]
    fn the_pane_says_how_many_folders_were_left_out() {
        for (lang, cloud, away) in [
            (
                Lang::Ko,
                "클라우드 폴더 3개 제외",
                "내려받지 않은 폴더 3개 제외",
            ),
            (
                Lang::En,
                "3 cloud folders skipped",
                "3 folders not downloaded",
            ),
        ] {
            with_lang(lang, || {
                let (mut p, _tx) = with_left_out();
                let screen = draw(&mut p, 80, 12);
                assert!(screen.contains(cloud), "{screen}");
                assert!(screen.contains(away), "{screen}");
                assert!(screen.contains("Esc close"), "the hint stays: {screen}");
                assert_eq!(p.page, 8, "a line of the rows is used for it");
            });
        }
        // nothing left out: no line for it
        let (mut p, tx) = fed("/x");
        listed(&mut p, &tx);
        draw(&mut p, 80, 12);
        assert_eq!(p.page, 9);
    }

    #[test]
    fn enter_counts_a_skipped_folder_by_itself() {
        let (mut p, tx) = fed("/x");
        let runs: Senders = Default::default();
        let sink = runs.clone();
        p.make_scan = Some(Box::new(move |root| {
            assert_eq!(root, PathBuf::from("/x/OneDrive"));
            let (tx, rx) = crate::du::channel();
            sink.borrow_mut().push(tx);
            Scan::detached(rx)
        }));
        tx.send(Msg::Listed(vec![skipped("OneDrive", Skip::Cloud)]))
            .unwrap();
        p.tick();
        press(&mut p, KeyCode::Enter);
        assert_eq!(runs.borrow().len(), 1);
    }

    /// A real folder, a real worker: wait until it ends.
    fn settle(p: &mut DuPane) {
        let start = Instant::now();
        while p.running() {
            p.tick();
            assert!(start.elapsed() < Duration::from_secs(20), "no end");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn tree() -> (tempfile::TempDir, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let r = t.path().canonicalize().unwrap();
        fs::create_dir_all(r.join("big/inner")).unwrap();
        fs::write(r.join("big/inner/f"), vec![b'x'; 200_000]).unwrap();
        fs::write(r.join("big/g"), vec![b'x'; 100_000]).unwrap();
        fs::create_dir(r.join("small")).unwrap();
        fs::write(r.join("it's a file.txt"), "x").unwrap();
        (t, r)
    }

    #[test]
    fn rows_appear_as_results_come_in_and_the_cursor_stays_on_its_name() {
        let (mut p, tx) = fed("/x");
        assert!(p.running() && p.rows().is_empty());
        listed(&mut p, &tx);
        assert_eq!(names(&p), ["dir", "한글 파일.bin", "small"]);
        press(&mut p, KeyCode::Down);
        assert_eq!(p.selected().unwrap().name, "한글 파일.bin");
        // the folder grows past everything: the order changes, the cursor not
        tx.send(Msg::Size {
            id: 2,
            size: 500,
            errors: 0,
            done: false,
        })
        .unwrap();
        assert!(p.tick());
        // id 2 is "한글 파일.bin" (a file, done): sizes of done rows stay
        assert_eq!(names(&p), ["dir", "한글 파일.bin", "small"]);
        tx.send(Msg::Size {
            id: 1,
            size: 20,
            errors: 0,
            done: true,
        })
        .unwrap();
        tx.send(Msg::Size {
            id: 0,
            size: 10,
            errors: 0,
            done: true,
        })
        .unwrap();
        assert!(p.tick());
        assert_eq!(names(&p), ["dir", "한글 파일.bin", "small"]);
        assert_eq!(p.total(), 100 + 50 + 10);
        // a growing folder passes the others
        let (mut p, tx) = fed("/x");
        tx.send(Msg::Listed(vec![
            row("a", Kind::Dir, 1, false),
            row("b", Kind::File, 50, true),
        ]))
        .unwrap();
        p.tick();
        assert_eq!(names(&p), ["b", "a"]);
        press(&mut p, KeyCode::End);
        assert_eq!(p.selected().unwrap().name, "a");
        tx.send(Msg::Size {
            id: 0,
            size: 500,
            errors: 0,
            done: false,
        })
        .unwrap();
        p.tick();
        assert_eq!(names(&p), ["a", "b"], "it passed the other one");
        assert_eq!(p.selected().unwrap().name, "a", "the cursor went with it");
        assert_eq!(p.cursor, 0);
    }

    #[test]
    fn the_run_ends_with_its_end_message_and_an_error_is_kept() {
        let (mut p, tx) = fed("/x");
        listed(&mut p, &tx);
        assert!(p.running());
        tx.send(Msg::End {
            cancelled: false,
            error: None,
        })
        .unwrap();
        assert!(p.tick());
        assert!(!p.running());
        let (mut p, tx) = fed("/x");
        tx.send(Msg::End {
            cancelled: false,
            error: Some("denied".into()),
        })
        .unwrap();
        p.tick();
        assert!(!p.running());
        assert_eq!(p.error.as_deref(), Some("denied"));
    }

    #[test]
    fn a_worker_that_dies_without_an_end_is_interrupted_not_done() {
        let (mut p, tx) = fed("/x");
        listed(&mut p, &tx);
        drop(tx);
        assert!(p.tick());
        assert!(!p.running());
        assert!(p.error.is_some());
        let title = title_text(&p, 100);
        assert!(title.contains(t("중단됨", "interrupted")), "{title}");
        assert!(!title.contains(t("완료", "done")), "{title}");
        // an end that did come is not an interruption
        let (mut p, tx) = fed("/x");
        tx.send(Msg::End {
            cancelled: false,
            error: None,
        })
        .unwrap();
        drop(tx);
        p.tick();
        assert!(p.error.is_none());
    }

    #[test]
    fn growing_sizes_reorder_the_rows_at_most_every_so_often() {
        let (mut p, tx) = fed("/x");
        p.sort_every = Duration::from_secs(3600);
        tx.send(Msg::Listed(vec![
            row("a", Kind::Dir, 1, false),
            row("b", Kind::File, 50, true),
        ]))
        .unwrap();
        p.tick();
        assert_eq!(names(&p), ["b", "a"], "a listing is ordered at once");
        tx.send(Msg::Size {
            id: 0,
            size: 500,
            errors: 0,
            done: false,
        })
        .unwrap();
        assert!(p.tick(), "the size shows");
        assert_eq!(p.rows()[0].size, 500);
        assert_eq!(names(&p), ["b", "a"], "the order waits");
        p.sort_every = Duration::ZERO;
        assert!(
            p.tick(),
            "and comes when its time has come, with no message"
        );
        assert_eq!(names(&p), ["a", "b"]);
        // the end orders at once
        let (mut p, tx) = fed("/x");
        p.sort_every = Duration::from_secs(3600);
        tx.send(Msg::Listed(vec![
            row("a", Kind::Dir, 1, false),
            row("b", Kind::File, 50, true),
        ]))
        .unwrap();
        tx.send(Msg::Size {
            id: 0,
            size: 500,
            errors: 0,
            done: true,
        })
        .unwrap();
        tx.send(Msg::End {
            cancelled: false,
            error: None,
        })
        .unwrap();
        p.tick();
        assert_eq!(names(&p), ["a", "b"]);
    }

    #[test]
    fn unreadable_entries_of_the_folder_itself_show_in_the_title() {
        let (mut p, tx) = fed("/x");
        listed(&mut p, &tx);
        assert!(!title_text(&p, 100).contains('!'));
        tx.send(Msg::Unreadable(2)).unwrap();
        assert!(p.tick());
        assert!(
            title_text(&p, 100).contains("!2"),
            "{}",
            title_text(&p, 100)
        );
    }

    #[test]
    fn a_new_run_forgets_the_unreadable_count_of_the_old_one() {
        let (mut p, tx) = fed("/x");
        listed(&mut p, &tx);
        tx.send(Msg::Unreadable(2)).unwrap();
        p.tick();
        assert!(title_text(&p, 100).contains("!2"));
        p.refresh();
        assert!(!title_text(&p, 100).contains("!2"), "refresh");
        let (mut p, tx) = fed("/x");
        tx.send(Msg::Unreadable(3)).unwrap();
        p.tick();
        assert!(title_text(&p, 100).contains("!3"));
        p.begin(PathBuf::from("/nonexistent-hdir-test"), None);
        assert!(!title_text(&p, 100).contains("!3"), "begin");
    }

    #[test]
    fn a_folder_seen_before_is_marked_so_it_does_not_look_empty() {
        let dup = Row {
            dup: true,
            skip: None,
            cloud: 0,
            away: 0,
            ..row("again", Kind::Dir, 0, true)
        };
        let t = row_text(&dup, 100, 100, 40);
        assert!(t.starts_with('=') && t.contains("again/"), "{t}");
        // a real problem outranks it
        let bad = Row {
            errors: 1,
            ..dup.clone()
        };
        assert!(row_text(&bad, 100, 100, 40).starts_with('!'));
        assert_eq!(legend(&[row("a", Kind::File, 1, true)]), "");
        let l = legend(&[
            dup,
            Row {
                other_dev: true,
                ..row("m", Kind::Dir, 1, true)
            },
        ]);
        assert!(
            l.contains('=') && l.contains('@') && !l.contains('!'),
            "{l}"
        );
        let l = legend(&[bad, row("c", Kind::Dir, 1, false)]);
        assert!(l.contains('!') && l.contains('~'), "{l}");
    }

    #[test]
    fn the_footer_carries_the_legend_of_the_markers_on_screen() {
        let (mut p, tx) = fed("/data");
        tx.send(Msg::Listed(vec![
            Row {
                dup: true,
                skip: None,
                cloud: 0,
                away: 0,
                ..row("again", Kind::Dir, 0, true)
            },
            row("f", Kind::File, 5, true),
        ]))
        .unwrap();
        p.tick();
        let s = draw(&mut p, 80, 6);
        let last = s.lines().nth(4).unwrap();
        assert!(last.contains("="), "{s}");
    }

    #[test]
    fn the_cursor_keys_move_and_stop_at_the_ends() {
        let (mut p, tx) = fed("/x");
        listed(&mut p, &tx);
        assert_eq!(p.cursor, 0);
        press(&mut p, KeyCode::Up);
        assert_eq!(p.cursor, 0);
        press(&mut p, KeyCode::Down);
        press(&mut p, KeyCode::Down);
        press(&mut p, KeyCode::Down);
        assert_eq!(p.cursor, 2);
        press(&mut p, KeyCode::Home);
        assert_eq!(p.cursor, 0);
        press(&mut p, KeyCode::End);
        assert_eq!(p.cursor, 2);
        p.page = 2;
        press(&mut p, KeyCode::PageUp);
        assert_eq!(p.cursor, 0);
        press(&mut p, KeyCode::PageDown);
        assert_eq!(p.cursor, 2);
    }

    #[test]
    fn enter_on_a_folder_counts_it_and_backspace_returns_but_not_above_the_start() {
        let (_t, r) = tree();
        let mut p = DuPane::open(r.clone(), CountThreads::default());
        settle(&mut p);
        assert_eq!(names(&p)[0], "big", "the biggest first");
        // the cursor stays on the name it had when the rows came, which
        // depends on timing: go to the top first
        press(&mut p, KeyCode::Home);
        assert_eq!(press(&mut p, KeyCode::Enter), Outcome::None);
        assert_eq!(p.root, r.join("big"));
        assert!(p.rows().is_empty() || p.running(), "counted anew");
        settle(&mut p);
        assert_eq!(names(&p), ["inner", "g"]);
        // same here: the cursor stays on whichever name was first in the
        // listing, before the sizes put "inner" on top
        press(&mut p, KeyCode::Home);
        press(&mut p, KeyCode::Enter);
        assert_eq!(p.root, r.join("big/inner"));
        settle(&mut p);
        press(&mut p, KeyCode::Backspace);
        assert_eq!(p.root, r.join("big"));
        settle(&mut p);
        assert_eq!(
            p.selected().unwrap().name,
            "inner",
            "back on where it came from"
        );
        press(&mut p, KeyCode::Backspace);
        settle(&mut p);
        assert_eq!(p.root, r);
        assert_eq!(press(&mut p, KeyCode::Backspace), Outcome::None);
        assert_eq!(p.root, r, "not above the start");
    }

    #[test]
    fn enter_on_a_file_and_the_jump_keys_ask_the_app_to_go_there() {
        let (_t, r) = tree();
        let mut p = DuPane::open(r.clone(), CountThreads::default());
        settle(&mut p);
        press(&mut p, KeyCode::Home);
        while p.selected().unwrap().name != "it's a file.txt" {
            press(&mut p, KeyCode::Down);
        }
        assert_eq!(
            press(&mut p, KeyCode::Enter),
            Outcome::Jump(r.join("it's a file.txt"))
        );
        press(&mut p, KeyCode::Home);
        for code in [KeyCode::F(4), KeyCode::Char('o')] {
            assert_eq!(
                press(&mut p, code),
                Outcome::Jump(r.join("big")),
                "{code:?}"
            );
        }
        assert_eq!(p.root, r, "a jump stays here");
    }

    #[test]
    fn escape_q_and_the_open_key_close_tab_does_nothing_and_f8_deletes_the_selection() {
        let (mut p, tx) = fed("/x");
        listed(&mut p, &tx);
        assert_eq!(press(&mut p, KeyCode::Esc), Outcome::Close);
        assert_eq!(press(&mut p, KeyCode::Char('q')), Outcome::Close);
        assert_eq!(
            p.key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::ALT), &km()),
            Outcome::Close
        );
        assert_eq!(press(&mut p, KeyCode::Tab), Outcome::None);
        for c in ['d', '!'] {
            assert_eq!(
                press(&mut p, KeyCode::Char(c)),
                Outcome::Delete(PathBuf::from("/x/dir"))
            );
        }
        assert_eq!(
            press(&mut p, KeyCode::F(8)),
            Outcome::Delete(PathBuf::from("/x/dir"))
        );
        press(&mut p, KeyCode::Char('f'));
        assert!(p.full);
        assert_eq!(press(&mut p, KeyCode::Esc), Outcome::Close);
        assert!(p.full, "Esc never changes the size");
        press(&mut p, KeyCode::F(3));
        assert!(p.full, "F3 is no size key here");
        assert_eq!(press(&mut p, KeyCode::Char('z')), Outcome::None);
    }

    #[test]
    fn the_vim_keys_move_too() {
        let vim = Keymap::preset("vim").unwrap();
        let (mut p, tx) = fed("/x");
        listed(&mut p, &tx);
        p.key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE), &vim);
        assert_eq!(p.cursor, 1);
        p.key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE), &vim);
        assert_eq!(p.cursor, 0);
    }

    #[test]
    fn rows_are_text_with_a_marker_name_size_share_and_bar() {
        let dir = row("sub", Kind::Dir, 2048, true);
        let t = row_text(&dir, 4096, 4096, 40);
        assert!(t.width() == 40, "{t:?} {}", t.width());
        assert!(
            t.contains("sub/") && t.contains("2.0K") && t.contains("50.0%"),
            "{t}"
        );
        assert!(t.contains('█') && t.contains('░'), "{t}");
        // counting: a marker, an error count, another device
        let busy = row_text(&row("sub", Kind::Dir, 10, false), 100, 100, 40);
        assert!(busy.starts_with('~'), "{busy}");
        let bad = Row {
            errors: 3,
            ..row("sub", Kind::Dir, 10, true)
        };
        let t = row_text(&bad, 100, 100, 40);
        assert!(t.starts_with('!') && t.contains("!3"), "{t}");
        let mount = Row {
            other_dev: true,
            ..row("mnt", Kind::Dir, 10, true)
        };
        assert!(row_text(&mount, 100, 100, 40).starts_with('@'));
        // a long name is cut, a narrow row has no bar
        let long = row(
            "가나다라마바사아자차카타파하".repeat(4).as_str(),
            Kind::File,
            1,
            true,
        );
        let t = row_text(&long, 10, 10, 30);
        assert_eq!(t.width(), 30, "{t}");
        assert!(!t.contains('█') && !t.contains('░'), "{t}");
        assert_eq!(row_text(&long, 10, 10, 0), "");
    }

    fn draw(p: &mut DuPane, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| render(f, f.area(), p, &th(), "Esc close"))
            .unwrap();
        let buf = t.backend().buffer().clone();
        (0..h)
            .map(|y| {
                let mut row = String::new();
                let mut x = 0;
                while x < w {
                    let sym = buf[(x, y)].symbol();
                    row.push_str(sym);
                    x += sym.width().max(1) as u16;
                }
                row
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn the_pane_draws_title_rows_bars_and_the_footer() {
        let (mut p, tx) = fed("/data");
        listed(&mut p, &tx);
        let s = draw(&mut p, 60, 8);
        let lines: Vec<&str> = s.lines().collect();
        assert!(lines[0].contains("/data"), "{s}");
        assert!(
            lines[0].contains(if cfg!(unix) { "할당" } else { "실제" })
                || lines[0].contains("llocated")
                || lines[0].contains("pparent"),
            "{s}"
        );
        assert!(lines[0].contains("0/1"), "progress while counting: {s}");
        assert!(
            lines[1].contains("dir/") && lines[1].contains("100B"),
            "{s}"
        );
        assert!(lines[1].contains("62.5%"), "{s}");
        assert!(lines[2].contains("한글 파일.bin"), "{s}");
        assert!(lines[3].contains("small"), "{s}");
        assert!(lines[1].contains('█'), "{s}");
        assert!(lines[6].contains("Esc close"), "the footer: {s}");
        // the cursor row is drawn in the cursor colours
        let mut t = Terminal::new(TestBackend::new(60, 8)).unwrap();
        t.draw(|f| render(f, f.area(), &mut p, &th(), "h")).unwrap();
        assert_eq!(t.backend().buffer()[(5, 1)].bg, th().cursor_bg);
        assert_ne!(t.backend().buffer()[(5, 2)].bg, th().cursor_bg);
    }

    #[test]
    fn the_pane_scrolls_to_keep_the_cursor_visible_and_survives_tiny_areas() {
        let (mut p, tx) = fed("/data");
        tx.send(Msg::Listed(
            (0..30)
                .map(|i| row(&format!("n{i:02}"), Kind::File, 1000 - i, true))
                .collect(),
        ))
        .unwrap();
        p.tick();
        press(&mut p, KeyCode::End);
        let s = draw(&mut p, 40, 8);
        assert!(s.contains("n29") && !s.contains("n00 "), "{s}");
        for (w, h) in [(0, 0), (1, 1), (3, 2), (10, 3)] {
            draw(&mut p, w, h);
        }
    }

    /// A pane whose new runs (a refresh, a descent) are fed by the returned
    /// senders, in the order they were started.
    type Senders = std::rc::Rc<std::cell::RefCell<Vec<coalesce::Sender<Msg>>>>;

    fn refreshable(root: &str) -> (DuPane, coalesce::Sender<Msg>, Senders) {
        let (mut p, tx) = fed(root);
        let runs: Senders = Default::default();
        let sink = runs.clone();
        p.make_scan = Some(Box::new(move |_| {
            let (tx, rx) = crate::du::channel();
            sink.borrow_mut().push(tx);
            Scan::detached(rx)
        }));
        (p, tx, runs)
    }

    fn files(sizes: &[(&str, u64)]) -> Msg {
        Msg::Listed(
            sizes
                .iter()
                .map(|&(n, s)| row(n, Kind::File, s, true))
                .collect(),
        )
    }

    fn here(p: &DuPane) -> String {
        p.selected().unwrap().name.to_string_lossy().into_owned()
    }

    /// Folders show only their own size when a run lists them: the order
    /// of the new rows is not the old one.
    fn mixed(names: &[&str]) -> Msg {
        Msg::Listed(
            names
                .iter()
                .map(|n| match *n {
                    "a" | "c" => row(n, Kind::Dir, 4, false),
                    "b" => row(n, Kind::File, 300, true),
                    _ => row(n, Kind::File, 100, true),
                })
                .collect(),
        )
    }

    #[test]
    fn after_a_delete_the_cursor_goes_to_the_next_row_below_in_the_old_order() {
        let (mut p, tx, runs) = refreshable("/x");
        tx.send(mixed(&["a", "b", "c", "d"])).unwrap();
        p.tick();
        // a (a folder, counted later) is still 4 here: the order is b d a c
        for (n, size) in [(0, 400), (2, 200)] {
            tx.send(Msg::Size {
                id: n,
                size,
                errors: 0,
                done: true,
            })
            .unwrap();
        }
        p.tick();
        assert_eq!(names(&p), ["a", "b", "c", "d"]);
        // the cursor stayed on b (it was first in the small order)
        assert_eq!(here(&p), "b");
        p.refresh();
        // b is gone; the run lists a, c, d with the folders small again
        runs.borrow()[0].send(mixed(&["a", "c", "d"])).unwrap();
        p.tick();
        assert_eq!(names(&p), ["d", "a", "c"]);
        assert_eq!(here(&p), "c", "the next one below b in the old order");
    }

    #[test]
    fn after_the_last_row_is_deleted_the_cursor_goes_to_the_one_above() {
        let (mut p, tx, runs) = refreshable("/x");
        tx.send(files(&[("a", 40), ("b", 30), ("c", 20), ("d", 10)]))
            .unwrap();
        p.tick();
        press(&mut p, KeyCode::End);
        p.refresh();
        runs.borrow()[0]
            .send(files(&[("a", 40), ("b", 30), ("c", 20)]))
            .unwrap();
        p.tick();
        assert_eq!(here(&p), "c");
    }

    #[test]
    fn an_entry_that_is_still_there_keeps_the_cursor_even_when_the_order_changes() {
        let (mut p, tx, runs) = refreshable("/x");
        tx.send(files(&[("a", 40), ("b", 30), ("c", 20)])).unwrap();
        p.tick();
        press(&mut p, KeyCode::Down);
        p.refresh();
        runs.borrow()[0]
            .send(files(&[("a", 5), ("b", 30), ("c", 20)]))
            .unwrap();
        p.tick();
        assert_eq!(here(&p), "b");
    }

    #[test]
    fn the_rows_stay_and_the_cursor_waits_until_the_run_has_listed_everything() {
        let (mut p, tx, runs) = refreshable("/x");
        tx.send(files(&[("a", 40), ("b", 30), ("c", 20)])).unwrap();
        p.tick();
        press(&mut p, KeyCode::Down);
        p.refresh();
        // a second refresh before the listing arrives changes nothing
        p.refresh();
        assert_eq!(here(&p), "b");
        assert_eq!(names(&p), ["a", "b", "c"]);
        // the first run was dropped: only the second one is heard
        runs.borrow()[1]
            .send(files(&[("a", 40), ("c", 20)]))
            .unwrap();
        p.tick();
        assert_eq!(here(&p), "c");
        assert_eq!(names(&p), ["a", "c"]);
    }

    #[test]
    fn the_cursor_keeps_its_screen_row_after_a_delete() {
        let (mut p, tx, runs) = refreshable("/x");
        let all: Vec<(String, u64)> = (0..40).map(|i| (format!("n{i:02}"), 1000 - i)).collect();
        let list = |skip: Option<usize>| {
            let v: Vec<(&str, u64)> = all
                .iter()
                .enumerate()
                .filter(|(i, _)| Some(*i) != skip)
                .map(|(_, (n, s))| (n.as_str(), *s))
                .collect();
            files(&v)
        };
        tx.send(list(None)).unwrap();
        p.tick();
        p.cursor = 25;
        p.top = 20; // the cursor is on the 6th screen row
        p.refresh();
        runs.borrow()[0].send(list(Some(25))).unwrap();
        p.tick();
        assert_eq!(here(&p), "n26");
        assert_eq!(p.cursor, 25);
        assert_eq!(p.top, 20, "the same screen row");
    }

    /// Scans that never end by themselves (their threads are held by the
    /// returned tokens); `starts` counts how many were made.
    type Held = std::rc::Rc<std::cell::RefCell<Vec<Arc<()>>>>;

    fn hanging(p: &mut DuPane) -> (Held, std::rc::Rc<std::cell::Cell<usize>>) {
        let held = Held::default();
        let sink = held.clone();
        let starts = std::rc::Rc::new(std::cell::Cell::new(0));
        let n = starts.clone();
        p.make_scan = Some(Box::new(move |_| {
            n.set(n.get() + 1);
            let token = Arc::new(());
            let (_tx, rx) = crate::du::channel();
            let scan = Scan::detached(rx).held_by(&token);
            sink.borrow_mut().push(token);
            scan
        }));
        (held, starts)
    }

    /// Panes over a folder that does not answer, sharing `threads`.
    fn dead_pane(threads: &CountThreads, held: &Held) -> DuPane {
        DuPane::open_with("/dead".into(), threads.clone(), |_| {
            let token = Arc::new(());
            let (_tx, rx) = crate::du::channel();
            let scan = Scan::detached(rx).held_by(&token);
            held.borrow_mut().push(token);
            scan
        })
    }

    #[test]
    fn closing_and_opening_again_starts_no_more_threads_than_the_cap() {
        for (lang, want) in [
            (
                Lang::Ko,
                "끝나지 않은 계산이 너무 많음 (응답 없는 드라이브일 수 있음)",
            ),
            (
                Lang::En,
                "too many counts are still running (a drive may not be answering)",
            ),
        ] {
            with_lang(lang, || {
                let threads = CountThreads::default();
                let held = Held::default();
                for _ in 0..10 {
                    drop(dead_pane(&threads, &held));
                }
                assert_eq!(held.borrow().len(), MAX_LIVE);
                let mut p = dead_pane(&threads, &held);
                assert_eq!(held.borrow().len(), MAX_LIVE);
                assert!(!p.running());
                let title = title_text(&p, 120);
                assert!(title.contains(want), "{title}");
                // one of them ends: the waiting pane counts
                let (more, starts) = hanging(&mut p);
                p.tick();
                assert_eq!(starts.get(), 0, "still full");
                held.borrow_mut().remove(0);
                assert!(p.tick());
                assert_eq!(starts.get(), 1);
                assert!(!title_text(&p, 120).contains(want));
                p.tick();
                assert_eq!(starts.get(), 1, "once");
                drop(more);
            });
        }
    }

    #[test]
    fn r_counts_the_folder_again() {
        let (mut p, tx, runs) = refreshable("/x");
        listed(&mut p, &tx);
        assert_eq!(press(&mut p, KeyCode::Char('r')), Outcome::None);
        assert_eq!(runs.borrow().len(), 1);
    }

    #[test]
    fn a_refresh_refused_at_the_cap_runs_once_a_thread_ends() {
        let (mut p, tx, _runs) = refreshable("/x");
        tx.send(files(&[("a", 40), ("b", 30)])).unwrap();
        p.tick();
        let (held, starts) = hanging(&mut p);
        for _ in 0..MAX_LIVE + 3 {
            p.refresh();
        }
        assert_eq!(starts.get(), MAX_LIVE);
        assert!(!p.stuck, "none is old enough for that");
        held.borrow_mut().remove(0);
        p.tick();
        assert_eq!(starts.get(), MAX_LIVE + 1);
        assert!(!title_text(&p, 120).contains(&full_text()));
    }

    #[test]
    fn quick_refreshes_are_not_refused_while_cancelled_scans_wind_down() {
        let (mut p, tx, _runs) = refreshable("/x");
        tx.send(files(&[("a", 40), ("b", 30)])).unwrap();
        p.tick();
        let (held, starts) = hanging(&mut p);
        for _ in 0..6 {
            p.refresh();
        }
        assert_eq!(starts.get(), MAX_LIVE, "none was cancelled for long");
        assert!(!p.stuck);
        // the ones over the cap are not lost
        held.borrow_mut().remove(0);
        p.tick();
        assert_eq!(starts.get(), MAX_LIVE + 1);
    }

    /// A pane over `/x` with the folders `a` and `b`, and as many hanging
    /// scans as may run.
    fn full_pane() -> (DuPane, Held) {
        let (mut p, tx, _runs) = refreshable("/x");
        tx.send(Msg::Listed(vec![
            row("a", Kind::Dir, 40, true),
            row("b", Kind::Dir, 30, true),
        ]))
        .unwrap();
        p.tick();
        let (held, _starts) = hanging(&mut p);
        for _ in 0..MAX_LIVE {
            p.refresh();
        }
        (p, held)
    }

    #[test]
    fn moves_refused_at_the_cap_end_in_the_last_folder_asked_for() {
        let (mut p, held) = full_pane();
        press(&mut p, KeyCode::Enter);
        press(&mut p, KeyCode::Down);
        press(&mut p, KeyCode::Enter);
        assert_eq!(p.root, PathBuf::from("/x"), "not yet");
        assert!(title_text(&p, 120).contains(&full_text()));
        // a job that changed the disk does not drop the move
        p.refresh();
        held.borrow_mut().remove(0);
        p.tick();
        assert_eq!(p.root, PathBuf::from("/x/b"));
        assert!(!title_text(&p, 120).contains(&full_text()));
    }

    #[test]
    fn a_refresh_after_room_was_made_still_goes_to_the_folder_asked_for() {
        let (mut p, held) = full_pane();
        press(&mut p, KeyCode::Enter);
        held.borrow_mut().remove(0);
        p.refresh();
        assert_eq!(p.root, PathBuf::from("/x/a"));
    }

    #[test]
    fn a_queued_move_survives_a_refresh_refused_for_stuck_scans() {
        let (mut p, held) = full_pane();
        press(&mut p, KeyCode::Down);
        press(&mut p, KeyCode::Enter);
        // two of the cancelled scans turn stuck, then a job ends
        p.skew = STUCK_AFTER + Duration::from_secs(1);
        p.refresh();
        assert!(title_text(&p, 120).contains(&stuck_text()));
        held.borrow_mut().drain(..2);
        p.tick();
        assert_eq!(p.root, PathBuf::from("/x/b"));
    }

    #[test]
    fn a_queued_refresh_survives_a_refresh_refused_for_stuck_scans() {
        let (mut p, held) = full_pane();
        p.refresh();
        p.skew = STUCK_AFTER + Duration::from_secs(1);
        p.refresh();
        let starts = held.borrow().len();
        held.borrow_mut().drain(..2);
        p.tick();
        assert_eq!(held.borrow().len(), starts - 2 + 1);
    }

    #[test]
    fn a_queued_move_waits_while_earlier_scans_are_stuck() {
        let (mut p, held) = full_pane();
        press(&mut p, KeyCode::Enter);
        p.skew = STUCK_AFTER + Duration::from_secs(1);
        // one ends: there is room, but two of this pane's are stuck
        held.borrow_mut().remove(0);
        p.tick();
        assert_eq!(p.root, PathBuf::from("/x"));
        assert!(title_text(&p, 120).contains(&stuck_text()));
        assert!(!p.tick(), "nothing new to draw");
        held.borrow_mut().remove(0);
        p.tick();
        assert_eq!(p.root, PathBuf::from("/x/a"));
    }

    #[test]
    fn no_scan_starts_while_max_stuck_ones_still_run_past_the_grace_period() {
        let (mut p, tx, _runs) = refreshable("/x");
        tx.send(files(&[("a", 40), ("b", 30)])).unwrap();
        p.tick();
        let (held, starts) = hanging(&mut p);
        // the last one is the pane's own, the others are cancelled
        for _ in 0..=MAX_STUCK {
            p.refresh();
        }
        assert_eq!(starts.get(), MAX_STUCK + 1);
        // those were cancelled long ago and still run
        p.skew = STUCK_AFTER + Duration::from_secs(1);
        p.refresh();
        assert_eq!(starts.get(), MAX_STUCK + 1, "refused");
        assert!(p.stuck, "and it says so");
        // an end of the current scan does not wipe the message
        // one of the stuck ones ends: a new scan may start, the message goes
        held.borrow_mut().remove(0);
        p.refresh();
        assert_eq!(starts.get(), MAX_STUCK + 2);
        assert!(!p.stuck);
    }

    #[test]
    fn a_refused_navigation_says_so_and_the_message_survives_an_end() {
        let (mut p, tx, _runs) = refreshable("/x");
        tx.send(Msg::Listed(vec![row("d", Kind::Dir, 5, true)]))
            .unwrap();
        p.tick();
        let (_held, starts) = hanging(&mut p);
        for _ in 0..=MAX_STUCK {
            p.refresh();
        }
        p.skew = STUCK_AFTER + Duration::from_secs(1);
        let before = starts.get();
        press(&mut p, KeyCode::Enter);
        assert_eq!(starts.get(), before, "no scan");
        assert_eq!(p.root, PathBuf::from("/x"), "it did not go in");
        assert!(p.stuck);
        assert!(title_text(&p, 120).contains(&stuck_text()));
    }

    #[test]
    fn a_cursor_moved_after_a_refresh_stays_where_the_user_put_it() {
        let (mut p, tx, runs) = refreshable("/x");
        tx.send(files(&[("a", 40), ("b", 30), ("c", 20), ("d", 10)]))
            .unwrap();
        p.tick();
        press(&mut p, KeyCode::Down); // b
        p.refresh();
        press(&mut p, KeyCode::Down); // c, before the listing
        press(&mut p, KeyCode::Down); // d
        runs.borrow()[0]
            .send(files(&[("a", 40), ("c", 20), ("d", 10)]))
            .unwrap();
        p.tick();
        assert_eq!(here(&p), "d");
        // the chosen entry is the one that was deleted: the rule applies
        let (mut p, tx, runs) = refreshable("/x");
        tx.send(files(&[("a", 40), ("b", 30), ("c", 20)])).unwrap();
        p.tick();
        p.refresh();
        press(&mut p, KeyCode::Down); // b
        runs.borrow()[0]
            .send(files(&[("a", 40), ("c", 20)]))
            .unwrap();
        p.tick();
        assert_eq!(here(&p), "c");
    }
    mod remote {
        use super::*;
        use crate::testutil::FakeStreamCmd;
        use std::time::Duration;

        /// A pane on a fake server whose folder holds `dir` and `file`.
        fn on_server() -> (Arc<FakeStreamCmd>, DuPane, crate::testutil::FakeChild) {
            let cmd = FakeStreamCmd::new();
            *cmd.run_out.lock().unwrap() =
                b"d\t4096\t1.0\t755\t\tsub dir\0f\t10\t1.0\t644\t\tfile\0".to_vec();
            let first = cmd.child();
            let pane = DuPane::open_remote(cmd.session(), "/srv/it's".into());
            (cmd, pane, first)
        }

        fn wait_rows(p: &mut DuPane) {
            let start = Instant::now();
            while p.rows().is_empty() {
                p.tick();
                assert!(start.elapsed() < Duration::from_secs(30), "no rows");
                std::thread::yield_now();
            }
        }

        #[test]
        fn a_remote_pane_lists_the_servers_folder_and_names_the_server_in_its_title() {
            let (_cmd, mut p, _child) = on_server();
            assert!(p.session().is_some());
            wait_rows(&mut p);
            let names: Vec<_> = p
                .rows()
                .iter()
                .map(|r| r.name.to_string_lossy().into_owned())
                .collect();
            assert_eq!(names, ["sub dir", "file"]);
            let title = title_text(&p, 80);
            assert!(title.contains("prod:/srv/it's"), "{title}");
        }

        #[test]
        fn descending_and_going_up_run_a_new_remote_du_and_stop_at_the_start() {
            let (cmd, mut p, _child) = on_server();
            wait_rows(&mut p);
            // the first run has started its du
            let start = Instant::now();
            while cmd.argvs.lock().unwrap().is_empty() {
                assert!(start.elapsed() < Duration::from_secs(30));
                std::thread::yield_now();
            }
            let before = cmd.argvs.lock().unwrap().len();
            let sub = cmd.child();
            // Enter on the folder
            p.cursor = p
                .order
                .iter()
                .position(|&i| p.rows[i].name == "sub dir")
                .unwrap();
            assert_eq!(press(&mut p, KeyCode::Enter), Outcome::None);
            assert_eq!(p.root, PathBuf::from("/srv/it's/sub dir"));
            assert!(p.session().is_some());
            let start = Instant::now();
            while cmd.argvs.lock().unwrap().len() == before {
                p.tick();
                assert!(start.elapsed() < Duration::from_secs(30));
                std::thread::yield_now();
            }
            let last = cmd.remote_cmds().last().cloned().unwrap();
            assert_eq!(
                last.as_bytes(),
                crate::du_remote::du_cmd(b"/srv/it's/sub dir")
            );
            // up: back where it began, and no further
            assert_eq!(press(&mut p, KeyCode::Backspace), Outcome::None);
            assert_eq!(p.root, PathBuf::from("/srv/it's"));
            press(&mut p, KeyCode::Backspace);
            assert_eq!(p.root, PathBuf::from("/srv/it's"));
            drop(sub);
        }

        #[test]
        fn jump_and_delete_name_the_remote_path() {
            let (_cmd, mut p, _child) = on_server();
            wait_rows(&mut p);
            p.cursor = p
                .order
                .iter()
                .position(|&i| p.rows[i].name == "file")
                .unwrap();
            assert_eq!(
                press(&mut p, KeyCode::Enter),
                Outcome::Jump("/srv/it's/file".into())
            );
            assert_eq!(
                press(&mut p, KeyCode::F(8)),
                Outcome::Delete("/srv/it's/file".into())
            );
        }
    }
}
