//! HDIR-498 part 2: wiki add (`a`), edit (`e`), and delete (`d`) orchestration.
//!
//! Invariants:
//! - Every read, draft creation, write, and delete runs on a background worker.
//! - A second save or delete of the same `(WikiScopeKey, rel_file)` while one
//!   is preparing, editing, saving, or deleting is refused.
//! - Drafts are created persistently (`create_wiki_draft` / `create_wiki_draft_in`
//!   with `TempDir::keep()`) BEFORE the editor opens, are deleted ONLY after a
//!   confirmed save (when not abandoned) or confirmed unchanged, and survive
//!   editor errors, conflicts, disconnects, and quitting.
//! - Quitting, updates, and F4 on the same remote wiki file are guarded via
//!   `blockers()`, `cut_short_lines()`, `saving_in()`, and `finish_uploads()`.
//! - Delete always uses `Dialog::danger_choice` with Cancel default and settle
//!   time, captures the exact target in `PendingAction::WikiDelete`, warns
//!   "for good" on servers, and goes through `self.trash` locally.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use super::*;
use crate::checksum::Sha256;
use crate::dialog::{self, Dialog};
use crate::i18n::t;
use crate::leader::Cmd;
use crate::session::RemoteSession;
use crate::vfs::Location;
use crate::wiki::{MatchKind, WikiDoc, WikiEntry, folder_to_rel};
use crate::wiki_io::{
    WikiStamp, WikiWriteError, admin_mkdir_hint, create_wiki_draft, create_wiki_draft_in,
    delete_remote, ensure_default_local_wiki_dir, local_wiki_delete, local_wiki_read_for_edit,
    local_wiki_write, read_remote_for_edit, validate_wiki_write_bytes, write_remote,
};
use crate::wiki_view::WikiTab;

use super::wiki_glue::{PinRemoteState, ScopeState, WikiScopeKey};

/// Exact target captured when the delete confirmation dialog opens so moving
/// the panel or changing selection/pin never deletes a different page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WikiDeleteTarget {
    pub(super) scope: WikiScopeKey,
    pub(super) session: Option<Arc<RemoteSession>>,
    pub(super) wiki_dir: PathBuf,
    pub(super) folder: PathBuf,
    pub(super) rel_file: PathBuf,
    pub(super) scope_label: String,
    pub(super) stamp: Vec<u8>,
}

/// Prepared wiki edit waiting for `App::edit_work()` (works in TUI and `hdir-gui`).
pub(super) struct WaitingWikiEdit {
    pub(super) ticket: u64,
    pub(super) scope: WikiScopeKey,
    pub(super) session: Option<Arc<RemoteSession>>,
    pub(super) wiki_dir: PathBuf,
    pub(super) folder: PathBuf,
    pub(super) rel_file: PathBuf,
    pub(super) scope_label: String,
    /// Set when editing an inherited parent folder's page.
    pub(super) inherited_from: Option<PathBuf>,
    pub(super) stamp: WikiStamp,
    pub(super) draft_dir: PathBuf,
    pub(super) draft_file: PathBuf,
    pub(super) initial_hash: [u8; 32],
    pub(super) argv: Vec<OsString>,
}

pub(super) struct PreparedWikiEdit {
    scope: WikiScopeKey,
    session: Option<Arc<RemoteSession>>,
    wiki_dir: PathBuf,
    folder: PathBuf,
    rel_file: PathBuf,
    scope_label: String,
    inherited_from: Option<PathBuf>,
    stamp: WikiStamp,
    draft_dir: PathBuf,
    draft_file: PathBuf,
    initial_hash: [u8; 32],
}

pub(crate) enum WikiPrepMsg {
    EditReady {
        key: (WikiScopeKey, PathBuf),
        result: Result<PreparedWikiEdit, WikiWriteError>,
    },
    DeleteReady {
        key: (WikiScopeKey, PathBuf),
        result: Result<WikiDeleteTarget, WikiWriteError>,
    },
}

pub(crate) enum WikiWriteKind {
    Save {
        draft_file: PathBuf,
        edited: bool,
        editor_status: String,
    },
    Delete,
}

pub(crate) enum WikiWriteDone {
    Unchanged,
    Saved { bytes: Vec<u8> },
    SaveFailed { err: WikiWriteError, kept: PathBuf },
    SaveAbandoned { kept: PathBuf },
    Deleted,
    DeleteFailed(WikiWriteError),
}

pub(crate) struct WikiWriteOp {
    pub(super) id: u64,
    pub(super) scope: WikiScopeKey,
    pub(super) session: Option<Arc<RemoteSession>>,
    pub(super) wiki_dir: PathBuf,
    pub(super) folder: PathBuf,
    pub(super) rel_file: PathBuf,
    pub(super) scope_label: String,
    pub(super) kind: WikiWriteKind,
    pub(super) abandon: Arc<AtomicBool>,
    pub(super) rx: Receiver<WikiWriteDone>,
}

fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize()
}

fn remove_draft(draft_dir: &Path, draft_file: &Path) {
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
) -> Result<(PathBuf, PathBuf), WikiWriteError> {
    match base_dir {
        Some(base) => create_wiki_draft_in(base, slug, content),
        None => create_wiki_draft(slug, content),
    }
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
}

impl App {
    /// Whether any background wiki save or delete is currently in flight.
    pub fn has_wiki_writes(&self) -> bool {
        !self.wiki.writes.is_empty()
    }

    /// Whether a specific `(scope, rel_file)` already has an in-flight prepare,
    /// queued/active edit, save, or delete.
    pub(super) fn wiki_target_busy(&self, scope: &WikiScopeKey, rel_file: &Path) -> bool {
        let key = (scope.clone(), rel_file.to_path_buf());
        self.wiki.preparing.contains_key(&key)
            || self.wiki.active_edit.as_ref() == Some(&key)
            || self
                .waiting_wiki_edit
                .as_ref()
                .is_some_and(|w| w.scope == *scope && w.rel_file == rel_file)
            || self
                .wiki
                .writes
                .iter()
                .any(|op| op.scope == *scope && op.rel_file == rel_file)
    }

    /// Whether any in-flight wiki save/delete targets one of `paths` on `session`'s
    /// server (for `App::saving_in`, blocking F4/delete/rename on that `.md` file).
    pub(super) fn wiki_saving_in(
        &self,
        session: &RemoteSession,
        paths: &[PathBuf],
    ) -> Option<String> {
        let machine = |host: &str, port| servers::machine(host, port, &self.ssh_hosts);
        let there = machine(&session.target.host, session.target.port);
        let op = self.wiki.writes.iter().find(|op| {
            let Some(s) = &op.session else {
                return false;
            };
            let full = op.wiki_dir.join(&op.rel_file);
            machine(&s.target.host, s.target.port) == there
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

    /// Ready to hand a prepared wiki edit to `App::edit_work()`.
    pub(super) fn wiki_edit_is_ready(&self) -> bool {
        self.pending_edit.is_none()
            && self.terminal_free()
            && self.waiting_wiki_edit.is_some()
            && self.windows_in_the_way() == 0
    }

    fn set_wiki_notice(&mut self, msg: String) {
        if let Some(pane) = self.wiki_win.as_mut() {
            pane.note = Some(msg.clone());
        }
        self.status = Some(msg);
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
                return Err(t(
                    "SFTP 전용 서버에서는 위키를 편집할 수 없습니다.",
                    "Wiki cannot be edited on SFTP-only servers.",
                )
                .into());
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
    /// exact/inherited page).
    fn current_body_target(&self) -> Result<Option<BodyTarget>, String> {
        if !self.settings.wiki {
            return Err(t(
                "config.toml에서 wiki = false로 설정되어 있습니다.",
                "wiki = false is set in config.toml.",
            )
            .into());
        }
        // Pinned page takes precedence over active panel.
        if let (Some(pin), Some(pin_info)) = (
            self.wiki_win.as_ref().and_then(|p| p.pinned.clone()),
            self.wiki.pinned_scope.clone(),
        ) {
            let (scope, session) = match &pin_info.scope {
                WikiScopeKey::Local(_) => (pin_info.scope.clone(), None),
                WikiScopeKey::Remote { .. } => match self.resolve_pinned_remote(&pin_info) {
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
        let Some(index) = self.wiki.scopes.get(&scope).and_then(ScopeState::index) else {
            return Ok(None);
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
        }))
    }

    /// `a` / `F7`: create a new wiki page for the active panel's current folder.
    pub(super) fn start_wiki_add(&mut self) {
        if self.pasted_key_refused() {
            return;
        }
        if self.waiting_wiki_edit.is_some() {
            self.set_wiki_notice(
                t(
                    "이미 열릴 위키 편집기가 기다리고 있습니다",
                    "A wiki editor is already waiting to open",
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
        if self.wiki_target_busy(&scope, &rel_file) {
            self.set_wiki_notice(
                t(
                    "이미 이 문서를 처리하는 중입니다",
                    "Already saving or deleting this page",
                )
                .into(),
            );
            return;
        }

        let key = (scope.clone(), rel_file.clone());
        let cancel = Arc::new(AtomicBool::new(false));
        self.wiki.preparing.insert(key.clone(), Arc::clone(&cancel));
        let tx = self.wiki.prep_tx.clone();
        #[cfg(test)]
        let draft_base = self.wiki.draft_base_dir.clone();
        #[cfg(not(test))]
        let draft_base: Option<PathBuf> = None;

        self.set_wiki_notice(t("새 위키 초안 준비 중…", "Preparing new wiki draft…").into());

        std::thread::spawn(move || {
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
                    // Verify server wiki_dir exists before opening the editor.
                    let hint = admin_mkdir_hint(&wiki_dir);
                    let probe = format!(
                        "d={}; [ -d \"$d\" ]",
                        String::from_utf8_lossy(&crate::wiki_io::sh_quote_path(&wiki_dir))
                    );
                    match sess.exec_cancellable_within_quiet(
                        probe.as_bytes(),
                        crate::wiki_io::WIKI_REMOTE_TIMEOUT,
                        &cancel,
                    ) {
                        Ok(out) if out.code == Some(0) => {}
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
                let (draft_dir, draft_file) = make_draft(draft_base.as_deref(), &slug, &template)?;
                Ok(PreparedWikiEdit {
                    scope,
                    session,
                    wiki_dir,
                    folder,
                    rel_file,
                    scope_label,
                    inherited_from: None,
                    stamp: WikiStamp::MustNotExist,
                    draft_dir,
                    draft_file,
                    initial_hash,
                })
            })();
            let _ = tx.send(WikiPrepMsg::EditReady { key, result });
        });
    }

    /// `e` / `F4` in Body: edit currently shown page (or add if `NoPage`).
    pub(super) fn start_wiki_edit_current(&mut self) {
        if self.pasted_key_refused() {
            return;
        }
        match self.current_body_target() {
            Ok(Some(t)) => {
                self.spawn_wiki_edit_prepare(
                    t.scope,
                    t.session,
                    t.wiki_dir,
                    t.label,
                    t.entry,
                    t.inherited_from,
                );
            }
            Ok(None) => self.start_wiki_add(),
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
        self.spawn_wiki_edit_prepare(scope, session, wiki_dir, scope_label, entry, None);
    }

    fn spawn_wiki_edit_prepare(
        &mut self,
        scope: WikiScopeKey,
        session: Option<Arc<RemoteSession>>,
        wiki_dir: PathBuf,
        scope_label: String,
        entry: WikiEntry,
        inherited_from: Option<PathBuf>,
    ) {
        if self.waiting_wiki_edit.is_some() {
            self.set_wiki_notice(
                t(
                    "이미 열릴 위키 편집기가 기다리고 있습니다",
                    "A wiki editor is already waiting to open",
                )
                .into(),
            );
            return;
        }
        if self.wiki_target_busy(&scope, &entry.rel_file) {
            self.set_wiki_notice(
                t(
                    "이미 이 문서를 처리하는 중입니다",
                    "Already saving or deleting this page",
                )
                .into(),
            );
            return;
        }

        let key = (scope.clone(), entry.rel_file.clone());
        let cancel = Arc::new(AtomicBool::new(false));
        self.wiki.preparing.insert(key.clone(), Arc::clone(&cancel));
        let tx = self.wiki.prep_tx.clone();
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
            let result = (|| -> Result<PreparedWikiEdit, WikiWriteError> {
                let payload = match &session {
                    Some(sess) => read_remote_for_edit(sess, &wiki_dir, &entry.rel_file, &cancel)?,
                    None => local_wiki_read_for_edit(&wiki_dir, &entry.rel_file)?,
                };
                let initial_hash = sha256_bytes(&payload.bytes);
                let slug = draft_slug(&entry.folder);
                let (draft_dir, draft_file) =
                    make_draft(draft_base.as_deref(), &slug, &payload.bytes)?;
                Ok(PreparedWikiEdit {
                    scope,
                    session,
                    wiki_dir,
                    folder: entry.folder,
                    rel_file: entry.rel_file,
                    scope_label,
                    inherited_from,
                    stamp: payload.stamp,
                    draft_dir,
                    draft_file,
                    initial_hash,
                })
            })();
            let _ = tx.send(WikiPrepMsg::EditReady { key, result });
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
                self.spawn_wiki_delete_prepare(t.scope, t.session, t.wiki_dir, t.label, t.entry);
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
        self.spawn_wiki_delete_prepare(scope, session, wiki_dir, scope_label, entry);
    }

    fn spawn_wiki_delete_prepare(
        &mut self,
        scope: WikiScopeKey,
        session: Option<Arc<RemoteSession>>,
        wiki_dir: PathBuf,
        scope_label: String,
        entry: WikiEntry,
    ) {
        if self.wiki_target_busy(&scope, &entry.rel_file) {
            self.set_wiki_notice(
                t(
                    "이미 이 문서를 처리하는 중입니다",
                    "Already saving or deleting this page",
                )
                .into(),
            );
            return;
        }
        let key = (scope.clone(), entry.rel_file.clone());
        let cancel = Arc::new(AtomicBool::new(false));
        self.wiki.preparing.insert(key.clone(), Arc::clone(&cancel));
        let tx = self.wiki.prep_tx.clone();
        self.set_wiki_notice(t("삭제 대상 확인 중…", "Checking page before delete…").into());

        std::thread::spawn(move || {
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
                    session,
                    wiki_dir,
                    folder: entry.folder,
                    rel_file: entry.rel_file,
                    scope_label,
                    stamp,
                })
            })();
            let _ = tx.send(WikiPrepMsg::DeleteReady { key, result });
        });
    }

    /// Open the red `Dialog::danger_choice` (Cancel default, settle time) for
    /// a prepared delete target.
    fn open_wiki_delete_dialog(&mut self, target: WikiDeleteTarget) {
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
        let msg = vec![
            lead.to_string(),
            crate::tr!("위치: {scope_label}", "In: {scope_label}"),
            crate::tr!("폴더: {folder}", "Folder: {folder}"),
            crate::tr!("파일: {rel}", "File: {rel}"),
        ];
        let mut d = Dialog::danger_choice(title, msg, confirm_label, t("취소", "Cancel"))
            .guarded(dialog::SETTLE_MS)
            .reflow();
        d.note_key(self.mono_ms());
        self.status = None;
        self.dialog = Some((d, PendingAction::WikiDelete(Box::new(target))));
    }

    /// Confirmed in the delete dialog: run the delete on a background worker.
    pub(super) fn run_wiki_delete(&mut self, target: WikiDeleteTarget) {
        if self.wiki_target_busy(&target.scope, &target.rel_file) {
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
        let abandon = Arc::new(AtomicBool::new(false));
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
            session: target.session,
            wiki_dir: target.wiki_dir,
            folder: target.folder,
            rel_file: target.rel_file,
            scope_label: target.scope_label,
            kind: WikiWriteKind::Delete,
            abandon,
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
        self.wiki.active_edit = Some((w.scope.clone(), w.rel_file.clone()));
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
        let folder_clean = dialog::clean(&w.folder.display().to_string());
        if let Ok(Err(e)) = &outcome
            && crate::editor::did_not_start(e)
        {
            // Draft is KEPT and its path is reported!
            let draft_str = w.draft_file.display().to_string();
            let msg = crate::tr!(
                "편집기 실행 실패: {e} · 초안: {draft_str}",
                "Editor not started: {e} · draft: {draft_str}"
            );
            self.record_kept_wiki_draft(
                t("편집기 실행 실패", "Editor not started"),
                &w.scope_label,
                &w.folder,
                &w.rel_file,
                e,
                &w.draft_file,
            );
            self.set_wiki_notice(msg);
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
        let abandon = Arc::new(AtomicBool::new(false));
        let ab = Arc::clone(&abandon);
        let (tx, rx) = mpsc::channel();

        let session = w.session.clone();
        let wiki_dir = w.wiki_dir.clone();
        let rel_file = w.rel_file.clone();
        let stamp = w.stamp;
        let draft_dir = w.draft_dir.clone();
        let draft_file = w.draft_file.clone();
        let initial_hash = w.initial_hash;
        let is_default_local = matches!(
            (&w.scope, &self.settings.wiki_dir),
            (WikiScopeKey::Local(_), crate::config::LocalWikiDir::Default)
        );
        let cancel = Arc::new(AtomicBool::new(false));

        std::thread::spawn(move || {
            let bytes = match std::fs::read(&draft_file) {
                Ok(b) => b,
                Err(e) => {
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
                if !ab.load(Ordering::SeqCst) {
                    remove_draft(&draft_dir, &draft_file);
                }
                let _ = tx.send(WikiWriteDone::Unchanged);
                return;
            }
            if let Err(err) = validate_wiki_write_bytes(&bytes) {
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
                    if ab.load(Ordering::SeqCst) {
                        // Abandoned during quit: draft survives!
                        let _ = tx.send(WikiWriteDone::SaveAbandoned { kept: draft_file });
                    } else {
                        remove_draft(&draft_dir, &draft_file);
                        let _ = tx.send(WikiWriteDone::Saved { bytes });
                    }
                }
                Err(err) => {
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
            session: w.session,
            wiki_dir: w.wiki_dir,
            folder: w.folder,
            rel_file: w.rel_file,
            scope_label: w.scope_label,
            kind: WikiWriteKind::Save {
                draft_file: w.draft_file,
                edited,
                editor_status,
            },
            abandon,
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
        self.failed_copies.push(crate::tr!(
            "위키 저장 실패: {folder_clean}: {err_clean}\n  편집한 초안: {kept_clean}\n  위키 대상: {scope_clean}:{rel_clean}",
            "Wiki save failed: {folder_clean}: {err_clean}\n  Draft copy: {kept_clean}\n  Wiki target: {scope_clean}:{rel_clean}"
        ));
        let details = vec![
            err.to_string(),
            crate::tr!("편집한 초안: {}", "Draft copy: {}", kept.display()),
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

        // 1. Drain preparation messages (edit & delete).
        while let Ok(msg) = self.wiki.prep_rx.try_recv() {
            changed = true;
            match msg {
                WikiPrepMsg::EditReady { key, result } => {
                    self.wiki.preparing.remove(&key);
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
                                    self.waiting_wiki_edit = Some(WaitingWikiEdit {
                                        ticket,
                                        scope: prep.scope,
                                        session: prep.session,
                                        wiki_dir: prep.wiki_dir,
                                        folder: prep.folder,
                                        rel_file: prep.rel_file,
                                        scope_label: prep.scope_label,
                                        inherited_from: prep.inherited_from,
                                        stamp: prep.stamp,
                                        draft_dir: prep.draft_dir,
                                        draft_file: prep.draft_file,
                                        initial_hash: prep.initial_hash,
                                        argv,
                                    });
                                }
                                Err(e) => {
                                    // Draft is kept and its path is told.
                                    let draft_str = prep.draft_file.display().to_string();
                                    self.record_kept_wiki_draft(
                                        t("편집기 설정 오류", "Editor configuration error"),
                                        &prep.scope_label,
                                        &prep.folder,
                                        &prep.rel_file,
                                        &e,
                                        &prep.draft_file,
                                    );
                                    self.set_wiki_notice(crate::tr!(
                                        "{e} · 초안: {draft_str}",
                                        "{e} · draft: {draft_str}"
                                    ));
                                }
                            }
                        }
                        Err(err) => {
                            self.set_wiki_notice(err.message().to_string());
                        }
                    }
                }
                WikiPrepMsg::DeleteReady { key, result } => {
                    self.wiki.preparing.remove(&key);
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
            let folder_clean = dialog::clean(&op.folder.display().to_string());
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
                    self.set_wiki_notice(msg);
                }
                WikiWriteDone::Saved { bytes } => {
                    let text = String::from_utf8_lossy(&bytes);
                    let doc = Arc::new(WikiDoc::parse(&text, false));
                    self.wiki
                        .store_doc(op.scope.clone(), op.rel_file.clone(), doc, now);
                    self.wiki
                        .failed
                        .remove(&(op.scope.clone(), op.rel_file.clone()));
                    // Update in-memory TOC immediately so Body & TOC reflect the saved page.
                    let entry = WikiEntry {
                        folder: op.folder.clone(),
                        rel_file: op.rel_file.clone(),
                    };
                    let next_rev = self.wiki.next_toc_rev;
                    self.wiki.next_toc_rev = self.wiki.next_toc_rev.wrapping_add(1);
                    match self.wiki.scopes.get_mut(&op.scope) {
                        Some(ScopeState::Ready { index, rev, .. }) => {
                            index.upsert(entry);
                            *rev = next_rev;
                        }
                        _ => {
                            let is_local = matches!(op.scope, WikiScopeKey::Local(_));
                            let is_win = is_local && cfg!(windows);
                            let names = if is_local {
                                crate::dircmp::NameRule::platform()
                            } else {
                                crate::dircmp::NameRule::EXACT
                            };
                            let mut index = crate::wiki::WikiIndex::new(is_win, names);
                            index.upsert(entry);
                            self.wiki.scopes.insert(
                                op.scope.clone(),
                                ScopeState::Ready {
                                    index,
                                    rev: next_rev,
                                    at: now,
                                    refreshing: None,
                                    refresh_failed: None,
                                },
                            );
                        }
                    }
                    self.set_wiki_notice(crate::tr!(
                        "위키 저장됨: {folder_clean}",
                        "Wiki saved: {folder_clean}"
                    ));
                }
                WikiWriteDone::SaveAbandoned { kept } => {
                    let err_msg = t("종료 중 저장이 중단됨", "Save interrupted while quitting");
                    self.record_kept_wiki_draft(
                        t("위키 저장 중단", "Wiki save interrupted"),
                        &op.scope_label,
                        &op.folder,
                        &op.rel_file,
                        err_msg,
                        &kept,
                    );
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
                    self.set_wiki_notice(crate::tr!(
                        "위키 저장 실패: {err_msg} · 초안: {kept_str}",
                        "Wiki save failed: {err_msg} · draft: {kept_str}"
                    ));
                    if is_conflict {
                        // Reload the latest version immediately so the user sees it.
                        self.wiki.remove_doc(&op.scope, &op.rel_file);
                        self.wiki
                            .failed
                            .remove(&(op.scope.clone(), op.rel_file.clone()));
                        self.start_wiki_read(op.scope, op.session, op.rel_file);
                    }
                }
                WikiWriteDone::Deleted => {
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
                    // Unpin if the deleted page was currently pinned.
                    if self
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

        changed
    }

    /// Report any still-running wiki saves/deletes at quit time (called from
    /// `finish_uploads`). Marks saves as abandoned so their drafts survive.
    pub(super) fn finish_wiki_writes_notes(&mut self, notes: &mut Vec<String>) {
        let mut left = Vec::new();
        for op in &self.wiki.writes {
            let folder_clean = crate::search_view::clean(&op.folder.display().to_string());
            let scope_clean = crate::search_view::clean(&op.scope_label);
            let rel_clean = crate::search_view::clean(&op.rel_file.display().to_string());
            match &op.kind {
                WikiWriteKind::Save { draft_file, .. } => {
                    let draft_clean = crate::search_view::clean(&draft_file.display().to_string());
                    if !op.abandon.swap(true, Ordering::SeqCst) {
                        let details = vec![
                            crate::tr!("편집한 초안: {}", "Draft copy: {}", draft_file.display()),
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
                    }
                    notes.push(crate::tr!(
                        "위키 저장이 끝나지 않음: {folder_clean}\n  편집한 초안: {draft_clean}\n  위키 대상: {scope_clean}:{rel_clean}",
                        "Wiki save not finished: {folder_clean}\n  Draft copy: {draft_clean}\n  Wiki target: {scope_clean}:{rel_clean}"
                    ));
                }
                WikiWriteKind::Delete => {
                    notes.push(crate::tr!(
                        "위키 삭제가 끝나지 않음: {folder_clean} ({scope_clean}:{rel_clean})",
                        "Wiki delete not finished: {folder_clean} ({scope_clean}:{rel_clean})"
                    ));
                }
            }
        }
        for f in &left {
            self.record_failure(f);
        }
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
                    WikiTab::Body => self.current_body_target().err(),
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
