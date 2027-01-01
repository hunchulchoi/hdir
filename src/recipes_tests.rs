use super::*;

fn folder() -> PathBuf {
    std::env::temp_dir().join("cfg")
}

fn home() -> PathBuf {
    std::env::temp_dir().join("me")
}

fn entries(text: &str) -> Vec<Entry> {
    parse(text, &folder(), Some(&home())).unwrap()
}

/// The recipe with `steps`, which are the lines of the file from line 7 on.
fn with(steps: &str) -> Entry {
    let head =
        "[[recipes]]\nname = \"app\"\nserver = \"web-1\"\nask = { version = \"버전\" }\n\n\n";
    let mut all = entries(&format!("{head}{steps}"));
    assert_eq!(all.len(), 1);
    all.remove(0)
}

fn good(steps: &str) -> Vec<Step> {
    match with(steps).recipe {
        Ok(r) => r.steps,
        Err(p) => panic!("{p:?} in {steps}"),
    }
}

fn bad(steps: &str) -> Problem {
    match with(steps).recipe {
        Ok(r) => panic!("{:?} of {steps}", r.steps),
        Err(p) => p,
    }
}

fn step(s: &str) -> String {
    format!("[[recipes.steps]]\n{s}\n")
}

const COPY: &str = "copy = \"app-*.jar\"\nto = \"/opt/app\"";

fn text(s: &str) -> Template {
    Template(vec![Part::Text(s.into())])
}

const SECS: fn(u64) -> Duration = Duration::from_secs;

#[test]
fn a_command_names_the_secrets_it_reads() {
    let run = |more: &str| {
        step(&format!(
            "run = \"x\"\nwhere = \"remote\"\ntimeout = \"5s\"\n{more}"
        ))
    };
    let names = |more: &str| match &good(&run(more))[0] {
        Step::Run { secret, .. } => secret.join(" "),
        other => panic!("{other:?}"),
    };
    assert_eq!(names(""), "");
    assert_eq!(names("secret = [\"TOKEN\", \"B_2\"]"), "TOKEN B_2");
    for (wrong, says) in [
        ("secret = \"TOKEN\"", "[\"DEPLOY_TOKEN\"]"),
        ("secret = [1]", "[\"DEPLOY_TOKEN\"]"),
        ("secret = []", "[\"DEPLOY_TOKEN\"]"),
        ("secret = [\"token\"]", "token"),
        ("secret = [\"PATH\"]", "PATH"),
        ("secret = [\"A\", \"A\"]", "A"),
    ] {
        let p = bad(&run(wrong));
        assert!(p.why.contains(says) && p.line == 11, "{wrong}: {p:?}");
    }
    // a check is done again and again, and shown as it is
    let check = "check = { command = \"x\" }\ntimeout = \"5s\"\nsecret = [\"TOKEN\"]";
    assert!(bad(&step(check)).why.contains("secret"));
    // nor is there a way to write it into the command
    assert!(
        !with(&run("").replace("\"x\"", "\"{TOKEN}\""))
            .recipe
            .is_err()
    );
}

/// Written with Notepad: a `\r` at the end of a line would be a part of the
/// command, and of the last name in it.
#[test]
fn the_line_ends_of_windows_are_no_part_of_a_command() {
    let text = "[[recipes]]\nname = \"a\"\nserver = \"s\"\n[[recipes.steps]]\nrun = \"\"\"\none\ntwo\"\"\"\nwhere = \"remote\"\ntimeout = \"5s\"\n[[recipes.steps]]\nrun = '''\nthree\nfour\n'''\nwhere = \"local\"\ntimeout = \"5s\"\n";
    let commands = |text: &str| -> Vec<String> {
        let r = entries(text).remove(0).recipe.unwrap();
        let command = |s: &Step| match s {
            Step::Run { command, .. } => command.clone(),
            other => panic!("{other:?}"),
        };
        r.steps.iter().map(command).collect()
    };
    assert_eq!(commands(text), ["one\ntwo", "three\nfour\n"]);
    assert_eq!(commands(&text.replace('\n', "\r\n")), commands(text));
    // and the line of a mistake is the same
    let line = |text: &str| entries(text).remove(0).recipe.unwrap_err().line;
    let wrong = text.replace("local", "there");
    assert_eq!(line(&wrong.replace('\n', "\r\n")), line(&wrong));
}

/// The example of docs/recipes.md is one that works.
#[test]
fn the_example_of_the_document_is_read() {
    // (git may write it with the line ends of Windows)
    let doc = include_str!("../docs/recipes.md").replace("\r\n", "\n");
    let (_, rest) = doc.split_once("```toml\n").unwrap();
    let (example, _) = rest.split_once("```").unwrap();
    let mut all = entries(example);
    assert_eq!(all.len(), 1);
    let e = all.remove(0);
    assert_eq!((e.name.as_str(), e.line), ("app 배포", 1));
    let r = e.recipe.unwrap();
    assert_eq!(r.server, "web-1");
    assert_eq!(r.base, home().join("work/app"));
    assert_eq!(r.confirm, Confirm::Always);
    let ask = Ask {
        name: "version".into(),
        label: "버전".into(),
    };
    assert_eq!(r.ask, [ask]);
    assert_eq!(
        r.steps,
        [
            Step::Run {
                command: "./gradlew bootJar".into(),
                place: Place::Local,
                timeout: SECS(300),
                secret: vec![],
            },
            Step::Copy {
                from: text("build/libs/app-*.jar"),
                to: text("/opt/app/releases"),
                many: false,
            },
            Step::Run {
                command: "ln -sfn \"/opt/app/releases/$HDIR_FILE\" /opt/app/app.jar".into(),
                place: Place::Remote,
                timeout: SECS(30),
                secret: vec![],
            },
            Step::Service {
                unit: text("app.service"),
                op: Op::Restart,
                scope: Scope::System,
            },
            Step::Check {
                check: Check::Url(text("http://127.0.0.1:8080/health")),
                timeout: SECS(60),
                every: SECS(3),
            },
            Step::Log(Log::Unit {
                unit: text("app.service"),
                scope: Scope::System,
            }),
        ]
    );
}

#[test]
fn a_recipe_without_a_base_starts_from_the_folder_of_the_file() {
    let head = "[[recipes]]\nname = \"a\"\nserver = \"s\"\nconfirm = \"prod\"\n";
    let r = |extra: &str| {
        let mut all = entries(&format!("{head}{extra}{}", step(COPY)));
        all.remove(0).recipe
    };
    let plain = r("").unwrap();
    assert_eq!((plain.base, plain.confirm), (folder(), Confirm::Prod));
    assert!(plain.ask.is_empty());
    assert_eq!(r("base = \"~\"\n").unwrap().base, home());
    let abs = std::env::temp_dir().join("x");
    let abs_toml = format!("base = '{}'\n", abs.display());
    assert_eq!(r(&abs_toml).unwrap().base, abs);
    // never where a panel happens to be
    for no in ["work", "./work", "", "../x", "~other/x"] {
        let p = r(&format!("base = \"{no}\"\n")).unwrap_err();
        assert_eq!(p.line, 5, "{no}: {p:?}");
        assert!(p.why.contains("base"), "{p:?}");
    }
    assert!(
        parse(
            &format!("{head}base = \"~/x\"\n{}", step(COPY)),
            &folder(),
            None
        )
        .unwrap()[0]
            .recipe
            .is_err()
    );
}

#[test]
fn what_is_not_known_is_said_with_its_line_and_never_run() {
    let copy = step(COPY);
    for (steps, line, says) in [
        (step("copy = \"a\"\nto = \"/x\"\nforce = true"), 10, "force"),
        (step("wait = \"5s\""), 7, "wait"),
        (step("timeout = \"5s\""), 7, "run"),
        (step("run = \"a\"\ncopy = \"b\"\nto = \"/x\""), 7, "run"),
        (step("run = \"a\"\nwhere = \"remote\""), 7, "timeout"),
        (step("run = \"a\"\ntimeout = \"5s\""), 7, "where"),
        (
            step("run = \"a\"\nwhere = \"here\"\ntimeout = \"5s\""),
            9,
            "here",
        ),
        (
            step("run = \"  \"\nwhere = \"local\"\ntimeout = \"5s\""),
            8,
            "run",
        ),
        (
            step("run = 5\nwhere = \"local\"\ntimeout = \"5s\""),
            8,
            "run",
        ),
        (
            step("run = \"a\\u0000b\"\nwhere = \"local\"\ntimeout = \"5s\""),
            8,
            "run",
        ),
        (step("copy = \"a\""), 7, "to"),
        (step("copy = \"a\"\nto = \"rel\""), 9, "to"),
        (step("copy = \"a\"\nto = \"~/x\""), 9, "to"),
        (step("copy = \"\"\nto = \"/x\""), 8, "copy"),
        (step("sync = \"\"\nto = \"/x\""), 8, "sync"),
        (step("sync = \"/etc\"\nto = \"/x\""), 8, "sync"),
        (step("sync = \"../a\"\nto = \"/x\""), 8, "sync"),
        (step("sync = \"a/*\"\nto = \"/x\""), 8, "sync"),
        (step("sync = \"a?\"\nto = \"/x\""), 8, "sync"),
        (step("sync = \".\"\nto = \"/x\""), 8, "sync"),
        (step("sync = \"a\""), 7, "to"),
        (step("sync = \"a\"\nto = \"x\""), 9, "to"),
        (step("sync = \"a\"\nto = \"/x/../y\""), 9, "to"),
        (
            step("sync = \"a\"\nto = \"/x/y\"\ndelete = \"yes\""),
            10,
            "delete",
        ),
        (
            step("sync = \"a\"\nto = \"/x\"\ndelete = true"),
            10,
            "delete",
        ),
        (
            step("sync = \"a\"\nto = \"/\"\ndelete = true"),
            10,
            "delete",
        ),
        (step("sync = \"a\"\nto = \"/x/y\"\nmany = true"), 10, "many"),
        (step("copy = \"/etc/passwd\"\nto = \"/x\""), 8, "copy"),
        (step("copy = \"../a\"\nto = \"/x\""), 8, "copy"),
        (step("copy = \"a/../../b\"\nto = \"/x\""), 8, "copy"),
        (
            step("copy = \"a\"\nto = \"/x\"\nmany = \"yes\""),
            10,
            "many",
        ),
        (step("service = \"a.service\""), 7, "action"),
        (
            step("service = \"a.service\"\naction = \"reload\""),
            9,
            "reload",
        ),
        (step("service = \"-a\"\naction = \"stop\""), 8, "-a"),
        (
            step("service = \"a\"\naction = \"stop\"\nscope = \"all\""),
            10,
            "all",
        ),
        (step("check = { port = 80 }"), 7, "timeout"),
        (step("check = { }\ntimeout = \"5s\""), 8, "url"),
        (
            step("check = { port = 80, url = \"http://a\" }\ntimeout = \"5s\""),
            8,
            "url",
        ),
        (step("check = { port = 0 }\ntimeout = \"5s\""), 8, "port"),
        (
            step("check = { port = 70000 }\ntimeout = \"5s\""),
            8,
            "port",
        ),
        (
            step("check = { host = \"a\" }\ntimeout = \"5s\""),
            8,
            "host",
        ),
        (
            step("check = { url = \"ftp://a\" }\ntimeout = \"5s\""),
            8,
            "http",
        ),
        (
            step("check = { url = \"-o/x\" }\ntimeout = \"5s\""),
            8,
            "http",
        ),
        (step("check = \"http://a\"\ntimeout = \"5s\""), 8, "check"),
        (step("docker = \"web\""), 7, "action"),
        // nothing of a recipe takes a container away
        (step("docker = \"web\"\naction = \"rm\""), 9, "rm"),
        (step("docker = \"web\"\naction = \"remove\""), 9, "remove"),
        (step("docker = \"-f\"\naction = \"stop\""), 8, "-f"),
        (step("docker = \"a b\"\naction = \"stop\""), 8, "a b"),
        (step("docker = \"a/b\"\naction = \"stop\""), 8, "a/b"),
        (
            step("docker = \"web\"\naction = \"stop\"\nscope = \"user\""),
            10,
            "scope",
        ),
        (step("confirm = \" \""), 8, "confirm"),
        (step("confirm = true"), 8, "confirm"),
        (step("confirm = \"a\\nb\""), 8, "confirm"),
        (step("confirm = \"{file}?\""), 8, "{file}"),
        (step("confirm = \"a\"\ntimeout = \"5s\""), 9, "timeout"),
        (
            step(&format!("confirm = \"{}\"", "가".repeat(301))),
            8,
            "300",
        ),
        (step("log = { }"), 8, "unit"),
        (step("log = { unit = \"a\", path = \"/x\" }"), 8, "unit"),
        (step("log = { path = \"x.log\" }"), 8, "path"),
        (step("log = { path = \"/x\" }") + &copy, 7, "log"),
    ] {
        let p = bad(&steps);
        assert_eq!(p.line, line, "{steps}: {p:?}");
        assert!(p.why.contains(says), "{steps}: {p:?} without {says}");
    }
    for (top, line, says) in [
        (
            "name = \"a\"\nserver = \"s\"\nparallel = 2\n",
            4,
            "parallel",
        ),
        ("name = \"a\"\n", 1, "server"),
        ("name = \"a\"\nserver = \"\"\n", 3, "server"),
        ("name = \"a\"\nserver = \"-oProxyCommand=x\"\n", 3, "server"),
        ("server = \"s\"\n", 1, "name"),
        ("name = \" \"\nserver = \"s\"\n", 2, "name"),
        (
            "name = \"a\"\nserver = \"s\"\nconfirm = \"maybe\"\n",
            4,
            "maybe",
        ),
        ("name = \"a\"\nserver = \"s\"\nask = \"버전\"\n", 4, "ask"),
        (
            "name = \"a\"\nserver = \"s\"\nask = { Ver = \"x\" }\n",
            4,
            "Ver",
        ),
        (
            "name = \"a\"\nserver = \"s\"\nask = { file = \"x\" }\n",
            4,
            "file",
        ),
        ("name = \"a\"\nserver = \"s\"\nask = { v = 1 }\n", 4, "v"),
    ] {
        let mut all = entries(&format!("[[recipes]]\n{top}{copy}"));
        let p = all.remove(0).recipe.unwrap_err();
        assert_eq!(p.line, line, "{top}: {p:?}");
        assert!(p.why.contains(says), "{top}: {p:?} without {says}");
    }
    let none = entries("[[recipes]]\nname = \"a\"\nserver = \"s\"\n");
    assert!(none[0].recipe.as_ref().unwrap_err().why.contains("steps"));
}

/// It would say that nobody is asked, which is not so where it matters.
#[test]
fn confirm_never_is_refused_and_names_what_to_write() {
    let all = entries(&format!(
        "[[recipes]]\nname = \"a\"\nserver = \"s\"\nconfirm = \"never\"\n{}",
        step(COPY)
    ));
    let p = all[0].recipe.clone().unwrap_err();
    assert_eq!(p.line, 4);
    assert!(
        p.why.contains("\"prod\"") && p.why.contains("prod = true"),
        "{p:?}"
    );
}

#[test]
fn one_bad_recipe_leaves_the_others() {
    let r = |name: &str, extra: &str| {
        format!(
            "[[recipes]]\nname = \"{name}\"\nserver = \"s\"\n{extra}{}",
            step(COPY)
        )
    };
    let all = entries(&(r("a", "") + &r("b", "x = 1\n") + &r("c", "")));
    let ok: Vec<_> = all
        .iter()
        .map(|e| (e.name.as_str(), e.recipe.is_ok()))
        .collect();
    assert_eq!(ok, [("a", true), ("b", false), ("c", true)]);
    assert_eq!(all[2].line, 14);
    // which of two of one name is meant nobody can say
    let all = entries(&(r("a", "") + &r("b", "") + &r("a", "")));
    let ok: Vec<_> = all.iter().map(|e| e.recipe.is_ok()).collect();
    assert_eq!(ok, [false, true, false]);
    assert!(all[0].recipe.as_ref().unwrap_err().why.contains('a'));
}

#[test]
fn a_file_that_is_no_toml_or_has_other_things_says_so_once() {
    let whole = |t: &str| parse(t, &folder(), None).unwrap_err();
    assert_eq!(whole("[[recipes]]\nname = \n").line, 2);
    let p = whole("[[recipe]]\nname = \"a\"\n");
    assert!(p.line == 1 && p.why.contains("recipe"), "{p:?}");
    assert!(whole("recipes = 1\n").why.contains("recipes"));
    assert_eq!(entries(""), []);
    assert_eq!(entries("# later\n"), []);
}

#[test]
fn times_are_a_number_and_a_unit() {
    let of = |t: &str| {
        let s = step(&format!(
            "run = \"a\"\nwhere = \"local\"\ntimeout = \"{t}\""
        ));
        with(&s).recipe.map(|r| match r.steps[0] {
            Step::Run { timeout, .. } => timeout.as_secs(),
            _ => unreachable!(),
        })
    };
    for (t, secs) in [("1s", 1), ("90s", 90), ("5m", 300), ("24h", 86_400)] {
        assert_eq!(of(t).unwrap(), secs, "{t}");
        assert_eq!(time_text(SECS(secs)), t);
    }
    for no in [
        "",
        "5",
        "0s",
        "-1s",
        "1.5m",
        "5 m",
        "25h",
        "99999999999999999999s",
        "5d",
        "m",
    ] {
        let p = of(no).unwrap_err();
        assert!(p.line == 10 && p.why.contains("timeout"), "{no}: {p:?}");
    }
    // the pause is no longer than the whole
    let s = "check = { port = 80 }\ntimeout = \"5s\"\nevery = \"6s\"";
    assert!(bad(&step(s)).why.contains("every"));
    let Step::Check { every, .. } = good(&step("check = { port = 80 }\ntimeout = \"5s\""))[0]
    else {
        unreachable!()
    };
    assert_eq!(every, SECS(2));
    // a short check still has a pause that fits
    let Step::Check { every, .. } = good(&step("check = { port = 80 }\ntimeout = \"1s\""))[0]
    else {
        unreachable!()
    };
    assert_eq!(every, SECS(1));
}

#[test]
fn names_in_braces_stand_for_values_where_no_shell_reads() {
    let steps = good(
        &(step("copy = \"app-{version}.jar\"\nto = \"/opt/{date}\"")
            + &step("check = { url = \"http://a/{file}?v={version}\" }\ntimeout = \"5s\"")),
    );
    let ask = || Part::Var(Var::Ask("version".into()));
    let t = |s: &str| Part::Text(s.into());
    let copy = Step::Copy {
        from: Template(vec![t("app-"), ask(), t(".jar")]),
        to: Template(vec![t("/opt/"), Part::Var(Var::Date)]),
        many: false,
    };
    assert_eq!(steps[0], copy);
    let Step::Check {
        check: Check::Url(url),
        ..
    } = &steps[1]
    else {
        unreachable!()
    };
    let want = vec![t("http://a/"), Part::Var(Var::File), t("?v="), ask()];
    assert_eq!(url.0, want);
    // braces that hold no name are letters
    let steps = good(&step("copy = \"a{}b{1}{X y}\"\nto = \"/x\""));
    assert!(matches!(&steps[0], Step::Copy { from, .. } if *from == text("a{}b{1}{X y}")));
    // one that nothing sets, and the file before there is one
    for (steps, line, says) in [
        (step("copy = \"{other}\"\nto = \"/x\""), 8, "other"),
        (step("copy = \"{file}\"\nto = \"/x\""), 8, "file"),
        (step("log = { path = \"/x/{file}\" }"), 8, "file"),
        (
            step(&format!("{COPY}\nmany = true")) + &step("log = { path = \"/x/{file}\" }"),
            12,
            "file",
        ),
    ] {
        let p = bad(&steps);
        assert!(p.line == line && p.why.contains(says), "{steps}: {p:?}");
    }
}

#[test]
fn a_command_has_its_values_from_the_environment_only() {
    let run = |c: &str| {
        step(&format!(
            "run = '''{c}'''\nwhere = \"remote\"\ntimeout = \"5s\""
        ))
    };
    let after_copy = |c: &str| step(COPY) + &run(c);
    // written into it, a value would be read by the shell: said with the way
    for (c, way) in [
        ("tar xf {file}", "$HDIR_FILE"),
        ("echo {date}", "$HDIR_DATE"),
        ("echo x{version}y", "$HDIR_VERSION"),
        ("echo \"{version}\"", "$HDIR_VERSION"),
    ] {
        let p = bad(&after_copy(c));
        assert!(p.line == 11 && p.why.contains(way), "{c}: {p:?}");
        let s = step(&format!("check = {{ command = '{c}' }}\ntimeout = \"5s\""));
        assert!(bad(&(step(COPY) + &s)).why.contains(way), "{c}");
    }
    // the shell's own braces, and what is no name of the recipe
    for c in [
        "echo ${file} ${version:-1}",
        "awk '{print $1}' x",
        "echo a{b,c} {other}",
        "echo \"$HDIR_FILE ${HDIR_VERSION} $HDIR_DATE\" $MY_HDIR_X",
    ] {
        good(&after_copy(c));
    }
    // a variable that will not be there would be empty without a word
    for (c, says) in [
        ("echo $HDIR_OTHER", "HDIR_OTHER"),
        ("rm -rf \"/opt/${HDIR_VERSIO}\"", "HDIR_VERSIO"),
    ] {
        let p = bad(&after_copy(c));
        assert!(p.line == 11 && p.why.contains(says), "{c}: {p:?}");
    }
    assert!(bad(&run("echo $HDIR_FILE")).why.contains("HDIR_FILE"));
    let many = step(&format!("{COPY}\nmany = true")) + &run("echo $HDIR_FILE");
    assert!(bad(&many).why.contains("HDIR_FILE"));
}

#[test]
fn a_service_may_be_written_without_its_ending() {
    assert_eq!(unit_name("nginx"), "nginx.service");
    assert_eq!(unit_name("nginx.service"), "nginx.service");
    assert_eq!(unit_name("app@1.2"), "app@1.2.service");
    good(&step("service = \"nginx\"\naction = \"restart\""));
    // another kind of unit is not what `action` was made for
    for no in ["a.timer", "a.socket", "a b", "a;b", "$(x)"] {
        let p = bad(&step(&format!("service = \"{no}\"\naction = \"stop\"")));
        assert_eq!(p.line, 8, "{no}: {p:?}");
    }
}

#[test]
fn an_address_with_a_password_is_refused_without_repeating_it() {
    let s = step("check = { url = \"http://bob:geheim@a/x\" }\ntimeout = \"5s\"");
    let p = bad(&s);
    assert!(p.line == 8 && !p.why.contains("geheim"), "{p:?}");
    // an @ in the path is no user
    good(&step(
        "check = { url = \"http://a/x@y:z\" }\ntimeout = \"5s\"",
    ));
}

/// PowerShell does not tell `$hdir_versoin` from `$HDIR_VERSOIN`, `sh` does:
/// it is nothing in both.
#[test]
fn a_variable_in_small_letters_is_one_that_nothing_sets() {
    let ask = "[[recipes]]\nname = \"a\"\nserver = \"s\"\nask = { version = \"v\" }\n";
    let with = |place: &str, cmd: &str| {
        let step = format!("run = '{cmd}'\nwhere = \"{place}\"\ntimeout = \"5s\"");
        format!("{ask}[[recipes.steps]]\n{step}\n")
    };
    for place in ["local", "remote"] {
        for no in [
            "rm -r /opt/$hdir_versoin",
            "rm -r /opt/$Hdir_Version",
            "rm -r /opt/${hdir_version}",
            "rm -r C:\\opt\\$env:hdir_versoin",
            "rm -r C:\\opt\\${env:hdir_date}",
        ] {
            let all = parse(&with(place, no), Path::new("/"), None).unwrap();
            let why = all[0].recipe.as_ref().unwrap_err();
            assert!(why.why.to_lowercase().contains("hdir_"), "{no}: {why:?}");
        }
        for good in [
            "cp target/hdir_plugins.zip $HDIR_VERSION",
            "echo ${HDIR_VERSION} $env:HDIR_DATE",
            // the command's own
            "hdir_tmp=$(mktemp -d); ls $hdir_tmp",
            "echo $my_hdir_x",
        ] {
            let all = parse(&with(place, good), Path::new("/"), None).unwrap();
            assert!(all[0].recipe.is_ok(), "{good}: {:?}", all[0].recipe);
        }
    }
}

#[test]
fn a_container_and_a_question_are_steps_of_their_own() {
    use crate::docker::Op as Docker;
    for (word, op) in [
        ("start", Docker::Start),
        ("stop", Docker::Stop),
        ("restart", Docker::Restart),
    ] {
        let got = good(&step(&format!("docker = \"web_1\"\naction = \"{word}\"")));
        let name = text("web_1");
        assert_eq!(got, [Step::Docker { name, op }]);
    }
    // with a value in it, it is looked at when that is known
    let got = good(&step("docker = \"web-{version}\"\naction = \"stop\""));
    assert!(matches!(&got[..], [Step::Docker { name, .. }] if name.0.len() == 2));
    let got = good(&(step("confirm = \"{version}으로 바꿀까요?\"") + &step(COPY)));
    let Step::Confirm(said) = &got[0] else {
        panic!("{got:?}")
    };
    let version = Part::Var(Var::Ask("version".into()));
    assert_eq!(said.0, [version, Part::Text("으로 바꿀까요?".into())]);
    good(&step(&format!("confirm = \"{}\"", "가".repeat(300))));
}

#[test]
fn a_container_has_the_name_that_docker_would_give() {
    for name in ["web", "app_1.2-x", "0a", "A"] {
        assert!(is_container(name), "{name}");
    }
    for no in [
        "", "-a", ".a", "_a", "a/b", "a b", "a;b", "$(x)", "웹", "a\n",
    ] {
        assert!(!is_container(no), "{no}");
    }
}

/// It may have come with a repository: it says nothing about where on this
/// computer, nor that nobody is to be asked.
#[test]
fn the_file_of_a_folder_is_about_that_folder_and_always_asks() {
    let head = "[[recipes]]\nname = \"a\"\nserver = \"s\"\n";
    let read = |extra: &str| {
        let text = format!("{head}{extra}{}", step(COPY));
        parse_folder(&text, &folder()).unwrap().remove(0).recipe
    };
    let plain = read("confirm = \"prod\"\n").unwrap();
    assert_eq!((plain.base, plain.confirm), (folder(), Confirm::Always));
    for base in ["~/x", "/etc", "."] {
        let p = read(&format!("base = \"{base}\"\n")).unwrap_err();
        assert_eq!(p.line, 4);
        assert!(p.why.contains("base"), "{p:?}");
    }
    // the rest is as elsewhere
    assert!(read("x = 1\n").is_err());
    assert_eq!(read("ask = { v = \"V\" }\n").unwrap().ask.len(), 1);
}

#[test]
fn a_folder_to_sync_is_read() {
    let read = |more: &str| {
        let text = step(&format!("sync = \"dist/{{v}}\"\nto = \"/srv/{{v}}\"{more}"));
        let head = "[[recipes]]\nname = \"a\"\nserver = \"s\"\nask = { v = \"V\" }\n";
        let text = format!("{head}{text}");
        let mut all = parse(&text, Path::new("/"), None).unwrap();
        all.remove(0).recipe.unwrap().steps.remove(0)
    };
    for (more, want) in [
        ("", false),
        ("\ndelete = false", false),
        ("\ndelete = true", true),
    ] {
        let Step::Sync { from, to, delete } = read(more) else {
            panic!("no sync")
        };
        assert_eq!((from.0.len(), to.0.len(), delete), (2, 2, want));
    }
}
