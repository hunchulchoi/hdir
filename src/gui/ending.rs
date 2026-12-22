//! The end of `hdir-gui`, whichever way it comes: the quit steps run once.
//!
//! Most ends leave the event loop and `main` runs the steps. On macOS Quit in
//! the Dock (and log-out) makes AppKit end the process: nothing returns, and
//! the loop's last call is all that still runs.

use std::path::PathBuf;

use crate::app::App;
use crate::startup;

/// The app until it ends, then only the exit code.
pub struct Session {
    app: Option<App>,
    cwd_file: Option<PathBuf>,
    code: u8,
}

impl Session {
    pub fn new(app: App, cwd_file: Option<PathBuf>) -> Self {
        Session {
            app: Some(app),
            cwd_file,
            code: 0,
        }
    }

    /// `None` once it has ended.
    pub fn app(&mut self) -> Option<&mut App> {
        self.app.as_mut()
    }

    /// Run the quit steps unless they already ran: end the hook commands,
    /// [`startup::finish`], drop the app (its downloaded copies go with it).
    /// Returns the exit code.
    pub fn end(&mut self, result: anyhow::Result<()>, kill_hooks: impl FnOnce()) -> u8 {
        if self.app.is_none() {
            // an error that came after the steps still fails the run
            if let Err(e) = result {
                let _ =
                    std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("hdir: {e}\n"));
                self.code = 1;
            }
            return self.code;
        }
        kill_hooks();
        if let Some(mut app) = self.app.take() {
            // should the steps panic, that is no success
            self.code = 1;
            self.code = startup::finish(&mut app, self.cwd_file.as_deref(), result);
        }
        self.code
    }

    /// The loop's last call. `process_ends_here`: it may be the last code of
    /// the process (macOS).
    pub fn exiting(
        &mut self,
        result: anyhow::Result<()>,
        process_ends_here: bool,
        signalled: bool,
        kill_hooks: impl FnOnce(),
    ) {
        if !process_ends_here {
            // the loop returns, and `main` runs the steps
            kill_hooks();
            return;
        }
        if let Some(app) = self.app.as_mut() {
            stop(app, signalled);
        }
        self.end(result, kill_hooks);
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
        s.exiting(Ok(()), true, false, || {});
        assert!(take_written(&e), "nothing runs after this call");
        assert!(s.app().is_none(), "the app is dropped too");
    }

    #[test]
    fn the_steps_run_once_when_two_ends_come_together() {
        let (e, mut s) = env();
        s.exiting(Ok(()), true, false, || {});
        assert!(take_written(&e));
        s.exiting(Ok(()), true, false, || {});
        assert_eq!(s.end(Ok(()), || {}), 0);
        assert!(!take_written(&e), "not a second time");
    }

    #[test]
    fn where_the_loop_returns_the_steps_wait_for_it() {
        let (e, mut s) = env();
        s.exiting(Ok(()), false, false, || {});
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
                s.exiting(Ok(()), true, false, hooks);
            } else {
                s.end(Ok(()), hooks);
            }
            assert_eq!(*seen.borrow(), [false]);
            assert!(take_written(&e));
        }
    }

    #[test]
    fn a_failure_keeps_its_exit_code() {
        let (e, mut s) = env();
        s.exiting(Err(anyhow::anyhow!("no picture")), true, false, || {});
        assert_eq!(s.end(Ok(()), || {}), 1);
        // no last place after a failure
        assert!(!restore::file(&e.cfg).exists());
        let (_e, mut s) = env();
        s.exiting(Ok(()), true, false, || {});
        assert_eq!(s.end(Err(anyhow::anyhow!("late")), || {}), 1);
    }

    #[test]
    fn a_panic_while_ending_the_hooks_does_not_lose_the_other_steps() {
        let (e, mut s) = env();
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            s.exiting(Ok(()), true, false, || panic!("boom"));
        }));
        assert!(unwound.is_err());
        // the hooks come first: the steps are still to run
        assert_eq!(s.end(Ok(()), || {}), 0);
        assert!(take_written(&e));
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
