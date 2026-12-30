//! The command line.

use super::*;

impl App {
    pub(super) fn handle_cmdline_key(&mut self, key: KeyEvent) {
        if self.complete_key(key) {
            return;
        }
        let Some(line) = self.cmdline.as_mut() else {
            return;
        };
        match line.key(key, &self.cmd_history) {
            CmdEvent::Pending => {}
            CmdEvent::Cancel => self.cmdline = None,
            CmdEvent::Run(_) if self.enter_is_not_for_field() => {}
            CmdEvent::Run(cmd) => {
                self.cmdline = None;
                self.run_command_line(cmd.trim());
            }
        }
    }

    pub(super) fn run_command_line(&mut self, cmd: &str) {
        if cmd.is_empty() {
            return;
        }
        self.cmd_history.push(cmd);
        self.status = None;
        let hidden = crate::aliases::split_call(cmd, &self.aliases)
            .is_some_and(|(e, _)| crate::aliases::names_other_panel(&e.cmd));
        // an alias is expanded once (its first word); the history keeps what
        // was typed, and the cd / ssh / shell handling below sees the result
        let expanded =
            match crate::aliases::expand_cmdline(cmd, &self.aliases, || self.alias_context()) {
                Ok(e) => e,
                Err(why) => {
                    self.status = Some(why);
                    return;
                }
            };
        let cmd = expanded.as_deref().unwrap_or(cmd);
        // what it acts on is out of sight: show the command before it runs
        if hidden && self.other_panel_hidden() {
            self.ask_alias(cmd);
        } else {
            self.run_expanded(cmd);
        }
    }

    /// The question before an alias runs on the panel that is not shown.
    fn ask_alias(&mut self, cmd: &str) {
        let head = crate::i18n::t("실행할 명령:", "Command to run:");
        let options = [
            crate::i18n::t("실행", "Run"),
            crate::i18n::t("취소", "Cancel"),
        ];
        let mut dialog = Dialog::choice(
            crate::i18n::t("별칭 실행", "Run alias"),
            vec![head.to_string(), crate::search_view::escaped(cmd)],
            options.map(String::from).to_vec(),
        )
        // (the first line is cut, the command wraps: all of it shows)
        .cut_lines(vec![0])
        // what is shown is what runs, its spaces too
        .exact_lines(vec![1])
        // the Enter that sent the line, held or repeated, is no answer
        .guarded(dialog::ALIAS_SETTLE_MS);
        dialog.note_key(self.mono_ms());
        let at = self.panels_at();
        self.dialog = Some((
            dialog,
            PendingAction::RunAlias {
                cmd: cmd.to_string(),
                at,
            },
        ));
    }

    /// Run a command line whose alias, if it was one, is already expanded.
    pub(super) fn run_expanded(&mut self, cmd: &str) {
        if let Some(lc) = cmdline::parse_location_cmd(cmd) {
            match lc {
                LocationCmd::Local => self.switch_local(self.active),
                LocationCmd::Ssh { host, path } => self.connect_by_line(self.active, &host, path),
                LocationCmd::SshUsage => self.status = Some(ssh_line_error(SshLineError::Usage)),
            }
            return;
        }
        let cwd = self.active_panel().cwd.clone();
        if let Some(session) = self.active_panel().location.session().cloned() {
            if cmdline::leaves_server(cmd) {
                self.switch_local(self.active);
            } else {
                self.run_remote_command_line(session, cwd, cmd);
            }
            return;
        }
        if let Some(target) = cmdline::parse_cd(cmd, self.home_dir.as_deref()) {
            // (an archive or list panel's `cwd` is no folder: go from the real one)
            let base = self.active_panel().real_cwd();
            self.change_dir_to(&base, &target);
            return;
        }
        if let Err(why) = crate::platform::plain_only(&cwd) {
            // the shell would start in the look-alike folder
            self.status = Some(why);
            return;
        }
        self.pending_shell = Some(ShellJob {
            cmd: Some(cmd.to_string()),
            cwd,
            session: None,
        });
    }

    /// A command line on a remote panel: `cd` is resolved on the server
    /// (never leaves the TUI), everything else runs on `ssh -t`.
    fn run_remote_command_line(&mut self, session: Arc<RemoteSession>, cwd: PathBuf, cmd: &str) {
        if !session.is_alive() {
            self.status = Some(disconnected_msg().into());
            return;
        }
        // "~" stands for the remote home; `~/x` becomes `~/x` again.
        let windows = session.sftp_windows();
        let written = |c| if windows && c == '\\' { '/' } else { c };
        let cmd: &str = &cmd.chars().map(written).collect::<String>();
        let literal = || {
            // no shell takes the line: what stands behind `cd` is the folder
            let path = cmd.trim().strip_prefix("cd ")?.trim();
            (session.is_sftp() && !path.is_empty()).then(|| CdTarget::Path(path.into()))
        };
        match cmdline::parse_cd(cmd, Some(Path::new("~"))).or_else(literal) {
            None if session.is_sftp() => {
                self.status = Some(crate::session::no_sh_msg().into());
            }
            None => {
                self.pending_shell = Some(ShellJob {
                    cmd: Some(cmd.to_string()),
                    cwd,
                    session: Some(session),
                });
            }
            Some(target) => {
                let text = match target {
                    CdTarget::Home => "~".to_string(),
                    CdTarget::Prev => match &self.prev_dirs[self.active] {
                        Some(p) => p.to_string_lossy().into_owned(),
                        None => {
                            self.status = Some(
                                crate::i18n::t("이전 디렉터리 없음", "No previous directory")
                                    .into(),
                            );
                            return;
                        }
                    },
                    CdTarget::Path(p) => p.to_string_lossy().into_owned(),
                };
                self.spawn_remote_goto(session, cwd, vec![text], false);
            }
        }
    }

    /// `~`: the active panel goes to the home folder, like `:cd ~`. On a
    /// server that is the server's own home; an archive is left for the
    /// local one.
    pub(super) fn go_home(&mut self) {
        self.status = None;
        let cwd = self.active_panel().cwd.clone();
        if let Some(session) = self.active_panel().location.session().cloned() {
            self.run_remote_command_line(session, cwd, "cd ~");
        } else if (self.active_panel().location.is_archive() || self.active_panel().is_list())
            && let Some(home) = self.home_dir.clone()
        {
            self.go_local_dir(self.active, home);
        } else if self.home_dir.as_deref() != Some(cwd.as_path()) {
            // (already there: the selection and the cursor stay)
            self.change_dir_to(&cwd, &CdTarget::Home);
        }
    }

    fn change_dir_to(&mut self, cwd: &Path, target: &CdTarget) {
        // a typed path is looked up on the disk, which may not answer: on a
        // worker. `cd`, `cd ~` and `cd -` read nothing.
        if let CdTarget::Path(p) = target {
            self.cd_to_path(cwd.to_path_buf(), p.clone());
            return;
        }
        let prev = self.prev_dirs[self.active].as_deref();
        match cmdline::resolve_cd(cwd, target, self.home_dir.as_deref(), prev) {
            Ok(dir) => self.cd_enter(self.active, dir),
            Err(e) => self.status = Some(e),
        }
    }

    /// `cd` found its folder.
    pub(super) fn cd_enter(&mut self, idx: usize, dir: PathBuf) {
        self.invalidate_probe();
        let id = self.next_id();
        let req = self.panels[idx].begin_change_dir(id, dir, None, LoadKind::Enter);
        self.dispatch(idx, req);
    }
}
