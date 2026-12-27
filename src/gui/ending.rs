//! The end of `hdir-gui`, whichever way it comes: the quit steps run once.
//!
//! Most ends leave the event loop and `main` runs the steps. On macOS Quit in
//! the Dock (and log-out) makes AppKit end the process: nothing returns, and
//! the loop's last call is all that still runs.

use std::path::PathBuf;

use super::picture::{Close, Redraws};
use crate::app::App;
use crate::restart::{self, Wanted};
use crate::startup::{self, Leave};

/// The app until it ends, then only the exit code.
pub struct Session {
    app: Option<App>,
    cwd_file: Option<PathBuf>,
    code: u8,
    error: Option<String>,
    stopped: fn() -> bool,
    restart: Option<Wanted>,
}

impl Session {
    pub fn new(app: App, cwd_file: Option<PathBuf>) -> Self {
        Session {
            app: Some(app),
            cwd_file,
            code: 0,
            error: None,
            stopped: || false,
            restart: None,
        }
    }

    /// What says that hdir may be killed soon (a SIGTERM): the end then hurries,
    /// see [`startup::finish_as`].
    pub fn hurried_by(mut self, stopped: fn() -> bool) -> Self {
        self.stopped = stopped;
        self
    }

    /// `None` once it has ended.
    pub fn app(&mut self) -> Option<&mut App> {
        self.app.as_mut()
    }

    /// What to start again with, once the run has ended to restart
    /// (HDIR-428).
    pub fn take_restart(&mut self) -> Option<Wanted> {
        self.restart.take()
    }

    /// The first error the run ended with.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// The window was closed and there is no picture to ask on.
    pub fn close_unasked(&mut self, err: &mut dyn std::io::Write) {
        if let Some(app) = self.app.as_mut() {
            app.quit_unasked(err);
        }
    }

    /// Run the quit steps unless they already ran: end the hook commands,
    /// [`startup::finish`], drop the app (its downloaded copies go with it).
    /// Returns the exit code.
    pub fn end(&mut self, result: anyhow::Result<()>, kill_hooks: impl FnOnce()) -> u8 {
        self.end_as(Leave::Asked, result, kill_hooks)
    }

    fn end_as(
        &mut self,
        leave: Leave,
        result: anyhow::Result<()>,
        kill_hooks: impl FnOnce(),
    ) -> u8 {
        if let Err(e) = &result {
            self.error.get_or_insert_with(|| format!("{e:#}"));
        }
        if self.app.is_none() {
            // an error that came after the steps still fails the run
            if let Err(e) = result {
                let _ =
                    std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("hdir: {e}\n"));
                self.code = 1;
            }
            return self.code;
        }
        // nothing may unwind out of here: see `exiting`
        let hooks_ended = caught(kill_hooks);
        if let Some(mut app) = self.app.take() {
            let cwd_file = self.cwd_file.as_deref();
            let code = startup::finish_as(leave, &self.stopped, &mut app, cwd_file, result);
            if leave == Leave::Asked && !(self.stopped)() {
                self.restart = restart::wanted(&app, cwd_file);
            }
            let dropped = caught(move || drop(app));
            let failed = code != 0 || !hooks_ended || !dropped;
            self.code = self.code.max(u8::from(failed));
        }
        self.code
    }

    /// The loop's last call. `process_ends_here`: it may be the last code of
    /// the process (macOS). There it may be called from Objective-C, where a
    /// panic aborts: none leaves this function. `loop_asked`: the loop ends
    /// because hdir told it to.
    pub fn exiting(
        &mut self,
        result: anyhow::Result<()>,
        process_ends_here: bool,
        loop_asked: bool,
        signalled: bool,
        kill_hooks: impl FnOnce(),
    ) {
        if !process_ends_here {
            // the loop returns, and `main` runs the steps
            if !caught(kill_hooks) {
                self.code = 1;
            }
            return;
        }
        let (stop_as, leave) = outside_end(loop_asked, signalled);
        let mut stopped = true;
        if let (Some(signalled), Some(app)) = (stop_as, self.app.as_mut()) {
            stopped = caught(|| stop(app, signalled));
        }
        self.end_as(leave, result, kill_hooks);
        if !stopped {
            self.code = 1;
        }
    }
}

/// False when `f` panicked (the panic hook has said what happened).
fn caught(f: impl FnOnce()) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).is_ok()
}

/// Who asked the window to close.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuitFrom {
    CloseButton,
    /// Cmd+Q and the application menu's Quit (macOS).
    MenuQuit,
}

/// What to do when the window is asked to close.
pub fn quit_asked(from: QuitFrom, redraws: &mut Redraws, minimized: bool) -> Close {
    // one answer for both, spelled out so that a new way in has to choose
    match from {
        QuitFrom::CloseButton | QuitFrom::MenuQuit => redraws.close(minimized),
    }
}

/// How the loop's last call ends the app: whether it still has to be stopped
/// (`Some(signalled)`), and how long the steps may take. `loop_asked`: the
/// loop ends because hdir told it to.
fn outside_end(loop_asked: bool, signalled: bool) -> (Option<bool>, Leave) {
    match (loop_asked, signalled) {
        (true, _) => (None, Leave::Asked),
        (false, true) => (Some(true), Leave::Asked),
        (false, false) => (Some(false), Leave::Unasked),
    }
}

/// Stop an app that was ended from outside, with no question asked.
fn stop(app: &mut App, signalled: bool) {
    if !app.running {
        return;
    }
    if signalled {
        app.terminate();
    } else {
        // Quit from the Dock or log-out: the shell follows as when the
        // window is closed
        let cd = app.cd_on_exit;
        app.abort_jobs();
        app.cd_on_exit = cd;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::restore;
    use std::cell::RefCell;
    use std::path::Path;

    struct Env {
        _t: tempfile::TempDir,
        cfg: PathBuf,
        cwd_file: PathBuf,
    }

    fn env() -> (Env, Session) {
        let t = tempfile::tempdir().unwrap();
        let start = t.path().join("한글 it's dir");
        let cfg = t.path().join("cfg");
        std::fs::create_dir(&start).unwrap();
        let cwd_file = t.path().join("cwd.txt");
        let mut app = App::new(start.clone(), start);
        app.want_restore(startup::Program::Gui, false);
        app.configure(Some(cfg.clone()), Some("truecolor"));
        let s = Session::new(app, Some(cwd_file.clone()));
        (
            Env {
                _t: t,
                cfg,
                cwd_file,
            },
            s,
        )
    }

    fn written(path: &Path) -> bool {
        std::fs::read(path).is_ok_and(|b| !b.is_empty())
    }

    /// Both files the steps write; taken away so a second run would show.
    fn take_written(e: &Env) -> bool {
        let place = restore::file(&e.cfg);
        let all = written(&e.cwd_file) && place.exists();
        let none = !e.cwd_file.exists() && !place.exists();
        assert!(all || none, "the steps ran in part");
        let _ = std::fs::remove_file(&e.cwd_file);
        let _ = std::fs::remove_file(place);
        all
    }

    #[test]
    fn a_process_that_ends_in_the_loop_has_run_the_quit_steps() {
        let (e, mut s) = env();
        s.exiting(Ok(()), true, false, false, || {});
        assert!(take_written(&e), "nothing runs after this call");
        assert!(s.app().is_none(), "the app is dropped too");
    }

    #[test]
    fn the_steps_run_once_when_two_ends_come_together() {
        let (e, mut s) = env();
        s.exiting(Ok(()), true, false, false, || {});
        assert!(take_written(&e));
        s.exiting(Ok(()), true, false, false, || {});
        assert_eq!(s.end(Ok(()), || {}), 0);
        assert!(!take_written(&e), "not a second time");
    }

    #[test]
    fn where_the_loop_returns_the_steps_wait_for_it() {
        let (e, mut s) = env();
        s.exiting(Ok(()), false, false, false, || {});
        assert!(!take_written(&e));
        assert!(s.app().is_some());
        assert_eq!(s.end(Ok(()), || {}), 0);
        assert!(take_written(&e));
        assert!(s.app().is_none());
    }

    #[test]
    fn the_hook_commands_end_before_the_other_steps() {
        for in_loop in [true, false] {
            let (e, mut s) = env();
            let seen = RefCell::new(Vec::new());
            let hooks = || seen.borrow_mut().push(e.cwd_file.exists());
            if in_loop {
                s.exiting(Ok(()), true, false, false, hooks);
            } else {
                s.end(Ok(()), hooks);
            }
            assert_eq!(*seen.borrow(), [false]);
            assert!(take_written(&e));
        }
    }

    #[test]
    fn a_restart_is_kept_for_after_the_steps() {
        let (e, mut s) = env();
        s.app().unwrap().quit_for_restart();
        assert_eq!(s.end(Ok(()), || {}), 0);
        assert!(!e.cwd_file.exists(), "the new one writes it");
        let wanted = s.take_restart().expect("a restart");
        assert_eq!(wanted.cwd_file.as_deref(), Some(e.cwd_file.as_path()));
        assert!(wanted.place.is_some());
        assert_eq!(s.take_restart(), None);
    }

    #[test]
    fn no_restart_after_an_error_or_a_signal() {
        let (e, mut s) = env();
        s.app().unwrap().quit_for_restart();
        s.end(Err(anyhow::anyhow!("no picture")), || {});
        assert_eq!(s.take_restart(), None);
        assert!(e.cwd_file.exists());
        let (e, s) = env();
        let mut s = s.hurried_by(|| true);
        s.app().unwrap().quit_for_restart();
        s.end(Ok(()), || {});
        assert_eq!(s.take_restart(), None);
        assert!(written(&e.cwd_file), "the shell follows");
    }

    #[test]
    fn a_failure_keeps_its_exit_code() {
        let (e, mut s) = env();
        s.exiting(
            Err(anyhow::anyhow!("no picture")),
            true,
            false,
            false,
            || {},
        );
        assert_eq!(s.end(Ok(()), || {}), 1);
        // no last place after a failure
        assert!(!restore::file(&e.cfg).exists());
        let (_e, mut s) = env();
        s.exiting(Ok(()), true, false, false, || {});
        assert_eq!(s.end(Err(anyhow::anyhow!("late")), || {}), 1);
    }

    #[test]
    fn the_first_error_is_kept_for_an_alert() {
        for in_loop in [true, false] {
            let (_e, mut s) = env();
            assert_eq!(s.error(), None);
            let first = anyhow::anyhow!("no picture").context("window");
            if in_loop {
                // macOS: the error never comes back to `main`
                s.exiting(Err(first), true, false, false, || {});
            } else {
                s.end(Err(first), || {});
            }
            s.end(Err(anyhow::anyhow!("late")), || {});
            assert_eq!(s.error(), Some("window: no picture"), "{in_loop}");
        }
    }

    #[test]
    fn a_panic_in_the_loops_last_call_stays_in_it() {
        for process_ends_here in [true, false] {
            let (e, mut s) = env();
            s.exiting(Ok(()), process_ends_here, false, false, || panic!("boom"));
            assert_eq!(s.end(Ok(()), || {}), 1);
            assert!(take_written(&e), "the other steps ran");
        }
    }

    #[test]
    fn a_panic_in_the_window_code_is_followed_by_the_ending() {
        let (e, mut s) = env();
        let result = crate::gui::guard::guarded(|| panic!("boom"));
        assert_eq!(s.end(result, || {}), 1);
        // after a failure: no last place, and the shell stays where it is
        assert!(e.cwd_file.exists() && !restore::file(&e.cfg).exists());
        assert!(s.app().is_none());
    }

    /// A window's end with `report` as the note of a failed save, and the
    /// next start on the same folders.
    fn end_noting(e: &Env, s: &mut Session, report: &Path) -> u8 {
        s.app().unwrap().restore.report = Some(report.to_path_buf());
        let code = s.end(Ok(()), || {});
        assert!(written(&e.cwd_file), "the other steps ran");
        code
    }

    fn next_start(e: &Env, report: &Path) -> App {
        let start = e._t.path().join("한글 it's dir");
        let mut app = App::new(start.clone(), start);
        app.want_restore(startup::Program::Gui, false);
        app.want_splash();
        app.restore.report = Some(report.to_path_buf());
        app.configure(Some(e.cfg.clone()), Some("truecolor"));
        app
    }

    fn told(app: &App) -> bool {
        app.status
            .as_deref()
            .is_some_and(|s| s.contains("마지막 위치를 저장하지 못했습니다"))
    }

    #[test]
    fn a_save_that_fails_is_told_once_at_the_next_start() {
        let (e, mut s) = env();
        let report = e._t.path().join("cache 한글").join("report");
        // a folder where the file goes: the rename over it fails
        std::fs::create_dir_all(restore::file(&e.cfg)).unwrap();
        assert_eq!(
            end_noting(&e, &mut s, &report),
            0,
            "the exit is not stopped"
        );
        let app = next_start(&e, &report);
        assert!(told(&app), "{:?}", app.status);
        assert!(!app.splash_active(), "the notice is to be read");
        assert!(!told(&next_start(&e, &report)), "only once");
    }

    #[cfg(unix)]
    #[test]
    fn a_read_only_config_folder_keeps_the_old_place_and_is_told() {
        use std::os::unix::fs::PermissionsExt;
        // SAFETY: geteuid has no preconditions and cannot fail.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let (e, mut s) = env();
        let report = e._t.path().join("report");
        std::fs::create_dir_all(&e.cfg).unwrap();
        std::fs::write(restore::file(&e.cfg), "old").unwrap();
        let mode = |m| std::fs::set_permissions(&e.cfg, std::fs::Permissions::from_mode(m));
        mode(0o500).unwrap();
        let code = end_noting(&e, &mut s, &report);
        let names: Vec<_> = std::fs::read_dir(&e.cfg)
            .unwrap()
            .map(|x| x.unwrap().file_name())
            .collect();
        let kept = std::fs::read_to_string(restore::file(&e.cfg)).unwrap();
        mode(0o700).unwrap();
        assert_eq!((code, kept.as_str()), (0, "old"));
        assert_eq!(names, [restore::FILE], "no temporary file");
        assert!(told(&next_start(&e, &report)));
    }

    #[test]
    fn a_good_save_drops_an_older_note() {
        let (e, mut s) = env();
        let report = e._t.path().join("report");
        std::fs::write(&report, "old failure").unwrap();
        assert_eq!(end_noting(&e, &mut s, &report), 0);
        assert!(!report.exists());
    }

    #[test]
    fn the_menus_quit_is_the_close_button() {
        use std::time::Instant;
        for minimized in [false, true] {
            let ask = |from| {
                let mut r = Redraws::new();
                r.shown();
                let _ = r.begin(Instant::now(), true);
                quit_asked(from, &mut r, minimized)
            };
            assert_eq!(ask(QuitFrom::MenuQuit), ask(QuitFrom::CloseButton));
        }
    }

    #[test]
    fn a_close_with_no_picture_stops_the_app_before_the_quit_steps() {
        let (e, mut s) = env();
        s.close_unasked(&mut Vec::new());
        let app = s.app().unwrap();
        assert!(!app.running && app.cd_on_exit, "like closing the window");
        assert_eq!(s.end(Ok(()), || {}), 0);
        assert!(take_written(&e));
        // after the end there is nothing left to stop or say
        let mut out = Vec::new();
        s.close_unasked(&mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn only_an_end_hdir_did_not_ask_for_stops_the_app_and_hurries() {
        // our own exit (a quit, no working picture, an error): as ever
        assert_eq!(outside_end(true, false), (None, Leave::Asked));
        assert_eq!(outside_end(true, true), (None, Leave::Asked));
        // a signal keeps the normal limits, but for a SIGTERM (`hurried_by`)
        assert_eq!(outside_end(false, true), (Some(true), Leave::Asked));
        // Quit in the Dock, log-out
        assert_eq!(outside_end(false, false), (Some(false), Leave::Unasked));
    }

    #[test]
    fn an_end_from_outside_stops_the_app_and_keeps_the_cd_choice() {
        let (_e, mut s) = env();
        let app = s.app().unwrap();
        stop(app, false);
        assert!(!app.running && app.cd_on_exit, "like closing the window");

        let (_e, mut s) = env();
        let app = s.app().unwrap();
        stop(app, true);
        assert!(!app.running && !app.cd_on_exit, "like a signal");

        // already quit: what was chosen then stays
        let (_e, mut s) = env();
        let app = s.app().unwrap();
        app.cd_on_exit = false;
        app.running = false;
        stop(app, false);
        assert!(!app.cd_on_exit);
    }
}
