//! The shell in a panel on a real server, for the tests of both ways to log in.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use hdir::remote::{SshTarget, exec_argv, sh_quote};
use hdir::session::{Cmd, Established};
use hdir::shellpane::pty::{self, Front, Pty};
use hdir::shellpane::server::{ServerPty, parse_answer, question};

/// Removes the (empty) folder the test made.
struct EmptyDir(Arc<dyn Cmd>, SshTarget, String);

impl Drop for EmptyDir {
    fn drop(&mut self) {
        let q = String::from_utf8(sh_quote(self.2.as_bytes())).unwrap();
        let _ = self
            .0
            .run(&exec_argv(&self.1, format!("rmdir -- {q}").as_bytes()));
    }
}

/// `sleepers`: how many `sleep`s of so many seconds run on the server.
pub fn tells_what_runs_and_leaves_nothing(
    cmd: &Arc<dyn Cmd>,
    est: &Established,
    sleepers: impl Fn(&Arc<dyn Cmd>, &SshTarget, u32) -> usize,
) {
    // a length nothing else on the server sleeps for
    const SECS: u32 = 4_067;
    let target = est.session.target.clone();
    let made = cmd.run(&exec_argv(&target, b"mktemp -d"));
    assert_eq!(made.code, Some(0), "mktemp -d failed");
    let dir = String::from_utf8(made.stdout).unwrap();
    let dir = dir.trim_end().to_string();
    assert!(dir.starts_with('/') && !dir.contains('\n'), "{dir:?}");
    let _cleanup_dir = EmptyDir(Arc::clone(cmd), target.clone(), dir.clone());

    let argv = hdir::remote::remote_panel_shell_argv(&target, dir.as_bytes(), true);
    let (set, remove) = pty::shell_env(std::env::vars_os().map(|(name, _)| name), true);
    let ssh = pty::spawn(&argv, "/".as_ref(), &set, &remove, 24, 80, 100).unwrap();
    let session = Arc::clone(&est.session);
    let ask = move |pid, stop: &AtomicBool| {
        let out = session.exec_cancellable_quiet(&question(pid), stop);
        parse_answer(&out.ok()?.stdout)
    };
    let mut shell = ServerPty::new(Box::new(ssh), Arc::new(ask), Instant::now);
    let until = |shell: &mut ServerPty, what: &str, ok: &dyn Fn(&ServerPty) -> bool| {
        let start = Instant::now();
        while !ok(shell) {
            let text = shell.screen().lock().unwrap().text();
            assert!(start.elapsed() < Duration::from_secs(30), "{what}:\n{text}");
            shell.take_changed();
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    until(&mut shell, "the prompt", &|s| s.front() == Front::Shell);
    assert_eq!(shell.folder(), Some(PathBuf::from(&dir)));
    println!("the server's shell: {:?}", shell.program());
    // (nothing of this goes into the history of the server's user)
    shell.send(b" unset HISTFILE\r");
    until(&mut shell, "the prompt again", &|s| {
        s.front() == Front::Shell
    });
    shell.send(format!(" cd /; echo \"[$COLORTERM]\"; sleep {SECS}\r").as_bytes());
    until(&mut shell, "the program", &|s| s.front() == Front::Program);
    assert_eq!(shell.folder(), Some(PathBuf::from("/")));
    let text = shell.screen().lock().unwrap().text();
    assert!(text.contains("[truecolor]"), "{text}");
    assert_eq!(sleepers(cmd, &target, SECS), 1);
    // ended here, it and what runs in it end there
    shell.end();
    shell.finish();
    let start = Instant::now();
    while sleepers(cmd, &target, SECS) != 0 {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "it goes on there"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}
