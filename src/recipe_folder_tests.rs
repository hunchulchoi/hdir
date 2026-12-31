use super::*;
use std::fs;

const ONE: &str = "[[recipes]]\nname = \"a\"\nserver = \"s\"\n";

fn folder(text: &str) -> tempfile::TempDir {
    let t = tempfile::tempdir().unwrap();
    fs::write(t.path().join(FOLDER_FILE), text).unwrap();
    t
}

fn text(at: &Path) -> Text {
    read(at).unwrap().expect("a file")
}

#[test]
fn a_folder_without_the_file_has_nothing() {
    let t = tempfile::tempdir().unwrap();
    assert_eq!(read(t.path()), Ok(None));
    assert_eq!(read(&t.path().join("gone")), Ok(None));
    // not that of the folder above
    let t = folder(ONE);
    fs::create_dir(t.path().join("sub")).unwrap();
    assert_eq!(read(&t.path().join("sub")), Ok(None));
    let got = text(t.path());
    assert_eq!((&*got.text, &*got.folder), (ONE, t.path()));
}

#[test]
fn what_nobody_could_read_through_is_refused() {
    let big = folder(&"#".repeat(MOST as usize + 1));
    assert!(read(big.path()).unwrap_err().contains("64"));
    let full = folder(&"#".repeat(MOST as usize));
    assert!(read(full.path()).is_ok());
    let t = tempfile::tempdir().unwrap();
    fs::write(t.path().join(FOLDER_FILE), b"name = \"\xff\"").unwrap();
    assert!(read(t.path()).unwrap_err().contains("UTF-8"));
    let t = tempfile::tempdir().unwrap();
    fs::create_dir(t.path().join(FOLDER_FILE)).unwrap();
    assert!(read(t.path()).is_err());
}

/// Opening one waits for whoever writes into it.
#[cfg(unix)]
#[test]
fn a_fifo_holds_up_nobody() {
    use std::os::unix::ffi::OsStrExt;
    let t = tempfile::tempdir().unwrap();
    let at = t.path().join(FOLDER_FILE);
    let c = std::ffi::CString::new(at.as_os_str().as_bytes()).unwrap();
    // SAFETY: a plain syscall on a path of the test's own
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    let (tx, rx) = std::sync::mpsc::channel();
    let at = t.path().to_path_buf();
    std::thread::spawn(move || tx.send(read(&at)));
    let got = rx.recv_timeout(std::time::Duration::from_secs(20));
    assert!(got.expect("it hangs").is_err());
}

#[test]
fn a_yes_is_for_this_text_in_this_folder() {
    let conf = tempfile::tempdir().unwrap();
    let (a, b) = (folder(ONE), folder(ONE));
    let first = text(a.path());
    assert!(!first.allowed(conf.path()));
    first.allow(conf.path()).unwrap();
    assert!(text(a.path()).allowed(conf.path()));
    assert!(!text(b.path()).allowed(conf.path()), "another folder");
    // one letter; the end of a line; what is not shown
    let changed = [
        ONE.replace("\"s\"", "\"t\""),
        ONE.replace('\n', "\r\n"),
        format!("{ONE}\n"),
        format!("\u{feff}{ONE}"),
    ];
    for now in changed {
        fs::write(a.path().join(FOLDER_FILE), &now).unwrap();
        assert!(!text(a.path()).allowed(conf.path()), "{now:?}");
    }
    // as it was: the yes still holds, until it is taken back
    fs::write(a.path().join(FOLDER_FILE), ONE).unwrap();
    assert!(text(a.path()).allowed(conf.path()));
    first.forbid(conf.path()).unwrap();
    assert!(!text(a.path()).allowed(conf.path()));
}

#[test]
fn a_letter_that_is_not_seen_is_written_out() {
    let t = folder("a = \"\u{202e}x\"\r\n\tb = 1\nc = \"\u{200b}\"\n가 = \"\u{1b}[2J\"\n");
    let lines = text(t.path()).lines();
    let odd: Vec<bool> = lines.iter().map(|(_, odd)| *odd).collect();
    assert_eq!(odd, [true, false, true, true], "{lines:?}");
    assert_eq!(lines[0].0, "a = \"\\u{202e}x\"");
    assert_eq!(lines[1].0, "    b = 1");
    assert_eq!(lines[2].0, "c = \"\\u{200b}\"");
    assert_eq!(lines[3].0, "가 = \"\\u{1b}[2J\"");
    // blanks that are letters
    let t = folder("a = \"\u{3164}\u{2800}\"\n");
    assert_eq!(
        text(t.path()).lines()[0],
        ("a = \"\\u{3164}\\u{2800}\"".into(), true)
    );
    // an old Mac's end of a line would hide what is before it
    let t = folder("run = \"rm\"\rok = 1\n");
    assert!(text(t.path()).lines()[0].1);
}
