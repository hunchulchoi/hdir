//! What each action of the panels does.

use super::*;

impl App {
    /// Run a panel-context action.
    pub(super) fn panel_action(&mut self, action: Action) {
        // another window takes its place, or the reason, which it covers
        use Action as A;
        if self.tool_beside().is_none()
            && matches!(
                action,
                A::Git
                    | A::Cron
                    | A::Docker
                    | A::Services
                    | A::Packages
                    | A::Monitor
                    | A::DiskUsage
                    | A::FollowLog
            )
        {
            self.faillog = None;
            self.journal_win = None;
            self.leave_setting_win();
        }
        self.before_command(Some(action));
        // what the menus show dim, with the reason they give
        if let Some(why) = self.why_not(Context::Panel, action) {
            self.status = Some(why);
            if action == Action::Env {
                self.look_for_env_file();
            }
            return;
        }
        let page = self.page_height.max(1);
        let remote_here = self.active_panel().location.is_remote();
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
                } else if self.stop_remote_delete() {
                    self.status = Some(crate::i18n::t("취소 중…", "Cancelling…").into());
                } else if let Some(id) = self.beside().first().map(|b| b.id) {
                    if self.panel_esc_spares(id) {
                        self.say_esc_spares();
                    } else {
                        self.cancel_beside(id);
                    }
                } else if self.active_panel().filter().is_some() {
                    // the whole list first, and one more Esc is another step
                    if self.key_held == KeyHeld::Maybe {
                        // (a quick second Esc is told what it takes)
                        self.status = Some(
                            crate::i18n::t(
                                "Esc를 놓았다가 다시 누르면 필터가 풀림",
                                "Let go of Esc and press it again to clear the filter",
                            )
                            .into(),
                        );
                    } else if !self.esc_spares_filter && self.key_held == KeyHeld::No {
                        self.key_cleared = true;
                        let active = self.active;
                        self.panels[active].clear_filter();
                        self.status = Some(crate::i18n::t("필터를 풂", "Filter cleared").into());
                    }
                } else if self.active_panel().is_list()
                    && self.key_held != KeyHeld::Yes
                    && !(self.key_held == KeyHeld::Maybe && self.key_cleared)
                {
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
            Action::Delete => self.open_trash(),
            // A remote panel has no trash, so F8 already deletes for good there.
            Action::DeletePermanent if remote_here => self.open_trash(),
            Action::DeletePermanent => self.open_delete_permanent(),
            Action::Quit => self.quit_or_ask(Leaving::Cd, Context::Panel),
            Action::QuitNoCd => self.quit_or_ask(Leaving::NoCd, Context::Panel),
            Action::Restart => self.quit_or_ask(Leaving::Restart, Context::Panel),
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
            Action::LeaveServer => self.switch_local(self.active),
            Action::Locations => self.open_location_menu(self.active),
            Action::OpenWith => self.open_with_menu(),
            Action::Menu => self.open_main_menu(),
            Action::Help => self.open_help(),
            Action::Favorites => self.open_favorites_here(),
            Action::Hotlist1
            | Action::Hotlist2
            | Action::Hotlist3
            | Action::Hotlist4
            | Action::Hotlist5
            | Action::Hotlist6
            | Action::Hotlist7
            | Action::Hotlist8
            | Action::Hotlist9 => self.jump_favorite(action.hotlist_number().unwrap_or(0)),
            Action::History => self.open_history_here(),
            Action::Tree => self.open_tree(),
            Action::FindFiles => self.open_find_files(),
            Action::FindComputer => self.open_find_computer(""),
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
            Action::PreviewFull => self.toggle_preview_full(),
            Action::ThirdColumn => self.toggle_third_column(),
            Action::PanelCount => self.toggle_panel_count(),
            Action::ToggleMouse => self.toggle_mouse(),
            Action::FollowLog => self.toggle_follow(),
            Action::DiskUsage => self.toggle_du(),
            Action::Monitor => self.toggle_monitor(),
            Action::SystemMonitor => self.open_system_monitor(),
            Action::Docker => self.toggle_docker(),
            Action::Services => self.toggle_services(),
            Action::Packages => self.toggle_packages(),
            Action::Cron => self.toggle_cron(),
            Action::Env => self.toggle_env(),
            Action::CompanionTools => self.toggle_companion(),
            Action::Recipes => self.toggle_recipes(),
            Action::Wiki => self.toggle_wiki(),
            Action::FailureLog => self.toggle_faillog(),
            Action::Journal => self.toggle_journal(),
            Action::Settings => self.toggle_settings(),
            Action::Plugins => self.toggle_plugins(),
            Action::Readme => self.open_bundled_readme(),
            Action::Git => self.toggle_git(),
            Action::CleanDownloads => self.open_cleanup_downloads(),
            Action::CleanFolder => self.open_cleanup_folder(),
            Action::Update => self.open_update(),
            Action::EditConfig => self.edit_config(),
            // (a folder change in flight is read first, not replaced)
            Action::Reload => {
                self.status = None;
                self.reload_after_op(self.active, None);
                self.refresh_active_wiki();
            }
            Action::CycleColumns => self.cycle_columns(),
            Action::CopyPath => self.copy_path(),
            Action::Pack => self.open_pack(),
            Action::Unpack => self.open_unpack(),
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
            // (refused above, with the reason)
            Action::EmptyTrash
            | Action::SelectOlder
            | Action::Confirm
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
            | Action::ToggleEnvMask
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
        let Some(e) = panel.current() else {
            return;
        };
        let path = panel.entry_path(e);
        self.go_to_found(&path);
    }
}
