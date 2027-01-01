use super::*;
use crate::recipe_run::{Server, preview};
use crate::recipe_secret::Secrets;
use crate::recipe_sync::{self as sync, Counts, Sync};
use std::path::Path;
use std::sync::atomic::AtomicBool;

fn recipe(base: &Path, steps: &str) -> Recipe {
    let steps: String = (steps.split("--\n"))
        .map(|s| format!("[[recipes.steps]]\n{s}\n"))
        .collect();
    let text = format!(
        "[[recipes]]\nname = \"a\"\nserver = \"web\"\nask = {{ version = \"버전\" }}\n{steps}"
    );
    let mut all = crate::recipes::parse(&text, base, None).unwrap();
    all.remove(0).recipe.unwrap()
}

fn values() -> Values {
    Values {
        file: None,
        date: "20270101-093000".into(),
        ask: vec![("version".into(), "1.2".into())],
        secrets: Default::default(),
    }
}

fn plan(r: &Recipe, linux: bool) -> Vec<Planned> {
    let server = Server {
        linux,
        sh: true,
        prod: false,
    };
    preview(r, &values(), server, None, &AtomicBool::new(false))
}

const ALL: &str = r#"copy = "app-*.jar"
to = "/opt/{version}"
--
run = """
ln -sfn "/opt/$HDIR_VERSION/$HDIR_FILE" /opt/app.jar
echo done"""
where = "remote"
timeout = "90s"
--
service = "app"
action = "restart"
--
check = { url = "http://127.0.0.1:8080/{version}" }
timeout = "60s"
every = "3s"
--
check = { port = 8080 }
timeout = "1h"
--
log = { path = "/var/log/{version}.log" }
"#;

fn texts(rows: &[Row]) -> String {
    rows.iter().map(|(_, t)| format!("{t}\n")).collect()
}

fn target(prod: bool) -> Target {
    Target {
        address: "deploy@web.example.com:22".into(),
        prod,
    }
}

#[test]
fn each_step_is_a_line_with_the_values_in_it() {
    let t = tempfile::tempdir().unwrap();
    std::fs::write(t.path().join("app-7.jar"), [0; 2048]).unwrap();
    let r = recipe(t.path(), ALL);
    let p = plan(&r, true);
    let lines: Vec<String> = (r.steps.iter().zip(&p))
        .map(|(s, p)| step_line(s, Some(p)))
        .collect();
    for (line, has) in lines.iter().zip([
        ["app-7.jar", "/opt/1.2"],
        ["ln -sfn", "…"],
        ["app.service", "restart"],
        ["http://127.0.0.1:8080/1.2", ""],
        ["8080", ""],
        ["/var/log/1.2.log", ""],
    ]) {
        assert!(has.iter().all(|h| line.contains(h)), "{line}: {has:?}");
        assert!(!line.contains('\n'), "{line}");
    }
    // without the values: as it is written
    assert!(step_line(&r.steps[0], None).contains("app-*.jar"));
    assert!(step_line(&r.steps[0], None).contains("/opt/{version}"));
}

#[test]
fn the_preview_names_the_secrets_and_says_what_is_wrong_with_them() {
    let t = tempfile::tempdir().unwrap();
    let run = |place: &str, names: &str| {
        let run = format!("run = \"x\"\nwhere = \"{place}\"\ntimeout = \"5s\"\nsecret = [{names}]");
        let r = recipe(t.path(), &run);
        let mut v = values();
        v.secrets = Secrets::read(&r.steps, |name| match name {
            "TOKEN" => Some("q7-secret".into()),
            "PIN" => Some("q7".into()),
            _ => None,
        });
        let server = Server {
            linux: true,
            sh: true,
            prod: false,
        };
        let p = preview(&r, &v, server, None, &AtomicBool::new(false));
        let rows = preview_rows(&r, None, &v, &p);
        assert!(!texts(&rows).contains("q7"), "{rows:?}");
        (rows, p[0].stop.clone())
    };
    for place in ["local", "remote"] {
        let (rows, stop) = run(place, "\"TOKEN\", \"PIN\"");
        assert_eq!(stop, None);
        let row = |name: &str| rows.iter().find(|(_, t)| t.contains(name)).unwrap();
        assert_eq!(row("TOKEN").0, Tone::Dim);
        // it can stand in the output as it is
        let short = row("PIN");
        assert!(
            short.0 == Tone::Red && short.1 != row("TOKEN").1,
            "{short:?}"
        );
        let (rows, stop) = run(place, "\"TOKEN\", \"NONE\"");
        assert!(stop.unwrap().contains("NONE"));
        assert!(
            rows.iter()
                .any(|(tone, t)| *tone == Tone::Red && t.contains("NONE"))
        );
    }
}

/// Some files are there all the same: else nobody would miss the others.
#[test]
fn what_was_left_out_of_a_copy_is_said() {
    let t = tempfile::tempdir().unwrap();
    std::fs::write(t.path().join("app-7.jar"), [0; 2048]).unwrap();
    let r = recipe(t.path(), ALL);
    let mut p = plan(&r, true);
    let says = |p: &[Planned]| texts(&preview_rows(&r, None, &values(), p));
    let left_out = crate::i18n::t("폴더 밖으로 나가는", "lead out of the folder");
    assert!(!says(&p).contains(left_out));
    p[0].found.as_mut().unwrap().outside = 3;
    let s = says(&p);
    let row = s.lines().find(|l| l.contains(left_out)).expect(&s);
    assert!(row.contains('3') && s.contains("app-7.jar"), "{s}");
}

#[test]
fn the_preview_says_where_what_and_with_which_values() {
    let t = tempfile::tempdir().unwrap();
    std::fs::write(t.path().join("app-7.jar"), [0; 2048]).unwrap();
    let r = recipe(t.path(), ALL);
    let rows = preview_rows(&r, Some(&target(false)), &values(), &plan(&r, true));
    let all = texts(&rows);
    for has in [
        "web",
        "deploy@web.example.com:22",
        // the file that goes, with what tells it from another one
        "app-7.jar",
        "2.0K",
        // commands as they are written, every line
        "ln -sfn \"/opt/$HDIR_VERSION/$HDIR_FILE\" /opt/app.jar",
        "echo done",
        "90s",
        // the values apart from them
        "HDIR_VERSION",
        "1.2",
        "20270101-093000",
    ] {
        assert!(all.contains(has), "{has}\n{all}");
    }
    assert!(rows.iter().all(|(tone, _)| *tone != Tone::Red), "{all}");
    let prod = preview_rows(&r, Some(&target(true)), &values(), &plan(&r, true));
    assert_eq!(prod.iter().filter(|(t, _)| *t == Tone::Red).count(), 1);
}

#[test]
fn what_stands_in_the_way_is_red_and_what_comes_later_is_said() {
    let t = tempfile::tempdir().unwrap();
    let r = recipe(t.path(), ALL);
    let red = |rows: Vec<Row>| -> Vec<String> {
        let red = rows.into_iter().filter(|(t, _)| *t == Tone::Red);
        red.map(|(_, t)| t).collect()
    };
    let rows = preview_rows(&r, Some(&target(false)), &values(), &plan(&r, false));
    // no file, no systemd
    assert_eq!(red(rows).len(), 2);
    // a command here may make the file
    let build = "run = \"make\"\nwhere = \"local\"\ntimeout = \"5s\"\n--\n";
    let r = recipe(t.path(), &format!("{build}{ALL}"));
    let rows = preview_rows(&r, Some(&target(false)), &values(), &plan(&r, true));
    let all = texts(&rows);
    assert!(red(rows).is_empty(), "{all}");
    let later = crate::i18n::t("실행할 때 찾음", "looked for when it runs");
    assert!(all.contains(later), "{all}");
    // not connected
    let rows = preview_rows(&r, None, &values(), &plan(&r, true));
    assert!(texts(&rows).contains(crate::i18n::t("연결", "connect")));
}

#[test]
fn nothing_that_moves_the_cursor_reaches_the_screen() {
    let t = tempfile::tempdir().unwrap();
    let r = recipe(
        t.path(),
        "run = \"printf '\\u001b[2J' \\u202e\"\nwhere = \"local\"\ntimeout = \"5s\"\n",
    );
    let mut v = values();
    v.ask[0].1 = "a\u{1b}[31mb\nc".into();
    let rows = preview_rows(&r, Some(&target(false)), &v, &plan(&r, true));
    for text in rows
        .iter()
        .map(|r| &r.1)
        .chain([&step_line(&r.steps[0], None)])
    {
        let bad = |c: char| c.is_control() || c == '\u{202e}';
        assert!(!text.contains(bad), "{text:?}");
    }
}

#[test]
fn the_starter_is_an_example_that_does_nothing() {
    let text = starter();
    let home = Path::new(if cfg!(windows) {
        "C:\\Users\\a"
    } else {
        "/home/a"
    });
    let of = |text: &str| crate::recipes::parse(text, Path::new("/x"), Some(home));
    assert_eq!(of(&text), Ok(Vec::new()), "all of it is a comment");
    assert!(!text.is_empty() && text.ends_with('\n'));
    // and what is in the comment is right
    let example: String = (text.lines())
        .filter_map(|l| l.strip_prefix("#  "))
        .map(|l| format!("{l}\n"))
        .collect();
    let all = of(&example).unwrap();
    assert!(
        all.len() == 1 && all[0].recipe.is_ok(),
        "{all:?}\n{example}"
    );
}

#[test]
fn a_container_and_a_question_are_read_before_they_come() {
    let t = tempfile::tempdir().unwrap();
    let steps = "docker = \"web-{version}\"\naction = \"restart\"\n--\nconfirm = \"{version}으로 바꿀까요?\"\n";
    let r = recipe(t.path(), steps);
    let p = plan(&r, false);
    let line = |i: usize| step_line(&r.steps[i], Some(&p[i]));
    assert!(line(0).ends_with(" web-1.2 restart"), "{}", line(0));
    assert!(line(1).ends_with(": 1.2으로 바꿀까요?"), "{}", line(1));
    let all = texts(&preview_rows(&r, Some(&target(false)), &values(), &p));
    assert!(all.contains(&line(0)) && all.contains(&line(1)), "{all}");
    assert!(step_line(&r.steps[0], None).contains("web-{version}"));
    assert_eq!(
        r.steps.iter().map(step_key).collect::<Vec<_>>(),
        ["docker", "confirm"]
    );
    assert!(r.steps.iter().all(|s| !step_word(s).is_empty()));
}

#[test]
fn a_sync_says_what_it_would_do_and_what_it_deletes_is_red() {
    let t = tempfile::tempdir().unwrap();
    let rows = |more: &str, counted: Option<Result<Counts, sync::No>>| {
        let steps = format!(
            "run = \"make\"\nwhere = \"local\"\ntimeout = \"5s\"\n--\nsync = \"dist\"\nto = \"/srv/{{version}}/www\"{more}\n"
        );
        let r = recipe(t.path(), &steps);
        let server = Server {
            linux: true,
            sh: true,
            prod: false,
        };
        let count = |_: &Sync, _: &AtomicBool| counted.clone().unwrap();
        let count: Option<&crate::recipe_run::Count> = match counted {
            Some(_) => Some(&count),
            None => None,
        };
        let p = preview(&r, &values(), server, count, &AtomicBool::new(false));
        preview_rows(&r, Some(&target(false)), &values(), &p)
    };
    let red = |rows: &[Row]| -> Vec<String> {
        let red = rows.iter().filter(|(tone, _)| *tone == Tone::Red);
        red.map(|(_, t)| t.trim().to_string()).collect()
    };
    let names = |n: usize| {
        (0..n)
            .map(|i| format!("old-{i}\u{1b}").into_bytes())
            .collect()
    };
    let some = Counts {
        new: 3,
        changed: 1,
        bytes: 2048,
        some: vec![b"new.js".to_vec()],
        gone: names(25),
        replaced: Vec::new(),
    };
    let it = rows("\ndelete = true", Some(Ok(some.clone())));
    let text = texts(&it);
    for want in [
        "2. 맞추기 dist → /srv/1.2/www",
        "새로 3개 · 바뀜 1개 · 2.0K",
        "new.js",
        "미리보기에 없던 것을 지우게 되면 먼저 물음",
    ] {
        assert!(text.contains(want), "{want}\n{text}");
    }
    let red = red(&it);
    assert_eq!(red[0], "서버에서 지움: 25개");
    assert!(red[1].starts_with("old-0") && !red[1].contains('\u{1b}'));
    assert_eq!((red.len(), &*red[21]), (22, "외 5개"), "{red:?}");
    let only = Counts {
        gone: names(1),
        ..Counts::default()
    };
    let text = texts(&rows("\ndelete = true", Some(Ok(only))));
    assert!(
        text.contains("지움: 1개") && !text.contains("0개"),
        "{text}"
    );
    // what gives way is red too, also without `delete`
    let instead = Counts {
        new: 1,
        replaced: vec![b"uploads".to_vec()],
        ..Counts::default()
    };
    let it = rows("", Some(Ok(instead)));
    let text = texts(&it);
    let title = "같은 이름의 다른 것(링크, 파일)이 있어 지우고 바꿈: 1개";
    assert!(text.contains(title) && text.contains("uploads"), "{text}");
    assert_eq!(it.iter().filter(|(tone, _)| *tone == Tone::Red).count(), 2);
    // without `delete`
    let kept = Counts {
        gone: Vec::new(),
        ..some
    };
    let text = texts(&rows("", Some(Ok(kept))));
    assert!(text.contains("서버에만 있는 것은 그대로 둠"), "{text}");
    assert!(!text.contains("지움") && !text.contains("지우게"), "{text}");
    let text = texts(&rows("\ndelete = true", Some(Ok(Counts::default()))));
    assert!(
        text.contains("바뀔 것이 없음") && !text.contains("지움:"),
        "{text}"
    );
    let text = texts(&rows("", Some(Err(sync::No::Here("no dist".into())))));
    assert!(text.contains("실행할 때 셈 (no dist)"), "{text}");
    let text = texts(&rows("", None));
    assert!(text.contains("서버에 연결한 뒤에 셈"), "{text}");
}
