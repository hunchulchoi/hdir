//! Aliases of the command line.

use super::*;

/// Whether `aliases.toml` in `dir` holds exactly `store`.
fn aliases_toml_now(dir: &Path, store: &crate::aliases::AliasStore) -> bool {
    std::fs::read_to_string(crate::aliases::aliases_file(dir))
        .is_ok_and(|t| t == crate::aliases::aliases_toml(store))
}

impl App {
    // ---- aliases ----

    /// Alt+A: the aliases popup.
    pub(super) fn open_aliases(&mut self) {
        self.status = None;
        self.alias_view = Some(crate::alias_view::AliasView::open(0));
    }

    pub(super) fn handle_alias_key(&mut self, key: KeyEvent) {
        let page = self.page_height.max(1);
        if self.alias_paste_drops(&key) {
            return;
        }
        let Some(view) = self.alias_view.as_ref() else {
            return;
        };
        let km = &self.settings.keymap;
        if view.form.is_none()
            && km.lookup(Context::Menu, &key).is_none()
            && km.lookup(Context::Panel, &key) != Some(Action::Aliases)
            && self.open_leader(&key, Context::Aliases)
        {
            return;
        }
        let Some(view) = self.alias_view.as_mut() else {
            return;
        };
        let in_form = view.form.is_some();
        let event = view.key(key, &mut self.aliases, &self.settings.keymap, page);
        self.alias_event(event, in_form);
    }

    /// An entry of the aliases' leader menu.
    pub(super) fn alias_action(&mut self, action: Action) {
        let Some(view) = self.alias_view.as_mut() else {
            return;
        };
        let event = view.act(action, &mut self.aliases);
        self.alias_event(event, false);
    }

    fn alias_event(&mut self, event: crate::alias_view::Event, in_form: bool) {
        use crate::alias_view::Event;
        match event {
            Event::None => {}
            Event::Close => self.alias_view = None,
            Event::Changed => {
                if in_form {
                    self.alias_saved_at = Some((self.mono)());
                }
                self.save_aliases();
            }
            Event::Delete(row) => self.ask_alias_delete(row),
            Event::Cmdline(text) => {
                // nothing runs: the command line only has the name typed
                self.alias_view = None;
                self.status = None;
                self.cmdline = Some(CmdLine::with_text(text));
            }
        }
    }

    /// A paste that fills the form ("gs⏎git status⏎d⏎...") goes on after the
    /// form saved: its remaining keys must not edit, delete or open the
    /// command line from the table. Same idea as the palette guard: a key
    /// within a few ms of the save, or read together with others (`burst`)
    /// shortly after it, was not typed by a person. Esc always gets through.
    fn alias_paste_drops(&mut self, key: &KeyEvent) -> bool {
        let Some(at) = self.alias_saved_at else {
            return false;
        };
        let since = (self.mono)().saturating_duration_since(at);
        let fresh = since < self.palette_paste_gap || (self.burst && since < self.palette_settle);
        if !fresh {
            self.alias_saved_at = None;
            return false;
        }
        let drops =
            key.code != KeyCode::Esc && self.alias_view.as_ref().is_some_and(|v| v.form.is_none());
        if drops {
            // each dropped key pushes the end out: a long paste stays dropped
            self.alias_saved_at = Some((self.mono)());
        }
        drops
    }

    /// Delete asks first; Cancel is the highlighted answer.
    fn ask_alias_delete(&mut self, row: usize) {
        let Some(entry) = self.aliases.entries().get(row).cloned() else {
            return;
        };
        let name = crate::search_view::clean(&entry.name);
        let cmd = crate::search_view::clean(&entry.cmd);
        let message = vec![
            crate::tr!(
                "별칭 '{name}'을(를) 삭제할까요?",
                "Delete the alias '{name}'?"
            ),
            format!("= {cmd}"),
        ];
        self.dialog = Some((
            Dialog::danger_choice(
                crate::i18n::t("별칭 삭제", "Delete alias"),
                message,
                crate::i18n::t("삭제", "Delete"),
                crate::i18n::t("취소", "Cancel"),
            )
            .reflow(),
            PendingAction::AliasDelete { name: entry.name },
        ));
    }

    /// The `삭제` answer: the alias is found by name (the list may have moved).
    pub(super) fn delete_alias(&mut self, name: &str) {
        let Some(row) = self.aliases.entries().iter().position(|e| e.name == name) else {
            return;
        };
        self.aliases.remove(row);
        if let Some(v) = self.alias_view.as_mut() {
            v.clamp(self.aliases.entries().len());
        }
        self.save_aliases();
        if self.status.is_none() {
            self.status = Some(crate::tr!("별칭을 삭제함: {name}", "Alias deleted: {name}"));
        }
    }

    /// Write `aliases.toml` and the three shell files off the UI thread; the
    /// newest list wins and only a failure is reported.
    pub(super) fn save_aliases(&mut self) {
        if self.aliases_wait() {
            return;
        }
        if self.config_dir.is_none() {
            self.status = Some(
                crate::i18n::t(
                    "설정 폴더를 알 수 없어 별칭을 저장하지 못함",
                    "Aliases not saved: config folder unknown",
                )
                .into(),
            );
            return;
        }
        self.queue_alias_job(true);
    }

    /// Refresh the shell scripts that differ from `aliases.toml` (read again
    /// by the worker when the job runs).
    pub fn queue_alias_regen(&mut self) {
        self.queue_alias_job(false);
    }

    /// Hand the aliases to the worker: `write` saves `aliases.toml` too, else
    /// only the shell files that differ from it are regenerated.
    fn queue_alias_job(&mut self, write: bool) {
        let Some(dir) = self.config_dir.clone() else {
            return;
        };
        if self.alias_saver.is_none() {
            let (tx, rx) = mpsc::channel::<AliasJob>();
            let report = self.spawn_tx.clone();
            let pending = Arc::clone(&self.alias_pending);
            let backup = Arc::clone(&self.alias_backup);
            let known = Arc::clone(&self.alias_known);
            let started = std::thread::Builder::new()
                .name("hdir-aliases".into())
                .spawn(move || {
                    while let Ok(mut job) = rx.recv() {
                        let mut taken = 1;
                        if !job.write {
                            if let Err(e) = crate::aliases::regenerate_from_disk(&job.dir) {
                                let _ = report.send(crate::tr!(
                                    "별칭 스크립트 갱신 실패: {e}",
                                    "Aliases scripts not updated: {e}"
                                ));
                            }
                            pending.fetch_sub(taken, Ordering::SeqCst);
                            continue;
                        }
                        while let Ok(newer) = rx.try_recv() {
                            job = newer;
                            taken += 1;
                        }
                        // a file that could not be read, or that another
                        // window changed, is copied aside before this save
                        // replaces it; no copy, no save
                        let broken = backup.swap(false, Ordering::SeqCst);
                        let seen = known.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        match crate::aliases::keep_before_save(&job.dir, seen.as_deref(), broken) {
                            Ok(Some(crate::aliases::Kept::Broken(name))) => {
                                let _ = report.send(crate::tr!(
                                    "별칭 파일을 읽지 못해 {name}으로 보관함",
                                    "aliases.toml could not be read; kept as {name}"
                                ));
                            }
                            Ok(Some(crate::aliases::Kept::Changed(name))) => {
                                let _ = report.send(crate::tr!(
                                    "다른 hdir 창이 바꾼 별칭 파일을 {name}으로 보관함",
                                    "aliases.toml was changed by another window; kept as {name}"
                                ));
                            }
                            Ok(None) => {}
                            Err(e) => {
                                backup.store(true, Ordering::SeqCst);
                                let _ = report.send(crate::tr!(
                                    "별칭을 저장하지 않음: 기존 파일을 보관할 수 없음 ({e})",
                                    "Aliases not saved: the existing file could not be kept ({e})"
                                ));
                                pending.fetch_sub(taken, Ordering::SeqCst);
                                continue;
                            }
                        }
                        // a few tries: on Windows a reader can briefly
                        // block replacing a file
                        let mut last = Ok(());
                        for attempt in 0..crate::aliases::SAVE_ATTEMPTS {
                            while let Ok(newer) = rx.try_recv() {
                                job = newer;
                                taken += 1;
                            }
                            last = crate::aliases::save_and_export(&job.dir, &job.store);
                            if last.is_ok() {
                                *known.lock().unwrap_or_else(|e| e.into_inner()) =
                                    Some(crate::aliases::aliases_toml(&job.store));
                                break;
                            }
                            if attempt + 1 < crate::aliases::SAVE_ATTEMPTS {
                                std::thread::sleep(crate::aliases::retry_pause(attempt));
                            }
                        }
                        if let Err(e) = last {
                            // aliases.toml is written first: when only a
                            // shell file failed, it still holds this list
                            if aliases_toml_now(&job.dir, &job.store) {
                                *known.lock().unwrap_or_else(|e| e.into_inner()) =
                                    Some(crate::aliases::aliases_toml(&job.store));
                            }
                            let _ = report
                                .send(crate::tr!("별칭 저장 실패: {e}", "Aliases not saved: {e}"));
                        }
                        pending.fetch_sub(taken, Ordering::SeqCst);
                    }
                });
            match started {
                Ok(_) => self.alias_saver = Some(tx),
                Err(e) => {
                    self.status = Some(crate::tr!("별칭 저장 실패: {e}", "Aliases not saved: {e}"));
                    return;
                }
            }
        }
        if let Some(tx) = &self.alias_saver {
            self.alias_pending.fetch_add(1, Ordering::SeqCst);
            let job = AliasJob {
                dir,
                store: self.aliases.clone(),
                write,
            };
            if tx.send(job).is_err() {
                self.alias_pending.fetch_sub(1, Ordering::SeqCst);
            }
        }
    }

    /// Wait (at most `max`) for aliases saves still in flight, before the
    /// program ends. `false` when some did not finish.
    pub fn flush_aliases(&mut self, max: std::time::Duration) -> bool {
        let start = std::time::Instant::now();
        if !self.wait_for_file(start + max, start_glue::Start::aliases_held) {
            return false;
        }
        while self.alias_pending.load(Ordering::SeqCst) > 0 {
            if start.elapsed() >= max {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        true
    }

    /// What the alias commands see of the panels: the values for `{file}`,
    /// `{sel}`, `{dir}`, `{other}` and `{name}`. Real names only; a name
    /// that is not Unicode is a value that cannot be used.
    pub(super) fn alias_context(&self) -> crate::aliases::ExpandContext {
        use crate::aliases::{ExpandContext, Slot};
        let active = self.active_panel();
        let other = self.other_panel();
        let quote = crate::aliases::quote_for(
            active.location.is_remote(),
            cmdline::shell_kind(&self.shell_path),
        );
        // an archive has no files on disk and no folder to run in
        let on_disk = !active.location.is_archive();
        let entry = active
            .current()
            .filter(|e| on_disk && e.kind != EntryKind::Parent);
        let file = entry.map_or(Slot::Missing, |e| Slot::from_os(&e.os_name));
        let name = entry.map_or(Slot::Missing, |e| {
            Slot::from_os(Path::new(&e.os_name).file_stem().unwrap_or(&e.os_name))
        });
        let selected = if on_disk {
            active
                .entries
                .iter()
                .filter(|e| e.kind != EntryKind::Parent && active.selected.contains(&e.os_name))
                .map(|e| Slot::from_os(&e.os_name))
                .collect()
        } else {
            Vec::new()
        };
        let shown = |p: &Panel| Slot::from_os(crate::platform::shown_path(&p.cwd).as_os_str());
        let dir = if on_disk {
            shown(active)
        } else {
            Slot::Missing
        };
        // the other folder only where it is the same place (this computer,
        // or the same server): anything else is not a path of this shell
        let same_place = matches!(active.location, Location::Local | Location::Remote(_))
            && active.location == other.location;
        let other = if same_place {
            shown(other)
        } else {
            Slot::Missing
        };
        ExpandContext {
            file,
            selected,
            dir,
            other,
            name,
            quote,
        }
    }
}
