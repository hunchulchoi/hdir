//! Alt+F1/F2 and the drives-and-servers key (HDIR-306): the list opens at
//! once with what is known, and the mounts, `~/.ssh/config` and each drive's
//! space are read again on workers.

use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};

use super::*;
use crate::drives::{Drive, Info};
use crate::locations::{self, Row};
use crate::start_files::Part;

/// What is being read for the list, and what has come.
pub(super) struct Places {
    /// The one read of the mount table under way.
    list: Option<(Receiver<Option<Vec<Drive>>>, Instant)>,
    /// The one read of the ssh config under way.
    hosts: Option<Receiver<Part>>,
    info_tx: Sender<(PathBuf, Info)>,
    info_rx: Receiver<(PathBuf, Info)>,
    /// Drives asked that have not answered, and since when. A drive is never
    /// asked twice at once: a dead one holds one thread, however often the
    /// list is opened.
    asking: HashMap<PathBuf, Instant>,
    /// The answers of this opening of the list.
    info: HashMap<PathBuf, Info>,
    /// Volume names asked for (Windows): kept, a volume keeps its name.
    names: HashMap<PathBuf, String>,
}

impl Default for Places {
    fn default() -> Self {
        let (info_tx, info_rx) = mpsc::channel();
        Places {
            list: None,
            hosts: None,
            info_tx,
            info_rx,
            asking: HashMap::new(),
            info: HashMap::new(),
            names: HashMap::new(),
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

impl App {
    /// Choose local, a drive or a server for panel `idx`.
    pub(super) fn open_location_menu(&mut self, idx: usize) {
        // (the space shown is of now)
        self.places.info.clear();
        self.status = None;
        self.menu = Some(self.location_menu(idx, String::new(), None));
        self.read_drive_list();
        self.read_hosts_again();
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
        let notes = rows
            .iter()
            .map(|r| match r {
                Row::Drive(d) => {
                    let slow = self.drive_slow_after;
                    let asked = self.places.asking.get(&d.root);
                    // (one not asked yet is, once the mounts are read: that
                    // too can be slow)
                    let list = self.places.list.as_ref().map(|(_, since)| since);
                    let since = asked.or(list);
                    let pending = since.is_none_or(|at| at.elapsed() < slow)
                        && !self.places.info.contains_key(&d.root);
                    locations::space_text(self.places.info.get(&d.root), pending)
                }
                _ => String::new(),
            })
            .collect();
        let side = if panel == 0 {
            crate::i18n::t("왼쪽 패널", "Left panel")
        } else {
            crate::i18n::t("오른쪽 패널", "Right panel")
        };
        let title = if query.is_empty() {
            side.to_string()
        } else {
            format!("{side} /{query}")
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

    /// Show the open list as things are now, narrowed by `query` (`None`: as
    /// before). `true` when it changed.
    pub(super) fn refresh_location_menu(&mut self, query: Option<String>) -> bool {
        let Some(OpenMenu {
            menu,
            kind:
                MenuKind::Location {
                    panel,
                    query: old,
                    rows,
                },
        }) = self.menu.as_ref()
        else {
            return false;
        };
        let query = query.unwrap_or_else(|| old.clone());
        let new = self.location_menu(*panel, query, rows.get(menu.cursor));
        let changed = new.menu != *menu;
        self.menu = Some(new);
        changed
    }

    /// A key typed into the list narrows it. `true` when `key` was text.
    pub(super) fn location_menu_typed(&mut self, key: &KeyEvent) -> bool {
        let Some(MenuKind::Location { query, .. }) = self.menu.as_ref().map(|m| &m.kind) else {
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

    fn read_drive_list(&mut self) {
        if self.places.list.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let list = Arc::clone(&self.drive_source.list);
        let worker = std::thread::Builder::new().name("hdir-drives".into());
        let started = worker.spawn(move || {
            let _ = tx.send(list());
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

    fn read_hosts_again(&mut self) {
        if self.places.hosts.is_none() && self.ssh_config_path.is_some() {
            self.places.hosts = self.reread_hosts();
        }
    }

    /// Ask every drive shown for its space, each on a thread of its own: one
    /// that hangs holds up no other.
    fn ask_drives(&mut self) {
        for drive in &self.drives {
            if self.places.asking.contains_key(&drive.root) {
                continue;
            }
            let (tx, root) = (self.places.info_tx.clone(), drive.root.clone());
            let ask = Arc::clone(&self.drive_source.info);
            let worker = std::thread::Builder::new().name("hdir-drive".into());
            let started = worker.spawn(move || {
                let info = ask(&root);
                let _ = tx.send((root, info));
            });
            if started.is_ok() {
                self.places
                    .asking
                    .insert(drive.root.clone(), Instant::now());
            }
        }
    }

    /// Take in what came for the list; `true` when the screen changed.
    pub(super) fn tick_locations(&mut self) -> bool {
        let open = matches!(
            self.menu.as_ref().map(|m| &m.kind),
            Some(MenuKind::Location { .. })
        );
        let mut came = false;
        if let Some((rx, _)) = &self.places.list {
            match rx.try_recv() {
                Ok(drives) => {
                    self.places.list = None;
                    came = true;
                    if let Some(drives) = drives {
                        self.drives = drives;
                    }
                    if open {
                        self.ask_drives();
                    }
                }
                Err(TryRecvError::Disconnected) => self.places.list = None,
                Err(TryRecvError::Empty) => {}
            }
        }
        while let Some(rx) = &self.places.hosts {
            match rx.try_recv() {
                Ok(Part::Hosts(hosts, warnings)) => {
                    came = true;
                    self.take_hosts(hosts, warnings);
                }
                Ok(_) => {}
                Err(TryRecvError::Disconnected) => self.places.hosts = None,
                Err(TryRecvError::Empty) => break,
            }
        }
        while let Ok((root, info)) = self.places.info_rx.try_recv() {
            came = true;
            self.places.asking.remove(&root);
            if let Some(name) = &info.name {
                self.places.names.insert(root.clone(), name.clone());
            }
            self.places.info.insert(root, info);
        }
        // (what is still waited for turns from pending to slow by the clock)
        let waiting = !self.places.asking.is_empty() || self.places.list.is_some();
        (came || waiting) && self.refresh_location_menu(None)
    }
}
