//! The results page of a file search (Alt+F7): hits stream in from a worker
//! while it runs; the cursor, the status text and the drawing live here.
//! The walk itself is in [`crate::search`].
//!
//! The walker's threads send each hit the moment it is found, through a
//! bounded queue that holds all the hits a search can ever send (so the UI's
//! pace never slows a search). The UI takes at most [`APPLY_PER_TICK`] of them
//! per tick and only appends: nothing already shown moves. When the search
//! ends (done, capped, cancelled or failed) the list is sorted once by path,
//! the cursor staying on its hit.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError};

use crate::search::{self, Hit, Query, Summary};

/// Hits (and the end message) a search can have waiting for the UI: all it
/// can send, so the walkers never wait for a tick.
const QUEUE: usize = search::MAX_RESULTS + 2;
/// Hits taken from the queue per UI tick.
const APPLY_PER_TICK: usize = 1000;

pub(crate) enum Msg {
    Hit(Hit),
    Done(Summary),
}

/// Walker slots: how many searches (and tree walks, which count in the same
/// place) may have threads alive at once. A search that cannot get one
/// waits (and says so); a worker stuck on a dead mount keeps its slot until
/// it is gone, so repeated searches never pile up threads without limit.
#[derive(Clone)]
pub struct Slots {
    live: Arc<AtomicUsize>,
    limit: usize,
}

/// A taken slot; given back when dropped (even by a panic).
pub struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Slots {
    pub fn new(live: Arc<AtomicUsize>, limit: usize) -> Slots {
        Slots { live, limit }
    }

    pub(crate) fn take(&self) -> Option<Slot> {
        let mut n = self.live.load(Ordering::SeqCst);
        while n < self.limit {
            match self
                .live
                .compare_exchange_weak(n, n + 1, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => return Some(Slot(Arc::clone(&self.live))),
                Err(now) => n = now,
            }
        }
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// No walker slot is free: it starts when one is.
    Waiting,
    Running,
    /// Stopped by the user; the hits so far stay.
    Cancelled,
    /// The worker died (a panic) or could not start; the hits so far stay.
    Failed,
    Done(Summary),
}

/// What a search that waits for a slot starts with.
struct Launch {
    query: Query,
    env: search::Env,
    slots: Slots,
    tx: SyncSender<Msg>,
}

pub struct SearchView {
    pub root: PathBuf,
    /// The name pattern and the text as typed, for the title.
    pub pattern: String,
    pub text: Option<String>,
    pub hits: Vec<Hit>,
    pub cursor: usize,
    pub scroll: usize,
    pub state: State,
    /// Times a walker found the queue full and waited (tests look at it).
    #[cfg_attr(not(test), allow(dead_code))]
    waited: Arc<AtomicUsize>,
    cancel: Arc<AtomicBool>,
    rx: Receiver<Msg>,
    launch: Option<Launch>,
}

impl Drop for SearchView {
    /// Closing the page stops the walk (the threads end by themselves; they
    /// are never joined here).
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Send, waiting for room only while the search is not cancelled (the queue
/// holds all a search sends, so this does not wait in practice).
fn deliver(tx: &SyncSender<Msg>, mut msg: Msg, cancel: &AtomicBool, waited: &AtomicUsize) -> bool {
    loop {
        match tx.try_send(msg) {
            Ok(()) => return true,
            Err(TrySendError::Disconnected(_)) => return false,
            Err(TrySendError::Full(back)) => {
                if cancel.load(Ordering::Relaxed) {
                    return false;
                }
                msg = back;
                waited.fetch_add(1, Ordering::Relaxed);
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    }
}

impl SearchView {
    /// A view without a worker, and the end the worker would send to.
    #[cfg(test)]
    pub(crate) fn fed(root: PathBuf, state: State) -> (SearchView, SyncSender<Msg>) {
        let (tx, rx) = mpsc::sync_channel(QUEUE);
        let view = SearchView {
            root,
            pattern: "*".into(),
            text: None,
            hits: Vec::new(),
            cursor: 0,
            scroll: 0,
            state,
            waited: Arc::default(),
            cancel: Arc::new(AtomicBool::new(false)),
            rx,
            launch: None,
        };
        (view, tx)
    }

    /// Start the walk on a worker thread (at once, or when a slot is free).
    pub fn spawn(
        root: PathBuf,
        pattern: String,
        text: Option<String>,
        hidden: bool,
        slots: Slots,
    ) -> SearchView {
        Self::spawn_with(
            root,
            pattern,
            text,
            hidden,
            slots,
            search::Env::system(),
            QUEUE,
        )
    }

    /// [`SearchView::spawn`] with the world and the queue replaceable.
    pub fn spawn_with(
        root: PathBuf,
        pattern: String,
        text: Option<String>,
        hidden: bool,
        slots: Slots,
        env: search::Env,
        queue: usize,
    ) -> SearchView {
        let query = Query {
            name: crate::pattern::Matcher::new(&pattern),
            text: text.clone(),
            show_hidden: hidden,
        };
        let (tx, rx) = mpsc::sync_channel(queue);
        let mut view = SearchView {
            root,
            pattern,
            text,
            hits: Vec::new(),
            cursor: 0,
            scroll: 0,
            state: State::Waiting,
            waited: Arc::default(),
            cancel: Arc::new(AtomicBool::new(false)),
            rx,
            launch: Some(Launch {
                query,
                env,
                slots,
                tx,
            }),
        };
        view.try_start();
        view
    }

    /// Start the worker when a slot is free (else stay waiting).
    fn try_start(&mut self) {
        let Some(launch) = self.launch.take() else {
            return;
        };
        let Some(slot) = launch.slots.take() else {
            self.state = State::Waiting;
            self.launch = Some(launch);
            return;
        };
        let Launch { query, env, tx, .. } = launch;
        let (cancel, root) = (Arc::clone(&self.cancel), self.root.clone());
        let waited = Arc::clone(&self.waited);
        let started = std::thread::Builder::new()
            .name("hdir-search".into())
            .spawn(move || {
                let hit_tx = tx.clone();
                let flag = Arc::clone(&cancel);
                let seen = Arc::clone(&waited);
                let sink: search::Sink =
                    Arc::new(move |h| deliver(&hit_tx, Msg::Hit(h), &flag, &seen));
                let sum = search::run_with(&root, &query, &cancel, sink, &env);
                // the slot is free before the page hears of the end
                drop(slot);
                let _ = deliver(&tx, Msg::Done(sum), &cancel, &waited);
            });
        self.state = match started {
            Ok(_) => State::Running,
            Err(_) => State::Failed,
        };
    }

    /// Waiting for a slot or walking.
    pub fn running(&self) -> bool {
        matches!(self.state, State::Running | State::Waiting)
    }

    /// Take what the worker sent (at most [`APPLY_PER_TICK`] hits); true
    /// when something changed.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        if self.state == State::Waiting {
            self.try_start();
            changed = self.state != State::Waiting;
        }
        for _ in 0..APPLY_PER_TICK {
            let msg = self.rx.try_recv();
            if !self.running() {
                // after a cancel nothing more is added
                match msg {
                    Ok(_) => continue,
                    Err(_) => return changed,
                }
            }
            match msg {
                Ok(Msg::Hit(h)) => {
                    self.hits.push(h);
                    changed = true;
                }
                Ok(Msg::Done(s)) => {
                    self.state = State::Done(s);
                    self.sort();
                    return true;
                }
                Err(TryRecvError::Empty) => return changed,
                Err(TryRecvError::Disconnected) => {
                    // the worker ended without saying it was done: it
                    // panicked. Not a finished search.
                    if self.state == State::Running {
                        self.state = State::Failed;
                        self.sort();
                        return true;
                    }
                    return changed;
                }
            }
        }
        // more may be waiting: the next tick takes it
        changed
    }

    /// Sort the hits by path once the search has ended. The cursor stays
    /// on the hit it was on (a key pressed meanwhile, F3, F4, Enter, acts on
    /// what was shown); the scroll is left alone and `render` moves it only
    /// as far as the cursor row needs.
    fn sort(&mut self) {
        let kept = self.hits.get(self.cursor).map(|h| h.rel.clone());
        search::sort_hits(&mut self.hits);
        if let Some(rel) = kept
            && let Some(at) = self.hits.iter().position(|h| h.rel == rel)
        {
            self.cursor = at;
        }
    }

    /// Stop the worker; the results so far stay.
    pub fn cancel(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.launch = None;
        if self.running() {
            // what was found and is still queued stays (workers send no
            // more once the flag is up)
            let mut ended = None;
            while let Ok(msg) = self.rx.try_recv() {
                match msg {
                    Msg::Hit(h) => self.hits.push(h),
                    Msg::Done(s) => ended = Some(s),
                }
            }
            // the search had finished already: it stays how it ended
            // ("there are more", what was not read), not "stopped"
            self.state = ended.map_or(State::Cancelled, State::Done);
            self.sort();
        }
    }

    pub fn current(&self) -> Option<&Hit> {
        self.hits.get(self.cursor)
    }

    pub fn move_by(&mut self, delta: isize) {
        let last = self.hits.len().saturating_sub(1);
        self.cursor = self.cursor.saturating_add_signed(delta).min(last);
    }

    pub fn home(&mut self) {
        self.cursor = 0;
    }

    pub fn end(&mut self) {
        self.cursor = self.hits.len().saturating_sub(1);
    }

    /// "Searching… 3 found" / "5000 found · first 5000 only, more exist" ...
    pub fn status(&self) -> String {
        let n = self.hits.len();
        match self.state {
            State::Waiting => crate::tr!(
                "대기 중… 응답 없는 폴더에서 이전 탐색이 멈춘 듯",
                "Waiting… earlier search stuck? (folder not answering)"
            ),
            State::Running => crate::tr!("검색 중… {n}개", "Searching… {n} found"),
            State::Cancelled => crate::tr!("{n}개 찾음 (중단됨)", "{n} found (stopped)"),
            State::Failed => crate::tr!(
                "{n}개 찾음 (오류로 중단됨)",
                "{n} found (stopped by an error)"
            ),
            State::Done(s) => {
                let mut out = crate::tr!("{n}개 찾음", "{n} found");
                if s.capped {
                    out.push_str(&crate::tr!(
                        " · 처음 {}개만 표시 (더 있음)",
                        " · first {} only, more exist",
                        search::MAX_RESULTS
                    ));
                }
                if s.skipped > 0 {
                    out.push_str(&crate::tr!(" · 읽지 못함 {}", " · {} not read", s.skipped));
                }
                out
            }
        }
    }

    /// The hit's full path.
    pub fn path_of(&self, hit: &Hit) -> PathBuf {
        crate::platform::exact(&self.root.join(&hit.rel))
    }
}

/// A character that must not reach the screen as itself: a control character
/// (a newline in a name) or an invisible format character that hides or
/// reorders text (zero-width, bidi marks and overrides, the BOM).
pub(crate) fn is_unsafe(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}' | '\u{2028}' | '\u{2029}' | '\u{2060}'..='\u{2064}' | '\u{061C}' | '\u{00AD}')
}

/// Unsafe characters (see [`is_unsafe`]) become `?`.
pub(crate) fn clean(s: &str) -> String {
    s.chars()
        .map(|c| if is_unsafe(c) { '?' } else { c })
        .collect()
}

fn row_text(h: &Hit) -> String {
    let rel = clean(&h.rel.to_string_lossy());
    match &h.line {
        Some((n, snippet)) => format!("{rel}:{n}  {}", clean(snippet)),
        None if h.is_dir => format!("{rel}{}", std::path::MAIN_SEPARATOR),
        None => rel,
    }
}

pub fn render(
    frame: &mut ratatui::Frame,
    view: &mut SearchView,
    theme: &crate::theme::Theme,
    hint: &str,
) {
    use ratatui::style::Style;
    use ratatui::text::Line;
    use ratatui::widgets::{Block, Borders, Paragraph};
    let area = frame.area();
    let base = Style::default().fg(theme.fg).bg(theme.bg);
    let mut title = format!(
        "{}: {}",
        crate::i18n::t("파일 찾기", "Find files"),
        view.pattern
    );
    if let Some(t) = &view.text {
        title.push_str(&format!(" · \"{}\"", clean(t)));
    }
    title.push_str(&format!(" @ {}", crate::ui::tilde_path(&view.root)));
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border_active).bg(theme.bg))
        .title(format!(" {} · {} ", view.status(), clean(&title)))
        .title_bottom(format!(" {hint} "))
        .style(base);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let h = inner.height as usize;
    view.scroll = crate::ui::visible_offset(view.cursor, view.scroll, h);
    let w = inner.width as usize;
    let lines: Vec<Line> = view
        .hits
        .iter()
        .enumerate()
        .skip(view.scroll)
        .take(h)
        .map(|(i, hit)| {
            let style = if i == view.cursor {
                Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg)
            } else if hit.is_dir {
                base.fg(theme.dir)
            } else {
                base
            };
            Line::styled(crate::ui::fit_width(&row_text(hit), w), style)
        })
        .collect();
    frame.render_widget(Paragraph::new(lines).style(base), inner);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::time::{Duration, Instant};

    fn wait(v: &mut SearchView) {
        let t = Instant::now();
        while v.running() {
            v.poll();
            assert!(t.elapsed() < Duration::from_secs(5), "search timed out");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn hit(rel: &str, line: Option<(usize, &str)>) -> Hit {
        Hit {
            rel: PathBuf::from(rel),
            is_dir: false,
            line: line.map(|(n, s)| (n, s.to_string())),
        }
    }

    fn view_with(hits: Vec<Hit>, state: State) -> SearchView {
        fed(hits, state).0
    }

    /// A view with no worker, and the end the worker would send to.
    fn fed(hits: Vec<Hit>, state: State) -> (SearchView, SyncSender<Msg>) {
        let (tx, rx) = mpsc::sync_channel(QUEUE);
        let view = SearchView {
            root: PathBuf::from("/r"),
            pattern: "*.rs".into(),
            text: Some("needle".into()),
            hits,
            cursor: 0,
            scroll: 0,
            state,
            waited: Arc::default(),
            cancel: Arc::new(AtomicBool::new(false)),
            rx,
            launch: None,
        };
        (view, tx)
    }

    fn slots(limit: usize) -> (Slots, Arc<AtomicUsize>) {
        let live = Arc::new(AtomicUsize::new(0));
        (Slots::new(Arc::clone(&live), limit), live)
    }

    fn drawn(v: &mut SearchView, w: u16, h: u16) -> Vec<String> {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        let theme = crate::theme::resolve("mdir", &[]).0;
        t.draw(|f| render(f, v, &theme, "Esc")).unwrap();
        let buf = t.backend().buffer().clone();
        (0..h)
            .map(|y| {
                let mut row = String::new();
                let mut x = 0;
                while x < w {
                    let sym = buf[(x, y)].symbol();
                    row.push_str(sym);
                    x += unicode_width::UnicodeWidthStr::width(sym).max(1) as u16;
                }
                row.trim_end().to_string()
            })
            .collect()
    }

    #[test]
    fn the_worker_streams_hits_then_reports_done() {
        let t = tempfile::tempdir().unwrap();
        std::fs::write(t.path().join("a.rs"), "x").unwrap();
        std::fs::write(t.path().join("b.txt"), "x").unwrap();
        let mut v = SearchView::spawn(
            t.path().to_path_buf(),
            "*.rs".into(),
            None,
            false,
            slots(2).0,
        );
        wait(&mut v);
        assert_eq!(v.hits.len(), 1);
        assert!(matches!(v.state, State::Done(s) if s.found == 1));
    }

    #[test]
    fn cancel_keeps_the_hits_and_ignores_later_ones() {
        let mut v = view_with(vec![hit("a", None)], State::Running);
        v.cancel();
        assert_eq!(v.state, State::Cancelled);
        assert!(!v.running());
        assert_eq!(v.hits.len(), 1);
        assert!(v.status().contains('1'));
    }

    #[test]
    fn cursor_moves_clamp_to_the_hits() {
        let mut v = view_with(
            vec![hit("a", None), hit("b", None), hit("c", None)],
            State::Running,
        );
        v.move_by(1);
        v.move_by(5);
        assert_eq!(v.cursor, 2);
        v.move_by(-9);
        assert_eq!(v.cursor, 0);
        v.end();
        assert_eq!(v.cursor, 2);
        v.home();
        assert_eq!(v.cursor, 0);
        let mut empty = view_with(vec![], State::Running);
        empty.move_by(3);
        empty.end();
        assert_eq!(empty.cursor, 0);
        assert!(empty.current().is_none());
    }

    #[test]
    fn status_text_for_each_state() {
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let mut v = view_with(vec![hit("a", None)], State::Running);
        assert_eq!(v.status(), "Searching… 1 found");
        v.state = State::Done(Summary {
            found: 1,
            capped: true,
            skipped: 2,
            cancelled: false,
        });
        assert_eq!(
            v.status(),
            "1 found · first 5000 only, more exist · 2 not read"
        );
        v.state = State::Done(Summary::default());
        assert_eq!(v.status(), "1 found");
    }

    #[test]
    fn rows_show_name_hits_and_content_hits_with_line_and_snippet() {
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let mut v = view_with(
            vec![
                hit("src/한글 파일.rs", None),
                hit("src/b.rs", Some((12, "let needle = 1;"))),
                hit("odd\nname", None),
            ],
            State::Done(Summary::default()),
        );
        let rows = drawn(&mut v, 60, 8);
        assert!(rows[0].contains("Find files: *.rs"), "{rows:?}");
        assert!(rows[0].contains("\"needle\""), "{rows:?}");
        assert!(rows[0].contains("3 found"), "{rows:?}");
        assert!(rows[0].contains("/r"), "the folder searched: {rows:?}");
        assert_eq!(
            rows[1].trim_end_matches('│').trim_start_matches('│').trim(),
            "src/한글 파일.rs"
        );
        assert!(rows[2].contains("src/b.rs:12  let needle = 1;"), "{rows:?}");
        assert!(
            rows[3].contains("odd?name"),
            "newline is not drawn raw: {rows:?}"
        );
    }

    #[test]
    fn the_cursor_row_stays_in_view() {
        let hits: Vec<Hit> = (0..30).map(|i| hit(&format!("f{i:02}"), None)).collect();
        let mut v = view_with(hits, State::Running);
        v.end();
        let rows = drawn(&mut v, 30, 8);
        assert!(rows.iter().any(|r| r.contains("f29")), "{rows:?}");
        assert!(!rows.iter().any(|r| r.contains("f00")));
    }

    // ---- HDIR-167: parallel walk, order, slots ----

    fn rels(v: &SearchView) -> Vec<String> {
        v.hits
            .iter()
            .map(|h| h.rel.to_string_lossy().into_owned())
            .collect()
    }

    fn send_hits(tx: &SyncSender<Msg>, names: &[&str]) {
        for n in names {
            tx.send(Msg::Hit(hit(n, None))).unwrap();
        }
    }

    #[test]
    fn hits_are_appended_as_they_come_and_sorted_when_the_search_ends() {
        let (mut v, tx) = fed(vec![], State::Running);
        send_hits(&tx, &["b", "a/x", "a"]);
        assert!(v.poll());
        assert_eq!(rels(&v), ["b", "a/x", "a"], "in the order they came");
        send_hits(&tx, &["c"]);
        v.poll();
        assert_eq!(
            rels(&v),
            ["b", "a/x", "a", "c"],
            "nothing already shown moves"
        );
        assert!(v.running());
        tx.send(Msg::Done(Summary::default())).unwrap();
        assert!(v.poll());
        assert_eq!(rels(&v), ["a", "a/x", "b", "c"]);
        assert!(matches!(v.state, State::Done(_)));
    }

    #[test]
    fn at_most_a_bounded_amount_is_taken_per_tick() {
        let (mut v, tx) = fed(vec![], State::Running);
        let total = APPLY_PER_TICK * 2 + 500;
        for i in 0..total {
            tx.send(Msg::Hit(hit(&format!("f{i:05}"), None))).unwrap();
        }
        tx.send(Msg::Done(Summary::default())).unwrap();
        assert!(v.poll());
        assert_eq!(v.hits.len(), APPLY_PER_TICK);
        assert!(v.running());
        v.poll();
        assert_eq!(v.hits.len(), APPLY_PER_TICK * 2);
        assert!(v.running(), "the end is heard after the hits");
        v.poll();
        assert_eq!(v.hits.len(), total);
        assert!(!v.running());
    }

    #[test]
    fn the_cursor_stays_on_its_hit_when_the_list_is_sorted() {
        let (mut v, tx) = fed(vec![], State::Running);
        send_hits(&tx, &["c", "d", "a", "b"]);
        v.poll();
        v.move_by(1); // on "d"
        tx.send(Msg::Done(Summary::default())).unwrap();
        v.poll();
        assert_eq!(rels(&v), ["a", "b", "c", "d"]);
        assert_eq!(v.current().unwrap().rel, PathBuf::from("d"));
        assert_eq!(v.cursor, 3);
    }

    #[test]
    fn a_cursor_on_the_first_row_stays_on_its_hit_too() {
        // F3, F4 or Enter after the sort must act on the hit that was shown
        let (mut v, tx) = fed(vec![], State::Running);
        send_hits(&tx, &["c", "a", "b"]);
        v.poll();
        assert_eq!(v.cursor, 0);
        tx.send(Msg::Done(Summary::default())).unwrap();
        v.poll();
        assert_eq!(rels(&v), ["a", "b", "c"]);
        assert_eq!(v.current().unwrap().rel, PathBuf::from("c"));
        assert_eq!(v.cursor, 2);
    }

    #[test]
    fn cancel_keeps_the_hits_still_in_the_queue() {
        let (mut v, tx) = fed(vec![], State::Running);
        let total = APPLY_PER_TICK + 700;
        for i in 0..total {
            tx.send(Msg::Hit(hit(&format!("f{i:05}"), None))).unwrap();
        }
        v.poll();
        assert_eq!(v.hits.len(), APPLY_PER_TICK);
        v.cancel();
        assert_eq!(v.hits.len(), total, "what was found stays");
        assert_eq!(v.state, State::Cancelled);
    }

    #[test]
    fn sorting_scrolls_only_as_far_as_needed() {
        // the cursor row moves far: shown at the bottom edge, nothing more
        let names: Vec<String> = (0..30).rev().map(|i| format!("f{i:02}")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let (mut v, tx) = fed(vec![], State::Running);
        send_hits(&tx, &refs);
        v.poll();
        v.move_by(10); // "f19" is the 11th arrival
        drawn(&mut v, 30, 10); // 8 rows of hits
        assert_eq!(v.scroll, 3);
        tx.send(Msg::Done(Summary::default())).unwrap();
        v.poll();
        assert_eq!(v.cursor, 19);
        let rows = drawn(&mut v, 30, 10);
        assert_eq!(v.scroll, 12, "the least that shows the cursor row");
        assert!(rows.iter().any(|r| r.contains("f19")), "{rows:?}");
        // the cursor row stays inside the window: the scroll is left alone
        let (mut v, tx) = fed(vec![], State::Running);
        let mut order: Vec<String> = (0..20).map(|i| format!("f{i:02}")).collect();
        order.swap(5, 6);
        let refs: Vec<&str> = order.iter().map(String::as_str).collect();
        send_hits(&tx, &refs);
        v.poll();
        v.move_by(5); // "f06"
        drawn(&mut v, 30, 12);
        tx.send(Msg::Done(Summary::default())).unwrap();
        v.poll();
        assert_eq!(v.cursor, 6);
        drawn(&mut v, 30, 12);
        assert_eq!(v.scroll, 0);
    }

    #[test]
    fn cancel_sorts_what_came_and_ignores_the_rest() {
        let (mut v, tx) = fed(vec![], State::Running);
        send_hits(&tx, &["b", "a"]);
        v.poll();
        v.cancel();
        assert_eq!(rels(&v), ["a", "b"]);
        send_hits(&tx, &["c"]);
        v.poll();
        assert_eq!(rels(&v), ["a", "b"]);
        assert_eq!(v.state, State::Cancelled);
    }

    fn until(what: &str, mut ok: impl FnMut() -> bool) {
        let t = Instant::now();
        while !ok() {
            assert!(t.elapsed() < Duration::from_secs(10), "timed out: {what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn a_worker_that_panics_shows_as_failed_not_as_done() {
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let t = tempfile::tempdir().unwrap();
        std::fs::create_dir(t.path().join("d")).unwrap();
        std::fs::write(t.path().join("a.txt"), "x").unwrap();
        let root = t.path().to_path_buf();
        let mut env = search::Env::system();
        env.device = Arc::new(move |p: &std::path::Path| {
            assert!(p == root, "the lookup of a folder broke");
            Some(1)
        });
        let (sl, live) = slots(2);
        let mut v = SearchView::spawn_with(
            t.path().to_path_buf(),
            "*".into(),
            None,
            false,
            sl,
            env,
            QUEUE,
        );
        wait(&mut v);
        assert_eq!(v.state, State::Failed);
        assert!(v.status().contains("stopped"), "{}", v.status());
        until("the slot is given back", || {
            live.load(Ordering::SeqCst) == 0
        });
    }

    #[test]
    fn a_search_waits_for_a_free_slot_and_says_so() {
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let t = tempfile::tempdir().unwrap();
        std::fs::write(t.path().join("a.rs"), "x").unwrap();
        let (sl, live) = slots(1);
        live.store(1, Ordering::SeqCst); // another walker holds it
        let mut v = SearchView::spawn(t.path().to_path_buf(), "*.rs".into(), None, false, sl);
        assert_eq!(v.state, State::Waiting);
        assert!(v.running(), "it can be stopped, and counts as busy");
        assert!(v.status().contains("Waiting"), "{}", v.status());
        assert!(
            v.status().contains("not answering"),
            "it says why: {}",
            v.status()
        );
        let text = drawn(&mut v, 160, 6).join("\n");
        assert!(text.contains("Waiting"), "{text}");
        assert!(!v.poll());
        assert_eq!(v.state, State::Waiting);
        live.store(0, Ordering::SeqCst); // it is gone
        wait(&mut v);
        assert_eq!(v.hits.len(), 1);
        assert!(matches!(v.state, State::Done(_)));
        assert_eq!(live.load(Ordering::SeqCst), 0, "given back before the end");
    }

    #[test]
    fn cancelling_a_waiting_search_never_starts_it() {
        let t = tempfile::tempdir().unwrap();
        let (sl, live) = slots(1);
        live.store(1, Ordering::SeqCst);
        let mut v = SearchView::spawn(t.path().to_path_buf(), "*".into(), None, false, sl);
        v.cancel();
        assert_eq!(v.state, State::Cancelled);
        live.store(0, Ordering::SeqCst);
        v.poll();
        assert_eq!(v.state, State::Cancelled);
        assert_eq!(live.load(Ordering::SeqCst), 0, "no worker took the slot");
    }

    #[test]
    fn dropping_the_view_frees_the_threads_even_with_a_full_queue() {
        let t = tempfile::tempdir().unwrap();
        for i in 0..200 {
            std::fs::write(t.path().join(format!("f{i:03}")), "").unwrap();
        }
        let (sl, live) = slots(2);
        // a queue of 2 and a view that never polls: the walkers wait for room
        let v = SearchView::spawn_with(
            t.path().to_path_buf(),
            "*".into(),
            None,
            false,
            sl,
            search::Env::system(),
            2,
        );
        until("the worker holds a slot", || {
            live.load(Ordering::SeqCst) == 1
        });
        until("the queue is full and a walker waits for room", || {
            v.waited.load(Ordering::SeqCst) > 0
        });
        drop(v);
        until("the worker is gone", || live.load(Ordering::SeqCst) == 0);
    }

    #[test]
    fn searches_on_a_dead_mount_never_pile_up_threads() {
        let t = tempfile::tempdir().unwrap();
        std::fs::write(t.path().join("a.rs"), "x").unwrap();
        // the device lookup of the root never answers until released
        let open = Arc::new(AtomicBool::new(false));
        let dead = {
            let open = Arc::clone(&open);
            let mut env = search::Env::system();
            env.device = Arc::new(move |_: &std::path::Path| {
                while !open.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Some(1)
            });
            env
        };
        let (sl, live) = slots(2);
        let start = |env: search::Env| {
            SearchView::spawn_with(
                t.path().to_path_buf(),
                "*.rs".into(),
                None,
                false,
                sl.clone(),
                env,
                QUEUE,
            )
        };
        // two searches stuck, then closed: their threads are still there
        drop(start(dead.clone()));
        drop(start(dead));
        until("both hold a slot", || live.load(Ordering::SeqCst) == 2);
        // a third one does not start another thread
        let mut third = start(search::Env::system());
        assert_eq!(third.state, State::Waiting);
        assert!(!third.poll());
        assert_eq!(live.load(Ordering::SeqCst), 2, "no third thread");
        open.store(true, Ordering::SeqCst);
        wait(&mut third);
        assert_eq!(third.hits.len(), 1, "it ran once the others were gone");
    }

    #[test]
    fn the_slot_is_given_back_before_the_end_is_heard() {
        let t = tempfile::tempdir().unwrap();
        std::fs::write(t.path().join("a"), "").unwrap();
        for _ in 0..20 {
            let (sl, live) = slots(1);
            let mut v = SearchView::spawn(t.path().to_path_buf(), "*".into(), None, false, sl);
            wait(&mut v);
            assert_eq!(live.load(Ordering::SeqCst), 0);
        }
    }

    #[test]
    fn status_text_says_waiting_and_failed() {
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let mut v = view_with(vec![hit("a", None)], State::Failed);
        assert_eq!(v.status(), "1 found (stopped by an error)");
        v.state = State::Waiting;
        assert!(v.status().starts_with("Waiting…"));
    }

    #[test]
    fn a_capped_list_says_it_is_partial_within_80_columns() {
        for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Ko] {
            crate::i18n::set_lang(lang);
            let mut v = view_with(
                vec![hit("a", None)],
                State::Done(Summary {
                    found: search::MAX_RESULTS,
                    capped: true,
                    ..Summary::default()
                }),
            );
            v.pattern = "*.h".into();
            v.text = None;
            let rows = drawn(&mut v, 80, 5);
            let want = match lang {
                crate::i18n::Lang::En => "first 5000 only, more exist",
                crate::i18n::Lang::Ko => "처음 5000개만 표시 (더 있음)",
            };
            assert!(rows[0].contains(want), "{lang:?}: {rows:?}");
            assert!(rows[0].contains("*.h @ /r"), "pattern and folder: {rows:?}");
            // waiting: the pattern and the folder still show
            v.state = State::Waiting;
            let rows = drawn(&mut v, 80, 5);
            assert!(rows[0].contains("*.h @ /r"), "{lang:?}: {rows:?}");
        }
    }

    #[test]
    fn esc_with_the_end_already_queued_keeps_how_the_search_ended() {
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let (mut v, tx) = fed(vec![], State::Running);
        send_hits(&tx, &["b", "a"]);
        let sum = Summary {
            found: 2,
            capped: true,
            skipped: 3,
            cancelled: false,
        };
        tx.send(Msg::Done(sum)).unwrap();
        v.cancel();
        assert_eq!(v.state, State::Done(sum), "it had finished");
        assert_eq!(rels(&v), ["a", "b"]);
        assert!(v.status().contains("more exist"), "{}", v.status());
        assert!(v.status().contains("3 not read"), "{}", v.status());
    }

    #[test]
    fn alias202_a_result_is_opened_by_its_exact_path() {
        let d = crate::testutil::AliasDir::new();
        d.nested("sub");
        let (slots, _live) = slots(4);
        let mut v = SearchView::spawn(
            d.root().join("sub"),
            "*".into(),
            Some("dot".into()),
            false,
            slots,
        );
        wait(&mut v);
        for (rel, text) in [("a.txt.", "A-dot"), ("foo./x", "X-foo-dot!")] {
            let hit = v
                .hits
                .iter()
                .find(|h| h.rel == std::path::Path::new(rel))
                .unwrap();
            assert_eq!(
                std::fs::read_to_string(v.path_of(hit)).unwrap(),
                text,
                "{rel}"
            );
        }
    }
}
