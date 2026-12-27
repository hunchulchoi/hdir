//! The two halves of work that takes the terminal (HDIR-418), and what may
//! have changed between them: the window does not stop for the work.

use super::super::work::Work;
#[cfg(unix)]
use super::ssh_panels::{env_with, submit, wait_remote};
use super::*;
use std::sync::Mutex;

/// Tick until the panels are read.
fn read(app: &mut App) {
    let start = Instant::now();
    while app.panels.iter().any(|p| p.loading.is_some()) {
        app.tick();
        assert!(start.elapsed() < Duration::from_secs(30), "not read");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// The halves are called in order, and `after` gets the job as the work left it.
#[test]
fn what_follows_the_work_gets_the_job_and_what_came_of_it() {
    let (_t, mut app) = fixture();
    let work = Work::new(
        vec!["asked"],
        |job, _| {
            job.push("done");
            7
        },
        |app, job, came, left| {
            assert!(left.is_ok());
            app.status = Some(format!("{job:?} {came:?}"));
        },
    );
    app.run_here(Some(work), |f| Ok(f()));
    assert_eq!(app.status.as_deref(), Some(r#"["asked", "done"] Some(7)"#));
}

#[test]
fn work_that_was_not_run_says_so_and_work_that_was_keeps_what_came() {
    for (runs, want) in [(false, "None no tty"), (true, "Some(7) no tty")] {
        let (_t, mut app) = fixture();
        let work = Work::new(
            (),
            |(), _| 7,
            |app, (), came, left| {
                app.status = Some(format!("{came:?} {}", left.unwrap_err()));
            },
        );
        app.run_here(Some(work), |f| {
            if runs {
                let _ = f();
            }
            Err(std::io::Error::other("no tty"))
        });
        assert_eq!(app.status.as_deref(), Some(want));
    }
}

/// It can be done on another thread: that is what the split is for.
#[test]
fn the_work_can_go_to_another_thread() {
    fn goes<T: Send + 'static>(_: &T) {}
    let (_t, mut app) = fixture();
    app.pending_shell = Some(ShellJob {
        cmd: Some("true".into()),
        cwd: app.panels[0].cwd.clone(),
        session: None,
    });
    goes(&app.shell_work().unwrap());
}

/// The panel went on to another folder meanwhile: a file there that has the
/// name of the edited one is another file.
#[test]
fn the_cursor_stays_where_the_panel_has_gone_during_an_edit() {
    for goes_on in [false, true] {
        let (t, mut app) = fixture();
        let (one, two) = (t.path().join("one"), t.path().join("two"));
        for dir in [&one, &two] {
            std::fs::create_dir(dir).unwrap();
            for name in ["a.txt", "b.txt"] {
                std::fs::write(dir.join(name), "x").unwrap();
            }
        }
        let show = |app: &mut App, dir: &Path, on: &str| {
            app.panels[0].cwd = dir.to_path_buf();
            app.reload_panel(0, Some(on.into()));
            read(app);
        };
        show(&mut app, &one, "b.txt");
        app.editor_runner = Arc::new(|_: &[OsString]| Ok(()));
        app.pending_edit = Some(EditJob {
            argv: vec!["ed".into()],
            panel: 0,
            name: "b.txt".into(),
            listed: true,
            config: None,
        });
        let work = app.edit_work();
        let now = if goes_on { &two } else { &one };
        show(&mut app, now, "a.txt");
        app.run_here(work, |f| Ok(f()));
        read(&mut app);
        let on = app.panels[0].current().unwrap().os_name.clone();
        assert_eq!(on, if goes_on { "a.txt" } else { "b.txt" });
    }
}

/// The login of an attempt that was given up while it was typed changes
/// nothing of the one that took its place.
#[cfg(unix)]
#[test]
fn a_login_that_was_given_up_meanwhile_is_not_gone_on_with() {
    for given_up in [false, true] {
        let (_t, mut app, fake) = env_with(false);
        submit(&mut app, "ssh prod");
        let start = Instant::now();
        while app.pending_master.is_empty() {
            app.tick();
            assert!(start.elapsed() < Duration::from_secs(30), "no answer");
            std::thread::sleep(Duration::from_millis(2));
        }
        let work = app.master_work();
        let mine = app.connecting[0].unwrap();
        if given_up {
            app.connecting[0] = Some(mine + 1);
        }
        app.status = None;
        app.run_here(work, |f| Ok(f()));
        assert_eq!(fake.interactive.lock().unwrap().len(), 1);
        if given_up {
            assert_eq!(app.connecting[0], Some(mine + 1));
            assert_eq!(app.status, None);
        } else {
            wait_remote(&mut app);
            assert!(app.panels[0].location.is_remote(), "{:?}", app.status);
        }
    }
}

/// What the commands of an update say goes through the launcher: the window
/// has no terminal of its own that could be written to.
#[test]
fn what_is_said_between_programs_goes_through_the_launcher() {
    struct Says(Mutex<Vec<String>>);
    impl launcher::Launcher for Says {
        fn run(&self, _: &[OsString], _: &Path) -> Result<(), String> {
            Ok(())
        }
        fn spawn_detached(&self, _: &[OsString], _: &Path) -> Result<(), String> {
            unreachable!()
        }
        fn wait_key(&self) {}
        fn say(&self, line: &str) {
            self.0.lock().unwrap().push(line.to_string());
        }
    }
    let (_t, mut app) = fixture();
    let says = Arc::new(Says(Mutex::default()));
    app.launcher = says.clone();
    let work = Work::new((), |(), hands| hands.say("$ x"), |_, (), _, _| {});
    app.run_here(Some(work), |f| Ok(f()));
    assert_eq!(*says.0.lock().unwrap(), ["\r\n$ x"]);
}
