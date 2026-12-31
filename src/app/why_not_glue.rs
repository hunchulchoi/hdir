//! Whether an action works where the panels are now, and why not (HDIR-424).
//!
//! There is this one place: the menus, the help page and the key bars show an
//! action it refuses dim, and [`App::panel_action`], [`App::trash_action`]
//! and [`App::viewer_action`] ask it before they do anything. So what is
//! shown and what a key does cannot differ, and a key that does nothing says
//! why. It runs while drawing: everything is decided from memory, never by
//! asking a disk or a server.

use super::*;
use crate::i18n::t;
use crate::keymap::with_key_names;
use crate::leader::Cmd;
use crate::toolwin::Kind;

/// Said for an action the screen has no use for at all.
fn not_here() -> String {
    t("이 화면에서 못 씀", "Not available here").into()
}

fn no_shell_in_trash() -> String {
    t(
        "휴지통에서는 셸을 열 수 없음",
        "Cannot open a shell in the trash",
    )
    .into()
}

pub(super) fn busy_now() -> String {
    t("작업 진행 중", "Operation in progress").into()
}

/// What an action is worth on a panel of a server without `sh` (SFTP).
enum OnSftp {
    Works,
    /// Changes something there: steps 3 and 4 of docs/sftp.md.
    NotYet,
    /// Copy and move: from there and into there.
    Transfer,
    /// Writes into the other panel only.
    Into,
    /// Needs a shell on the server, for good.
    NoSh,
    /// A window that needs one; its key still closes it.
    Window(Kind),
    /// The monitor: such a window, but on a Windows server it asks PowerShell.
    Monitor,
}

/// No wildcard: a new `Action` does not compile until it is decided here.
fn on_sftp(action: Action) -> OnSftp {
    use Action::*;
    match action {
        Copy | Move => OnSftp::Transfer,
        Unpack => OnSftp::Into,
        Delete | DeletePermanent | Rename | Mkdir | NewFile | Edit => OnSftp::Works,
        Chmod | Chown | ToggleExec | MultiRename | MakeSymlink | Pack => OnSftp::NotYet,
        Subshell | PanelShell | FollowLog | FindFiles | FindComputer | SystemMonitor | Checksum
        | CompareChecksum | OpenTerminal | OpenIde => OnSftp::NoSh,
        DiskUsage => OnSftp::Window(Kind::DiskUsage),
        Monitor => OnSftp::Monitor,
        Docker => OnSftp::Window(Kind::Docker),
        Services => OnSftp::Window(Kind::Services),
        Packages => OnSftp::Window(Kind::Packages),
        Cron => OnSftp::Window(Kind::Cron),
        Plugins => OnSftp::Window(Kind::Plugin),

        // reading and moving about, and what has its own reason already
        CursorUp | CursorDown | PageUp | PageDown | Home | End | Enter | Parent | SwitchPanel
        | FocusLeft | FocusRight | ToggleSelect | SelectSameExt | UnselectSameExt | SelectAll
        | SelectPattern | UnselectPattern | InvertSelect | Menu | Help | Quit | QuitNoCd
        | Restart | CommandLine | ToggleMode | ConnectLeft | ConnectRight | LeaveServer
        | Locations | Favorites | History | DirJump | CommandPalette | Aliases | Sort | Filter
        | PanelCount | ContextMenu | FailureLog | Settings | Readme | GoToPath | CleanDownloads
        | CancelJob | JobList | Confirm | Cancel | EditConfig | Reload | Properties | View
        | OpenWith | ShowFolder | CompareFiles | CompareDirs | GoHome | ToggleHidden | CopyPath
        | CopyPathMenu | TrashView | Tree | FileJump | CleanFolder | Git | Env | CompanionTools
        | Wiki | QuickView | PreviewFull | ToggleMouse | ThirdColumn | CycleColumns | Undo
        | Update | Hotlist1 | Hotlist2 | Hotlist3 | Hotlist4 | Hotlist5 | Hotlist6 | Hotlist7
        | Hotlist8 | Hotlist9 | EmptyTrash | SelectOlder | FeedPanel | SearchRegex | SearchCase
        | FollowPause | FollowFilter | FollowFull | DirToRight | DirToLeft | DirSkip | DirClear
        | DirApply | DirShowOnlyLeft | DirShowOnlyRight | DirShowSame | DirShowNewer
        | DirShowDiffer | DirSubdirs | DirContent | NextHunk | PrevHunk | ToggleEqual
        | ToggleMarkdown | ToggleJson | ToggleEnvMask | Expand | Collapse | ExpandAll
        | CollapseAll | ScrollLeft | ScrollRight | Search | SearchNext | ItemUp | ItemDown
        | Separator | AddLabeled | AddPair | AddPairLabeled => OnSftp::Works,
    }
}

fn needs_a_file() -> String {
    t(
        "파일에 커서를 두고 누르세요 (폴더는 해당 없음)",
        "Put the cursor on a file (folders do not count)",
    )
    .into()
}

impl App {
    /// Why `action` does nothing now in `ctx`, or `None` when it works.
    pub(super) fn why_not(&self, ctx: Context, action: Action) -> Option<String> {
        match ctx {
            // (the shell's menu runs the panel's actions)
            Context::Panel | Context::Shell => self.why_not_panel(action),
            Context::Trash => self.why_not_trash(action),
            Context::Viewer => self.why_not_viewer(action),
            _ => self.why_not_window(ctx, Cmd::Action(action)),
        }
    }

    /// [`App::why_not`] for an entry of a leader menu.
    pub(super) fn why_not_cmd(&self, ctx: Context, cmd: Cmd) -> Option<String> {
        match cmd {
            Cmd::Action(action) => self.why_not(ctx, action),
            Cmd::Sort(_)
            | Cmd::SortDown(_)
            | Cmd::SortReverse
            | Cmd::SortDefault
            | Cmd::Key(_)
            | Cmd::Letter(_) => self.why_not_window(ctx, cmd),
        }
    }

    /// A tool window's own view knows what its commands have to do.
    fn why_not_window(&self, ctx: Context, cmd: Cmd) -> Option<String> {
        match ctx {
            Context::Env => match cmd {
                Cmd::Letter(c) => self.env_why_not(c),
                _ => None,
            },
            Context::Docker => self.docker.as_ref()?.why_not(cmd),
            Context::Services => self.services.as_ref()?.why_not(cmd),
            Context::Packages => self.packages.as_ref()?.why_not(cmd),
            Context::Cron => self.cron.as_ref()?.why_not(cmd),
            Context::Git => {
                let place = (cmd == Cmd::Letter('n')).then(|| self.why_no_clone());
                let pane = self.git.as_ref()?;
                (place.flatten()).or_else(|| pane.why_not(cmd, self.git_write.running()))
            }
            Context::Plugin => self.plugin.as_ref()?.why_not(cmd),
            Context::Wiki => self.wiki_why_not(cmd),
            Context::Search => self.why_not_search(cmd),
            Context::Cleanup => self.why_not_cleanup(cmd),
            _ => None,
        }
    }

    /// No wildcard: a new `Action` does not compile until it is decided here.
    fn why_not_panel(&self, action: Action) -> Option<String> {
        use Action::*;
        let (here, other) = (self.active_panel(), self.other_panel());
        // (`CompareFiles` may take two files of this panel: it asks itself)
        if matches!(action, Copy | Move | CompareDirs | CompareChecksum)
            && let Some(why) = self.why_no_other_files()
        {
            return Some(why);
        }
        if let Some(why) = self.why_not_over_sftp(action) {
            return Some(why);
        }
        if let Some(block) = archive_block(
            action,
            here.location.is_archive(),
            other.location.is_archive(),
        ) {
            return Some(match block {
                ArchiveBlock::ReadOnly => archive_read_only(),
                ArchiveBlock::Unsupported => archive_unsupported(),
            });
        }
        if let Some(block) = crate::feed::list_block(action, here.is_list(), other.is_list()) {
            return Some(block.text().into());
        }
        // (the shell's menu can be open beside the trash view)
        let in_trash = self.trash_views[self.active].is_some();
        let not_remote = |ko, en| here.location.is_remote().then(|| t(ko, en).to_string());
        match action {
            // what is selected, or the entry under the cursor
            Copy | Move => self.why_no_transfer(),
            Delete | Chmod | Chown | ToggleExec => self
                .why_no_perms(action)
                .or_else(|| self.why_nothing_taken())
                .or_else(|| self.why_disconnected()),
            // a server has no trash: there it is the same as `Delete`
            DeletePermanent if here.location.is_remote() => {
                self.why_nothing_taken().or_else(|| self.why_disconnected())
            }
            // never next to another job, and never waiting in line
            DeletePermanent => {
                (self.busy().then(|| self.perm_busy_msg())).or_else(|| self.why_nothing_taken())
            }
            CopyPath | CopyPathMenu => self.why_nothing_taken(),
            Pack => match &self.pack {
                Some(_) => Some(
                    t(
                        "이전 압축 작업이 아직 진행 중",
                        "An archive creation is already running",
                    )
                    .into(),
                ),
                None => not_remote(
                    "원격 패널에서는 압축 생성을 아직 지원하지 않음",
                    "Creating archives from a remote panel is not supported yet",
                )
                .or_else(|| self.why_nothing_taken()),
            },
            Unpack => self.unpack_targets().err(),
            MultiRename => not_remote(
                "원격 패널에서는 아직 지원하지 않음",
                "Not supported on remote panels yet",
            )
            .or_else(|| self.busy().then(busy_now))
            .or_else(|| self.why_nothing_taken()),

            // hdir's own file, wherever the panel is
            EditConfig if self.config_dir.is_none() => {
                Some(t("설정 폴더를 알 수 없음", "The config folder is unknown").into())
            }
            // (the file is looked at on the UI thread)
            EditConfig => self
                .config_hangs()
                .then(|| super::start_glue::not_answering().into()),

            Reload => in_trash
                .then(|| t("휴지통에서는 사용할 수 없음", "Not available in trash").into())
                .or_else(|| self.why_disconnected()),

            // the entry under the cursor
            Rename => self.why_no_entry().or_else(|| self.why_disconnected()),
            Properties => self.why_no_entry(),
            MakeSymlink => self
                .why_no_perms(action)
                .or_else(|| self.why_no_entry())
                .or_else(|| self.why_disconnected()),
            ShowFolder if !here.is_list() => Some(
                t(
                    "찾기 목록에서만 쓸 수 있음",
                    "Only for a list of found files",
                )
                .into(),
            ),
            ShowFolder => self.why_no_entry(),

            // the file under the cursor
            View => self.why_no_view(),
            Edit => self
                .why_no_file()
                .or_else(|| self.why_disconnected())
                .or_else(|| {
                    // (a server's file is fetched first)
                    if here.location.is_remote() {
                        return self.busy().then(busy_now);
                    }
                    crate::platform::plain_only(&self.current_file()?).err()
                }),
            OpenWith => self.why_no_file().or_else(|| self.why_disconnected()),
            SelectSameExt | UnselectSameExt => self.why_no_file(),
            CompareFiles => self.compare_targets().err(),
            Checksum => self.cursor_local_file(self.active).err(),
            CompareChecksum => {
                (self.cursor_local_file(0).err()).or_else(|| self.cursor_local_file(1).err())
            }
            FollowLog => self.why_no_follow(),

            // the folder, or the server it is on
            Mkdir | NewFile | FindFiles | GoHome | ToggleHidden | Tree => self.why_disconnected(),
            Parent if !here.is_list() && here.cwd.parent().is_none() => Some({
                let top = t(
                    "맨 위 폴더라 더 올라갈 곳이 없음",
                    "This is the top folder: nothing is above it",
                );
                match self.way_out_of_server(self.active) {
                    Some(way) => format!("{top} · {way}"),
                    None => top.into(),
                }
            }),
            LeaveServer => (!here.location.is_remote()).then(|| {
                t(
                    "서버 패널에서만 쓰는 명령: 이 컴퓨터의 폴더를 보고 있음",
                    "Only on a server panel: this one shows this computer",
                )
                .into()
            }),
            TrashView => not_remote("원격: 휴지통 없음", "Remote: no trash"),
            FileJump => not_remote(
                "원격 패널에서는 파일 점프를 아직 지원하지 않음",
                "Jumping to a file is not available on remote panels yet",
            ),
            FindComputer => not_remote(
                "이 컴퓨터의 색인에서 찾는 것이라 서버 패널에서는 못 씀",
                "It asks the index of this computer: not on a server panel",
            ),
            CompareDirs => self.why_no_dircmp(),
            CleanFolder => (!matches!(here.location, Location::Local)).then(|| {
                t(
                    "로컬 폴더에서만 정리할 수 있음",
                    "Cleanup only works for local folders",
                )
                .into()
            }),
            // (a window that is there: its key closes it or goes to it)
            Git if self.tool_only_toggles(Kind::Git) => None,
            Git => (!matches!(here.location, Location::Local)).then(|| {
                t(
                    "이 컴퓨터의 폴더에서만 됩니다 (서버·압축·목록 패널은 안 됨)",
                    "Only in a folder of this computer (no server, archive or list)",
                )
                .into()
            }),
            Env if self.tool_only_toggles(Kind::Env) => None,
            Env if in_trash => Some(
                t(
                    "휴지통에서는 .env 창을 열 수 없음",
                    "Cannot open the .env window in the trash",
                )
                .into(),
            ),
            Env if !matches!(here.location, Location::Local) => Some(
                t(
                    "이 컴퓨터의 폴더에서만 됩니다 (서버·압축·목록 패널은 안 됨)",
                    "Only in a folder of this computer (no server, archive or list)",
                )
                .into(),
            ),
            // (read with the listing, also when hidden files are not shown)
            Env => (here.env_file == Some(false)).then(|| {
                let none = t("이 폴더에 .env 파일이 없음", "No .env file in this folder");
                match self.label_for(Context::Panel, NewFile) {
                    Some(key) => crate::tr!("{none} (새 파일: {key})", "{none} (new file: {key})"),
                    None => none.into(),
                }
            }),
            Plugins if self.tool_only_toggles(Kind::Plugin) => None,
            Plugins => self.why_no_plugins(),
            CompanionTools if self.tool_only_toggles(Kind::Companion) => None,
            CompanionTools => not_remote(
                "동반 도구는 이 컴퓨터에서만 쓸 수 있음",
                "Companion tools are only available on this computer",
            ),
            Wiki if self.tool_only_toggles(Kind::Wiki) => None,
            Wiki => match &here.location {
                Location::Remote(s) if !s.is_alive() => {
                    Some(t("서버 연결이 끊어졌음", "Not connected to the server").into())
                }
                _ => None,
            },
            OpenIde if here.is_list() => Some(
                t(
                    "검색 결과 목록에서는 IDE를 열 수 없음",
                    "Cannot open an IDE on a search result list",
                )
                .into(),
            ),
            OpenIde => not_remote(
                "원격 패널에서는 IDE를 열 수 없음",
                "Cannot open an IDE on a remote panel",
            )
            .or_else(|| self.why_folder_misread()),
            OpenTerminal if here.is_list() => Some(
                t(
                    "검색 결과 목록에서는 새 터미널을 열 수 없음",
                    "Cannot open a terminal on a search result list",
                )
                .into(),
            ),
            OpenTerminal => not_remote(
                "원격 패널에서는 새 터미널을 열 수 없음",
                "Cannot open a terminal on a remote panel",
            )
            .or_else(|| self.why_folder_misread()),
            Subshell if in_trash => Some(no_shell_in_trash()),
            Subshell => self.why_no_subshell(),
            PanelShell => self.why_no_panel_shell(),

            // windows: the key that opened one closes it wherever the panel is
            DiskUsage if self.tool_only_toggles(Kind::DiskUsage) => None,
            DiskUsage if in_trash => Some(
                t(
                    "휴지통에서는 용량을 분석할 수 없음",
                    "Cannot measure the trash view",
                )
                .into(),
            ),
            SystemMonitor if in_trash => Some(
                t(
                    "휴지통에서는 시스템 모니터를 열 수 없음",
                    "Cannot open the system monitor in the trash",
                )
                .into(),
            ),
            DiskUsage if here.location.is_archive() => Some(
                t(
                    "압축 파일 안에서는 용량을 분석할 수 없음",
                    "Cannot measure the inside of an archive",
                )
                .into(),
            ),
            DiskUsage | SystemMonitor => self.why_disconnected(),
            Docker if self.tool_only_toggles(Kind::Docker) => None,
            Services if self.tool_only_toggles(Kind::Services) => None,
            Packages if self.tool_only_toggles(Kind::Packages) => None,
            Cron if self.tool_only_toggles(Kind::Cron) => None,
            Packages | Docker | Services | Cron => self.why_disconnected(),

            // the screen
            QuickView => (self.mode == Mode::Dev).then(|| {
                t(
                    "개발 모드는 이미 미리보기를 보여 줌",
                    "Dev mode already shows a preview",
                )
                .into()
            }),
            PreviewFull => (!self.has_preview()).then(|| self.why_no_preview()),
            ToggleMouse => self.in_window.then(|| {
                t(
                    "창에서는 마우스가 언제나 켜져 있음",
                    "The mouse is always on in the window",
                )
                .into()
            }),
            ThirdColumn => (self.mode != Mode::Classic).then(|| {
                t(
                    "정보 열은 클래식 화면에만 있음",
                    "The info column is only in the Classic screen",
                )
                .into()
            }),
            CycleColumns => self.why_no_column_set(),

            Undo => self.why_no_undo(),
            Update => self.why_no_update(),
            Hotlist1 | Hotlist2 | Hotlist3 | Hotlist4 | Hotlist5 | Hotlist6 | Hotlist7
            | Hotlist8 | Hotlist9 => {
                let n = action.hotlist_number().unwrap_or(0);
                self.favorites
                    .numbered_entry(n)
                    .is_none()
                    .then(|| crate::tr!("즐겨찾기 {n}번이 없음", "There is no favorite number {n}"))
            }

            // the trash view has them
            EmptyTrash => Some(
                with_key_names(t(
                    "휴지통 보기(Alt+F8)에서 비울 수 있음",
                    "Empty it from the trash view (Alt+F8)",
                ))
                .into(),
            ),
            SelectOlder => Some(
                with_key_names(t(
                    "휴지통 보기(Alt+F8)에서 쓸 수 있음",
                    "Available in the trash view (Alt+F8)",
                ))
                .into(),
            ),

            // they work anywhere. `CancelJob` is Esc: pressed with nothing to
            // stop it is no question that wants an answer
            CursorUp | CursorDown | PageUp | PageDown | Home | End | Enter | Parent
            | SwitchPanel | FocusLeft | FocusRight | ToggleSelect | Menu | Help | Quit
            | QuitNoCd | Restart | CommandLine | ToggleMode | ConnectLeft | ConnectRight
            | Locations | Favorites | History | DirJump | CommandPalette | Aliases | Sort
            | Filter | SelectPattern | UnselectPattern | InvertSelect | SelectAll | PanelCount
            | Monitor | ContextMenu | FailureLog | Settings | Readme | GoToPath
            | CleanDownloads | CancelJob | JobList | Confirm | Cancel => None,

            // keys of other screens
            FeedPanel | SearchRegex | SearchCase | FollowPause | FollowFilter | FollowFull
            | DirToRight | DirToLeft | DirSkip | DirClear | DirApply | DirShowOnlyLeft
            | DirShowOnlyRight | DirShowSame | DirShowNewer | DirShowDiffer | DirSubdirs
            | DirContent | NextHunk | PrevHunk | ToggleEqual | ToggleMarkdown | ToggleJson
            | ToggleEnvMask | Expand | Collapse | ExpandAll | CollapseAll | ScrollLeft
            | ScrollRight | Search | SearchNext | ItemUp | ItemDown | Separator | AddLabeled
            | AddPair | AddPairLabeled => Some(not_here()),
        }
    }

    fn why_not_over_sftp(&self, action: Action) -> Option<String> {
        let sftp = |p: &Panel| p.location.session().is_some_and(|s| s.is_sftp());
        let here = sftp(self.active_panel());
        let there = sftp(self.other_panel());
        let not_yet = || crate::sftp_panel::not_yet_msg().to_string();
        let no_sh = || crate::session::no_sh_msg().to_string();
        match on_sftp(action) {
            OnSftp::Works => None,
            OnSftp::NotYet => here.then(not_yet),
            // between an SFTP server and this computer
            OnSftp::Transfer => {
                use crate::vfs::Location::{List, Local};
                if !(here || there) {
                    return None;
                }
                let from = &self.active_panel().location;
                let to = &self.other_panel().location;
                if from.is_remote() && to.is_remote() {
                    return Some(crate::sftp_copy::server_to_server_msg().into());
                }
                let works = match here {
                    true => matches!(to, Local),
                    false => matches!(from, Local | List(_)),
                };
                (!works).then(not_yet)
            }
            OnSftp::Into => (here || there).then(not_yet),
            OnSftp::NoSh => {
                // the key answers a waiting question, or goes to a shell that
                // is open already
                let elsewhere = match action {
                    Action::Subshell => self.question_for_the_shell_key(),
                    Action::PanelShell => self.shell_pane.is_some(),
                    Action::FollowLog => self.follow.is_some(),
                    _ => false,
                };
                (here && !elsewhere).then(no_sh)
            }
            OnSftp::Window(kind) => (here && !self.tool_only_toggles(kind)).then(no_sh),
            OnSftp::Monitor => {
                let session = self.active_panel().location.session();
                let works = session.is_some_and(|s| s.has_powershell())
                    || self.tool_only_toggles(Kind::Monitor);
                (here && !works).then(no_sh)
            }
        }
    }

    /// How to leave the server panel `idx` shows, for a line that has room for
    /// more; `None` on this computer.
    pub(super) fn way_out_of_server(&self, idx: usize) -> Option<String> {
        self.panels[idx].location.is_remote().then(|| {
            let key = self.label_for(Context::Panel, Action::LeaveServer);
            // (without the leader menu, the command line has it)
            let key = key.unwrap_or_else(|| ":exit".into());
            crate::tr!("나오기 {key}", "leave: {key}")
        })
    }

    /// The active panel's server is gone.
    fn why_disconnected(&self) -> Option<String> {
        let session = self.active_panel().location.session()?;
        (!session.is_alive()).then(|| disconnected_msg().into())
    }

    /// Nothing is selected, and the cursor is on nothing that can be taken.
    pub(super) fn why_nothing_taken(&self) -> Option<String> {
        let selected = &self.active_panel().selected;
        (selected.is_empty() && self.why_no_entry().is_some()).then(|| {
            t(
                "고른 항목이 없음: 파일이나 폴더에 커서를 두거나 선택하세요",
                "Nothing chosen: put the cursor on a file or folder, or select some",
            )
            .into()
        })
    }

    /// The cursor is on `..`, or on nothing.
    fn why_no_entry(&self) -> Option<String> {
        let entry = self.active_panel().current();
        entry.is_none_or(|e| e.kind == EntryKind::Parent).then(|| {
            t(
                "파일이나 폴더에 커서를 두고 누르세요",
                "Put the cursor on a file or folder",
            )
            .into()
        })
    }

    fn why_no_file(&self) -> Option<String> {
        self.current_file().is_none().then(needs_a_file)
    }

    pub(super) fn why_no_view(&self) -> Option<String> {
        let here = self.active_panel();
        let link = |e: &crate::panel::Entry| matches!(e.kind, EntryKind::Symlink { .. });
        if here.location.is_archive() && here.current().is_some_and(link) {
            return Some(t("링크는 열지 않음", "Links are not opened").into());
        }
        self.why_no_file().or_else(|| self.why_disconnected())
    }

    fn why_no_transfer(&self) -> Option<String> {
        let (here, other) = (&self.active_panel().location, &self.other_panel().location);
        if let Some(why) = self.why_nothing_taken() {
            return Some(why);
        }
        if here.is_archive() && other.is_remote() {
            return Some(
                t(
                    "압축 파일에서 원격 패널로는 복사할 수 없음",
                    "Cannot copy from an archive to a remote panel",
                )
                .into(),
            );
        }
        let gone = |l: &Location| l.session().is_some_and(|s| !s.is_alive());
        if gone(here) || gone(other) {
            return Some(disconnected_msg().into());
        }
        // files of many folders land in one: only a plain local folder
        (here.is_list() && !matches!(other, Location::Local)).then(|| {
            t(
                "찾기 목록은 로컬 폴더로만 복사·이동할 수 있음",
                "A found-files list can only be copied or moved to a local folder",
            )
            .into()
        })
    }

    /// The panel's file system has no such thing.
    fn why_no_perms(&self, action: Action) -> Option<String> {
        let caps = crate::perms::panel_caps(&self.active_panel().location);
        let (has, ko, en) = match action {
            Action::ToggleExec => (
                caps.chmod,
                "현재 패널에서는 실행 권한 토글을 지원하지 않음",
                "Execute permission toggle is not supported on this panel",
            ),
            Action::Chmod => (
                caps.chmod,
                "현재 패널에서는 chmod를 지원하지 않음",
                "chmod is not supported on this panel",
            ),
            Action::Chown => (
                caps.chown,
                "현재 패널에서는 chown을 지원하지 않음",
                "chown is not supported on this panel",
            ),
            Action::MakeSymlink => (
                caps.symlink,
                "현재 패널에서는 심볼릭 링크 생성을 지원하지 않음",
                "Creating symbolic links is not supported on this panel",
            ),
            _ => return None,
        };
        (!has).then(|| t(ko, en).into())
    }

    /// An open window is closed by the same key, whatever the cursor is on.
    fn why_no_follow(&self) -> Option<String> {
        if self.follow.is_some() {
            return None;
        }
        self.follow_target()
            .err()
            .map(String::from)
            .or_else(|| self.why_disconnected())
    }

    fn why_no_dircmp(&self) -> Option<String> {
        if self.panels.iter().any(|p| p.location.is_remote()) {
            return Some(
                t(
                    "원격 패널에서는 아직 지원하지 않음",
                    "Not supported on remote panels yet",
                )
                .into(),
            );
        }
        self.trash_views.iter().any(Option::is_some).then(|| {
            t(
                "휴지통 보기에서는 쓸 수 없음",
                "Not available in the trash view",
            )
            .into()
        })
    }

    fn why_no_subshell(&self) -> Option<String> {
        // the key answers a waiting question first
        if self.question_for_the_shell_key() {
            return None;
        }
        if self.active_panel().is_list() {
            return Some(
                t(
                    "검색 결과 목록에서는 셸을 열 수 없음",
                    "Cannot open a shell on a search result list",
                )
                .into(),
            );
        }
        self.why_disconnected()
            .or_else(|| self.why_folder_misread())
    }

    /// A program would be started in another folder than this one (Windows).
    fn why_folder_misread(&self) -> Option<String> {
        let here = self.active_panel();
        if here.location.is_remote() {
            return None;
        }
        crate::platform::plain_only(&here.cwd).err()
    }

    /// With a shell open the key goes to it from anywhere.
    fn why_no_panel_shell(&self) -> Option<String> {
        if self.shell_pane.is_some() {
            return None;
        }
        self.place_for_shell()
            .err()
            .map(String::from)
            .or_else(|| self.why_disconnected())
            .or_else(|| self.why_folder_misread())
    }

    fn why_no_column_set(&self) -> Option<String> {
        if self.mode == Mode::Dev {
            return Some(
                t(
                    "열 구성은 Classic 화면에서만 바뀜",
                    "Column sets only apply to the Classic screen",
                )
                .into(),
            );
        }
        (self.settings.columns.len() < 2).then(|| {
            t(
                "다른 열 구성이 없음 (설정 [columns] sets 참고)",
                "No other column set (see [columns] sets in the config)",
            )
            .into()
        })
    }

    fn why_not_trash(&self, action: Action) -> Option<String> {
        use Action::*;
        let view = self.trash_views[self.active].as_ref()?;
        match action {
            // all that is in it: not from a listing that is being read again
            // or could not be
            EmptyTrash => (view.why_unread())
                .or_else(|| self.busy().then(busy_now))
                .or_else(|| view.why_empty()),
            SelectOlder => view.why_unread().or_else(|| view.why_empty()),
            // what is listed; without anything, an unread trash is no empty one
            Copy | Enter => (self.busy().then(busy_now)).or_else(|| view.why_nothing()),
            Delete | DeletePermanent | SelectAll | ToggleSelect => view.why_nothing(),
            Subshell => Some(no_shell_in_trash()),
            PanelShell => self.why_no_panel_shell(),
            // its commands are the panel's; here Copy restores and Delete
            // purges, so the palette's labels would mislead
            CommandPalette => Some(
                t(
                    "휴지통에서는 명령 팔레트를 쓸 수 없음 (Esc로 나간 뒤 사용)",
                    "The command palette is not available in the trash (leave with Esc first)",
                )
                .into(),
            ),
            QuickView => self.why_not_panel(QuickView),
            FollowLog => self.why_no_follow(),
            // already in it, and what the view and its windows take
            TrashView | Cancel | Parent | SwitchPanel | PanelCount | FocusLeft | FocusRight
            | ContextMenu | Quit | QuitNoCd | Restart | JobList | Sort | CursorUp | CursorDown
            | PageUp | PageDown | Home | End => None,
            _ => Some(t("휴지통에서는 사용할 수 없음", "Not available in trash").into()),
        }
    }

    fn why_not_viewer(&self, action: Action) -> Option<String> {
        if action == Action::Edit {
            return self.viewer_readonly.map(viewer_read_only_msg);
        }
        let viewer = self.viewer.as_ref()?;
        viewer.why_not(action).map(String::from)
    }
}
