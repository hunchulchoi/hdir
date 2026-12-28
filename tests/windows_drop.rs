//! HDIR-479: files dropped onto a real console. hdir runs in one that is not
//! shown, and gets the paths as Windows Terminal types them. hdir reads and
//! writes the config folder of whoever runs it, which nothing can redirect:
//! only on the throwaway computers of GitHub.
#![cfg(windows)]

use hdir::shellpane::pty::{self, LocalPty, Pty};
use std::ffi::OsString;
use std::path::Path;
use std::time::{Duration, Instant};

fn shown(p: &LocalPty) -> String {
    p.screen().lock().unwrap().text()
}

/// Type `text` until `what` is shown. A console that stalls in the middle of
/// a text for longer than hdir waits for the rest gives half a path: then it
/// is done again.
#[track_caller]
fn dropped(p: &mut LocalPty, text: &str, what: &str) {
    for _ in 0..6 {
        assert!(p.send(text.as_bytes()));
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10) {
            if shown(p).contains(what) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        eprintln!("once more, after\n{}", shown(p));
        // (what was opened or asked instead)
        for _ in 0..2 {
            p.send(b"\x1b");
            std::thread::sleep(Duration::from_millis(500));
        }
    }
    panic!("no {what:?} in\n{}", shown(p));
}

/// hdir with its panels at `folder`, past the start screen.
fn hdir_at(folder: &Path) -> LocalPty {
    let set: [(OsString, OsString); 6] = [
        ("HDIR_LANG", "ko"),
        ("HDIR_NO_UPDATE_CHECK", "1"),
        ("HDIR_NO_DOCKER", "1"),
        ("HDIR_NO_CRON", "1"),
        ("HDIR_NO_SERVICES", "1"),
        ("HDIR_NO_PACKAGES", "1"),
    ]
    .map(|(k, v)| (k.into(), v.into()));
    let argv: [OsString; 1] = [env!("CARGO_BIN_EXE_hdir").into()];
    let mut p = pty::spawn(&argv, folder, &set, &[], 40, 140, 100).unwrap();
    let start = Instant::now();
    while !shown(&p).contains("lies-here") {
        assert!(p.ended().is_none(), "it ended:\n{}", shown(&p));
        assert!(start.elapsed() < Duration::from_secs(60), "{}", shown(&p));
        // (the start screen)
        p.send(b"\x1b");
        std::thread::sleep(Duration::from_millis(500));
    }
    p
}

#[test]
fn files_dropped_onto_the_console_are_copied_and_another_path_is_typed() {
    if std::env::var_os("HDIR_HOSTED_WINDOWS_RUNNER").is_none() {
        eprintln!("skipped: it would use your own config folder");
        return;
    }
    let t = tempfile::tempdir().unwrap();
    let (work, from) = (t.path().join("work"), t.path().join("from"));
    std::fs::create_dir(&work).unwrap();
    std::fs::create_dir(&from).unwrap();
    std::fs::write(work.join("lies-here.txt"), "x").unwrap();
    // (long enough for more than one burst; the names say `y` and `d`, and
    // the console gives `–` and an emoji in its own ways)
    let names: Vec<String> = (0..12)
        .map(|i| format!("day {i} 한글 – ✔ 😀.txt"))
        .collect();
    let mut text = Vec::new();
    for name in &names {
        std::fs::write(from.join(name), name).unwrap();
        text.push(format!("\"{}\"", from.join(name).display()));
    }
    let mut p = hdir_at(&work);

    dropped(&mut p, &text.join(" "), "12개를 다음 폴더로");
    let last = work.join(names.last().unwrap());
    let start = Instant::now();
    while !last.exists() {
        assert!(start.elapsed() < Duration::from_secs(60), "{}", shown(&p));
        // (a key right after the question opens is no answer)
        if shown(&p).contains("다음 폴더로") {
            p.send(b"c");
        }
        std::thread::sleep(Duration::from_millis(700));
    }
    for name in &names {
        assert!(from.join(name).exists(), "a copy");
    }

    // no such file: the keys do what they did, here on the command line
    let none = r"\none\such-day.txt";
    dropped(&mut p, &format!("C:{none}"), none);
    assert!(work.join("lies-here.txt").exists());
    p.end();
    p.finish();
}
