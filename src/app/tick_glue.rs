//! What is looked at between two events: finished work, splash, watched folders.

use super::theme_paste_glue::NoTheme;
use super::*;

impl App {
    /// Ask for the start screen. Whether it is shown is decided by
    /// [`App::configure`], once it has read the `splash` setting and the
    /// warnings; an `App` that never asks (tests) never shows one.
    pub fn want_splash(&mut self) {
        self.splash_wanted = true;
    }

    /// No start screen after all.
    pub fn skip_splash(&mut self) {
        self.splash_wanted = false;
    }

    /// Put the start screen up now, for `timeout` after its first draw.
    pub fn show_splash(&mut self, timeout: Duration) {
        self.splash = Some(crate::splash::State::new(timeout));
    }

    /// Whether the start screen is up.
    pub fn splash_active(&self) -> bool {
        self.splash.is_some()
    }

    /// Poll background loads and the job; returns true when the screen needs a redraw.
    pub fn tick(&mut self) -> bool {
        let boxes = self.fail_box.rev();
        let copied = self.tick_let_go();
        self.tick_netcheck();
        let loaded = self.drain_loads() | self.tick_connect() | self.tick_fetch();
        let task =
            self.tick_task() | self.tick_viewer_load() | self.tick_probe() | self.tick_uploads();
        // (a task may have been in the way of it)
        self.reread_edited_config();
        let task = task
            | self.tick_cd()
            | self.open_waiting_ask()
            | self.open_sudo_delete_ask()
            | self.note_waiting();
        let spawned = self.tick_spawn()
            | self.tick_place()
            | self.start_queued_place()
            | self.tick_pair()
            | self.start_queued_pair()
            | self.tick_tree()
            | self.tick_search()
            | self.tick_jump()
            | self.tick_rename()
            | self.tick_dir_jump()
            | self.tick_restore()
            | self.tick_start_files()
            | self.tick_favorites()
            | self.tick_locations()
            | self.tick_owner()
            | self.tick_servers()
            | self.tick_server_home()
            | self.tick_compare()
            | self.tick_env_compare()
            | self.tick_dircmp()
            | self.tick_pack()
            | self.tick_checksum()
            | self.tick_perm()
            | self.tick_perm_reload()
            | self.props.tick()
            | self.tick_watch()
            | self.follow.as_mut().is_some_and(|f| {
                let sessions = self.panels.iter().filter_map(|p| p.location.session());
                f.tick() | f.take_session(sessions)
            })
            | self.du.as_mut().is_some_and(DuPane::tick)
            | self.tick_monitor()
            | self.tick_docker()
            | self.tick_services()
            | self.tick_packages()
            | self.tick_cron()
            | self.tick_env()
            | self.tick_companion()
            | self.tick_faillog()
            | self.tick_recipes()
            | self.tick_journal()
            | self.tick_setting_win()
            | self.tick_plugins()
            | self.tick_plugin_repo()
            | self.tick_wiki()
            | self.tick_git()
            | self.tick_git_write()
            | self.tick_cleanup()
            | self.tick_purge_offer()
            | self.follow_new_copy()
            | self.tick_news()
            | self.tick_update()
            | self.tell_arrival()
            | self.tick_offline_offer()
            | self.tick_space()
            | self.tick_hints()
            | self.tick_shell()
            | self.tick_drop()
            | self.tick_theme_paste()
            | self.tick_box()
            | self.tick_complete()
            | self.sync_leader();
        let preview = self.tick_preview() | self.viewer.as_mut().is_some_and(|v| v.tick_md());
        let preview = preview | self.tick_perm_records();
        let splash = self.tick_splash();
        // a question held back by a prompt is asked once the prompt is over;
        // a freed slot (or a dropped connection) is seen to at once
        let asked = self.dialog.is_none() && self.job.is_some() && {
            let before = self.dialog.is_some();
            self.open_pending_conflict();
            self.dialog.is_some() != before
        };
        self.take_resolved();
        self.open_waiting_stranded();
        let before = (self.queue.active(), self.job.is_some(), self.task.is_some());
        self.pump_queue();
        let pumped = before != (self.queue.active(), self.job.is_some(), self.task.is_some());
        self.track_history();
        self.track_visits();
        self.sync_filter();
        // the Classic clock: redraw once the minute it shows has passed
        let minute = self.mode == Mode::Classic
            && self
                .drawn_minute
                .is_some_and(|m| m != crate::clock::unix_secs((self.clock)()).div_euclid(60));
        let job = self.tick_job();
        let finder = self.tick_finder();
        let window = self.tick_job_window() | finder;
        let asking = self.tick_quit_block() | self.refresh_quit_question();
        let told = self.fail_box.rev() != boxes;
        let load = self.tick_top_load();
        let news = job
            || window
            || asking
            || loaded
            || task
            || preview
            || spawned
            || minute
            || asked
            || pumped
            || splash
            || copied
            || told;
        self.load_only = load && !news;
        news || load
    }

    /// Drop the start screen when something else is open: that wins, and the
    /// start screen must not come back when it is closed. True when dropped.
    pub(super) fn settle_splash(&mut self) -> bool {
        if self.splash.is_some() && !self.calm() {
            self.splash = None;
            return true;
        }
        false
    }

    /// Close the start screen when its time is up; true when it went.
    fn tick_splash(&mut self) -> bool {
        if self.splash.is_none() {
            return false;
        }
        if self.settle_splash() {
            return true;
        }
        let now = (self.clock)();
        if self.splash.as_mut().is_some_and(|s| s.expired(now)) {
            self.splash = None;
            return true;
        }
        false
    }

    /// The local folder panel `idx` shows, when it should be watched: not a
    /// remote or archive location, not the trash view.
    pub(super) fn watch_target(&self, idx: usize) -> Option<PathBuf> {
        let p = &self.panels[idx];
        (matches!(p.location, Location::Local) && self.trash_views[idx].is_none())
            .then(|| p.cwd.clone())
    }

    /// Something is open that a reload under it would confuse: a question
    /// about files, a form over names, text being typed, a full-screen page.
    pub(super) fn watch_deferred(&self) -> bool {
        // A job's question nobody has opened does not count: it can wait
        // for hours while the user works in the panels.
        !self.calm() || self.viewer_load.is_some()
    }

    /// Keep the folder watches in line with the panels and reload the
    /// panels whose folders changed on disk (debounced, see [`crate::watch`]).
    fn tick_watch(&mut self) -> bool {
        let on = self.settings.config.auto_refresh.unwrap_or(true);
        let wanted = [self.watch_target(0), self.watch_target(1)];
        self.watch.set_network(self.settings.network_refresh);
        self.watch.rest(self.rests());
        self.watch.sync(on, &wanted);
        let mut changed = false;
        if let Some(msg) = self.watch.pump().pop() {
            self.status = Some(msg);
            changed = true;
        }
        if on && !self.watch_deferred() {
            let ready = [
                self.panels[0].loading.is_none(),
                self.panels[1].loading.is_none(),
            ];
            let gap = self.busy().then_some(crate::watch::BUSY_GAP);
            for idx in self.watch.take_due(ready, gap) {
                self.reload_panel_quiet(idx);
                changed = true;
            }
        }
        changed
    }

    /// Show the newest finished background-spawn result.
    pub(super) fn tick_spawn(&mut self) -> bool {
        let mut changed = false;
        while let Ok((bytes, said)) = self.clip_osc_rx.try_recv() {
            self.osc_out.push_back(bytes);
            self.status = Some(said);
            changed = true;
        }
        while let Ok(msg) = self.spawn_rx.try_recv() {
            self.status = Some(msg);
            changed = true;
        }
        changed |= self.take_launch_failures();
        changed
    }

    pub(super) fn tick_task(&mut self) -> bool {
        let Some(task) = self.task.as_ref() else {
            return false;
        };
        let result = match task.rx.try_recv() {
            Ok(r) => Some(r),
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => None,
        };
        let Some(task) = self.task.take() else {
            return false;
        };
        let queued = self.task_job.take();
        let finder = self.end_finder();
        let changes = task.kind.changes_something();
        if task.kind.saves_a_theme() {
            self.read_setting_win();
        }
        match (task.kind, result) {
            (BgKind::Trash, Some(BgResult::Trash(tracked))) => {
                self.disk_changed();
                let TrackedDelete {
                    results,
                    undo,
                    lost,
                } = tracked;
                let failed: Vec<&(PathBuf, Result<(), String>)> =
                    results.iter().filter(|(_, r)| r.is_err()).collect();
                let done: Vec<PathBuf> = results
                    .iter()
                    .filter(|(_, r)| r.is_ok())
                    .map(|(p, _)| p.clone())
                    .collect();
                let asked: Vec<PathBuf> = results.iter().map(|(p, _)| p.clone()).collect();
                self.follow_removed(None, &asked);
                self.look_for_gone_favorites(&done);
                let to_ask = self.note_no_trash(&results, queued);
                let ok = done.len();
                let results_seen = results.clone();
                let first = failed
                    .first()
                    .and_then(|(_, r)| r.as_ref().err())
                    .cloned()
                    .unwrap_or_default();
                let left = failed.iter().filter(|(_, r)| {
                    r.as_ref()
                        .is_err_and(|why| why == trash::finder_cancelled_msg())
                });
                let left = left.count();
                // nothing but what the cancel left (it may have come too
                // late): not a problem to report
                let cancelled = finder.cancelled && left > 0 && left == failed.len();
                let mut status = match failed.len() {
                    0 => crate::tr!("휴지통: {ok}개", "Trash: {ok} items"),
                    n if cancelled => crate::tr!(
                        "휴지통: {ok}개, 취소함 {n}개",
                        "Trash: {ok} items, {n} cancelled"
                    ),
                    _ if ok == 0 => crate::tr!("오류: {first}", "Error: {first}"),
                    n => crate::tr!(
                        "휴지통: {ok}개, 실패 {n}개: {first}",
                        "Trash: {ok} items, {n} failed: {first}"
                    ),
                };
                if lost > 0 {
                    status.push_str(crate::i18n::t(" · 되돌리기 정보 없음", " · no undo info"));
                }
                if left > 0 {
                    status += &finder.box_note;
                }
                let id = self.journal_trashed(&results_seen, &undo);
                if !undo.is_empty() {
                    self.undo.push_with_id(UndoOp::Trash { items: undo }, id);
                }
                // quitting: no box is seen, `quit_jobs` prints the lines
                if cancelled && self.running {
                    // (the status says it)
                } else if !self.running && !failed.is_empty() {
                    let n = failed.len();
                    if n == 1 || cancelled {
                        self.quit_problems.push(status.clone());
                    } else {
                        self.quit_problems.push(crate::tr!(
                            "휴지통: {ok}개, 실패 {n}개",
                            "Trash: {ok} items, {n} failed"
                        ));
                        let rows = failed.iter().filter_map(|(p, r)| {
                            let why = r.as_ref().err()?;
                            Some(format!("{}: {why}", p.display()))
                        });
                        self.quit_problems.extend(rows.take(fail_glue::EXIT_ITEMS));
                        let more = n.saturating_sub(fail_glue::EXIT_ITEMS);
                        if more > 0 {
                            self.quit_problems
                                .push(crate::tr!("외 {more}개", "and {more} more"));
                        }
                    }
                } else if failed.iter().any(|(p, _)| !to_ask.contains(p)) {
                    // those the question is about are not told twice
                    let others = || failed.iter().filter(|(p, _)| !to_ask.contains(p));
                    let n = others().count();
                    let details = others()
                        .filter_map(|(p, r)| {
                            let why = r.as_ref().err()?;
                            Some(format!("{}: {why}", p.display()))
                        })
                        .collect();
                    self.tell_failure(Failure::new(
                        crate::i18n::t("삭제 실패", "Delete failed"),
                        crate::tr!(
                            "휴지통: {ok}개, 실패 {n}개",
                            "Trash: {ok} items, {n} failed"
                        ),
                        details,
                    ));
                }
                let state = if failed.is_empty() {
                    tasks::State::Done
                } else if cancelled {
                    tasks::State::Cancelled
                } else {
                    tasks::State::Failed
                };
                if let Some(id) = queued {
                    let held = self.queue.finish(id, state, Some(status.clone()));
                    if state != tasks::State::Done {
                        self.give_back_selection(id, &done);
                    }
                    for h in &held {
                        self.give_back_selection(*h, &[]);
                    }
                    if !held.is_empty() {
                        status.push_str(&held_note(held.len()));
                    }
                }
                self.reload_both();
                self.status = Some(status);
            }
            (
                BgKind::Mkdir {
                    panel,
                    parent,
                    name,
                },
                Some(BgResult::Mkdir(res)),
            ) => match res {
                Ok(path) => {
                    let id = self.journal_made(crate::journal::Op::Mkdir, None, &path, None);
                    self.undo.push_with_id(UndoOp::Mkdir { path }, id);
                    self.after_fs_op(
                        panel,
                        &parent,
                        Some(&name),
                        crate::tr!("폴더 생성: {name}", "Folder created: {name}"),
                    );
                }
                Err(e) => {
                    self.reload_both();
                    self.tell_item_failure(
                        crate::i18n::t("폴더 만들기 실패", "New folder failed"),
                        &name,
                        &e.to_string(),
                    );
                    self.status = Some(crate::tr!("오류: {e}", "Error: {e}"));
                }
            },
            (BgKind::Rename { panel, from, name }, Some(BgResult::Rename(res))) => match res {
                Ok((to, marks)) => {
                    let parent = from.parent().map(PathBuf::from).unwrap_or_default();
                    // a list names its entries by path: the entry takes the
                    // new one (and the cursor follows it), or it would
                    // vanish from the next look at the files
                    let focus: OsString = self.panels[panel]
                        .list_renamed(&from, &to)
                        .unwrap_or_else(|| OsString::from(&name));
                    // (a list beside follows too)
                    let moved = [(from, to)];
                    self.panels[1 - panel].list_moved(&moved);
                    self.follow_favorites(moved.to_vec());
                    let [(from, to)] = moved;
                    let id = self.journal_renamed(None, &from, &to, None);
                    self.undo
                        .push_with_id(UndoOp::Rename { from, to, marks }, id);
                    self.after_fs_op(
                        panel,
                        &parent,
                        Some(&focus),
                        crate::tr!("이름 변경: {name}", "Renamed: {name}"),
                    );
                }
                Err(e) => {
                    self.reload_both();
                    self.tell_item_failure(
                        crate::i18n::t("이름 변경 실패", "Rename failed"),
                        &format!("{} → {name}", from.display()),
                        &e.to_string(),
                    );
                    self.status = Some(crate::tr!("오류: {e}", "Error: {e}"));
                }
            },
            (
                BgKind::MultiRename {
                    panel,
                    dir,
                    pairs,
                    focus,
                },
                Some(BgResult::MultiRename(res)),
            ) => match res {
                Ok(marks) => {
                    // the selection follows the names
                    let p = &mut self.panels[panel];
                    if crate::platform::same_dir(&p.cwd, &dir) {
                        // all old names out first: a chain or a swap puts a new
                        // name where an old one was
                        let moved: Vec<&String> = pairs
                            .iter()
                            .filter(|(old, _)| p.selected.remove(std::ffi::OsStr::new(old)))
                            .map(|(_, new)| new)
                            .collect();
                        p.selected.extend(moved.into_iter().map(OsString::from));
                    }
                    let n = pairs.len();
                    let group = crate::rename::Group { dir, pairs };
                    let paths: Vec<_> = group.paths().collect();
                    self.panels[1 - panel].list_moved(&paths);
                    self.follow_favorites(paths);
                    let planned: Vec<_> = group.paths().collect();
                    let id = self.journal_batch(&group.dir, &planned);
                    let crate::rename::Group { dir, pairs } = group;
                    self.undo.push_with_id(
                        UndoOp::BatchRename {
                            dir: dir.clone(),
                            pairs,
                            marks,
                        },
                        id,
                    );
                    self.after_fs_op(
                        panel,
                        &dir,
                        focus.as_deref(),
                        crate::tr!("이름 변경: {n}개", "Renamed: {n}"),
                    );
                }
                Err(e) => {
                    let planned = crate::rename::Group { dir, pairs };
                    let planned: Vec<_> = planned.paths().collect();
                    self.journal_batch_failed(&e, &planned);
                    self.batch_rename_failed(e)
                }
            },
            (
                BgKind::MultiRenameIn {
                    panel,
                    root,
                    groups,
                },
                Some(BgResult::MultiRename(res)),
            ) => match res {
                Ok(marks) => {
                    // the entries (and with them the cursor) take the new
                    // paths, or they would drop out of the list
                    let paths: Vec<_> = groups.iter().flat_map(|g| g.paths()).collect();
                    for p in &mut self.panels {
                        p.list_moved(&paths);
                    }
                    let p = &self.panels[panel];
                    let on = p.current().filter(|_| p.is_list());
                    let focus = on.map(|e| e.os_name.clone());
                    // (the other panel may show one of the folders: it is
                    // read again whatever it shows)
                    let dir = self.panels[1 - panel].cwd.clone();
                    let n = paths.len();
                    let id = self.journal_batch(&root, &paths);
                    self.follow_favorites(paths);
                    self.undo.push_with_id(
                        UndoOp::BatchRenameIn {
                            root,
                            groups,
                            marks,
                        },
                        id,
                    );
                    self.after_fs_op(
                        panel,
                        &dir,
                        focus,
                        crate::tr!("이름 변경: {n}개", "Renamed: {n}"),
                    );
                }
                Err(e) => {
                    let planned: Vec<_> = groups.iter().flat_map(|g| g.paths()).collect();
                    self.journal_batch_failed(&e, &planned);
                    self.batch_rename_failed(e)
                }
            },
            (
                BgKind::RemoteMkdir {
                    panel,
                    parent,
                    name,
                    session,
                },
                Some(BgResult::RemoteMkdir(res)),
            ) => match res {
                Ok((path, seen)) => {
                    let host = Some(session.name.as_str());
                    let op = crate::journal::Op::Mkdir;
                    let id = self.journal_made(op, host, &path, seen.as_ref());
                    self.undo
                        .push_with_id(UndoOp::RemoteMkdir { session, path }, id);
                    self.after_fs_op(
                        panel,
                        &parent,
                        Some(&name),
                        crate::tr!("폴더 생성: {name}", "Folder created: {name}"),
                    );
                }
                Err(e) => {
                    self.reload_both();
                    self.tell_item_failure(
                        crate::i18n::t("폴더 만들기 실패", "New folder failed"),
                        &name,
                        &e.to_string(),
                    );
                    self.status = Some(crate::tr!("오류: {e}", "Error: {e}"));
                }
            },
            (
                BgKind::NewFile {
                    panel,
                    parent,
                    name,
                    session,
                },
                Some(BgResult::NewFile(res)),
            ) => match res {
                Ok((path, seen)) => {
                    let host = session.as_ref().map(|s| s.name.as_str());
                    let op = crate::journal::Op::NewFile;
                    let id = self.journal_made(op, host, &path, seen.as_ref());
                    let op = match session {
                        Some(session) => UndoOp::RemoteNewFile { session, path },
                        None => UndoOp::NewFile { path },
                    };
                    self.undo.push_with_id(op, id);
                    self.after_fs_op(
                        panel,
                        &parent,
                        Some(&name),
                        crate::tr!("파일 생성: {name}", "File created: {name}"),
                    );
                }
                Err(e) => {
                    self.reload_both();
                    self.tell_item_failure(
                        crate::i18n::t("파일 만들기 실패", "New file failed"),
                        &name,
                        &e.to_string(),
                    );
                    self.status = Some(crate::tr!("오류: {e}", "Error: {e}"));
                }
            },
            (
                BgKind::RemoteRename {
                    panel,
                    from,
                    name,
                    session,
                },
                Some(BgResult::RemoteRename(res)),
            ) => match res {
                Ok((to, seen)) => {
                    let parent = from.parent().map(PathBuf::from).unwrap_or_default();
                    let host = Some(session.name.as_str());
                    let id = self.journal_renamed(host, &from, &to, seen.as_ref());
                    self.undo
                        .push_with_id(UndoOp::RemoteRename { session, from, to }, id);
                    self.after_fs_op(
                        panel,
                        &parent,
                        Some(&name),
                        crate::tr!("이름 변경: {name}", "Renamed: {name}"),
                    );
                }
                Err(e) => {
                    self.reload_both();
                    self.tell_item_failure(
                        crate::i18n::t("이름 변경 실패", "Rename failed"),
                        &format!("{} → {name}", from.display()),
                        &e.to_string(),
                    );
                    self.status = Some(crate::tr!("오류: {e}", "Error: {e}"));
                }
            },
            (
                BgKind::RemoteDelete {
                    panel,
                    cwd,
                    paths,
                    stop,
                },
                Some(BgResult::RemoteDelete(res)),
            ) => {
                let cancelled = stop.load(Ordering::SeqCst);
                self.journal_deleted(res.as_ref().err().map(String::as_str), cancelled);
                self.disk_changed();
                // Even a failed rm -rf may have removed some of the items.
                self.clear_selection(panel, &cwd, &paths);
                let session = self.panels[panel].location.session();
                if let Some(host) = session.map(|s| s.name.clone()) {
                    self.follow_removed(Some(&host), &paths);
                }
                self.reload_both();
                if let Err(e) = &res
                    && !self.running
                {
                    self.quit_problems.push(crate::tr!(
                        "원격 영구 삭제 실패: {e} · 일부는 이미 지워졌을 수 있음",
                        "Remote delete failed: {e} · part of it may already be deleted"
                    ));
                } else if let Err(e) = &res
                    && !cancelled
                {
                    let n = paths.len();
                    let mut details = vec![e.clone()];
                    details.extend(paths.iter().map(|p| p.display().to_string()));
                    let failure = fail_glue::about(
                        Failure::new(
                            crate::i18n::t("원격 영구 삭제 실패", "Remote delete failed"),
                            crate::tr!("지우려던 항목 {n}개", "{n} items were to be deleted"),
                            details,
                        )
                        .note(crate::i18n::t(
                            "일부는 이미 지워졌을 수 있음",
                            "Part of it may already be deleted",
                        ))
                        .on(self.panels[panel]
                            .location
                            .session()
                            .map(|s| s.name.clone())),
                        &paths,
                        "",
                    );
                    self.tell_failure(failure);
                }
                self.status = Some(match res {
                    Ok(()) => crate::tr!(
                        "영구 삭제: {}개 (원격 삭제는 되돌릴 수 없음)",
                        "Permanently deleted: {} items (remote delete cannot be undone)",
                        paths.len()
                    ),
                    // (what was asked for is no error)
                    Err(e) if cancelled => e,
                    Err(e) => crate::tr!("오류: {e}", "Error: {e}"),
                });
            }
            (
                BgKind::RemoteFetch {
                    panel,
                    session,
                    remote,
                    purpose,
                },
                Some(BgResult::RemoteFetch(res)),
            ) => self.finish_fetch(panel, session, remote, purpose, res),
            (
                BgKind::RemoteAccess {
                    panel,
                    session,
                    cwd,
                    remote,
                },
                Some(BgResult::RemoteAccess(res)),
            ) => self.finish_remote_access(panel, session, cwd, remote, res),
            (BgKind::LocalGoto { panel, spot }, Some(BgResult::LocalGoto(res))) => {
                self.finish_local_goto(panel, &spot, res)
            }
            (
                BgKind::RemoteCd {
                    panel,
                    session,
                    spot,
                },
                Some(BgResult::RemoteCd(res)),
            ) => self.finish_remote_goto(panel, &session, &spot, res),
            (BgKind::OpenOsTrash, Some(BgResult::OpenOsTrash(res))) => {
                self.status = Some(match res {
                    Ok(()) => crate::i18n::t(
                        "Finder 휴지통을 열었음 · 복원은 '되돌려 놓기'",
                        "Opened Finder trash · restore with 'Put Back'",
                    )
                    .to_string(),
                    Err(e) => crate::tr!("오류: {e}", "Error: {e}"),
                });
            }
            (BgKind::TrashList { panel }, Some(BgResult::TrashList(res))) => {
                self.status = match self.apply_trash_listing(panel, &res) {
                    Ok(()) => None,
                    Err(e) => Some(crate::tr!("오류: {e}", "Error: {e}")),
                };
            }
            (
                BgKind::TrashRestore { panel },
                Some(BgResult::TrashRestore(result, seen, unknown, list)),
            ) => {
                self.disk_changed();
                self.finish_trash_restore(panel, result, &seen, unknown, list);
            }
            (BgKind::TrashPurge { panel }, Some(BgResult::TrashPurge(report, list))) => {
                self.disk_changed();
                let _ = self.apply_trash_listing_all(panel, &list);
                self.journal_purged(&report);
                let skipped = report.skipped;
                if report.error.is_some() || skipped > 0 {
                    let purged = report.purged;
                    let mut details: Vec<String> = report.error.iter().cloned().collect();
                    if skipped > 0 {
                        details.push(crate::tr!(
                            "휴지통 항목이 바뀌어 건너뜀 {skipped}개",
                            "{skipped} skipped (trash changed)"
                        ));
                    }
                    let mut failure = Failure::new(
                        crate::i18n::t("휴지통에서 영구 삭제 실패", "Delete from trash failed"),
                        crate::tr!(
                            "영구 삭제: {purged}개",
                            "Permanently deleted: {purged} items"
                        ),
                        details,
                    );
                    if report.error.is_some() {
                        failure = failure.note(crate::i18n::t(
                            "일부는 이미 지워졌을 수 있음",
                            "Part of it may already be deleted",
                        ));
                    }
                    self.tell_failure(failure);
                }
                self.status = Some(match report.error {
                    Some(e) => crate::tr!("오류: {e}", "Error: {e}"),
                    None if skipped > 0 => crate::tr!(
                        "영구 삭제: {}개, 휴지통 항목이 바뀌어 건너뜀 {skipped}개",
                        "Permanently deleted: {} items, {skipped} skipped (trash changed)",
                        report.purged
                    ),
                    None => crate::tr!(
                        "영구 삭제: {}개",
                        "Permanently deleted: {} items",
                        report.purged
                    ),
                });
            }
            (BgKind::ConfigReload, Some(BgResult::Settings(settings, icons_on))) => {
                let mask_changed = self.settings.mask_env != settings.mask_env;
                let pictures_changed = self.settings.image_preview != settings.image_preview;
                let wiki_changed = self.settings.wiki != settings.wiki
                    || self.settings.wiki_dir != settings.wiki_dir
                    || self.settings.config.servers != settings.config.servers;
                self.mouse_setting(settings.mouse);
                self.settings = *settings;
                self.keep_offline_over_reload();
                self.keep_space_over_reload();
                if wiki_changed {
                    self.reset_wiki();
                }
                if mask_changed || pictures_changed {
                    self.preview.cache.clear();
                    self.preview.shown = None;
                    self.preview_refresh();
                    let mut reload_viewer: Option<PathBuf> = None;
                    if let Some(v) = self.viewer.as_mut() {
                        if self.settings.mask_env && !v.env_secret && self.viewer_readonly.is_none()
                        {
                            // A symlink opened while `mask_env = false` was not
                            // resolved yet: clear its visible text immediately
                            // and re-read on a worker so symlinks to `.env` get masked.
                            v.mask_env = true;
                            v.content = crate::viewer::Content::Loading;
                            reload_viewer = Some(v.path.clone());
                        } else {
                            v.set_mask_env(self.settings.mask_env);
                        }
                        // a picture, or the line said in its place, is read
                        // as the setting says now
                        let stale = match v.content {
                            crate::viewer::Content::Picture(_)
                            | crate::viewer::Content::Message(_) => true,
                            crate::viewer::Content::Loading => !v.waits_for_line(),
                            crate::viewer::Content::Text { .. } => false,
                        };
                        if pictures_changed
                            && stale
                            && self.viewer_session.is_none()
                            && self.viewer_readonly.is_none()
                        {
                            v.content = crate::viewer::Content::Loading;
                            reload_viewer = Some(v.path.clone());
                        }
                    }
                    if let Some(path) = reload_viewer {
                        self.start_viewer_load(path);
                    }
                    if let Some(back) = self.viewer_back.as_mut() {
                        back.viewer.set_mask_env(self.settings.mask_env);
                    }
                    self.search_again();
                }
                self.settings_reloaded();
                self.sync_companion_settings();
                self.start_history();
                // a set the new config no longer has falls back to the default
                let sets = self.settings.columns.len();
                for p in &mut self.panels {
                    if p.col_set >= sets {
                        p.col_set = 0;
                    }
                }
                self.sync_truecolor();
                self.apply_theme();
                self.apply_lang();
                // after the language: the pages are written in it
                self.renew_key_texts();
                self.start.icons = None;
                self.icons_on = icons_on;
                if self.apply_owner_lookup() {
                    self.reload_both();
                }
                self.status = Some(
                    config::warning_summary(&self.settings.warnings).unwrap_or_else(|| {
                        crate::i18n::t("설정을 다시 읽었음", "Config reloaded").to_string()
                    }),
                );
                self.settle_offline();
                self.tell_config_note();
            }
            (BgKind::ConfigReload, Some(BgResult::SettingsKept(why, offline))) => {
                self.keep_settings(why, offline);
                self.tell_config_note();
            }
            (BgKind::ThemeSave { mode, name }, Some(BgResult::ThemeSaved(res))) => {
                self.status = Some(match res {
                    Ok(()) => crate::tr!(
                        "테마 저장: {name} ({})",
                        "Theme saved: {name} ({})",
                        mode.key()
                    ),
                    Err(e) => crate::tr!("테마 저장 실패: {e}", "Theme save failed: {e}"),
                });
            }
            (BgKind::ThemeImport { mode, pasted }, Some(BgResult::ThemeImported(res))) => match res
            {
                Ok((imported, first_name)) => {
                    let count = imported.len();
                    for t in imported {
                        if let Some(existing) = self
                            .settings
                            .user_themes
                            .iter_mut()
                            .find(|x| x.name == t.name)
                        {
                            *existing = t;
                        } else {
                            self.settings.user_themes.push(t);
                        }
                    }
                    let (t, _) = theme::resolve(&first_name, &self.settings.user_themes);
                    match mode {
                        Mode::Classic => {
                            self.settings.config.theme.classic = first_name.clone();
                            self.settings.classic = t;
                        }
                        Mode::Dev => {
                            self.settings.config.theme.dev = first_name.clone();
                            self.settings.dev = t;
                        }
                    }
                    self.theme_came();
                    self.apply_theme();
                    let safe = crate::compare_view::sanitize(&first_name);
                    self.status = Some(if count > 1 {
                        let extra = count - 1;
                        crate::tr!(
                            "테마 가져옴: {safe} 외 {extra}개 ({})",
                            "Imported theme: {safe} (+{extra} more) ({})",
                            mode.key()
                        )
                    } else {
                        crate::tr!(
                            "테마 가져옴: {safe} ({})",
                            "Imported theme: {safe} ({})",
                            mode.key()
                        )
                    });
                }
                Err(e) if self.no_theme_came(&e, pasted) => self.status = None,
                Err(NoTheme::Text(e) | NoTheme::Disk(e)) => {
                    let safe = crate::compare_view::sanitize(&e);
                    self.status = Some(crate::tr!(
                        "테마 가져오기 실패: {safe}",
                        "Theme import failed: {safe}"
                    ));
                }
            },
            (BgKind::JournalUndo, done) => self.record_undone(match done {
                Some(BgResult::JournalUndo(done)) => Some(*done),
                _ => None,
            }),
            (BgKind::Undo, Some(BgResult::Undo(done, gone))) => {
                self.disk_changed();
                self.older_undo_back();
                let id = self.undone_id.take();
                // (the worker has written its line)
                self.load_journal(crate::journal_view::Change::None);
                if let Some(retry) = done.retry {
                    self.undo.push_with_id(retry, id);
                }
                // a list names its entries by path: after a rename was undone
                // the entry takes its old path, or it would drop out
                let mut back = [done.moved.as_slice(), done.back.as_slice()].concat();
                if let (Some((from, to)), Ok(_)) = (self.undone_rename.take(), &done.message) {
                    for p in &mut self.panels {
                        p.list_renamed(&to, &from);
                    }
                    back.push((to, from));
                }
                for p in &mut self.panels {
                    p.list_moved(&done.moved);
                }
                self.follow_favorites(back);
                let (host, _) = std::mem::take(&mut self.undone_gone);
                self.follow_removed(host.as_deref(), &gone);
                self.reload_both();
                // (names in it may hold a line break)
                let failed = done.message.is_err();
                let (Ok(msg) | Err(msg)) = done.message;
                let msg = crate::search_view::clean(&msg);
                // names left behind have a dialog of their own
                if failed && !self.undo_refused && done.stranded.is_empty() {
                    self.tell_failure(Failure::new(
                        crate::i18n::t("되돌리기 실패", "Undo failed"),
                        msg.clone(),
                        Vec::new(),
                    ));
                }
                self.status = Some(msg.clone());
                self.notice_stranded(&msg, &done.stranded);
            }
            _ => {
                // (a reload that died: its note is not for another one)
                self.config_telling = None;
                let mut msg =
                    crate::i18n::t("오류: 작업이 중단됨", "Error: operation aborted").to_string();
                self.journal_delete_unheard(journal_glue::broke_off());
                if let Some(id) = queued {
                    self.journal_trash_unheard(id, journal_glue::broke_off());
                    // a delete's worker died: some items may be gone, some not
                    msg = crate::i18n::t(
                        "삭제 작업이 중단됨: 일부만 지워졌을 수 있으니 목록을 확인하세요",
                        "The delete stopped unexpectedly: some items may be deleted, check the lists",
                    )
                    .to_string();
                    let held = self
                        .queue
                        .finish(id, tasks::State::Failed, Some(msg.clone()));
                    self.give_back_selection(id, &[]);
                    for h in &held {
                        self.give_back_selection(*h, &[]);
                    }
                    if !held.is_empty() {
                        msg.push_str(&held_note(held.len()));
                    }
                    if !self.running {
                        // nobody will see the status line: `quit_jobs` prints it
                        self.quit_problems.push(msg.clone());
                    }
                }
                if changes && (self.running || queued.is_none()) {
                    self.tell_failure(Failure::new(
                        crate::i18n::t("작업 실패", "Operation failed"),
                        msg.clone(),
                        Vec::new(),
                    ));
                }
                self.older_undo_back();
                // an undo's worker died: what it was to take away may be gone
                let (host, gone) = std::mem::take(&mut self.undone_gone);
                self.follow_removed(host.as_deref(), &gone);
                self.reload_both();
                self.status = Some(msg);
            }
        }
        self.pump_queue();
        true
    }
}
