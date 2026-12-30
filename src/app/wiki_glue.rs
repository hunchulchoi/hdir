//! HDIR-496: background TOC scanning, page caching, and active-panel resolution
//! for the shared server/folder wiki.
//!
//! Invariants:
//! - UI thread never touches local disk or SSH; TOC scans and page reads run on
//!   background workers and report via `mpsc`.
//! - Every request/response carries [`WikiScopeKey`] (which includes the
//!   monotonic `RemoteSession::id`), `rel_file`, `generation`, and a per-read
//!   `read_id`, so late answers after switching servers, disconnecting,
//!   changing folders, reloading config, or superseding a read can never attach
//!   to the wrong server/folder or clear a newer in-flight read.
//! - Live scanner and reader OS threads are counted with `AtomicUsize` RAII
//!   slots so stuck threads on a dead local network drive can never accumulate.
//! - Remote reads are cancelled as soon as the active panel no longer wants
//!   that page, and use a short per-command timeout (`WIKI_REMOTE_TIMEOUT`).
//! - Failed TOC refreshes keep the last good index visible; failed/missing page
//!   reads back off exponentially (10s -> 60s -> 300s) and reset on Ctrl+R or
//!   when a TOC refresh changes the index.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

pub(super) use super::wiki_write_glue::{
    ActiveWikiDraft, WaitingWikiEdit, WikiDeleteTarget, WikiPrepMsg, WikiTargetId, WikiWriteOp,
};
use super::*;
use crate::session::RemoteSession;
use crate::vfs::Location;
use crate::wiki::{FullLayout, MatchKind, RawLayout, ResolvedWiki, WikiDoc, WikiIndex};
use crate::wiki_io::{ReadOutcome, ScanOutcome};
use crate::wiki_view::RenderTarget;

/// Maximum cached wiki documents across scopes (LRU).
const DOC_CACHE_CAP: usize = 32;
/// Maximum concurrent wiki TOC-scan worker threads alive at once (counted
/// separately for local vs remote so a dead local drive never starves servers).
pub(crate) const MAX_LOCAL_SCANNERS: usize = 1;
pub(crate) const MAX_REMOTE_SCANNERS: usize = 2;
/// Maximum concurrent wiki page-read worker threads alive at once (local vs remote).
pub(crate) const MAX_LOCAL_READERS: usize = 2;
pub(crate) const MAX_REMOTE_READERS: usize = 2;
/// Re-read a cached page when its folder is entered and the copy is older than this.
pub(crate) const DOC_TTL: Duration = Duration::from_secs(60);
/// Re-scan a scope's TOC when it is older than this (12 lists/hour while open).
pub(crate) const TOC_TTL: Duration = Duration::from_secs(300);
/// Minimum interval between manual Ctrl+R wiki refreshes for the same scope.
pub(crate) const MANUAL_REFRESH_MIN_GAP: Duration = Duration::from_secs(2);

pub(crate) type LocalWikiScanner = Arc<dyn Fn(&Path) -> ScanOutcome + Send + Sync>;
pub(crate) type LocalWikiReader = Arc<dyn Fn(&Path, &Path) -> ReadOutcome + Send + Sync>;

/// RAII guard for one live background wiki worker thread. Lowered only when
/// the worker thread itself exits (even if a local mount hangs).
pub(crate) struct WorkerSlot(Arc<AtomicUsize>);

impl WorkerSlot {
    fn try_acquire(counter: &Arc<AtomicUsize>, limit: usize) -> Option<Self> {
        let mut cur = counter.load(Ordering::Acquire);
        loop {
            if cur >= limit {
                return None;
            }
            match counter.compare_exchange_weak(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return Some(Self(Arc::clone(counter))),
                Err(next) => cur = next,
            }
        }
    }
}

impl Drop for WorkerSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Uniquely identifies a wiki backing directory and live session instance.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum WikiScopeKey {
    Local(PathBuf),
    Remote {
        session_id: u64,
        server_name: String,
        wiki_dir: PathBuf,
    },
}

#[derive(Debug)]
pub(crate) enum ScopeState {
    Scanning {
        cancel: Arc<AtomicBool>,
        started: Instant,
    },
    Ready {
        index: WikiIndex,
        rev: u64,
        at: Instant,
        refreshing: Option<Arc<AtomicBool>>,
        refresh_failed: Option<String>,
    },
    /// Kept for HDIR-497's wiki tool window to display why the TOC could not be
    /// read (e.g. Permission denied).
    #[allow(dead_code)]
    Denied {
        reason: String,
        at: Instant,
        refreshing: Option<Arc<AtomicBool>>,
    },
}

impl ScopeState {
    pub(super) fn index(&self) -> Option<&WikiIndex> {
        match self {
            ScopeState::Ready { index, .. } => Some(index),
            _ => None,
        }
    }

    fn is_scanning(&self) -> bool {
        matches!(
            self,
            ScopeState::Scanning { .. }
                | ScopeState::Ready {
                    refreshing: Some(_),
                    ..
                }
                | ScopeState::Denied {
                    refreshing: Some(_),
                    ..
                }
        )
    }

    fn status_note(&self) -> Option<&'static str> {
        match self {
            ScopeState::Ready {
                index,
                refresh_failed,
                ..
            } => {
                if index.truncated || index.scan_errors > 0 {
                    Some(crate::i18n::t(
                        "목차 일부만 읽음",
                        "some of the index could not be read",
                    ))
                } else if refresh_failed.is_some() {
                    Some(crate::i18n::t(
                        "목차를 다시 읽지 못함",
                        "the index could not be read again",
                    ))
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn cancel_in_flight(&self) {
        match self {
            ScopeState::Scanning { cancel, .. } => cancel.store(true, Ordering::Relaxed),
            ScopeState::Ready {
                refreshing: Some(c),
                ..
            }
            | ScopeState::Denied {
                refreshing: Some(c),
                ..
            } => c.store(true, Ordering::Relaxed),
            _ => {}
        }
    }
}

#[derive(Debug, Clone)]
struct CachedDoc {
    doc: Arc<WikiDoc>,
    at: Instant,
}

#[derive(Debug, Clone)]
pub(super) struct FailedRead {
    at: Instant,
    attempts: u32,
    last_error: Option<String>,
}

impl FailedRead {
    fn backoff(&self) -> Duration {
        match self.attempts {
            0 | 1 => Duration::from_secs(10),
            2 => Duration::from_secs(60),
            _ => Duration::from_secs(300),
        }
    }
}

#[cfg_attr(test, allow(dead_code))]
pub(crate) enum WikiMsg {
    Scanned {
        generation: u64,
        scope: WikiScopeKey,
        outcome: ScanOutcome,
    },
    Read {
        generation: u64,
        read_id: u64,
        scope: WikiScopeKey,
        rel_file: PathBuf,
        outcome: ReadOutcome,
    },
    Rendered {
        generation: u64,
        doc_id: u64,
        width: usize,
        layout: Arc<FullLayout>,
    },
    RenderedRaw {
        generation: u64,
        doc_id: u64,
        layout: Arc<RawLayout>,
    },
    /// Sent unconditionally by [`RenderDropGuard`] when a render worker exits
    /// (including after cancellation or panic) once its `WorkerSlot` is freed.
    RenderDone {
        generation: u64,
        /// The cancel mark of that worker: which render it was.
        mark: Arc<AtomicBool>,
        /// What it could not lay out: it panicked.
        broken: Option<(u64, RenderTarget)>,
    },
}

/// Held by a render worker: its slot is free, and then its end is told,
/// however it ends.
pub(crate) struct RenderDropGuard {
    pub slot: Option<WorkerSlot>,
    pub tx: Sender<WikiMsg>,
    pub generation: u64,
    pub mark: Arc<AtomicBool>,
    pub what: (u64, RenderTarget),
}

impl Drop for RenderDropGuard {
    fn drop(&mut self) {
        // Release the WorkerSlot BEFORE notifying the UI thread so the
        // next `try_acquire` in `tick_wiki` sees the freed slot!
        self.slot.take();
        let _ = self.tx.send(WikiMsg::RenderDone {
            generation: self.generation,
            mark: Arc::clone(&self.mark),
            broken: std::thread::panicking().then_some(self.what),
        });
    }
}

/// Scope and server identity of a pinned TOC page in `wiki_win` (High 1 / Medium C).
#[derive(Debug, Clone)]
pub(super) struct PinnedScope {
    pub(super) scope: WikiScopeKey,
    pub(super) label: String,
    /// `(server_name, host, port)` when `scope` is Remote, so reconnecting to
    /// the same server rebinds the pin cleanly.
    remote_id: Option<(String, String, Option<u16>)>,
    /// Last resolved theme of a pinned remote wiki, kept as a `Theme` (not an
    /// `Arc<RemoteSession>`) so the colour stays if the server disconnects.
    pub(super) theme: Option<crate::theme::Theme>,
}

#[cfg(test)]
impl PinnedScope {
    pub(crate) fn new_for_test(scope: WikiScopeKey, label: String) -> Self {
        Self {
            scope,
            label,
            remote_id: None,
            theme: None,
        }
    }
}

pub(super) enum PinRemoteState {
    Live(WikiScopeKey, Arc<RemoteSession>),
    Disconnected,
    NotOpen,
    /// The settings turn the wiki of that server off.
    Off,
}

impl PinRemoteState {
    /// Why the pinned page cannot be read now.
    pub(super) fn why_not(&self) -> Option<&'static str> {
        use crate::i18n::t;
        match self {
            PinRemoteState::Live(..) => None,
            PinRemoteState::Disconnected => Some(t(
                "고정된 문서의 서버 연결이 끊어졌습니다.",
                "The pinned page's server is disconnected.",
            )),
            PinRemoteState::NotOpen => Some(t(
                "이 서버를 연 패널이 없습니다.",
                "No panel is currently on that server.",
            )),
            PinRemoteState::Off => Some(t(
                "이 서버의 위키가 꺼져 있습니다 (config.toml의 wiki_dir).",
                "The wiki of this server is off (wiki_dir in config.toml).",
            )),
        }
    }
}

type TocSyncKey = (WikiScopeKey, u64, Option<(PathBuf, MatchKind)>);

pub(crate) struct WikiState {
    /// Disabled by default in raw `App::new()` unit tests (like `fetcher` and
    /// `host`) so unrelated remote-session tests do not receive unexpected TOC
    /// scan commands; always enabled in real runs (`!cfg!(test)`) and in wiki
    /// tests via [`App::enable_wiki`].
    pub(crate) enabled: bool,
    pub(crate) generation: u64,
    next_read_id: u64,
    pub(super) next_toc_rev: u64,
    pub(crate) tx: Sender<WikiMsg>,
    rx: Receiver<WikiMsg>,
    pub(super) prep_tx: Sender<WikiPrepMsg>,
    pub(super) prep_rx: Receiver<WikiPrepMsg>,
    pub(super) preparing: HashMap<WikiTargetId, Arc<AtomicBool>>,
    pub(super) active_edit: Option<WikiTargetId>,
    pub(super) active_edit_draft: Option<ActiveWikiDraft>,
    pub(super) writes: Vec<WikiWriteOp>,
    pub(super) next_write_id: u64,
    /// Scopes to be scanned anew: a page was saved or deleted while a scan was
    /// under way (or no list was there). Taken out when a scan really starts.
    pub(super) rescan: HashSet<WikiScopeKey>,
    pub(crate) scopes: HashMap<WikiScopeKey, ScopeState>,
    pub(crate) in_flight: HashMap<(WikiScopeKey, PathBuf), (u64, Arc<AtomicBool>, Instant)>,
    pub(crate) live_local_scanners: Arc<AtomicUsize>,
    pub(crate) live_remote_scanners: Arc<AtomicUsize>,
    pub(crate) live_local_readers: Arc<AtomicUsize>,
    pub(crate) live_remote_readers: Arc<AtomicUsize>,
    pub(crate) live_renderers: Arc<AtomicUsize>,
    pub(crate) render_in_flight: Option<(u64, RenderTarget, Arc<AtomicBool>)>,
    /// Scope + display label + server identity of the pinned page in `wiki_win`.
    pub(super) pinned_scope: Option<PinnedScope>,
    /// When the current uncached page started waiting to be read (Medium 7).
    read_wait: Option<((WikiScopeKey, PathBuf), Instant)>,
    /// Last TOC snapshot pushed to `wiki_win`, to avoid cloning 2000 entries
    /// every frame (Low 12).
    last_toc_sync: Option<TocSyncKey>,
    docs: VecDeque<((WikiScopeKey, PathBuf), CachedDoc)>,
    /// Exponential backoff state for failed/missing reads (never cached forever).
    pub(super) failed: HashMap<(WikiScopeKey, PathBuf), FailedRead>,
    /// Timestamp of the last manual Ctrl+R refresh per scope (2s throttle).
    last_refresh_at: HashMap<WikiScopeKey, Instant>,
    /// Last active `(scope, cwd)` seen by `tick_wiki`, to detect folder re-entry.
    last_active: Option<(WikiScopeKey, PathBuf)>,
    pub(crate) local_scanner: LocalWikiScanner,
    pub(crate) local_reader: LocalWikiReader,
    /// Optional base dir for persistent wiki drafts (set in tests so system temp
    /// is never touched).
    #[cfg(test)]
    pub(crate) draft_base_dir: Option<PathBuf>,
}

impl Default for WikiState {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        let (prep_tx, prep_rx) = mpsc::channel();
        Self {
            enabled: !cfg!(test),
            generation: 0,
            next_read_id: 1,
            next_toc_rev: 1,
            tx,
            rx,
            prep_tx,
            prep_rx,
            preparing: HashMap::new(),
            active_edit: None,
            active_edit_draft: None,
            writes: Vec::new(),
            next_write_id: 1,
            rescan: HashSet::new(),
            scopes: HashMap::new(),
            in_flight: HashMap::new(),
            live_local_scanners: Arc::new(AtomicUsize::new(0)),
            live_remote_scanners: Arc::new(AtomicUsize::new(0)),
            live_local_readers: Arc::new(AtomicUsize::new(0)),
            live_remote_readers: Arc::new(AtomicUsize::new(0)),
            live_renderers: Arc::new(AtomicUsize::new(0)),
            render_in_flight: None,
            pinned_scope: None,
            read_wait: None,
            last_toc_sync: None,
            docs: VecDeque::new(),
            failed: HashMap::new(),
            last_refresh_at: HashMap::new(),
            last_active: None,
            local_scanner: Arc::new(crate::wiki_io::scan_local),
            local_reader: Arc::new(crate::wiki_io::read_local),
            #[cfg(test)]
            draft_base_dir: None,
        }
    }
}

impl WikiState {
    /// Cancel all in-flight scans and reads and clear cached indexes/pages.
    pub(crate) fn reset(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        for state in self.scopes.values() {
            state.cancel_in_flight();
        }
        for (_, cancel, _) in self.in_flight.values() {
            cancel.store(true, Ordering::Relaxed);
        }
        for cancel in self.preparing.values() {
            cancel.store(true, Ordering::Relaxed);
        }
        if let Some((_, _, cancel)) = self.render_in_flight.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.scopes.clear();
        self.rescan.clear();
        self.in_flight.clear();
        self.preparing.clear();
        self.pinned_scope = None;
        self.read_wait = None;
        self.last_toc_sync = None;
        self.docs.clear();
        self.failed.clear();
        self.last_refresh_at.clear();
        self.last_active = None;
    }

    fn scanner_pool(&self, scope: &WikiScopeKey) -> (&Arc<AtomicUsize>, usize) {
        match scope {
            WikiScopeKey::Local(_) => (&self.live_local_scanners, MAX_LOCAL_SCANNERS),
            WikiScopeKey::Remote { .. } => (&self.live_remote_scanners, MAX_REMOTE_SCANNERS),
        }
    }

    fn reader_pool(&self, scope: &WikiScopeKey) -> (&Arc<AtomicUsize>, usize) {
        match scope {
            WikiScopeKey::Local(_) => (&self.live_local_readers, MAX_LOCAL_READERS),
            WikiScopeKey::Remote { .. } => (&self.live_remote_readers, MAX_REMOTE_READERS),
        }
    }

    fn cached_doc(&self, scope: &WikiScopeKey, rel_file: &Path) -> Option<&CachedDoc> {
        self.docs
            .iter()
            .find(|((s, r), _)| s == scope && r == rel_file)
            .map(|(_, entry)| entry)
    }

    pub(super) fn store_doc(
        &mut self,
        scope: WikiScopeKey,
        rel_file: PathBuf,
        doc: Arc<WikiDoc>,
        at: Instant,
    ) {
        if let Some(pos) = self
            .docs
            .iter()
            .position(|((s, r), _)| *s == scope && *r == rel_file)
        {
            self.docs.remove(pos);
        } else if self.docs.len() >= DOC_CACHE_CAP {
            self.docs.pop_front();
        }
        self.docs
            .push_back(((scope, rel_file), CachedDoc { doc, at }));
    }

    pub(super) fn remove_doc(&mut self, scope: &WikiScopeKey, rel_file: &Path) {
        if let Some(pos) = self
            .docs
            .iter()
            .position(|((s, r), _)| s == scope && r == rel_file)
        {
            self.docs.remove(pos);
        }
    }

    fn record_failure(
        &mut self,
        key: (WikiScopeKey, PathBuf),
        now: Instant,
        reason: Option<String>,
    ) {
        let attempts = self
            .failed
            .get(&key)
            .map(|f| f.attempts.saturating_add(1))
            .unwrap_or(1);
        self.failed.insert(
            key,
            FailedRead {
                at: now,
                attempts,
                last_error: reason,
            },
        );
    }
}

/// Prepared info-column wiki payload owned during one `draw` frame.
pub(super) struct PreparedThirdWiki {
    pub(super) title: String,
    pub(super) kind: MatchKind,
    pub(super) doc: Arc<WikiDoc>,
    pub(super) partial_note: Option<String>,
}

impl App {
    /// Enable automatic wiki TOC scanning and page reading (always on outside
    /// tests; called explicitly by wiki tests).
    #[cfg(test)]
    pub(crate) fn enable_wiki(&mut self) {
        self.wiki.enabled = true;
    }

    /// Effective wiki scope of panel `idx`, or `None` when wiki is disabled
    /// globally/per-server, when viewing trash/archive/search list, or when a
    /// remote session is disconnected.
    pub(crate) fn panel_wiki_scope(
        &self,
        idx: usize,
    ) -> Option<(WikiScopeKey, Option<Arc<RemoteSession>>)> {
        if !self.wiki.enabled || !self.settings.wiki || self.trash_views.get(idx)?.is_some() {
            return None;
        }
        let panel = self.panels.get(idx)?;
        match &panel.location {
            Location::Local => {
                let dir = self.settings.wiki_dir.resolve(self.config_dir.as_deref())?;
                Some((WikiScopeKey::Local(dir), None))
            }
            Location::Remote(sess) if sess.is_alive() => {
                let dir = self.wiki_dir_of(sess)?;
                let key = WikiScopeKey::Remote {
                    session_id: sess.id,
                    server_name: sess.name.clone(),
                    wiki_dir: dir,
                };
                Some((key, Some(Arc::clone(sess))))
            }
            _ => None,
        }
    }

    /// The wiki folder of the server `s`; `None`: its wiki is off.
    fn wiki_dir_of(&self, s: &RemoteSession) -> Option<PathBuf> {
        let dir = match s.sftp_windows() {
            true => crate::servers::wiki_dir_on_windows,
            false => crate::servers::wiki_dir_for,
        };
        let servers = &self.settings.config.servers;
        dir(
            &s.name,
            &s.target.host,
            s.target.port,
            servers,
            &self.ssh_hosts,
        )
    }

    /// Resolve a pinned remote scope against currently open panels.
    /// Matches exact `session_id` first, then falls back to a live session of
    /// the same server `(name, host, port)` (e.g. after a reconnect).
    pub(super) fn resolve_pinned_remote(&self, pin: &PinnedScope) -> PinRemoteState {
        let WikiScopeKey::Remote { session_id, .. } = &pin.scope else {
            return PinRemoteState::NotOpen;
        };
        if let Some(sess) = self.panels.iter().find_map(|p| match &p.location {
            Location::Remote(sess) if sess.id == *session_id && sess.is_alive() => {
                Some(Arc::clone(sess))
            }
            _ => None,
        }) {
            if self.wiki_dir_of(&sess).is_none() {
                return PinRemoteState::Off;
            }
            return PinRemoteState::Live(pin.scope.clone(), sess);
        }
        if let Some((name, host, port)) = &pin.remote_id {
            // Check for a live reconnected session of the same server first.
            if let Some(sess) = self.panels.iter().find_map(|p| match &p.location {
                Location::Remote(sess)
                    if sess.name == *name
                        && sess.target.host == *host
                        && sess.target.port == *port
                        && sess.is_alive() =>
                {
                    Some(Arc::clone(sess))
                }
                _ => None,
            }) {
                let Some(dir) = self.wiki_dir_of(&sess) else {
                    return PinRemoteState::Off;
                };
                let new_scope = WikiScopeKey::Remote {
                    session_id: sess.id,
                    server_name: sess.name.clone(),
                    wiki_dir: dir,
                };
                return PinRemoteState::Live(new_scope, sess);
            }
            // If any panel is still on that server (same id or same identity)
            // but disconnected, report disconnected; otherwise no panel has it.
            let has_dead = self.panels.iter().any(|p| match &p.location {
                Location::Remote(sess) => {
                    (sess.id == *session_id
                        || (sess.name == *name
                            && sess.target.host == *host
                            && sess.target.port == *port))
                        && !sess.is_alive()
                }
                _ => false,
            });
            if has_dead {
                return PinRemoteState::Disconnected;
            }
        }
        PinRemoteState::NotOpen
    }

    pub(super) fn active_scope_label(&self) -> String {
        if self
            .trash_views
            .get(self.active)
            .is_some_and(Option::is_some)
        {
            return crate::i18n::t("휴지통", "Trash").to_string();
        }
        match &self.panels[self.active].location {
            Location::Local => crate::i18n::t("로컬", "Local").to_string(),
            Location::Remote(sess) => sess.name.clone(),
            Location::Archive(_) => crate::i18n::t("압축", "Archive").to_string(),
            Location::List(_) => crate::i18n::t("목록", "List").to_string(),
        }
    }

    /// True if `scope` is currently active on at least one panel.
    fn scope_is_active(&self, scope: &WikiScopeKey) -> bool {
        (0..2).any(|i| {
            self.panel_wiki_scope(i)
                .is_some_and(|(panel_scope, _)| &panel_scope == scope)
        })
    }

    /// Cancel and drop remote scopes whose session is no longer live on either
    /// panel so stale answers cannot linger after disconnect or server switch.
    fn prune_inactive_remote_scopes(&mut self) {
        let active: Vec<WikiScopeKey> = (0..2)
            .filter_map(|i| self.panel_wiki_scope(i).map(|(k, _)| k))
            .collect();
        self.wiki.scopes.retain(|k, state| {
            let keep = matches!(k, WikiScopeKey::Local(_)) || active.contains(k);
            if !keep {
                state.cancel_in_flight();
            }
            keep
        });
        self.wiki
            .rescan
            .retain(|k| matches!(k, WikiScopeKey::Local(_)) || active.contains(k));
        self.wiki.in_flight.retain(|(k, _), (_, cancel, _)| {
            let keep = matches!(k, WikiScopeKey::Local(_)) || active.contains(k);
            if !keep {
                cancel.store(true, Ordering::Relaxed);
            }
            keep
        });
        self.wiki
            .docs
            .retain(|((k, _), _)| matches!(k, WikiScopeKey::Local(_)) || active.contains(k));
        self.wiki
            .failed
            .retain(|(k, _), _| matches!(k, WikiScopeKey::Local(_)) || active.contains(k));
        self.wiki
            .last_refresh_at
            .retain(|k, _| matches!(k, WikiScopeKey::Local(_)) || active.contains(k));
    }

    /// Reset all wiki state (e.g. after `config.toml` reload changes `wiki` or
    /// `wiki_dir`).
    pub(super) fn reset_wiki(&mut self) {
        self.wiki.reset();
    }

    /// Refresh the active panel's wiki TOC and current page (e.g. on Ctrl+R).
    /// Keeps any currently shown index/doc visible until the fresh result
    /// arrives, and never starts a second scan or read while one is already
    /// under way for that scope/page.
    pub(super) fn refresh_active_wiki(&mut self) {
        let Some((scope, session)) = self.panel_wiki_scope(self.active) else {
            return;
        };
        let now = (self.mono)();
        if self
            .wiki
            .last_refresh_at
            .get(&scope)
            .is_some_and(|at| now.saturating_duration_since(*at) < MANUAL_REFRESH_MIN_GAP)
        {
            return;
        }
        self.wiki.last_refresh_at.insert(scope.clone(), now);
        self.wiki.failed.retain(|(s, _), _| s != &scope);
        if !self
            .wiki
            .scopes
            .get(&scope)
            .is_some_and(ScopeState::is_scanning)
        {
            self.start_wiki_scan(scope.clone(), session.clone());
        }
        if let Some((_, resolved)) = self.resolved_panel_wiki(self.active) {
            let key = (scope.clone(), resolved.entry.rel_file.clone());
            if !self.wiki.in_flight.contains_key(&key) {
                self.start_wiki_read(scope, session, resolved.entry.rel_file);
            }
        }
    }

    /// Resolve panel `idx`'s current folder against its loaded [`WikiIndex`].
    /// Never blocks or spawns I/O (safe to call during `draw`).
    pub(crate) fn resolved_panel_wiki(&self, idx: usize) -> Option<(WikiScopeKey, ResolvedWiki)> {
        let (scope, _) = self.panel_wiki_scope(idx)?;
        let index = self.wiki.scopes.get(&scope)?.index()?;
        let resolved = index.resolve(&self.panels[idx].cwd)?;
        Some((scope, resolved))
    }

    /// Path-bar wiki badge kind (`Exact` -> `[W]`, `Inherited` -> `[w]`) for
    /// both panels.
    pub(super) fn panel_wiki_marks(&self) -> [Option<MatchKind>; 2] {
        [
            self.resolved_panel_wiki(0).map(|(_, r)| r.kind),
            self.resolved_panel_wiki(1).map(|(_, r)| r.kind),
        ]
    }

    /// Info-column wiki document for the active panel, if loaded and ready.
    pub(super) fn active_third_wiki(&self) -> Option<PreparedThirdWiki> {
        let (scope, resolved) = self.resolved_panel_wiki(self.active)?;
        let cached = self.wiki.cached_doc(&scope, &resolved.entry.rel_file)?;
        let state = self.wiki.scopes.get(&scope)?;
        let is_remote = matches!(scope, WikiScopeKey::Remote { .. });
        let title = match resolved.kind {
            MatchKind::Exact => crate::i18n::t(" 위키 ", " Wiki ").to_string(),
            MatchKind::Inherited if resolved.is_root_overview() && is_remote => {
                crate::i18n::t(" 위키 (서버 개요) ", " Wiki (server) ").to_string()
            }
            MatchKind::Inherited => {
                let from = crate::dialog::clean(&resolved.entry.folder.to_string_lossy());
                crate::tr!(" 위키 (상위: {from}) ", " Wiki (from {from}) ")
            }
        };
        let partial_note = state.status_note().map(str::to_string);
        Some(PreparedThirdWiki {
            title,
            kind: resolved.kind,
            doc: Arc::clone(&cached.doc),
            partial_note,
        })
    }

    /// Poll background wiki workers and start any needed TOC scan or active-page
    /// read; returns `true` when visible wiki state changed.
    pub(super) fn tick_wiki(&mut self) -> bool {
        if !self.wiki.enabled || !self.settings.wiki {
            let had = !self.wiki.scopes.is_empty()
                || !self.wiki.in_flight.is_empty()
                || !self.wiki.docs.is_empty();
            if had {
                self.wiki.reset();
            }
            return had;
        }

        self.prune_inactive_remote_scopes();
        let now = (self.mono)();
        let mut changed = self.tick_wiki_writes();

        while let Ok(msg) = self.wiki.rx.try_recv() {
            match msg {
                WikiMsg::Scanned {
                    generation,
                    scope,
                    outcome,
                } => {
                    if generation != self.wiki.generation {
                        continue;
                    }
                    let is_local = matches!(scope, WikiScopeKey::Local(_));
                    if !is_local && !self.scope_is_active(&scope) {
                        self.wiki.scopes.remove(&scope);
                        continue;
                    }
                    // Older than a save or delete: the list that knows of it
                    // stays, and the scopes below are scanned again.
                    if self.wiki.rescan.contains(&scope)
                        && let Some(ScopeState::Ready { refreshing, .. }) =
                            self.wiki.scopes.get_mut(&scope)
                    {
                        *refreshing = None;
                        changed = true;
                        continue;
                    }
                    let outcome = match (outcome, self.wiki.scopes.get(&scope)) {
                        // a whole index is better than less of it; one that
                        // was cut short itself gives way to what is there now
                        (
                            ScanOutcome::Ready(index),
                            Some(ScopeState::Ready { index: held, .. }),
                        ) if index.late && !held.late && held.len() >= index.len() => {
                            ScanOutcome::Denied(crate::session::timeout_msg().into())
                        }
                        (outcome, _) => outcome,
                    };
                    match outcome {
                        ScanOutcome::Ready(index) => {
                            let list_changed = match self.wiki.scopes.get(&scope) {
                                Some(ScopeState::Ready { index: prev, .. }) => prev != &index,
                                _ => true,
                            };
                            if list_changed {
                                self.wiki.failed.retain(|(s, _), _| s != &scope);
                            }
                            let rev = self.wiki.next_toc_rev;
                            self.wiki.next_toc_rev = self.wiki.next_toc_rev.wrapping_add(1);
                            self.wiki.scopes.insert(
                                scope,
                                ScopeState::Ready {
                                    index,
                                    rev,
                                    at: now,
                                    refreshing: None,
                                    refresh_failed: None,
                                },
                            );
                        }
                        ScanOutcome::Denied(reason) => match self.wiki.scopes.get_mut(&scope) {
                            Some(ScopeState::Ready {
                                at,
                                refreshing,
                                refresh_failed,
                                ..
                            }) => {
                                // Keep the last good index visible; record the
                                // refresh failure and retry after `TOC_TTL`.
                                *at = now;
                                *refreshing = None;
                                *refresh_failed = Some(reason);
                            }
                            _ => {
                                self.wiki.scopes.insert(
                                    scope,
                                    ScopeState::Denied {
                                        reason,
                                        at: now,
                                        refreshing: None,
                                    },
                                );
                            }
                        },
                    }
                    changed = true;
                }
                WikiMsg::Read {
                    generation,
                    read_id,
                    scope,
                    rel_file,
                    outcome,
                } => {
                    if generation != self.wiki.generation {
                        continue;
                    }
                    let key = (scope.clone(), rel_file.clone());
                    match self.wiki.in_flight.get(&key) {
                        Some((id, _, _)) if *id == read_id => {
                            self.wiki.in_flight.remove(&key);
                        }
                        Some(_) => {
                            // A newer read for the same page is already running;
                            // ignore this late answer and keep the newer entry.
                            continue;
                        }
                        None => {}
                    }
                    let is_local = matches!(scope, WikiScopeKey::Local(_));
                    if !is_local && !self.scope_is_active(&scope) {
                        continue;
                    }
                    match outcome {
                        ReadOutcome::Doc(doc) => {
                            self.wiki.failed.remove(&key);
                            self.wiki.store_doc(scope, rel_file, doc, now);
                            changed = true;
                        }
                        ReadOutcome::Missing => {
                            self.wiki.remove_doc(&scope, &rel_file);
                            self.wiki.record_failure(
                                key,
                                now,
                                Some(
                                    crate::i18n::t(
                                        "위키 파일이 사라졌습니다",
                                        "Wiki file is missing",
                                    )
                                    .to_string(),
                                ),
                            );
                            changed = true;
                        }
                        ReadOutcome::Error(err) => {
                            self.wiki.record_failure(key, now, Some(err));
                            if self.wiki_win.is_some() {
                                changed = true;
                            }
                        }
                    }
                }
                WikiMsg::Rendered {
                    generation,
                    doc_id,
                    width,
                    layout,
                } => {
                    if generation != self.wiki.generation {
                        continue;
                    }
                    if matches!(
                        self.wiki.render_in_flight,
                        Some((id, RenderTarget::Formatted(w), _)) if id == doc_id && w == width
                    ) {
                        self.wiki.render_in_flight = None;
                    }
                    // Store on the open window ONLY if it still wants this exact doc & width.
                    if let Some(pane) = self.wiki_win.as_mut()
                        && pane.wanted_render == Some((doc_id, RenderTarget::Formatted(width)))
                    {
                        pane.store_full_layout(doc_id, width, layout);
                        pane.wanted_render = None;
                        changed = true;
                    }
                }
                WikiMsg::RenderedRaw {
                    generation,
                    doc_id,
                    layout,
                } => {
                    if generation != self.wiki.generation {
                        continue;
                    }
                    if matches!(
                        self.wiki.render_in_flight,
                        Some((id, RenderTarget::Raw, _)) if id == doc_id
                    ) {
                        self.wiki.render_in_flight = None;
                    }
                    if let Some(pane) = self.wiki_win.as_mut()
                        && pane.wanted_render == Some((doc_id, RenderTarget::Raw))
                    {
                        pane.store_raw_layout(doc_id, layout);
                        pane.wanted_render = None;
                        changed = true;
                    }
                }
                WikiMsg::RenderDone {
                    generation,
                    mark,
                    broken,
                } => {
                    if generation != self.wiki.generation {
                        continue;
                    }
                    // (an older render of the same page may end late)
                    if (self.wiki.render_in_flight.as_ref())
                        .is_some_and(|(_, _, now)| Arc::ptr_eq(now, &mark))
                    {
                        self.wiki.render_in_flight = None;
                    }
                    // What cannot be laid out would fail again and again: its
                    // source is shown, and `m` tries once more.
                    if let Some(what) = broken
                        && let Some(pane) = self.wiki_win.as_mut()
                        && pane.wanted_render == Some(what)
                    {
                        pane.wanted_render = None;
                        if what.1 != RenderTarget::Raw {
                            pane.show_source();
                            changed = true;
                            self.status = Some(
                                crate::i18n::t(
                                    "이 문서는 서식을 만들지 못해 원문으로 보입니다",
                                    "This page could not be formatted: its source is shown",
                                )
                                .into(),
                            );
                        }
                    }
                    // Medium A: if a render is still wanted (e.g. earlier
                    // `try_acquire` failed while cancelled workers held the
                    // slots, or the previous worker panicked), re-trigger now!
                    if let Some((wanted_id, wanted_target)) =
                        self.wiki_win.as_ref().and_then(|p| p.wanted_render)
                        && let Some((_, cached)) =
                            self.wiki.docs.iter().find(|(_, c)| c.doc.id == wanted_id)
                    {
                        let doc = Arc::clone(&cached.doc);
                        self.ensure_wiki_render(doc, wanted_target);
                        changed = true;
                    }
                }
            }
        }

        // 1. Ensure TOC scan is started once for each visible panel's scope, and
        // refresh stale scopes older than `TOC_TTL`.
        for idx in 0..2 {
            let Some((scope, session)) = self.panel_wiki_scope(idx) else {
                continue;
            };
            let needs_scan = match self.wiki.scopes.get(&scope) {
                None => true,
                Some(ScopeState::Scanning { .. }) => false,
                Some(ScopeState::Ready { at, refreshing, .. })
                | Some(ScopeState::Denied { at, refreshing, .. }) => {
                    refreshing.is_none()
                        && (now.saturating_duration_since(*at) >= TOC_TTL
                            || self.wiki.rescan.contains(&scope))
                }
            };
            if needs_scan {
                self.start_wiki_scan(scope, session);
            }
        }

        // 2. Determine what page(s) the active panel (or pinned wiki window)
        // currently wants, and cancel any in-flight read no longer wanted.
        let active_ctx = self
            .panel_wiki_scope(self.active)
            .map(|(s, sess)| (s, sess, self.panels[self.active].cwd.clone()));
        let active_place = active_ctx
            .as_ref()
            .map(|(s, _, cwd)| (s.clone(), cwd.clone()));
        let folder_entered = active_place != self.wiki.last_active;
        self.wiki.last_active = active_place;

        // High 1 / Medium C: a pinned page belongs to its own `pinned_scope`,
        // and automatically rebinds if the same remote server reconnected.
        let pinned_target: Option<(WikiScopeKey, Option<Arc<RemoteSession>>, PathBuf)> =
            if let (Some(rel_file), Some(pin_scope)) = (
                self.wiki_win
                    .as_ref()
                    .and_then(|p| p.pinned.as_ref().map(|e| e.rel_file.clone())),
                self.wiki.pinned_scope.clone(),
            ) {
                match &pin_scope.scope {
                    WikiScopeKey::Local(_) => Some((pin_scope.scope, None, rel_file)),
                    WikiScopeKey::Remote { .. } => match self.resolve_pinned_remote(&pin_scope) {
                        PinRemoteState::Live(new_scope, sess) => {
                            if let Some(ps) = self.wiki.pinned_scope.as_mut()
                                && ps.scope != new_scope
                            {
                                ps.scope = new_scope.clone();
                                changed = true;
                            }
                            Some((new_scope, Some(sess), rel_file))
                        }
                        _ => None,
                    },
                }
            } else {
                None
            };
        let panel_target: Option<(WikiScopeKey, Option<Arc<RemoteSession>>, PathBuf)> =
            active_ctx.as_ref().and_then(|(scope, session, cwd)| {
                let index = self.wiki.scopes.get(scope)?.index()?;
                let rel = index.resolve(cwd)?.entry.rel_file;
                Some((scope.clone(), session.clone(), rel))
            });
        let primary_target = if self.wiki_win.as_ref().is_some_and(|p| p.pinned.is_some()) {
            pinned_target
        } else {
            panel_target
        };
        let wanted = primary_target
            .as_ref()
            .map(|(scope, _, rel)| (scope.clone(), rel.clone()));

        self.wiki.in_flight.retain(|key, (_, cancel, _)| {
            let keep = wanted.as_ref().is_some_and(|w| w == key);
            if !keep {
                cancel.store(true, Ordering::Relaxed);
            }
            keep
        });

        // 3. Start a page read when uncached (and past exponential backoff), or
        // when the folder was just entered and the cached copy is older than `DOC_TTL`.
        let is_pinned = self.wiki_win.as_ref().is_some_and(|p| p.pinned.is_some());
        if let Some((scope, session, rel_file)) = primary_target.as_ref() {
            let key = (scope.clone(), rel_file.clone());
            let in_backoff = self.wiki.failed.get(&key).is_some_and(|f| {
                // Re-entering a folder caps the wait at `DOC_TTL` (60s) so it
                // never retries more often than once a minute on entry alone.
                let wait = if folder_entered {
                    f.backoff().min(DOC_TTL)
                } else {
                    f.backoff()
                };
                now.saturating_duration_since(f.at) < wait
            });
            let cached = self.wiki.cached_doc(scope, rel_file);
            let needs_read = match cached {
                None => !in_backoff,
                Some(c) => {
                    folder_entered
                        && !is_pinned
                        && !in_backoff
                        && now.saturating_duration_since(c.at) >= DOC_TTL
                }
            };
            // Medium 7: track how long the user has been waiting for an uncached
            // page even if both local reader slots are stuck on earlier reads.
            if cached.is_none() && !in_backoff {
                let keep = self.wiki.read_wait.as_ref().is_some_and(|(k, _)| k == &key);
                if !keep {
                    let started = self.wiki.in_flight.get(&key).map_or(now, |(_, _, s)| *s);
                    self.wiki.read_wait = Some((key.clone(), started));
                }
            } else {
                self.wiki.read_wait = None;
            }
            let (counter, limit) = self.wiki.reader_pool(scope);
            if needs_read
                && counter.load(Ordering::Acquire) < limit
                && !self.wiki.in_flight.contains_key(&key)
            {
                self.start_wiki_read(scope.clone(), session.clone(), rel_file.clone());
            }
        } else {
            self.wiki.read_wait = None;
        }

        // 4. While the wiki tool window is open, redraw once per second ONLY
        // when its scope is actively scanning or a page read is waiting
        // (Remark 4 / Medium 7: zero ticks at rest), or when a debounced resize
        // has settled.
        if let Some(pane) = self.wiki_win.as_mut() {
            if let Some((scope, _, _)) = active_ctx.as_ref()
                && !is_pinned
                && let Some(ScopeState::Scanning { started, .. }) = self.wiki.scopes.get(scope)
            {
                let secs = now.saturating_duration_since(*started).as_secs();
                if pane.last_scan_secs != Some(secs) {
                    pane.last_scan_secs = Some(secs);
                    changed = true;
                }
            } else if pane.last_scan_secs.take().is_some() {
                changed = true;
            }
            if let Some((_, started)) = self.wiki.read_wait.as_ref() {
                let secs = now.saturating_duration_since(*started).as_secs();
                if pane.last_load_secs != Some(secs) {
                    pane.last_load_secs = Some(secs);
                    changed = true;
                }
            } else if pane.last_load_secs.take().is_some() {
                changed = true;
            }
            if pane.resize_pending(now) {
                changed = true;
            }
        }

        changed
    }

    pub(super) fn session_for_wiki_scope(
        &self,
        scope: &WikiScopeKey,
    ) -> Option<Arc<RemoteSession>> {
        let WikiScopeKey::Remote { session_id, .. } = scope else {
            return None;
        };
        self.panels.iter().find_map(|p| {
            p.location
                .session()
                .filter(|s| s.id == *session_id && s.is_alive())
                .cloned()
        })
    }

    pub(super) fn start_wiki_scan(
        &mut self,
        scope: WikiScopeKey,
        session: Option<Arc<RemoteSession>>,
    ) {
        if self
            .wiki
            .scopes
            .get(&scope)
            .is_some_and(ScopeState::is_scanning)
        {
            return;
        }
        let (counter, limit) = self.wiki.scanner_pool(&scope);
        let Some(slot) = WorkerSlot::try_acquire(counter, limit) else {
            return;
        };
        self.wiki.rescan.remove(&scope);
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_worker = Arc::clone(&cancel);
        let tx = self.wiki.tx.clone();
        let generation = self.wiki.generation;
        let scope_worker = scope.clone();
        let local_scanner = Arc::clone(&self.wiki.local_scanner);
        let started = std::thread::Builder::new()
            .name("hdir-wiki-toc".into())
            .spawn(move || {
                let _slot = slot;
                let outcome = match (&scope_worker, session) {
                    (WikiScopeKey::Local(dir), _) => local_scanner(dir),
                    (WikiScopeKey::Remote { wiki_dir, .. }, Some(sess)) => {
                        crate::wiki_io::scan_remote(&sess, wiki_dir, &cancel_worker)
                    }
                    (WikiScopeKey::Remote { .. }, None) => {
                        ScanOutcome::Denied("disconnected".into())
                    }
                };
                if !cancel_worker.load(Ordering::Relaxed) {
                    let _ = tx.send(WikiMsg::Scanned {
                        generation,
                        scope: scope_worker,
                        outcome,
                    });
                }
            });
        match started {
            Ok(_) => match self.wiki.scopes.get_mut(&scope) {
                Some(ScopeState::Ready { refreshing, .. })
                | Some(ScopeState::Denied { refreshing, .. }) => {
                    *refreshing = Some(cancel);
                }
                _ => {
                    let now = (self.mono)();
                    self.wiki.scopes.insert(
                        scope,
                        ScopeState::Scanning {
                            cancel,
                            started: now,
                        },
                    );
                }
            },
            Err(e) => {
                let now = (self.mono)();
                match self.wiki.scopes.get_mut(&scope) {
                    Some(ScopeState::Ready {
                        at,
                        refreshing,
                        refresh_failed,
                        ..
                    }) => {
                        *at = now;
                        *refreshing = None;
                        *refresh_failed = Some(e.to_string());
                    }
                    _ => {
                        self.wiki.scopes.insert(
                            scope,
                            ScopeState::Denied {
                                reason: e.to_string(),
                                at: now,
                                refreshing: None,
                            },
                        );
                    }
                }
            }
        }
    }

    pub(super) fn start_wiki_read(
        &mut self,
        scope: WikiScopeKey,
        session: Option<Arc<RemoteSession>>,
        rel_file: PathBuf,
    ) {
        let (counter, limit) = self.wiki.reader_pool(&scope);
        let Some(slot) = WorkerSlot::try_acquire(counter, limit) else {
            return;
        };
        let read_id = self.wiki.next_read_id;
        self.wiki.next_read_id = self.wiki.next_read_id.wrapping_add(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_worker = Arc::clone(&cancel);
        let tx = self.wiki.tx.clone();
        let generation = self.wiki.generation;
        let scope_worker = scope.clone();
        let rel_worker = rel_file.clone();
        let local_reader = Arc::clone(&self.wiki.local_reader);
        let started = std::thread::Builder::new()
            .name("hdir-wiki-read".into())
            .spawn(move || {
                let _slot = slot;
                let outcome = match (&scope_worker, session) {
                    (WikiScopeKey::Local(dir), _) => local_reader(dir, &rel_worker),
                    (WikiScopeKey::Remote { wiki_dir, .. }, Some(sess)) => {
                        crate::wiki_io::read_remote(&sess, wiki_dir, &rel_worker, &cancel_worker)
                    }
                    (WikiScopeKey::Remote { .. }, None) => {
                        ReadOutcome::Error("disconnected".into())
                    }
                };
                if !cancel_worker.load(Ordering::Relaxed) {
                    let _ = tx.send(WikiMsg::Read {
                        generation,
                        read_id,
                        scope: scope_worker,
                        rel_file: rel_worker,
                        outcome,
                    });
                }
            });
        match started {
            Ok(_) => {
                let now = (self.mono)();
                self.wiki
                    .in_flight
                    .insert((scope, rel_file), (read_id, cancel, now));
            }
            Err(e) => {
                let now = (self.mono)();
                self.wiki
                    .record_failure((scope, rel_file), now, Some(e.to_string()));
            }
        }
    }

    /// Spawn a background worker to lay out formatted Markdown or raw text for
    /// `doc` so the UI thread never renders 256 KiB during `draw` (High 3).
    fn ensure_wiki_render(&mut self, doc: Arc<WikiDoc>, target: RenderTarget) {
        if let Some((cur_id, cur_target, cancel)) = &self.wiki.render_in_flight {
            if *cur_id == doc.id && *cur_target == target {
                return;
            }
            cancel.store(true, Ordering::Relaxed);
            self.wiki.render_in_flight = None;
        }
        let Some(slot) = WorkerSlot::try_acquire(&self.wiki.live_renderers, 2) else {
            return;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_worker = Arc::clone(&cancel);
        let tx = self.wiki.tx.clone();
        let generation = self.wiki.generation;
        let doc_id = doc.id;
        let started = std::thread::Builder::new()
            .name("hdir-wiki-render".into())
            .spawn(move || {
                let _guard = RenderDropGuard {
                    slot: Some(slot),
                    tx: tx.clone(),
                    generation,
                    mark: Arc::clone(&cancel_worker),
                    what: (doc_id, target),
                };
                if cancel_worker.load(Ordering::Relaxed) {
                    return;
                }
                match target {
                    RenderTarget::Formatted(width) => {
                        let layout =
                            WikiDoc::build_full_layout(&doc.clean_source, doc.truncated, width);
                        if !cancel_worker.load(Ordering::Relaxed) {
                            let _ = tx.send(WikiMsg::Rendered {
                                generation,
                                doc_id,
                                width,
                                layout,
                            });
                        }
                    }
                    RenderTarget::Raw => {
                        let layout = WikiDoc::build_raw_layout(&doc.clean_source);
                        if !cancel_worker.load(Ordering::Relaxed) {
                            let _ = tx.send(WikiMsg::RenderedRaw {
                                generation,
                                doc_id,
                                layout,
                            });
                        }
                    }
                }
            });
        if started.is_ok() {
            self.wiki.render_in_flight = Some((doc_id, target, cancel));
        }
    }

    // --- HDIR-497: read-only wiki tool window (`\ x W`) ---

    pub(super) fn toggle_wiki(&mut self) {
        if self.tool_toggles(crate::toolwin::Kind::Wiki) {
            return;
        }
        if let Some(why) = self.why_not(Context::Panel, Action::Wiki) {
            self.status = Some(why);
            return;
        }
        let scope_label = self.active_scope_label();
        self.status = None;
        self.close_tools();
        self.wiki.pinned_scope = None;
        self.wiki.last_toc_sync = None;
        let mut pane = crate::wiki_view::WikiPane::new(scope_label);
        pane.full = self.tool_sizes.full(crate::toolwin::Kind::Wiki);
        self.wiki_win = Some(pane);
        self.sync_wiki_toc();
        self.tool_opened(crate::toolwin::Kind::Wiki);
    }

    pub(super) fn close_wiki(&mut self) {
        self.wiki_win = None;
        self.wiki.pinned_scope = None;
        self.wiki.last_toc_sync = None;
        if let Some((_, _, cancel)) = self.wiki.render_in_flight.take() {
            cancel.store(true, Ordering::Relaxed);
        }
    }

    fn sync_wiki_toc(&mut self) {
        let Some((scope, _)) = self.panel_wiki_scope(self.active) else {
            if self.wiki.last_toc_sync.take().is_some()
                && let Some(pane) = self.wiki_win.as_mut()
            {
                pane.set_toc(Vec::new());
            }
            return;
        };
        let Some(ScopeState::Ready { index, rev, .. }) = self.wiki.scopes.get(&scope) else {
            if self.wiki.last_toc_sync.take().is_some()
                && let Some(pane) = self.wiki_win.as_mut()
            {
                pane.set_toc(Vec::new());
            }
            return;
        };
        let resolved = self.resolved_panel_wiki(self.active).map(|(_, r)| r);
        let resolved_key = resolved
            .as_ref()
            .map(|r| (r.entry.rel_file.clone(), r.kind));
        let sync_key = (scope.clone(), *rev, resolved_key);
        if self.wiki.last_toc_sync.as_ref() == Some(&sync_key) {
            return;
        }
        let items: Vec<crate::wiki_view::TocItem> = index
            .entries()
            .map(|e| {
                let match_kind = resolved
                    .as_ref()
                    .filter(|r| r.entry.rel_file == e.rel_file)
                    .map(|r| r.kind);
                crate::wiki_view::TocItem::new(e.clone(), match_kind)
            })
            .collect();
        self.wiki.last_toc_sync = Some(sync_key);
        if let Some(pane) = self.wiki_win.as_mut() {
            pane.set_toc(items);
        }
    }

    fn loading_elapsed_secs(&self, key: &(WikiScopeKey, PathBuf), now: Instant) -> u64 {
        if let Some((k, started)) = self.wiki.read_wait.as_ref()
            && k == key
        {
            return now.saturating_duration_since(*started).as_secs();
        }
        self.wiki.in_flight.get(key).map_or(0, |(_, _, started)| {
            now.saturating_duration_since(*started).as_secs()
        })
    }

    fn wiki_body_state(&self) -> (String, crate::wiki_view::WikiBodyState) {
        use crate::wiki_view::WikiBodyState;
        let now = (self.mono)();
        let default_label = self.active_scope_label();
        if !self.settings.wiki {
            return (
                default_label,
                WikiBodyState::Disabled {
                    reason: crate::i18n::t(
                        "config.toml에서 wiki = false로 설정되어 있습니다.",
                        "wiki = false is set in config.toml.",
                    )
                    .to_string(),
                },
            );
        }

        // High 1 / Medium C: if a TOC page is pinned, always resolve it against
        // its own `pinned_scope` (rebound to a live session of the same server
        // if reconnected).
        if let (Some(pin), Some(pin_info)) = (
            self.wiki_win.as_ref().and_then(|p| p.pinned.clone()),
            self.wiki.pinned_scope.clone(),
        ) {
            let pin_label = pin_info.label.clone();
            let pin_scope = match &pin_info.scope {
                WikiScopeKey::Local(_) => pin_info.scope.clone(),
                WikiScopeKey::Remote { .. } => match self.resolve_pinned_remote(&pin_info) {
                    PinRemoteState::Live(resolved_scope, _) => resolved_scope,
                    gone => {
                        let reason = gone.why_not().unwrap_or_default().to_string();
                        return (pin_label, WikiBodyState::Disabled { reason });
                    }
                },
            };
            let status_note = self
                .wiki
                .scopes
                .get(&pin_scope)
                .and_then(ScopeState::status_note)
                .map(str::to_string);
            if let Some(cached) = self.wiki.cached_doc(&pin_scope, &pin.rel_file) {
                return (
                    pin_label,
                    WikiBodyState::Page {
                        doc: Arc::clone(&cached.doc),
                        folder: pin.folder,
                        kind: MatchKind::Exact,
                        pinned: true,
                        status_note,
                    },
                );
            }
            let key = (pin_scope, pin.rel_file);
            if self.wiki.in_flight.contains_key(&key) {
                return (
                    pin_label,
                    WikiBodyState::LoadingPage {
                        folder: pin.folder,
                        elapsed_secs: self.loading_elapsed_secs(&key, now),
                    },
                );
            }
            if let Some(fail) = self.wiki.failed.get(&key) {
                return (
                    pin_label,
                    WikiBodyState::ReadError {
                        folder: pin.folder,
                        reason: fail
                            .last_error
                            .clone()
                            .unwrap_or_else(|| crate::i18n::t("읽기 실패", "Read failed").into()),
                    },
                );
            }
            return (
                pin_label,
                WikiBodyState::LoadingPage {
                    folder: pin.folder,
                    elapsed_secs: self.loading_elapsed_secs(&key, now),
                },
            );
        }

        // Low 9: Trash view and search-result list have no folder of their own.
        if self
            .trash_views
            .get(self.active)
            .is_some_and(Option::is_some)
        {
            return (
                default_label,
                WikiBodyState::Disabled {
                    reason: crate::i18n::t(
                        "이 화면에는 연결된 폴더가 없습니다.",
                        "There is no folder in this view.",
                    )
                    .to_string(),
                },
            );
        }
        let panel = &self.panels[self.active];
        match &panel.location {
            Location::List(_) => {
                return (
                    default_label,
                    WikiBodyState::Disabled {
                        reason: crate::i18n::t(
                            "이 화면에는 연결된 폴더가 없습니다.",
                            "There is no folder in this view.",
                        )
                        .to_string(),
                    },
                );
            }
            Location::Remote(sess) if !sess.is_alive() => {
                return (
                    default_label,
                    WikiBodyState::Disabled {
                        reason: crate::i18n::t(
                            "서버 연결이 끊어졌습니다.",
                            "Server is disconnected.",
                        )
                        .to_string(),
                    },
                );
            }
            Location::Archive(_) => {
                return (
                    default_label,
                    WikiBodyState::Disabled {
                        reason: crate::i18n::t(
                            "압축 파일 안에서는 위키를 볼 수 없습니다.",
                            "Wiki is not available inside archives.",
                        )
                        .to_string(),
                    },
                );
            }
            _ => {}
        }
        let Some((scope, _)) = self.panel_wiki_scope(self.active) else {
            return (
                default_label,
                WikiBodyState::Disabled {
                    reason: crate::i18n::t(
                        "config.toml의 wiki_dir 설정이 비어 있거나 잘못되었습니다.",
                        "wiki_dir in config.toml is disabled or invalid.",
                    )
                    .to_string(),
                },
            );
        };
        let wiki_dir = match &scope {
            WikiScopeKey::Local(d) | WikiScopeKey::Remote { wiki_dir: d, .. } => d.clone(),
        };
        let Some(state) = self.wiki.scopes.get(&scope) else {
            return (
                default_label,
                WikiBodyState::Scanning {
                    wiki_dir,
                    elapsed_secs: 0,
                },
            );
        };
        let body = match state {
            ScopeState::Scanning { started, .. } => WikiBodyState::Scanning {
                wiki_dir,
                elapsed_secs: now.saturating_duration_since(*started).as_secs(),
            },
            ScopeState::Denied { reason, .. } => WikiBodyState::Denied {
                wiki_dir,
                reason: reason.clone(),
            },
            ScopeState::Ready { index, .. } => {
                let status_note = state.status_note().map(str::to_string);
                let Some(resolved) = index.resolve(&panel.cwd) else {
                    return (
                        default_label,
                        WikiBodyState::NoPage {
                            cwd: panel.cwd.clone(),
                            wiki_dir,
                            toc_count: index.len(),
                        },
                    );
                };
                let entry = resolved.entry;
                let kind = resolved.kind;
                if let Some(cached) = self.wiki.cached_doc(&scope, &entry.rel_file) {
                    return (
                        default_label,
                        WikiBodyState::Page {
                            doc: Arc::clone(&cached.doc),
                            folder: entry.folder,
                            kind,
                            pinned: false,
                            status_note,
                        },
                    );
                }
                let key = (scope.clone(), entry.rel_file.clone());
                if self.wiki.in_flight.contains_key(&key) {
                    return (
                        default_label,
                        WikiBodyState::LoadingPage {
                            folder: entry.folder,
                            elapsed_secs: self.loading_elapsed_secs(&key, now),
                        },
                    );
                }
                if let Some(fail) = self.wiki.failed.get(&key) {
                    return (
                        default_label,
                        WikiBodyState::ReadError {
                            folder: entry.folder,
                            reason: fail.last_error.clone().unwrap_or_else(|| {
                                crate::i18n::t("읽기 실패", "Read failed").into()
                            }),
                        },
                    );
                }
                WikiBodyState::LoadingPage {
                    folder: entry.folder,
                    elapsed_secs: self.loading_elapsed_secs(&key, now),
                }
            }
        };
        (default_label, body)
    }

    /// Theme for the wiki window: pinned pages follow their pinned server's
    /// live theme, falling back to the last saved `Theme` (never holding a
    /// session) when the server is no longer live; unpinned pages follow the
    /// active panel's scope.
    pub(super) fn wiki_displayed_theme(&self) -> crate::theme::Theme {
        if self
            .wiki_win
            .as_ref()
            .and_then(|p| p.pinned.as_ref())
            .is_some()
            && let Some(pin_info) = self.wiki.pinned_scope.as_ref()
        {
            return match &pin_info.scope {
                WikiScopeKey::Local(_) => self.theme.clone(),
                WikiScopeKey::Remote { .. } => match self.resolve_pinned_remote(pin_info) {
                    PinRemoteState::Live(_, sess) => self.theme_for_session(&sess),
                    _ => pin_info.theme.clone().unwrap_or_else(|| self.theme.clone()),
                },
            };
        }
        match self.panels[self.active].location.session() {
            Some(sess) => self.theme_for_session(sess),
            None => self.theme.clone(),
        }
    }

    pub(super) fn draw_wiki(&mut self, frame: &mut Frame, area: ratatui::layout::Rect, hint: &str) {
        self.sync_wiki_toc();
        let (scope_label, body) = self.wiki_body_state();
        let now = (self.mono)();
        let focused = self.wiki_takes_keys();
        // A pinned page keeps the theme for when its server is not connected any
        // more; not what stands in for it while the server's own is being read.
        // (asked before the theme is made: the reading may end in between)
        let settled = (self.wiki.pinned_scope.as_ref()).is_some_and(|pin| {
            matches!(self.resolve_pinned_remote(pin),
                PinRemoteState::Live(_, sess) if !self.awaiting_server_home(&sess))
        });
        let theme = self.tool_theme(crate::toolwin::Kind::Wiki);
        if let Some(pin) = self.wiki.pinned_scope.as_mut().filter(|_| settled) {
            pin.theme = Some(theme.clone());
        }
        let wanted = if let Some(pane) = self.wiki_win.as_mut() {
            pane.scope_label = crate::dialog::clean(&scope_label);
            pane.draw(frame, area, &body, &theme, now, focused, hint);
            pane.wanted_render
        } else {
            None
        };
        if let (Some((doc_id, target)), crate::wiki_view::WikiBodyState::Page { doc, .. }) =
            (wanted, body)
            && doc.id == doc_id
        {
            self.ensure_wiki_render(doc, target);
        }
    }

    pub(super) fn handle_wiki_key(&mut self, key: KeyEvent) {
        let typing = self
            .wiki_win
            .as_ref()
            .is_some_and(crate::wiki_view::WikiPane::typing);
        if !typing && self.open_leader(&key, Context::Wiki) {
            return;
        }
        let is_full = self.tool_full();
        let can_shrink = self.tool_could_shrink();
        let outcome = match self.wiki_win.as_mut() {
            Some(pane) => pane.handle_key(key, is_full, can_shrink),
            None => return,
        };
        self.apply_wiki_outcome(outcome);
    }

    pub(super) fn wiki_command(&mut self, cmd: crate::leader::Cmd) {
        use crate::leader::Cmd;
        let key = match cmd {
            Cmd::Action(Action::Quit | Action::Cancel | Action::Wiki) => {
                self.tool_closes(crate::toolwin::Kind::Wiki);
                return;
            }
            Cmd::Action(Action::Enter) => KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            Cmd::Key(4) => KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE),
            Cmd::Key(5) | Cmd::Letter('r') => KeyEvent::new(KeyCode::F(5), KeyModifiers::NONE),
            Cmd::Key(7) => KeyEvent::new(KeyCode::F(7), KeyModifiers::NONE),
            Cmd::Key(8) => KeyEvent::new(KeyCode::F(8), KeyModifiers::NONE),
            Cmd::Letter(c) => KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE),
            _ => return,
        };
        self.handle_wiki_key(key);
    }

    pub(super) fn handle_wiki_click(&mut self, col: u16, row: u16) {
        let outcome = match self.wiki_win.as_mut() {
            Some(pane) => pane.handle_click(col, row),
            None => return,
        };
        self.apply_wiki_outcome(outcome);
    }

    pub(super) fn handle_wiki_scroll(&mut self, delta: isize) {
        if let Some(pane) = self.wiki_win.as_mut() {
            pane.handle_scroll(delta);
        }
    }

    fn apply_wiki_outcome(&mut self, outcome: crate::wiki_view::WikiOutcome) {
        use crate::wiki_view::WikiOutcome;
        match outcome {
            WikiOutcome::None => {}
            WikiOutcome::Close => self.tool_closes(crate::toolwin::Kind::Wiki),
            WikiOutcome::ShrinkFullscreen => {
                if let Some(pane) = self.wiki_win.as_mut() {
                    pane.full = false;
                }
                self.tool_sizes.set(crate::toolwin::Kind::Wiki, false);
            }
            WikiOutcome::ToggleFullscreen => {
                if !self.no_room_around()
                    && let Some(pane) = self.wiki_win.as_mut()
                {
                    pane.full = !pane.full;
                    let full = pane.full;
                    self.tool_sizes.set(crate::toolwin::Kind::Wiki, full);
                }
            }
            WikiOutcome::Refresh => {
                // High 1 / Medium C / Low G: if a page is pinned, always
                // re-read the pinned page from its own scope (even if a TOC
                // scan is currently running on that wiki).
                if let (Some(pin), Some(pin_info)) = (
                    self.wiki_win.as_ref().and_then(|p| p.pinned.clone()),
                    self.wiki.pinned_scope.clone(),
                ) {
                    let (pin_scope, session) = match &pin_info.scope {
                        WikiScopeKey::Local(_) => (pin_info.scope.clone(), None),
                        WikiScopeKey::Remote { .. } => {
                            match self.resolve_pinned_remote(&pin_info) {
                                PinRemoteState::Live(resolved_scope, sess) => {
                                    if let Some(ps) = self.wiki.pinned_scope.as_mut() {
                                        ps.scope = resolved_scope.clone();
                                    }
                                    (resolved_scope, Some(sess))
                                }
                                gone => {
                                    if let Some(pane) = self.wiki_win.as_mut() {
                                        pane.note = gone.why_not().map(str::to_string);
                                    }
                                    return;
                                }
                            }
                        }
                    };
                    let key = (pin_scope.clone(), pin.rel_file.clone());
                    self.wiki.failed.remove(&key);
                    if !self.wiki.in_flight.contains_key(&key) {
                        self.start_wiki_read(pin_scope, session, pin.rel_file);
                    }
                    return;
                }
                if let Some((scope, _)) = self.panel_wiki_scope(self.active) {
                    if self
                        .wiki
                        .scopes
                        .get(&scope)
                        .is_some_and(ScopeState::is_scanning)
                    {
                        if let Some(pane) = self.wiki_win.as_mut() {
                            pane.note = Some(
                                crate::i18n::t(
                                    "이전 목차 읽기가 아직 진행 중입니다",
                                    "An earlier index scan is still running",
                                )
                                .to_string(),
                            );
                        }
                        return;
                    }
                    self.refresh_active_wiki();
                }
            }
            WikiOutcome::OpenPage(entry) => {
                if let Some((scope, session)) = self.panel_wiki_scope(self.active) {
                    let label = self.active_scope_label();
                    let remote_id = session
                        .as_ref()
                        .map(|s| (s.name.clone(), s.target.host.clone(), s.target.port));
                    self.wiki.pinned_scope = Some(PinnedScope {
                        scope: scope.clone(),
                        label,
                        remote_id,
                        // (drawing it finds out)
                        theme: None,
                    });
                    let key = (scope.clone(), entry.rel_file.clone());
                    self.wiki.failed.remove(&key);
                    if self.wiki.cached_doc(&scope, &entry.rel_file).is_none()
                        && !self.wiki.in_flight.contains_key(&key)
                    {
                        self.start_wiki_read(scope, session, entry.rel_file);
                    }
                }
            }
            WikiOutcome::Unpin => {
                self.wiki.pinned_scope = None;
            }
            WikiOutcome::JumpFolder(folder) => {
                // High 2 / Medium B: never call `folder.is_dir()` on the UI
                // thread, and enter remote folders (including `/`) directly via
                // `go_server_dir`.
                let idx = self.active;
                match &self.panels[idx].location {
                    Location::Local => {
                        self.go_local_dir(idx, folder);
                    }
                    Location::Remote(sess) => {
                        let sess = Arc::clone(sess);
                        // (a page of a Windows server names `C:\…`)
                        let folder = match sess.sftp_windows() {
                            true => {
                                let folder = folder.to_string_lossy();
                                let at = crate::sftp_panel::typed(b"/", b"/", &folder, true);
                                PathBuf::from(crate::platform::os_from_bytes(at))
                            }
                            false => folder,
                        };
                        self.go_server_dir(&sess, folder);
                    }
                    Location::Archive(_) | Location::List(_) => {}
                }
            }
            WikiOutcome::AddPage => self.start_wiki_add(),
            WikiOutcome::EditCurrent => self.start_wiki_edit_current(),
            WikiOutcome::EditEntry(entry) => self.start_wiki_edit_entry(entry),
            WikiOutcome::DeleteCurrent => self.start_wiki_delete_current(),
            WikiOutcome::DeleteEntry(entry) => self.start_wiki_delete_entry(entry),
        }
    }
}
