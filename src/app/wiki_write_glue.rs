//! HDIR-498 part 2: wiki add (`a`), edit (`e`), and delete (`d`) orchestration.
//!
//! Invariants:
//! - Every read, draft creation, Markdown parse, write, and delete runs on a
//!   background worker.
//! - Target identity uses `(machine, wiki_dir, rel_file)` via `servers::machine`
//!   (never `session_id`), so reconnects and server aliases never bypass the
//!   duplicate-operation guard.
//! - Only one edit preparation or waiting edit is allowed at a time; stale
//!   preparations from before `reset()` or after closing/moving away are
//!   dropped and their untouched drafts cleaned up.
//! - Drafts are created persistently (`TempDir::keep()`) BEFORE the editor
//!   opens, and a single atomic `compare_exchange` decides between worker
//!   deletion-on-save vs quit-time preservation-and-reporting.
//! - Delete always uses `Dialog::danger_choice` with Cancel default and settle
//!   time, captures the exact target (including `inherited_from` and
//!   `current_folder`) in `PendingAction::WikiDelete`, warns clearly when
//!   deleting a parent folder's page or deleting permanently on a server, and
//!   goes through `self.trash` locally.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use super::*;
use crate::checksum::Sha256;
use crate::dialog::{self, Dialog};
use crate::i18n::t;
use crate::leader::Cmd;
use crate::session::RemoteSession;
use crate::temp_copy::Held;
use crate::vfs::Location;
use crate::wiki::{MatchKind, WikiDoc, WikiEntry, folder_to_rel};
use crate::wiki_io::{
    WikiStamp, WikiWriteError, admin_mkdir_hint, create_wiki_draft, create_wiki_draft_in,
    delete_remote, ensure_default_local_wiki_dir, is_root_owned_draft, local_wiki_delete,
    local_wiki_read_for_edit, local_wiki_write, read_remote_for_edit, validate_wiki_write_bytes,
    write_remote,
};
use crate::wiki_view::WikiTab;

use super::wiki_glue::{PinRemoteState, ScopeState, WikiScopeKey};

/// Atomic state shared between a save worker and `finish_wiki_writes_notes`
/// so either the worker deletes the draft on save OR quit keeps and reports it
/// — never both, and never a false "interrupted" after a real save.
const SAVE_STATE_RUNNING: u8 = 0;
const SAVE_STATE_SAVED: u8 = 1;
const SAVE_STATE_ABANDONED: u8 = 2;

/// Session-independent wiki location identity (`servers::machine` for remote).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum WikiMachineKey {
    Local(PathBuf),
    Remote {
        machine: (String, u16),
        wiki_dir: PathBuf,
    },
}

/// Session-independent target key for duplicate-operation detection.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct WikiTargetId {
    pub(super) machine: WikiMachineKey,
    pub(super) rel_file: PathBuf,
}

/// Exact target captured when the delete confirmation dialog opens so moving
/// the panel or changing selection/pin never deletes a different page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WikiDeleteTarget {
    pub(super) scope: WikiScopeKey,
    pub(super) target_id: WikiTargetId,
    pub(super) session: Option<Arc<RemoteSession>>,
    pub(super) wiki_dir: PathBuf,
    pub(super) folder: PathBuf,
    pub(super) rel_file: PathBuf,
    pub(super) scope_label: String,
    pub(super) stamp: Vec<u8>,
    /// Set when deleting an inherited parent folder's page from Body.
    pub(super) inherited_from: Option<PathBuf>,
    /// Panel folder at the moment `d` was pressed (shown beside `inherited_from`).
    pub(super) current_folder: PathBuf,
}

/// Metadata of a draft currently open in the external editor (for quit/SIGHUP reporting).
pub(super) struct ActiveWikiDraft {
    pub(super) folder: PathBuf,
    pub(super) rel_file: PathBuf,
    pub(super) scope_label: String,
    pub(super) draft_file: PathBuf,
}

/// Prepared wiki edit waiting for `App::edit_work()` (works in TUI and `hdir-gui`).
pub(super) struct WaitingWikiEdit {
    pub(super) ticket: u64,
    pub(super) scope: WikiScopeKey,
    pub(super) target_id: WikiTargetId,
    pub(super) session: Option<Arc<RemoteSession>>,
    pub(super) wiki_dir: PathBuf,
    pub(super) folder: PathBuf,
    pub(super) rel_file: PathBuf,
    pub(super) scope_label: String,
    /// Set when editing an inherited parent folder's page.
    pub(super) inherited_from: Option<PathBuf>,
    /// Context where the edit was requested (`clear_for` guard).
    pub(super) asked_panel: usize,
    pub(super) asked_cwd: PathBuf,
    pub(super) asked_pinned: Option<PathBuf>,
    pub(super) stamp: WikiStamp,
    pub(super) draft_dir: PathBuf,
    pub(super) draft_file: PathBuf,
    /// Holds `draft_dir` until what the editor left there is read.
    pub(super) held: Held,
    pub(super) initial_hash: [u8; 32],
    pub(super) argv: Vec<OsString>,
}

pub(super) struct PreparedWikiEdit {
    scope: WikiScopeKey,
    target_id: WikiTargetId,
    session: Option<Arc<RemoteSession>>,
    wiki_dir: PathBuf,
    folder: PathBuf,
    rel_file: PathBuf,
    scope_label: String,
    inherited_from: Option<PathBuf>,
    asked_panel: usize,
    asked_cwd: PathBuf,
    asked_pinned: Option<PathBuf>,
    stamp: WikiStamp,
    draft_dir: PathBuf,
    draft_file: PathBuf,
    held: Held,
    initial_hash: [u8; 32],
}

pub(crate) enum WikiPrepMsg {
    EditReady {
        generation: u64,
        target_id: WikiTargetId,
        result: Result<PreparedWikiEdit, WikiWriteError>,
    },
    DeleteReady {
        generation: u64,
        target_id: WikiTargetId,
        result: Result<WikiDeleteTarget, WikiWriteError>,
    },
}

pub(crate) enum WikiWriteKind {
    Save {
        draft_file: PathBuf,
        draft_open: bool,
        edited: bool,
        editor_status: String,
    },
    Delete,
}

pub(crate) enum WikiWriteDone {
    Unchanged,
    Saved { doc: Arc<WikiDoc> },
    SavedAfterAbandon { doc: Arc<WikiDoc> },
    SaveFailed { err: WikiWriteError, kept: PathBuf },
    Deleted,
    DeleteFailed(WikiWriteError),
}

pub(crate) struct WikiWriteOp {
    pub(super) id: u64,
    pub(super) scope: WikiScopeKey,
    pub(super) target_id: WikiTargetId,
    pub(super) session: Option<Arc<RemoteSession>>,
    pub(super) folder: PathBuf,
    pub(super) rel_file: PathBuf,
    pub(super) scope_label: String,
    pub(super) kind: WikiWriteKind,
    pub(super) state: Arc<AtomicU8>,
    pub(super) rx: Receiver<WikiWriteDone>,
}

struct ActiveWriteScope {
    scope: WikiScopeKey,
    session: Option<Arc<RemoteSession>>,
    wiki_dir: PathBuf,
    label: String,
    is_default_local: bool,
}

struct BodyTarget {
    scope: WikiScopeKey,
    session: Option<Arc<RemoteSession>>,
    wiki_dir: PathBuf,
    label: String,
    entry: WikiEntry,
    inherited_from: Option<PathBuf>,
    pinned: bool,
}

fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize()
}

fn remove_draft(draft_dir: &Path, draft_file: &Path, held: Held) {
    // (what is held cannot be removed)
    drop(held);
    let _ = std::fs::remove_file(draft_file);
    let _ = std::fs::remove_dir(draft_dir);
}

fn draft_slug(folder: &Path) -> String {
    let base = folder
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("index");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(40)
        .collect();
    if cleaned.is_empty() {
        "page".into()
    } else {
        cleaned
    }
}

fn starter_template(folder: &Path) -> Vec<u8> {
    let heading = dialog::clean(&folder.display().to_string());
    format!("# {heading}\n\n").into_bytes()
}

fn make_draft(
    base_dir: Option<&Path>,
    slug: &str,
    content: &[u8],
) -> Result<(PathBuf, PathBuf, Held), WikiWriteError> {
    #[cfg(test)]
    assert!(
        base_dir.is_some(),
        "tests must set app.wiki.draft_base_dir so no test writes into real system temp"
    );
    match base_dir {
        Some(base) => create_wiki_draft_in(base, slug, content),
        None => create_wiki_draft(slug, content),
    }
}

fn checking_page() -> &'static str {
    t("삭제 대상 확인 중…", "Checking page before delete…")
}

fn root_draft_suffix(draft_file: &Path) -> &'static str {
    if is_root_owned_draft(draft_file) {
        t(" (root 소유, 0600)", " (owned by root, 0600)")
    } else {
        ""
    }
}

/// Why nothing is written into the wiki of a server without `sh`
/// (docs/wiki-write.md), and what to do instead.
fn read_only_msg() -> &'static str {
    t(
        "sh가 없는 서버의 위키는 읽기만 합니다: 위키 폴더의 .md를 패널에서 편집(F4)하세요",
        "The wiki of a server without sh is read-only: edit the .md in its folder (F4 in the panel)",
    )
}

impl App {
    /// Whether any background wiki save or delete is currently in flight.
    pub fn has_wiki_writes(&self) -> bool {
        !self.wiki.writes.is_empty()
    }

    pub(super) fn wiki_machine_key(
        &self,
        scope: &WikiScopeKey,
        session: Option<&Arc<RemoteSession>>,
    ) -> WikiMachineKey {
        match scope {
            WikiScopeKey::Local(dir) => WikiMachineKey::Local(dir.clone()),
            WikiScopeKey::Remote {
                server_name,
                wiki_dir,
                ..
            } => {
                let machine = match session {
                    Some(s) => servers::machine(&s.target.host, s.target.port, &self.ssh_hosts),
                    None => servers::machine(server_name, None, &self.ssh_hosts),
                };
                WikiMachineKey::Remote {
                    machine,
                    wiki_dir: wiki_dir.clone(),
                }
            }
        }
    }

    pub(super) fn wiki_target_id(
        &self,
        scope: &WikiScopeKey,
        session: Option<&Arc<RemoteSession>>,
        rel_file: &Path,
    ) -> WikiTargetId {
        WikiTargetId {
            machine: self.wiki_machine_key(scope, session),
            rel_file: rel_file.to_path_buf(),
        }
    }

    /// Whether a specific `(machine, wiki_dir, rel_file)` already has an
    /// in-flight prepare, queued/active edit, save, or delete (works across
    /// reconnects and server aliases via `servers::machine`).
    pub(super) fn wiki_target_busy(
        &self,
        scope: &WikiScopeKey,
        session: Option<&Arc<RemoteSession>>,
        rel_file: &Path,
    ) -> bool {
        let id = self.wiki_target_id(scope, session, rel_file);
        self.wiki.preparing.contains_key(&id)
            || self.wiki.active_edit.as_ref() == Some(&id)
            || self
                .waiting_wiki_edit
                .as_ref()
                .is_some_and(|w| w.target_id == id)
            || self.wiki.writes.iter().any(|op| op.target_id == id)
    }

    /// Whether any in-flight wiki save/delete targets one of `paths` on `session`'s
    /// server (for `App::saving_in`, blocking F4/delete/rename on that `.md` file).
    pub(super) fn wiki_saving_in(
        &self,
        session: &RemoteSession,
        paths: &[PathBuf],
    ) -> Option<String> {
        let there = servers::machine(&session.target.host, session.target.port, &self.ssh_hosts);
        let op = self.wiki.writes.iter().find(|op| {
            let WikiMachineKey::Remote { machine, wiki_dir } = &op.target_id.machine else {
                return false;
            };
            let full = wiki_dir.join(&op.rel_file);
            *machine == there
                && paths
                    .iter()
                    .any(|p| full.starts_with(p) || p.starts_with(&full))
        })?;
        let name = crate::search_view::clean(&op.rel_file.display().to_string());
        Some(crate::tr!(
            "위키 저장하는 중: {name}. 끝난 뒤에 다시 하세요",
            "Saving wiki page: {name}. Try again after that"
        ))
    }

    /// Whether the wiki window and context still match where `w` was asked for
    /// (so a slow worker never steals keys after closing or moving away).
    fn wiki_context_still_matches(&self, w: &WaitingWikiEdit) -> bool {
        let Some(pane) = self.wiki_win.as_ref() else {
            return false;
        };
        if let Some(pin_rel) = &w.asked_pinned {
            pane.pinned.as_ref().is_some_and(|p| p.rel_file == *pin_rel)
        } else {
            self.active == w.asked_panel && self.panels[self.active].cwd == w.asked_cwd
        }
    }

    /// Ready to hand a prepared wiki edit to `App::edit_work()`.
    pub(super) fn wiki_edit_is_ready(&self) -> bool {
        self.pending_edit.is_none()
            && self.terminal_free()
            && self.windows_in_the_way() == 0
            && self
                .waiting_wiki_edit
                .as_ref()
                .is_some_and(|w| self.wiki_context_still_matches(w))
    }

    fn set_wiki_notice(&mut self, msg: String) {
        if let Some(pane) = self.wiki_win.as_mut() {
            pane.note = Some(msg.clone());
        }
        self.status = Some(msg);
    }

    /// A page was saved or deleted: without a settled list (or with a scan
    /// under way that may have missed it) the scope is scanned again.
    fn wiki_list_changed(&mut self, scope: &WikiScopeKey) {
        let settled = matches!(
            self.wiki.scopes.get(scope),
            Some(ScopeState::Ready {
                refreshing: None,
                ..
            })
        );
        if !settled {
            self.wiki.rescan.insert(scope.clone());
        }
    }

    /// Resolve the active panel's scope for creating a new page for `panel.cwd`.
    fn active_write_scope(&self) -> Result<ActiveWriteScope, String> {
        if !self.settings.wiki {
            return Err(t(
                "config.toml에서 wiki = false로 설정되어 있습니다.",
                "wiki = false is set in config.toml.",
            )
            .into());
        }
        if self
            .trash_views
            .get(self.active)
            .is_some_and(Option::is_some)
        {
            return Err(t(
                "이 화면에는 연결된 폴더가 없습니다.",
                "There is no folder in this view.",
            )
            .into());
        }
        let panel = &self.panels[self.active];
        match &panel.location {
            Location::List(_) => {
                return Err(t(
                    "이 화면에는 연결된 폴더가 없습니다.",
                    "There is no folder in this view.",
                )
                .into());
            }
            Location::Archive(_) => {
                return Err(t(
                    "압축 파일 안에서는 위키를 편집할 수 없습니다.",
                    "Wiki cannot be edited inside archives.",
                )
                .into());
            }
            Location::Remote(sess) if sess.is_sftp() => {
                return Err(read_only_msg().into());
            }
            Location::Remote(sess) if !sess.is_alive() => {
                return Err(t("서버 연결이 끊어졌습니다.", "Server is disconnected.").into());
            }
            _ => {}
        }
        let Some((scope, session)) = self.panel_wiki_scope(self.active) else {
            return Err(t(
                "config.toml의 wiki_dir 설정이 비어 있거나 잘못되었습니다.",
                "wiki_dir in config.toml is disabled or invalid.",
            )
            .into());
        };
        let wiki_dir = match &scope {
            WikiScopeKey::Local(d) | WikiScopeKey::Remote { wiki_dir: d, .. } => d.clone(),
        };
        let is_default_local = matches!(
            (&scope, &self.settings.wiki_dir),
            (WikiScopeKey::Local(_), crate::config::LocalWikiDir::Default)
        );
        let label = self.active_scope_label();
        Ok(ActiveWriteScope {
            scope,
            session,
            wiki_dir,
            label,
            is_default_local,
        })
    }

    /// Resolve the current page target in Body (pinned page or active folder's
    /// exact/inherited page). Returns `Err` if the index is not `Ready` yet so
    /// `e` never starts a duplicate new page while still scanning.
    fn current_body_target(&self) -> Result<Option<BodyTarget>, String> {
        if !self.settings.wiki {
            return Err(t(
                "config.toml에서 wiki = false로 설정되어 있습니다.",
                "wiki = false is set in config.toml.",
            )
            .into());
        }
        // Pinned page takes precedence over active panel (even if the panel
        // currently shows an archive or search list).
        if let (Some(pin), Some(pin_info)) = (
            self.wiki_win.as_ref().and_then(|p| p.pinned.clone()),
            self.wiki.pinned_scope.clone(),
        ) {
            let (scope, session) = match &pin_info.scope {
                WikiScopeKey::Local(_) => (pin_info.scope.clone(), None),
                WikiScopeKey::Remote { .. } => match self.resolve_pinned_remote(&pin_info) {
                    PinRemoteState::Live(_, sess) if sess.is_sftp() => {
                        return Err(read_only_msg().into());
                    }
                    PinRemoteState::Live(resolved, sess) => (resolved, Some(sess)),
                    gone => return Err(gone.why_not().unwrap_or_default().into()),
                },
            };
            let wiki_dir = match &scope {
                WikiScopeKey::Local(d) | WikiScopeKey::Remote { wiki_dir: d, .. } => d.clone(),
            };
            return Ok(Some(BodyTarget {
                scope,
                session,
                wiki_dir,
                label: pin_info.label,
                entry: pin,
                inherited_from: None,
                pinned: true,
            }));
        }
        let ActiveWriteScope {
            scope,
            session,
            wiki_dir,
            label,
            ..
        } = self.active_write_scope()?;
        let cwd = self.panels[self.active].cwd.clone();
        let index = match self.wiki.scopes.get(&scope) {
            Some(ScopeState::Ready { index, .. }) => index,
            Some(ScopeState::Denied { reason, .. }) => return Err(reason.clone()),
            Some(ScopeState::Scanning { .. }) | None => {
                return Err(t(
                    "목차를 불러오는 중입니다. 잠시 뒤 다시 하세요",
                    "Still loading the index. Try again in a moment",
                )
                .into());
            }
        };
        let Some(resolved) = index.resolve(&cwd) else {
            return Ok(None);
        };
        let inherited_from =
            (resolved.kind == MatchKind::Inherited).then(|| resolved.entry.folder.clone());
        Ok(Some(BodyTarget {
            scope,
            session,
            wiki_dir,
            label,
            entry: resolved.entry,
            inherited_from,
            pinned: false,
        }))
    }

    /// `a` / `F7`: create a new wiki page for the active panel's current folder.
    pub(super) fn start_wiki_add(&mut self) {
        if self.pasted_key_refused() {
            return;
        }
        if !self.wiki.preparing.is_empty() || self.waiting_wiki_edit.is_some() {
            self.set_wiki_notice(
                t(
                    "이미 위키 편집을 준비하는 중입니다",
                    "Another wiki edit is already being prepared",
                )
                .into(),
            );
            return;
        }
        let ActiveWriteScope {
            scope,
            session,
            wiki_dir,
            label: scope_label,
            is_default_local,
        } = match self.active_write_scope() {
            Ok(v) => v,
            Err(why) => {
                self.set_wiki_notice(why);
                return;
            }
        };
        let folder = self.panels[self.active].cwd.clone();
        let is_windows = session.is_none() && cfg!(windows);
        let Some(rel_file) = folder_to_rel(&folder, is_windows) else {
            self.set_wiki_notice(
                t(
                    "이 폴더 경로에는 위키 문서를 만들 수 없습니다",
                    "Cannot create a wiki page for this folder path",
                )
                .into(),
            );
            return;
        };
        // If the folder already has an exact page in the index, refuse Add.
        if let Some(index) = self.wiki.scopes.get(&scope).and_then(ScopeState::index)
            && index
                .resolve(&folder)
                .is_some_and(|r| r.kind == MatchKind::Exact)
        {
            self.set_wiki_notice(
                t(
                    "이 폴더의 위키 문서가 이미 있습니다 (e로 편집)",
                    "This folder already has a wiki page (press e to edit)",
                )
                .into(),
            );
            return;
        }
        if self.wiki_target_busy(&scope, session.as_ref(), &rel_file) {
            self.set_wiki_notice(
                t(
                    "이미 이 문서를 처리하는 중입니다",
                    "Already saving or deleting this page",
                )
                .into(),
            );
            return;
        }

        let target_id = self.wiki_target_id(&scope, session.as_ref(), &rel_file);
        let cancel = Arc::new(AtomicBool::new(false));
        self.wiki
            .preparing
            .insert(target_id.clone(), Arc::clone(&cancel));
        let tx = self.wiki.prep_tx.clone();
        let generation = self.wiki.generation;
        let asked_panel = self.active;
        let asked_cwd = folder.clone();
        #[cfg(test)]
        let draft_base = self.wiki.draft_base_dir.clone();
        #[cfg(not(test))]
        let draft_base: Option<PathBuf> = None;

        self.set_wiki_notice(t("새 위키 초안 준비 중…", "Preparing new wiki draft…").into());

        std::thread::spawn(move || {
            let tid = target_id.clone();
            let result = (|| -> Result<PreparedWikiEdit, WikiWriteError> {
                if session.is_none() {
                    if is_default_local {
                        ensure_default_local_wiki_dir(&wiki_dir)?;
                    } else if !wiki_dir.is_dir() {
                        return Err(WikiWriteError::MissingWikiDir(crate::tr!(
                            "위키 폴더가 없습니다: {}",
                            "Wiki folder does not exist: {}",
                            wiki_dir.display()
                        )));
                    }
                    let full = wiki_dir.join(&rel_file);
                    if std::fs::symlink_metadata(&full).is_ok() {
                        return Err(WikiWriteError::Conflict(
                            t(
                                "이 폴더의 위키 문서가 이미 있습니다.",
                                "A wiki page for this folder already exists.",
                            )
                            .into(),
                        ));
                    }
                } else if let Some(sess) = &session {
                    // Verify server wiki_dir exists AND the target page does not already exist.
                    let hint = admin_mkdir_hint(&wiki_dir);
                    let q_dir = String::from_utf8_lossy(&crate::wiki_io::sh_quote_path(&wiki_dir))
                        .into_owned();
                    let rel_str = rel_file.to_string_lossy().replace('\\', "/");
                    let q_rel = String::from_utf8_lossy(&crate::wiki_io::sh_quote_path(Path::new(
                        &rel_str,
                    )))
                    .into_owned();
                    let probe = format!(
                        "d={q_dir}; r={q_rel}; [ -d \"$d\" ] || exit 1; if [ -e \"$d/$r\" ] || [ -L \"$d/$r\" ]; then exit 2; fi; exit 0"
                    );
                    match sess.exec_cancellable_within_quiet(
                        probe.as_bytes(),
                        crate::wiki_io::WIKI_REMOTE_TIMEOUT,
                        &cancel,
                    ) {
                        Ok(out) if out.code == Some(0) => {}
                        Ok(out) if out.code == Some(2) => {
                            return Err(WikiWriteError::Conflict(
                                t(
                                    "이 폴더의 위키 문서가 이미 있습니다.",
                                    "A wiki page for this folder already exists.",
                                )
                                .into(),
                            ));
                        }
                        Ok(_) => {
                            return Err(WikiWriteError::MissingWikiDir(crate::tr!(
                                "서버에 위키 폴더가 없습니다. 관리자 명령: {hint}",
                                "Server wiki folder does not exist. Admin command: {hint}"
                            )));
                        }
                        Err(e) => return Err(WikiWriteError::Other(dialog::clean(&e.message()))),
                    }
                }
                let template = starter_template(&folder);
                let initial_hash = sha256_bytes(&template);
                let slug = draft_slug(&folder);
                let (draft_dir, draft_file, held) =
                    make_draft(draft_base.as_deref(), &slug, &template)?;
                Ok(PreparedWikiEdit {
                    scope,
                    target_id: tid,
                    session,
                    wiki_dir,
                    folder,
                    rel_file,
                    scope_label,
                    inherited_from: None,
                    asked_panel,
                    asked_cwd,
                    asked_pinned: None,
                    stamp: WikiStamp::MustNotExist,
                    draft_dir,
                    draft_file,
                    held,
                    initial_hash,
                })
            })();
            let _ = tx.send(WikiPrepMsg::EditReady {
                generation,
                target_id,
                result,
            });
        });
    }

    /// `e` / `F4` in Body: edit currently shown page (if `NoPage`, tell the
    /// user to press `a` to create a new page).
    pub(super) fn start_wiki_edit_current(&mut self) {
        if self.pasted_key_refused() {
            return;
        }
        match self.current_body_target() {
            Ok(Some(t)) => {
                let asked_pinned = t.pinned.then(|| t.entry.rel_file.clone());
                self.spawn_wiki_edit_prepare(
                    t.scope,
                    t.session,
                    t.wiki_dir,
                    t.label,
                    t.entry,
                    t.inherited_from,
                    asked_pinned,
                );
            }
            Ok(None) => self.set_wiki_notice(
                t(
                    "문서가 없습니다 (a로 새로 쓰기)",
                    "No page here (press a to add)",
                )
                .into(),
            ),
            Err(why) => self.set_wiki_notice(why),
        }
    }

    /// `e` / `F4` in TOC: edit the selected TOC entry.
    pub(super) fn start_wiki_edit_entry(&mut self, entry: WikiEntry) {
        if self.pasted_key_refused() {
            return;
        }
        let ActiveWriteScope {
            scope,
            session,
            wiki_dir,
            label: scope_label,
            ..
        } = match self.active_write_scope() {
            Ok(v) => v,
            Err(why) => {
                self.set_wiki_notice(why);
                return;
            }
        };
        self.spawn_wiki_edit_prepare(scope, session, wiki_dir, scope_label, entry, None, None);
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_wiki_edit_prepare(
        &mut self,
        scope: WikiScopeKey,
        session: Option<Arc<RemoteSession>>,
        wiki_dir: PathBuf,
        scope_label: String,
        entry: WikiEntry,
        inherited_from: Option<PathBuf>,
        asked_pinned: Option<PathBuf>,
    ) {
        if !self.wiki.preparing.is_empty() || self.waiting_wiki_edit.is_some() {
            self.set_wiki_notice(
                t(
                    "이미 위키 편집을 준비하는 중입니다",
                    "Another wiki edit is already being prepared",
                )
                .into(),
            );
            return;
        }
        if self.wiki_target_busy(&scope, session.as_ref(), &entry.rel_file) {
            self.set_wiki_notice(
                t(
                    "이미 이 문서를 처리하는 중입니다",
                    "Already saving or deleting this page",
                )
                .into(),
            );
            return;
        }

        let target_id = self.wiki_target_id(&scope, session.as_ref(), &entry.rel_file);
        let cancel = Arc::new(AtomicBool::new(false));
        self.wiki
            .preparing
            .insert(target_id.clone(), Arc::clone(&cancel));
        let tx = self.wiki.prep_tx.clone();
        let generation = self.wiki.generation;
        let asked_panel = self.active;
        let asked_cwd = self.panels[self.active].cwd.clone();
        #[cfg(test)]
        let draft_base = self.wiki.draft_base_dir.clone();
        #[cfg(not(test))]
        let draft_base: Option<PathBuf> = None;

        let notice = match &inherited_from {
            Some(parent) => crate::tr!(
                "상위 폴더({}) 위키 문서 불러오는 중…",
                "Loading parent folder ({}) wiki page…",
                dialog::clean(&parent.display().to_string())
            ),
            None => t("위키 문서 불러오는 중…", "Loading wiki page for edit…").into(),
        };
        self.set_wiki_notice(notice);

        std::thread::spawn(move || {
            let tid = target_id.clone();
            let result = (|| -> Result<PreparedWikiEdit, WikiWriteError> {
                let payload = match &session {
                    Some(sess) => read_remote_for_edit(sess, &wiki_dir, &entry.rel_file, &cancel)?,
                    None => local_wiki_read_for_edit(&wiki_dir, &entry.rel_file)?,
                };
                let initial_hash = sha256_bytes(&payload.bytes);
                let slug = draft_slug(&entry.folder);
                let (draft_dir, draft_file, held) =
                    make_draft(draft_base.as_deref(), &slug, &payload.bytes)?;
                Ok(PreparedWikiEdit {
                    scope,
                    target_id: tid,
                    session,
                    wiki_dir,
                    folder: entry.folder,
                    rel_file: entry.rel_file,
                    scope_label,
                    inherited_from,
                    asked_panel,
                    asked_cwd,
                    asked_pinned,
                    stamp: payload.stamp,
                    draft_dir,
                    draft_file,
                    held,
                    initial_hash,
                })
            })();
            let _ = tx.send(WikiPrepMsg::EditReady {
                generation,
                target_id,
                result,
            });
        });
    }

    /// `d` / `F8` / `Delete` in Body: prepare delete confirmation for the
    /// currently shown page.
    pub(super) fn start_wiki_delete_current(&mut self) {
        if self.pasted_key_refused() {
            return;
        }
        match self.current_body_target() {
            Ok(Some(t)) => {
                self.spawn_wiki_delete_prepare(
                    t.scope,
                    t.session,
                    t.wiki_dir,
                    t.label,
                    t.entry,
                    t.inherited_from,
                );
            }
            Ok(None) => self
                .set_wiki_notice(t("삭제할 위키 문서가 없습니다", "No wiki page to delete").into()),
            Err(why) => self.set_wiki_notice(why),
        }
    }

    /// `d` / `F8` / `Delete` in TOC: prepare delete confirmation for the cursor row.
    pub(super) fn start_wiki_delete_entry(&mut self, entry: WikiEntry) {
        if self.pasted_key_refused() {
            return;
        }
        let ActiveWriteScope {
            scope,
            session,
            wiki_dir,
            label: scope_label,
            ..
        } = match self.active_write_scope() {
            Ok(v) => v,
            Err(why) => {
                self.set_wiki_notice(why);
                return;
            }
        };
        self.spawn_wiki_delete_prepare(scope, session, wiki_dir, scope_label, entry, None);
    }

    fn spawn_wiki_delete_prepare(
        &mut self,
        scope: WikiScopeKey,
        session: Option<Arc<RemoteSession>>,
        wiki_dir: PathBuf,
        scope_label: String,
        entry: WikiEntry,
        inherited_from: Option<PathBuf>,
    ) {
        if self.wiki_target_busy(&scope, session.as_ref(), &entry.rel_file) {
            self.set_wiki_notice(
                t(
                    "이미 이 문서를 처리하는 중입니다",
                    "Already saving or deleting this page",
                )
                .into(),
            );
            return;
        }
        let target_id = self.wiki_target_id(&scope, session.as_ref(), &entry.rel_file);
        let cancel = Arc::new(AtomicBool::new(false));
        self.wiki
            .preparing
            .insert(target_id.clone(), Arc::clone(&cancel));
        let tx = self.wiki.prep_tx.clone();
        let generation = self.wiki.generation;
        let current_folder = self.panels[self.active].cwd.clone();
        self.set_wiki_notice(checking_page().into());

        std::thread::spawn(move || {
            let tid = target_id.clone();
            let result = (|| -> Result<WikiDeleteTarget, WikiWriteError> {
                let payload = match &session {
                    Some(sess) => read_remote_for_edit(sess, &wiki_dir, &entry.rel_file, &cancel)?,
                    None => local_wiki_read_for_edit(&wiki_dir, &entry.rel_file)?,
                };
                let stamp = match payload.stamp {
                    WikiStamp::Existing(s) => s,
                    WikiStamp::MustNotExist => {
                        return Err(WikiWriteError::MissingPage(
                            t("삭제할 위키 문서가 없습니다.", "Wiki page does not exist.").into(),
                        ));
                    }
                };
                Ok(WikiDeleteTarget {
                    scope,
                    target_id: tid,
                    session,
                    wiki_dir,
                    folder: entry.folder,
                    rel_file: entry.rel_file,
                    scope_label,
                    stamp,
                    inherited_from,
                    current_folder,
                })
            })();
            let _ = tx.send(WikiPrepMsg::DeleteReady {
                generation,
                target_id,
                result,
            });
        });
    }

    /// Open the red `Dialog::danger_choice` (Cancel default, settle time) for
    /// a prepared delete target.
    fn open_wiki_delete_dialog(&mut self, target: WikiDeleteTarget) {
        // (it is looked up now; what another job said since stays)
        let over = |said: &Option<String>| said.as_deref() == Some(checking_page());
        if let Some(pane) = self.wiki_win.as_mut()
            && over(&pane.note)
        {
            pane.note = None;
        }
        if over(&self.status) {
            self.status = None;
        }
        let is_remote = target.session.is_some();
        let scope_label = dialog::clean(&target.scope_label);
        let folder = dialog::clean(&target.folder.display().to_string());
        let rel = dialog::clean(&target.rel_file.display().to_string());
        let (title, lead, confirm_label) = if is_remote {
            (
                t("위키 문서 영구 삭제", "Delete wiki page for good"),
                t(
                    "서버 위키 문서를 영구 삭제합니다 · 휴지통을 거치지 않아 되돌릴 수 없습니다",
                    "This server wiki page will be deleted for good · skips the trash, cannot be undone",
                ),
                t("영구 삭제", "Delete for good"),
            )
        } else {
            (
                t("위키 문서를 휴지통으로 이동", "Move wiki page to trash"),
                t(
                    "이 위키 문서를 휴지통으로 보냅니다",
                    "This wiki page will be moved to the trash",
                ),
                t("휴지통으로", "Move to trash"),
            )
        };
        let mut msg = vec![lead.to_string()];
        if let Some(parent) = &target.inherited_from {
            let parent_clean = dialog::clean(&parent.display().to_string());
            let cur_clean = dialog::clean(&target.current_folder.display().to_string());
            msg.push(
                t(
                    "상위 폴더의 문서입니다. 그 아래 모든 폴더에서 사라집니다",
                    "This is the page of a parent folder: it goes for every folder below it",
                )
                .to_string(),
            );
            msg.push(crate::tr!(
                "현재 폴더: {cur_clean}",
                "Current folder: {cur_clean}"
            ));
            msg.push(crate::tr!(
                "상위 폴더: {parent_clean}",
                "Parent folder: {parent_clean}"
            ));
        } else {
            msg.push(crate::tr!("폴더: {folder}", "Folder: {folder}"));
        }
        msg.push(crate::tr!("위치: {scope_label}", "In: {scope_label}"));
        msg.push(crate::tr!("파일: {rel}", "File: {rel}"));
        let mut d = Dialog::danger_choice(title, msg, confirm_label, t("취소", "Cancel"))
            .guarded(dialog::SETTLE_MS)
            .reflow();
        d.note_key(self.mono_ms());
        self.dialog = Some((d, PendingAction::WikiDelete(Box::new(target))));
    }

    /// Confirmed in the delete dialog: run the delete on a background worker.
    pub(super) fn run_wiki_delete(&mut self, target: WikiDeleteTarget) {
        if self.wiki_target_busy(&target.scope, target.session.as_ref(), &target.rel_file) {
            self.set_wiki_notice(
                t(
                    "이미 이 문서를 처리하는 중입니다",
                    "Already saving or deleting this page",
                )
                .into(),
            );
            return;
        }
        let id = self.wiki.next_write_id;
        self.wiki.next_write_id = self.wiki.next_write_id.wrapping_add(1);
        let state = Arc::new(AtomicU8::new(SAVE_STATE_RUNNING));
        let (tx, rx) = mpsc::channel();
        let session = target.session.clone();
        let wiki_dir = target.wiki_dir.clone();
        let rel_file = target.rel_file.clone();
        let stamp = target.stamp.clone();
        let store = Arc::clone(&self.trash);
        let cancel = Arc::new(AtomicBool::new(false));

        std::thread::spawn(move || {
            let res = match &session {
                Some(sess) => delete_remote(sess, &wiki_dir, &rel_file, &stamp, &cancel),
                None => {
                    let trash_fn = |p: &Path| {
                        let mut out = store.delete(&[p.to_path_buf()]);
                        match out.pop() {
                            Some((_, Ok(()))) => Ok(()),
                            Some((_, Err(e))) => Err(e),
                            None => {
                                Err(t("휴지통으로 이동 실패", "Failed to move to trash").into())
                            }
                        }
                    };
                    local_wiki_delete(&wiki_dir, &rel_file, &stamp, &trash_fn)
                }
            };
            let done = match res {
                Ok(()) => WikiWriteDone::Deleted,
                Err(e) => WikiWriteDone::DeleteFailed(e),
            };
            let _ = tx.send(done);
        });

        self.wiki.writes.push(WikiWriteOp {
            id,
            scope: target.scope,
            target_id: target.target_id,
            session: target.session,
            folder: target.folder,
            rel_file: target.rel_file,
            scope_label: target.scope_label,
            kind: WikiWriteKind::Delete,
            state,
            rx,
        });
        self.set_wiki_notice(t("위키 문서 삭제 중…", "Deleting wiki page…").into());
    }

    /// Build a `Work` item for `App::edit_work()` (runs in terminal or `hdir-gui` box).
    pub(super) fn wiki_edit_work(&mut self) -> Option<Work> {
        let w = self.waiting_wiki_edit.take()?;
        let folder_clean = dialog::clean(&w.folder.display().to_string());
        let title = match &w.inherited_from {
            Some(parent) => {
                let p = dialog::clean(&parent.display().to_string());
                crate::tr!(
                    "위키 편집 (상위 폴더 {p}): {folder_clean}",
                    "Wiki edit (parent folder {p}): {folder_clean}"
                )
            }
            None => crate::tr!("위키 편집: {folder_clean}", "Wiki edit: {folder_clean}"),
        };
        self.wiki.active_edit = Some(w.target_id.clone());
        self.wiki.active_edit_draft = Some(ActiveWikiDraft {
            folder: w.folder.clone(),
            rel_file: w.rel_file.clone(),
            scope_label: w.scope_label.clone(),
            draft_file: w.draft_file.clone(),
        });
        let work = Work::new(
            w,
            |w, hands| {
                hands.discard();
                (hands.editor)(&w.argv)
            },
            |app, w, came, left| {
                app.wiki_edited(w, left.map(|()| or_not_run(came)));
            },
        );
        Some(work.titled(title))
    }

    /// Called after the editor finishes on a wiki draft.
    fn wiki_edited(&mut self, w: WaitingWikiEdit, outcome: std::io::Result<EditResult>) {
        self.wiki.active_edit = None;
        self.wiki.active_edit_draft = None;
        let folder_clean = dialog::clean(&w.folder.display().to_string());
        if let Ok(Err(e)) = &outcome
            && crate::editor::did_not_start(e)
        {
            // Draft is KEPT and its path is reported!
            let draft_str = w.draft_file.display().to_string();
            let root_note = root_draft_suffix(&w.draft_file);
            let msg = crate::tr!(
                "편집기 실행 실패: {e} · 초안: {draft_str}{root_note}",
                "Editor not started: {e} · draft: {draft_str}{root_note}"
            );
            self.record_kept_wiki_draft(
                t("편집기 실행 실패", "Editor not started"),
                &w.scope_label,
                &w.folder,
                &w.rel_file,
                e,
                &w.draft_file,
            );
            self.set_wiki_notice(crate::temp_copy::with_note(msg, w.held.is_open()));
            return;
        }
        let edited = outcome.as_ref().is_ok_and(Result::is_ok);
        let editor_status = match outcome {
            Ok(Ok(())) => crate::tr!(
                "위키 편집 완료: {folder_clean}",
                "Wiki edit done: {folder_clean}"
            ),
            Ok(Err(msg)) => msg,
            Err(e) => crate::tr!("터미널 복귀 실패: {e}", "Terminal restore failed: {e}"),
        };
        self.start_wiki_save(w, edited, editor_status);
    }

    fn start_wiki_save(&mut self, w: WaitingWikiEdit, edited: bool, editor_status: String) {
        let id = self.wiki.next_write_id;
        self.wiki.next_write_id = self.wiki.next_write_id.wrapping_add(1);
        let state = Arc::new(AtomicU8::new(SAVE_STATE_RUNNING));
        let st = Arc::clone(&state);
        let (tx, rx) = mpsc::channel();

        let session = w.session.clone();
        let wiki_dir = w.wiki_dir.clone();
        let rel_file = w.rel_file.clone();
        let stamp = w.stamp;
        let draft_dir = w.draft_dir.clone();
        let draft_file = w.draft_file.clone();
        let initial_hash = w.initial_hash;
        let held = w.held;
        let draft_open = held.is_open();
        let is_default_local = matches!(
            (&w.scope, &self.settings.wiki_dir),
            (WikiScopeKey::Local(_), crate::config::LocalWikiDir::Default)
        );
        let cancel = Arc::new(AtomicBool::new(false));

        std::thread::spawn(move || {
            let bytes = match std::fs::read(&draft_file) {
                Ok(b) => b,
                Err(e) => {
                    drop(held);
                    let _ = tx.send(WikiWriteDone::SaveFailed {
                        err: WikiWriteError::Other(crate::tr!(
                            "초안 파일을 읽을 수 없음: {e}",
                            "Cannot read draft file: {e}"
                        )),
                        kept: draft_file,
                    });
                    return;
                }
            };
            let new_hash = sha256_bytes(&bytes);
            let empty_new = matches!(stamp, WikiStamp::MustNotExist)
                && bytes.iter().all(|b| b.is_ascii_whitespace());
            if new_hash == initial_hash || empty_new {
                if st
                    .compare_exchange(
                        SAVE_STATE_RUNNING,
                        SAVE_STATE_SAVED,
                        Ordering::SeqCst,
                        Ordering::SeqCst,
                    )
                    .is_ok()
                {
                    remove_draft(&draft_dir, &draft_file, held);
                }
                let _ = tx.send(WikiWriteDone::Unchanged);
                return;
            }
            if let Err(err) = validate_wiki_write_bytes(&bytes) {
                drop(held);
                let _ = tx.send(WikiWriteDone::SaveFailed {
                    err,
                    kept: draft_file,
                });
                return;
            }
            let write_res = match &session {
                Some(sess) => write_remote(sess, &wiki_dir, &rel_file, &bytes, &stamp, &cancel),
                None => local_wiki_write(&wiki_dir, &rel_file, &bytes, &stamp, is_default_local),
            };
            match write_res {
                Ok(()) => {
                    // Parse sanitized WikiDoc off the UI thread (Review point 6).
                    let text = String::from_utf8_lossy(&bytes);
                    let doc = Arc::new(WikiDoc::parse(&text, false));
                    // Single atomic decision: worker deletes draft OR quit keeps & names it.
                    if st
                        .compare_exchange(
                            SAVE_STATE_RUNNING,
                            SAVE_STATE_SAVED,
                            Ordering::SeqCst,
                            Ordering::SeqCst,
                        )
                        .is_ok()
                    {
                        remove_draft(&draft_dir, &draft_file, held);
                        let _ = tx.send(WikiWriteDone::Saved { doc });
                    } else {
                        let _ = tx.send(WikiWriteDone::SavedAfterAbandon { doc });
                    }
                }
                Err(err) => {
                    // (who is told of the draft may do with it what they like)
                    drop(held);
                    let _ = tx.send(WikiWriteDone::SaveFailed {
                        err,
                        kept: draft_file,
                    });
                }
            }
        });

        self.wiki.writes.push(WikiWriteOp {
            id,
            scope: w.scope,
            target_id: w.target_id,
            session: w.session,
            folder: w.folder,
            rel_file: w.rel_file,
            scope_label: w.scope_label,
            kind: WikiWriteKind::Save {
                draft_file: w.draft_file,
                draft_open,
                edited,
                editor_status,
            },
            state,
            rx,
        });
        self.set_wiki_notice(t("위키 저장 중…", "Saving wiki page…").into());
    }

    fn record_kept_wiki_draft(
        &mut self,
        title: &str,
        scope_label: &str,
        folder: &Path,
        rel_file: &Path,
        err: &str,
        kept: &Path,
    ) {
        let folder_clean = crate::search_view::clean(&folder.display().to_string());
        let err_clean = crate::search_view::clean(err);
        let kept_clean = crate::search_view::clean(&kept.display().to_string());
        let scope_clean = crate::search_view::clean(scope_label);
        let rel_clean = crate::search_view::clean(&rel_file.display().to_string());
        let root_note = root_draft_suffix(kept);
        self.failed_copies.push(crate::tr!(
            "위키 저장 실패: {folder_clean}: {err_clean}\n  편집한 초안: {kept_clean}{root_note}\n  위키 대상: {scope_clean}:{rel_clean}",
            "Wiki save failed: {folder_clean}: {err_clean}\n  Draft copy: {kept_clean}{root_note}\n  Wiki target: {scope_clean}:{rel_clean}"
        ));
        let details = vec![
            err.to_string(),
            crate::tr!(
                "편집한 초안: {}{root_note}",
                "Draft copy: {}{root_note}",
                kept.display()
            ),
            crate::tr!(
                "위키 대상: {scope_label}:{}",
                "Wiki target: {scope_label}:{}",
                rel_file.display()
            ),
        ];
        let mut failure = Failure::new(title, folder_clean.clone(), details);
        failure.items = vec![folder_clean];
        failure.said_at_exit = true;
        self.tell_failure(failure);
    }

    /// Drain edit/delete preparation messages and finished wiki save/delete ops.
    pub(super) fn tick_wiki_writes(&mut self) -> bool {
        let mut changed = false;

        // If a waiting edit's context disappeared (wiki closed or panel moved),
        // cancel it and clean up its untouched draft so it never steals keys.
        if let Some(w) = &self.waiting_wiki_edit
            && !self.wiki_context_still_matches(w)
            && let Some(w) = self.waiting_wiki_edit.take()
        {
            remove_draft(&w.draft_dir, &w.draft_file, w.held);
            self.status = Some(
                t(
                    "위키 편집 취소: 창이 닫히거나 폴더가 바뀜",
                    "Wiki edit cancelled: window closed or folder changed",
                )
                .into(),
            );
            changed = true;
        }

        // 1. Drain preparation messages (edit & delete).
        while let Ok(msg) = self.wiki.prep_rx.try_recv() {
            changed = true;
            match msg {
                WikiPrepMsg::EditReady {
                    generation,
                    target_id,
                    result,
                } => {
                    self.wiki.preparing.remove(&target_id);
                    if generation != self.wiki.generation {
                        if let Ok(prep) = result {
                            remove_draft(&prep.draft_dir, &prep.draft_file, prep.held);
                        }
                        continue;
                    }
                    match result {
                        Ok(prep) => {
                            let (visual, editor) = &self.editor_vars;
                            match editor::editor_argv(
                                visual.as_deref(),
                                editor.as_deref(),
                                &prep.draft_file,
                            ) {
                                Ok(argv) => {
                                    let ticket = self.next_id();
                                    let waiting = WaitingWikiEdit {
                                        ticket,
                                        scope: prep.scope,
                                        target_id: prep.target_id,
                                        session: prep.session,
                                        wiki_dir: prep.wiki_dir,
                                        folder: prep.folder,
                                        rel_file: prep.rel_file,
                                        scope_label: prep.scope_label,
                                        inherited_from: prep.inherited_from,
                                        asked_panel: prep.asked_panel,
                                        asked_cwd: prep.asked_cwd,
                                        asked_pinned: prep.asked_pinned,
                                        stamp: prep.stamp,
                                        draft_dir: prep.draft_dir,
                                        draft_file: prep.draft_file,
                                        held: prep.held,
                                        initial_hash: prep.initial_hash,
                                        argv,
                                    };
                                    if !self.wiki_context_still_matches(&waiting) {
                                        remove_draft(
                                            &waiting.draft_dir,
                                            &waiting.draft_file,
                                            waiting.held,
                                        );
                                        self.status = Some(
                                            t(
                                                "위키 편집 취소: 창이 닫히거나 폴더가 바뀜",
                                                "Wiki edit cancelled: window closed or folder changed",
                                            )
                                            .into(),
                                        );
                                    } else {
                                        self.waiting_wiki_edit = Some(waiting);
                                    }
                                }
                                Err(e) => {
                                    let draft_str = prep.draft_file.display().to_string();
                                    let root_note = root_draft_suffix(&prep.draft_file);
                                    self.record_kept_wiki_draft(
                                        t("편집기 설정 오류", "Editor configuration error"),
                                        &prep.scope_label,
                                        &prep.folder,
                                        &prep.rel_file,
                                        &e,
                                        &prep.draft_file,
                                    );
                                    let msg = crate::tr!(
                                        "{e} · 초안: {draft_str}{root_note}",
                                        "{e} · draft: {draft_str}{root_note}"
                                    );
                                    let open = prep.held.is_open();
                                    self.set_wiki_notice(crate::temp_copy::with_note(msg, open));
                                }
                            }
                        }
                        Err(err) => {
                            self.set_wiki_notice(err.message().to_string());
                        }
                    }
                }
                WikiPrepMsg::DeleteReady {
                    generation,
                    target_id,
                    result,
                } => {
                    self.wiki.preparing.remove(&target_id);
                    if generation != self.wiki.generation {
                        continue;
                    }
                    match result {
                        Ok(target) => {
                            if self.dialog.is_none() {
                                self.open_wiki_delete_dialog(target);
                            } else {
                                self.set_wiki_notice(
                                    t(
                                        "다른 창이 열려 있어 삭제 확인을 취소했습니다",
                                        "Delete confirmation cancelled because another dialog is open",
                                    )
                                    .into(),
                                );
                            }
                        }
                        Err(err) => {
                            self.set_wiki_notice(err.message().to_string());
                        }
                    }
                }
            }
        }

        // 2. Drain finished save/delete workers.
        let mut done = Vec::new();
        let mut pending = Vec::new();
        for op in std::mem::take(&mut self.wiki.writes) {
            match op.rx.try_recv() {
                Ok(d) => done.push((op, d)),
                Err(TryRecvError::Empty) => pending.push(op),
                Err(TryRecvError::Disconnected) => {
                    let d = match &op.kind {
                        WikiWriteKind::Save { draft_file, .. } => WikiWriteDone::SaveFailed {
                            err: WikiWriteError::Other(
                                t("위키 저장 작업이 중단됨", "Wiki save aborted").into(),
                            ),
                            kept: draft_file.clone(),
                        },
                        WikiWriteKind::Delete => {
                            WikiWriteDone::DeleteFailed(WikiWriteError::Other(
                                t("위키 삭제 작업이 중단됨", "Wiki delete aborted").into(),
                            ))
                        }
                    };
                    done.push((op, d));
                }
            }
        }
        self.wiki.writes = pending;
        if !done.is_empty() {
            changed = true;
        }

        let now = (self.mono)();
        for (op, res) in done {
            self.apply_wiki_write_done(op, res, now);
        }

        changed
    }

    fn apply_wiki_write_done(&mut self, op: WikiWriteOp, res: WikiWriteDone, now: Instant) {
        let folder_clean = dialog::clean(&op.folder.display().to_string());
        let open = matches!(
            op.kind,
            WikiWriteKind::Save {
                draft_open: true,
                ..
            }
        );
        let noted = |said| crate::temp_copy::with_note(said, open);
        match res {
            WikiWriteDone::Unchanged => {
                let msg = match op.kind {
                    WikiWriteKind::Save { edited: true, .. } => crate::tr!(
                        "위키 편집 완료: {folder_clean} (변경 없음)",
                        "Wiki edited: {folder_clean} (unchanged)"
                    ),
                    WikiWriteKind::Save { editor_status, .. } => editor_status,
                    WikiWriteKind::Delete => String::new(),
                };
                self.set_wiki_notice(noted(msg));
            }
            WikiWriteDone::Saved { doc } | WikiWriteDone::SavedAfterAbandon { doc } => {
                self.wiki_list_changed(&op.scope);
                self.wiki
                    .store_doc(op.scope.clone(), op.rel_file.clone(), doc, now);
                self.wiki
                    .failed
                    .remove(&(op.scope.clone(), op.rel_file.clone()));
                // Only upsert into an already-Ready index; never fabricate a 1-page
                // Ready index while Scanning/Denied/absent (Review point 2).
                let entry = WikiEntry {
                    folder: op.folder.clone(),
                    rel_file: op.rel_file.clone(),
                };
                let next_rev = self.wiki.next_toc_rev;
                self.wiki.next_toc_rev = self.wiki.next_toc_rev.wrapping_add(1);
                if let Some(ScopeState::Ready { index, rev, .. }) =
                    self.wiki.scopes.get_mut(&op.scope)
                {
                    index.upsert(entry);
                    *rev = next_rev;
                }
                self.set_wiki_notice(noted(crate::tr!(
                    "위키 저장됨: {folder_clean}",
                    "Wiki saved: {folder_clean}"
                )));
            }
            WikiWriteDone::SaveFailed { err, kept } => {
                let is_conflict = matches!(err, WikiWriteError::Conflict(_));
                let err_msg = err.message().to_string();
                self.record_kept_wiki_draft(
                    t("위키 저장 실패", "Wiki save failed"),
                    &op.scope_label,
                    &op.folder,
                    &op.rel_file,
                    &err_msg,
                    &kept,
                );
                let kept_str = kept.display().to_string();
                let root_note = root_draft_suffix(&kept);
                self.set_wiki_notice(noted(crate::tr!(
                    "위키 저장 실패: {err_msg} · 초안: {kept_str}{root_note}",
                    "Wiki save failed: {err_msg} · draft: {kept_str}{root_note}"
                )));
                if is_conflict {
                    self.wiki.remove_doc(&op.scope, &op.rel_file);
                    self.wiki
                        .failed
                        .remove(&(op.scope.clone(), op.rel_file.clone()));
                    self.start_wiki_read(op.scope, op.session, op.rel_file);
                }
            }
            WikiWriteDone::Deleted => {
                self.wiki_list_changed(&op.scope);
                self.wiki.remove_doc(&op.scope, &op.rel_file);
                self.wiki
                    .failed
                    .remove(&(op.scope.clone(), op.rel_file.clone()));
                let next_rev = self.wiki.next_toc_rev;
                self.wiki.next_toc_rev = self.wiki.next_toc_rev.wrapping_add(1);
                if let Some(ScopeState::Ready { index, rev, .. }) =
                    self.wiki.scopes.get_mut(&op.scope)
                {
                    index.remove_rel(&op.rel_file);
                    *rev = next_rev;
                }
                // Unpin ONLY when both rel_file AND scope match (Review point 9).
                let pin_same_scope = self.wiki.pinned_scope.as_ref().is_some_and(|ps| {
                    let pin_sess = self.session_for_wiki_scope(&ps.scope);
                    self.wiki_machine_key(&ps.scope, pin_sess.as_ref()) == op.target_id.machine
                });
                if pin_same_scope
                    && self
                        .wiki_win
                        .as_ref()
                        .and_then(|p| p.pinned.as_ref())
                        .is_some_and(|p| p.rel_file == op.rel_file)
                {
                    if let Some(pane) = self.wiki_win.as_mut() {
                        pane.unpin();
                    }
                    self.wiki.pinned_scope = None;
                }
                self.set_wiki_notice(crate::tr!(
                    "위키 문서 삭제됨: {folder_clean}",
                    "Wiki page deleted: {folder_clean}"
                ));
            }
            WikiWriteDone::DeleteFailed(err) => {
                let is_conflict = matches!(err, WikiWriteError::Conflict(_));
                let err_msg = err.message().to_string();
                let failure = Failure::new(
                    t("위키 삭제 실패", "Wiki delete failed"),
                    folder_clean.clone(),
                    vec![err_msg.clone()],
                );
                self.tell_failure(failure);
                self.set_wiki_notice(crate::tr!(
                    "위키 삭제 실패: {err_msg}",
                    "Wiki delete failed: {err_msg}"
                ));
                if is_conflict {
                    self.wiki.remove_doc(&op.scope, &op.rel_file);
                    self.wiki
                        .failed
                        .remove(&(op.scope.clone(), op.rel_file.clone()));
                    self.start_wiki_read(op.scope, op.session, op.rel_file);
                }
            }
        }
    }

    /// Report any still-running wiki saves/deletes, active editor draft, or
    /// waiting edit draft at quit time (called from `finish_uploads`).
    /// Uses `compare_exchange` so a draft is never deleted after quit names it
    /// and a completed save is never misreported as interrupted.
    pub(super) fn finish_wiki_writes_notes(&mut self, notes: &mut Vec<String>) {
        let mut left = Vec::new();
        let now = (self.mono)();

        // 1. In-flight save/delete workers.
        let mut still_running = Vec::new();
        for op in std::mem::take(&mut self.wiki.writes) {
            if let Ok(done) = op.rx.try_recv() {
                self.apply_wiki_write_done(op, done, now);
                continue;
            }
            let folder_clean = crate::search_view::clean(&op.folder.display().to_string());
            let scope_clean = crate::search_view::clean(&op.scope_label);
            let rel_clean = crate::search_view::clean(&op.rel_file.display().to_string());
            match &op.kind {
                WikiWriteKind::Save { draft_file, .. } => {
                    // Single atomic handoff: claim ABANDONED before naming the draft.
                    match op.state.compare_exchange(
                        SAVE_STATE_RUNNING,
                        SAVE_STATE_ABANDONED,
                        Ordering::SeqCst,
                        Ordering::SeqCst,
                    ) {
                        Ok(_) => {
                            let draft_clean =
                                crate::search_view::clean(&draft_file.display().to_string());
                            let root_note = root_draft_suffix(draft_file);
                            let details = vec![
                                crate::tr!(
                                    "편집한 초안: {}{root_note}",
                                    "Draft copy: {}{root_note}",
                                    draft_file.display()
                                ),
                                crate::tr!(
                                    "위키 대상: {}:{}",
                                    "Wiki target: {}:{}",
                                    op.scope_label,
                                    op.rel_file.display()
                                ),
                            ];
                            let mut f = Failure::new(
                                t("위키 저장 미완료", "Wiki save not finished"),
                                folder_clean.clone(),
                                details,
                            );
                            f.items = vec![folder_clean.clone()];
                            f.said_at_exit = true;
                            left.push(f);
                            notes.push(crate::tr!(
                                "위키 저장이 끝나지 않음: {folder_clean}\n  편집한 초안: {draft_clean}{root_note}\n  위키 대상: {scope_clean}:{rel_clean}",
                                "Wiki save not finished: {folder_clean}\n  Draft copy: {draft_clean}{root_note}\n  Wiki target: {scope_clean}:{rel_clean}"
                            ));
                            still_running.push(op);
                        }
                        Err(_) => {
                            // Worker already claimed SAVED (and removed draft): drain its real result!
                            if let Ok(done) = op.rx.recv_timeout(Duration::from_millis(200)) {
                                self.apply_wiki_write_done(op, done, now);
                            }
                        }
                    }
                }
                WikiWriteKind::Delete => {
                    notes.push(crate::tr!(
                        "위키 삭제가 끝나지 않음: {folder_clean} ({scope_clean}:{rel_clean})",
                        "Wiki delete not finished: {folder_clean} ({scope_clean}:{rel_clean})"
                    ));
                    still_running.push(op);
                }
            }
        }
        self.wiki.writes = still_running;

        // 2. Draft currently open in the editor (e.g. SIGHUP / closed terminal).
        if let Some(active) = self.wiki.active_edit_draft.take() {
            let folder_clean = crate::search_view::clean(&active.folder.display().to_string());
            let scope_clean = crate::search_view::clean(&active.scope_label);
            let rel_clean = crate::search_view::clean(&active.rel_file.display().to_string());
            let draft_clean = crate::search_view::clean(&active.draft_file.display().to_string());
            let root_note = root_draft_suffix(&active.draft_file);
            let mut f = Failure::new(
                t("위키 편집 중 종료됨", "Quit while editing wiki"),
                folder_clean.clone(),
                vec![
                    crate::tr!(
                        "편집한 초안: {}{root_note}",
                        "Draft copy: {}{root_note}",
                        active.draft_file.display()
                    ),
                    crate::tr!(
                        "위키 대상: {}:{}",
                        "Wiki target: {}:{}",
                        active.scope_label,
                        active.rel_file.display()
                    ),
                ],
            );
            f.items = vec![folder_clean.clone()];
            f.said_at_exit = true;
            left.push(f);
            notes.push(crate::tr!(
                "위키 편집 중 종료됨: {folder_clean}\n  편집한 초안: {draft_clean}{root_note}\n  위키 대상: {scope_clean}:{rel_clean}",
                "Quit while editing wiki: {folder_clean}\n  Draft copy: {draft_clean}{root_note}\n  Wiki target: {scope_clean}:{rel_clean}"
            ));
        }

        // 3. Prepared draft waiting for the editor to open when hdir quits.
        if let Some(w) = self.waiting_wiki_edit.take() {
            let folder_clean = crate::search_view::clean(&w.folder.display().to_string());
            let scope_clean = crate::search_view::clean(&w.scope_label);
            let rel_clean = crate::search_view::clean(&w.rel_file.display().to_string());
            let draft_clean = crate::search_view::clean(&w.draft_file.display().to_string());
            let root_note = root_draft_suffix(&w.draft_file);
            let mut f = Failure::new(
                t("위키 편집 대기 중 종료됨", "Quit with waiting wiki edit"),
                folder_clean.clone(),
                vec![
                    crate::tr!(
                        "편집한 초안: {}{root_note}",
                        "Draft copy: {}{root_note}",
                        w.draft_file.display()
                    ),
                    crate::tr!(
                        "위키 대상: {}:{}",
                        "Wiki target: {}:{}",
                        w.scope_label,
                        w.rel_file.display()
                    ),
                ],
            );
            f.items = vec![folder_clean.clone()];
            f.said_at_exit = true;
            left.push(f);
            notes.push(crate::tr!(
                "위키 편집 대기 중 종료됨: {folder_clean}\n  편집한 초안: {draft_clean}{root_note}\n  위키 대상: {scope_clean}:{rel_clean}",
                "Quit with waiting wiki edit: {folder_clean}\n  Draft copy: {draft_clean}{root_note}\n  Wiki target: {scope_clean}:{rel_clean}"
            ));
        }

        for f in &left {
            self.record_failure(f);
        }
        // (a save that failed just now: its draft is told as well)
        notes.append(&mut self.failed_copies);
    }

    /// Why a leader command is dimmed in `Context::Wiki`.
    pub(super) fn wiki_why_not(&self, cmd: Cmd) -> Option<String> {
        let pane = self.wiki_win.as_ref()?;
        if let Some(why) = pane.why_not(cmd) {
            return Some(why);
        }
        match cmd {
            Cmd::Key(7) => {
                // Add (`a` / F7)
                if let Err(why) = self.active_write_scope() {
                    return Some(why);
                }
                let cwd = &self.panels[self.active].cwd;
                if let Some((scope, _)) = self.panel_wiki_scope(self.active)
                    && let Some(index) = self.wiki.scopes.get(&scope).and_then(ScopeState::index)
                    && index
                        .resolve(cwd)
                        .is_some_and(|r| r.kind == MatchKind::Exact)
                {
                    return Some(
                        t(
                            "이 폴더의 위키 문서가 이미 있습니다",
                            "This folder already has a wiki page",
                        )
                        .into(),
                    );
                }
                None
            }
            Cmd::Key(4) => {
                // Edit (`e` / F4)
                match pane.tab {
                    WikiTab::Body => match self.current_body_target() {
                        Err(why) => Some(why),
                        Ok(None) => Some(
                            t(
                                "문서가 없습니다 (a로 새로 쓰기)",
                                "No page here (press a to add)",
                            )
                            .into(),
                        ),
                        Ok(Some(_)) => None,
                    },
                    WikiTab::Toc => {
                        if let Err(why) = self.active_write_scope() {
                            return Some(why);
                        }
                        pane.selected_toc_item()
                            .is_none()
                            .then(|| t("편집할 문서가 없습니다", "No page selected to edit").into())
                    }
                }
            }
            Cmd::Key(8) => {
                // Delete (`d` / F8)
                match pane.tab {
                    WikiTab::Body => match self.current_body_target() {
                        Err(why) => Some(why),
                        Ok(None) => {
                            Some(t("삭제할 위키 문서가 없습니다", "No wiki page to delete").into())
                        }
                        Ok(Some(_)) => None,
                    },
                    WikiTab::Toc => {
                        if let Err(why) = self.active_write_scope() {
                            return Some(why);
                        }
                        pane.selected_toc_item().is_none().then(|| {
                            t("삭제할 문서가 없습니다", "No page selected to delete").into()
                        })
                    }
                }
            }
            _ => None,
        }
    }
}
