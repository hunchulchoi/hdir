//! HDIR-35/43/44: ssh panels: servers, connecting, leaving.

use super::*;

/// Why the socket of `job` is not to be used, asking ssh for its name.
fn blocked_socket(cmd: &dyn Cmd, job: &mut ConnectJob) -> Option<String> {
    #[cfg(unix)]
    if remote::uses_master(&job.target) {
        let socket = crate::ssh_socket::socket_of(cmd, &job.target, &job.cancel);
        let why = crate::ssh_socket::blocked(socket.as_deref());
        job.socket = Some(socket);
        return why;
    }
    let _ = (cmd, job);
    None
}

/// Whether another hdir was starting the master of `job`, and has made it
/// (the login on the terminal would have to wait for it otherwise).
fn another_made_master(cmd: &dyn Cmd, job: &mut ConnectJob) -> bool {
    #[cfg(unix)]
    if remote::uses_master(&job.target) {
        return crate::ssh_socket::another_made_one(
            cmd,
            &job.target,
            job.socket.as_ref().and_then(Option::as_deref),
            crate::ssh_socket::LOCK_WAIT,
            &job.cancel,
        );
    }
    let _ = (cmd, job);
    false
}

impl App {
    // ---- ssh panels (HDIR-35/43/44) ----

    /// `[[servers]]` merged with `~/.ssh/config` aliases (picker order).
    pub(super) fn servers(&self) -> Vec<Server> {
        servers::merge(&self.ssh_hosts, &self.settings.config.servers).0
    }

    /// `:ssh [-p port] [-l user] host[:path]`. A name hdir knows is a name,
    /// whatever it looks like.
    pub(super) fn connect_by_line(&mut self, idx: usize, host: &str, path: Option<String>) {
        let servers = self.servers();
        let known = |name: &str| servers.iter().any(|s| s.name == name);
        if known(host) {
            return self.connect_by_name(idx, host, path);
        }
        let line = match cmdline::parse_ssh_line(host) {
            // (ssh would run the rest on the server, hdir opens a panel)
            Ok(l) if l.server.contains(' ') && !known(&l.server) => Err(SshLineError::Usage),
            line => line,
        };
        match line {
            Ok(line) => {
                let mut server = self.server_named(&line.server);
                server.name = line.name();
                if let Some(user) = &line.user {
                    let host = server
                        .host
                        .rsplit_once('@')
                        .map_or(&*server.host, |(_, h)| h);
                    server.host = format!("{user}@{host}");
                }
                server.port = line.port.or(server.port);
                self.connect_server(idx, server, path);
            }
            Err(e) => self.status = Some(ssh_line_error(e)),
        }
    }

    /// A known server name, else an ssh destination as is.
    pub(super) fn connect_by_name(&mut self, idx: usize, host: &str, path: Option<String>) {
        let server = self.server_named(host);
        self.connect_server(idx, server, path);
    }

    fn server_named(&self, host: &str) -> Server {
        self.servers()
            .into_iter()
            .find(|s| s.name == host)
            .unwrap_or_else(|| Server {
                name: host.to_string(),
                host: host.to_string(),
                port: None,
                start_path: None,
                theme: None,
                from_ssh_config: false,
            })
    }

    pub(super) fn connect_server(&mut self, idx: usize, server: Server, path: Option<String>) {
        self.cancel_place();
        let path = path.or_else(|| server.start_path.clone());
        let target = SshTarget {
            host: server.host.clone(),
            port: server.port,
            control_path: self.control_path.clone(),
        };
        self.start_connect(idx, ConnectKind::New { server, path }, target);
    }

    pub(super) fn start_connect(&mut self, idx: usize, kind: ConnectKind, target: SshTarget) {
        self.connect_gen += 1;
        self.give_up_connect(idx);
        self.connect_cancel[idx] = Arc::default();
        let job = ConnectJob {
            idx,
            attempt: self.connect_gen,
            kind,
            target,
            socket: None,
            cancel: Arc::clone(&self.connect_cancel[idx]),
            unshared: None,
        };
        self.connecting[idx] = Some(job.attempt);
        self.connect_to[idx] = Some(job.target.clone());
        self.pending_master.retain(|j| j.idx != idx);
        self.note_connect(idx, job.attempt, &job.kind);
        self.status = Some(crate::tr!("연결 중… {}", "Connecting… {}", job.target.host));
        self.spawn_connect(job, false);
    }

    /// Tell the worker of the panel's last connect to stop waiting.
    fn give_up_connect(&self, idx: usize) {
        self.connect_cancel[idx].store(true, Ordering::Relaxed);
    }

    /// A connect on its way will not take panel `idx`.
    pub(super) fn stop_connecting(&mut self, idx: usize) {
        self.give_up_connect(idx);
        self.connecting[idx] = None;
        self.pending_master.retain(|j| j.idx != idx);
    }

    /// Run the non-interactive part of a connect on a worker. `authed`: the
    /// master was just started on the terminal, skip the liveness check.
    fn spawn_connect(&self, mut job: ConnectJob, authed: bool) {
        let cmd = Arc::clone(&self.cmd);
        let tx = self.connect_tx.clone();
        let batch = self.batch_login;
        std::thread::spawn(move || {
            let (idx, attempt) = (job.idx, job.attempt);
            if !authed {
                if remote::uses_master(&job.target)
                    && let Err(e) = session::ensure_control_dir(&job.target.control_path)
                {
                    let result = Err(crate::tr!("소켓 디렉터리: {e}", "Socket directory: {e}"));
                    let _ = tx.send(ConnectMsg::Done {
                        idx,
                        attempt,
                        result,
                        note: None,
                        logged_in: false,
                    });
                    return;
                }
                // what sits where hdir's socket is to be is not asked: it
                // may answer, and is no master of hdir's
                let blocked = blocked_socket(&*cmd, &mut job);
                // given up meanwhile (the answer is not looked at)
                if job.cancel.load(Ordering::Relaxed) {
                    let _ = tx.send(ConnectMsg::Done {
                        idx,
                        attempt,
                        result: Err(session::cancelled_msg().to_string()),
                        note: None,
                        logged_in: false,
                    });
                    return;
                }
                if let Some(why) = &blocked
                    && matches!(job.kind, ConnectKind::Reconnect(_))
                {
                    // said before any login
                    let result = job
                        .take_sharing(session::Sharing::Without(why.clone()))
                        .map(|()| ConnectDone::Revived);
                    let _ = tx.send(ConnectMsg::Done {
                        idx,
                        attempt,
                        result,
                        note: None,
                        logged_in: false,
                    });
                    return;
                }
                if blocked.is_some() || !session::master_alive(&*cmd, &job.target) {
                    if !batch {
                        if blocked.is_some() || !another_made_master(&*cmd, &mut job) {
                            let _ = tx.send(ConnectMsg::NeedAuth(job));
                            return;
                        }
                    } else if let Err(no) = session::start_master_without_a_terminal(
                        &*cmd,
                        &job.target,
                        job.socket.clone(),
                        &job.cancel,
                    )
                    .and_then(|sharing| Ok(job.take_sharing(sharing)?))
                    {
                        // it is answered in the box (`App::work_in_a_box`)
                        if no.asks && !job.cancel.load(Ordering::Relaxed) {
                            let _ = tx.send(ConnectMsg::NeedAuth(job));
                            return;
                        }
                        let result = Err(no.why);
                        let _ = tx.send(ConnectMsg::Done {
                            idx,
                            attempt,
                            result,
                            note: None,
                            logged_in: false,
                        });
                        return;
                    }
                }
            }
            // whether a failure came after the login had gone through
            let mut logged_in = false;
            let result = match &job.kind {
                ConnectKind::New { server, path } => {
                    session::establish_told(&cmd, &server.name, job.target.clone(), path.as_deref())
                        .map(ConnectDone::Established)
                        .map_err(|no| {
                            logged_in = no.logged_in;
                            no.why
                        })
                }
                ConnectKind::Reconnect(s) => {
                    if s.revive() {
                        Ok(ConnectDone::Revived)
                    } else {
                        Err(crate::i18n::t("연결 끊김", "Connection lost").to_string())
                    }
                }
            };
            // Without a master every command logs in again on its own, which
            // only works with keys: say so when that is what failed.
            let result = result.map_err(|e| {
                if let Some(why) = &job.unshared {
                    crate::tr!(
                        "{e} · 연결 공유를 쓸 수 없어 키 인증(ssh-agent)이 필요함: {why}. 그 파일을 지우고 다시 연결하세요",
                        "{e} · key auth (ssh-agent) is required without connection sharing: {why}. To share again, remove that file and reconnect"
                    )
                } else if logged_in || !job.target.control_path.as_os_str().is_empty() {
                    e
                } else {
                    crate::tr!(
                        "{e} · 이 OS의 ssh는 연결 유지를 지원하지 않아 키 인증(ssh-agent)이 필요함", "{e} · ssh on this OS cannot keep connections open, so key auth (ssh-agent) is required"
                    )
                }
            });
            let note = job.unshared.filter(|_| result.is_ok());
            let _ = tx.send(ConnectMsg::Done {
                idx,
                attempt,
                result,
                note,
                logged_in,
            });
        });
    }

    /// Is a connect in flight (including one waiting for the terminal)?
    pub fn is_connecting(&self) -> bool {
        self.connecting.iter().any(Option::is_some)
    }

    /// A login waits for the terminal. It gets it only when no window is
    /// open: what is being typed there must not become a password.
    pub fn has_pending_master(&self) -> bool {
        !self.pending_master.is_empty() && self.terminal_free() && self.windows_in_the_way() == 0
    }

    /// Run the queued `ssh -fN` on the real terminal (password / host key
    /// prompts): `suspend` leaves the TUI, runs the closure, and re-enters.
    pub fn run_master(
        &mut self,
        suspend: impl FnOnce(&mut dyn FnMut() -> EditResult) -> std::io::Result<EditResult>,
    ) {
        let work = self.master_work();
        self.run_here(work, suspend);
    }

    pub(super) fn master_work(&mut self) -> Option<Work> {
        self.fail_box.hide();
        let job = loop {
            let job = self.pending_master.pop_front()?;
            if self.connecting[job.idx] == Some(job.attempt) {
                break job;
            } // else superseded
        };
        let title = crate::tr!("연결: {}", "Connect: {}", job.name());
        let work = Work::new(
            job,
            |job, hands| {
                hands.discard();
                // (see `ConnectJob::take_sharing`)
                let alone = matches!(job.kind, ConnectKind::New { .. });
                session::start_master_at(
                    &*hands.cmd,
                    &job.target,
                    job.socket.clone(),
                    alone,
                    &mut hands.out(),
                )
                .and_then(|sharing| job.take_sharing(sharing))
            },
            |app, job, came, left| app.logged_in(job, left.map(|()| or_not_run(came))),
        );
        Some(work.titled(title))
    }

    /// The login on the terminal is done.
    fn logged_in(&mut self, job: ConnectJob, outcome: std::io::Result<EditResult>) {
        if self.connecting[job.idx] != Some(job.attempt) {
            return; // superseded
        }
        match outcome {
            Err(e) => {
                self.connecting[job.idx] = None;
                self.status = Some(crate::tr!(
                    "터미널 복귀 실패: {e}",
                    "Terminal restore failed: {e}"
                ));
            }
            Ok(Ok(())) => {
                self.status = Some(crate::tr!("연결 중… {}", "Connecting… {}", job.target.host));
                self.spawn_connect(job, true);
            }
            Ok(Err(e)) => {
                self.connecting[job.idx] = None;
                self.tell_connect_failure(job.idx, &e);
                let e = session::in_one_line(&e);
                self.status = Some(crate::tr!("연결 실패: {e}", "Connection failed: {e}"));
            }
        }
    }

    /// Apply finished connect attempts; returns true when anything changed.
    pub(super) fn tick_connect(&mut self) -> bool {
        let mut changed = false;
        while let Ok(msg) = self.connect_rx.try_recv() {
            match msg {
                ConnectMsg::NeedAuth(job) => {
                    if self.connecting[job.idx] == Some(job.attempt) {
                        self.status = Some(crate::tr!(
                            "인증 필요: {}",
                            "Authentication required: {}",
                            job.target.host
                        ));
                        self.pending_master.retain(|j| j.idx != job.idx);
                        // Workers answer in any order; ask in request order.
                        let at = self
                            .pending_master
                            .iter()
                            .position(|j| j.attempt > job.attempt)
                            .unwrap_or(self.pending_master.len());
                        self.pending_master.insert(at, job);
                        changed = true;
                    }
                }
                ConnectMsg::Done {
                    idx,
                    attempt,
                    result,
                    note,
                    logged_in,
                } => {
                    if self.connecting[idx] != Some(attempt) {
                        continue;
                    }
                    self.connecting[idx] = None;
                    changed = true;
                    match result {
                        Ok(ConnectDone::Established(e)) => self.connected(idx, attempt, e),
                        Ok(ConnectDone::Revived) => {
                            self.status = Some(crate::i18n::t("재연결됨", "Reconnected").into());
                            self.reload_remote_panels();
                        }
                        Err(e) => {
                            self.tell_connect_failure_after(idx, &e, logged_in);
                            let e = session::in_one_line(&e);
                            self.status =
                                Some(crate::tr!("연결 실패: {e}", "Connection failed: {e}"))
                        }
                    }
                    if let Some(why) = note {
                        let why = crate::search_view::clean(&why);
                        let so_far = self.status.take().unwrap_or_default();
                        self.status = Some(crate::tr!(
                            "{so_far} · 연결 공유 안 함: {why}",
                            "{so_far} · not shared: {why}"
                        ));
                    }
                }
            }
        }
        changed
    }

    pub(super) fn attach_remote(&mut self, idx: usize, est: Established) {
        if !self.panels[idx].location.is_remote() {
            self.local_cwds[idx] = Some(self.panels[idx].real_cwd());
        }
        self.trash_views[idx] = None;
        self.prev_dirs[idx] = None;
        self.invalidate_probe();
        let name = &est.session.name;
        self.status = Some(if est.session.is_sftp() {
            crate::tr!(
                "{name} 연결됨 (SFTP: 파일만)",
                "{name} connected (SFTP: files only)"
            )
        } else {
            crate::tr!("{name} 연결됨", "{name} connected")
        });
        self.read_server_home(&est.session);
        self.panels[idx].set_location(Location::Remote(est.session), est.start);
        if let Some(way) = self.way_out_of_server(idx) {
            let said = self.status.take().unwrap_or_default();
            self.status = Some(format!("{said} · {way}"));
        }
        self.active = idx;
        self.reload_panel(idx, None);
    }

    /// Panel `idx` goes to `dir` of another computer than it shows, the
    /// cursor on `focus`. It stays where it is until that folder is read.
    pub(super) fn change_computer(
        &mut self,
        idx: usize,
        to: Location,
        dir: PathBuf,
        focus: Option<OsString>,
    ) {
        self.stop_connecting(idx);
        self.invalidate_probe();
        let id = self.next_id();
        let req = self.panels[idx].begin_change_dir_in(id, dir, focus, LoadKind::Enter, Some(to));
        self.dispatch(idx, req);
    }

    /// Reload every panel showing a remote location (after a reconnect). A
    /// panel on its way somewhere is asked for that move again instead: a
    /// reload of the folder still shown would take its place.
    pub(super) fn reload_remote_panels(&mut self) {
        for i in 0..2 {
            if !self.panels[i].location.is_remote() {
                continue;
            }
            // (the pending load is the latest one: an older move is gone)
            let moving = self.panels[i]
                .loading
                .as_ref()
                .filter(|r| r.kind != LoadKind::Reload)
                .map(|r| r.id);
            match moving {
                Some(old) => self.ask_again(i, old),
                None => self.reload_panel(i, None),
            }
        }
    }

    /// Ask for the pending move `old` of panel `idx` once more, under a new id
    /// that whatever waits for that load now follows.
    fn ask_again(&mut self, idx: usize, old: u64) {
        let id = self.next_id();
        let Some(req) = self.panels[idx].begin_again(id) else {
            return;
        };
        if let Some((_, load)) = self.window_jump.as_mut().filter(|(_, l)| *l == old) {
            *load = id;
        }
        if self.goto_hidden[idx] == Some(old) {
            self.goto_hidden[idx] = Some(id);
        }
        if let Some((load, _)) = self.leaving[idx].as_mut().filter(|(l, _)| *l == old) {
            *load = id;
        }
        self.cd_load_asked_again(idx, old, id);
        self.asked_again[idx] = Some(id);
        // not `dispatch`: the user did not move the panel again, so a
        // connection asked for since may still take it
        self.send_load(idx, req);
    }

    /// `:local` / picking "로컬": back to the last local directory.
    /// Show the local folder `dir` in panel `idx` (leaving a server if it
    /// showed one): a drive picked in the location menu.
    pub(super) fn go_local_dir(&mut self, idx: usize, dir: PathBuf) {
        self.go_local_dir_focus(idx, dir, None);
    }

    /// Go to a file a search found: its folder, the cursor on it (and a
    /// note when the listing does not have it).
    pub(super) fn go_to_found(&mut self, path: &Path) {
        if let (Some(dir), Some(name)) = (path.parent(), path.file_name()) {
            let idx = self.active;
            self.go_local_dir_focus(idx, dir.to_path_buf(), Some(name.to_os_string()));
            self.report_missing = Some(idx);
        }
    }

    /// [`go_local_dir`](Self::go_local_dir) with the cursor on `focus`.
    pub(super) fn go_local_dir_focus(&mut self, idx: usize, dir: PathBuf, focus: Option<OsString>) {
        self.report_missing = None;
        self.stop_connecting(idx);
        self.invalidate_probe();
        self.status = None;
        if self.panels[idx].location.is_remote() {
            self.prev_dirs[idx] = None;
            self.panels[idx].set_location(Location::Local, dir);
            self.reload_panel(idx, focus);
            return;
        }
        let id = self.next_id();
        let req = self.panels[idx].begin_change_dir(id, dir, focus, LoadKind::Enter);
        self.dispatch(idx, req);
    }

    pub(super) fn switch_local(&mut self, idx: usize) {
        self.cancel_place();
        self.drop_cd(idx);
        self.stop_connecting(idx);
        if self.panels[idx].location.is_archive() {
            // "Local" leaves an archive too: to the folder that holds it
            let p = &self.panels[idx];
            let dir = p.real_cwd();
            let name = p
                .location
                .archive()
                .and_then(|a| a.path.file_name())
                .map(OsString::from);
            self.go_local_dir_focus(idx, dir, name);
            return;
        }
        if !self.panels[idx].location.is_remote() {
            // on its way to a server: it stays
            let to = self.panels[idx].loading.as_ref();
            if to.is_some_and(|r| matches!(r.location, Some(Location::Remote(_)))) {
                self.panels[idx].loading = None;
            }
            self.status = Some(crate::i18n::t("이미 로컬 패널", "Already a local panel").into());
            return;
        }
        let cwd = self.local_cwds[idx]
            .take()
            .or_else(|| self.home_dir.clone())
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("/"));
        self.invalidate_probe();
        self.prev_dirs[idx] = None;
        self.panels[idx].set_location(Location::Local, cwd);
        self.status = None;
        self.reload_panel(idx, None);
    }

    /// Whether a background `read_server_home` is actually running for `session`
    /// (so we wait before applying the OS default theme to avoid flicker, but
    /// never wait forever if no read was started).
    fn awaiting_server_home(&self, session: &RemoteSession) -> bool {
        self.settings.server_config
            && session.server_home_reading()
            && session.server_home().is_none()
    }

    /// Theme used to draw any panel or tool window belonging to `session`:
    /// 1. per-server theme chosen by the user (`[[servers]]`),
    /// 2. the server's own theme (`server_home`),
    /// 3. precomputed per-OS remote default theme (once `server_home` is not reading),
    /// 4. this computer's current mode theme.
    pub fn theme_for_session(&self, session: &RemoteSession) -> Theme {
        let chosen = self.chosen_theme_for_session(session);
        let theirs = (chosen.is_none() && self.settings.server_config)
            .then(|| session.server_home()?.theme(self.mode))
            .flatten();
        let t = match (chosen, theirs) {
            (Some(name), _) if name == self.settings.config.theme.name_for(self.mode) => {
                return self.theme.clone();
            }
            (Some(name), _) => theme::resolve(&name, &self.settings.user_themes).0,
            (None, Some(theirs)) => theirs.clone(),
            (None, None) => {
                if self.awaiting_server_home(session) {
                    return self.theme.clone();
                }
                return self
                    .remote_theme_cache
                    .for_os(session.os_theme_key())
                    .clone();
            }
        };
        if self.truecolor { t } else { t.to_256() }
    }

    /// Theme used to draw panel `idx`.
    pub fn panel_theme(&self, idx: usize) -> Theme {
        match self.panels[idx].location.session() {
            Some(session) => self.theme_for_session(session),
            None => self.theme.clone(),
        }
    }

    /// Theme used to draw the tool window of `kind` (HDIR-547): remote-capable
    /// windows follow their own server's theme (never `self.active` unless the
    /// window itself follows the active panel like unpinned Wiki); local/global
    /// windows always keep this computer's theme.
    pub fn tool_theme(&self, kind: crate::toolwin::Kind) -> Theme {
        use crate::toolwin::Kind;
        match kind {
            Kind::Settings
            | Kind::FailureLog
            | Kind::Companion
            | Kind::Plugin
            | Kind::Git
            | Kind::Env => self.theme.clone(),
            Kind::Wiki => match self.wiki_displayed_session() {
                Some(sess) => self.theme_for_session(&sess),
                None => self.theme.clone(),
            },
            Kind::DiskUsage => {
                let sess = self
                    .du
                    .as_ref()
                    .and_then(|p| p.session())
                    .or(self.tool_session.as_ref());
                match sess {
                    Some(s) => self.theme_for_session(s),
                    None => self.theme.clone(),
                }
            }
            Kind::Monitor | Kind::Docker | Kind::Services | Kind::Cron | Kind::Packages => {
                match self.tool_session.as_ref() {
                    Some(s) => self.theme_for_session(s),
                    None => self.theme.clone(),
                }
            }
        }
    }

    /// Theme used to draw `FollowLog` (`self.follow`): follows its remote
    /// file's server theme when remote, else local.
    pub fn follow_theme(&self) -> Theme {
        match self.follow.as_ref().and_then(|f| f.session.as_ref()) {
            Some(s) => self.theme_for_session(s),
            None => self.theme.clone(),
        }
    }

    /// Theme used for the frame and side path bar of `PanelShell`: follows its
    /// remote server theme when remote, else local (inner PTY cells stay untouched).
    pub fn shell_theme(&self) -> Theme {
        match self.shell_pane.as_ref().and_then(|p| p.server.as_ref()) {
            Some(s) => self.theme_for_session(s),
            None => self.theme.clone(),
        }
    }

    /// The theme that came from the server of panel `idx`, where it is used:
    /// for the panel, never for what is around it.
    pub(super) fn theme_of_server(&self, idx: usize) -> Option<&Theme> {
        let theirs = self.server_home(idx)?.theme(self.mode)?;
        self.chosen_theme(idx).is_none().then_some(theirs)
    }

    /// The name of the theme the person set for the server of panel `idx`.
    pub(super) fn chosen_theme(&self, idx: usize) -> Option<String> {
        let sess = self.panels[idx].location.session()?;
        self.chosen_theme_for_session(sess)
    }

    fn chosen_theme_for_session(&self, sess: &RemoteSession) -> Option<String> {
        let server = Server {
            name: sess.name.clone(),
            host: sess.target.host.clone(),
            port: sess.target.port,
            start_path: None,
            theme: None,
            from_ssh_config: false,
        };
        servers::own_theme_for(&server, &self.settings.config.servers, &self.ssh_hosts)
    }
}
