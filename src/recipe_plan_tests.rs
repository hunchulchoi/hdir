use super::*;
use std::fs;

fn values() -> Values {
    Values {
        file: Some("app 1.jar".into()),
        date: "20270101-093000".into(),
        ask: vec![("version".into(), "1.2".into())],
        secrets: Default::default(),
    }
}

fn saying(v: &str) -> Values {
    Values {
        ask: vec![("version".into(), v.into())],
        ..values()
    }
}

fn text(s: &str) -> Part {
    Part::Text(s.into())
}

fn version() -> Part {
    Part::Var(Var::Ask("version".into()))
}

fn never<T: std::fmt::Debug>(r: Result<T, No>) -> String {
    match r {
        Err(No::Never(why)) => why,
        other => panic!("{other:?}"),
    }
}

/// Values that a shell would act on, or that would end a text early.
const NASTY: [&str; 9] = [
    "a b",
    "it's",
    "\"q\"",
    "$(touch hacked)",
    "`touch hacked`",
    "x; touch hacked",
    "a\nb\n",
    "한글 버전",
    "-n $HOME * \\n %s",
];

#[test]
fn the_date_is_one_word_that_sorts() {
    let at = LocalTime {
        year: 2027,
        month: 1,
        day: 2,
        hour: 9,
        minute: 5,
        weekday: 6,
    };
    assert_eq!(date(&at, 7), "20270102-090507");
}

#[test]
fn an_answer_is_not_empty_and_names_what_was_asked() {
    let ask = Ask {
        name: "version".into(),
        label: "버전".into(),
    };
    for ok in NASTY {
        assert_eq!(answer(&ask, ok), Ok(()), "{ok}");
    }
    for no in ["", "  ", "a\0b"] {
        assert!(answer(&ask, no).unwrap_err().contains("버전"), "{no:?}");
    }
}

#[test]
fn a_value_in_a_path_is_a_part_of_one_name() {
    let to = Template(vec![
        text("/opt/"),
        version(),
        text("/"),
        Part::Var(Var::Date),
    ]);
    assert_eq!(values().path(&to).unwrap(), "/opt/1.2/20270101-093000");
    let file = Template(vec![text("/opt/"), Part::Var(Var::File)]);
    assert_eq!(values().path(&file).unwrap(), "/opt/app 1.jar");
    let none = Values {
        file: None,
        ..values()
    };
    assert_eq!(none.path(&file), Err(No::Later));
    assert_eq!(
        saying("it's 한글 *").path(&to).unwrap(),
        "/opt/it's 한글 */20270101-093000"
    );
    for no in ["../etc", "a/b", "a\\b", "a\nb", "\u{7f}"] {
        assert!(never(saying(no).path(&to)).contains("version"), "{no:?}");
    }
    // `..` made of a value alone, or of a value and a dot beside it
    for (t, v) in [
        (vec![text("/opt/"), version()], ".."),
        (vec![text("/opt/"), version()], "."),
        (vec![text("/opt/."), version()], "."),
        (vec![text("/opt/."), version(), text("/x")], "."),
    ] {
        never(saying(v).path(&Template(t)));
    }
}

#[test]
fn a_value_in_an_address_is_letters() {
    let url = Template(vec![text("http://a/x?v="), version(), text("&y=1")]);
    assert_eq!(values().url(&url).unwrap(), "http://a/x?v=1.2&y=1");
    assert_eq!(
        saying("a b&c=1/../한#").url(&url).unwrap(),
        "http://a/x?v=a%20b%26c%3D1%2F..%2F%ED%95%9C%23&y=1"
    );
}

#[test]
fn a_service_with_a_value_is_looked_at_as_a_whole() {
    let unit = Template(vec![text("app@"), version()]);
    assert_eq!(values().unit(&unit).unwrap(), "app@1.2.service");
    for no in ["a b", "x;y", "$(x)", "a/b"] {
        let why = never(saying(no).unit(&unit));
        assert!(!why.contains(no), "a value in a reason: {why}");
    }
}

/// A place on another drive, or a part of a name.
#[test]
fn a_value_with_a_colon_is_no_way_to_another_drive() {
    let found = saying("D:x").pattern(&Template(vec![version()]));
    if cfg!(windows) {
        assert!(never(found).contains("version"));
    } else {
        assert!(found.is_ok());
    }
}

fn touch(base: &Path, rel: &str) -> PathBuf {
    let p = base.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(&p, rel).unwrap();
    p
}

fn names(base: &Path, v: &Values, parts: Vec<Part>) -> Vec<String> {
    let pattern = v.pattern(&Template(parts)).unwrap();
    let got = look(base, false, &pattern, &AtomicBool::new(false)).unwrap();
    got.files
        .iter()
        .map(|f| {
            let rel = f.path.strip_prefix(base).unwrap();
            rel.to_string_lossy().replace('\\', "/")
        })
        .collect()
}

#[test]
fn stars_find_files_of_one_folder() {
    let t = tempfile::tempdir().unwrap();
    let b = t.path();
    for f in [
        "app-1.jar",
        "app-2.jar",
        "app-.jar",
        ".app-3.jar",
        "app.jar",
        "sub/app-4.jar",
        "s2/app-5.jar",
        "한글 1.txt",
        "[x].txt",
    ] {
        touch(b, f);
    }
    fs::create_dir(b.join("app-dir.jar")).unwrap();
    let find = |s: &str| names(b, &values(), vec![text(s)]);
    assert_eq!(find("app-*.jar"), ["app-.jar", "app-1.jar", "app-2.jar"]);
    assert_eq!(find("app-?.jar"), ["app-1.jar", "app-2.jar"]);
    assert_eq!(find("./app.jar"), ["app.jar"]);
    assert_eq!(find("*/app-*.jar"), ["s2/app-5.jar", "sub/app-4.jar"]);
    assert_eq!(find("sub//app-4.jar"), ["sub/app-4.jar"]);
    // a dot in front is asked for by name
    assert_eq!(find("*app-3.jar"), Vec::<String>::new());
    assert_eq!(find(".app*"), [".app-3.jar"]);
    // (as macOS may write it, too)
    use unicode_normalization::UnicodeNormalization;
    let nfd: String = "한글 *.txt".nfd().collect();
    assert_eq!(find("한글 *.txt"), ["한글 1.txt"]);
    if cfg!(target_os = "macos") {
        assert_eq!(find(&nfd), ["한글 1.txt"]);
    }
    assert_eq!(find("[x]*"), ["[x].txt"]);
    // what is there under the name is a folder
    let pattern = |s: &str| values().pattern(&Template(vec![text(s)])).unwrap();
    let no = AtomicBool::new(false);
    let dir = look(b, false, &pattern("app-dir.jar"), &no).unwrap();
    assert_eq!((dir.files.len(), dir.others), (0, 1));
    assert_eq!(look(b, false, &pattern("app-*"), &no).unwrap().others, 1);
    // a folder that is not there is nothing found; a base that is not is said
    assert_eq!(find("gone/*.jar"), Vec::<String>::new());
    assert!(look(&b.join("gone"), false, &pattern("*"), &no).is_err());
    assert!(look(b, false, &pattern("*"), &AtomicBool::new(true)).is_err());
}

#[test]
fn a_value_is_no_star() {
    let t = tempfile::tempdir().unwrap();
    touch(t.path(), "app-1.jar");
    touch(t.path(), "app-2.jar");
    let parts = || vec![text("app-"), version(), text("*")];
    assert_eq!(names(t.path(), &saying("*"), parts()), Vec::<String>::new());
    assert_eq!(names(t.path(), &saying("?"), parts()), Vec::<String>::new());
    assert_eq!(names(t.path(), &saying("1"), parts()), ["app-1.jar"]);
    for no in ["../x", "a/b", "a\nb"] {
        never(saying(no).pattern(&Template(parts())));
    }
    never(saying("..").pattern(&Template(vec![version(), text("/x")])));
}

/// The file of a folder may have come with links that lead to somebody's keys.
#[cfg(unix)]
#[test]
fn nothing_outside_of_the_folder_is_found_for_its_own_file() {
    use std::os::unix::fs::symlink;
    let t = tempfile::tempdir().unwrap();
    touch(t.path(), "home/keys/id");
    touch(t.path(), "app/real/id");
    let app = t.path().join("app");
    symlink("../home/keys", app.join("keys")).unwrap();
    symlink("..", app.join("up")).unwrap();
    symlink("real", app.join("build")).unwrap();
    // (a name that only starts like the folder's)
    touch(t.path(), "app-of-others/id");
    symlink("../app-of-others", app.join("near")).unwrap();
    let no = AtomicBool::new(false);
    let pattern = |s: &str| values().pattern(&Template(vec![text(s)])).unwrap();
    let found = |base: &Path, inside: bool, s: &str| {
        let got = look(base, inside, &pattern(s), &no).unwrap();
        (got.files.len(), got.outside)
    };
    for out in ["keys/id", "keys/*", "up/home/keys/id", "near/id"] {
        assert_eq!(found(&app, true, out), (0, 1), "{out}");
        // one's own recipe may
        assert_eq!(found(&app, false, out), (1, 0), "{out}");
    }
    assert_eq!(found(&app, true, "build/id"), (1, 0));
    // (real, build and the way there again; not keys, up, near)
    assert_eq!(found(&app, true, "*/id"), (2, 3));
    // the folder itself may be reached by a link
    let link = t.path().join("link");
    symlink(&app, &link).unwrap();
    assert_eq!(found(&link, true, "real/id"), (1, 0));
    assert_eq!(found(&link, true, "keys/id"), (0, 1));
    // and it is said
    let got = look(&app, true, &pattern("keys/id"), &no).unwrap();
    let why = got.chosen(false).unwrap_err();
    assert!(why.contains("폴더 밖"), "{why}");
}

#[test]
fn a_name_that_is_a_way_elsewhere_on_windows() {
    for way in ["C:\\x", "D:x", "a\\b", "\\\\server\\share\\x", "x:stream"] {
        assert!(is_a_way(way, true), "{way}");
        assert!(!is_a_way(way, false), "{way}");
    }
    assert!(!is_a_way("app-1.2 (3).jar", true));
}

/// There `\` and `:` are in no name, and lead anywhere without a link.
#[cfg(windows)]
#[test]
fn nothing_outside_of_the_folder_is_found_by_what_windows_takes_for_a_way() {
    let t = tempfile::tempdir().unwrap();
    let id = touch(t.path(), "home/keys/id");
    let real = touch(t.path(), "app/real/id");
    let app = t.path().join("app");
    let keys = t.path().join("home").join("keys");
    let made = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(app.join("keys"))
        .arg(&keys)
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    let no = AtomicBool::new(false);
    let pattern = |s: &str| values().pattern(&Template(vec![text(s)])).unwrap();
    let whole = |p: &Path| format!("./{}", p.to_str().unwrap());
    for out in [
        &*whole(&id),
        "keys\\id",
        "real/D:x",
        "keys/id",
        "keys/*",
        ".. /home/keys/id",
    ] {
        match look(&app, true, &pattern(out), &no) {
            Ok(got) => assert!(got.files.is_empty(), "{out}: {got:?}"),
            Err(why) => assert!(!why.is_empty()),
        }
    }
    // (not even one that is in it: the file is for every system)
    assert!(look(&app, true, &pattern(&whole(&real)), &no).is_err());
    assert_eq!(
        look(&app, true, &pattern("real/id"), &no)
            .unwrap()
            .files
            .len(),
        1
    );
    // one's own recipe may
    let own = look(&app, false, &pattern(&whole(&id)), &no).unwrap();
    assert_eq!(own.files.len(), 1);
}

#[cfg(unix)]
#[test]
fn a_link_is_not_sent_but_a_folder_may_be_reached_by_one() {
    let t = tempfile::tempdir().unwrap();
    let b = t.path();
    let real = touch(b, "real/app.jar");
    std::os::unix::fs::symlink(&real, b.join("now.jar")).unwrap();
    std::os::unix::fs::symlink(b.join("real"), b.join("build")).unwrap();
    let no = AtomicBool::new(false);
    let pattern = |s: &str| values().pattern(&Template(vec![text(s)])).unwrap();
    let link = look(b, false, &pattern("now.jar"), &no).unwrap();
    assert_eq!((link.files.len(), link.others), (0, 1));
    assert_eq!(
        look(b, false, &pattern("build/*.jar"), &no)
            .unwrap()
            .files
            .len(),
        1
    );
}

fn found(name: &str, len: u64, secs: u64) -> Found {
    Found {
        path: Path::new("base").join(name),
        len,
        modified: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs)),
    }
}

#[test]
fn exactly_one_file_is_sent_unless_more_were_asked_for() {
    let of = |n: usize, others: usize| Look {
        files: (0..n).map(|i| found(&format!("a{i}.jar"), 1, 1)).collect(),
        others,
        outside: 0,
    };
    assert_eq!(of(1, 5).chosen(false).unwrap().len(), 1);
    assert_eq!(of(3, 0).chosen(true).unwrap().len(), 3);
    for many in [false, true] {
        let none = of(0, 0).chosen(many).unwrap_err();
        assert!(!none.contains('2'), "{none}");
        // (else one would look for a typing mistake)
        assert!(of(0, 2).chosen(many).unwrap_err().contains('2'));
    }
    let why = of(2, 0).chosen(false).unwrap_err();
    assert!(
        why.contains("a0.jar") && why.contains("a1.jar") && why.contains("many"),
        "{why}"
    );
    let why = of(50, 0).chosen(false).unwrap_err();
    assert!(why.contains("50") && why.chars().count() < 200, "{why}");
}

#[test]
fn a_file_that_changed_since_it_was_shown_is_not_sent() {
    let a = found("a.jar", 5, 9);
    let one = std::slice::from_ref(&a);
    assert_eq!(same(one, one), Ok(()));
    for other in [
        found("b.jar", 5, 9),
        found("a.jar", 6, 9),
        found("a.jar", 5, 10),
    ] {
        assert!(same(one, &[other]).unwrap_err().contains("a.jar"));
    }
    let two = [a.clone(), found("b.jar", 1, 1)];
    assert!(same(&two[..1], &two).unwrap_err().contains("b.jar"));
    assert!(same(&two, &two[..1]).unwrap_err().contains("b.jar"));
}

#[test]
fn the_variables_of_a_command() {
    let env = |v: &Values| {
        v.env()
            .into_iter()
            .map(|(k, v)| format!("{k}={}", v.to_string_lossy()))
            .collect::<Vec<_>>()
    };
    let date = "HDIR_DATE=20270101-093000";
    assert_eq!(
        env(&values()),
        ["HDIR_FILE=app 1.jar", date, "HDIR_VERSION=1.2"]
    );
    let none = Values {
        file: None,
        ..values()
    };
    assert_eq!(env(&none), [date, "HDIR_VERSION=1.2"]);
}

/// The script as a server gets it, run by this computer's `sh`.
#[cfg(unix)]
mod script {
    use super::*;
    use std::io::{Read, Write};
    use std::process::{Child, Command, Stdio};

    const MARK: &str = "@@end-7f3a";

    fn start(dir: &Path, command: &str, v: &Values) -> Child {
        let script = remote_script(command, &v.env(), &Secrets::default(), MARK);
        // what sshd gives the login shell
        let sent = crate::platform::os_from_bytes(crate::remote::login_safe(&script));
        Command::new("/bin/sh")
            .arg("-c")
            .arg(sent)
            .current_dir(dir)
            .env("HOME", dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }

    /// What it wrote (both outputs) and the code in the last line.
    fn run(dir: &Path, command: &str, v: &Values) -> (String, i32) {
        let mut c = start(dir, command, v);
        let _stdin = c.stdin.take();
        let mut out = Vec::new();
        c.stdout.take().unwrap().read_to_end(&mut out).unwrap();
        c.wait().unwrap();
        split(out)
    }

    fn split(mut out: Vec<u8>) -> (String, i32) {
        assert_eq!(out.pop(), Some(b'\n'));
        let at = out.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
        let code = end_of(&out[at..], MARK);
        let code = code.unwrap_or_else(|| panic!("{}", String::from_utf8_lossy(&out)));
        // the line that is put before the mark, for an output without an end
        let said = out[..at].strip_suffix(b"\n").unwrap();
        let whole = said.is_empty() || said.ends_with(b"\n");
        let said = if whole { said } else { &out[..at] };
        (String::from_utf8_lossy(said).into_owned(), code)
    }

    #[test]
    fn a_value_reaches_the_command_as_it_is_and_is_never_run() {
        let t = tempfile::tempdir().unwrap();
        for nasty in NASTY {
            let v = Values {
                file: Some(nasty.into()),
                ..saying(nasty)
            };
            let show = "printf '<%s>' \"$HDIR_VERSION\" \"$HDIR_FILE\"; echo";
            let (out, code) = run(t.path(), show, &v);
            assert_eq!((out, code), (format!("<{nasty}><{nasty}>\n"), 0));
            // without the quotes it is words, still no command
            run(t.path(), "echo $HDIR_VERSION", &v);
            assert_eq!(fs::read_dir(t.path()).unwrap().count(), 0, "{nasty}");
        }
    }

    #[test]
    fn the_command_is_the_text_of_the_recipe_and_its_code_comes_back() {
        let t = tempfile::tempdir().unwrap();
        for (command, out, code) in [
            ("echo a; echo b >&2; exit 3", "a\nb\n", 3),
            ("false", "", 1),
            (
                "echo 'it'\\''s' \"$(echo in)\" | tr a-z A-Z",
                "IT'S IN\n",
                0,
            ),
            ("cat; echo end", "end\n", 0),
            ("echo one\n# a note\necho two\n", "one\ntwo\n", 0),
            ("no-such-program-here 2>/dev/null", "", 127),
            // what comes after a failure is not done
            ("false\necho on", "", 1),
            ("echo a; (exit 4); echo b", "a\n", 4),
            (
                "false || echo no; if false; then :; fi; echo end",
                "no\nend\n",
                0,
            ),
            // no end of line: the last line is still the mark's alone
            ("printf x", "x\n", 0),
        ] {
            assert_eq!(
                run(t.path(), command, &values()),
                (out.into(), code),
                "{command}"
            );
        }
        let (out, _) = run(t.path(), "pwd -P", &values());
        assert_eq!(Path::new(out.trim()), t.path().canonicalize().unwrap());
    }

    #[test]
    fn it_ends_with_all_it_started_when_the_connection_does() {
        let t = tempfile::tempdir().unwrap();
        // the child of a child writes on as long as it lives
        let command =
            "(i=0; while [ $i -lt 1200 ]; do i=$((i+1)); echo x >> beat; sleep 0.05; done) & wait";
        let mut c = start(t.path(), command, &values());
        let beat = t.path().join("beat");
        let size = || fs::metadata(&beat).map_or(0, |m| m.len());
        let until = std::time::Instant::now() + Duration::from_secs(20);
        while size() < 4 {
            assert!(std::time::Instant::now() < until, "did not start");
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(c.stdin.take());
        c.wait().unwrap();
        // (it may be in the middle of a turn)
        std::thread::sleep(Duration::from_millis(200));
        let then = size();
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(size(), then, "it still runs");
    }

    /// The shell of the command is gone at the first signal, and what does not
    /// listen to it is still there.
    #[test]
    fn a_child_that_ignores_the_first_signal_is_ended_too() {
        let t = tempfile::tempdir().unwrap();
        let deaf = "trap '' TERM; i=0; while [ $i -lt 600 ]; do i=$((i+1)); echo x >> beat; sleep 0.05; done";
        let mut c = start(t.path(), &format!("({deaf}) & wait"), &values());
        let beat = t.path().join("beat");
        let size = || fs::metadata(&beat).map_or(0, |m| m.len());
        let until = std::time::Instant::now() + Duration::from_secs(20);
        while size() < 4 {
            assert!(std::time::Instant::now() < until, "did not start");
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(c.stdin.take());
        c.wait().unwrap();
        let until = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            let then = size();
            std::thread::sleep(Duration::from_millis(500));
            if size() == then {
                break;
            }
            assert!(std::time::Instant::now() < until, "it still runs");
        }
    }

    /// A server started by the step: it stays, and the step is over.
    #[test]
    fn what_it_leaves_running_on_purpose_stays_and_does_not_hold_the_step() {
        let t = tempfile::tempdir().unwrap();
        let command = "(i=0; while [ ! -e stop ] && [ $i -lt 1200 ]; do i=$((i+1)); echo x >> beat; sleep 0.05; done) & echo started";
        let mut c = start(t.path(), command, &values());
        let mut stdin = c.stdin.take().unwrap();
        let mut out = Vec::new();
        let mut from = c.stdout.take().unwrap();
        let mut buf = [0u8; 256];
        while !String::from_utf8_lossy(&out).contains(MARK) || out.last() != Some(&b'\n') {
            let n = from.read(&mut buf).unwrap();
            assert!(n > 0, "{}", String::from_utf8_lossy(&out));
            out.extend_from_slice(&buf[..n]);
        }
        assert_eq!(split(out), ("started\n".into(), 0));
        let _ = stdin.write(b"");
        drop(stdin);
        c.wait().unwrap();
        let beat = t.path().join("beat");
        let size = || fs::metadata(&beat).map_or(0, |m| m.len());
        let then = size();
        let until = std::time::Instant::now() + Duration::from_secs(20);
        while size() <= then + 2 {
            assert!(std::time::Instant::now() < until, "it was ended");
            std::thread::sleep(Duration::from_millis(10));
        }
        fs::write(t.path().join("stop"), "").unwrap();
    }
}

#[test]
fn only_the_whole_last_line_is_the_end() {
    let m = "@@end-1";
    assert_eq!(end_of(b"@@end-1 0", m), Some(0));
    assert_eq!(end_of(b"@@end-1 143\r", m), Some(143));
    for no in [
        "@@end-1",
        "@@end-1 ",
        "@@end-1 x",
        " @@end-1 0",
        "@@end-2 0",
        "@@end-1 0 0",
    ] {
        assert_eq!(end_of(no.as_bytes(), m), None, "{no}");
    }
}

/// The real `sh` with programs of the test's own in place of curl and wget.
#[cfg(unix)]
#[test]
fn an_address_is_asked_with_what_the_server_has() {
    use std::os::unix::fs::PermissionsExt;
    let t = tempfile::tempdir().unwrap();
    let run = |path: &Path, url: &str| {
        let o = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(url_command(url, Duration::from_secs(7)))
            .env("PATH", path)
            .output()
            .unwrap();
        (
            o.status.code(),
            String::from_utf8_lossy(&o.stdout).into_owned(),
        )
    };
    let tool = |dir: &str, name: &str| {
        let d = t.path().join(dir);
        fs::create_dir_all(&d).unwrap();
        let p = d.join(name);
        fs::write(&p, "#!/bin/sh\necho \"${0##*/}\"\nprintf '<%s>' \"$@\"\n").unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        d
    };
    let url = "http://127.0.0.1:1/a?b='c'&d=$(x)";
    let (code, said) = run(&tool("c", "curl"), url);
    assert_eq!(code, Some(0));
    assert!(
        said.starts_with("curl\n") && said.ends_with(&format!("<{url}>")),
        "{said}"
    );
    assert!(said.contains("<7>"), "{said}");
    let (_, said) = run(&tool("w", "wget"), url);
    assert!(
        said.starts_with("wget\n") && said.ends_with(&format!("<{url}>")),
        "{said}"
    );
    tool("both", "wget");
    assert!(run(&tool("both", "curl"), url).1.starts_with("curl\n"));
    let empty = t.path().join("none");
    fs::create_dir(&empty).unwrap();
    assert_eq!(run(&empty, url).0, Some(crate::services::MISSING_CODE));
}
