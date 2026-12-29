//! Alt+F1/F2 and the drives-and-servers key (HDIR-306): the list opens at
//! once with what is known, and the mounts, `~/.ssh/config` and each drive's
//! space are read again on workers.

use std::collections::HashMap;
use std::sync::Weak;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};

use super::*;
use crate::drives::{Drive, Info};
use crate::locations::{self, Row};
use crate::start_files::Part;

/// Reads of the mount list, and as many of the ssh config, alive at once,
/// those given up that still hang included. Past that none is started, and what was read
/// last is shown.
const MAX_READS: usize = 2;
/// Questions to drives that may be young (under `drive_slow_after`) at once.
const MAX_DRIVE_WORKERS: usize = 6;
/// Threads asking drives alive at once, the old ones that still hang
/// included: hung drives never pile up more than this.
const MAX_DRIVE_THREADS: usize = 12;

/// A thread counted while it lives.
pub(super) struct Worker(Arc<AtomicUsize>);

impl Worker {
    /// `None`: `count` is at `limit` already.
    pub(super) fn start(count: &Arc<AtomicUsize>, limit: usize) -> Option<Worker> {
        if count.load(Ordering::SeqCst) >= limit {
            return None;
        }
        count.fetch_add(1, Ordering::SeqCst);
        Some(Worker(Arc::clone(count)))
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// What is being read for the list, and what has come.
pub(super) struct Places {
    /// The one read of the mount table under way.
    pub(super) list: Option<(Receiver<Option<Vec<Drive>>>, Instant)>,
    /// The one read of the ssh config under way.
    pub(super) hosts: Option<(Receiver<Part>, Instant)>,
    /// The threads alive: reading the mount list, the ssh config.
    list_reads: Arc<AtomicUsize>,
    host_reads: Arc<AtomicUsize>,
    /// The thread asking each drive, one at most, and since when. It stays
    /// here while it lives, whether or not the drive is still mounted.
    threads: HashMap<PathBuf, (Weak<()>, Instant)>,
    /// The number of the latest question to a drive.
    asked: u64,
    info_tx: Sender<(PathBuf, u64, Info)>,
    info_rx: Receiver<(PathBuf, u64, Info)>,
    /// Drives asked that have not answered: the question's number and since
    /// when.
    pub(super) asking: HashMap<PathBuf, (u64, Instant)>,
    /// The answers of this opening of the list.
    info: HashMap<PathBuf, Info>,
    /// Volume names asked for (Windows): kept, a volume keeps its name.
    names: HashMap<PathBuf, String>,
    /// The user pressed `u` in the directory tree before the mount list had
    /// arrived: open the picker (or show the no-other-drives note) once it does.
    pub(super) tree_wanted: bool,
    /// How often the rows of the list were built.
    #[cfg(test)]
    pub(super) builds: std::cell::Cell<usize>,
    /// Answers of drives taken from the channel, stale ones too.
    #[cfg(test)]
    pub(super) received: usize,
}

impl Default for Places {
    fn default() -> Self {
        let (info_tx, info_rx) = mpsc::channel();
        Places {
            list: None,
            hosts: None,
            list_reads: Default::default(),
            host_reads: Default::default(),
            threads: HashMap::new(),
            asked: 0,
            info_tx,
            info_rx,
            asking: HashMap::new(),
            info: HashMap::new(),
            names: HashMap::new(),
            tree_wanted: false,
            #[cfg(test)]
            builds: Default::default(),
            #[cfg(test)]
            received: 0,
        }
    }
}

/// The same row of the list after it was read again.
fn same(a: &Row, b: &Row) -> bool {
    match (a, b) {
        (Row::Local, Row::Local) => true,
        (Row::Drive(a), Row::Drive(b)) => a.root == b.root,
        (
            Row::Host { server: a, .. } | Row::Server { server: a, .. },
            Row::Host { server: b, .. } | Row::Server { server: b, .. },
        ) => a.name == b.name,
        _ => false,
    }
}

impl Places {
    /// The reads of the mount list and of the ssh config that are alive.
    #[cfg(all(test, unix))]
    pub(super) fn live_reads(&self) -> (usize, usize) {
        let count = |c: &Arc<AtomicUsize>| c.load(Ordering::SeqCst);
        (count(&self.list_reads), count(&self.host_reads))
    }

    /// The drives whose thread has not ended.
    #[cfg(test)]
    pub(super) fn live_drive_threads(&self) -> usize {
        let threads = self.threads.values();
        threads
            .filter(|(alive, _)| alive.strong_count() > 0)
            .count()
    }

    /// A drive that left the mount list is another one when it comes back:
    /// what is still asked about it is forgotten.
    fn forget_gone(&mut self, drives: &[Drive]) {
        let there = |root: &PathBuf| drives.iter().any(|d| d.root == *root);
        self.asking.retain(|root, _| there(root));
        self.info.retain(|root, _| there(root));
        self.names.retain(|root, _| there(root));
    }
}

impl App {
    /// Choose local, a drive or a server for panel `idx`.
    pub(super) fn open_location_menu(&mut self, idx: usize) {
        // (the space shown is of now)
        self.places.info.clear();
        self.status = None;
        self.read_drive_list();
        self.read_hosts_again();
        self.menu = Some(self.location_menu(idx, String::new(), None));
    }

    /// The list with the cursor on the server `name`.
    pub(super) fn location_menu_on(
        &self,
        panel: usize,
        query: String,
        name: Option<&str>,
    ) -> OpenMenu {
        let mut open = self.location_menu(panel, query, None);
        if let MenuKind::Location { rows, .. } = &open.kind
            && let Some(at) = rows.iter().position(|r| {
                matches!(r, Row::Host { server, .. } | Row::Server { server, .. }
                    if Some(server.name.as_str()) == name)
            })
        {
            open.menu.cursor = at;
        }
        open
    }

    pub(super) fn location_menu(&self, panel: usize, query: String, on: Option<&Row>) -> OpenMenu {
        #[cfg(test)]
        self.places.builds.set(self.places.builds.get() + 1);
        let mut drives = self.drives.clone();
        for d in drives.iter_mut().filter(|d| d.name.is_empty()) {
            if let Some(name) = self.places.names.get(&d.root) {
                d.name = name.clone();
            }
        }
        let config_file = self.config_dir.as_deref().map(config::config_file);
        let rows = locations::rows(
            &drives,
            &self.ssh_hosts,
            &self.settings.config.servers,
            config_file.as_deref(),
            &query,
        );
        let notes = self.drive_notes(&rows);
        let side = if panel == 0 {
            crate::i18n::t("왼쪽 패널", "Left panel")
        } else {
            crate::i18n::t("오른쪽 패널", "Right panel")
        };
        let title = if query.is_empty() {
            side.to_string()
        } else {
            format!("{side} /{query}{}", ui::CARET)
        };
        let cursor = on
            .and_then(|on| rows.iter().position(|r| same(r, on)))
            .unwrap_or(0);
        let rules = rows.iter().map(|r| *r == Row::Rule).collect();
        let hint = crate::i18n::t(
            "글자를 치면 거르기 · Tab: 동작",
            "Type to narrow · Tab: actions",
        );
        let labels = locations::labels(&rows, &self.ssh_hosts);
        OpenMenu {
            menu: Menu::new(&title, labels, cursor)
                .with_notes(notes)
                .with_rules(rules)
                .with_hint(Some(hint.to_string())),
            kind: MenuKind::Location { panel, query, rows },
        }
    }

    /// The space column of `rows` as things are now.
    fn drive_notes(&self, rows: &[Row]) -> Vec<String> {
        rows.iter()
            .map(|r| match r {
                Row::Drive(d) => {
                    let slow = self.drive_slow_after;
                    let young = |at: Instant| at.elapsed() < slow;
                    let asked = self.places.asking.get(&d.root).map(|(_, at)| *at);
                    // (also a question from before the drive was replugged)
                    let held = || {
                        let thread = self.places.threads.get(&d.root);
                        thread.filter(|t| t.0.strong_count() > 0).map(|t| t.1)
                    };
                    let waits = match asked.or_else(held) {
                        Some(at) => young(at),
                        // not asked yet: once the mounts are read (that too
                        // can be slow), or once it is its turn
                        None => (self.places.list.as_ref()).is_none_or(|l| young(l.1)),
                    };
                    let pending = waits && !self.places.info.contains_key(&d.root);
                    locations::space_text(self.places.info.get(&d.root), pending)
                }
                _ => String::new(),
            })
            .collect()
    }

    /// Open the drive/volume picker inside the directory tree (drives only, no
    /// servers). When at most one drive is known and a background mount-list
    /// read is under way (typical on first `u` on macOS/Linux), waits for that
    /// read and opens the picker when it arrives; with only one drive once
    /// known, informs the user instead of opening a list of one.
    pub(super) fn open_tree_drives_menu(&mut self) {
        if self.tree_server.is_some() {
            self.tree_note = Some(Self::none_on_a_server());
            return;
        }
        self.places.info.clear();
        self.tree_note = None;
        self.read_drive_list();
        if self.drives.len() >= 2 {
            self.places.tree_wanted = false;
            self.open_tree_drives_menu_now();
            return;
        }
        if self.places.list.is_some() {
            self.places.tree_wanted = true;
            self.tree_note =
                Some(crate::i18n::t("드라이브 목록을 읽는 중…", "Reading the drives…").into());
            return;
        }
        self.places.tree_wanted = false;
        self.tree_note = Some(crate::i18n::t("다른 드라이브가 없음", "No other drives").into());
    }

    fn open_tree_drives_menu_now(&mut self) {
        self.tree_note = None;
        let current = self.tree.as_ref().and_then(|t| {
            self.drives
                .iter()
                .filter(|d| crate::platform::within(t.cursor(), &d.root))
                .max_by_key(|d| d.root.as_os_str().len())
                .map(|d| Row::Drive(d.clone()))
        });
        self.menu = Some(self.tree_drives_menu(String::new(), current.as_ref()));
    }

    pub(super) fn tree_drives_menu(&self, query: String, on: Option<&Row>) -> OpenMenu {
        #[cfg(test)]
        self.places.builds.set(self.places.builds.get() + 1);
        let mut drives = self.drives.clone();
        for d in drives.iter_mut().filter(|d| d.name.is_empty()) {
            if let Some(name) = self.places.names.get(&d.root) {
                d.name = name.clone();
            }
        }
        let rows = locations::drive_rows(&drives, &query);
        let notes = self.drive_notes(&rows);
        let base_title = crate::i18n::t("드라이브", "Drives");
        let title = if query.is_empty() {
            base_title.to_string()
        } else {
            format!("{base_title} /{query}{}", ui::CARET)
        };
        let cursor = on
            .and_then(|on| rows.iter().position(|r| same(r, on)))
            .unwrap_or(0);
        let hint = crate::i18n::t("글자를 치면 거르기", "Type to narrow");
        let labels = locations::labels(&rows, &[]);
        OpenMenu {
            menu: Menu::new(&title, labels, cursor)
                .with_notes(notes)
                .with_hint(Some(hint.to_string())),
            kind: MenuKind::TreeDrives { query, rows },
        }
    }

    /// Show the open list as things are now, narrowed by `query` (`None`: as
    /// before). `true` when it changed.
    pub(super) fn refresh_location_menu(&mut self, query: Option<String>) -> bool {
        let Some(open) = self.menu.as_ref() else {
            return false;
        };
        let new = match &open.kind {
            MenuKind::Location {
                panel,
                query: old,
                rows,
            } => {
                let query = query.unwrap_or_else(|| old.clone());
                self.location_menu(*panel, query, rows.get(open.menu.cursor))
            }
            MenuKind::TreeDrives { query: old, rows } => {
                let query = query.unwrap_or_else(|| old.clone());
                self.tree_drives_menu(query, rows.get(open.menu.cursor))
            }
            _ => return false,
        };
        let changed = new.menu != open.menu;
        self.menu = Some(new);
        changed
    }

    /// A key typed into the list narrows it. `true` when `key` was text.
    pub(super) fn location_menu_typed(&mut self, key: &KeyEvent) -> bool {
        let Some(query) = self.menu.as_ref().and_then(|m| match &m.kind {
            MenuKind::Location { query, .. } | MenuKind::TreeDrives { query, .. } => Some(query),
            _ => None,
        }) else {
            return false;
        };
        let mut query = query.clone();
        match key.code {
            KeyCode::Char(c)
                if !key.modifiers.intersects(
                    KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER,
                ) =>
            {
                query.push(c)
            }
            KeyCode::Backspace if !query.is_empty() => {
                query.pop();
            }
            _ => return false,
        }
        self.refresh_location_menu(Some(query));
        true
    }

    /// The cursor does not rest on the line between drives and servers.
    pub(super) fn step_over_rule(&mut self, before: usize) {
        let Some(open) = self.menu.as_mut() else {
            return;
        };
        let MenuKind::Location { rows, .. } = &open.kind else {
            return;
        };
        let at = open.menu.cursor;
        if rows.get(at) == Some(&Row::Rule) {
            // (the line is never first nor last)
            open.menu.cursor = if at > before { at + 1 } else { at - 1 };
        }
    }

    /// A read that has been too long under way is given up (its receiver is
    /// dropped, so its answer is never taken) and another one started.
    fn read_drive_list(&mut self) {
        let slow = self.drive_slow_after;
        let fresh = |(_, since): &(_, Instant)| since.elapsed() < slow;
        if self.places.list.as_ref().is_some_and(fresh) {
            return;
        }
        let Some(done) = Worker::start(&self.places.list_reads, MAX_READS) else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        let list = Arc::clone(&self.drive_source.list);
        let worker = std::thread::Builder::new().name("hdir-drives".into());
        let started = worker.spawn(move || {
            let drives = list();
            drop(done);
            let _ = tx.send(drives);
        });
        if started.is_ok() {
            self.places.list = Some((rx, Instant::now()));
        }
    }

    /// Forget a read of the ssh config under way.
    pub(super) fn drop_hosts_read(&mut self) {
        self.places.hosts = None;
    }

    /// Read the ssh config again, whatever read is under way.
    pub(super) fn read_hosts_anew(&mut self) {
        self.drop_hosts_read();
        self.read_hosts_again();
    }

    /// As [`App::read_drive_list`], for the ssh config.
    fn read_hosts_again(&mut self) {
        let slow = self.drive_slow_after;
        let fresh = |(_, since): &(_, Instant)| since.elapsed() < slow;
        if self.ssh_config_path.is_none() || self.places.hosts.as_ref().is_some_and(fresh) {
            return;
        }
        if let Some(rx) =
            Worker::start(&self.places.host_reads, MAX_READS).and_then(|w| self.reread_hosts(w))
        {
            self.places.hosts = Some((rx, Instant::now()));
        }
    }

    /// Ask every drive shown for its space, each on a thread of its own: one
    /// that hangs holds up no other. Those over a cap are asked as others
    /// answer or grow old.
    fn ask_drives(&mut self) {
        let threads = &mut self.places.threads;
        threads.retain(|_, (alive, _)| alive.strong_count() > 0);
        for drive in &self.drives {
            let root = &drive.root;
            if self.places.asking.contains_key(root)
                || self.places.info.contains_key(root)
                || self.places.threads.contains_key(root)
            {
                continue;
            }
            let slow = self.drive_slow_after;
            let threads = self.places.threads.values();
            if threads.filter(|(_, at)| at.elapsed() < slow).count() >= MAX_DRIVE_WORKERS
                || self.places.threads.len() >= MAX_DRIVE_THREADS
            {
                return;
            }
            let done = Arc::new(());
            let alive = Arc::downgrade(&done);
            self.places.asked += 1;
            let number = self.places.asked;
            let (tx, root) = (self.places.info_tx.clone(), root.clone());
            let ask = Arc::clone(&self.drive_source.info);
            let worker = std::thread::Builder::new().name("hdir-drive".into());
            let started = worker.spawn(move || {
                // a drive that panics still answers (with nothing)
                let info = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ask(&root)))
                    .unwrap_or_default();
                drop(done);
                let _ = tx.send((root, number, info));
            });
            if started.is_ok() {
                let now = Instant::now();
                let root = drive.root.clone();
                self.places.threads.insert(root.clone(), (alive, now));
                self.places.asking.insert(root, (number, now));
            }
        }
    }

    /// Take in what came for the list; `true` when the screen changed.
    pub(super) fn tick_locations(&mut self) -> bool {
        let open = matches!(
            self.menu.as_ref().map(|m| &m.kind),
            Some(MenuKind::Location { .. } | MenuKind::TreeDrives { .. })
        );
        let mut came = false;
        let mut list_finished = false;
        if let Some((rx, _)) = &self.places.list {
            match rx.try_recv() {
                Ok(drives) => {
                    self.places.list = None;
                    came = true;
                    list_finished = true;
                    if let Some(drives) = drives {
                        self.places.forget_gone(&drives);
                        self.drives = drives;
                    }
                    if open {
                        self.ask_drives();
                    }
                }
                Err(TryRecvError::Disconnected) => {
                    self.places.list = None;
                    list_finished = true;
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        let mut tree_changed = false;
        if list_finished && self.places.tree_wanted {
            self.places.tree_wanted = false;
            let ready = self.dispatch_context() == Some(Context::Tree)
                && self.tree.as_ref().is_some_and(|t| !t.search_active());
            if ready {
                if self.drives.len() >= 2 {
                    self.open_tree_drives_menu_now();
                    self.ask_drives();
                } else {
                    self.tree_note =
                        Some(crate::i18n::t("다른 드라이브가 없음", "No other drives").into());
                }
                tree_changed = true;
            }
        }
        if let Some((rx, _)) = &self.places.hosts {
            match rx.try_recv() {
                Ok(Part::Hosts(hosts, warnings)) => {
                    self.places.hosts = None;
                    came = true;
                    self.take_newer_hosts(hosts, warnings);
                }
                Ok(_) | Err(TryRecvError::Disconnected) => self.places.hosts = None,
                Err(TryRecvError::Empty) => {}
            }
        }
        while let Ok((root, number, info)) = self.places.info_rx.try_recv() {
            #[cfg(test)]
            {
                self.places.received += 1;
            }
            // (an answer about a drive that was gone since is not taken)
            if self.places.asking.get(&root).is_none_or(|a| a.0 != number) {
                continue;
            }
            came = true;
            self.places.asking.remove(&root);
            match &info.name {
                Some(name) => self.places.names.insert(root.clone(), name.clone()),
                // the card is gone, and its name with it
                None => self.places.names.remove(&root),
            };
            self.places.info.insert(root, info);
        }
        // a drive over a cap: a thread is free, or those asked grew old
        if open && self.places.list.is_none() {
            self.ask_drives();
        }
        // a row also changes with no answer: by the clock, or when asked
        let stale = |m: &OpenMenu| match &m.kind {
            MenuKind::Location { rows, .. } | MenuKind::TreeDrives { rows, .. } => {
                m.menu.notes != self.drive_notes(rows)
            }
            _ => false,
        };
        tree_changed
            || ((came || self.menu.as_ref().is_some_and(stale)) && self.refresh_location_menu(None))
    }
}
