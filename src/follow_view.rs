//! The log follow pane on the screen: the state around one followed file
//! (the core, the worker, focus, full screen) and its drawing.

use crate::spots::{self, Spot};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::TryRecvError;
use std::time::{Duration, Instant};

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::follow::{Follow, InputKind, LineKind};
use crate::follow_src::{Event, Follower, Marker, State};
use crate::i18n::t;
use crate::keymap::{Action, Context, Keymap};
use crate::session::RemoteSession;
use crate::theme::Theme;
use crate::ui::{fit_width, human_size};

/// One `tick` takes about this much text from the worker, so a flooding log
/// cannot hold the UI.
const TICK_BYTES: usize = 1024 * 1024;
/// One `tick` works about this long, so the screen keeps answering keys.
const TICK_BUDGET: Duration = Duration::from_millis(15);
/// Lines a new filter looks at between two looks at the clock.
const REFILTER_STEP: usize = 8;

/// What a key asks of the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    None,
    /// Close the pane.
    Close,
    /// Focus goes back to the file panel (and full screen ends).
    Unfocus,
}

/// An open pane: the core, the worker that feeds it, and how it is shown.
pub struct FollowPane {
    pub core: Follow,
    pub path: PathBuf,
    follower: Option<Follower>,
    pub state: State,
    /// The server the file is on (`None`: a local file).
    pub session: Option<Arc<RemoteSession>>,
    /// The worker has ended and nothing more will come.
    worker_gone: bool,
    /// Full screen asked for (a narrow window shows it full anyway).
    pub full: bool,
    /// Keys go to the pane.
    pub focused: bool,
    /// How far the longest visible line lets the text scroll sideways.
    max_hscroll: usize,
    /// The log of a tool window's row, shown inside that window.
    pub inside: bool,
    /// The parts of a line in their own colours (the `log_colors` setting).
    pub colours: bool,
}

impl FollowPane {
    /// Follow `path` on a new worker thread.
    pub fn open(path: PathBuf) -> Self {
        let follower = Follower::spawn(path.clone());
        Self::with_follower(path, follower)
    }

    /// Follow `path` on `session`'s server (a local file when `None`).
    pub fn open_on(session: Option<Arc<RemoteSession>>, path: PathBuf) -> Self {
        let Some(session) = session else {
            return Self::open(path);
        };
        let bytes = crate::platform::remote_bytes(path.as_os_str()).into_owned();
        let follower = crate::follow_remote::spawn(Arc::clone(&session), bytes);
        let mut p = Self::with_follower(path, follower);
        p.session = Some(session);
        p.state = State::Connecting;
        p
    }

    /// The stream is over: nothing more comes unless it is started again.
    pub fn ended(&self) -> bool {
        matches!(self.state, State::Lost(_) | State::Refused(_))
    }

    /// Whether this pane follows `path` on `session` (the same name on
    /// another server, or here, is another file).
    pub fn same_file(&self, session: Option<&Arc<RemoteSession>>, path: &std::path::Path) -> bool {
        self.path == path
            && match (&self.session, session) {
                (None, None) => true,
                // a reconnect makes a new session with the same server
                (Some(a), Some(b)) => {
                    a.target.host == b.target.host && a.target.port == b.target.port
                }
                _ => false,
            }
    }

    /// The follow ended by itself (the connection was lost, or it failed):
    /// the same key opens it again rather than closing it.
    pub fn can_reopen(&self) -> bool {
        self.worker_gone
            && matches!(self.state, State::Lost(_) | State::Error(_))
            && self.session.as_ref().is_some_and(|s| s.is_alive())
    }

    /// The pane's session is gone for good: take the one of a panel that has
    /// connected to the same server again. True: taken.
    pub fn take_session<'a>(
        &mut self,
        mut open: impl Iterator<Item = &'a Arc<RemoteSession>>,
    ) -> bool {
        if self.session.as_ref().is_none_or(|s| s.is_alive()) {
            return false;
        }
        let new = open.find(|s| s.is_alive() && self.same_file(Some(s), &self.path));
        let found = new.is_some();
        if found {
            self.session = new.cloned();
        }
        found
    }

    /// Follow the same file again. The lines, the filter and the search stay;
    /// a marker shows where it started anew.
    pub fn reopen(&mut self) -> Result<(), &'static str> {
        self.reopen_unless(crate::follow_src::local_blocked())
    }

    /// [`Self::reopen`] with the gate's verdict given: a local follow is
    /// not started while `blocked` says why not (a remote one has no
    /// thread to count).
    pub fn reopen_unless(&mut self, blocked: Option<&'static str>) -> Result<(), &'static str> {
        if let Some(why) = blocked.filter(|_| self.session.is_none()) {
            return Err(why);
        }
        let mut fresh = Self::open_on(self.session.clone(), self.path.clone());
        self.follower = fresh.follower.take();
        self.state = fresh.state;
        self.worker_gone = false;
        self.core.marker(&marker_text(&Marker::Reopened));
        Ok(())
    }

    pub fn with_follower(path: PathBuf, follower: Follower) -> Self {
        let mut p = Self::detached(path);
        p.follower = Some(follower);
        p
    }

    /// A pane without a worker (it shows only what `ingest` is given).
    pub fn detached(path: PathBuf) -> Self {
        let mut core = Follow::new();
        core.json_mode = crate::ndjson::is_jsonl_path(&path);
        Self {
            core,
            path,
            follower: None,
            state: State::Following,
            session: None,
            worker_gone: false,
            full: false,
            focused: false,
            max_hscroll: 0,
            inside: false,
            colours: true,
        }
    }

    /// Disconnects when the worker has ended (tests).
    #[cfg(test)]
    pub fn take_worker_exit(&mut self) -> Option<std::sync::mpsc::Receiver<()>> {
        self.follower.as_mut().and_then(Follower::take_exit)
    }

    /// Take one event of the worker. True when the screen changes.
    pub fn ingest(&mut self, ev: Event) -> bool {
        match ev {
            Event::Data(d) => self.core.feed(&d),
            Event::Marker(m) => self.core.marker(&marker_text(&m)),
            Event::State(s) if s != self.state => {
                self.state = s;
                true
            }
            Event::State(_) => false,
        }
    }

    /// Take what the worker has sent (about 1 MiB at most); true when
    /// something visible changed.
    pub fn tick(&mut self) -> bool {
        self.tick_for(TICK_BUDGET)
    }

    /// [`FollowPane::tick`] with its time: takes events and looks through
    /// lines for a new filter until `budget` has passed (at least one piece
    /// of work each call, so it always moves on).
    pub fn tick_for(&mut self, budget: Duration) -> bool {
        let start = Instant::now();
        let filtering = self.core.filtering();
        let mut changed = false;
        let mut taken = 0;
        while taken < TICK_BYTES && (taken == 0 || start.elapsed() < budget) {
            let Some(f) = self.follower.as_ref() else {
                break;
            };
            let ev = match f.rx.try_recv() {
                Ok(ev) => ev,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    // everything the worker sent has been taken
                    if !self.worker_gone {
                        self.worker_gone = true;
                        changed = true;
                    }
                    break;
                }
            };
            if let Event::Data(d) = &ev {
                taken += d.len();
            }
            changed |= self.ingest(ev);
        }
        // the older lines for a new filter, until the time is used up
        while self.core.filtering() {
            changed |= self.core.refilter(REFILTER_STEP);
            if start.elapsed() >= budget {
                break;
            }
        }
        // the title says "filtering" until it is done
        changed || filtering != self.core.filtering()
    }

    pub fn apply(&mut self, action: Action) -> Outcome {
        match action {
            Action::CursorUp => self.core.scroll_up(1),
            Action::CursorDown => self.core.scroll_down(1),
            Action::PageUp => self.core.page_up(),
            Action::PageDown => self.core.page_down(),
            Action::Home => self.core.home(),
            Action::End => self.core.end(),
            Action::ScrollLeft => self.core.scroll_left(self.max_hscroll),
            Action::ScrollRight => self.core.scroll_right(self.max_hscroll),
            Action::FollowPause => self.core.toggle_pause(),
            Action::Search => self.core.open_input(InputKind::Search),
            Action::SearchNext => {
                if self.core.query().is_none() {
                    self.core.notice = Some(
                        crate::i18n::t(
                            "먼저 /로 검색어를 입력하세요",
                            "Type a search with / first",
                        )
                        .into(),
                    );
                } else {
                    self.core.search_next();
                }
            }
            Action::FollowFilter => self.core.open_input(InputKind::Filter),
            Action::ToggleJson => self.core.toggle_json(),
            Action::FollowFull => self.full = !self.full,
            Action::SwitchPanel => return Outcome::Unfocus,
            // one step back: the filter and the search, the size, the log
            Action::Cancel if self.core.filter().is_some() || self.core.query().is_some() => {
                self.clear_narrowing();
            }
            Action::Cancel if self.full => self.full = false,
            Action::FollowLog if self.can_reopen() => {
                // a local pane never gets here (`can_reopen` wants a session)
                let _ = self.reopen();
                return Outcome::None;
            }
            Action::Cancel | Action::Quit | Action::FollowLog => return Outcome::Close,
            _ => {}
        }
        Outcome::None
    }

    /// The search or filter line is open: keys are its text.
    pub fn typing(&self) -> bool {
        self.core.input.is_some()
    }

    /// A key for the pane: the input line takes every key while it is open.
    pub fn key(&mut self, key: KeyEvent, km: &Keymap) -> Outcome {
        if self.core.input.is_some() {
            self.core.input_key(key);
            return Outcome::None;
        }
        self.core.notice = None;
        match km.lookup(Context::Follow, &key) {
            Some(action) => self.apply(action),
            None => Outcome::None,
        }
    }
}

impl FollowPane {
    fn clear_narrowing(&mut self) {
        // an empty pattern is never refused
        let _ = self.core.set_filter("");
        self.core.clear_search();
    }

    /// A key for the log inside a tool window, where there is no panel to go
    /// to and the window has the size (`f` never gets here). Esc clears the
    /// filter and the search before it leaves. [`Outcome::Close`]: back to
    /// the list.
    pub fn key_inside(&mut self, key: KeyEvent, km: &Keymap) -> Outcome {
        if self.typing() {
            self.core.input_key(key);
            return Outcome::None;
        }
        self.core.notice = None;
        let chord = key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let bound = km.lookup(Context::Follow, &key);
        // `&` even where a config left it out: `f` is the size here, so a
        // filter bound to it alone would have no key
        if key.code == KeyCode::Char('&')
            && !chord
            && matches!(bound, None | Some(Action::FollowFilter))
        {
            self.core.open_input(InputKind::Filter);
            return Outcome::None;
        }
        match bound {
            Some(Action::Cancel) if self.core.filter().is_some() || self.core.query().is_some() => {
                self.clear_narrowing();
            }
            Some(Action::Cancel | Action::Quit | Action::FollowLog) => return Outcome::Close,
            Some(Action::FollowFull | Action::SwitchPanel) => {}
            Some(action) => return self.apply(action),
            // as in the job window's log
            None if key.code == KeyCode::Char('G') && !chord => self.core.end(),
            None => {}
        }
        Outcome::None
    }
}

/// The text of a marker line.
pub fn marker_text(m: &Marker) -> String {
    match m {
        Marker::Reopened => crate::i18n::t(
            "── 다시 엶: 마지막 200줄부터 ──",
            "── opened again: from the last 200 lines ──",
        )
        .into(),
        Marker::Replaced => crate::i18n::t(
            "── 파일이 교체됨: 새 파일을 처음부터 읽음 ──",
            "── file was replaced: reading the new one from its start ──",
        )
        .into(),
        Marker::Truncated => crate::i18n::t(
            "── 파일이 잘림: 처음부터 다시 읽음 ──",
            "── file was truncated: reading from its start ──",
        )
        .into(),
        Marker::Skipped(n) => {
            let size = human_size(*n);
            crate::tr!(
                "── {size} 건너뜀: 한꺼번에 너무 많이 쌓임 ──",
                "── {size} skipped: too much came at once ──"
            )
        }
    }
}

/// The key hint for the footer, from the live keymap: spelled out where it
/// fits in `width` columns, else closer together.
/// `inside`: the logs of a tool window's row. There `f` is the window's size
/// (the filter keeps its other key) and Esc goes back up to the list.
pub fn hint(km: &Keymap, width: usize, inside: bool) -> String {
    hint_with(km, width, inside, None)
}

/// Does `key`, pressed on the files (`ctx`) with a pane beside them whose
/// keys are those of `inside`, close the pane? The plain letters that quit in
/// both: `q`. F10 stays hdir's.
pub fn closes_from_files(km: &Keymap, ctx: Context, inside: Context, key: &KeyEvent) -> bool {
    let chord = KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER;
    matches!(key.code, KeyCode::Char(_))
        && !key.modifiers.intersects(chord)
        && km.lookup(ctx, key) == Some(Action::Quit)
        && km.lookup(inside, key) == Some(Action::Quit)
}

/// The hint of a pane while the files (`ctx`) have the keys: only what works
/// there. `to` says where Tab goes.
pub fn hint_from_files(
    km: &Keymap,
    ctx: Context,
    inside: Context,
    to: &str,
    width: usize,
) -> String {
    let first = |a: Action| km.keys_for(ctx, a).first().map(ToString::to_string);
    let close = (km.keys_for(ctx, Action::Quit).iter())
        .find(|k| closes_from_files(km, ctx, inside, &KeyEvent::new(k.code, k.mods)))
        .map(ToString::to_string);
    let to = first(Action::SwitchPanel).map(|k| format!("{k} {to}"));
    let close = close.map(|k| format!("{k} {}", t("닫기", "close")));
    let both = [to.clone(), close.clone()].into_iter().flatten();
    let both = both.collect::<Vec<_>>().join(" · ");
    if both.width() <= width {
        both
    } else {
        // (without such a key the way to the log, whose own line names one)
        close.or(to).unwrap_or_default()
    }
}

/// The hint of a log inside a tool window; `menu`: the leader key, whose
/// menu has the filter as `f`.
pub fn hint_inside(km: &Keymap, width: usize, menu: Option<char>) -> String {
    hint_with(km, width, true, menu)
}

fn hint_with(km: &Keymap, width: usize, inside: bool, menu: Option<char>) -> String {
    let key = |a: Action| {
        km.keys_for(Context::Follow, a)
            .first()
            .map(ToString::to_string)
            .unwrap_or_default()
    };
    // `&` unless a config gave it to something else
    let amp = KeyEvent::new(KeyCode::Char('&'), KeyModifiers::NONE);
    let amp = matches!(
        km.lookup(Context::Follow, &amp),
        None | Some(Action::FollowFilter)
    );
    let filter = if inside {
        let own = if amp {
            Some("&".to_string())
        } else {
            km.keys_for(Context::Follow, Action::FollowFilter)
                .iter()
                .map(ToString::to_string)
                .find(|k| k != "f")
        };
        let by_menu = menu.map(|c| format!("{c} f"));
        own.into_iter().chain(by_menu).collect::<Vec<_>>().join("/")
    } else {
        let first = key(Action::FollowFilter);
        let bound = km.keys_for(Context::Follow, Action::FollowFilter);
        if bound.iter().any(|k| k.to_string() == "&") && first != "&" {
            format!("{first}/&")
        } else {
            first
        }
    };
    let items = [
        (Action::FollowPause, t("멈춤", "pause")),
        (Action::Search, t("검색", "find")),
        (Action::FollowFilter, t("필터", "filter")),
        (Action::FollowFull, t("전체", "full")),
        (Action::SwitchPanel, t("패널", "panel")),
        (Action::Quit, t("닫기", "close")),
    ]
    .into_iter()
    // inside a tool window there is no panel to go to
    .filter(|(a, _)| !(inside && *a == Action::SwitchPanel))
    // nor a filter key when `f`, the window's size, was its only one
    .filter(|(a, _)| !(*a == Action::FollowFilter && inside && filter.is_empty()))
    .map(|(a, what)| match a {
        Action::Quit if inside => (a, "Esc".to_string(), t("위로", "up")),
        Action::FollowFull if inside => (a, "f".to_string(), what),
        Action::FollowFilter => (a, filter.clone(), what),
        _ => (a, key(a), what),
    })
    .collect::<Vec<_>>();
    let long = items
        .iter()
        .map(|(_, k, what)| format!("{k} {what}"))
        .collect::<Vec<_>>()
        .join(" · ");
    if long.width() <= width {
        return long;
    }
    // too narrow: how to leave matters more than how to look around
    let mut short = String::new();
    for drop in [&[][..], &[1], &[0, 1], &[0, 1, 2]] {
        short = items
            .iter()
            .enumerate()
            .filter(|(i, _)| !drop.contains(i))
            .map(|(_, (a, k, what))| match a {
                // beside the panel `f` will do: no room for its other key
                Action::FollowFilter if !inside => format!("{}:{what}", key(*a)),
                _ => format!("{k}:{what}"),
            })
            .collect::<Vec<_>>()
            .join(" ");
        if short.width() <= width {
            break;
        }
    }
    short
}

fn title_text(p: &FollowPane) -> String {
    let core = &p.core;
    let state = if let Some(why) = match &p.state {
        State::Following => None,
        State::Connecting => Some(t("연결 중…", "connecting…")),
        State::Lost(_) if p.inside => Some(t("로그 끝남", "log ended")),
        State::Lost(_) => Some(t("연결 끊김", "connection lost")),
        State::Waiting => Some(t("파일 없음", "file is gone")),
        State::Error(_) => Some(t("읽기 오류", "read error")),
        State::Refused(_) => Some(t("열 수 없음", "cannot follow")),
    } {
        why.to_string()
    } else if core.following() {
        crate::i18n::t("따라가는 중", "following").to_string()
    } else {
        let n = core.new_count();
        let paused = crate::i18n::t("멈춤", "paused");
        if n > 0 {
            crate::tr!("{paused} (+{n}줄)", "{paused} (+{n} lines)")
        } else {
            paused.to_string()
        }
    };
    let name = p
        .path
        .file_name()
        .map_or_else(|| p.path.to_string_lossy(), |n| n.to_string_lossy());
    let name = crate::compare_view::sanitize(&name);
    // a remote file is named with its server
    let name = match &p.session {
        Some(s) => format!("{}:{name}", crate::compare_view::sanitize(&s.name)),
        None => name,
    };
    let mut t = format!(" {state} · {name}");
    if core.json_mode {
        t.push_str(" · [JSON]");
    }
    if let Some(f) = core.filter() {
        let f = crate::compare_view::sanitize(f);
        t.push_str(&crate::tr!(" · 필터: {f}", " · filter: {f}"));
        if core.filtering() {
            t.push_str(&crate::tr!(" (찾는 중…)", " (still filtering…)"));
        }
    }
    t.push(' ');
    t
}

impl FollowPane {
    /// What the bottom line says for one key press.
    pub fn notice(&self) -> Option<&str> {
        self.core.notice.as_deref()
    }
}

/// The footer text: the input line, a notice, the file's state or the hint.
/// Inside a tool window the hint follows all of them: it carries what the
/// window has to say, and the way out.
fn footer_text(p: &FollowPane, hint: &str, width: usize) -> String {
    let keys = if p.inside {
        format!(" · {hint}")
    } else {
        String::new()
    };
    if let Some(input) = &p.core.input {
        let prefix = match input.kind {
            InputKind::Filter => crate::tr!(" 필터: ", " Filter: "),
            InputKind::Search => " /".to_string(),
        };
        let text = crate::compare_view::sanitize(&input.text);
        return crate::ui::typing_foot(&prefix, &text, &keys, width);
    }
    if let Some(n) = &p.core.notice {
        return format!(" {}{keys}", crate::compare_view::sanitize(n));
    }
    if p.inside && p.ended() {
        let why = match &p.state {
            State::Lost(Some(why)) | State::Refused(why) => crate::compare_view::sanitize(why),
            _ => t("로그가 끝남", "The log ended").to_string(),
        };
        return crate::tr!(
            " {why} · Esc 목록 · Enter 다시{keys}",
            " {why} · Esc list · Enter again{keys}"
        );
    }
    // what ssh said about a lost connection
    let why = match &p.state {
        State::Lost(Some(why)) => format!(" · {}", crate::compare_view::sanitize(why)),
        _ => String::new(),
    };
    match &p.state {
        State::Following | State::Connecting => format!(" {hint}"),
        State::Lost(_) if p.session.as_ref().is_some_and(|s| s.is_alive()) => crate::tr!(
            " 연결이 끊김: 같은 키로 다시 엽니다{why} · {hint}",
            " Connection lost: the same key opens it again{why} · {hint}"
        ),
        State::Lost(_) => crate::tr!(
            " 연결이 끊김: 패널에서 다시 연결한 뒤 같은 키로 엽니다{why} · {hint}",
            " Connection lost: reconnect in the panel, then the same key{why} · {hint}"
        ),
        State::Waiting => crate::tr!(
            " 파일 없음: 다시 생길 때까지 기다림 · {hint}",
            " The file is gone: waiting for it to return · {hint}"
        ),
        State::Error(e) => {
            let e = crate::compare_view::sanitize(e);
            crate::tr!(" 읽기 오류: {e} · {hint}", " Read error: {e} · {hint}")
        }
        State::Refused(e) => format!(" {}", crate::compare_view::sanitize(e)),
    }
}

/// `text` from display column `from`, `width` columns wide exactly. A wide
/// character cut by either edge becomes spaces, so nothing leaves the box.
fn window(
    text: &str,
    from: usize,
    width: usize,
    style_at: &dyn Fn(usize) -> Style,
    pad: Style,
) -> Vec<Span<'static>> {
    let mut out: Vec<(String, Style)> = Vec::new();
    let mut push = |s: &str, st: Style| match out.last_mut() {
        Some((t, last)) if *last == st => t.push_str(s),
        _ => out.push((s.to_string(), st)),
    };
    let (mut col, mut used) = (0, 0);
    for (b, g) in text.grapheme_indices(true) {
        let w = g.width();
        let end = col + w;
        if end <= from {
            col = end;
            continue;
        }
        if col < from {
            let n = (end - from).min(width - used);
            push(&" ".repeat(n), style_at(b));
            used += n;
            col = end;
            continue;
        }
        if used + w > width {
            break;
        }
        push(g, style_at(b));
        used += w;
        col = end;
    }
    if used < width {
        push(&" ".repeat(width - used), pad);
    }
    out.into_iter().map(|(t, s)| Span::styled(t, s)).collect()
}

fn covers(ranges: &[Range<usize>], at: usize) -> bool {
    ranges.iter().any(|r| r.contains(&at))
}

/// `line` with the filter and search hits (byte ranges in the text of all its
/// spans joined) drawn over its own styles.
fn overlay_hits(
    line: &Line<'static>,
    filter: &[Range<usize>],
    search: &[Range<usize>],
    current: bool,
    filter_style: Style,
    search_style: Style,
) -> Line<'static> {
    if filter.is_empty() && search.is_empty() {
        return line.clone();
    }
    let mut out: Vec<Span<'static>> = Vec::new();
    let mut off = 0;
    for span in &line.spans {
        for (b, c) in span.content.char_indices() {
            let at = off + b;
            let style = if covers(search, at) {
                if current {
                    search_style.add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
                } else {
                    search_style
                }
            } else if covers(filter, at) {
                filter_style
            } else {
                span.style
            };
            match out.last_mut() {
                Some(last) if last.style == style => last.content.to_mut().push(c),
                _ => out.push(Span::styled(c.to_string(), style)),
            }
        }
        off += span.content.len();
    }
    Line::from(out)
}

/// Draw the pane in `area` (half the screen or all of it).
pub fn render(frame: &mut Frame, area: Rect, pane: &mut FollowPane, theme: &Theme, hint: &str) {
    let area = area.intersection(frame.area());
    if area.width == 0 || area.height == 0 {
        return;
    }
    let base = Style::default().fg(theme.fg).bg(theme.preview_bg);
    let focused = pane.focused || pane.full;
    let border = if focused {
        theme.border_active
    } else {
        theme.border
    };
    let mut border_style = Style::default().fg(border).bg(theme.preview_bg);
    let title = title_text(pane);
    let title = fit_width(&title, usize::from(area.width).saturating_sub(2));
    if focused {
        border_style = border_style.add_modifier(Modifier::BOLD);
    }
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
    let body_rows = usize::from(inner.height).saturating_sub(1);
    pane.core.set_rows(body_rows.max(1));
    spots::note(inner, Spot::Turns);
    let top = pane.core.top();
    let widest = (top..top + body_rows)
        .filter_map(|i| pane.core.shown(i))
        .map(|l| l.text.width())
        .max()
        .unwrap_or(0);
    pane.max_hscroll = widest.saturating_sub(w);
    // the wanted position stays; only the drawing is held to the text
    let from = pane.core.hscroll.min(pane.max_hscroll);
    if pane.core.json_mode || pane.core.json_fallback() {
        pane.core.prime_json(top, body_rows);
    }
    let visible: Vec<&crate::follow::Line> = (top..top + body_rows)
        .filter_map(|i| pane.core.shown(i))
        .collect();

    let filter_style = Style::default().fg(theme.status_fg).bg(theme.status_bg);
    let search_style = Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg);
    let marker_style = base.fg(theme.dir).add_modifier(Modifier::BOLD);
    let current = pane.core.current_match().map(|i| i.wrapping_sub(top));
    let colours = (pane.colours).then(|| crate::logcolor::Colours::new(theme, theme.preview_bg));
    let mut rows: Vec<Line> = Vec::with_capacity(inner.height.into());
    for (row, line) in visible.iter().enumerate() {
        // parsed once per line (`prime_json`); a line still being written is not
        let entry = pane.core.json_entry(top + row);
        let own;
        let parsed = match entry {
            Some(p) => p,
            None if line.kind == LineKind::Text
                && (pane.core.json_mode || pane.core.json_fallback()) =>
            {
                own = crate::ndjson::parse_line(&line.text);
                own.as_ref()
            }
            None => None,
        };
        if pane.core.json_mode
            && line.kind == LineKind::Text
            && let Some(j) = parsed
        {
            let styled = crate::ndjson::summary_spans(j, base);
            let plain: String = styled.spans.iter().map(|s| s.content.as_ref()).collect();
            let raw_filter = pane.core.filter_ranges_known(&line.text, Some(true));
            let raw_search = pane.core.search_ranges(&line.text);
            let filter = if raw_filter.is_empty() {
                Vec::new()
            } else {
                pane.core.filter_ranges(&plain)
            };
            let search = if raw_search.is_empty() {
                Vec::new()
            } else {
                pane.core.search_ranges(&plain)
            };
            // A hit that the summary does not show (a key left out, a nested
            // value) is drawn on the raw line instead, so `/` never lands on
            // a line that shows nothing.
            let hidden = (!raw_search.is_empty() && search.is_empty())
                || (!raw_filter.is_empty() && filter.is_empty());
            if !hidden {
                let drawn = overlay_hits(
                    &styled,
                    &filter,
                    &search,
                    current == Some(row),
                    filter_style,
                    search_style,
                );
                rows.push(Line::from(crate::ui::window_spans(&drawn, from, w, base)));
                continue;
            }
        }
        let (filter, search) = match line.kind {
            LineKind::Text => (
                pane.core
                    .filter_ranges_known(&line.text, Some(parsed.is_some())),
                pane.core.search_ranges(&line.text),
            ),
            LineKind::Marker => (Vec::new(), Vec::new()),
        };
        let line_style = if line.kind == LineKind::Marker {
            marker_style
        } else {
            base
        };
        let is_current = current == Some(row);
        let painted = (colours.as_ref())
            .filter(|_| line.kind == LineKind::Text)
            .map(|colours| crate::logcolor::Painted::new(&line.text, colours));
        let style_at = |b: usize| {
            if covers(&search, b) {
                let s = search_style;
                if is_current {
                    s.add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
                } else {
                    s
                }
            } else if covers(&filter, b) {
                filter_style
            } else {
                (painted.as_ref())
                    .and_then(|p| p.at(b))
                    .unwrap_or(line_style)
            }
        };
        rows.push(Line::from(window(
            &line.text, from, w, &style_at, line_style,
        )));
    }
    while rows.len() < body_rows {
        rows.push(Line::styled(" ".repeat(w), base));
    }
    let bar = Style::default().fg(theme.status_fg).bg(theme.status_bg);
    rows.push(Line::styled(fit_width(&footer_text(pane, hint, w), w), bar));
    rows.truncate(inner.height.into());
    frame.render_widget(Paragraph::new(rows), inner);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::follow_src::{Event, Marker, State};
    use crate::keymap::{Action, Keymap};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;
    use ratatui::style::Color;
    use std::path::PathBuf;
    use std::sync::mpsc;
    use unicode_width::UnicodeWidthStr;

    const HOUR: Duration = Duration::from_secs(3600);

    fn th() -> crate::theme::Theme {
        crate::theme::builtin("mdir").unwrap()
    }

    fn pane() -> FollowPane {
        FollowPane::detached(PathBuf::from("/var/log/한글 app.log"))
    }

    fn feed(p: &mut FollowPane, s: &str) {
        p.ingest(Event::Data(s.as_bytes().to_vec()));
    }

    fn lines_text(n: usize) -> String {
        (0..n).map(|i| format!("line {i}\n")).collect()
    }

    /// The rows of the screen as text (wide characters counted once).
    fn draw(p: &mut FollowPane, w: u16, h: u16) -> Vec<String> {
        draw_in(p, w, h, Rect::new(0, 0, w, h))
    }

    fn draw_in(p: &mut FollowPane, w: u16, h: u16, area: Rect) -> Vec<String> {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| render(f, area, p, &th(), "hint text")).unwrap();
        rows(t.backend().buffer(), w, h)
    }

    fn rows(buf: &ratatui::buffer::Buffer, w: u16, h: u16) -> Vec<String> {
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
            .collect()
    }

    /// Let a new filter look through everything.
    fn settle(p: &mut FollowPane) {
        while p.core.filtering() {
            p.core.refilter(1000);
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    /// Beside the panel a lost follow is opened again with its own key.
    /// As in `less`, for terminals that pass no Ctrl: beside the panel too.
    #[test]
    fn ampersand_opens_the_filter_beside_the_panel_and_the_hint_says_so() {
        crate::i18n::with_lang(crate::i18n::Lang::Ko, || {
            let km = Keymap::preset("mdir").unwrap();
            let mut p = pane();
            p.key(KeyEvent::new(KeyCode::Char('&'), KeyModifiers::SHIFT), &km);
            assert!(p.typing());
            assert!(hint(&km, 100, false).contains("& 필터"));
        });
    }

    #[test]
    fn a_lost_follow_beside_the_panel_keeps_its_words() {
        crate::i18n::with_lang(crate::i18n::Lang::Ko, || {
            let mut p = pane();
            p.state = State::Lost(None);
            assert!(title_text(&p).contains("연결 끊김"));
            assert!(footer_text(&p, "keys", 100).contains("같은 키"));
            p.core.open_input(crate::follow::InputKind::Search);
            assert_eq!(
                footer_text(&p, "keys", 100),
                format!(" /{}", crate::ui::CARET)
            );
        });
    }

    #[test]
    fn the_hint_names_the_way_out_in_half_a_screen() {
        let km = Keymap::preset("mdir").unwrap();
        // 100, 80 and 60 columns: half of each less the box and a space
        for width in [47, 37, 27] {
            let h = hint(&km, width, false);
            assert!(h.width() <= width, "{width}: {h}");
            assert!(h.contains(&format!("Tab:{}", t("패널", "panel"))), "{h}");
            assert!(h.contains(&format!("q:{}", t("닫기", "close"))), "{h}");
        }
        assert!(hint(&km, 47, false).contains("f:"), "the filter still fits");
        let full = hint(&km, 90, false);
        assert!(full.contains("Space ") && full.contains("/ "), "{full}");
        // what cannot fit is cut by the row, it does not panic
        hint(&km, 0, false);
    }

    #[test]
    fn follow_view_draws_the_title_the_newest_lines_and_the_hint() {
        let mut p = pane();
        feed(&mut p, &lines_text(30));
        let r = draw(&mut p, 40, 8);
        assert!(r[0].starts_with('┌') && r[0].ends_with('┐'), "{r:?}");
        assert!(r[0].contains("app.log"), "{r:?}");
        assert!(
            r[0].contains(crate::i18n::t("따라가는 중", "following")),
            "{r:?}"
        );
        assert!(r[1].contains("line 25"), "{r:?}");
        assert!(r[5].contains("line 29"), "{r:?}");
        assert!(r[6].contains("hint text"), "{r:?}");
        assert!(r[7].starts_with('└') && r[7].ends_with('┘'));
    }

    #[test]
    fn follow_view_paused_shows_the_count_of_new_lines_and_the_filter() {
        let mut p = pane();
        feed(&mut p, &lines_text(30));
        p.apply(Action::CursorUp);
        feed(&mut p, &lines_text(3));
        p.core.set_filter("line 1").unwrap();
        settle(&mut p);
        let r = draw(&mut p, 60, 8);
        assert!(r[0].contains(crate::i18n::t("멈춤", "paused")), "{r:?}");
        assert!(r[0].contains("line 1"), "the filter is in the title: {r:?}");
        assert!(r[0].contains('+'), "{r:?}");
    }

    #[test]
    fn follow_view_korean_and_wide_characters_never_break_the_border() {
        for hscroll in 0..6 {
            for w in [9u16, 10, 11, 17, 20] {
                let mut p = pane();
                feed(
                    &mut p,
                    "한글로그 가나다라마바사 abc 한\n😀😀😀 이모지 줄\n짧음\n",
                );
                p.core.hscroll = hscroll;
                let r = draw(&mut p, w, 7);
                for (y, row) in r.iter().enumerate().skip(1).take(5) {
                    assert_eq!(row.width(), w as usize, "row {y} at {w}/{hscroll}: {row:?}");
                    assert!(row.ends_with('│') && row.starts_with('│'), "{row:?}");
                }
            }
        }
    }

    #[test]
    fn follow_view_nothing_panics_at_tiny_sizes() {
        for w in 0..8u16 {
            for h in 0..8u16 {
                let mut p = pane();
                feed(&mut p, "한글 line\nsecond\n");
                p.core.open_input(crate::follow::InputKind::Filter);
                draw(&mut p, w.max(1), h.max(1));
                let _ = draw_in(&mut p, 10, 10, Rect::new(0, 0, w.min(10), h.min(10)));
                let _ = draw_in(&mut p, 10, 10, Rect::new(8, 8, w, h));
            }
        }
    }

    #[test]
    fn follow_view_draws_only_inside_its_rect() {
        let mut p = pane();
        feed(&mut p, &lines_text(10));
        let r = draw_in(&mut p, 30, 10, Rect::new(10, 2, 20, 6));
        assert!(r[0].trim().is_empty() && r[9].trim().is_empty(), "{r:?}");
        assert!(r[2].starts_with("          ┌"), "{r:?}");
        assert!(r[7].trim_start().starts_with('└'), "{r:?}");
        assert!(r[3].starts_with("          │"), "{r:?}");
        assert_eq!(r[3].width(), 30);
    }

    #[test]
    fn follow_view_a_focused_pane_looks_focused() {
        let mut p = pane();
        feed(&mut p, "x\n");
        let border = |p: &mut FollowPane| {
            let mut t = Terminal::new(TestBackend::new(20, 6)).unwrap();
            t.draw(|f| render(f, f.area(), p, &th(), "h")).unwrap();
            let b = t.backend().buffer();
            (b[(0, 0)].fg, b[(0, 0)].bg)
        };
        let off = border(&mut p);
        p.focused = true;
        let on = border(&mut p);
        assert_ne!(off, on);
        assert_eq!(on.0, th().border_active);
    }

    #[test]
    fn follow_view_matches_are_highlighted_and_markers_look_different() {
        let mut p = pane();
        feed(&mut p, "an error here\nplain line\n");
        p.ingest(Event::Marker(Marker::Replaced));
        p.core.set_filter("error").unwrap();
        settle(&mut p);
        p.core.search("here");
        let mut t = Terminal::new(TestBackend::new(40, 8)).unwrap();
        t.draw(|f| render(f, f.area(), &mut p, &th(), "h")).unwrap();
        let b = t.backend().buffer().clone();
        let row = rows(&b, 40, 8);
        let y = row
            .iter()
            .position(|r| r.contains("an error here"))
            .unwrap() as u16;
        let x_err = row[y as usize].find("error").unwrap() as u16;
        let x_here = row[y as usize].find("here").unwrap() as u16;
        let x_an = row[y as usize].find("an ").unwrap() as u16;
        assert_ne!(b[(x_err, y)].bg, b[(x_an, y)].bg, "filter match");
        assert_ne!(b[(x_here, y)].bg, b[(x_an, y)].bg, "search match");
        assert_ne!(b[(x_here, y)].bg, b[(x_err, y)].bg, "the two differ");
        let m = row
            .iter()
            .position(|r| r.contains(crate::i18n::t("교체", "replaced")))
            .unwrap() as u16;
        assert_ne!(
            b[(3, m)].fg,
            b[(x_an, y)].fg,
            "a marker line looks different"
        );
    }

    #[test]
    fn follow_view_the_footer_shows_the_input_line_then_a_notice() {
        let mut p = pane();
        feed(&mut p, "a\n");
        let km = Keymap::preset("mdir").unwrap();
        p.key(key(KeyCode::Char('&')), &km);
        for c in "한x".chars() {
            p.key(key(KeyCode::Char(c)), &km);
        }
        let r = draw(&mut p, 40, 6);
        assert!(r[4].contains(&format!("한x{}", crate::ui::CARET)), "{r:?}");
        assert!(!r[4].contains("hint text"));
        p.key(key(KeyCode::Char('(')), &km);
        p.key(key(KeyCode::Enter), &km);
        let r = draw(&mut p, 60, 6);
        assert!(
            r[4].contains(crate::i18n::t("잘못된 패턴", "Bad pattern")),
            "{r:?}"
        );
        p.key(key(KeyCode::Char('x')), &km);
        let r = draw(&mut p, 60, 6);
        assert!(r[4].contains("hint text"), "a key clears the notice: {r:?}");
    }

    #[test]
    fn follow_view_a_missing_file_says_so_in_the_footer() {
        let mut p = pane();
        p.ingest(Event::State(State::Waiting));
        let r = draw(&mut p, 50, 6);
        assert!(
            r[4].contains(crate::i18n::t("파일 없음", "file is gone")),
            "{r:?}"
        );
    }

    #[test]
    fn follow_view_horizontal_scroll_moves_the_text_and_stops_at_the_longest_line() {
        let mut p = pane();
        feed(&mut p, &format!("{}\n", "0123456789".repeat(5)));
        let km = Keymap::preset("mdir").unwrap();
        draw(&mut p, 20, 6);
        p.key(key(KeyCode::Right), &km);
        let r = draw(&mut p, 20, 6);
        assert!(r[1].starts_with("│89012"), "{r:?}");
        for _ in 0..20 {
            p.key(key(KeyCode::Right), &km);
        }
        let r = draw(&mut p, 20, 6);
        assert!(r[1].contains("9"), "never past the end: {r:?}");
        for _ in 0..20 {
            p.key(key(KeyCode::Left), &km);
        }
        assert_eq!(p.core.hscroll, 0);
    }

    // ---- events and ticks

    #[test]
    fn follow_view_events_become_lines_markers_and_state() {
        let mut p = pane();
        assert!(p.ingest(Event::Data(b"one\n".to_vec())));
        assert!(p.ingest(Event::Marker(Marker::Truncated)));
        assert!(p.ingest(Event::Marker(Marker::Skipped(5000))));
        let t = p.core.texts();
        assert_eq!(t[0], "one");
        assert!(t[1].contains(crate::i18n::t("잘림", "truncated")), "{t:?}");
        assert!(t[2].contains("4.9K") || t[2].contains("5000"), "{t:?}");
        assert!(p.ingest(Event::State(State::Waiting)));
        assert!(
            !p.ingest(Event::State(State::Waiting)),
            "no change: no redraw"
        );
    }

    #[test]
    fn follow_view_a_tick_takes_at_most_about_one_mib_and_is_quiet_when_idle() {
        let (tx, rx) = mpsc::channel();
        let mut p = FollowPane::with_follower(
            PathBuf::from("a.log"),
            crate::follow_src::Follower::detached(rx),
        );
        assert!(!p.tick(), "nothing came");
        let chunk = format!("{}\n", "x".repeat(1023)).repeat(64); // 64 KiB
        for _ in 0..40 {
            tx.send(Event::Data(chunk.clone().into_bytes())).unwrap();
        }
        assert!(p.tick_for(HOUR));
        let taken = p.core.text_bytes();
        assert!(taken > 1_000_000 && taken <= 1 << 20, "{taken}");
        assert!(p.tick_for(HOUR), "the rest is still waiting");
        assert!(p.tick_for(HOUR));
        assert!(!p.tick_for(HOUR), "all taken");
    }

    #[test]
    fn follow_view_a_tick_with_only_filtered_out_lines_is_quiet() {
        let (tx, rx) = mpsc::channel();
        let mut p = FollowPane::with_follower(
            PathBuf::from("a.log"),
            crate::follow_src::Follower::detached(rx),
        );
        p.core.set_filter("keep").unwrap();
        settle(&mut p);
        tx.send(Event::Data(b"drop 1\ndrop 2\n".to_vec())).unwrap();
        assert!(!p.tick());
        tx.send(Event::Data(b"keep 1\n".to_vec())).unwrap();
        assert!(p.tick());
    }

    #[test]
    fn follow_view_a_zero_budget_tick_does_one_piece_of_work_each_time() {
        let (tx, rx) = mpsc::channel();
        let mut p = FollowPane::with_follower(
            PathBuf::from("a.log"),
            crate::follow_src::Follower::detached(rx),
        );
        for i in 0..3 {
            tx.send(Event::Data(format!("line {i}\n").into_bytes()))
                .unwrap();
        }
        assert!(p.tick_for(Duration::ZERO));
        assert_eq!(p.core.texts(), ["line 0"]);
        assert!(p.tick_for(Duration::ZERO));
        assert_eq!(p.core.texts(), ["line 0", "line 1"]);
    }

    #[test]
    fn follow_view_a_new_filter_is_worked_through_by_ticks_and_the_title_says_so() {
        let mut p = pane();
        feed(&mut p, &lines_text(500));
        p.core.set_filter("line").unwrap();
        let r = draw(&mut p, 70, 6);
        assert!(r[0].contains(t("찾는 중", "still filtering")), "{r:?}");
        let mut ticks = 0;
        while p.core.filtering() {
            assert!(p.tick_for(Duration::ZERO), "every step changes something");
            ticks += 1;
            assert!(ticks < 100);
        }
        assert!(ticks > 1, "not all at once: {ticks}");
        assert_eq!(p.core.texts().len(), 500);
        let r = draw(&mut p, 70, 6);
        assert!(!r[0].contains(t("찾는 중", "still filtering")), "{r:?}");
        assert!(!p.tick_for(Duration::ZERO), "done: quiet");
    }

    #[test]
    fn follow_view_the_title_names_a_missing_unreadable_or_refused_file() {
        for (state, word) in [
            (State::Waiting, t("파일 없음", "file is gone")),
            (State::Error("x".into()), t("읽기 오류", "read error")),
            (State::Refused("y".into()), t("열 수 없음", "cannot follow")),
        ] {
            let mut p = pane();
            feed(&mut p, "a\n");
            p.ingest(Event::State(state));
            let r = draw(&mut p, 70, 6);
            assert!(r[0].contains(word), "{r:?}");
            assert!(!r[0].contains(t("따라가는 중", "following")), "{r:?}");
        }
    }

    #[test]
    fn follow_view_a_wanted_scroll_position_survives_a_moment_of_short_lines() {
        let mut p = pane();
        feed(&mut p, &format!("{}\n", "0123456789".repeat(5)));
        draw(&mut p, 20, 6);
        p.core.hscroll = 24;
        feed(&mut p, "ab\ncd\nef\ngh\nij\nkl\n");
        let r = draw(&mut p, 20, 6);
        assert!(r[1].starts_with("│gh"), "shown from the start: {r:?}");
        assert_eq!(p.core.hscroll, 24, "but not forgotten");
        p.core.home();
        let r = draw(&mut p, 20, 6);
        assert!(r[1].contains('4'), "{r:?}");
        // a step left starts from what is seen, not from the wanted place
        p.core.hscroll = 400;
        draw(&mut p, 20, 6);
        let seen = p.max_hscroll;
        p.apply(Action::ScrollLeft);
        assert!(p.core.hscroll < seen, "{} < {seen}", p.core.hscroll);
    }

    // ---- remote files

    fn remote_pane(cmd: &Arc<crate::testutil::FakeStreamCmd>, path: &str) -> FollowPane {
        FollowPane::open_on(Some(cmd.session()), PathBuf::from(path))
    }

    #[test]
    fn follow_view_the_title_names_the_server_and_says_connecting_then_lost() {
        let cmd = crate::testutil::FakeStreamCmd::new();
        let child = cmd.child();
        let entered = cmd.entered();
        let mut p = remote_pane(&cmd, "/var/log/한글 app.log");
        entered.recv_timeout(HOUR).expect("the child is started");
        assert_eq!(p.state, State::Connecting);
        let r = draw(&mut p, 70, 6);
        assert!(r[0].contains("prod:한글 app.log"), "{r:?}");
        assert!(r[0].contains(t("연결 중", "connecting")), "{r:?}");
        assert!(!r[0].contains(t("따라가는 중", "following")), "{r:?}");
        p.ingest(Event::State(State::Lost(Some(
            "Permission denied\x1b[31m (publickey)".into(),
        ))));
        let r = draw(&mut p, 140, 6);
        assert!(r[4].contains("Permission denied?[31m (publickey)"), "{r:?}");
        // what to do comes first: a long reason must not push it out
        let r = draw(&mut p, 50, 6);
        assert!(
            r[4].contains(t("같은 키로 다시", "same key opens")),
            "{r:?}"
        );
        p.ingest(Event::State(State::Lost(None)));
        let r = draw(&mut p, 70, 6);
        assert!(
            r[4].contains(t("같은 키로 다시", "same key opens")),
            "{r:?}"
        );
        p.session.as_ref().unwrap().set_alive(false);
        let r = draw(&mut p, 70, 6);
        assert!(r[0].contains(t("연결 끊김", "connection lost")), "{r:?}");
        assert!(
            r[4].contains(t("패널에서 다시 연결", "reconnect in the panel")),
            "{r:?}"
        );
        drop(p);
        child.wait_killed();
    }

    #[test]
    fn follow_view_the_same_path_on_another_server_or_here_is_another_file() {
        let cmd = crate::testutil::FakeStreamCmd::new();
        let one = cmd.session();
        let other = crate::testutil::FakeStreamCmd::new().session_at("choi@other.example.com");
        let again = cmd.session();
        let path = PathBuf::from("/var/log/a.log");
        let mut p = FollowPane::detached(path.clone());
        assert!(p.same_file(None, &path));
        assert!(!p.same_file(Some(&one), &path));
        p.session = Some(Arc::clone(&one));
        assert!(p.same_file(Some(&one), &path));
        assert!(p.same_file(Some(&again), &path), "reconnected");
        assert!(!p.same_file(Some(&other), &path));
        assert!(!p.same_file(None, &path));
        assert!(!p.same_file(Some(&one), std::path::Path::new("/var/log/b.log")));
    }

    #[test]
    fn follow_view_an_ended_follow_can_be_reopened_but_a_running_or_refused_one_cannot() {
        let (tx, rx) = mpsc::channel();
        let mut p = FollowPane::with_follower(
            PathBuf::from("a.log"),
            crate::follow_src::Follower::detached(rx),
        );
        p.session = Some(crate::testutil::FakeStreamCmd::new().session());
        tx.send(Event::State(State::Lost(None))).unwrap();
        p.tick_for(HOUR);
        assert!(!p.can_reopen(), "the worker may still be there");
        drop(tx);
        assert!(p.tick_for(HOUR), "the end is a change");
        assert!(p.can_reopen());
        p.session.as_ref().unwrap().set_alive(false);
        assert!(!p.can_reopen(), "nothing to open it with");
        p.session.as_ref().unwrap().set_alive(true);
        p.ingest(Event::State(State::Error("x".into())));
        assert!(p.can_reopen());
        p.ingest(Event::State(State::Refused("x".into())));
        assert!(
            !p.can_reopen(),
            "reopening a refusal would only refuse again"
        );
        p.ingest(Event::State(State::Following));
        assert!(!p.can_reopen());
    }

    // ---- keys

    #[test]
    fn follow_view_keys_scroll_pause_search_and_filter() {
        let km = Keymap::preset("mdir").unwrap();
        let mut p = pane();
        feed(&mut p, &lines_text(100));
        draw(&mut p, 40, 10);
        assert!(p.core.following());
        p.key(key(KeyCode::Up), &km);
        assert!(!p.core.following());
        p.key(key(KeyCode::End), &km);
        assert!(p.core.following());
        p.key(key(KeyCode::Char(' ')), &km);
        assert!(!p.core.following());
        p.key(key(KeyCode::Char(' ')), &km);
        assert!(p.core.following());
        p.key(key(KeyCode::Char('/')), &km);
        assert!(p.core.input.is_some());
        for c in "line 5".chars() {
            p.key(key(KeyCode::Char(c)), &km);
        }
        p.key(key(KeyCode::Enter), &km);
        assert!(p.core.current_match().is_some());
        p.key(key(KeyCode::Char('n')), &km);
        assert!(p.core.current_match().is_some());
        p.key(key(KeyCode::Char('&')), &km);
        assert_eq!(
            p.core.input.as_ref().unwrap().kind,
            crate::follow::InputKind::Filter
        );
        p.key(key(KeyCode::Char('5')), &km);
        p.key(key(KeyCode::Enter), &km);
        // `f` is the size, as in every pane; Esc: one step back each time
        p.key(key(KeyCode::Char('f')), &km);
        assert!(p.full && p.core.input.is_none());
        assert_eq!(p.key(key(KeyCode::Esc), &km), Outcome::None);
        assert!(p.full && p.core.filter().is_none() && p.core.query().is_none());
        assert_eq!(p.key(key(KeyCode::Esc), &km), Outcome::None);
        assert!(!p.full);
        assert_eq!(p.key(key(KeyCode::Esc), &km), Outcome::Close);
    }

    #[test]
    fn follow_view_typed_text_never_acts_as_a_command() {
        let km = Keymap::preset("mdir").unwrap();
        let mut p = pane();
        feed(&mut p, "a\n");
        p.key(key(KeyCode::Char('/')), &km);
        for c in "qnf /".chars() {
            assert_eq!(p.key(key(KeyCode::Char(c)), &km), Outcome::None);
        }
        assert_eq!(p.core.input.as_ref().unwrap().text, "qnf /");
        assert_eq!(p.key(key(KeyCode::Tab), &km), Outcome::None);
        assert_eq!(p.key(key(KeyCode::F(10)), &km), Outcome::None);
        assert!(p.core.input.is_some());
        assert_eq!(
            p.key(key(KeyCode::Esc), &km),
            Outcome::None,
            "closes the input only"
        );
        assert!(p.core.input.is_none());
    }

    #[test]
    fn follow_view_close_full_screen_and_focus_keys() {
        let km = Keymap::preset("mdir").unwrap();
        let mut p = pane();
        for code in [KeyCode::Char('q'), KeyCode::F(10), KeyCode::Esc] {
            assert_eq!(p.key(key(code), &km), Outcome::Close, "{code:?}");
        }
        let shift = KeyEvent::new(KeyCode::F(3), KeyModifiers::SHIFT);
        let alt = KeyEvent::new(KeyCode::Char('v'), KeyModifiers::ALT);
        assert_eq!(p.key(shift, &km), Outcome::Close);
        assert_eq!(p.key(alt, &km), Outcome::Close);
        assert_eq!(p.key(key(KeyCode::Tab), &km), Outcome::Unfocus);
        assert!(!p.full);
        p.key(key(KeyCode::Enter), &km);
        assert!(p.full);
        assert_eq!(p.key(key(KeyCode::Esc), &km), Outcome::None, "back to half");
        assert!(!p.full);
        p.key(key(KeyCode::F(3)), &km);
        assert!(p.full);
        p.key(key(KeyCode::F(3)), &km);
        assert!(!p.full);
        assert_eq!(p.key(key(KeyCode::Char('x')), &km), Outcome::None);
    }

    #[test]
    fn follow_view_the_vim_preset_adds_j_k_g_and_capital_g() {
        let km = Keymap::preset("vim").unwrap();
        let mut p = pane();
        feed(&mut p, &lines_text(100));
        draw(&mut p, 40, 10);
        p.key(key(KeyCode::Char('k')), &km);
        assert!(!p.core.following());
        p.key(key(KeyCode::Char('g')), &km);
        assert_eq!(p.core.top(), 0);
        p.key(key(KeyCode::Char('j')), &km);
        assert_eq!(p.core.top(), 1);
        p.key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT), &km);
        assert!(p.core.following());
    }

    #[test]
    fn follow_view_ndjson_auto_mode_field_filter_and_toggle() {
        let km = Keymap::preset("mdir").unwrap();
        let mut p = FollowPane::detached(PathBuf::from("/var/log/api.jsonl"));
        assert!(p.core.json_mode);
        feed(
            &mut p,
            concat!(
                "{\"ts\":\"12:00:00\",\"level\":\"info\",\"msg\":\"boot\"}\n",
                "{\"ts\":\"12:00:01\",\"level\":\"error\",\"msg\":\"timeout\",\"req_id\":\"r1\"}\n",
                "raw non-json line\n"
            ),
        );
        let rows = draw(&mut p, 72, 8);
        let joined = rows.join("\n");
        assert!(joined.contains("[JSON]"), "{joined}");
        assert!(joined.contains("[ERROR] timeout"), "{joined}");
        assert!(joined.contains("raw non-json line"), "{joined}");

        // jq-style field filter
        p.core.set_filter("level=error req_id").unwrap();
        while p.core.filtering() {
            p.core.refilter(100);
        }
        let rows = draw(&mut p, 72, 8);
        let joined = rows.join("\n");
        assert!(joined.contains("[ERROR] timeout"), "{joined}");
        assert!(!joined.contains("boot"), "{joined}");
        assert!(!joined.contains("raw non-json line"), "{joined}");

        // Toggle JSON mode off with Shift+J
        p.key(KeyEvent::new(KeyCode::Char('J'), KeyModifiers::SHIFT), &km);
        assert!(!p.core.json_mode);
        let rows = draw(&mut p, 72, 8);
        let joined = rows.join("\n");
        assert!(!joined.contains("[JSON]"), "{joined}");
        assert!(joined.contains("\"level\":\"error\""), "{joined}");
    }

    /// The colours of `piece` where it stands on the screen.
    fn colour_of(p: &mut FollowPane, w: u16, h: u16, piece: &str) -> Vec<(Color, Color)> {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| render(f, Rect::new(0, 0, w, h), p, &th(), "hint"))
            .unwrap();
        let buf = t.backend().buffer();
        let (y, row) = rows(buf, w, h)
            .into_iter()
            .enumerate()
            .skip(1)
            .find(|(_, r)| r.contains(piece))
            .unwrap_or_else(|| panic!("{piece} is not on the screen"));
        let x = row[..row.find(piece).unwrap()].width();
        let (mut at, mut all) = (x, Vec::new());
        while at < x + piece.width() {
            let c = &buf[(at as u16, y as u16)];
            all.push((c.fg, c.bg));
            // (the second half of a wide character has no colour of its own)
            at += c.symbol().width().max(1);
        }
        all.dedup();
        all
    }

    #[test]
    fn follow_view_the_parts_of_a_line_have_their_colours() {
        use crate::logcolor::{Colours, Part};
        let mut p = pane();
        feed(
            &mut p,
            "16:05:09 ERROR 접속 실패 192.0.2.7 그래서\nplain words\n",
        );
        let th = th();
        let own = Colours::new(&th, th.preview_bg);
        let of = |part| vec![(own.style(part).fg.unwrap(), th.preview_bg)];
        let plain = vec![(th.fg, th.preview_bg)];
        for (piece, want) in [
            ("16:05:09", of(Part::Time)),
            ("ERROR", of(Part::Error)),
            ("접속", plain.clone()),
            ("실패", of(Part::Error)),
            ("192.0.2.7", of(Part::Address)),
            ("그래서", plain.clone()),
            ("plain words", plain.clone()),
        ] {
            assert_eq!(colour_of(&mut p, 60, 8, piece), want, "{piece}");
        }
        let coloured = draw(&mut p, 60, 8);
        p.colours = false;
        assert_eq!(draw(&mut p, 60, 8), coloured, "the text is the same");
        for piece in ["16:05:09", "ERROR", "192.0.2.7"] {
            assert_eq!(
                colour_of(&mut p, 60, 8, piece),
                plain,
                "{piece}: switched off"
            );
        }
    }

    #[test]
    fn follow_view_a_hit_lies_over_the_colours() {
        let mut p = pane();
        feed(&mut p, "16:05:09 ERROR one\n16:05:10 ERROR two\n");
        assert!(p.core.search("ERR"));
        let th = th();
        assert_eq!(
            colour_of(&mut p, 60, 8, "ERR"),
            [(th.cursor_fg, th.cursor_bg)]
        );
        let own = crate::logcolor::Colours::new(&th, th.preview_bg);
        let error = own.style(crate::logcolor::Part::Error).fg.unwrap();
        assert_eq!(colour_of(&mut p, 60, 8, "OR one"), {
            [(error, th.preview_bg), (th.fg, th.preview_bg)]
        });
    }

    #[test]
    fn follow_view_the_colours_move_with_the_text() {
        let mut p = pane();
        feed(
            &mut p,
            &format!("한글 {} WARN {}\n", "x".repeat(20), "y".repeat(60)),
        );
        let own = crate::logcolor::Colours::new(&th(), th().preview_bg);
        let warn = own.style(crate::logcolor::Part::Warn).fg.unwrap();
        for from in [0, 1, 3, 8, 20] {
            p.core.hscroll = from;
            assert_eq!(
                colour_of(&mut p, 50, 6, "WARN"),
                [(warn, th().preview_bg)],
                "{from}"
            );
        }
    }

    fn cell_bgs(p: &mut FollowPane, w: u16, h: u16) -> (Vec<String>, Vec<bool>) {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| render(f, Rect::new(0, 0, w, h), p, &th(), "hint"))
            .unwrap();
        let buf = t.backend().buffer();
        let want = th().cursor_bg;
        let rows = rows(buf, w, h);
        let lit: Vec<bool> = (0..w)
            .map(|x| (1..h).any(|y| buf[(x, y)].bg == want))
            .collect();
        (rows, lit)
    }

    #[test]
    fn follow_view_search_hit_is_drawn_on_a_json_summary_row() {
        let mut p = FollowPane::detached(PathBuf::from("/var/log/api.jsonl"));
        feed(&mut p, "{\"level\":\"info\",\"msg\":\"find needle now\"}\n");
        assert!(p.core.search("needle"));
        let (rows, lit) = cell_bgs(&mut p, 60, 6);
        let row = rows.iter().find(|r| r.contains("needle")).unwrap();
        assert!(row.contains("[INFO] find needle now"), "{row}");
        let x = row.to_string();
        let x = x[..x.find("needle").unwrap()].chars().count();
        let lit_x: Vec<usize> = (0..lit.len()).filter(|&i| lit[i]).collect();
        assert_eq!(lit_x, (x..x + 6).collect::<Vec<_>>(), "{row}");
    }

    #[test]
    fn follow_view_a_hit_the_summary_does_not_show_falls_back_to_the_raw_line() {
        let mut p = FollowPane::detached(PathBuf::from("/var/log/api.jsonl"));
        let mut o = String::from("{\"msg\":\"m\"");
        for i in 0..9 {
            o.push_str(&format!(",\"k{i}\":{i}"));
        }
        o.push_str(",\"zz\":\"needle\"}\n");
        feed(&mut p, &o);
        assert!(p.core.search("needle"));
        let (rows, lit) = cell_bgs(&mut p, 120, 6);
        let row = rows.iter().find(|r| r.contains("needle")).unwrap();
        assert!(row.contains("\"zz\""), "{row}");
        assert_eq!(lit.iter().filter(|&&b| b).count(), 6);
        // the summary of the same line says that keys were left out
        p.core.search("k3");
        let (rows, _) = cell_bgs(&mut p, 120, 6);
        assert!(rows.iter().any(|r| r.contains("…+2")), "{rows:?}");
    }

    #[test]
    fn follow_view_summary_only_text_is_not_highlighted_when_the_raw_line_has_no_hit() {
        let mut p = FollowPane::detached(PathBuf::from("/var/log/api.jsonl"));
        feed(&mut p, "{\"level\":\"info\",\"msg\":\"hello\",\"a\":1}\n");
        // smart case: the capitals make it case-sensitive; `[INFO]` is only in the summary
        p.core.search("INFO");
        let (rows, lit) = cell_bgs(&mut p, 60, 6);
        assert!(rows.iter().any(|r| r.contains("[INFO] hello")), "{rows:?}");
        assert!(lit.iter().all(|&b| !b), "{lit:?}");
    }

    #[test]
    fn follow_view_a_local_reopen_is_refused_while_the_gate_says_so() {
        let (_tx, rx) = std::sync::mpsc::sync_channel(4);
        let mut p = FollowPane::with_follower(
            PathBuf::from("/none"),
            crate::follow_src::Follower::detached(rx),
        );
        assert_eq!(p.reopen_unless(Some("stuck")), Err("stuck"));
        assert!(p.core.texts().is_empty(), "no marker, nothing restarted");
        assert_eq!(p.reopen_unless(None), Ok(()));
    }

    fn big_json_pane(n: usize) -> FollowPane {
        let mut p = FollowPane::detached(PathBuf::from("/var/log/api.jsonl"));
        for i in 0..n {
            let blob = "x".repeat(60 * 1024);
            let line = format!(
                "{{\"ts\":\"12:00:{:02}\",\"level\":\"info\",\"msg\":\"row {i}\",\"blob\":\"{blob}\"}}\n",
                i % 60
            );
            feed(&mut p, &line);
        }
        p
    }

    /// Timing harness: prints, asserts nothing on time.
    /// `cargo test --release -- --ignored follow_view_json_frame_timing --nocapture`
    #[test]
    #[ignore]
    fn follow_view_json_frame_timing() {
        let mut p = big_json_pane(60);
        let mut t = Terminal::new(TestBackend::new(200, 60)).unwrap();
        let th = th();
        t.draw(|f| render(f, Rect::new(0, 0, 200, 60), &mut p, &th, "hint"))
            .unwrap();
        let n = 50;
        let start = Instant::now();
        for _ in 0..n {
            t.draw(|f| render(f, Rect::new(0, 0, 200, 60), &mut p, &th, "hint"))
                .unwrap();
        }
        let ms = start.elapsed().as_secs_f64() * 1000.0 / n as f64;
        println!("follow json frame: {ms:.3} ms/frame (200x60, 60 lines x 60 KiB, {n} frames)");
    }

    fn json_lines(n: usize) -> String {
        (0..n)
            .map(|i| format!("{{\"level\":\"info\",\"msg\":\"row {i}\",\"k\":\"v{i}\"}}\n"))
            .collect()
    }

    #[test]
    fn follow_view_json_second_frame_does_not_parse_again() {
        let mut p = FollowPane::detached(PathBuf::from("/var/log/api.jsonl"));
        feed(&mut p, &json_lines(5));
        draw(&mut p, 80, 12);
        let after_first = crate::ndjson::parse_count();
        draw(&mut p, 80, 12);
        draw(&mut p, 80, 12);
        assert_eq!(crate::ndjson::parse_count(), after_first);
    }

    /// Frames as text and as "lit" cells, with the cache used or bypassed.
    fn frames(p: &mut FollowPane, bypass: bool) -> (Vec<String>, Vec<bool>) {
        p.core.no_json_cache = bypass;
        let a = draw(p, 80, 12);
        let (_, lit) = cell_bgs(p, 80, 12);
        (a, lit)
    }

    fn mixed_pane() -> FollowPane {
        let mut p = FollowPane::detached(PathBuf::from("/var/log/api.jsonl"));
        feed(&mut p, &json_lines(6));
        feed(&mut p, "plain text row 3\n");
        p
    }

    #[test]
    fn follow_view_json_cached_and_fresh_frames_match() {
        let mut p = mixed_pane();
        p.core.set_filter("level=info").unwrap();
        settle(&mut p);
        p.core.search("row 3");
        let cached = frames(&mut p, false);
        let again = frames(&mut p, false);
        assert_eq!(cached, again);
        // the reference parses every line itself, past the cache
        let reference = frames(&mut p, true);
        assert_eq!(cached, reference);
        assert!(cached.0.join("\n").contains("row 3"));
    }

    #[test]
    fn follow_view_json_cached_frames_match_when_shown_lines_are_not_adjacent() {
        let mut p = FollowPane::detached(PathBuf::from("/var/log/api.jsonl"));
        let text: String = (0..40)
            .map(|i| {
                let lvl = if i % 3 == 0 { "error" } else { "info" };
                format!("{{\"level\":\"{lvl}\",\"msg\":\"row {i}\"}}\nplain {i}\n")
            })
            .collect();
        feed(&mut p, &text);
        p.core.set_filter("level=error").unwrap();
        settle(&mut p);
        for _ in 0..4 {
            p.core.scroll_down(1);
            let cached = frames(&mut p, false);
            let reference = frames(&mut p, true);
            assert_eq!(cached, reference);
        }
        assert!(p.core.shown_len() > 12);
    }

    #[test]
    fn follow_view_json_cache_is_bounded_and_drops_evicted_lines() {
        let mut p = FollowPane::detached(PathBuf::from("/var/log/api.jsonl"));
        feed(&mut p, &json_lines(3));
        draw(&mut p, 80, 12);
        assert_eq!(p.core.json_cache_len(), 3);
        // the ring turns over: the old lines are gone from it and from the cache
        feed(&mut p, &json_lines(crate::follow::MAX_LINES + 20));
        draw(&mut p, 80, 12);
        assert!(p.core.json_cache_len() <= 10, "{}", p.core.json_cache_len());
        // an open (growing) line is never cached
        feed(&mut p, "{\"msg\":\"half");
        draw(&mut p, 80, 12);
        let n = p.core.json_cache_len();
        feed(&mut p, " done\"}\n");
        let rows = draw(&mut p, 80, 12).join("\n");
        assert!(rows.contains("half done"), "{rows}");
        assert!(p.core.json_cache_len() <= n + 1);
        feed(&mut p, "{\"msg\":\"open");
        draw(&mut p, 80, 12);
        assert!(!p.core.json_cached_seq(p.core.next_line_seq() - 1));
    }
}
