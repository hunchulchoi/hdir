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

use crate::cloud::{Asks, Refused};
use crate::spots;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError};

use crate::i18n::t;
use crate::keymap::Action;
use crate::search::{self, Flags, Hit, Query, Summary};

/// Hits (and the end message) a search can have waiting for the UI: all it
/// can send, so the walkers never wait for a tick.
const QUEUE: usize = search::MAX_RESULTS + 2;
/// Hits taken from the queue per UI tick.
const APPLY_PER_TICK: usize = 1000;

pub(crate) enum Msg {
    Hit(Hit),
    Done(Summary),
    /// The search could not run (a remote one: no folder, no connection).
    Failed(String),
    /// Which tool a remote search runs with (`rg`, `grep`, `find`).
    Tool(&'static str),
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
    what: What,
    slots: Slots,
    tx: SyncSender<Msg>,
}

enum What {
    /// A walk below the folder.
    Walk(Query, search::Env),
    /// A question to the system's index.
    Index(crate::name_index::Job, Arc<crate::follow_src::Kill>),
}

pub struct SearchView {
    pub root: PathBuf,
    /// The name pattern and the text as typed, for the title.
    pub pattern: String,
    pub text: Option<String>,
    /// Regex and case, as the search ran.
    pub flags: Flags,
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
    /// The server searched, for a search on a remote panel.
    pub session: Option<Arc<crate::session::RemoteSession>>,
    /// Why the search could not run (shown with [`State::Failed`]).
    pub error: Option<String>,
    /// The tool a remote search runs with (or the index asked), for the
    /// title.
    pub tool: Option<&'static str>,
    /// The whole computer was searched: the hits have full paths.
    pub whole: bool,
    /// Stops a remote search's `ssh` child.
    kill: Option<Arc<crate::follow_src::Kill>>,
    /// A content search: the other half of a wide page shows the lines
    /// around the hit under the cursor.
    pub preview_on: bool,
    /// Hits whose lines are not read for the preview (it would download).
    pub away: crate::cloud::AwayPath,
    pub opened: crate::cloud::AwayOpened,
    /// The preview on the whole page (Alt+Q).
    pub preview_full: bool,
    /// The results on the left half (the active panel's side).
    pub results_left: bool,
    /// Hide secret `.env` values in search hits and the preview pane.
    mask_env: bool,
    pv: PreviewState,
}

/// Lines of a file around a line, for the preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    /// The file (below the root) and the line it is around.
    pub key: (PathBuf, usize),
    /// The number (1-based) of `lines[0]`.
    pub first: usize,
    pub lines: Vec<String>,
}

/// A preview read: the hit (file below the root, line) and what came.
type Read = ((PathBuf, usize), Result<Window, String>);

/// The preview read on a worker: the hit it is for, and what came.
///
/// One reader thread serves the page: a request waits in a one-place slot
/// (the newest replaces an older one not yet taken), and a read under way
/// stops when a newer request comes. A reader stuck on a dead mount holds
/// one thread, not one per cursor move.
#[derive(Default)]
struct PreviewState {
    want: Option<(PathBuf, usize)>,
    got: Option<Read>,
    rx: Option<Receiver<Read>>,
    /// The request for the reader, numbered.
    slot: Arc<(std::sync::Mutex<Option<Request>>, std::sync::Condvar)>,
    /// The number of the newest request (a read of an older one stops).
    newest: Arc<std::sync::atomic::AtomicU64>,
    /// The page is closed: the reader ends.
    closed: Arc<AtomicBool>,
    /// Reader threads started.
    threads: usize,
    /// Where readers send, to start another.
    tx: Option<mpsc::Sender<Read>>,
    /// When the hit wanted was asked for, until it came.
    asked: Option<std::time::Instant>,
    /// The text as matched, to mark it in the preview.
    needle: Option<search::Needle>,
}

/// A reader that has not answered for this long is taken as stuck (a dead
/// mount): the next hit gets another reader, up to [`MAX_READERS`].
const STUCK: std::time::Duration = std::time::Duration::from_secs(3);
const MAX_READERS: usize = 4;

/// A read asked of the preview reader: its number, the hit, the file.
type Request = (u64, (PathBuf, usize), PathBuf);

/// The preview reader: takes the newest request, reads it, sends it; ends
/// when the page closes or nobody listens.
fn preview_reader(
    slot: Arc<(std::sync::Mutex<Option<Request>>, std::sync::Condvar)>,
    newest: Arc<std::sync::atomic::AtomicU64>,
    closed: Arc<AtomicBool>,
    tx: mpsc::Sender<Read>,
    (away, opened): (crate::cloud::AwayPath, crate::cloud::AwayOpened),
    mask_env: bool,
) {
    loop {
        let (num, key, path) = {
            let (lock, wake) = &*slot;
            let mut req = lock.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if closed.load(Ordering::Relaxed) {
                    return;
                }
                if let Some(r) = req.take() {
                    break r;
                }
                req = wake.wait(req).unwrap_or_else(|e| e.into_inner());
            }
        };
        let stale = || closed.load(Ordering::Relaxed) || newest.load(Ordering::Relaxed) != num;
        // evicted since the search read it: not fetched just to be shown
        let asks = Asks {
            path: &*away,
            opened: &*opened,
        };
        let got = read_window_until(
            &path,
            key.1,
            (PREVIEW_BEFORE, PREVIEW_AFTER),
            (usize::MAX, usize::MAX),
            &asks,
            &stale,
        )
        .map(|mut w| {
            if mask_env && crate::env_guard::is_secret_env_resolved(&path) {
                w.lines = crate::envfile::mask_lines_from(&w.lines, w.first > 1);
            }
            Window {
                key: key.clone(),
                ..w
            }
        });
        if stale() {
            continue;
        }
        if tx.send((key, got)).is_err() {
            return;
        }
    }
}

/// Lines shown before and after the hit's line.
const PREVIEW_BEFORE: usize = 60;
const PREVIEW_AFTER: usize = 120;

/// Lines `line - before ..= line + after` of `path` (1-based, clamped),
/// without their breaks; a binary file, one too big or one that cannot be
/// read is an error. A line longer than a read part keeps its first part.
pub fn read_window(
    path: &Path,
    line: usize,
    before: usize,
    after: usize,
) -> Result<Window, String> {
    let all = (usize::MAX, usize::MAX);
    read_window_until(path, line, (before, after), all, &Asks::BIDDEN, &|| false)
}

/// Lines around `line` for the viewer, at most about [`VIEW_BYTES`] and
/// [`VIEW_LINES`] of them (half before the line at most, the line, then
/// what fits), cleaned as the viewer shows a file: the file is untrusted,
/// and no escape sequence reaches the terminal.
pub fn read_view_window(path: &Path, line: usize) -> Result<Window, String> {
    let mut w = read_window_until(
        path,
        line,
        (usize::MAX, usize::MAX),
        (VIEW_BYTES, VIEW_LINES),
        &Asks::BIDDEN,
        &|| false,
    )?;
    for l in &mut w.lines {
        *l = crate::preview::clean_line(l);
    }
    Ok(w)
}

/// What [`read_view_window`] keeps (as the viewer reads a whole file).
pub const VIEW_BYTES: usize = 4 * 1024 * 1024;
pub const VIEW_LINES: usize = 100_000;

/// [`read_window`] that gives up when `stop` says so, and keeps at most
/// about `max` bytes and lines (half of each before `line`; the line itself
/// always). A line counts one byte more than its text, so empty lines
/// fill the room too. `asks`: whether it may be read at all.
fn read_window_until(
    path: &Path,
    line: usize,
    (before, after): (usize, usize),
    max: (usize, usize),
    asks: &Asks,
    stop: &dyn Fn() -> bool,
) -> Result<Window, String> {
    let (max_bytes, max_lines) = max;
    use std::io::{BufRead, BufReader, Read};
    let fail = |e: std::io::Error| crate::tr!("읽을 수 없음: {e}", "Cannot read: {e}");
    let (file, meta) = crate::cloud::open_here(path, asks).map_err(|why| match why {
        Refused::NotDownloaded => crate::cloud::not_downloaded_note(false),
        Refused::NotRegular => crate::i18n::t("일반 파일이 아님", "Not a regular file").into(),
        Refused::Io(e) => fail(e),
    })?;
    if meta.len() > search::MAX_FILE_BYTES {
        return Err(crate::i18n::t("파일이 너무 큼", "File too big").into());
    }
    let mut first = line.saturating_sub(before).max(1);
    let last = line.saturating_add(after);
    let mut reader = BufReader::with_capacity(PART as usize, file);
    let (mut n, mut continued) = (0usize, false);
    let mut chunk = Vec::new();
    let mut lines = std::collections::VecDeque::new();
    let mut bytes = 0usize;
    loop {
        if stop() {
            return Err(String::new());
        }
        chunk.clear();
        let got = (&mut reader)
            .take(PART)
            .read_until(b'\n', &mut chunk)
            .map_err(fail)?;
        if got == 0 {
            break;
        }
        if chunk.contains(&0) {
            return Err(crate::i18n::t("이진 파일", "Binary file").into());
        }
        let part_of_last = continued;
        continued = !chunk.ends_with(b"\n");
        if part_of_last {
            continue;
        }
        n += 1;
        if n > last {
            break;
        }
        if n >= first {
            if n > line && (bytes >= max_bytes || lines.len() >= max_lines) {
                break;
            }
            // as the search read it: composed, so the text is marked
            let text = search::line_text(&chunk);
            bytes += text.len() + 1;
            lines.push_back(text);
            // before the line: keep the last half of the room only
            while n < line && (bytes > max_bytes / 2 || lines.len() > max_lines / 2) {
                let gone = lines.pop_front().expect("over the room");
                bytes -= gone.len() + 1;
                first += 1;
            }
        }
    }
    Ok(Window {
        key: (path.to_path_buf(), line),
        first,
        lines: lines.into(),
    })
}

/// A line is read in parts of this many bytes (as the search reads it).
const PART: u64 = 64 * 1024;

impl Drop for SearchView {
    /// Closing the page stops the walk (the threads end by themselves; they
    /// are never joined here).
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(k) = &self.kill {
            k.close();
        }
        // under the lock: a reader about to wait sees it or is woken
        let (lock, wake) = &*self.pv.slot;
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        self.pv.closed.store(true, Ordering::Relaxed);
        wake.notify_all();
    }
}

/// Send, waiting for room only while the search is not cancelled (the queue
/// holds all a search sends, so this does not wait in practice).
pub(crate) fn deliver(
    tx: &SyncSender<Msg>,
    mut msg: Msg,
    cancel: &AtomicBool,
    waited: &AtomicUsize,
) -> bool {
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
            flags: Flags::default(),
            hits: Vec::new(),
            cursor: 0,
            scroll: 0,
            state,
            waited: Arc::default(),
            cancel: Arc::new(AtomicBool::new(false)),
            rx,
            launch: None,
            session: None,
            error: None,
            tool: None,
            whole: false,
            kill: None,
            preview_on: false,
            away: Arc::new(crate::cloud::path_not_downloaded),
            opened: Arc::new(crate::cloud::is_not_downloaded),
            preview_full: false,
            results_left: true,
            mask_env: true,
            pv: PreviewState::default(),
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

    /// [`SearchView::spawn`] with the text read as `flags` say; an error
    /// when it is no regular expression (nothing starts then).
    pub fn spawn_flagged(
        root: PathBuf,
        pattern: String,
        text: Option<String>,
        hidden: bool,
        flags: Flags,
        slots: Slots,
    ) -> Result<SearchView, String> {
        Self::spawn_flagged_env(root, pattern, text, hidden, flags, slots, true)
    }

    /// [`SearchView::spawn_flagged`] with an explicit `mask_env` setting.
    pub fn spawn_flagged_env(
        root: PathBuf,
        pattern: String,
        text: Option<String>,
        hidden: bool,
        flags: Flags,
        slots: Slots,
        mask_env: bool,
    ) -> Result<SearchView, String> {
        if let Some(t) = &text {
            search::Needle::compile(t, flags.regex, flags.case)?;
        }
        let mut env = search::Env::system();
        env.mask_env = mask_env;
        let mut view = Self::spawn_inner(root, pattern, text, hidden, slots, env, QUEUE, flags);
        view.try_start();
        Ok(view)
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
        let mut view = Self::spawn_inner(
            root,
            pattern,
            text,
            hidden,
            slots,
            env,
            queue,
            Flags::default(),
        );
        view.try_start();
        view
    }

    /// A view waiting to start (see [`try_start`](Self::try_start)).
    #[allow(clippy::too_many_arguments)]
    fn spawn_inner(
        root: PathBuf,
        pattern: String,
        text: Option<String>,
        hidden: bool,
        slots: Slots,
        env: search::Env,
        queue: usize,
        flags: Flags,
    ) -> SearchView {
        let query = Query {
            name: crate::pattern::Matcher::new(&pattern),
            text: text.clone(),
            show_hidden: hidden,
            flags,
        };
        let text_given = text.as_deref().is_some_and(|t| !t.is_empty());
        let needle = text
            .as_deref()
            .filter(|t| !t.is_empty())
            .and_then(|t| search::Needle::compile(t, flags.regex, flags.case).ok());
        let (tx, rx) = mpsc::sync_channel(queue);
        let mask_env = env.mask_env;
        SearchView {
            root,
            pattern,
            text,
            flags,
            hits: Vec::new(),
            cursor: 0,
            scroll: 0,
            state: State::Waiting,
            waited: Arc::default(),
            cancel: Arc::new(AtomicBool::new(false)),
            rx,
            session: None,
            error: None,
            tool: None,
            whole: false,
            kill: None,
            launch: Some(Launch {
                what: What::Walk(query, env),
                slots,
                tx,
            }),
            preview_on: text_given,
            away: Arc::new(crate::cloud::path_not_downloaded),
            opened: Arc::new(crate::cloud::is_not_downloaded),
            preview_full: false,
            results_left: true,
            mask_env,
            pv: PreviewState {
                needle,
                ..PreviewState::default()
            },
        }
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
        let Launch { what, tx, .. } = launch;
        let (cancel, root) = (Arc::clone(&self.cancel), self.root.clone());
        let waited = Arc::clone(&self.waited);
        let started = std::thread::Builder::new()
            .name("hdir-search".into())
            .spawn(move || {
                let (query, env) = match what {
                    What::Walk(query, env) => (query, env),
                    What::Index(job, kill) => {
                        crate::name_index::run(&job, &tx, &cancel, &kill, &waited, slot);
                        return;
                    }
                };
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

    /// A search of the whole computer by the system's index: names only.
    pub fn spawn_index(
        env: crate::name_index::Env,
        pattern: String,
        hidden: bool,
        slots: Slots,
    ) -> SearchView {
        let kill = Arc::new(crate::follow_src::Kill::default());
        let job = crate::name_index::Job {
            env,
            name: crate::pattern::Matcher::new(&pattern),
            hidden,
            most: search::MAX_RESULTS,
        };
        let mut view = Self::spawn_inner(
            PathBuf::from("/"),
            pattern,
            None,
            hidden,
            slots,
            search::Env::system(),
            QUEUE,
            Flags::default(),
        );
        if let Some(launch) = view.launch.as_mut() {
            launch.what = What::Index(job, Arc::clone(&kill));
        }
        view.kill = Some(kill);
        view.whole = true;
        view.try_start();
        view
    }

    /// Waiting for a slot or walking.
    pub fn running(&self) -> bool {
        matches!(self.state, State::Running | State::Waiting)
    }

    /// Take what the worker sent (at most [`APPLY_PER_TICK`] hits); true
    /// when something changed.
    pub fn poll(&mut self) -> bool {
        let hits = self.poll_hits();
        let preview = self.poll_preview();
        hits || preview
    }

    /// Why a command does nothing on these results. (Sending them to a panel
    /// is the app's to say.)
    pub fn why_not(&self, action: Action) -> Option<String> {
        let remote = self.session.is_some();
        match action {
            // (a server's file is not opened by the editor from here)
            Action::Edit if remote && self.current().is_some() => Some(
                crate::keymap::with_key_names(t(
                    "서버의 파일: Alt+O로 그 폴더에 가서 F4",
                    "A file on the server: Alt+O to its folder, then F4",
                ))
                .into(),
            ),
            Action::View | Action::Edit => match self.current() {
                None => Some(self.no_hit()),
                Some(hit) => hit.is_dir.then(|| {
                    t(
                        "폴더에는 못 씀: o로 그 자리에 가기",
                        "Not for a folder: o goes there",
                    )
                    .into()
                }),
            },
            Action::ShowFolder => self.current().is_none().then(|| self.no_hit()),
            Action::SearchRegex | Action::SearchCase => {
                let Some(text) = &self.text else {
                    return Some(
                        t(
                            "이름만 찾은 결과: 정규식·대소문자는 글자 찾기에만 씀",
                            "A name search: regex and case are for finding text",
                        )
                        .into(),
                    );
                };
                let mut flags = self.flags;
                if action == Action::SearchRegex {
                    flags.regex = !flags.regex;
                } else {
                    flags.case = !flags.case;
                }
                let e = search::Needle::compile(text, flags.regex, flags.case).err()?;
                let e = clean(&e.replace('\n', " "));
                Some(crate::tr!("정규식 오류: {e}", "Not a regex (정규식): {e}"))
            }
            Action::QuickView if !self.preview_on && self.session.is_some() => Some(
                t(
                    "서버에서 찾은 결과: 미리보기 없음",
                    "Results from a server: there is no preview",
                )
                .into(),
            ),
            Action::QuickView => (!self.preview_on).then(|| {
                t(
                    "이름만 찾은 결과: 미리보기 없음",
                    "A name search: there is no preview",
                )
                .into()
            }),
            _ => None,
        }
    }

    fn no_hit(&self) -> String {
        if self.running() {
            t(
                "검색 중: 결과가 나온 뒤에",
                "Searching: when there are results",
            )
            .into()
        } else {
            t("찾은 결과가 없음", "Nothing was found").into()
        }
    }

    /// The hit under the cursor as a preview key: a file and its line.
    fn preview_key(&self) -> Option<(PathBuf, usize)> {
        let h = self.current().filter(|h| !h.is_dir)?;
        Some((h.rel.clone(), h.line.as_ref()?.0))
    }

    /// Ask for the lines around the hit under the cursor (once per hit), and
    /// take what a worker read.
    fn poll_preview(&mut self) -> bool {
        if !self.preview_on {
            return false;
        }
        let key = self.preview_key();
        if let Some(key) = key.filter(|k| Some(k) != self.pv.want.as_ref()) {
            if self.pv.rx.is_none() {
                let (tx, rx) = mpsc::channel();
                self.pv.rx = Some(rx);
                self.pv.tx = Some(tx);
                self.start_reader();
            } else if self.pv.asked.is_some_and(|t| t.elapsed() > STUCK)
                && self.pv.threads < MAX_READERS
            {
                // the reader is stuck on the last hit: another takes this one
                self.start_reader();
            }
            self.pv.asked = Some(std::time::Instant::now());
            // the exact path, as F3 opens it (`foo.` is not `foo`)
            let path = crate::platform::exact(&self.root.join(&key.0));
            let num = self.pv.newest.fetch_add(1, Ordering::Relaxed) + 1;
            let (lock, wake) = &*self.pv.slot;
            *lock.lock().unwrap_or_else(|e| e.into_inner()) = Some((num, key.clone(), path));
            wake.notify_one();
            self.pv.want = Some(key);
        }
        let Some(rx) = &self.pv.rx else {
            return false;
        };
        let mut changed = false;
        loop {
            match rx.try_recv() {
                Ok(got) => {
                    if Some(&got.0) == self.pv.want.as_ref() {
                        self.pv.got = Some(got);
                        self.pv.asked = None;
                        changed = true;
                    }
                }
                Err(TryRecvError::Empty) => return changed,
                Err(TryRecvError::Disconnected) => {
                    // the reader died: the next hit starts another
                    self.pv.rx = None;
                    self.pv.want = None;
                    return changed;
                }
            }
        }
    }

    /// One more preview reader on the page's slot.
    fn start_reader(&mut self) {
        let Some(tx) = self.pv.tx.clone() else {
            return;
        };
        let (slot, newest, closed) = (
            Arc::clone(&self.pv.slot),
            Arc::clone(&self.pv.newest),
            Arc::clone(&self.pv.closed),
        );
        let away = (Arc::clone(&self.away), Arc::clone(&self.opened));
        let mask_env = self.mask_env;
        std::thread::spawn(move || preview_reader(slot, newest, closed, tx, away, mask_env));
        self.pv.threads += 1;
    }

    /// The lines around the hit under the cursor, once read.
    pub fn preview(&self) -> Option<&Window> {
        self.preview_result()?.as_ref().ok()
    }

    /// What the preview of the hit under the cursor came to.
    fn preview_result(&self) -> Option<&Result<Window, String>> {
        let key = self.preview_key()?;
        match &self.pv.got {
            Some((k, got)) if *k == key => Some(got),
            _ => None,
        }
    }

    /// Preview reader threads started for this page (tests).
    #[cfg(test)]
    pub fn preview_threads(&self) -> usize {
        self.pv.threads
    }

    /// Show `w` as read (tests).
    #[cfg(test)]
    pub fn set_window(&mut self, w: Window) {
        self.pv.want = Some(w.key.clone());
        self.pv.got = Some((w.key.clone(), Ok(w)));
    }

    fn poll_hits(&mut self) -> bool {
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
                Ok(Msg::Tool(t)) => {
                    self.tool = Some(t);
                    changed = true;
                }
                Ok(Msg::Failed(why)) => {
                    self.state = State::Failed;
                    self.error = Some(why);
                    self.sort();
                    return true;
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
        let line = |h: &Hit| h.line.as_ref().map(|l| l.0);
        let kept = self.hits.get(self.cursor).map(|h| (h.rel.clone(), line(h)));
        search::sort_hits(&mut self.hits);
        if let Some((rel, n)) = kept
            && let Some(at) = self.hits.iter().position(|h| h.rel == rel && line(h) == n)
        {
            self.cursor = at;
        }
    }

    /// Stop the worker; the results so far stay.
    pub fn cancel(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(k) = &self.kill {
            k.close();
        }
        self.launch = None;
        if self.running() {
            // what was found and is still queued stays (workers send no
            // more once the flag is up)
            let mut ended = None;
            while let Ok(msg) = self.rx.try_recv() {
                match msg {
                    Msg::Hit(h) => self.hits.push(h),
                    Msg::Done(s) => ended = Some(s),
                    Msg::Failed(_) => {}
                    Msg::Tool(t) => self.tool = Some(t),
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
            State::Failed => match &self.error {
                Some(e) => crate::tr!("{n}개 찾음 (오류: {e})", "{n} found (error: {e})"),
                None => crate::tr!(
                    "{n}개 찾음 (오류로 중단됨)",
                    "{n} found (stopped by an error)"
                ),
            },
            State::Done(s) => {
                let mut out = crate::tr!("{n}개 찾음", "{n} found");
                if s.capped {
                    out.push_str(&crate::tr!(
                        " · 처음 {}개만 표시 (더 있음)",
                        " · first {} only, more exist",
                        search::MAX_RESULTS
                    ));
                }
                if s.trimmed > 0 {
                    out.push_str(&crate::tr!(
                        " · 파일 {}개는 처음 {}줄만",
                        " · {} files: first {} lines each",
                        s.trimmed,
                        search::PER_FILE
                    ));
                }
                if s.not_downloaded > 0 {
                    out.push_str(&crate::tr!(
                        " · 내려받지 않아 검색 안 함 {}",
                        " · {} not downloaded, not searched",
                        s.not_downloaded
                    ));
                }
                if s.hidden > 0 {
                    out.push_str(&crate::tr!(
                        " · 숨긴 것 {}개 뺌",
                        " · {} hidden not shown",
                        s.hidden
                    ));
                }
                if s.indexed_only {
                    out.push_str(crate::i18n::t(
                        " · 색인하는 폴더에서만",
                        " · in the indexed folders only",
                    ));
                }
                if s.everything_silent {
                    out.push_str(crate::i18n::t(
                        " · Everything은 답하지 못함",
                        " · Everything could not answer",
                    ));
                }
                if s.index_days > 0 {
                    out.push_str(&crate::tr!(
                        " · 색인은 {}일 전 것",
                        " · the index is {} days old",
                        s.index_days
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
        match self.session {
            // a server's path: no local spelling to keep
            Some(_) => self.root.join(&hit.rel),
            None => crate::platform::exact(&self.root.join(&hit.rel)),
        }
    }

    /// A search of `root` on the server of `session` (see
    /// [`crate::grep_remote`]): no walker slot, no preview of the lines
    /// (they are on the server). Closing the page kills the `ssh` child.
    pub fn spawn_remote(
        session: Arc<crate::session::RemoteSession>,
        root: PathBuf,
        pattern: String,
        text: Option<String>,
        hidden: bool,
        flags: Flags,
    ) -> SearchView {
        Self::spawn_remote_env(session, root, pattern, text, hidden, flags, true)
    }

    /// [`SearchView::spawn_remote`] with an explicit `mask_env` setting.
    pub fn spawn_remote_env(
        session: Arc<crate::session::RemoteSession>,
        root: PathBuf,
        pattern: String,
        text: Option<String>,
        hidden: bool,
        flags: Flags,
        mask_env: bool,
    ) -> SearchView {
        let (tx, rx) = mpsc::sync_channel(QUEUE);
        let text = text.filter(|t| !t.is_empty());
        let needle = text
            .as_deref()
            .and_then(|t| search::Needle::compile(t, flags.regex, flags.case).ok());
        let kill = Arc::new(crate::follow_src::Kill::default());
        let view = SearchView {
            root: root.clone(),
            pattern: pattern.clone(),
            text: text.clone(),
            flags,
            hits: Vec::new(),
            cursor: 0,
            scroll: 0,
            state: State::Running,
            waited: Arc::default(),
            cancel: Arc::new(AtomicBool::new(false)),
            rx,
            launch: None,
            session: Some(Arc::clone(&session)),
            error: None,
            tool: None,
            whole: false,
            kill: Some(Arc::clone(&kill)),
            preview_on: false,
            away: Arc::new(crate::cloud::path_not_downloaded),
            opened: Arc::new(crate::cloud::is_not_downloaded),
            preview_full: false,
            results_left: true,
            mask_env,
            pv: PreviewState {
                needle,
                ..PreviewState::default()
            },
        };
        let job = crate::grep_remote::Job {
            session,
            root,
            name: crate::pattern::Matcher::new(&pattern),
            text,
            flags,
            hidden,
            mask_env,
        };
        let (cancel, waited) = (Arc::clone(&view.cancel), Arc::clone(&view.waited));
        let failed = tx.clone();
        let started = std::thread::Builder::new()
            .name("hdir-grep-ssh".into())
            .spawn(move || crate::grep_remote::run(job, &tx, &cancel, &kill, &waited));
        if let Err(e) = started {
            let _ = failed.try_send(Msg::Failed(e.to_string()));
        }
        view
    }
}

/// A character that must not reach the screen as itself: a control character
/// (a newline in a name) or an invisible format character that hides or
/// reorders text (zero-width, bidi marks and overrides, the BOM, tags).
pub(crate) fn is_unsafe(c: char) -> bool {
    c.is_control()
        || c == crate::ui::CARET
        || matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}' | '\u{2028}' | '\u{2029}' | '\u{2060}'..='\u{2064}' | '\u{061C}' | '\u{00AD}' | '\u{180E}' | '\u{FFF9}'..='\u{FFFB}' | '\u{E0001}'..='\u{E007F}')
}

/// Unsafe characters (see [`is_unsafe`]) become `?`.
pub(crate) fn clean(s: &str) -> String {
    s.chars()
        .map(|c| if is_unsafe(c) { '?' } else { c })
        .collect()
}

/// Unsafe characters written out (`\n`, `\t`, `\u{202e}`), for a text that
/// must name exactly what it stands for. Everything else stays as it is.
pub(crate) fn escaped(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if is_unsafe(c) {
            out.extend(c.escape_default());
        } else {
            out.push(c);
        }
    }
    out
}

/// `text` without the characters that do not show, for what somebody pastes:
/// it is to be what is seen. Ends of lines stay, and a joiner between letters
/// that it can join (some scripts, the parts of an emoji); in a token or an
/// address, which are ASCII, it would only not be seen.
pub(crate) fn only_seen(text: &str) -> String {
    let joins = |c: char| !c.is_ascii() && !is_unsafe(c);
    let mut before = ' ';
    let mut letters = text.chars().peekable();
    let mut seen = String::with_capacity(text.len());
    while let Some(c) = letters.next() {
        let keep = match c {
            '\n' => true,
            '\u{200C}' | '\u{200D}' => joins(before) && letters.peek().copied().is_some_and(joins),
            _ => !is_unsafe(c),
        };
        if keep {
            before = c;
            seen.push(c);
        }
    }
    seen
}

/// Path text with unsafe characters made harmless; a folder ends in the
/// separator.
fn name_text(h: &Hit) -> String {
    let rel = clean(&h.rel.to_string_lossy());
    if h.is_dir {
        format!("{rel}{}", std::path::MAIN_SEPARATOR)
    } else {
        rel
    }
}

/// The path (and `:line  snippet`) in `room` cells, padded to `room`, in
/// pieces: `true` for the text that matched.
///
/// What is cut is the folder part, on its left (`…/dir/name.txt`), so the
/// file name stays. A content hit that does not fit gives its path at most
/// half the room (cut on the left like above) so that `name:line` and at
/// least [`MIN_SNIPPET`] cells of the snippet show; the snippet is cut at its
/// right end.
fn left_parts(h: &Hit, room: usize) -> Vec<(String, bool)> {
    use unicode_width::UnicodeWidthStr;
    let Some((n, snippet)) = &h.line else {
        let text = crate::ui::fit_width(&crate::ui::tail_width(&name_text(h), room), room);
        return vec![(text, false)];
    };
    let rel = name_text(h);
    let tag = format!(":{n}  ");
    let snippet = clean(snippet);
    let (text, at) = if rel.width() + tag.width() + snippet.width() <= room {
        let head = format!("{rel}{tag}");
        let at = head.chars().count();
        (crate::ui::fit_width(&format!("{head}{snippet}"), room), at)
    } else {
        let head_room = (room / 2)
            .min(room.saturating_sub(tag.width() + MIN_SNIPPET))
            .max(1);
        let head = format!("{}{tag}", crate::ui::tail_width(&rel, head_room));
        let tail = crate::ui::fit_width(&snippet, room.saturating_sub(head.width()));
        let at = head.chars().count();
        (crate::ui::fit_width(&format!("{head}{tail}"), room), at)
    };
    marked(&text, at, &snippet, &h.spans)
}

/// `text` in pieces, the snippet starting at char `at`: a char is marked
/// when it is the snippet's own char (not the `…` of a cut) in a span.
fn marked(text: &str, at: usize, snippet: &str, spans: &[(usize, usize)]) -> Vec<(String, bool)> {
    let snip: Vec<char> = snippet.chars().collect();
    let mut out: Vec<(String, bool)> = Vec::new();
    for (i, c) in text.chars().enumerate() {
        let j = i.wrapping_sub(at);
        let on =
            i >= at && snip.get(j) == Some(&c) && spans.iter().any(|&(s, e)| (s..e).contains(&j));
        match out.last_mut() {
            Some((piece, mark)) if *mark == on => piece.push(c),
            _ => out.push((c.to_string(), on)),
        }
    }
    out
}

/// The path keeps at least this many cells while a column is drawn.
const MIN_PATH: usize = 40;
/// A content hit keeps this much of its snippet when the path is cut.
const MIN_SNIPPET: usize = 8;

/// Which columns a row of `w` cells has, and what is left for the path.
/// Columns go time first, then date, then size, so that the path keeps
/// [`MIN_PATH`] cells. Depends on `w` only: columns never move.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RowCols {
    path: usize,
    size: bool,
    date: bool,
    time: bool,
}

/// Cells of each column, with the space before it.
const SIZE_CELLS: usize = 1 + crate::classic::SIZE_W;
const DATE_CELLS: usize = 1 + crate::classic::DATE_W;
const TIME_CELLS: usize = 1 + crate::classic::TIME_W;

fn row_cols(w: usize) -> RowCols {
    let (size, date, time) = if w >= MIN_PATH + SIZE_CELLS + DATE_CELLS + TIME_CELLS {
        (true, true, true)
    } else if w >= MIN_PATH + SIZE_CELLS + DATE_CELLS {
        (true, true, false)
    } else if w >= MIN_PATH + SIZE_CELLS {
        (true, false, false)
    } else {
        (false, false, false)
    };
    let fixed = [(size, SIZE_CELLS), (date, DATE_CELLS), (time, TIME_CELLS)]
        .iter()
        .filter(|c| c.0)
        .map(|c| c.1)
        .sum::<usize>();
    RowCols {
        path: w - fixed,
        size,
        date,
        time,
    }
}

type LocalFn<'a> = &'a dyn Fn(std::time::SystemTime) -> Option<crate::clock::LocalTime>;

/// One row, exactly `w` cells, in pieces (`true`: the text that matched):
/// the path on the left, then right-aligned size, date and time as the
/// Classic list writes them. What is not known (a hit that could not be
/// read) is blank.
fn row_parts(h: &Hit, w: usize, local: LocalFn) -> Vec<(String, bool)> {
    let c = row_cols(w);
    let mut parts = left_parts(h, c.path);
    let mut out = String::new();
    if c.size {
        let size = match (h.is_dir, h.size) {
            (true, _) => crate::classic::size_label(true, 0),
            (false, Some(n)) => crate::classic::size_label(false, n),
            (false, None) => String::new(),
        };
        out.push_str(&format!(" {size:>w$}", w = crate::classic::SIZE_W));
    }
    let when = h.modified.and_then(local);
    if c.date {
        let d = when.map(|l| l.short_date()).unwrap_or_default();
        out.push_str(&format!(" {d:>w$}", w = crate::classic::DATE_W));
    }
    if c.time {
        let t = when.map(|l| l.short_time()).unwrap_or_default();
        out.push_str(&format!(" {t:>w$}", w = crate::classic::TIME_W));
    }
    parts.push((out, false));
    parts
}

pub fn render(
    frame: &mut ratatui::Frame,
    view: &mut SearchView,
    theme: &crate::theme::Theme,
    hint: &str,
) {
    render_with(frame, view, theme, hint, &|t| {
        crate::clock::local(crate::clock::unix_secs(t))
    });
}

/// [`render`] with the clock's zone replaceable (tests).
pub fn render_with(
    frame: &mut ratatui::Frame,
    view: &mut SearchView,
    theme: &crate::theme::Theme,
    hint: &str,
    local: LocalFn,
) {
    let area = frame.area();
    if view.preview_on && view.preview_full {
        // the whole page: no split, so any width
        render_preview(frame, area, view, theme, hint);
        return;
    }
    if !view.preview_on || area.width < MIN_SPLIT {
        render_results(frame, area, view, theme, hint, local);
        return;
    }
    let half = area.width / 2;
    let left = ratatui::layout::Rect {
        width: half,
        ..area
    };
    let right = ratatui::layout::Rect {
        x: area.x + half,
        width: area.width - half,
        ..area
    };
    let (results, preview) = if view.results_left {
        (left, right)
    } else {
        (right, left)
    };
    render_results(frame, results, view, theme, hint, local);
    render_preview(frame, preview, view, theme, "");
}

/// A page narrower than this shows the results only.
const MIN_SPLIT: u16 = 100;

/// The lines around the hit under the cursor, numbered, its line marked and
/// the text matched in every line marked.
fn render_preview(
    frame: &mut ratatui::Frame,
    area: ratatui::layout::Rect,
    view: &SearchView,
    theme: &crate::theme::Theme,
    hint: &str,
) {
    use ratatui::style::{Modifier, Style};
    use ratatui::text::{Line, Span};
    use ratatui::widgets::{Block, Borders, Paragraph};
    let base = Style::default().fg(theme.fg).bg(theme.bg);
    let title = match view.current() {
        Some(h) => match &h.line {
            Some((n, _)) => format!(" {}:{n} ", clean(&h.rel.to_string_lossy())),
            None => format!(" {} ", clean(&h.rel.to_string_lossy())),
        },
        None => String::new(),
    };
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border).bg(theme.bg))
        .title(
            crate::ui::fit_width(&title, area.width.saturating_sub(2) as usize)
                .trim_end()
                .to_string(),
        )
        .style(base);
    if !hint.is_empty() {
        block = block.title_bottom(format!(" {hint} "));
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let (h, w) = (inner.height as usize, inner.width as usize);
    let lines: Vec<Line> = match view.preview_result() {
        None if view.preview_key().is_some() => {
            vec![Line::styled(crate::i18n::t("읽는 중…", "Reading…"), base)]
        }
        None => Vec::new(),
        Some(Err(e)) => vec![Line::styled(clean(e), base)],
        Some(Ok(win)) => {
            let at = win.key.1.saturating_sub(win.first);
            let start = at
                .saturating_sub(h / 3)
                .min(win.lines.len().saturating_sub(h));
            let digits = (win.first + win.lines.len()).max(1).to_string().len();
            let mark = base.fg(theme.selected).add_modifier(Modifier::BOLD);
            let here = Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg);
            win.lines
                .iter()
                .enumerate()
                .skip(start)
                .take(h)
                .map(|(i, text)| {
                    let n = win.first + i;
                    let num = format!("{n:>digits$} │ ");
                    let shown = clean(&text.replace('\t', "    "));
                    let spans = view
                        .pv
                        .needle
                        .as_ref()
                        .map(|nd| nd.spans(&shown))
                        .unwrap_or_default();
                    let row = crate::ui::fit_width(&format!("{num}{shown}"), w);
                    let at_num = num.chars().count();
                    let num_style = if i == at { here } else { base.fg(theme.border) };
                    let mut out = vec![Span::styled(
                        row.chars().take(at_num).collect::<String>(),
                        num_style,
                    )];
                    let rest: String = row.chars().skip(at_num).collect();
                    for (piece, on) in marked(&rest, 0, &shown, &spans) {
                        out.push(Span::styled(piece, if on { mark } else { base }));
                    }
                    Line::from(out)
                })
                .collect()
        }
    };
    frame.render_widget(Paragraph::new(lines).style(base), inner);
}

/// The results list in `area`.
fn render_results(
    frame: &mut ratatui::Frame,
    area: ratatui::layout::Rect,
    view: &mut SearchView,
    theme: &crate::theme::Theme,
    hint: &str,
    local: LocalFn,
) {
    use ratatui::style::{Modifier, Style};
    use ratatui::text::{Line, Span};
    use ratatui::widgets::{Block, Borders, Paragraph};
    let base = Style::default().fg(theme.fg).bg(theme.bg);
    let mut title = format!(
        "{}: {}",
        crate::i18n::t("파일 찾기", "Find files"),
        view.pattern
    );
    if let Some(t) = &view.text {
        title.push_str(&format!(" · \"{}\"", clean(t)));
        if view.flags.regex {
            title.push_str(crate::i18n::t(" · 정규식(regex)", " · regex"));
        }
        if view.flags.case {
            title.push_str(" · Aa");
        }
    }
    match (&view.session, view.tool) {
        (Some(s), tool) => {
            title.push_str(&format!(
                " @ {}:{}",
                s.name,
                clean(&view.root.to_string_lossy())
            ));
            if let Some(t) = tool {
                title.push_str(&format!(" ({t})"));
            }
        }
        (None, tool) if view.whole => {
            title.push_str(t(" @ 컴퓨터 전체", " @ the whole computer"));
            if let Some(tool) = tool {
                title.push_str(&format!(" ({tool})"));
            }
        }
        (None, _) => title.push_str(&format!(" @ {}", crate::ui::tilde_path(&view.root))),
    }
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
    spots::note_lines(inner, view.scroll, view.cursor, view.hits.len());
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
            // the match: in the theme's mark colour, underlined on the cursor
            let mark = if i == view.cursor {
                style.add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
            } else {
                style.fg(theme.selected).add_modifier(Modifier::BOLD)
            };
            let spans: Vec<Span> = row_parts(hit, w, local)
                .into_iter()
                .map(|(text, on)| Span::styled(text, if on { mark } else { style }))
                .collect();
            Line::from(spans).style(style)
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

    #[test]
    fn escaped_writes_out_what_would_not_show_and_leaves_the_rest() {
        let name = "a\nb\tc\rd\u{202e}e\u{200b}f\u{7}";
        assert_eq!(escaped(name), r"a\nb\tc\rd\u{202e}e\u{200b}f\u{7}");
        // spaces, quotes, backslashes and 한글 are what they look like
        let plain = r"cp 'a  b' \x 한글";
        assert_eq!(escaped(plain), plain);
    }

    fn wait(v: &mut SearchView) {
        let t = Instant::now();
        while v.running() {
            v.poll();
            assert!(t.elapsed() < Duration::from_secs(30), "search timed out");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn hit(rel: &str, line: Option<(usize, &str)>) -> Hit {
        Hit {
            rel: PathBuf::from(rel),
            is_dir: false,
            line: line.map(|(n, s)| (n, s.to_string())),
            ..Default::default()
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
            flags: Flags::default(),
            hits,
            cursor: 0,
            scroll: 0,
            state,
            waited: Arc::default(),
            cancel: Arc::new(AtomicBool::new(false)),
            rx,
            launch: None,
            session: None,
            error: None,
            tool: None,
            whole: false,
            kill: None,
            preview_on: false,
            away: Arc::new(crate::cloud::path_not_downloaded),
            opened: Arc::new(crate::cloud::is_not_downloaded),
            preview_full: false,
            results_left: true,
            mask_env: true,
            pv: PreviewState::default(),
        };
        (view, tx)
    }

    fn slots(limit: usize) -> (Slots, Arc<AtomicUsize>) {
        let live = Arc::new(AtomicUsize::new(0));
        (Slots::new(Arc::clone(&live), limit), live)
    }

    /// Every time is 2026-12-19 7:11 pm, in any zone.
    fn fixed_local(_: std::time::SystemTime) -> Option<crate::clock::LocalTime> {
        Some(crate::clock::LocalTime {
            year: 2026,
            month: 12,
            day: 19,
            hour: 19,
            minute: 11,
            weekday: 6,
        })
    }

    fn drawn(v: &mut SearchView, w: u16, h: u16) -> Vec<String> {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        let theme = crate::theme::resolve("mdir", &[]).0;
        t.draw(|f| render_with(f, v, &theme, "Esc", &fixed_local))
            .unwrap();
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
    fn the_sort_at_the_end_keeps_the_cursor_on_its_line() {
        let (mut v, tx) = fed(vec![], State::Running);
        for (rel, n) in [("b", 7), ("a", 9), ("b", 2), ("a", 1)] {
            tx.send(Msg::Hit(hit(rel, Some((n, "x"))))).unwrap();
        }
        v.poll();
        v.cursor = 2; // b:2
        tx.send(Msg::Done(Summary::default())).unwrap();
        v.poll();
        let order: Vec<_> = v
            .hits
            .iter()
            .map(|h| {
                (
                    h.rel.to_string_lossy().into_owned(),
                    h.line.as_ref().unwrap().0,
                )
            })
            .collect();
        assert_eq!(
            order,
            [
                ("a".into(), 1),
                ("a".into(), 9),
                ("b".into(), 2),
                ("b".into(), 7)
            ]
        );
        assert_eq!(v.cursor, 2, "still on b:2");
    }

    #[test]
    fn the_title_says_regex_and_case_and_the_match_is_marked() {
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let mut h = hit("a.txt", Some((3, "say needle twice: needle")));
        h.spans = vec![(4, 10), (18, 24)];
        let mut v = view_with(vec![hit("z.txt", Some((1, "x"))), h], State::Running);
        v.flags = Flags {
            regex: true,
            case: true,
        };
        let mut t = Terminal::new(TestBackend::new(80, 6)).unwrap();
        let theme = crate::theme::resolve("mdir", &[]).0;
        t.draw(|f| render_with(f, &mut v, &theme, "Esc", &fixed_local))
            .unwrap();
        let buf = t.backend().buffer().clone();
        let row =
            |y: u16| -> String { (0..80).map(|x| buf[(x, y)].symbol().to_string()).collect() };
        assert!(
            row(0).contains("regex") && row(0).contains("Aa"),
            "{}",
            row(0)
        );
        // row 2 is the second hit: find where "needle" is drawn on it
        let text = row(2);
        let at = text.find("needle").expect(&text);
        let x = text[..at].chars().count() as u16;
        use ratatui::style::Modifier;
        let bold = |x: u16| buf[(x, 2)].modifier.contains(Modifier::BOLD);
        assert!(bold(x) && bold(x + 5), "the match is marked");
        assert!(!bold(x - 1) && !bold(x + 6), "only the match");
        // the cursor row keeps its colour, the match is underlined there
        v.cursor = 1;
        t.draw(|f| render_with(f, &mut v, &theme, "Esc", &fixed_local))
            .unwrap();
        let buf = t.backend().buffer().clone();
        assert!(buf[(x, 2)].modifier.contains(Modifier::UNDERLINED));
        assert_eq!(buf[(x, 2)].bg, theme.cursor_bg);
    }

    #[test]
    fn a_window_of_lines_around_a_line_is_read() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("w.txt");
        let body: String = (1..=50).map(|i| format!("l{i}\r\n")).collect();
        std::fs::write(&p, body).unwrap();
        let w = read_window(&p, 20, 3, 2).unwrap();
        assert_eq!(w.first, 17);
        assert_eq!(w.lines, ["l17", "l18", "l19", "l20", "l21", "l22"]);
        let w = read_window(&p, 2, 5, 1).unwrap();
        assert_eq!((w.first, w.lines.len()), (1, 3));
        let w = read_window(&p, 50, 1, 9).unwrap();
        assert_eq!(w.lines, ["l49", "l50"]);
        // jamo Hangul comes composed, as the search matched it
        std::fs::write(&p, "\u{1112}\u{1161}\u{11ab}\n").unwrap();
        assert_eq!(read_window(&p, 1, 0, 0).unwrap().lines, ["한"]);
        std::fs::write(&p, b"a\0b").unwrap();
        assert!(read_window(&p, 1, 1, 1).is_err(), "binary");
        assert!(read_window(&t.path().join("gone"), 1, 1, 1).is_err());
    }

    #[test]
    fn the_preview_does_not_read_a_hit_that_is_not_downloaded() {
        for by_path in [true, false] {
            let t = tempfile::tempdir().unwrap();
            std::fs::write(t.path().join("a.txt"), "needle a\n").unwrap();
            let mut v = SearchView::spawn_flagged(
                t.path().to_path_buf(),
                "*".into(),
                Some("needle".into()),
                false,
                Flags::default(),
                slots(2).0,
            )
            .unwrap();
            // gone to the cloud after the search read it (before any poll, which
            // is what asks for the preview)
            if by_path {
                v.away = Arc::new(|p| p.ends_with("a.txt"));
            } else {
                // even after its path was asked about
                v.opened = Arc::new(|_| true);
            }
            wait(&mut v);
            let start = Instant::now();
            let got = loop {
                v.poll();
                if let Some(got) = v.preview_result() {
                    break got.clone().map(|w| w.lines);
                }
                assert!(start.elapsed() < Duration::from_secs(30), "no preview");
                std::thread::sleep(Duration::from_millis(2));
            };
            assert_eq!(got, Err(crate::cloud::not_downloaded_note(false)));
        }
    }

    #[test]
    fn the_preview_follows_the_cursor() {
        let t = tempfile::tempdir().unwrap();
        std::fs::write(t.path().join("a.txt"), "x\nneedle a\n").unwrap();
        std::fs::write(t.path().join("b.txt"), "needle b\n").unwrap();
        let mut v = SearchView::spawn_flagged(
            t.path().to_path_buf(),
            "*".into(),
            Some("needle".into()),
            false,
            Flags::default(),
            slots(2).0,
        )
        .unwrap();
        wait(&mut v);
        // the sort keeps the cursor on the hit it was on: start at the top
        v.home();
        let shown = |v: &mut SearchView| {
            let start = Instant::now();
            loop {
                v.poll();
                if let Some(w) = v.preview() {
                    return w.clone();
                }
                assert!(start.elapsed() < Duration::from_secs(30), "no preview");
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        let w = shown(&mut v);
        assert!(w.lines.contains(&"needle a".to_string()), "{w:?}");
        v.move_by(1);
        assert!(
            v.preview().is_none(),
            "the old one is not shown for the new line"
        );
        let w = shown(&mut v);
        assert_eq!(w.lines, ["needle b"]);
    }

    #[test]
    fn a_wide_page_shows_the_preview_beside_the_results_on_the_other_side() {
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let mut h = hit("a.txt", Some((3, "the needle line")));
        h.spans = vec![(4, 10)];
        let mut v = view_with(vec![h], State::Done(Summary::default()));
        v.preview_on = true;
        v.set_window(Window {
            key: (PathBuf::from("a.txt"), 3),
            first: 2,
            lines: vec!["before".into(), "the needle line".into(), "after".into()],
        });
        let rows = drawn(&mut v, 120, 8);
        let right = |r: &String| r.chars().skip(60).collect::<String>();
        assert!(
            rows.iter()
                .any(|r| right(r).contains("3 │ the needle line")),
            "{rows:#?}"
        );
        assert!(
            rows.iter().any(|r| right(r).contains("2 │ before")),
            "{rows:#?}"
        );
        assert!(
            rows.iter()
                .any(|r| r.chars().take(60).collect::<String>().contains("a.txt:3"))
        );
        // the results on the right when the right panel is the active one
        v.results_left = false;
        let rows = drawn(&mut v, 120, 8);
        assert!(
            rows.iter().any(|r| right(r).contains("a.txt:3")),
            "{rows:#?}"
        );
        assert!(rows.iter().any(|r| {
            r.chars()
                .take(60)
                .collect::<String>()
                .contains("3 │ the needle line")
        }));
        // the preview on the whole page
        v.preview_full = true;
        let rows = drawn(&mut v, 120, 8);
        assert!(
            !rows.iter().any(|r| r.contains("a.txt:3  the")),
            "{rows:#?}"
        );
        assert!(rows.iter().any(|r| r.contains("3 │ the needle line")));
        // a narrow page has no room beside: the results only, but the
        // whole-page preview still works, its hint at the bottom
        let rows = drawn(&mut v, 80, 8);
        assert!(
            rows.iter().any(|r| r.contains("3 │ the needle line")),
            "{rows:#?}"
        );
        assert!(rows[7].contains("Esc"), "{rows:#?}");
        v.preview_full = false;
        let rows = drawn(&mut v, 80, 8);
        assert!(!rows.iter().any(|r| r.contains("│ before")), "{rows:#?}");
    }

    #[test]
    fn one_preview_reader_serves_every_hit_the_cursor_passes() {
        let t = tempfile::tempdir().unwrap();
        for i in 0..6 {
            std::fs::write(t.path().join(format!("{i}.txt")), "needle\n").unwrap();
        }
        let mut v = SearchView::spawn_flagged(
            t.path().to_path_buf(),
            "*".into(),
            Some("needle".into()),
            false,
            Flags::default(),
            slots(2).0,
        )
        .unwrap();
        wait(&mut v);
        v.home();
        for _ in 0..5 {
            v.poll();
            v.move_by(1);
        }
        let start = Instant::now();
        while v.preview().is_none() {
            v.poll();
            assert!(start.elapsed() < Duration::from_secs(30), "no preview");
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(v.preview().unwrap().key.0, PathBuf::from("5.txt"));
        assert_eq!(v.preview_threads(), 1, "one reader, not one per hit");
    }

    #[test]
    fn the_split_starts_at_a_hundred_cells_and_a_low_page_draws() {
        let mut v = view_with(
            vec![hit("a.txt", Some((1, "x")))],
            State::Done(Summary::default()),
        );
        v.preview_on = true;
        v.set_window(Window {
            key: (PathBuf::from("a.txt"), 1),
            first: 1,
            lines: vec!["x".into()],
        });
        assert!(!drawn(&mut v, 99, 6).iter().any(|r| r.contains("1 │ x")));
        assert!(drawn(&mut v, 100, 6).iter().any(|r| r.contains("1 │ x")));
        for h in 0..4 {
            drawn(&mut v, 120, h);
            v.preview_full = !v.preview_full;
            drawn(&mut v, 120, h);
            v.preview_full = !v.preview_full;
        }
    }

    #[test]
    fn the_viewer_window_is_cleaned_and_bounded_in_lines() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("e.txt");
        std::fs::write(&p, "a\x1b[31mb\tc\n").unwrap();
        let w = read_view_window(&p, 1).unwrap();
        assert_eq!(w.lines, ["a·[31mb    c"], "no escape reaches the screen");
        // empty lines still count: the window does not grow past its cap
        let mut body = "\n".repeat(300_000);
        body.push_str("end\n");
        std::fs::write(&p, body).unwrap();
        let w = read_view_window(&p, 300_001).unwrap();
        assert!(w.lines.len() <= VIEW_LINES + 1, "{}", w.lines.len());
        assert_eq!(w.lines.last().map(String::as_str), Some("end"));
        assert_eq!(w.first + w.lines.len() - 1, 300_001);
    }

    mod remote {
        use super::*;
        use crate::testutil::{FakeChild, FakeStreamCmd};

        fn start(text: Option<&str>) -> (Arc<FakeStreamCmd>, FakeChild, SearchView) {
            let cmd = FakeStreamCmd::new();
            let child = cmd.child();
            let v = SearchView::spawn_remote(
                cmd.session(),
                PathBuf::from("/srv/my dir"),
                "*.txt".into(),
                text.map(String::from),
                false,
                Flags::default(),
            );
            (cmd, child, v)
        }

        fn settle(v: &mut SearchView) {
            let t = Instant::now();
            while v.running() {
                v.poll();
                assert!(t.elapsed() < Duration::from_secs(30), "search timed out");
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        #[test]
        fn hits_stream_from_the_server_through_the_name_filter() {
            crate::i18n::set_lang(crate::i18n::Lang::En);
            let (cmd, child, mut v) = start(Some("needle"));
            child.stdout(b"hdir-grep:nul\n./a.txt\x002:the needle\n./b.rs\x001:needle\n");
            child.stdout(b"./.h/c.txt\x001:needle\n./d d/e.txt\x009:x needle\n");
            child.stderr(b"grep: ./locked: Permission denied\n");
            child.end(Some(2));
            settle(&mut v);
            let got: Vec<_> = v
                .hits
                .iter()
                .map(|h| {
                    (
                        h.rel.to_string_lossy().replace('\\', "/"),
                        h.line.clone().unwrap().0,
                    )
                })
                .collect();
            assert_eq!(
                got,
                [("a.txt".to_string(), 2), ("d d/e.txt".to_string(), 9)]
            );
            assert_eq!(v.hits[0].spans, [(4, 10)]);
            assert!(
                matches!(v.state, State::Done(s) if s.skipped == 1),
                "{:?}",
                v.state
            );
            assert!(!v.preview_on, "the lines are on the server");
            // the command searched that folder for that text
            let sent = cmd.remote_cmds();
            assert_eq!(
                sent[0].as_bytes(),
                crate::grep_remote::grep_cmd(
                    b"/srv/my dir",
                    Some("needle"),
                    Flags::default(),
                    false
                )
            );
            // a hit's path is the server's
            let p = v.path_of(&v.hits[1]);
            assert_eq!(
                &*crate::platform::remote_bytes(p.as_os_str()),
                b"/srv/my dir/d d/e.txt"
            );
        }

        #[test]
        fn no_match_is_a_finished_search_and_no_folder_is_an_error() {
            crate::i18n::set_lang(crate::i18n::Lang::En);
            let (_c, child, mut v) = start(Some("x"));
            child.stdout(b"hdir-grep:rg\n");
            child.end(Some(1));
            settle(&mut v);
            assert_eq!(v.state, State::Done(Summary::default()));
            let (_c, child, mut v) = start(Some("x"));
            child.stderr(b"sh: cd: /srv/my dir: No such file or directory\n");
            child.end(Some(2));
            settle(&mut v);
            assert_eq!(v.state, State::Failed);
            assert!(v.status().contains("No such file"), "{}", v.status());
        }

        #[test]
        fn the_title_says_which_tool_and_a_refused_regex_is_an_error() {
            crate::i18n::set_lang(crate::i18n::Lang::En);
            let (_c, child, mut v) = start(Some("x"));
            child.stdout(b"hdir-grep:nul\n");
            child.end(Some(1));
            settle(&mut v);
            assert_eq!(v.tool, Some("grep"));
            let (_c, child, mut v) = start(Some("(?i)x"));
            child.stdout(b"hdir-grep:bad\n");
            child.stderr(b"grep: Invalid preceding regular expression\n");
            child.end(Some(2));
            settle(&mut v);
            assert_eq!(v.state, State::Failed);
            assert!(v.status().contains("Invalid preceding"), "{}", v.status());
        }

        #[test]
        fn closing_the_page_kills_the_search_on_the_server() {
            let (_c, child, mut v) = start(None);
            child.stdout(b"hdir-grep:find\nf./a.txt\x00");
            let t = Instant::now();
            while v.hits.is_empty() {
                v.poll();
                assert!(t.elapsed() < Duration::from_secs(30));
                std::thread::sleep(Duration::from_millis(2));
            }
            v.cancel();
            child.wait_killed();
            assert_eq!(v.state, State::Cancelled);
            let (_c, child, v) = start(None);
            drop(v);
            child.wait_killed();
        }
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
            ..Summary::default()
        });
        assert_eq!(
            v.status(),
            "1 found · first 5000 only, more exist · 2 not read"
        );
        v.state = State::Done(Summary::default());
        assert_eq!(v.status(), "1 found");
        v.state = State::Done(Summary {
            skipped: 2,
            not_downloaded: 3,
            ..Summary::default()
        });
        assert_eq!(
            v.status(),
            "1 found · 3 not downloaded, not searched · 2 not read"
        );
        v.state = State::Done(Summary {
            found: 1,
            indexed_only: true,
            everything_silent: true,
            ..Summary::default()
        });
        assert_eq!(
            v.status(),
            "1 found · in the indexed folders only · Everything could not answer"
        );
        v.state = State::Done(Summary {
            found: 1,
            trimmed: 2,
            ..Summary::default()
        });
        assert_eq!(
            v.status(),
            format!("1 found · 2 files: first {} lines each", search::PER_FILE)
        );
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
            assert!(t.elapsed() < Duration::from_secs(30), "timed out: {what}");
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
            not_downloaded: 0,
            found: 2,
            capped: true,
            skipped: 3,
            cancelled: false,
            trimmed: 0,
            ..Summary::default()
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
            // the preview reads that file too, not the one without the dot
            v.cursor = v
                .hits
                .iter()
                .position(|h| h.rel == std::path::Path::new(rel))
                .unwrap();
            let start = Instant::now();
            let lines = loop {
                v.poll();
                if let Some(w) = v.preview() {
                    break w.lines.clone();
                }
                assert!(start.elapsed() < Duration::from_secs(30), "no preview");
                std::thread::sleep(Duration::from_millis(2));
            };
            assert_eq!(lines, [text], "{rel}");
        }
    }

    // ---- HDIR-213: size, date and time columns ----

    fn sized(rel: &str, size: u64) -> Hit {
        Hit {
            size: Some(size),
            modified: Some(std::time::UNIX_EPOCH),
            ..hit(rel, None)
        }
    }

    fn folder(rel: &str) -> Hit {
        Hit {
            is_dir: true,
            modified: Some(std::time::UNIX_EPOCH),
            ..hit(rel, None)
        }
    }

    /// The text between the frame's side bars of result row `i`.
    fn body(rows: &[String], i: usize) -> String {
        rows[1 + i]
            .trim_start_matches('│')
            .trim_end_matches('│')
            .to_string()
    }

    /// Display column where `needle` starts in `s`.
    fn col_of(s: &str, needle: &str) -> usize {
        unicode_width::UnicodeWidthStr::width(&s[..s.find(needle).expect(needle)])
    }

    fn mixed() -> Vec<Hit> {
        vec![
            folder("src"),
            sized("src/한글 파일.rs", 1234),
            Hit {
                size: Some(23),
                modified: Some(std::time::UNIX_EPOCH),
                ..hit("src/b.rs", Some((12, "let needle = 1;")))
            },
            hit("unreadable.txt", None),
        ]
    }

    #[test]
    fn wide_rows_end_in_size_date_and_time_like_the_panel_list() {
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let mut v = view_with(mixed(), State::Done(Summary::default()));
        let rows = drawn(&mut v, 100, 24);
        let b = body(&rows, 0);
        assert_eq!(b.chars().count(), 98, "{rows:?}");
        let sep = std::path::MAIN_SEPARATOR;
        assert!(b.starts_with(&format!("src{sep} ")), "{b:?}");
        assert!(b.ends_with("[ SubDir ] 26-12-19  7:11p"), "{b:?}");
        assert!(
            body(&rows, 1).ends_with("      1.2K 26-12-19  7:11p"),
            "{rows:?}"
        );
        let c = body(&rows, 2);
        assert!(c.starts_with("src/b.rs:12  let needle = 1; "), "{c:?}");
        assert!(c.ends_with("       23B 26-12-19  7:11p"), "{c:?}");
        // nothing known: blank, but the row is there
        assert_eq!(body(&rows, 3).trim_end(), "unreadable.txt");
    }

    #[test]
    fn the_columns_stay_where_they_are_from_row_to_row() {
        crate::i18n::set_lang(crate::i18n::Lang::En);
        for w in [100u16, 80, 69, 62] {
            let mut v = view_with(mixed(), State::Done(Summary::default()));
            let rows = drawn(&mut v, w, 24);
            let at: Vec<usize> = (0..3)
                .map(|i| col_of(&body(&rows, i), "26-12-19"))
                .collect();
            assert!(at.windows(2).all(|p| p[0] == p[1]), "{w}: {at:?} {rows:?}");
        }
    }

    #[test]
    fn columns_do_not_move_while_results_arrive() {
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let (mut v, tx) = fed(vec![], State::Running);
        tx.send(Msg::Hit(sized("a", 1))).unwrap();
        v.poll();
        let first = col_of(&body(&drawn(&mut v, 80, 10), 0), "26-12-19");
        tx.send(Msg::Hit(sized(&"x/".repeat(60), 99_999_999)))
            .unwrap();
        v.poll();
        let rows = drawn(&mut v, 80, 10);
        assert_eq!(col_of(&body(&rows, 0), "26-12-19"), first, "{rows:?}");
        assert_eq!(col_of(&body(&rows, 1), "26-12-19"), first, "{rows:?}");
    }

    #[test]
    fn a_narrow_screen_drops_time_first_then_date_then_size() {
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let one = || view_with(vec![sized("a.txt", 5)], State::Done(Summary::default()));
        let row = |w| body(&drawn(&mut one(), w, 6), 0);
        let (full, no_time, size_only, bare) = (row(100), row(64), row(58), row(50));
        assert!(
            full.contains("26-12-19") && full.contains("7:11p"),
            "{full:?}"
        );
        assert!(
            no_time.contains("26-12-19") && !no_time.contains("7:11p"),
            "{no_time:?}"
        );
        assert!(no_time.ends_with("5B 26-12-19"), "{no_time:?}");
        assert!(
            size_only.ends_with("5B") && !size_only.contains("26-12"),
            "{size_only:?}"
        );
        assert_eq!(bare.trim_end(), "a.txt", "{bare:?}");
        // the path keeps at least MIN_PATH cells whenever a column is drawn
        for w in 30u16..=110 {
            let inner = w as usize - 2;
            let c = row_cols(inner);
            assert!(
                !(c.size || c.date || c.time) || c.path >= MIN_PATH,
                "{w}: {c:?}"
            );
            let used = c.path
                + 11 * usize::from(c.size)
                + 9 * usize::from(c.date)
                + 7 * usize::from(c.time);
            assert_eq!(used, inner, "{w}: {c:?}");
            assert!(c.size || !c.date, "{w}: date needs size");
            assert!(c.date || !c.time, "{w}: time needs date");
        }
    }

    #[test]
    fn a_long_name_hit_keeps_its_file_name_and_loses_folders_on_the_left() {
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let rel = "very/long/folder/structure/that/keeps/going/on/and/on/file name.txt";
        let mut v = view_with(vec![sized(rel, 10)], State::Done(Summary::default()));
        let rows = drawn(&mut v, 80, 6);
        let b = body(&rows, 0);
        assert!(b.starts_with('…'), "{b:?}");
        assert!(b.contains("on/file name.txt "), "{b:?}");
        assert!(b.ends_with("       10B 26-12-19  7:11p"), "{b:?}");
        assert_eq!(unicode_width::UnicodeWidthStr::width(b.as_str()), 78);
    }

    #[test]
    fn a_long_hangul_path_is_cut_whole_characters_and_keeps_the_name() {
        crate::i18n::set_lang(crate::i18n::Lang::Ko);
        let rel = format!("{}내 파일 이름.txt", "가나다라마바사/".repeat(8));
        let mut v = view_with(vec![sized(&rel, 2048)], State::Done(Summary::default()));
        let rows = drawn(&mut v, 80, 6);
        let b = body(&rows, 0);
        assert!(
            b.starts_with('…') && b.contains("내 파일 이름.txt "),
            "{b:?}"
        );
        assert!(b.ends_with("      2.0K 26-12-19  7:11p"), "{b:?}");
        assert_eq!(unicode_width::UnicodeWidthStr::width(b.as_str()), 78);
        crate::i18n::set_lang(crate::i18n::Lang::En);
    }

    #[test]
    fn a_long_content_hit_keeps_name_line_number_and_some_snippet() {
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let rel = "aaaa/bbbb/cccc/dddd/eeee/ffff/gggg/hhhh/iiii/jjjj/kkkk/llll/main.rs";
        let h = Hit {
            size: Some(300),
            modified: Some(std::time::UNIX_EPOCH),
            ..hit(
                rel,
                Some((1234, "let the_needle_is_here = compute_everything_now();")),
            )
        };
        let mut v = view_with(vec![h], State::Done(Summary::default()));
        let rows = drawn(&mut v, 80, 6);
        let b = body(&rows, 0);
        assert!(b.starts_with('…'), "{b:?}");
        assert!(b.contains("main.rs:1234  let the_nee"), "{b:?}");
        assert!(b.contains("…  "), "the snippet is cut too: {b:?}");
        assert!(b.ends_with("      300B 26-12-19  7:11p"), "{b:?}");
        assert_eq!(unicode_width::UnicodeWidthStr::width(b.as_str()), 78);
    }

    #[test]
    fn odd_names_do_not_break_the_columns() {
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let mut v = view_with(
            vec![sized("odd\nna\"me\t'x'.txt", 7), sized("plain", 7)],
            State::Done(Summary::default()),
        );
        let rows = drawn(&mut v, 80, 6);
        assert!(
            body(&rows, 0).starts_with("odd?na\"me?'x'.txt "),
            "{rows:?}"
        );
        assert_eq!(
            col_of(&body(&rows, 0), "26-12-19"),
            col_of(&body(&rows, 1), "26-12-19")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_name_that_is_not_utf8_keeps_the_columns_in_place() {
        use std::os::unix::ffi::OsStrExt;
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let odd = Hit {
            rel: std::path::PathBuf::from(std::ffi::OsStr::from_bytes(b"bad\xff.txt")),
            ..sized("x", 7)
        };
        let mut v = view_with(
            vec![odd, sized("plain", 7)],
            State::Done(Summary::default()),
        );
        let rows = drawn(&mut v, 80, 6);
        let (b, plain) = (body(&rows, 0), body(&rows, 1));
        assert!(b.starts_with("bad") && b.contains(".txt "), "{b:?}");
        assert!(b.ends_with("        7B 26-12-19  7:11p"), "{b:?}");
        assert_eq!(unicode_width::UnicodeWidthStr::width(b.as_str()), 78);
        assert_eq!(col_of(&b, "26-12-19"), col_of(&plain, "26-12-19"));
    }

    #[test]
    fn a_small_screen_still_draws_every_row_to_its_width() {
        crate::i18n::set_lang(crate::i18n::Lang::En);
        for (w, h) in [(40u16, 15u16), (60, 20), (80, 24), (100, 24), (12, 5)] {
            let mut v = view_with(mixed(), State::Done(Summary::default()));
            let rows = drawn(&mut v, w, h);
            for r in &rows[1..5.min(rows.len() - 1)] {
                assert!(
                    unicode_width::UnicodeWidthStr::width(r.as_str()) <= w as usize,
                    "{w}: {r:?}"
                );
            }
        }
    }

    fn snap_hits() -> Vec<Hit> {
        vec![
            folder("src"),
            sized("src/a.rs", 1234),
            Hit {
                size: Some(23),
                modified: Some(std::time::UNIX_EPOCH),
                ..hit("src/b.rs", Some((12, "let needle = 1;")))
            },
            sized("한글 폴더/내 파일.txt", 2048),
            sized(
                "very/long/folder/structure/that/keeps/going/on/and/on/and/on/and/on/file name.txt",
                5_000_000,
            ),
            Hit {
                size: Some(70_000),
                modified: Some(std::time::UNIX_EPOCH),
                ..hit(
                    "한글 폴더/아주아주/긴/경로/들이/계속/이어지는/폴더/main.rs",
                    Some((
                        1234,
                        "let the_needle_is_here = compute_everything_now(); // more words",
                    )),
                )
            },
            hit("gone.txt", None),
        ]
    }

    /// The result rows (side bars off, trailing blanks off) of `snap_hits`.
    fn snap(w: u16, h: u16, lang: crate::i18n::Lang) -> Vec<String> {
        crate::i18n::set_lang(lang);
        let mut v = view_with(snap_hits(), State::Done(Summary::default()));
        let rows = drawn(&mut v, w, h);
        (0..snap_hits().len())
            .map(|i| body(&rows, i).trim_end().to_string())
            .collect()
    }

    /// Whole-row snapshots at the screen sizes the tool is used at: columns
    /// at the right edge, the file name kept in long paths, narrower screens
    /// dropping time, then date, then size. The language changes nothing in
    /// the rows (the folder label is `[ SubDir ]` in both, as in the lists).
    #[test]
    fn row_snapshots_at_four_screen_sizes_in_both_languages() {
        let sep = std::path::MAIN_SEPARATOR;
        let cases: [(u16, u16, &[&str]); 4] = [
            (
                100,
                24,
                &[
                    "src{SEP}                                                                    [ SubDir ] 26-12-19  7:11p",
                    "src/a.rs                                                                      1.2K 26-12-19  7:11p",
                    "src/b.rs:12  let needle = 1;                                                   23B 26-12-19  7:11p",
                    "한글 폴더/내 파일.txt                                                         2.0K 26-12-19  7:11p",
                    "…older/structure/that/keeps/going/on/and/on/and/on/and/on/file name.txt       4.8M 26-12-19  7:11p",
                    "…로/들이/계속/이어지는/폴더/main.rs:1234  let the_needle_is_here = com…      68.4K 26-12-19  7:11p",
                    "gone.txt",
                ],
            ),
            (
                80,
                24,
                &[
                    "src{SEP}                                                [ SubDir ] 26-12-19  7:11p",
                    "src/a.rs                                                  1.2K 26-12-19  7:11p",
                    "src/b.rs:12  let needle = 1;                               23B 26-12-19  7:11p",
                    "한글 폴더/내 파일.txt                                     2.0K 26-12-19  7:11p",
                    "…/keeps/going/on/and/on/and/on/and/on/file name.txt       4.8M 26-12-19  7:11p",
                    "…속/이어지는/폴더/main.rs:1234  let the_needle_is_…      68.4K 26-12-19  7:11p",
                    "gone.txt",
                ],
            ),
            (
                60,
                20,
                &[
                    "src{SEP}                                            [ SubDir ]",
                    "src/a.rs                                              1.2K",
                    "src/b.rs:12  let needle = 1;                           23B",
                    "한글 폴더/내 파일.txt                                 2.0K",
                    "…ps/going/on/and/on/and/on/and/on/file name.txt       4.8M",
                    "…/이어지는/폴더/main.rs:1234  let the_needle_i…      68.4K",
                    "gone.txt",
                ],
            ),
            (
                40,
                15,
                &[
                    "src{SEP}",
                    "src/a.rs",
                    "src/b.rs:12  let needle = 1;",
                    "한글 폴더/내 파일.txt",
                    "…on/and/on/and/on/and/on/file name.txt",
                    "…지는/폴더/main.rs:1234  let the_need…",
                    "gone.txt",
                ],
            ),
        ];
        for (w, h, want) in cases {
            for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Ko] {
                let got = snap(w, h, lang);
                let want: Vec<String> = want
                    .iter()
                    .map(|r| r.replace("{SEP}", &sep.to_string()))
                    .collect();
                assert_eq!(got, want, "{w}x{h} {lang:?}");
            }
        }
        crate::i18n::set_lang(crate::i18n::Lang::En);
    }
}
