//! What each action of the panels does.

use super::*;

impl App {
    /// Run a panel-context action.
    pub(super) fn panel_action(&mut self, action: Action) {
        // another window takes its place
        use Action as A;
        if matches!(
            action,
            A::Git
                | A::Cron
                | A::Docker
                | A::Services
                | A::Packages
                | A::Monitor
                | A::DiskUsage
                | A::FollowLog
        ) {
            self.faillog = None;
        }
        let page = self.page_height.max(1);
        if let Some(block) = archive_block(
            action,
            self.active_panel().location.is_archive(),
            self.other_panel().location.is_archive(),
        ) {
            self.status = Some(match block {
                ArchiveBlock::ReadOnly => archive_read_only(),
                ArchiveBlock::Unsupported => archive_unsupported(),
            });
            return;
        }
        if let Some(block) = crate::feed::list_block(
            action,
            self.active_panel().is_list(),
            self.other_panel().is_list(),
        ) {
            self.status = Some(match block {
                crate::feed::ListBlock::NotAFolder => crate::i18n::t(
                    "찾기 목록은 폴더가 아님: 여기에 만들거나 복사해 넣을 수 없음",
                    "A found-files list is not a folder: nothing can be made or put in it",
                )
                .into(),
                crate::feed::ListBlock::Unsupported => crate::i18n::t(
                    "찾기 목록에서는 지원하지 않음",
                    "Not supported on a found-files list",
                )
                .into(),
            });
            return;
        }
        let remote_here = self.active_panel().location.is_remote();
        if action == Action::TrashView && remote_here {
            self.status = Some(crate::i18n::t("원격: 휴지통 없음", "Remote: no trash").into());
            return;
        }
        match action {
            Action::CancelJob => {
                // a cleanup's move is cancelled in its window or the list only
                if self.cleanup_delete.is_some() {
                    self.say_esc_spares();
                } else if let Some(id) = self
                    .job
                    .as_ref()
                    .map(|j| j.id)
                    .filter(|&id| self.panel_esc_spares(id))
                {
                    if self.waits_for_answer(id) {
                        // the line goes back to saying how to answer
                        self.status = None;
                    } else {
                        self.say_esc_spares();
                    }
                } else if let Some(job) = self.job.as_mut() {
                    job.handle.cancel();
                    job.cancelling = true;
                    let mut told = crate::i18n::t("취소 중…", "Cancelling…").to_string();
                    if self.beside().iter().any(|b| !b.cancelling) {
                        let keys = self.jobs_keys();
                        told.push_str(&crate::tr!(
                            " 다른 작업은 작업 목록({keys})에서 취소",
                            " Cancel the other jobs in the job list ({keys})"
                        ));
                    }
                    self.status = Some(told);
                } else if let Some(id) = self.beside().first().map(|b| b.id) {
                    if self.panel_esc_spares(id) {
                        self.say_esc_spares();
                    } else {
                        self.cancel_beside(id);
                    }
                } else if self.active_panel().is_list() {
                    // no job to stop: Esc leaves the list, as Backspace does
                    self.panel_action(Action::Parent);
                }
            }
            Action::JobList => {
                if !self.show_hidden_job_window() {
                    self.open_job_list();
                }
            }
            Action::GoHome => self.go_home(),
            Action::GoToPath => self.open_go_to_path(),
            Action::Properties => {
                if self.props.open_entry(&self.panels[self.active]) {
                    self.invalidate_probe();
                    self.status = None;
                }
            }
            Action::Copy => self.open_transfer(JobKind::Copy),
            Action::Move => self.open_transfer(JobKind::Move),
            Action::Undo => self.undo(),
            Action::Mkdir => self.open_mkdir(),
            Action::NewFile => self.open_new_file(),
            Action::Rename => self.open_rename(),
            Action::TrashView => self.open_trash_view(),
            // the trash view has it (F7 there)
            Action::EmptyTrash => {
                self.status = Some(
                    crate::i18n::t(
                        "휴지통 보기(Alt+F8)에서 비울 수 있음",
                        "Empty it from the trash view (Alt+F8)",
                    )
                    .into(),
                );
            }
            Action::SelectOlder => {
                self.status = Some(
                    crate::i18n::t(
                        "휴지통 보기(Alt+F8)에서 쓸 수 있음",
                        "Available in the trash view (Alt+F8)",
                    )
                    .into(),
                );
            }
            Action::Delete => self.open_trash(),
            // A remote panel has no trash, so F8 already deletes for good there.
            Action::DeletePermanent if remote_here => self.open_trash(),
            Action::DeletePermanent => self.open_delete_permanent(),
            Action::Quit | Action::QuitNoCd => {
                self.quit_or_ask(action == Action::Quit, Context::Panel)
            }
            Action::SwitchPanel => {
                self.invalidate_probe();
                self.active = 1 - self.active;
            }
            Action::FocusLeft => self.focus_panel(0),
            Action::FocusRight => self.focus_panel(1),
            Action::CursorUp => self.navigate(Panel::move_up),
            Action::CursorDown => self.navigate(Panel::move_down),
            Action::PageUp => self.navigate(|p| p.page_up(page)),
            Action::PageDown => self.navigate(|p| p.page_down(page)),
            Action::Home => self.navigate(Panel::home),
            Action::End => self.navigate(Panel::end),
            Action::Parent => {
                self.status = None;
                self.invalidate_probe();
                let id = self.next_id();
                if let Some(req) = self.active_panel_mut().begin_parent(id) {
                    self.dispatch(self.active, req);
                }
            }
            Action::ToggleHidden => {
                self.status = None;
                let id = self.next_id();
                let req = self.active_panel_mut().begin_toggle_hidden(id);
                self.dispatch(self.active, req);
            }
            Action::Enter => {
                self.status = None;
                if let Some(sess) = self.active_panel().location.session()
                    && !sess.is_alive()
                {
                    let sess = Arc::clone(sess);
                    let target = sess.target.clone();
                    self.start_connect(self.active, ConnectKind::Reconnect(sess), target);
                    return;
                }
                let id = self.next_id();
                match self.active_panel_mut().begin_enter(id) {
                    AsyncEnter::Opened(path) => self.activate_file(path),
                    AsyncEnter::Load(req) => {
                        self.invalidate_probe();
                        self.dispatch(self.active, req);
                    }
                    AsyncEnter::Nothing => self.show_panel_error(),
                }
            }
            Action::ToggleSelect => {
                self.status = None;
                let panel = self.active_panel_mut();
                if let Some(e) = panel.current()
                    && e.kind != EntryKind::Parent
                {
                    let name = e.os_name.clone();
                    if !panel.selected.remove(&name) {
                        panel.selected.insert(name);
                    }
                }
                self.active_panel_mut().move_down();
            }
            Action::ToggleMode => {
                self.set_mode(self.mode.toggled());
                self.status = Some(crate::tr!("모드: {:?}", "Mode: {:?}", self.mode));
            }
            Action::View => self.open_viewer(),
            Action::Edit => self.open_editor(),
            Action::CommandLine => {
                self.status = None;
                self.cmdline = Some(CmdLine::default());
            }
            Action::ConnectLeft => self.connect_side(0),
            Action::ConnectRight => self.connect_side(1),
            Action::Locations => self.open_location_menu(self.active),
            Action::OpenWith => self.open_with_menu(),
            Action::Menu => self.open_main_menu(),
            Action::Help => self.open_help(),
            Action::Favorites => {
                self.open_favorites(0);
                self.check_favorites();
            }
            Action::Hotlist1
            | Action::Hotlist2
            | Action::Hotlist3
            | Action::Hotlist4
            | Action::Hotlist5
            | Action::Hotlist6
            | Action::Hotlist7
            | Action::Hotlist8
            | Action::Hotlist9 => self.jump_favorite(action.hotlist_number().unwrap_or(0)),
            Action::History => self.open_history(),
            Action::Tree => self.open_tree(),
            Action::FindFiles => self.open_find_files(),
            Action::FileJump => self.open_file_jump(),
            Action::ShowFolder => self.show_entry_folder(),
            Action::CommandPalette => self.open_command_palette(),
            Action::Aliases => self.open_aliases(),
            Action::DirJump => self.open_dir_jump(),
            Action::Sort => self.open_sort(),
            Action::Filter => self.open_filter(),
            Action::MultiRename => self.open_multi_rename(),
            Action::CompareFiles => self.open_compare(),
            Action::CompareDirs => self.open_dircmp(),
            Action::QuickView => self.toggle_quick_view(),
            Action::ThirdColumn => self.toggle_third_column(),
            Action::PanelCount => self.toggle_panel_count(),
            Action::FollowLog => self.toggle_follow(),
            Action::DiskUsage => self.toggle_du(),
            Action::Monitor => self.toggle_monitor(),
            Action::SystemMonitor => self.open_system_monitor(),
            Action::Docker => self.toggle_docker(),
            Action::Services => self.toggle_services(),
            Action::Packages => self.toggle_packages(),
            Action::Cron => self.toggle_cron(),
            Action::FailureLog => self.toggle_faillog(),
            Action::Git => self.toggle_git(),
            Action::CleanDownloads => self.open_cleanup_downloads(),
            Action::CleanFolder => self.open_cleanup_folder(),
            Action::Update => self.open_update(),
            Action::CycleColumns => self.cycle_columns(),
            Action::CopyPath => self.copy_path(),
            Action::Pack => self.open_pack(),
            Action::ToggleExec => self.run_toggle_exec(),
            Action::Chmod => self.open_chmod(),
            Action::Chown => self.open_chown(),
            Action::MakeSymlink => self.open_make_symlink(),
            Action::Checksum => self.start_checksum_single(),
            Action::CompareChecksum => self.start_checksum_compare(),
            Action::OpenIde => self.open_in_ide(),
            Action::OpenTerminal => self.open_in_terminal(),
            Action::Subshell => self.open_subshell(),
            Action::PanelShell => self.toggle_shell(),
            Action::CopyPathMenu => self.open_copy_path_menu(),
            Action::ContextMenu => self.open_context_menu(),
            Action::SelectPattern => self.open_select_pattern(true),
            Action::UnselectPattern => self.open_select_pattern(false),
            Action::SelectSameExt => self.select_same_extension(true),
            Action::UnselectSameExt => self.select_same_extension(false),
            Action::InvertSelect => {
                self.active_panel_mut().invert_selection();
                self.selection_status();
            }
            Action::SelectAll => {
                self.active_panel_mut().select_all();
                self.selection_status();
            }
            Action::Confirm
            | Action::Cancel
            | Action::FollowPause
            | Action::FollowFilter
            | Action::FollowFull
            | Action::ScrollLeft
            | Action::ScrollRight
            | Action::Expand
            | Action::Collapse
            | Action::ExpandAll
            | Action::CollapseAll
            | Action::ToggleMarkdown
            | Action::ToggleJson
            | Action::DirToRight
            | Action::DirToLeft
            | Action::DirSkip
            | Action::DirClear
            | Action::DirApply
            | Action::DirShowOnlyLeft
            | Action::DirShowOnlyRight
            | Action::DirShowSame
            | Action::DirShowNewer
            | Action::DirShowDiffer
            | Action::DirSubdirs
            | Action::DirContent
            | Action::NextHunk
            | Action::PrevHunk
            | Action::ToggleEqual
            | Action::ItemUp
            | Action::ItemDown
            | Action::Separator
            | Action::AddLabeled
            | Action::AddPair
            | Action::AddPairLabeled
            | Action::Search
            | Action::SearchNext
            | Action::FeedPanel
            | Action::SearchRegex
            | Action::SearchCase => {}
        }
    }

    /// Alt+O on a list of found files: go to the folder of the entry under
    /// the cursor, the cursor on it.
    fn show_entry_folder(&mut self) {
        let panel = self.active_panel();
        if !panel.is_list() {
            self.status = Some(
                crate::i18n::t(
                    "찾기 목록에서만 쓸 수 있음",
                    "Only for a list of found files",
                )
                .into(),
            );
            return;
        }
        let Some(e) = panel.current() else {
            return;
        };
        let path = panel.entry_path(e);
        self.go_to_found(&path);
    }
}
