//! Jumping to a file below the folder and to an often-visited folder.

use super::*;

impl App {
    /// Ctrl+P: the jump popup on the active panel's folder.
    pub(super) fn open_file_jump(&mut self) {
        if self.active_panel().location.is_remote() {
            self.status = Some(
                crate::i18n::t(
                    "원격 패널에서는 파일 점프를 아직 지원하지 않음",
                    "Jumping to a file is not available on remote panels yet",
                )
                .into(),
            );
            return;
        }
        let (root, hidden) = (
            self.active_panel().cwd.clone(),
            self.active_panel().show_hidden,
        );
        self.status = None;
        // the walker slots are shared with the searches and the tree's walks
        let slots = crate::search_view::Slots::new(Arc::clone(&self.walkers_live), TREE_WALKERS);
        self.jump = Some(crate::jump_view::JumpView::open(
            root,
            hidden,
            true,
            slots,
            crate::jump::Config::system(),
        ));
    }

    pub(super) fn tick_jump(&mut self) -> bool {
        self.jump.as_mut().is_some_and(|j| j.poll())
    }

    pub(super) fn handle_jump_key(&mut self, key: KeyEvent) {
        use crate::jump_view::Event;
        let page = self.page_height;
        let Some(view) = self.jump.as_mut() else {
            return;
        };
        match view.key(key, page) {
            Event::None => {}
            Event::Close => self.jump = None,
            Event::View(path) => self.view_path(path),
            Event::Go(path) => {
                self.jump = None;
                self.go_to_found(&path);
            }
        }
    }

    /// Alt+Z: the folder jump. It opens at once with favorites and hdir's own
    /// record; zoxide's answer (a worker, time limited) is merged in when it
    /// comes.
    pub(super) fn open_dir_jump(&mut self) {
        use crate::dirjump_view::Zox;
        self.status = None;
        let now = self.now_secs();
        let mut pool = crate::dirjump::Pool::new(crate::frecency::Rules::host());
        pool.add_favorites(&self.favorites.places());
        if self.settings.dir_jump.history {
            pool.add_own(&self.visits, now);
        }
        let ask = self.settings.dir_jump.zoxide;
        let mut view =
            crate::dirjump_view::DirJumpView::open(pool, if ask { Zox::Loading } else { Zox::Off });
        // Enter on the first row should go somewhere: not where the panel is
        // (a found-files list is not its folder: going there leaves the list)
        if !self.active_panel().location.is_remote() && !self.active_panel().is_list() {
            view.hide_when_blank(crate::platform::shown_path(&self.active_panel().cwd));
        }
        self.dir_jump = Some(view);
        if ask {
            self.start_zoxide_query();
        }
    }

    /// Ask zoxide for its list on a worker, unless one is already asked.
    fn start_zoxide_query(&mut self) {
        if self.zox_inflight {
            return;
        }
        let (runner, tx) = (Arc::clone(&self.zoxide), self.zox_tx.clone());
        let started = (self.zox_spawn)(Box::new(move || {
            let _ = tx.send(runner.list());
        }));
        self.zox_inflight = started.is_ok();
        if let Err(e) = started {
            let why = e.to_string();
            if let Some(v) = self.dir_jump.as_mut() {
                v.merge_zoxide(Err(crate::zoxide::Failure::Failed(why)));
            }
        }
    }

    pub(super) fn tick_dir_jump(&mut self) -> bool {
        let mut changed = false;
        while let Ok(answer) = self.zox_rx.try_recv() {
            self.zox_inflight = false;
            if let Some(v) = self.dir_jump.as_mut() {
                v.merge_zoxide(answer);
                changed = true;
            }
        }
        changed
    }

    pub(super) fn handle_dir_jump_key(&mut self, key: KeyEvent) {
        use crate::dirjump_view::Event;
        let page = self.page_height;
        let Some(view) = self.dir_jump.as_mut() else {
            return;
        };
        match view.key(key, page) {
            Event::None => {}
            Event::Close => self.dir_jump = None,
            Event::Forget(path) if !self.settings.dir_jump.history => {
                let _ = path;
            }
            Event::Forget(path) => {
                self.visits.forget(&path);
                self.send_visit_changes(vec![crate::frecency::Change::Forget(path)]);
            }
            Event::Go(path) => {
                self.dir_jump = None;
                // the user chose it: counted as soon as the panel is there
                self.visit_now = Some((self.active, path.clone()));
                self.go_to_place(path);
            }
        }
    }
}
