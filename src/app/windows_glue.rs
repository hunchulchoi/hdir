//! Which windows are open, whether one of them takes what is typed, and what waits
//! until they are closed.

use super::*;
use crate::toolwin::Kind;

impl App {
    /// Nothing else has the keyboard: no dialog, prompt, command line, page
    /// or menu a question could take keys from, nor one about to come back.
    pub(super) fn calm(&self) -> bool {
        self.windows_in_the_way() == 0
    }

    /// The windows that have the screen or the keyboard, a bit for each. The
    /// lowest bit is the full screen log follow (see [`view_name`]). The
    /// tool windows are not among them: a question opens over those.
    pub(super) fn windows_in_the_way(&self) -> u32 {
        [
            self.follow_full(),
            self.viewer.is_some(),
            self.dialog.is_some(),
            self.under_quit.is_some(),
            self.cmdline.is_some(),
            self.filter_input.is_some(),
            self.tree.is_some(),
            self.screen.is_some(),
            self.follow.as_ref().is_some_and(|f| f.core.input.is_some()),
            self.pane_typing(),
            self.search.is_some(),
            self.jump.is_some(),
            self.palette.is_some(),
            self.dir_jump.is_some(),
            // the diff over the Git window is a view inside it
            self.compare.is_some() && self.git.is_none() || self.env_compare.is_some(),
            self.dircmp.is_some(),
            self.cleanup.is_some(),
            self.rename.is_some(),
            self.menu.is_some(),
            self.job_list.is_some(),
            self.alias_view.is_some(),
            self.props.open.is_some(),
            self.server_ui.form.is_some(),
            self.cron_form.is_some()
                || self.env_form.is_some()
                || self.git_write.form.is_some()
                || self.plugin_acts.form.is_some(),
        ]
        .iter()
        .rev()
        .fold(0, |bits, &open| (bits << 1) | u32::from(open))
            | if self.git_takes_keys() && self.git.as_ref().is_some_and(GitPane::asks) {
                TRUST_BIT
            } else {
                0
            }
            | if self.shell_takes_keys() {
                SHELL_BIT
            } else {
                0
            }
            | if self.jobwin.is_open() || self.quit_block.is_open() {
                jobwin_glue::WINDOW_BIT
            } else {
                0
            }
    }

    /// A filter is being typed in the tool window that has the keys.
    pub(super) fn pane_typing(&self) -> bool {
        self.tool_window()
            .is_some_and(|kind| self.tool_typing(kind))
    }

    /// The window of `kind` is one in which something is being typed.
    pub(super) fn tool_typing(&self, kind: Kind) -> bool {
        (match kind {
            Kind::Git => self.git.as_ref().is_some_and(GitPane::typing),
            Kind::FailureLog => self.faillog.as_ref().is_some_and(|p| p.typing()),
            Kind::Journal => self.journal_win.as_ref().is_some_and(|p| p.typing()),
            Kind::Settings => self.setting_win.as_ref().is_some_and(|p| p.typing()),
            Kind::Docker => self.docker.as_ref().is_some_and(DockerPane::typing),
            Kind::Services => self.services.as_ref().is_some_and(ServicesPane::typing),
            Kind::Packages => self.packages.as_ref().is_some_and(PackagesPane::typing),
            Kind::Env => self.env.as_ref().is_some_and(EnvPane::typing),
            Kind::Wiki => self
                .wiki_win
                .as_ref()
                .is_some_and(crate::wiki_view::WikiPane::typing),
            Kind::Plugin => self.plugin.as_ref().is_some_and(|p| p.typing()),
            Kind::Monitor => self.monitor.as_ref().is_some_and(|p| p.typing_now()),
            Kind::Cron | Kind::DiskUsage | Kind::Companion | Kind::Recipes => false,
        }) || self.open_tool_log().is_some_and(FollowPane::typing)
    }

    /// The login, editor or program that waits for the windows to close,
    /// and how the note says it.
    pub(super) fn what_waits(&self) -> Option<(Ticket, String)> {
        let clean = |name: &OsStr| crate::search_view::clean(&name.to_string_lossy());
        if let Some(job) = self.pending_master.front()
            && self.connecting[job.idx] == Some(job.attempt)
        {
            let name = crate::search_view::clean(job.name());
            return Some((
                Ticket::Login(job.attempt),
                crate::tr!(
                    "{name} 연결이 비밀번호 입력을 기다림",
                    "{name} waits for a password"
                ),
            ));
        }
        if let Some(ask) = &self.waiting_ask {
            let name = clean(ask.remote.file_name().unwrap_or_default());
            return Some((
                Ticket::Ask(ask.ticket),
                crate::tr!(
                    "{name} sudoedit 확인이 기다림",
                    "The sudoedit question for {name} waits"
                ),
            ));
        }
        if let Some((ticket, _)) = &self.sudo_delete_ask {
            return Some((
                Ticket::Ask(*ticket),
                crate::tr!(
                    "sudo 삭제 확인이 기다림",
                    "The question about deleting with sudo waits"
                ),
            ));
        }
        if let Some(w) = &self.waiting_edit
            && !self.clear_for(w)
        {
            let name = clean(&w.job.name);
            return Some((
                Ticket::Edit(w.ticket),
                crate::tr!("{name} 편집기가 기다림", "The editor for {name} waits"),
            ));
        }
        if let Some(w) = &self.waiting_wiki_edit
            && self.windows_in_the_way() != 0
        {
            let name = crate::search_view::clean(&w.folder.display().to_string());
            return Some((
                Ticket::Edit(w.ticket),
                crate::tr!(
                    "위키 편집기가 기다림: {name}",
                    "The wiki editor waits: {name}"
                ),
            ));
        }
        let (ticket, job) = self.waiting_run.as_ref()?;
        let name = clean(&job.name);
        Some((
            Ticket::Run(*ticket),
            crate::tr!("{name} 실행이 기다림", "{name} waits to be run"),
        ))
    }

    /// Say that something waits for the windows to close: once, and again
    /// when the windows in the way are other ones.
    pub(super) fn note_waiting(&mut self) -> bool {
        let windows = self.windows_in_the_way();
        if windows == 0 {
            return false;
        }
        let Some((ticket, what)) = self.what_waits() else {
            return false;
        };
        if self.waiting_said == Some((ticket, windows)) {
            return false;
        }
        self.waiting_said = Some((ticket, windows));
        let what = match &self.waiting_instead {
            Some((t, gone)) if *t == ticket => format!("{gone} · {what}"),
            _ => what,
        };
        let close = match view_name(windows) {
            Some(view) => crate::tr!(
                "{view} 화면을 닫으면 계속",
                "close the {view} view to go on"
            ),
            None if windows == SHELL_BIT => crate::i18n::t(
                "셸에서 파일로 나가면 계속: \\ Tab",
                "goes on when you leave the shell: \\ Tab",
            )
            .to_string(),
            None if windows & !TYPING_BITS == 0 => crate::i18n::t(
                "검색·필터 입력을 끝내면 계속: Enter·Esc",
                "goes on when the search or filter input ends: Enter or Esc",
            )
            .to_string(),
            None => crate::i18n::t("창을 닫으면 계속", "close the window to go on").to_string(),
        };
        self.status = Some(format!("{what} ({close})"));
        true
    }
}
