//! HDIR-585: what a plugin tells of a run. Every path is in a folder of the
//! test's own, also what stands for the home folder.

use std::fs;
use std::time::{Duration, SystemTime};

use super::*;
use crate::journal::{FAILED, OK, Op, PARTIAL};
use crate::journal_undo::{Cannot, State, cannot, state};

fn secs(n: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(n)
}

fn run_of(end: End) -> Run {
    Run {
        name: "s3".into(),
        title: "버킷".into(),
        action: "내려받기".into(),
        end,
        since: SystemTime::now(),
        // (it goes on while the test makes its files)
        until: SystemTime::now() + Duration::from_secs(600),
        hidden: Vec::new(),
    }
}

/// A folder that stands for home, config and the plugin's, and one to work in.
fn places() -> (tempfile::TempDir, Keep, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    // (on Windows that would be a `\\?\` path, which nothing writes)
    let at = match cfg!(windows) {
        true => t.path().to_path_buf(),
        false => fs::canonicalize(t.path()).unwrap(),
    };
    let keep = Keep {
        folders: vec![at.join("users/me"), at.join("users/me/Downloads")],
        config: at.join("config"),
        plugin: at.join("config/plugins/s3"),
    };
    let work = at.join("work");
    for d in [&keep.folders[1], &keep.plugin, &work] {
        fs::create_dir_all(d).unwrap();
    }
    (t, keep, work)
}

fn line(parts: &[&str]) -> String {
    parts.join("\t") + "\n"
}

fn made(p: &Path) -> String {
    line(&["made", p.to_str().unwrap()])
}

/// The run's own record first.
fn records_of(text: &str, run: &Run, keep: &Keep) -> Vec<Entry> {
    let until = Instant::now() + Duration::from_secs(60);
    let (own, files) = sorted(run, parse(text.as_bytes()));
    let kept = Kept::of(keep);
    let files = files.into_iter().map(|b| b.looked_at(run, &kept, until));
    std::iter::once(own).chain(files).collect()
}

/// A file that was there for a while comes to `to` by a rename.
fn comes_from(from: &Path, to: &Path) {
    fs::write(from, "1").unwrap();
    let file = fs::File::options().write(true).open(from).unwrap();
    file.set_modified(SystemTime::now() - Duration::from_secs(90))
        .unwrap();
    drop(file);
    fs::rename(from, to).unwrap();
}

fn identified(e: &Entry) -> Vec<bool> {
    e.items.iter().map(|i| i.ino.is_some()).collect()
}

#[test]
fn plugin_report_lines_are_read_and_bad_ones_counted() {
    let t = tempfile::tempdir().unwrap();
    let a = t.path().join("a b");
    let b = t.path().join("한글");
    let text = format!(
        "\u{feff}{}\r\nmoved\t{}\t{}\n\ndid\tdeleted s3://b/k\n",
        made(&a).trim_end(),
        a.display(),
        b.display()
    );
    let got = parse(text.as_bytes());
    assert_eq!(
        got.said,
        [
            Said::Made(a.clone()),
            Said::Moved(a.clone(), b),
            Said::Did("deleted s3://b/k".into())
        ]
    );
    assert_eq!((got.malformed, got.over), (0, 0));
    let up = format!("{}/x/../y", t.path().display());
    let bad = [
        "made\trelative".to_string(),
        format!("made\t{up}"),
        format!("made\t{}\u{1}", a.display()),
        format!("made\t{0}\t{0}", a.display()),
        format!("moved\t{}", a.display()),
        "did".to_string(),
        "did\t ".to_string(),
        "gone\t/x".to_string(),
    ];
    let mut bytes = bad.join("\n").into_bytes();
    bytes.extend_from_slice(b"\ndid\t\xff\n");
    let got = parse(&bytes);
    assert_eq!((got.said.len(), got.malformed), (0, 9), "{:?}", got.said);
}

#[test]
fn plugin_report_only_so_much_is_read() {
    let text = "did\tx\n".repeat(MAX_LINES + 5);
    let got = parse(text.as_bytes());
    assert_eq!((got.said.len(), got.over), (MAX_LINES, 5));
    let t = tempfile::tempdir().unwrap();
    let at = t.path().join("r");
    fs::write(&at, "did\t".to_string() + &"y".repeat(2 * MAX_BYTES)).unwrap();
    let got = read(&at);
    assert_eq!(got.len(), MAX_BYTES + 1);
    // (a line that was cut is not taken)
    let got = parse(&got);
    assert_eq!((got.said.len(), got.over), (0, 1));
}

#[cfg(unix)]
#[test]
fn plugin_report_a_link_or_a_fifo_in_its_place_is_not_read() {
    let t = tempfile::tempdir().unwrap();
    let real = t.path().join("real");
    fs::write(&real, "did\tx\n").unwrap();
    let link = t.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert_eq!(read(&real), b"did\tx\n");
    assert_eq!(read(&link), b"");
    let fifo = t.path().join("fifo");
    let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
    // SAFETY: a path of this test's folder
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(read(&fifo)));
    assert_eq!(rx.recv_timeout(Duration::from_secs(10)).unwrap(), b"");
}

#[test]
fn plugin_report_only_what_is_new_is_taken_for_made() {
    let since = secs(1000);
    let (old, new) = (Some(secs(500)), Some(secs(999)));
    let run = (since, secs(2000));
    let at = |changed, born, modified| Times {
        changed,
        born,
        modified,
    };
    let made = |dir, c, b, m| fresh(false, dir, at(c, b, m), run, false);
    // a file: changed since, and born since, or never written after its birth
    assert!(made(false, new, new, new));
    assert!(made(false, new, None, old));
    assert!(!made(false, new, old, old), "an old one, renamed or chmod");
    // macOS pulls the birth back to an older time that is given: a download
    // has whole seconds, what was written at once has not
    let mac = |b, m| fresh(false, false, at(new, b, m), run, true);
    assert!(mac(old, old), "a download that keeps its time");
    let odd = old.map(|t| t + Duration::from_nanos(1200));
    assert!(!mac(odd, odd), "an old one, renamed or chmod");
    assert!(!mac(old, new) && !mac(old, Some(secs(600))));
    assert!(!made(false, new, old, new), "an old file that was added to");
    assert!(!made(false, new, old, Some(secs(600))), "an old one, chmod");
    assert!(!made(false, old, old, old));
    assert!(!made(false, Some(secs(997)), new, new));
    assert!(made(false, Some(secs(998)), new, new));
    // a folder changes whenever something is put in it: its birth tells
    assert!(made(true, new, new, new));
    assert!(!made(true, new, old, new), "an old folder with a new file");
    assert!(!made(true, new, None, new));
    // without a change time (Windows): born, else written
    assert!(made(false, None, new, old));
    assert!(!made(false, None, old, new));
    assert!(made(false, None, None, new));
    // moved: a change that is no write
    let moved = |c, b, m| fresh(true, true, at(c, b, m), run, false);
    assert!(moved(new, old, old));
    assert!(!moved(old, old, old));
    assert!(
        !moved(new, old, new),
        "written to, or something was put in it"
    );
    assert!(moved(Some(secs(1001)), old, new), "written, then moved");
    // (no change time: FAT on Windows)
    assert!(moved(None, new, old) && !moved(None, old, new));
    assert!(!moved(None, old, old));
    // what was changed after the run is the user's
    let (last, after) = (Some(secs(2000)), Some(secs(2001)));
    assert!(made(false, last, new, last) && !made(false, after, new, after));
    assert!(made(true, last, new, last) && !made(true, after, new, after));
    assert!(moved(last, old, old) && !moved(after, old, old));
    assert!(made(false, None, new, last) && !made(false, None, new, after));
}

#[test]
fn plugin_report_a_run_is_one_record_that_cannot_be_undone() {
    let (_t, keep, _work) = places();
    for (end, result, reason) in [
        (End::Ok, OK, None),
        (End::Failed("exit 3".into()), FAILED, Some("exit 3")),
        (End::Stopped("취소됨".into()), PARTIAL, Some("취소됨")),
    ] {
        let mut run = run_of(end);
        run.hidden = vec!["typed-secret".into()];
        let long = "z".repeat(500);
        let text = format!("did\tdeleted typed-secret and password=hunter22\ndid\t{long}\nbad\n");
        let got = records_of(&text, &run, &keep);
        assert_eq!(got.len(), 1);
        let e = &got[0];
        assert_eq!(e.op, Op::Plugin);
        let by = e.by.as_ref().unwrap();
        assert_eq!(
            (by.name.as_str(), by.title.shown()),
            ("s3", "버킷".to_string())
        );
        assert_eq!(e.items[0].name.shown(), "내려받기");
        assert_eq!(e.items[0].result, result);
        assert_eq!(e.items[0].reason.as_deref(), reason);
        assert_eq!(e.malformed, 1);
        let did = e.items[1].name.shown();
        assert!(
            !did.contains("typed-secret") && !did.contains("hunter22"),
            "{did}"
        );
        assert!(did.contains("deleted"), "{did}");
        assert!(e.items[2].name.shown().chars().count() <= 200);
        assert!(e.items.iter().all(|i| i.no_undo || !i.did()));
        assert!(e.wrote());
        assert_eq!(cannot(e), Some(Cannot::Plugin));
        assert_eq!(state(e, true), State::Cannot);
    }
}

#[test]
fn plugin_report_what_was_made_is_a_copy_from_the_plugin() {
    let (_t, keep, work) = places();
    let run = run_of(End::Ok);
    let sub = work.join("sub");
    fs::create_dir(&sub).unwrap();
    fs::write(work.join("a"), "12345").unwrap();
    fs::write(sub.join("b"), "1").unwrap();
    let text = [
        &work.join("a"),
        &sub,
        &sub.join("b"),
        &work.join("a"),
        &work.join("no"),
    ]
    .map(|p| made(p))
    .concat();
    let got = records_of(&text, &run, &keep);
    // the run's own, then one a folder
    let ops: Vec<_> = got.iter().map(|e| e.op).collect();
    assert_eq!(ops, [Op::Plugin, Op::Copy, Op::Copy]);
    let first = &got[1];
    // (hdir did not see whether the plugin replaced one)
    assert!(!first.knows_replaced);
    assert_eq!(first.src.as_ref().unwrap().kind, "plugin");
    assert_eq!(first.src.as_ref().unwrap().host.as_deref(), Some("s3"));
    assert_eq!(first.by.as_ref().unwrap().title.shown(), "버킷");
    assert_eq!(first.current(&first.items[0]), Some(work.join("a")));
    let names: Vec<_> = first.items.iter().map(|i| i.name.shown()).collect();
    assert_eq!(names, ["a", "sub", "no"]);
    // a folder only where its birth is known
    let born = fs::metadata(&sub).unwrap().created().is_ok();
    assert_eq!(identified(first), [true, born, false]);
    assert_eq!(first.items[0].size, Some(5));
    if born {
        assert_eq!(
            (first.items[1].files, first.items[1].bytes),
            (Some(1), Some(1))
        );
    }
    assert_eq!(state(first, true), State::Partly);
}

#[test]
fn plugin_report_an_old_file_and_the_folders_of_the_user_get_no_identity() {
    let (_t, keep, work) = places();
    let home = keep.folders[0].clone();
    fs::write(work.join("old"), "1").unwrap();
    let mut run = run_of(End::Ok);
    // (as if it had been there for a while when the run began)
    run.since = SystemTime::now() + Duration::from_secs(60);
    let got = records_of(&made(&work.join("old")), &run, &keep);
    assert_eq!(identified(&got[1]), [false]);
    // new, but not to be taken
    let run = run_of(End::Ok);
    fs::write(keep.config.join("config.toml"), "").unwrap();
    fs::write(keep.plugin.join("list.sh"), "").unwrap();
    let all = [
        home.clone(),
        keep.folders[1].clone(),
        home.parent().unwrap().to_path_buf(),
        keep.config.clone(),
        keep.plugin.clone(),
        keep.plugin.join("list.sh"),
        keep.config.join("config.toml"),
        work.parent().unwrap().to_path_buf(),
    ];
    for path in &all {
        let got = records_of(&made(path), &run, &keep);
        assert_eq!(identified(&got[1]), [false], "{path:?}");
    }
    // also by another way to it
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(home.parent().unwrap(), work.join("way")).unwrap();
        let got = records_of(&made(&work.join("way/me")), &run, &keep);
        assert_eq!(identified(&got[1]), [false]);
    }
}

#[test]
fn plugin_report_a_move_is_a_move_record() {
    let (_t, keep, work) = places();
    let to = work.join("to");
    fs::create_dir(&to).unwrap();
    comes_from(&work.join("same"), &to.join("same"));
    comes_from(&work.join("old name"), &to.join("new name"));
    // (what is still at its old place was not moved)
    comes_from(&work.join("stays"), &to.join("stays"));
    fs::write(work.join("stays"), "1").unwrap();
    let moved = |a: &str, b: &str| {
        let (a, b) = (work.join(a), to.join(b));
        line(&["moved", a.to_str().unwrap(), b.to_str().unwrap()])
    };
    let text = moved("same", "same") + &moved("old name", "new name") + &moved("stays", "stays");
    let got = records_of(&text, &run_of(End::Ok), &keep);
    assert_eq!(got.len(), 2);
    let e = &got[1];
    assert_eq!(e.op, Op::Move);
    assert_eq!(e.by.as_ref().unwrap().name, "s3");
    assert_eq!(e.original(&e.items[1]), work.join("old name"));
    assert_eq!(e.current(&e.items[1]), Some(to.join("new name")));
    assert_eq!(identified(e), [true, true, false]);
}

/// A plugin that names the folder it moved a file into: that one was there.
#[test]
fn plugin_report_a_folder_that_got_a_file_was_not_moved() {
    let (_t, keep, work) = places();
    let (old, dir) = (work.join("a"), work.join("dir"));
    fs::create_dir(&dir).unwrap();
    fs::write(&old, "1").unwrap();
    fs::rename(&old, dir.join("a")).unwrap();
    let text = line(&["moved", old.to_str().unwrap(), dir.to_str().unwrap()]);
    let got = records_of(&text, &run_of(End::Ok), &keep);
    assert_eq!(identified(&got[1]), [false]);
}

/// `u` would put a file there.
#[test]
fn plugin_report_what_came_out_of_a_kept_folder_does_not_go_back() {
    let (_t, keep, work) = places();
    let moved = |from: &Path| {
        let to = work.join("x");
        fs::create_dir_all(from.parent().unwrap()).unwrap();
        comes_from(from, &to);
        let text = line(&["moved", from.to_str().unwrap(), to.to_str().unwrap()]);
        identified(&records_of(&text, &run_of(End::Ok), &keep)[1])
    };
    assert_eq!(moved(&keep.config.join("config.toml")), [false]);
    assert_eq!(moved(&keep.plugin.join("list.sh")), [false]);
    assert_eq!(moved(&keep.folders[1].join("x")), [true]);
    // (its folder went, too)
    let gone = work.join("gone/x");
    let to = work.join("y");
    comes_from(&work.join("z"), &to);
    let text = line(&["moved", gone.to_str().unwrap(), to.to_str().unwrap()]);
    let got = records_of(&text, &run_of(End::Ok), &keep);
    assert_eq!(identified(&got[1]), [true]);
}

/// A value that is the beginning of another leaves nothing of that one.
#[test]
fn plugin_report_the_longer_value_is_hidden_first() {
    let hidden = ["abcd".to_string(), "abcdefgh".to_string()];
    assert_eq!(kept_text("used abcdefgh", &hidden), "used ***");
}

/// To look there would log in on the other computer.
#[cfg(windows)]
#[test]
fn plugin_report_a_path_on_another_computer_is_not_looked_at() {
    for path in [r"\\host\share\x", r"\\?\UNC\host\share\x", r"\\.\pipe\x"] {
        assert_eq!(path_of(path), None, "{path}");
    }
    assert!(path_of(r"C:\a\b").is_some());
}

#[test]
fn plugin_report_past_so_many_records_the_rest_is_counted() {
    let (_t, keep, work) = places();
    let text: String = (0..MAX_RECORDS + 3)
        .map(|n| made(&work.join(format!("d{n}/f"))))
        .collect();
    let got = records_of(&text, &run_of(End::Ok), &keep);
    assert_eq!(got.len(), MAX_RECORDS + 1);
    assert_eq!(got[0].items_truncated, 3);
}

/// What the rule for `moved` stands on, on Windows too: a rename changes only
/// the change time, a write both times to the same.
#[test]
fn plugin_report_a_rename_and_a_write_differ_in_the_times_they_set() {
    use std::io::Write as _;
    let t = tempfile::tempdir().unwrap();
    let (a, b, dir) = (t.path().join("a"), t.path().join("b"), t.path().join("dir"));
    let times = |p: &Path| {
        let meta = fs::symlink_metadata(p).unwrap();
        (changed_at(p, &meta).unwrap(), meta.modified().unwrap())
    };
    let from = SystemTime::now() - SLACK;
    comes_from(&a, &b);
    let (changed, modified) = times(&b);
    assert!(changed >= from && changed <= SystemTime::now() + SLACK);
    assert!(modified < from);
    let mut file = fs::File::options().append(true).open(&b).unwrap();
    file.write_all(b"2").unwrap();
    drop(file);
    let (changed, modified) = times(&b);
    assert_eq!(changed, modified);
    // a folder: something is put in it, then it is renamed
    fs::create_dir(&dir).unwrap();
    fs::rename(&b, dir.join("b")).unwrap();
    let (changed, modified) = times(&dir);
    assert_eq!(changed, modified);
    std::thread::sleep(Duration::from_millis(50));
    let to = t.path().join("to");
    fs::rename(&dir, &to).unwrap();
    let (changed, modified) = times(&to);
    assert!(changed > modified, "{changed:?} {modified:?}");
}

/// Between the end of the run and hdir's look the user may have saved it.
#[test]
fn plugin_report_what_was_changed_after_the_run_gets_no_identity() {
    let (_t, keep, work) = places();
    let (a, b) = (work.join("a"), work.join("b"));
    let mut run = run_of(End::Ok);
    fs::write(&a, "1").unwrap();
    fs::write(&b, "1").unwrap();
    run.until = SystemTime::now();
    std::thread::sleep(Duration::from_millis(50));
    fs::write(&b, "the user's").unwrap();
    let got = records_of(&(made(&a) + &made(&b)), &run, &keep);
    assert_eq!(identified(&got[1]), [true, false]);
}
