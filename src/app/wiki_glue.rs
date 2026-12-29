//! HDIR-496: background TOC scanning, page caching, and active-panel resolution
//! for the shared server/folder wiki.
//!
//! Invariants:
//! - UI thread never touches local disk or SSH; TOC scans and page reads run on
//!   background workers and report via `mpsc`.
//! - Every request/response carries [`WikiScopeKey`] (which includes the live
//!   `Arc<RemoteSession>` pointer identity) and `rel_file` (plus `generation`),
//!   so late answers after switching servers, disconnecting, changing folders,
//!   or reloading config can never attach to the wrong server or folder.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};

use super::*;
use crate::session::RemoteSession;
use crate::vfs::Location;
use crate::wiki::{MatchKind, ResolvedWiki, WikiDoc, WikiIndex};
use crate::wiki_io::{ReadOutcome, ScanOutcome};

/// Maximum cached wiki documents across scopes (LRU).
const DOC_CACHE_CAP: usize = 32;
/// Maximum concurrent wiki page-read workers in flight.
const MAX_DOC_READERS: usize = 2;

pub(crate) type LocalWikiScanner = Arc<dyn Fn(&Path) -> ScanOutcome + Send + Sync>;
pub(crate) type LocalWikiReader = Arc<dyn Fn(&Path, &Path) -> ReadOutcome + Send + Sync>;

/// Uniquely identifies a wiki backing directory and live session instance.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum WikiScopeKey {
    Local(PathBuf),
    Remote {
        session_id: usize,
        server_name: String,
        wiki_dir: PathBuf,
    },
}

#[derive(Debug)]
pub(crate) enum ScopeState {
    Scanning {
        cancel: Arc<AtomicBool>,
    },
    Ready(WikiIndex),
    /// Kept for HDIR-497's wiki tool window to display why the TOC could not be
    /// read (e.g. Permission denied).
    #[allow(dead_code)]
    Denied(String),
}

enum WikiMsg {
    Scanned {
        generation: u64,
        scope: WikiScopeKey,
        outcome: ScanOutcome,
    },
    Read {
        generation: u64,
        scope: WikiScopeKey,
        rel_file: PathBuf,
        outcome: ReadOutcome,
    },
}

pub(crate) struct WikiState {
    /// Disabled by default in raw `App::new()` unit tests (like `fetcher` and
    /// `host`) so unrelated remote-session tests do not receive unexpected TOC
    /// scan commands; always enabled in real runs (`!cfg!(test)`) and in wiki
    /// tests via [`App::enable_wiki`].
    pub(crate) enabled: bool,
    generation: u64,
    tx: Sender<WikiMsg>,
    rx: Receiver<WikiMsg>,
    pub(crate) scopes: HashMap<WikiScopeKey, ScopeState>,
    in_flight: HashMap<(WikiScopeKey, PathBuf), Arc<AtomicBool>>,
    docs: VecDeque<((WikiScopeKey, PathBuf), ReadOutcome)>,
    pub(crate) local_scanner: LocalWikiScanner,
    pub(crate) local_reader: LocalWikiReader,
}

impl Default for WikiState {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            enabled: !cfg!(test),
            generation: 0,
            tx,
            rx,
            scopes: HashMap::new(),
            in_flight: HashMap::new(),
            docs: VecDeque::new(),
            local_scanner: Arc::new(crate::wiki_io::scan_local),
            local_reader: Arc::new(crate::wiki_io::read_local),
        }
    }
}

impl WikiState {
    /// Cancel all in-flight scans and reads and clear cached indexes/pages.
    pub(crate) fn reset(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        for state in self.scopes.values() {
            if let ScopeState::Scanning { cancel } = state {
                cancel.store(true, Ordering::Relaxed);
            }
        }
        for cancel in self.in_flight.values() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.scopes.clear();
        self.in_flight.clear();
        self.docs.clear();
    }

    fn cached_doc(&self, scope: &WikiScopeKey, rel_file: &Path) -> Option<&ReadOutcome> {
        self.docs
            .iter()
            .find(|((s, r), _)| s == scope && r == rel_file)
            .map(|(_, out)| out)
    }

    fn store_doc(&mut self, scope: WikiScopeKey, rel_file: PathBuf, outcome: ReadOutcome) {
        if let Some(pos) = self
            .docs
            .iter()
            .position(|((s, r), _)| *s == scope && *r == rel_file)
        {
            self.docs.remove(pos);
        } else if self.docs.len() >= DOC_CACHE_CAP {
            self.docs.pop_front();
        }
        self.docs.push_back(((scope, rel_file), outcome));
    }
}

/// Prepared info-column wiki payload owned during one `draw` frame.
pub(super) struct PreparedThirdWiki {
    pub(super) title: String,
    pub(super) kind: MatchKind,
    pub(super) doc: Arc<WikiDoc>,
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
                let dir = crate::servers::wiki_dir_for(
                    &sess.name,
                    &sess.target.host,
                    &self.settings.config.servers,
                )?;
                let key = WikiScopeKey::Remote {
                    session_id: Arc::as_ptr(sess) as usize,
                    server_name: sess.name.clone(),
                    wiki_dir: dir,
                };
                Some((key, Some(Arc::clone(sess))))
            }
            _ => None,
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
            if !keep && let ScopeState::Scanning { cancel } = state {
                cancel.store(true, Ordering::Relaxed);
            }
            keep
        });
        self.wiki.in_flight.retain(|(k, _), cancel| {
            let keep = matches!(k, WikiScopeKey::Local(_)) || active.contains(k);
            if !keep {
                cancel.store(true, Ordering::Relaxed);
            }
            keep
        });
        self.wiki
            .docs
            .retain(|((k, _), _)| matches!(k, WikiScopeKey::Local(_)) || active.contains(k));
    }

    /// Reset all wiki state (e.g. after `config.toml` reload changes `wiki` or
    /// `wiki_dir`).
    pub(super) fn reset_wiki(&mut self) {
        self.wiki.reset();
    }

    /// Resolve panel `idx`'s current folder against its loaded [`WikiIndex`].
    /// Never blocks or spawns I/O (safe to call during `draw`).
    pub(crate) fn resolved_panel_wiki(&self, idx: usize) -> Option<(WikiScopeKey, ResolvedWiki)> {
        let (scope, _) = self.panel_wiki_scope(idx)?;
        let ScopeState::Ready(index) = self.wiki.scopes.get(&scope)? else {
            return None;
        };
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
        let ReadOutcome::Doc(doc) = self.wiki.cached_doc(&scope, &resolved.entry.rel_file)? else {
            return None;
        };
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
        Some(PreparedThirdWiki {
            title,
            kind: resolved.kind,
            doc: Arc::clone(doc),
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

        let mut changed = false;
        while let Ok(msg) = self.wiki.rx.try_recv() {
            match msg {
                WikiMsg::Scanned {
                    generation,
                    scope,
                    outcome,
                } => {
                    if generation != self.wiki.generation || !self.scope_is_active(&scope) {
                        continue;
                    }
                    let next = match outcome {
                        ScanOutcome::Ready(idx) => ScopeState::Ready(idx),
                        ScanOutcome::Denied(reason) => ScopeState::Denied(reason),
                    };
                    self.wiki.scopes.insert(scope, next);
                    changed = true;
                }
                WikiMsg::Read {
                    generation,
                    scope,
                    rel_file,
                    outcome,
                } => {
                    if generation != self.wiki.generation {
                        continue;
                    }
                    self.wiki
                        .in_flight
                        .remove(&(scope.clone(), rel_file.clone()));
                    if !self.scope_is_active(&scope) {
                        continue;
                    }
                    self.wiki.store_doc(scope, rel_file, outcome);
                    changed = true;
                }
            }
        }

        // 1. Ensure TOC scan is started once for each visible panel's scope.
        for idx in 0..2 {
            let Some((scope, session)) = self.panel_wiki_scope(idx) else {
                continue;
            };
            if self.wiki.scopes.contains_key(&scope) {
                continue;
            }
            self.start_wiki_scan(scope, session);
        }

        // 2. Ensure the active panel's resolved wiki document is cached or being read.
        if self.wiki.in_flight.len() < MAX_DOC_READERS
            && let Some((scope, session)) = self.panel_wiki_scope(self.active)
            && let Some(ScopeState::Ready(index)) = self.wiki.scopes.get(&scope)
            && let Some(resolved) = index.resolve(&self.panels[self.active].cwd)
        {
            let rel_file = resolved.entry.rel_file;
            let key = (scope.clone(), rel_file.clone());
            if self.wiki.cached_doc(&scope, &rel_file).is_none()
                && !self.wiki.in_flight.contains_key(&key)
            {
                self.start_wiki_read(scope, session, rel_file);
            }
        }

        changed
    }

    fn start_wiki_scan(&mut self, scope: WikiScopeKey, session: Option<Arc<RemoteSession>>) {
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_worker = Arc::clone(&cancel);
        let tx = self.wiki.tx.clone();
        let generation = self.wiki.generation;
        let scope_worker = scope.clone();
        let local_scanner = Arc::clone(&self.wiki.local_scanner);
        let started = std::thread::Builder::new()
            .name("hdir-wiki-toc".into())
            .spawn(move || {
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
            Ok(_) => {
                self.wiki
                    .scopes
                    .insert(scope, ScopeState::Scanning { cancel });
            }
            Err(e) => {
                self.wiki
                    .scopes
                    .insert(scope, ScopeState::Denied(e.to_string()));
            }
        }
    }

    fn start_wiki_read(
        &mut self,
        scope: WikiScopeKey,
        session: Option<Arc<RemoteSession>>,
        rel_file: PathBuf,
    ) {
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
                        scope: scope_worker,
                        rel_file: rel_worker,
                        outcome,
                    });
                }
            });
        match started {
            Ok(_) => {
                self.wiki.in_flight.insert((scope, rel_file), cancel);
            }
            Err(e) => {
                self.wiki
                    .store_doc(scope, rel_file, ReadOutcome::Error(e.to_string()));
            }
        }
    }
}
