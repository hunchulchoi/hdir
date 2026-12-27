//! Commands and the shell that take the terminal over.

use super::*;

impl App {
    /// The queued one is the shell itself (HDIR-349), not a command line.
    pub fn has_pending_subshell(&self) -> bool {
        self.has_pending_shell() && self.pending_shell.as_ref().is_some_and(|j| j.cmd.is_none())
    }

    pub fn has_pending_shell(&self) -> bool {
        self.pending_shell.is_some() && self.terminal_free()
    }

    /// Run the queued command line command: `suspend` leaves the TUI, calls
    /// the closure (shell, then the exit code and a key prompt) and re-enters;
    /// then both panels reload and the exit code goes to the status line.
    pub fn run_shell(
        &mut self,
        suspend: impl FnOnce(&mut dyn FnMut() -> EditResult) -> std::io::Result<EditResult>,
    ) {
        let work = self.shell_work();
        self.run_here(work, suspend);
    }

    pub(super) fn shell_work(&mut self) -> Option<Work> {
        self.fail_box.hide();
        let job = self.pending_shell.take()?;
        let Some(cmd) = job.cmd else {
            return Some(self.subshell_work(job.cwd, job.session));
        };
        // A remote command runs through the local `ssh`; the local process
        // has no meaningful cwd of its own.
        let (argv, run_cwd) = match &job.session {
            Some(s) => (
                remote::remote_shell_argv(
                    &s.target,
                    &crate::platform::remote_bytes(job.cwd.as_os_str()),
                    &cmd,
                ),
                PathBuf::from("."),
            ),
            None => (cmdline::shell_argv(&self.shell_path, &cmd), job.cwd.clone()),
        };
        let title = cmd.clone();
        let work = Work::new(
            cmd,
            move |_, hands| {
                let r = hands.launcher.run_shell(&argv, &run_cwd);
                if let Ok(code) = &r {
                    hands.launcher.wait_key_after(*code);
                }
                r
            },
            |app, cmd, came, left| app.command_ran(&cmd, or_not_run(came), left),
        );
        Some(work.titled(title))
    }

    fn command_ran(
        &mut self,
        cmd: &str,
        result: Result<i32, String>,
        outcome: std::io::Result<()>,
    ) {
        self.reload_git();
        self.reload_both();
        if let Err(e) = &result
            && outcome.is_ok()
        {
            self.tell_not_started(cmd, e);
        }
        self.status = Some(match (outcome, result) {
            (Err(e), _) => crate::tr!("터미널 복귀 실패: {e}", "Terminal restore failed: {e}"),
            (Ok(_), Ok(code)) => {
                crate::tr!("종료 코드 {code}: {}", "Exit code {code}: {}", cmd)
            }
            (Ok(_), Err(e)) => crate::tr!("오류: {}: {e}", "Error: {}: {e}", cmd),
        });
    }

    /// The second half of [`open_subshell`](Self::open_subshell), with the
    /// TUI down: no key prompt after it, and what the shell ends with is that
    /// of its last command, so it is not told.
    fn subshell_work(&mut self, cwd: PathBuf, session: Option<Arc<RemoteSession>>) -> Work {
        let os = launcher::TargetOs::current();
        let (argv, run_cwd) = match &session {
            Some(s) => (
                remote::remote_login_shell_argv(
                    &s.target,
                    &crate::platform::remote_bytes(cwd.as_os_str()),
                ),
                PathBuf::from("."),
            ),
            None => (
                crate::subshell::local_argv(&self.shell_path, os),
                cwd.clone(),
            ),
        };
        let mut env = vec![(OsString::from(crate::subshell::ENV), OsString::from("1"))];
        // a folder reached through a link keeps its spelling in the shell
        if cfg!(unix) && session.is_none() {
            env.push(("PWD".into(), cwd.clone().into_os_string()));
        }
        let fallback = match &session {
            Some(_) => None,
            None => crate::subshell::fallback_argv(&self.shell_path, os),
        };
        let kind = match &session {
            // the server's shell is taken for a POSIX one
            Some(_) => cmdline::ShellKind::Posix,
            None => cmdline::shell_kind(&self.shell_path),
        };
        // (what is queued does not wait for the window's box, as this would say)
        let jobs = !self.batch_login && !self.blockers().is_empty();
        let banner = crate::subshell::banner(kind, jobs);
        let title = match &session {
            Some(s) => crate::tr!("셸: {}", "Shell: {}", s.target.host),
            None => String::new(),
        };
        let local = session.is_none();
        let program = argv[0].to_string_lossy().into_owned();
        let work = Work::new(
            (cwd, session),
            move |_, hands| {
                let launcher = &hands.launcher;
                launcher.say(&banner);
                // typed ahead at hdir: no command for the shell
                hands.discard();
                let mut r = crate::term::keeping_the_terminal(|| {
                    launcher.run_subshell(&argv, &run_cwd, &env)
                });
                if r.is_err()
                    && let Some(argv) = &fallback
                {
                    r = crate::term::keeping_the_terminal(|| {
                        launcher.run_subshell(argv, &run_cwd, &env)
                    });
                }
                // typed or pasted beyond `exit`: no keys for hdir
                hands.discard();
                // asked here, with the screen down: a drive that does not
                // answer has held up the start already
                let gone = r.is_err() && local && !run_cwd.is_dir();
                (r, gone)
            },
            move |app, (cwd, session), came, left| {
                let (result, gone) = came.unzip();
                let ran = (or_not_run(result), gone.unwrap_or(false));
                app.subshell_ended(&program, &cwd, session, ran, left);
            },
        );
        work.titled(title)
    }

    /// The shell is done; `gone`: its folder is no longer there.
    fn subshell_ended(
        &mut self,
        program: &str,
        cwd: &Path,
        session: Option<Arc<RemoteSession>>,
        (result, gone): (Result<i32, String>, bool),
        outcome: std::io::Result<()>,
    ) {
        self.reload_git();
        self.reload_both();
        if let Err(e) = &result
            && outcome.is_ok()
            && !gone
        {
            self.tell_not_started(program, e);
        }
        self.status = match (outcome, result, session) {
            (Err(e), ..) => Some(crate::tr!(
                "터미널 복귀 실패: {e}",
                "Terminal restore failed: {e}"
            )),
            (_, Err(_), _) if gone => {
                let dir = crate::compare_view::sanitize(&cwd.to_string_lossy());
                Some(crate::tr!(
                    "폴더가 없음: {dir}",
                    "The folder is gone: {dir}"
                ))
            }
            (_, Err(e), _) => Some(crate::tr!("오류: {program}: {e}", "Error: {program}: {e}")),
            // ssh's own failure, or the shell's last command: the master
            // tells them apart
            (_, Ok(255), Some(s)) if remote::uses_master(&s.target) && !s.revive() => {
                Some(disconnected_msg().into())
            }
            _ => None,
        };
    }

    /// The user's own shell in the active panel's folder (HDIR-349). A job's
    /// question that waits is shown first; a front end without a terminal
    /// opens a new one instead.
    pub(super) fn open_subshell(&mut self) {
        if self.trash_views[self.active].is_some() {
            self.say_no_shell_in_trash();
            return;
        }
        if (self.pending_conflict.is_some() || self.pending_large.is_some())
            && let Some(id) = self.job.as_ref().map(|j| j.id)
        {
            self.ask_put_aside = false;
            self.ask_wanted = Some(id);
            self.open_pending_conflict();
            return;
        }
        let panel = self.active_panel();
        let remote = panel.location.session().cloned();
        if self.batch_login && remote.is_none() {
            self.open_in_terminal();
            return;
        }
        if panel.location.is_list() {
            self.status = Some(
                crate::i18n::t(
                    "검색 결과 목록에서는 셸을 열 수 없음",
                    "Cannot open a shell on a search result list",
                )
                .into(),
            );
            return;
        }
        let cwd = panel.cwd.clone();
        match &remote {
            Some(s) if !s.is_alive() => {
                self.status = Some(disconnected_msg().into());
                return;
            }
            Some(_) => {}
            None => {
                if let Err(why) = crate::platform::plain_only(&cwd) {
                    self.status = Some(why);
                    return;
                }
            }
        }
        self.pending_shell = Some(ShellJob {
            cmd: None,
            cwd,
            session: remote,
        });
    }

    /// The trash view shows no folder a shell could be in.
    pub(super) fn say_no_shell_in_trash(&mut self) {
        self.status = Some(
            crate::i18n::t(
                "휴지통에서는 셸을 열 수 없음",
                "Cannot open a shell in the trash",
            )
            .into(),
        );
    }

    /// hdir was started inside a shell that hdir opened (`value` of
    /// [`crate::subshell::ENV`]): said once, in the status line.
    pub fn note_subshell(&mut self, value: Option<OsString>) {
        if value.is_none_or(|v| v.is_empty()) {
            return;
        }
        let notice = crate::subshell::nested_notice();
        self.status = Some(match self.status.take() {
            Some(said) => format!("{said} · {notice}"),
            None => notice.to_string(),
        });
    }
}
