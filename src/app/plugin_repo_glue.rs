//! The plugin registry in the app (HDIR-490): the daily look, `r`, `i`, `u`
//! and `d` of the plugin window, and their questions. One worker at a time does
//! whatever writes; what it does is `plugin::catalog` and `plugin::install`.

use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};

use super::*;
use crate::fail_box::Failure;
use crate::i18n::t;
use crate::net_fails::NetFails;
use crate::plugin::catalog::{self, Applied, Confirmed, DAY, Looked, Order, Row, Source, Trigger};
use crate::plugin::install::{self, DataFolder, Removal, Removed};
use crate::plugin::{registry, root};
use crate::plugin_view::Told;

enum Worker {
    Look(Trigger, Receiver<Looked>),
    Apply(String, Receiver<Applied>),
    /// What a removal would do is looked up (it hashes the folder).
    Plan(String, Receiver<Result<Removal, String>>),
    Remove(String, Receiver<Result<Removed, String>>),
}

#[derive(Default)]
pub(super) struct State {
    /// `None`: nothing is asked of a registry (tests).
    source: Option<Source>,
    /// The settings had not come when this started: as the version check,
    /// hdir does not look by itself for the whole session.
    started_blind: bool,
    worker: Option<Worker>,
    /// When the daily look is due; `None`: a worker has to find out.
    next_due: Option<u64>,
    /// An update that found edited files and waits to ask.
    ask: Option<Box<Confirmed>>,
    /// A removal that was looked up and waits to ask.
    ask_removal: Option<Box<Removal>>,
    /// What mending after a kill had to say, not told yet.
    mended: Arc<Mutex<Vec<String>>>,
}

impl App {
    pub(crate) fn enable_plugin_registry(&mut self, source: Source) {
        self.plugin_repo.started_blind = self.starts_blind();
        self.plugin_repo.source = Some(source);
    }

    /// For a plugin window that is being opened.
    pub(super) fn plugin_registry_source(&self) -> Option<Source> {
        self.plugin_repo.source.clone()
    }

    #[cfg(test)]
    pub(super) fn plugin_repo_busy(&self) -> bool {
        self.plugin_repo.worker.is_some()
    }

    /// What the window draws and refuses by. True when that changed.
    pub(super) fn tell_plugin_registry(&mut self) -> bool {
        let writing = match &self.plugin_repo.worker {
            Some(Worker::Apply(name, _)) => Some(name.clone()),
            _ => None,
        };
        let told = Told {
            offline: self.settings.offline,
            checking: matches!(self.plugin_repo.worker, Some(Worker::Look(..))),
            others: (self.settings.plugins.registries.iter())
                .map(|r| r.name.clone())
                .collect(),
            writing,
            removing: match &self.plugin_repo.worker {
                Some(Worker::Remove(name, _)) => Some(name.clone()),
                _ => None,
            },
        };
        self.plugin.as_mut().is_some_and(|p| p.tell(told))
    }

    fn repo_counter(&self) -> NetFails {
        NetFails::new(self.net_fails_file(), false)
    }

    /// Look at the registry on a worker, unless one is at work. Nothing in
    /// the offline mode, and by itself nothing when the config says so.
    pub(super) fn look_at_registry(&mut self, trigger: Trigger) {
        let by_itself = trigger != Trigger::Press;
        if self.starts_blind() {
            // (`offline_mode` is not known either)
            if !by_itself {
                self.status = Some(unread_msg());
            }
            return;
        }
        if self.settings.offline || (by_itself && !self.settings.plugins.check_updates) {
            return;
        }
        let now = self.unix_now();
        let fails = self.repo_counter();
        let (Some(source), Some(config)) = (&self.plugin_repo.source, &self.config_dir) else {
            return;
        };
        // root in a user's folder remembers nothing, and would ask every time
        if trigger == Trigger::Daily && root::in_users_folder(config) {
            self.plugin_repo.next_due = Some(now.saturating_add(DAY));
            return;
        }
        if by_itself && (!source.by_itself || self.plugin_repo.started_blind) {
            return;
        }
        if self.plugin_repo.worker.is_some() {
            if !by_itself {
                self.status = Some(busy_msg());
            }
            return;
        }
        let (source, config) = (source.clone(), config.clone());
        let alive = Arc::clone(&self.list_readers);
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("hdir-plugins".into())
            .spawn(move || {
                let _alive = alive;
                let _ = tx.send(catalog::look(&source, &config, false, trigger, &fails, now));
            });
        // without a thread the receiver reports it on the next tick
        drop(spawned);
        self.plugin_repo.worker = Some(Worker::Look(trigger, rx));
    }

    fn write_plugin(&mut self, order: Order) {
        if self.starts_blind() {
            self.status = Some(unread_msg());
            return;
        }
        if self.settings.offline {
            return;
        }
        let now = self.unix_now();
        let fails = self.repo_counter();
        let (Some(source), Some(config)) = (&self.plugin_repo.source, &self.config_dir) else {
            return;
        };
        if self.plugin_repo.worker.is_some() {
            self.status = Some(busy_msg());
            return;
        }
        // (checked here again: an action may have begun under a question)
        let dir = install::plugin_dir(config, &order.name);
        if self.plugin_acts.holds(&dir) {
            self.status = Some(running_msg(&order.name));
            return;
        }
        // (a question may come after the plugin was opened)
        if self.plugin.as_ref().is_some_and(|p| p.opened(&dir)) {
            self.status = Some(open_msg(&order.name));
            return;
        }
        let (source, config) = (source.clone(), config.clone());
        let alive = Arc::clone(&self.list_readers);
        let name = order.name.clone();
        let mended = Arc::clone(&self.plugin_repo.mended);
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("hdir-plugins".into())
            .spawn(move || {
                let _alive = alive;
                mend(&config, &mended);
                let _ = tx.send(catalog::apply(&source, &config, false, &order, &fails, now));
            });
        drop(spawned);
        self.plugin_repo.worker = Some(Worker::Apply(name, rx));
        // (at once: the plugin is not to be opened from here on)
        self.tell_plugin_registry();
        self.status = Some(t("플러그인 받는 중…", "Fetching the plugin…").into());
    }

    /// `u` of the window.
    pub(super) fn update_plugin(&mut self, name: String) {
        self.write_plugin(Order {
            name,
            install: None,
            overwrite: None,
        });
    }

    /// `i` of the window: ask first. Cancel is where a bare Enter goes.
    pub(super) fn ask_plugin_install(&mut self, row: Row) {
        let Some(config) = &self.config_dir else {
            return;
        };
        if let Err(why) = root::refusal(config) {
            self.status = Some(why);
            return;
        }
        let name = row.name.clone();
        let version = row.available.clone().unwrap_or_default();
        let dir = install::plugin_dir(config, &name);
        let dir = crate::search_view::escaped(&dir.to_string_lossy());
        let title = &row.title;
        let source = registry::SOURCE;
        let mut message = vec![
            format!("{name} {version} · {title}"),
            crate::tr!("저장소: {source}", "Registry: {source}"),
            crate::tr!("넣는 곳: {dir}", "Into: {dir}"),
        ];
        if !row.needs.is_empty() {
            let needs = row.needs.join(", ");
            message.push(crate::tr!("필요한 프로그램: {needs}", "Needs: {needs}"));
        }
        message.push(
            t(
                "플러그인은 내 권한으로 도는 프로그램이고 hdir는 가두지 않습니다.",
                "A plugin is a program that runs as you; hdir does not confine it.",
            )
            .into(),
        );
        message.push(
            t(
                "설치는 아무것도 실행하지 않고, 처음 열 때 명령을 보이고 묻습니다.",
                "Installing runs nothing; hdir shows the commands and asks at the first run.",
            )
            .into(),
        );
        let options = [t("설치", "Install"), t("취소", "Cancel")];
        let dialog = Dialog::choice_with_default(
            t("플러그인 설치", "Install a plugin"),
            message,
            options.map(String::from).to_vec(),
            1,
        );
        let action = PendingAction::PluginInstall(Box::new(row));
        self.open_repo_question(dialog, action);
    }

    /// Why `d` does nothing now for the plugin of this name.
    fn removal_refused(&self, name: &str) -> Option<String> {
        let dir = install::plugin_dir(self.config_dir.as_ref()?, name);
        if self.plugin_repo.worker.is_some() {
            Some(busy_msg())
        } else if self.plugin_acts.holds(&dir) {
            Some(crate::tr!(
                "{name}: 그 플러그인의 명령이 도는 중이라 제거하지 않음",
                "{name}: a command of the plugin runs, not removed"
            ))
        } else if self.plugin.as_ref().is_some_and(|p| p.opened(&dir)) {
            Some(crate::tr!(
                "{name}: 열려 있어 제거하지 않음 (목록에서 다시)",
                "{name}: it is open, not removed (again from the list)"
            ))
        } else {
            None
        }
    }

    /// Run `work` on a thread that quitting waits for.
    fn plugin_job<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Receiver<T> {
        let alive = Arc::clone(&self.list_readers);
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("hdir-plugins".into())
            .spawn(move || {
                let _alive = alive;
                let _ = tx.send(work());
            });
        // without a thread the receiver reports it on the next tick
        drop(spawned);
        rx
    }

    /// `d` of the window: look what there is to remove, then ask.
    pub(super) fn plan_plugin_removal(&mut self, name: String) {
        let Some(config) = self.config_dir.clone() else {
            return;
        };
        if let Some(why) = self.removal_refused(&name) {
            self.status = Some(why);
            return;
        }
        let plugin = name.clone();
        let mended = Arc::clone(&self.plugin_repo.mended);
        let rx = self.plugin_job(move || {
            mend(&config, &mended);
            install::plan_remove(&config, &plugin)
        });
        self.plugin_repo.worker = Some(Worker::Plan(name, rx));
    }

    /// Cancel is where a bare Enter goes.
    fn ask_plugin_removal(&mut self, asked: Box<Removal>) {
        let name = &asked.name;
        let path = |p: &std::path::Path| crate::search_view::escaped(&p.to_string_lossy());
        let dir = path(&asked.dir);
        let mut message = vec![format!("{name}: {dir}")];
        message.push(match asked.keeps {
            false => t(
                "설치한 그대로라 폴더를 지웁니다.",
                "It is as installed: the folder is deleted.",
            )
            .into(),
            true => t(
                "직접 고쳤거나 직접 넣은 것이라 지우지 않고 plugin-staging으로 옮겨 둡니다.",
                "It is edited or your own: not deleted, moved aside into plugin-staging.",
            )
            .into(),
        });
        let mut options = vec![t("제거", "Remove")];
        if let Some(data) = &asked.data {
            let data = path(data);
            message.push(crate::tr!(
                "자료 폴더(자료까지 고르지 않으면 남음): {data}",
                "Data folder (stays unless removed with it): {data}"
            ));
            options.push(t("자료까지 제거", "Remove with data"));
        }
        options.push(t("취소", "Cancel"));
        let cancel = options.len() - 1;
        let dialog = Dialog::choice_with_default(
            t("플러그인 제거", "Remove a plugin"),
            message,
            options.into_iter().map(String::from).collect(),
            cancel,
        );
        self.open_repo_question(dialog, PendingAction::PluginRemove(asked));
    }

    pub(super) fn answer_plugin_removal(&mut self, asked: Removal, answer: DialogResult) {
        match answer {
            DialogResult::Chosen(0) => self.remove_plugin(asked.name, false),
            DialogResult::Chosen(1) if asked.data.is_some() => self.ask_data_removal(asked),
            _ => {}
        }
    }

    /// Nothing brings the data back: asked for by itself, in red.
    fn ask_data_removal(&mut self, asked: Removal) {
        let name = &asked.name;
        let data = asked.data.iter();
        let data = data.map(|d| crate::search_view::escaped(&d.to_string_lossy()));
        let mut message = vec![crate::tr!(
            "{name}: 플러그인이 모아 둔 자료도 지웁니다. 되돌릴 수 없음",
            "{name}: what the plugin has stored is deleted too, for good"
        )];
        message.extend(data);
        let dialog = Dialog::danger_choice(
            t("플러그인과 자료 제거", "Remove a plugin and its data"),
            message,
            t("자료까지 제거", "Remove with data"),
            t("취소", "Cancel"),
        );
        self.open_repo_question(dialog, PendingAction::PluginRemoveData(asked.name));
    }

    pub(super) fn answer_data_removal(&mut self, name: String, yes: bool) {
        if yes {
            self.remove_plugin(name, true);
        }
    }

    fn remove_plugin(&mut self, name: String, with_data: bool) {
        let Some(config) = self.config_dir.clone() else {
            return;
        };
        // (checked here again: much may have happened under a question)
        if let Some(why) = self.removal_refused(&name) {
            self.status = Some(why);
            return;
        }
        let plugin = name.clone();
        let mended = Arc::clone(&self.plugin_repo.mended);
        let rx = self.plugin_job(move || {
            mend(&config, &mended);
            install::remove(&config, &plugin, with_data)
        });
        self.plugin_repo.worker = Some(Worker::Remove(name, rx));
        // (at once: the plugin is not to be opened from here on)
        self.tell_plugin_registry();
        self.status = Some(t("플러그인 제거 중…", "Removing the plugin…").into());
    }

    fn take_removed(&mut self, name: &str, done: Result<Removed, String>) {
        match done {
            Ok(done) => self.status = Some(removed_msg(name, &done)),
            Err(why) => self.removal_failed(why),
        }
        if let Some(pane) = self.plugin.as_mut() {
            pane.rescan();
        }
    }

    fn removal_failed(&mut self, why: String) {
        self.record_failure(&Failure::new(
            t("플러그인 제거 실패", "A plugin was not removed"),
            registry::SOURCE.to_string(),
            vec![why.clone()],
        ));
        self.status = why.lines().next().map(str::to_string);
    }

    /// The red question before the user's changes are thrown away.
    fn ask_plugin_overwrite(&mut self, asked: Box<Confirmed>) {
        let name = asked.name.clone();
        let files: Vec<String> = asked
            .files
            .keys()
            .map(|f| crate::plugin::drawable(f))
            .collect();
        let version = crate::plugin::drawable(&asked.version);
        let mut message = vec![crate::tr!(
            "{name} {version}: 직접 고친 파일이 있음",
            "{name} {version}: you changed these files"
        )];
        message.extend(files.iter().take(8).map(|f| format!("  {f}")));
        if files.len() > 8 {
            let more = files.len() - 8;
            message.push(crate::tr!("  … 외 {more}개", "  … and {more} more"));
        }
        if asked.more {
            message.push(install::more_than_looked_at());
        }
        message.push(
            t(
                "업데이트하면 고친 것이 사라집니다.",
                "Updating throws your changes away.",
            )
            .into(),
        );
        let dialog = Dialog::danger_choice(
            t("플러그인 업데이트", "Update a plugin"),
            message,
            t("업데이트", "Update"),
            t("취소", "Cancel"),
        );
        self.open_repo_question(dialog, PendingAction::PluginOverwrite(asked));
    }

    fn open_repo_question(&mut self, dialog: Dialog, action: PendingAction) {
        // no letter of a button presses it, and what was typed ahead does not
        let mut dialog = dialog.yes_by_y().guarded(dialog::ALIAS_SETTLE_MS);
        dialog.note_key(self.mono_ms());
        self.status = None;
        self.dialog = Some((dialog, action));
        self.guard_new_question(KeyCode::Enter);
        self.palette_guard_until = Some(Instant::now() + self.palette_settle);
    }

    pub(super) fn answer_plugin_install(&mut self, row: Row, yes: bool) {
        if yes {
            self.write_plugin(Order {
                name: row.name,
                install: Some(row.hashes),
                overwrite: None,
            });
        }
    }

    pub(super) fn answer_plugin_overwrite(&mut self, asked: Box<Confirmed>, yes: bool) {
        if yes {
            self.write_plugin(Order {
                name: asked.name.clone(),
                install: None,
                overwrite: Some(asked),
            });
        }
    }

    pub(super) fn tick_plugin_repo(&mut self) -> bool {
        let mut changed = self.tell_plugin_registry();
        match self.plugin_repo.worker.take() {
            Some(Worker::Look(trigger, rx)) => match rx.try_recv() {
                Ok(looked) => {
                    self.take_look(trigger, looked);
                    changed = true;
                }
                Err(TryRecvError::Empty) => {
                    self.plugin_repo.worker = Some(Worker::Look(trigger, rx));
                }
                Err(TryRecvError::Disconnected) => {
                    self.plugin_repo.next_due =
                        Some(self.unix_now().saturating_add(catalog::RETRY));
                    changed = true;
                }
            },
            Some(Worker::Apply(name, rx)) => match rx.try_recv() {
                Ok(done) => {
                    self.take_applied(done);
                    changed = true;
                }
                Err(TryRecvError::Empty) => {
                    self.plugin_repo.worker = Some(Worker::Apply(name, rx));
                }
                Err(TryRecvError::Disconnected) => {
                    self.status = Some(crate::tr!(
                        "{name}: 설치하거나 업데이트하지 못함",
                        "{name}: could not be installed or updated"
                    ));
                    changed = true;
                }
            },
            Some(Worker::Plan(name, rx)) => match rx.try_recv() {
                Ok(planned) => {
                    match planned {
                        Ok(removal) => self.plugin_repo.ask_removal = Some(Box::new(removal)),
                        Err(why) => self.status = Some(why),
                    }
                    changed = true;
                }
                Err(TryRecvError::Empty) => {
                    self.plugin_repo.worker = Some(Worker::Plan(name, rx));
                }
                Err(TryRecvError::Disconnected) => {
                    self.status = Some(unremoved_msg(&name));
                    changed = true;
                }
            },
            Some(Worker::Remove(name, rx)) => match rx.try_recv() {
                Ok(done) => {
                    self.take_removed(&name, done);
                    changed = true;
                }
                Err(TryRecvError::Empty) => {
                    self.plugin_repo.worker = Some(Worker::Remove(name, rx));
                }
                Err(TryRecvError::Disconnected) => {
                    self.status = Some(unremoved_msg(&name));
                    changed = true;
                }
            },
            None => self.look_daily(),
        }
        if self.plugin_repo.ask_removal.is_some() {
            // (a window that was closed asks nothing)
            if self.plugin.is_none() {
                self.plugin_repo.ask_removal = None;
            } else if self.plugin_may_ask()
                && let Some(asked) = self.plugin_repo.ask_removal.take()
            {
                self.ask_plugin_removal(asked);
                changed = true;
            }
        }
        if self.plugin_repo.ask.is_some() {
            if self.plugin.is_none() {
                if let Some(asked) = self.plugin_repo.ask.take() {
                    let name = &asked.name;
                    self.status = Some(crate::tr!(
                        "{name}: 직접 고친 파일이 있어 업데이트하지 않음",
                        "{name}: you changed its files, not updated"
                    ));
                    changed = true;
                }
            } else if self.plugin_may_ask()
                && let Some(asked) = self.plugin_repo.ask.take()
            {
                self.ask_plugin_overwrite(asked);
                changed = true;
            }
        }
        changed | self.tell_mended()
    }

    /// After what the worker did and asks, not to be written over by it.
    fn tell_mended(&mut self) -> bool {
        let repo = &self.plugin_repo;
        if repo.worker.is_some() || repo.ask.is_some() || repo.ask_removal.is_some() {
            return false;
        }
        let Ok(mut mended) = repo.mended.lock() else {
            return false;
        };
        if mended.is_empty() {
            return false;
        }
        let mut said: Vec<String> = self.status.take().into_iter().collect();
        said.append(&mut mended);
        self.status = Some(said.join(" · "));
        true
    }

    fn look_daily(&mut self) {
        if !self.running || self.plugin_repo.source.is_none() {
            return;
        }
        let now = self.unix_now();
        // further off than a day: the clock went back
        let due = (self.plugin_repo.next_due).is_none_or(|due| now >= due || due - now > DAY);
        if due {
            self.look_at_registry(Trigger::Daily);
        }
    }

    fn take_look(&mut self, trigger: Trigger, looked: Looked) {
        // (a look for the window says nothing of when the daily one is due)
        let now = self.unix_now();
        self.plugin_repo.next_due = Some(looked.next_due.max(now.saturating_add(1)));
        let by_hand = trigger == Trigger::Press;
        match looked.tried {
            None => return,
            Some(Ok(())) => {
                self.withdraw_offline_offer();
                if by_hand {
                    self.status = Some(t("저장소를 확인함", "Looked at the registry").into());
                }
            }
            Some(Err(why)) => {
                if by_hand {
                    self.status = Some(crate::tr!(
                        "저장소를 볼 수 없음: {why}",
                        "Cannot see the registry: {why}"
                    ));
                } else {
                    self.offer_offline_mode(looked.offer);
                }
            }
        }
        if !looked.withdrawn.is_empty() {
            let names = looked.withdrawn.join(", ");
            self.status = Some(crate::tr!(
                "철회된 플러그인이 설치되어 있음: {names}",
                "An installed plugin was withdrawn: {names}"
            ));
        }
        if let Some(pane) = self.plugin.as_mut() {
            pane.rescan();
        }
    }

    fn take_applied(&mut self, done: Applied) {
        let said = |name: &str, what: String, warnings: &[String]| match warnings.first() {
            Some(warning) => format!("{name}: {warning}"),
            None => what,
        };
        match done {
            Applied::Installed {
                name,
                version,
                warnings,
            } => {
                self.withdraw_offline_offer();
                let what = crate::tr!(
                    "{name} {version} 넣음: 처음 열 때 명령을 보이고 묻습니다",
                    "Installed {name} {version}: hdir asks before it runs"
                );
                self.status = Some(said(&name, what, &warnings));
            }
            Applied::Updated {
                name,
                version,
                warnings,
            } => {
                self.withdraw_offline_offer();
                let what = crate::tr!(
                    "{name} {version} 업데이트함: 처음 열 때 다시 묻습니다",
                    "Updated {name} {version}: hdir asks again before it runs"
                );
                self.status = Some(said(&name, what, &warnings));
            }
            Applied::Current(name) => {
                self.withdraw_offline_offer();
                self.status = Some(crate::tr!("{name}: 이미 최신", "{name}: up to date"));
            }
            Applied::Edited(asked) => {
                self.status = None;
                self.plugin_repo.ask = Some(asked);
            }
            Applied::Failed(why) => {
                self.record_failure(&Failure::new(
                    t("플러그인 설치 실패", "A plugin was not installed"),
                    registry::SOURCE.to_string(),
                    vec![why.clone()],
                ));
                self.status = why.lines().next().map(str::to_string);
            }
        }
        if let Some(pane) = self.plugin.as_mut() {
            pane.rescan();
        }
    }

    /// The offline mode as it is now: turned on, what runs is killed and the
    /// questions go.
    pub(super) fn settle_plugin_repo(&mut self, offline: bool) {
        let Some(source) = &self.plugin_repo.source else {
            return;
        };
        if !offline {
            source.web.resume();
            return;
        }
        source.web.stop();
        if matches!(self.plugin_repo.worker, Some(Worker::Look(..))) {
            self.plugin_repo.worker = None;
        }
        self.plugin_repo.ask = None;
        if matches!(
            &self.dialog,
            Some((
                _,
                PendingAction::PluginInstall(_) | PendingAction::PluginOverwrite(_)
            ))
        ) {
            self.dialog = None;
        }
    }

    /// Quitting: the fetch is killed, not waited for.
    pub(super) fn stop_plugin_registry(&mut self) {
        if let Some(source) = &self.plugin_repo.source {
            source.web.stop();
        }
    }
}

/// On a worker, before it looks at what is installed.
fn mend(config: &std::path::Path, told: &Mutex<Vec<String>>) {
    let warnings = install::mend(config);
    if let Ok(mut all) = told.lock() {
        all.extend(warnings);
    }
}

/// What the status line says of a removal that was done.
fn removed_msg(name: &str, done: &Removed) -> String {
    let path = |p: &std::path::Path| crate::search_view::escaped(&p.to_string_lossy());
    let mut said = vec![crate::tr!("{name}: 제거함", "{name}: removed")];
    if let Some(kept) = &done.kept {
        let kept = path(kept);
        said.push(crate::tr!("지우지 않고 남긴 곳: {kept}", "kept in: {kept}"));
    }
    said.extend(done.warnings.iter().cloned());
    match &done.data {
        DataFolder::None => {}
        DataFolder::Left(at) => {
            let at = path(at);
            said.push(crate::tr!("자료는 남음: {at}", "data stays: {at}"));
        }
        DataFolder::Deleted(_) => said.push(t("자료도 지움", "data deleted").into()),
    }
    said.join(" · ")
}

fn unremoved_msg(name: &str) -> String {
    crate::tr!("{name}: 제거하지 못함", "{name}: could not be removed")
}

fn busy_msg() -> String {
    t(
        "플러그인 저장소 작업이 진행 중",
        "The plugin registry is at work already",
    )
    .into()
}

fn unread_msg() -> String {
    t("설정을 아직 읽는 중", "The settings are not read yet").into()
}

fn open_msg(name: &str) -> String {
    crate::tr!(
        "{name}: 열려 있어 업데이트하지 않음 (목록에서 다시)",
        "{name}: it is open, not updated (again from the list)"
    )
}

fn running_msg(name: &str) -> String {
    crate::tr!(
        "{name}: 그 플러그인의 명령이 도는 중이라 업데이트하지 않음",
        "{name}: a command of the plugin runs, not updated"
    )
}
