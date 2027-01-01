use super::*;
use std::time::Duration;

fn step(place: Place, names: &[&str]) -> Step {
    Step::Run {
        command: "x".into(),
        place,
        timeout: Duration::from_secs(5),
        secret: names.iter().map(|n| n.to_string()).collect(),
    }
}

fn env(name: &str) -> Option<OsString> {
    Some(match name {
        "TOKEN" => "s3cr3t-value".into(),
        "LONGER" => "s3cr3t-value-2".into(),
        "PIN" => "123".into(),
        "KEY" => "-----BEGIN\nabcdef\nxyz\n".into(),
        "EMPTY" => "".into(),
        #[cfg(unix)]
        "BYTES" => std::os::unix::ffi::OsStringExt::from_vec(b"ab\xffcd".to_vec()),
        _ => return None,
    })
}

fn of(names: &[&str]) -> Secrets {
    Secrets::read(&[step(Place::Remote, names)], env)
}

#[test]
fn a_value_is_never_in_what_is_printed_for_a_programmer() {
    let all = of(&["TOKEN", "NONE"]);
    let said = format!("{all:?} {all:#?}");
    assert!(said.contains("TOKEN") && said.contains("NONE"), "{said}");
    assert!(!said.contains("s3cr3t"), "{said}");
}

#[test]
fn each_step_gets_its_own_and_no_other() {
    let steps = [
        step(Place::Local, &["TOKEN"]),
        step(Place::Remote, &["PIN", "TOKEN"]),
        step(Place::Remote, &[]),
    ];
    let all = Secrets::read(&steps, env);
    assert_eq!(all.names().collect::<Vec<_>>(), ["TOKEN", "PIN"]);
    let vars = |s: &Step| -> Vec<String> {
        let of = all.of(s);
        let one = |(n, v): (&str, &OsStr)| format!("{n}={}", v.to_str().unwrap());
        of.vars().map(one).collect()
    };
    assert_eq!(vars(&steps[0]), ["TOKEN=s3cr3t-value"]);
    assert_eq!(vars(&steps[1]), ["TOKEN=s3cr3t-value", "PIN=123"]);
    assert!(vars(&steps[2]).is_empty());
    // one line each, in the order of the names
    let own = all.of(&steps[1]);
    assert_eq!(own.names().collect::<Vec<_>>(), ["TOKEN", "PIN"]);
    assert_eq!(own.lines(), b"s3cr3t-value\n123\n");
}

#[test]
fn a_step_without_its_values_is_not_started() {
    let why = |place: Place, names: &[&str]| {
        let step = step(place, names);
        Secrets::read(std::slice::from_ref(&step), env).problem(&step)
    };
    for place in [Place::Local, Place::Remote] {
        assert_eq!(why(place, &["TOKEN", "PIN"]), None);
        assert_eq!(why(place, &[]), None);
        for none in ["NONE", "EMPTY"] {
            let said = why(place, &["TOKEN", none]).unwrap();
            assert!(said.contains(none) && !said.contains("TOKEN"), "{said}");
        }
        #[cfg(unix)]
        assert!(why(place, &["BYTES"]).unwrap().contains("UTF-8"));
    }
    // of several lines: only the first would arrive there
    assert_eq!(why(Place::Local, &["KEY"]), None);
    let said = why(Place::Remote, &["KEY"]).unwrap();
    assert!(said.contains("KEY") && !said.contains("BEGIN"), "{said}");
}

#[test]
fn a_value_is_blotted_out_of_what_a_command_wrote() {
    let all = of(&["TOKEN", "LONGER", "PIN", "KEY", "NONE"]);
    let blot = |s: &str| all.blot(s);
    assert_eq!(blot("a s3cr3t-value, s3cr3t-value"), "a ***, ***");
    // the longer one first: nothing of it stays behind
    assert_eq!(blot("x=s3cr3t-value-2;"), "x=***;");
    // every line of it, but for what is too short to tell
    assert_eq!(blot("-----BEGIN"), "***");
    assert_eq!(blot("abcdef xyz 123"), "*** xyz 123");
    assert_eq!(blot("nothing of it"), "nothing of it");
    assert_eq!(Secrets::default().blot("a"), "a");
    assert!(all.is_short("PIN") && all.is_short("KEY"));
    assert!(!all.is_short("TOKEN") && !all.is_short("NONE"));
    // letters are counted, not bytes
    let korean = Secrets::read(&[step(Place::Local, &["K"])], |_| Some("비밀번호".into()));
    assert!(!korean.is_short("K"));
    assert_eq!(korean.blot("내비밀번호는"), "내***는");
    let short = Secrets::read(&[step(Place::Local, &["K"])], |_| Some("비밀".into()));
    assert!(short.is_short("K") && short.blot("비밀") == "비밀");
}

#[test]
fn names_that_mean_something_to_a_shell_or_the_system_are_none() {
    for good in [
        "TOKEN",
        "_X",
        "DEPLOY_TOKEN_2",
        "AWS_SECRET_ACCESS_KEY",
        "GH_TOKEN",
        "PSQL_PASSWORD",
        "HOST_KEY",
    ] {
        assert!(may_be_named(good), "{good}");
    }
    for bad in [
        "",
        "token",
        "Token",
        "2X",
        "A-B",
        "A B",
        "A=B",
        "Á",
        "X;ls",
        "$X",
        "HDIR_DATE",
        "HDIR_",
        "LD_PRELOAD",
        "DYLD_INSERT_LIBRARIES",
        "BASH_ENV",
        "BASH_FUNC_X",
        "GROUPS",
        "FUNCNAME",
        "DIRSTACK",
        "PIPESTATUS",
        "HISTCMD",
        "SRANDOM",
        "EPOCHSECONDS",
        "EPOCHREALTIME",
        "POSIXLY_CORRECT",
        "PGRP",
        "USER_ID",
        "KSH_VERSION",
        "KSHUID",
        "ERRNO",
        "HISTSIZE",
        "SAVEHIST",
        "COLUMNS",
        "LINES",
        "MAILCHECK",
        "USERNAME",
        "LANG",
        "LC_ALL",
        "HOST",
        "PID",
        "ERROR",
        "TRUE",
        "FALSE",
        "NULL",
        "SHELLID",
        "PSHOME",
        "PSCULTURE",
        "PSUICULTURE",
        "PSVERSIONTABLE",
        "PSEDITION",
        "EXECUTIONCONTEXT",
        "CONSOLEFILENAME",
        "ISWINDOWS",
        "ISLINUX",
        "ISMACOS",
        "ISCORECLR",
        "PSSTYLE",
        "OUTPUTENCODING",
        "ERRORACTIONPREFERENCE",
        "VERBOSEPREFERENCE",
        "MAXIMUMVARIABLECOUNT",
        "MAXIMUMFUNCTIONCOUNT",
        "MAXIMUMERRORCOUNT",
        "MAXIMUMDRIVECOUNT",
        "MAXIMUMALIASCOUNT",
        "PSNATIVECOMMANDUSEERRORACTIONPREFERENCE",
        "PSNATIVECOMMANDARGUMENTPASSING",
        "ERRORVIEW",
        "INFORMATIONPREFERENCE",
        "WARNINGPREFERENCE",
        "PROGRESSPREFERENCE",
        "PATH",
        "HOME",
        "SHELL",
        "IFS",
        "ENV",
        "SHELLOPTS",
        "BASHOPTS",
        "PS4",
        "UID",
        "EUID",
        "PPID",
        "PWD",
        "OLDPWD",
        "OPTIND",
        "OPTARG",
        "RANDOM",
        "SECONDS",
        "LINENO",
        "CDPATH",
        "GLOBIGNORE",
        "TMOUT",
        "PROMPT_COMMAND",
        "USER",
        "LOGNAME",
        "TERM",
        "_",
    ] {
        assert!(!may_be_named(bad), "{bad}");
    }
}

/// `set TOKEN=abcd1234 && hdir` of Windows leaves a blank at the end, and a
/// shell takes those at both ends away where a command does not quote.
#[test]
fn a_value_is_found_without_the_blanks_around_it() {
    let s = Secrets::read(&[step(Place::Local, &["A", "B"])], |name| match name {
        "A" => Some("  abcd1234 ".into()),
        _ => Some(" ab ".into()),
    });
    assert_eq!(s.blot("x abcd1234"), "x ***");
    assert_eq!(s.blot("[  abcd1234 ]"), "[***]");
    assert!(s.is_short("B") && !s.is_short("A"));
    // (blanks alone are in every line)
    let s = Secrets::read(&[step(Place::Local, &["A"])], |_| Some("      ".into()));
    assert!(s.is_short("A"));
    assert_eq!(s.blot("a      b"), "a      b");
}

#[test]
fn the_end_of_a_text_that_was_cut_off_may_be_the_start_of_a_value() {
    let steps = [step(Place::Remote, &["A", "B"])];
    let both = |a: &'static str, b: &'static str, text: &str| {
        let value = |n: &str| if n == "A" { a } else { b };
        Secrets::read(&steps, |n| Some(value(n).into())).blot_cut(text)
    };
    let cut = |text: &str| both("q7-secret", "q7-secret-two", text);
    assert_eq!(cut("x q7-sec"), "x ***");
    assert_eq!(cut("x q7-"), "x q7-", "too little to tell");
    assert_eq!(cut("x q7-secret-tw"), "x ***");
    assert_eq!(cut("q7-secret q7-se"), "*** ***");
    assert_eq!(cut("q7-sec x"), "q7-sec x", "not at the end");
    // a whole value at the end, the end of which is how another begins
    assert_eq!(both("q7-secret", "cret-other", "x q7-secret"), "x ***");
    assert_eq!(
        both("비밀번호는 이것", "x\ny-and-more", "한 비밀번호"),
        "한 ***"
    );
    assert_eq!(both("aaaa-first", "b\nsecond-line", "x second-l"), "x ***");
}
