//! Adding, changing and deleting servers from the location list (HDIR-307).
//! Every read and write of the ssh config and of `config.toml` is on a
//! worker, and the file is read again right before anything is done with it.

use std::sync::atomic::AtomicUsize;
use std::sync::mpsc::{self, Receiver, TryRecvError};

use super::location_glue::Worker;
use super::*;
use crate::locations::Row;
use crate::server_form::{Event as FormEvent, ServerForm, Target};
use crate::servers::SshHost;
use crate::ssh_edit::Fields;
use crate::ssh_store::{self, Gate, Located, Op, Ran, Runner};

/// What can be done with a row, in the order of the action menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Act {
    Add,
    Edit,
    Delete,
    Open,
}

impl Act {
    fn label(self) -> &'static str {
        let t = crate::i18n::t;
        match self {
            Act::Add => t("추가", "Add"),
            Act::Edit => t("편집", "Edit"),
            Act::Delete => t("삭제", "Delete"),
            Act::Open => t("에디터로 열기", "Open in editor"),
        }
    }
}

/// Why a host is being looked up.
#[derive(Debug, Clone, Copy)]
pub(super) enum Want {
    Menu,
    Edit,
    Delete,
    Open,
}

pub(super) enum Done {
    Host {
        want: Want,
        name: String,
        found: Option<Box<Located>>,
        /// Why root does not read a part of the config.
        refused: Option<String>,
    },
    /// A `[[servers]]` entry of `config.toml`.
    Entry {
        name: String,
        file: PathBuf,
        line: Option<usize>,
    },
    Wrote {
        /// The row to stand on in the list.
        name: String,
        panel: usize,
        deleted: bool,
        result: Result<Option<String>, String>,
        hosts: (Vec<SshHost>, Vec<String>),
    },
}

pub(crate) struct ServerUi {
    pub(crate) form: Option<ServerForm>,
    /// Runs `ssh -G`.
    pub(crate) run: Runner,
    /// The panel and what was typed, to go back to the list.
    back: (usize, String),
    /// The one job under way.
    job: Option<Receiver<Done>>,
    /// Of the job: since when, whether it writes, and whether it still may.
    since: Instant,
    saves: bool,
    gate: Arc<Gate>,
    /// Job threads alive, those given up that still hang included.
    threads: Arc<AtomicUsize>,
    /// The editor queued is for a server: read the hosts again after it.
    pub(super) editing: bool,
    pub(super) reread: bool,
    /// A job that takes longer is given up.
    pub(super) limit: std::time::Duration,
    /// Who hdir runs as (tests play root).
    pub(super) user: u32,
}

impl ServerUi {
    /// A save or delete is under way: quitting waits for it.
    pub(super) fn saving(&self) -> bool {
        self.saves && self.job.is_some()
    }

    /// A job is under way.
    #[cfg(test)]
    pub(super) fn busy(&self) -> bool {
        self.job.is_some()
    }

    /// Job threads alive: at 0 nothing writes any more.
    #[cfg(test)]
    pub(super) fn live_jobs(&self) -> usize {
        self.threads.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// As if a job were under way (the sender keeps it so).
    #[cfg(test)]
    pub(super) fn occupy(&mut self) -> impl Sized + use<> {
        let (tx, rx) = mpsc::channel::<Done>();
        self.job = Some(rx);
        self.since = Instant::now();
        tx
    }
}

impl Default for ServerUi {
    fn default() -> Self {
        ServerUi {
            form: None,
            run: Arc::new(|_| Ran::Missing),
            back: (0, String::new()),
            job: None,
            since: Instant::now(),
            saves: false,
            gate: Default::default(),
            threads: Default::default(),
            editing: false,
            reread: false,
            limit: std::time::Duration::from_secs(15),
            user: ssh_store::euid(),
        }
    }
}

fn busy_text() -> &'static str {
    crate::i18n::t("작업 진행 중", "Operation in progress")
}

fn died_text() -> &'static str {
    crate::i18n::t(
        "작업이 갑자기 끝남: ssh 설정 파일을 확인하세요",
        "The job ended all of a sudden: check the ssh config file",
    )
}

fn entry_text() -> &'static str {
    crate::i18n::t(
        "config.toml의 서버는 에디터에서만 고침 (F4)",
        "A server of config.toml is changed in the editor only (F4)",
    )
}

fn no_config() -> &'static str {
    crate::i18n::t(
        "홈 폴더를 몰라 ssh 설정을 쓸 수 없음",
        "No home folder: there is no ssh config to write",
    )
}

fn row_name(row: &Row) -> Option<&str> {
    match row {
        Row::Host { server, .. } | Row::Server { server, .. } => Some(&server.name),
        _ => None,
    }
}

impl App {
    /// The open location list: its panel, query and the row under the cursor.
    fn location_under_cursor(&self) -> Option<(usize, String, Option<Row>)> {
        let open = self.menu.as_ref()?;
        let MenuKind::Location { panel, query, rows } = &open.kind else {
            return None;
        };
        Some((*panel, query.clone(), rows.get(open.menu.cursor).cloned()))
    }

    /// The keys of the location list that are not text. `true` = used up.
    pub(super) fn server_list_key(&mut self, key: &KeyEvent) -> bool {
        let Some((_, query, row)) = self.location_under_cursor() else {
            return false;
        };
        if key.code == KeyCode::Tab && key.modifiers.is_empty() {
            self.open_server_actions(row);
            return true;
        }
        // (a backslash after other text narrows, and so does a pasted one: a
        // path of Windows has one, a share begins with two)
        let first = query.is_empty() && !self.key_is_pasted();
        if first && self.open_leader(key, Context::Locations) {
            return true;
        }
        // a character is always text, whatever the user bound it to
        let text = matches!(key.code, KeyCode::Char(_))
            && !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER);
        if text {
            return false;
        }
        match self.settings.keymap.lookup(Context::Menu, key) {
            Some(a @ (Action::Delete | Action::Edit)) => {
                self.server_list_action(a);
                true
            }
            _ => false,
        }
    }

    /// What the keys and the leader menu of the list run.
    pub(super) fn server_list_action(&mut self, action: Action) {
        let Some((_, _, row)) = self.location_under_cursor() else {
            return;
        };
        let act = match action {
            Action::AddLabeled => Act::Add,
            Action::Rename => Act::Edit,
            Action::Delete => Act::Delete,
            Action::Edit => Act::Open,
            _ => return,
        };
        self.server_act(act, row);
    }

    fn server_act(&mut self, act: Act, row: Option<Row>) {
        // (the editor starts later, when that key is over)
        if act == Act::Open && self.pasted_key_refused() {
            return;
        }
        match (act, row) {
            (Act::Add, _) => self.open_server_form(Target::Add, Fields::default()),
            (Act::Open, Some(Row::Server { server, .. })) => self.look_for_entry(server.name),
            (_, Some(Row::Server { .. })) => self.status = Some(entry_text().into()),
            (act, Some(Row::Host { server, .. })) => {
                let want = match act {
                    Act::Edit => Want::Edit,
                    Act::Delete => Want::Delete,
                    _ => Want::Open,
                };
                self.look_for_host(want, server.name);
            }
            _ => {}
        }
    }

    /// ← goes back from the action menu to the list, as Esc does.
    pub(super) fn server_actions_left(&mut self, key: &KeyEvent) -> bool {
        let open = self.menu.as_ref().map(|m| &m.kind);
        let left = key.code == KeyCode::Left
            && key.modifiers.is_empty()
            && matches!(open, Some(MenuKind::ServerActions { .. }));
        if left {
            self.server_actions_event(MenuEvent::Cancelled);
        }
        left
    }

    /// Tab: what can be done with `row`. A host is read first.
    fn open_server_actions(&mut self, row: Option<Row>) {
        match &row {
            Some(Row::Host { server, .. }) => {
                self.look_for_host(Want::Menu, server.name.clone());
            }
            Some(Row::Server { .. }) => self.show_actions(vec![Act::Open, Act::Add], None),
            _ => self.show_actions(vec![Act::Add], None),
        }
    }

    fn show_actions(&mut self, acts: Vec<Act>, why: Option<String>) {
        let Some((panel, query, row)) = self.location_under_cursor() else {
            return;
        };
        let title = row.as_ref().and_then(row_name).map_or_else(
            || crate::i18n::t("서버", "Servers").to_string(),
            crate::search_view::clean,
        );
        let items = acts.iter().map(|a| a.label().to_string()).collect();
        self.status = why;
        self.menu = Some(OpenMenu {
            menu: Menu::new(&title, items, 0),
            kind: MenuKind::ServerActions {
                panel,
                query,
                row,
                acts,
            },
        });
    }

    /// An entry of the action menu was chosen, or it was closed.
    pub(super) fn server_actions_event(&mut self, event: MenuEvent) {
        let Some(MenuKind::ServerActions {
            panel,
            query,
            row,
            acts,
        }) = self.menu.as_ref().map(|m| m.kind.clone())
        else {
            return;
        };
        let act = match event {
            MenuEvent::Chosen(i) => acts.get(i).copied(),
            MenuEvent::Cancelled => None,
            _ => return,
        };
        self.status = None;
        self.menu = Some(self.location_menu(panel, query, row.as_ref()));
        if let Some(act) = act {
            self.server_act(act, row);
        }
    }

    pub(super) fn spawn_server_job(
        &mut self,
        saves: bool,
        job: impl FnOnce(&Gate) -> Done + Send + 'static,
    ) -> bool {
        let count = &self.server_ui.threads;
        // (two: one given up, and one that still works)
        let free = self.server_ui.job.is_none();
        let Some(done) = free.then(|| Worker::start(count, 2)).flatten() else {
            self.status = Some(self.server_busy_text().into());
            return false;
        };
        let (tx, rx) = mpsc::channel();
        let lang = crate::i18n::lang();
        let gate: Arc<Gate> = Default::default();
        let own = Arc::clone(&gate);
        let worker = std::thread::Builder::new().name("hdir-servers".into());
        let started = worker.spawn(move || {
            let sent = crate::i18n::with_lang(lang, || job(&own));
            drop(done);
            let _ = tx.send(sent);
        });
        match started {
            Ok(_) => {
                self.server_ui.job = Some(rx);
                self.server_ui.since = Instant::now();
                self.server_ui.saves = saves;
                self.server_ui.gate = gate;
                true
            }
            Err(e) => {
                self.status = Some(e.to_string());
                false
            }
        }
    }

    fn server_busy_text(&self) -> &'static str {
        if self.server_ui.saving() {
            crate::i18n::t(
                "이전 저장이 끝나지 않았음",
                "The previous save has not finished",
            )
        } else {
            busy_text()
        }
    }

    /// The job ended without an answer: say why, in the form if it waits.
    fn server_job_failed(&mut self, why: &str) {
        self.status = Some(why.to_string());
        if let Some(form) = self.server_ui.form.as_mut() {
            form.saving = false;
            form.stuck = false;
            form.error = Some(why.to_string());
        }
    }

    /// For the quit: wait until `end` for a save or delete under way, so that
    /// a file ssh rejects is still put back. `false` = it did not end well.
    pub fn quit_server_write(&mut self, timeout: Duration, err: &mut dyn std::io::Write) -> bool {
        let end = Instant::now() + timeout;
        while self.server_ui.saving() {
            let Some(rx) = &self.server_ui.job else {
                break;
            };
            let trouble = match rx.try_recv() {
                Ok(Done::Wrote { result, .. }) => result.err(),
                Ok(_) | Err(TryRecvError::Disconnected) => Some(died_text().to_string()),
                Err(TryRecvError::Empty) if Instant::now() < end => {
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
                Err(TryRecvError::Empty) if self.server_ui.gate.cancel() => Some(
                    crate::i18n::t(
                        "저장이 끝나지 않아 ssh 설정은 그대로 둠",
                        "The save did not end: the ssh config is left as it was",
                    )
                    .to_string(),
                ),
                Err(TryRecvError::Empty) => Some(
                    crate::i18n::t(
                        "저장이 끝나기 전에 종료함: ssh 설정을 확인하세요",
                        "Quit before the save ended: check the ssh config",
                    )
                    .to_string(),
                ),
            };
            self.server_ui.job = None;
            if let Some(why) = trouble {
                let why = crate::compare_view::sanitize(&why.replace('\n', " "));
                let _ = writeln!(err, "hdir: {why}");
                return false;
            }
        }
        true
    }

    fn look_for_host(&mut self, want: Want, name: String) {
        let Some(root) = self.ssh_config_path.clone() else {
            self.status = Some(no_config().into());
            return;
        };
        let user = self.server_ui.user;
        self.spawn_server_job(false, move |_| {
            let (found, _, refused) = ssh_store::locate_as(&root, &name, user);
            Done::Host {
                want,
                name,
                found: found.map(Box::new),
                refused,
            }
        });
    }

    /// The line of a `[[servers]]` entry as `config.toml` is now.
    fn look_for_entry(&mut self, name: String) {
        let Some(dir) = self.config_dir.clone() else {
            return;
        };
        self.spawn_server_job(false, move |_| {
            let (config, _) = config::load_config(Some(&dir));
            let line = config
                .servers
                .iter()
                .find(|c| c.host.is_some() && c.name.as_ref().or(c.host.as_ref()) == Some(&name))
                .map(|c| c.line)
                .filter(|&line| line > 0);
            Done::Entry {
                name,
                file: config::config_file(&dir),
                line,
            }
        });
    }

    fn open_server_form(&mut self, target: Target, fields: Fields) {
        let Some((panel, query, _)) = self.location_under_cursor() else {
            return;
        };
        if self.ssh_config_path.is_none() {
            self.status = Some(no_config().into());
            return;
        }
        self.menu = None;
        self.status = None;
        self.server_ui.back = (panel, query);
        self.server_ui.form = Some(ServerForm::new(target, fields));
    }

    pub(super) fn handle_server_form_key(&mut self, key: KeyEvent) {
        // a newline that was pasted does not save
        let last = |f: &ServerForm| f.field == 4;
        if self.key_is_pasted()
            && key.code == KeyCode::Enter
            && self.server_ui.form.as_ref().is_some_and(last)
        {
            return;
        }
        let Some(form) = self.server_ui.form.as_mut() else {
            return;
        };
        // (← where it has nowhere to go, and nothing typed would be lost)
        let back = key.code == KeyCode::Left && key.modifiers.is_empty() && form.at_start();
        let key = if back && !form.changed() {
            KeyEvent::new(KeyCode::Esc, key.modifiers)
        } else {
            key
        };
        match form.key(key) {
            FormEvent::None => {}
            FormEvent::Cancel => {
                let name = match &form.target {
                    Target::Edit { name, .. } => Some(name.clone()),
                    Target::Add => None,
                };
                self.server_ui.form = None;
                let (panel, query) = self.server_ui.back.clone();
                self.menu = Some(self.location_menu_on(panel, query, name.as_deref()));
            }
            FormEvent::Save(new) => {
                let row = new.name.clone();
                let op = match form.target.clone() {
                    Target::Add => Op::Add(new),
                    Target::Edit { name, file, seen } => Op::Edit {
                        name,
                        new,
                        file,
                        seen,
                    },
                };
                let panel = self.server_ui.back.0;
                if self.write_servers(op, row, panel)
                    && let Some(form) = self.server_ui.form.as_mut()
                {
                    form.saving = true;
                    form.stuck = false;
                }
            }
        }
    }

    fn write_servers(&mut self, op: Op, name: String, panel: usize) -> bool {
        let Some(root) = self.ssh_config_path.clone() else {
            return false;
        };
        let run = Arc::clone(&self.server_ui.run);
        let user = self.server_ui.user;
        let deleted = matches!(op, Op::Delete { .. });
        self.spawn_server_job(true, move |gate| Done::Wrote {
            name,
            panel,
            deleted,
            result: ssh_store::apply_as(&root, &run, &op, gate, user),
            hosts: crate::servers::load_ssh_config(&root),
        })
    }

    /// The answer to the delete question.
    pub(super) fn answer_server_delete(
        &mut self,
        panel: usize,
        name: String,
        file: PathBuf,
        seen: Vec<u8>,
        delete: bool,
    ) {
        if delete {
            let op = Op::Delete {
                name: name.clone(),
                file,
                seen,
            };
            if !self.write_servers(op, name.clone(), panel) {
                let shown = crate::search_view::clean(&name);
                let why = self.server_busy_text();
                self.status = Some(crate::tr!(
                    "{why}: {shown} 삭제하지 않음",
                    "{why}: {shown} was not deleted"
                ));
            }
        }
        let query = self.server_ui.back.1.clone();
        self.menu = Some(self.location_menu_on(panel, query, Some(&name)));
    }

    /// Take in what the worker did; `true` when the screen changed.
    pub(super) fn tick_servers(&mut self) -> bool {
        let Some(rx) = &self.server_ui.job else {
            return false;
        };
        let done = match rx.try_recv() {
            Ok(done) => done,
            Err(TryRecvError::Empty) => {
                let late = self.server_ui.since.elapsed() >= self.server_ui.limit;
                // (one that is writing is waited for)
                if !late {
                    return false;
                }
                if !self.server_ui.gate.cancel() {
                    // writing: the form may be left, the job stays
                    let form = self.server_ui.form.as_mut();
                    let form = form.filter(|f| f.saving && !f.stuck);
                    return form.map(|f| f.stuck = true).is_some();
                }
                self.server_ui.job = None;
                self.server_job_failed(crate::i18n::t(
                    "설정을 읽지 못함 (응답 없음)",
                    "Could not read the config (no answer)",
                ));
                return true;
            }
            Err(TryRecvError::Disconnected) => {
                self.server_ui.job = None;
                self.server_job_failed(died_text());
                return true;
            }
        };
        self.server_ui.job = None;
        match done {
            Done::Host {
                name,
                refused: Some(why),
                ..
            } => {
                if self.answer_is_wanted(&name) {
                    self.status = Some(why);
                }
            }
            Done::Host {
                want, name, found, ..
            } => self.host_found(want, &name, found),
            Done::Entry { name, file, line } => {
                if self.answer_is_wanted(&name) {
                    self.open_server_file(&file, line);
                }
            }
            Done::Wrote {
                name,
                panel,
                deleted,
                result,
                hosts,
            } => self.servers_written(name, panel, deleted, result, hosts),
        }
        true
    }

    /// The list is still open on the row `name`: an answer that comes after
    /// the user moved on is dropped.
    fn answer_is_wanted(&self, name: &str) -> bool {
        // (never in the place of a question that came meanwhile)
        self.dialog.is_none()
            && self
                .location_under_cursor()
                .is_some_and(|(_, _, row)| row.as_ref().and_then(row_name) == Some(name))
    }

    fn host_found(&mut self, want: Want, name: &str, found: Option<Box<Located>>) {
        if !self.answer_is_wanted(name) {
            return;
        }
        let Some(found) = found else {
            self.status = Some(crate::tr!(
                "Host {name}이(가) 이제 없음",
                "Host {name} is not there any more"
            ));
            self.read_hosts_anew();
            return;
        };
        let refused = if found.conditional {
            Some(ssh_store::conditional_text())
        } else {
            found.block.refuse.map(|r| r.text())
        };
        let refused = refused.map(|why| {
            crate::tr!(
                "에디터에서만 고칠 수 있음: {why}",
                "Change it in the editor only: {why}"
            )
        });
        match (want, refused) {
            (Want::Menu, None) => {
                self.show_actions(vec![Act::Add, Act::Edit, Act::Delete, Act::Open], None)
            }
            (Want::Menu, why) => self.show_actions(vec![Act::Open], why),
            (Want::Open, _) => self.open_server_file(&found.file, Some(found.block.line)),
            (_, Some(why)) => self.status = Some(why),
            (Want::Edit, None) => {
                let target = Target::Edit {
                    name: name.to_string(),
                    file: found.file,
                    seen: found.bytes,
                };
                self.open_server_form(target, found.block.fields);
            }
            (Want::Delete, None) => self.ask_server_delete(name, found.file, found.bytes),
        }
    }

    fn ask_server_delete(&mut self, name: &str, file: PathBuf, seen: Vec<u8>) {
        let Some((panel, query, _)) = self.location_under_cursor() else {
            return;
        };
        self.menu = None;
        self.status = None;
        self.server_ui.back = (panel, query);
        let shown = crate::search_view::clean(name);
        let message = vec![
            crate::tr!("Host {shown}을(를) 삭제할까요?", "Delete Host {shown}?"),
            crate::search_view::clean(&ui::tilde_path(&file)),
        ];
        let dialog = Dialog::danger_choice(
            crate::i18n::t("서버 삭제", "Delete server"),
            message,
            crate::i18n::t("삭제", "Delete"),
            crate::i18n::t("취소", "Cancel"),
        )
        .cut_lines(vec![1]);
        self.dialog = Some((
            dialog,
            PendingAction::ServerDelete {
                panel,
                name: name.to_string(),
                file,
                seen,
            },
        ));
    }

    fn open_server_file(&mut self, file: &Path, line: Option<usize>) {
        self.menu = None;
        self.queue_edit_at(file, line);
        self.server_ui.editing = self.pending_edit.is_some();
    }

    fn servers_written(
        &mut self,
        name: String,
        panel: usize,
        deleted: bool,
        result: Result<Option<String>, String>,
        (hosts, warnings): (Vec<SshHost>, Vec<String>),
    ) {
        // (a read that began before the write must not come after it)
        self.drop_hosts_read();
        self.take_newer_hosts(hosts, warnings);
        let ok = result.is_ok();
        let status = match result {
            Ok(note) => {
                let shown = crate::search_view::clean(&name);
                let mut done = if deleted {
                    crate::tr!("삭제함: {shown}", "Deleted: {shown}")
                } else {
                    crate::tr!("저장함: {shown}", "Saved: {shown}")
                };
                if let Some(note) = note {
                    done = format!("{done} · {note}");
                }
                done
            }
            Err(why) => why,
        };
        self.status = Some(status.clone());
        if let Some(form) = self.server_ui.form.as_mut().filter(|f| f.saving) {
            if !ok {
                form.saving = false;
                form.stuck = false;
                form.error = Some(status);
                return;
            }
            self.server_ui.form = None;
        } else if self.location_under_cursor().is_some() {
            self.refresh_location_menu(None);
            return;
        }
        if self.calm() {
            let query = self.server_ui.back.1.clone();
            // (the new row may not match what had been typed)
            let query = if ok { String::new() } else { query };
            self.menu = Some(self.location_menu_on(panel, query, Some(&name)));
        }
    }
}
