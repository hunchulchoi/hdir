//! A system monitor of its own (`btop`, `top`) that takes the terminal over. The
//! monitor beside the files is in `monitor_glue.rs`.

use super::*;

impl App {
    #[cfg(test)]
    pub(super) fn pending_monitor_is_none(&self) -> bool {
        self.pending_monitor.is_none()
    }

    pub fn has_pending_monitor(&self) -> bool {
        (self.pending_monitor.is_some() || self.signs_waiting()) && self.terminal_free()
    }

    /// The next one of those is a commit that is signed: it comes from a
    /// worker, and what was typed since is no password.
    pub fn signs_in_terminal(&self) -> bool {
        self.signs_waiting()
    }

    /// The system monitor key: queue btop (or htop, top) for the active
    /// panel. A server panel gets the server's own, over `ssh -t` on the
    /// master; on Windows without btop the built-in pane opens instead.
    pub(super) fn open_system_monitor(&mut self) {
        if self.pasted_key_refused() {
            return;
        }
        let cfg = &self.settings.monitor;
        if let Some(session) = self.active_panel().location.session().cloned() {
            if session.is_sftp() {
                self.status = Some(crate::session::no_sh_msg().into());
                return;
            }
            let cwd = self.active_panel().cwd.clone();
            let argv = remote::remote_tty_argv(
                &session.target,
                &crate::platform::remote_bytes(cwd.as_os_str()),
                &crate::sysmon::remote_script(&cfg.remote_command),
            );
            self.pending_monitor = Some(MonitorJob {
                argv,
                cwd: PathBuf::from("."),
                label: session.target.host.clone(),
                done: None,
                ..Default::default()
            });
            return;
        }
        let have = Arc::clone(&self.monitor_env.have);
        match crate::sysmon::local_plan(&cfg.command, self.monitor_env.windows, &*have) {
            crate::sysmon::LocalPlan::Run(argv) => {
                self.pending_monitor = Some(MonitorJob {
                    label: argv[0].clone(),
                    argv: argv.into_iter().map(OsString::from).collect(),
                    cwd: self.active_panel().real_cwd(),
                    done: None,
                    ..Default::default()
                });
            }
            crate::sysmon::LocalPlan::BuiltinMonitor(name) => {
                // (beside the files: it gets the keys)
                if self.monitor.is_none() || self.tool_window().is_none() {
                    self.toggle_monitor();
                }
                let hint = if name == "btop" {
                    crate::i18n::t(
                        " (btop4win을 설치하면 btop을 실행)",
                        " (install btop4win to run btop)",
                    )
                } else {
                    ""
                };
                self.status = Some(crate::tr!(
                    "{name}이(가) 없어 내장 모니터를 엽니다{hint}",
                    "{name} not found: opened the built-in monitor{hint}"
                ));
            }
            crate::sysmon::LocalPlan::Unavailable(why) => self.status = Some(why),
        }
    }

    /// Run the queued system monitor: `suspend` leaves the TUI, calls the
    /// closure (the program, which has the terminal until it quits) and
    /// re-enters. There is no key prompt after it (a monitor ends with its
    /// own quit key) and the panels are not reloaded (the folder watcher
    /// does that, if a person killed something that wrote files).
    pub fn run_monitor(
        &mut self,
        suspend: impl FnOnce(&mut dyn FnMut() -> EditResult) -> std::io::Result<EditResult>,
    ) {
        let work = self.monitor_work();
        self.run_here(work, suspend);
    }

    pub(super) fn monitor_work(&mut self) -> Option<Work> {
        self.fail_box.hide();
        if let Some((order, top)) = self.git_write.sign.take() {
            return self.signed_work(order, top);
        }
        let job = self.pending_monitor.take()?;
        let title = job.label.clone();
        let work = Work::new(
            job,
            |job, hands| {
                let launcher = &hands.launcher;
                let r = launcher.run_shell_env(&job.argv, &job.cwd, &job.env);
                // what ssh or the program said on the terminal goes away with
                // the alternate screen: let it be read first
                match &r {
                    Ok(0) => {}
                    Ok(code) => launcher.wait_key_after(*code),
                    Err(_) => launcher.wait_key(),
                }
                r
            },
            |app, job, came, left| app.monitor_ended(&job, or_not_run(came), left),
        );
        Some(work.titled(title))
    }

    fn monitor_ended(
        &mut self,
        job: &MonitorJob,
        result: Result<i32, String>,
        outcome: std::io::Result<()>,
    ) {
        if job.recipe.is_some() {
            if let Err(e) = outcome {
                self.status = Some(crate::tr!(
                    "터미널 복귀 실패: {e}",
                    "Terminal restore failed: {e}"
                ));
            }
            return self.recipe_ran(result);
        }
        if job.reload {
            self.reload_both();
        }
        let nothing_deleted = match (job.deletes, &result) {
            (Some(items), Ok(code)) => !self.sudo_delete_ran(items, *code),
            _ => false,
        };
        if outcome.is_ok() {
            match &result {
                Err(e) => self.tell_item_not_started(&job.label, e),
                // (130 and no code at all: the user broke it off)
                Ok(code) if job.action && *code > 0 && *code != 130 => {
                    let why = crate::tr!("종료 코드 {code}", "Exit code {code}");
                    self.tell_item_failure(
                        crate::i18n::t("서비스 작업 실패", "Service action failed"),
                        &job.label,
                        &why,
                    );
                }
                // the monitor itself was not there
                Ok(code) if job.done.is_none() && launcher::shell_could_not_start(*code) => {
                    let why = crate::tr!("종료 코드 {code}", "Exit code {code}");
                    self.tell_item_not_started(&job.label, &why);
                }
                Ok(_) => {}
            }
        }
        self.status = Some(match (outcome, result) {
            (Err(e), _) => crate::tr!("터미널 복귀 실패: {e}", "Terminal restore failed: {e}"),
            (Ok(_), Ok(0)) => job.done.clone().unwrap_or_else(|| {
                crate::tr!(
                    "시스템 모니터 종료: {}",
                    "System monitor closed: {}",
                    job.label
                )
            }),
            (Ok(_), Ok(_)) if nothing_deleted => crate::i18n::t(
                "sudo로 지우지 않음: 아무것도 지워지지 않음",
                "Not deleted with sudo: nothing is gone",
            )
            .into(),
            (Ok(_), Ok(code)) => job.failed.clone().unwrap_or_else(|| {
                crate::tr!("종료 코드 {code}: {}", "Exit code {code}: {}", job.label)
            }),
            (Ok(_), Err(e)) => crate::tr!("오류: {}: {e}", "Error: {}: {e}", job.label),
        });
    }
}
