use super::*;
use crate::config::{self, load_settings};
use crate::setting_text::changed;

fn dir_with(text: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(config::config_file(dir.path()), text).unwrap();
    dir
}

/// Values the window can write for `row`.
fn values(row: &Row) -> Vec<Value> {
    match row.kind {
        Kind::Choice(choices) => choices.iter().map(|c| c.value.toml()).collect(),
        Kind::Theme => crate::theme::builtin_names()
            .iter()
            .map(|n| text(n))
            .collect(),
        Kind::Number { min, max } => vec![Value::Integer(min), Value::Integer(max)],
        Kind::Color => ["red", "#AA0000", "7"].map(text).to_vec(),
        Kind::Shown => Vec::new(),
    }
}

#[test]
fn every_value_of_the_window_is_read_as_it_is_written() {
    for row in rows() {
        for value in values(row) {
            let file = changed("", row.key, Some(&value)).unwrap();
            let dir = dir_with(&file);
            let settings = load_settings(Some(dir.path()));
            assert_eq!(settings.warnings, Vec::<String>::new(), "{file}");
            assert_eq!(row.now(&settings), value, "{file}");
            let report = Report::of(&file, Vec::new()).unwrap();
            let state = report.state(row.key).unwrap();
            assert_eq!(state.value.as_ref(), Some(&value), "{file}");
            assert!(matches!(state.from, Origin::File(_)), "{file}");
        }
    }
}

/// A key the reader does not know would be let through without a word.
#[test]
fn a_wrong_value_of_every_setting_is_known_and_changes_nothing() {
    let defaults = load_settings(None);
    let date = Value::Datetime("2026-12-29".parse().unwrap());
    for row in rows() {
        let odd = match row.kind {
            // (a date is a table without a key it knows)
            Kind::Shown => Value::Float(1.5),
            _ => date.clone(),
        };
        let file = changed("", row.key, Some(&odd)).unwrap();
        let report = Report::of(&file, Vec::new()).unwrap();
        let state = report.state(row.key).unwrap();
        let Origin::Wrong(line, why) = &state.from else {
            panic!("{file}: {state:?}");
        };
        assert!(!why.is_empty());
        assert_eq!(*line, if row.key.table.is_some() { 2 } else { 1 });
        let counts = match row.key.name {
            // (the safe side of a doubtful value, not the default)
            "offline_mode" => Bool(true),
            _ => row.now(&defaults),
        };
        let counts = (row.kind != Kind::Shown).then_some(counts);
        assert_eq!(state.value, counts, "{file}");
    }
}

#[test]
fn a_number_past_the_range_is_refused_by_the_window_and_the_reader() {
    for row in rows() {
        let Kind::Number { min, max } = row.kind else {
            continue;
        };
        for n in [min, max] {
            assert_eq!(row.typed(&format!(" {n} ")), Ok(Value::Integer(n)));
        }
        for n in [min - 1, max + 1] {
            assert!(row.typed(&n.to_string()).is_err(), "{} {n}", row.key);
            // (a longer time than a year may be written by hand)
            if row.key.name != "interval_hours" || n < min {
                assert!(row.reading(&Value::Integer(n), &[]).is_err(), "{n}");
            }
        }
        for odd in ["", "x", "1.5", "0x10", "99999999999999999999"] {
            assert!(row.typed(odd).is_err(), "{odd}");
        }
    }
}

#[test]
fn a_colour_is_what_the_reader_takes_for_one() {
    let row = row(Key::of("ui", "host_bg")).unwrap();
    for good in ["red", "#AA0000", "#a00", "17"] {
        assert_eq!(row.typed(good), Ok(text(good)));
        assert_eq!(row.reading(&text(good), &[]), Ok(text(good)));
    }
    for bad in ["", "빨강", "#12", "256", "red\""] {
        assert!(row.typed(bad).is_err(), "{bad}");
    }
}

/// Names the fields of a struct, and does not compile when one is missing.
macro_rules! fields {
    ($of:ident : $($field:ident)*) => {{
        let $of { $($field: _),* } = $of::default();
        [$(stringify!($field)),*].to_vec()
    }};
}

/// Whoever adds a setting has to add it to the window.
#[test]
fn no_setting_is_missing_from_the_window() {
    use crate::config::{Config, DirJumpConfig, ThemeConfig, UiConfig};
    use crate::docker::DockerConfig;
    use crate::plugin::prefs::PluginsConfig;
    use crate::rsync::RsyncConfig;
    use crate::services::ServicesConfig;
    use crate::space::SpaceConfig;
    use crate::sysmon::MonitorConfig;
    use crate::update::UpdateConfig;
    let tables = [
        ("theme", fields!(ThemeConfig: classic dev remote)),
        (
            "dir_jump",
            fields!(DirJumpConfig: zoxide update_zoxide history),
        ),
        (
            "rsync",
            fields!(RsyncConfig: enabled compress partial respect_gitignore exclude),
        ),
        (
            "ui",
            fields!(UiConfig: keyboard_enhancement third_column third_column_min_width
                git_status show_host show_load host_fg host_bg host_remote single_panel_width
                idle_rest_minutes),
        ),
        ("monitor", fields!(MonitorConfig: command remote_command)),
        ("docker", fields!(DockerConfig: command)),
        ("services", fields!(ServicesConfig: scope)),
        ("update", fields!(UpdateConfig: check interval_hours notify)),
        ("plugins", fields!(PluginsConfig: check_updates registries)),
        (
            "space_notice",
            fields!(SpaceConfig: downloads downloads_gb trash trash_gb disk disk_free_percent),
        ),
    ];
    let mut want: Vec<String> = fields!(Config: theme keys assoc preview programs servers
        lang icons color clipboard ide terminal confirm_quit job_window server_config
        panel_follows_shell panel_shell panel_shell_lines auto_refresh
        auto_refresh_network auto_refresh_network_seconds mouse splash
        hangul_notice log_colors mask_env image_preview restore failure_log journal journal_keep_days
        offline_mode columns wiki wiki_dir dir_jump rsync ui monitor docker services
        update plugins space_notice)
    .into_iter()
    .filter(|name| tables.iter().all(|(table, _)| table != name))
    .map(str::to_string)
    .collect();
    for (table, names) in &tables {
        want.extend(names.iter().map(|name| format!("{table}.{name}")));
    }
    want.push("keys.preset".into());
    let mut have: Vec<String> = rows().map(|r| r.key.to_string()).collect();
    want.sort();
    have.sort();
    assert_eq!(have, want);
}

#[test]
fn a_value_written_another_way_is_shown_as_what_it_means() {
    let file = "lang = \" KO \"\nclipboard = \"\"\ncolor = 256\n[ui]\nshow_load = \"cat\"\n\
                [services]\nscope = \"User\"\n";
    let report = Report::of(file, Vec::new()).unwrap();
    for (key, value) in [
        (Key::top("lang"), "ko"),
        (Key::top("clipboard"), "auto"),
        (Key::top("color"), "256"),
        (Key::of("ui", "show_load"), "spinner"),
        (Key::of("services", "scope"), "user"),
    ] {
        let state = report.state(key).unwrap();
        assert_eq!(state.value, Some(text(value)), "{key}");
        assert!(matches!(state.from, Origin::File(_)), "{key}");
    }
    let tc = Report::of("color = \" TRUECOLOR \"\n", Vec::new()).unwrap();
    let state = tc.state(Key::top("color")).unwrap();
    assert_eq!(state.value, Some(text("truecolor")));
    assert!(matches!(state.from, Origin::File(_)));

    let empty_color = Report::of("color = \"\"\n", Vec::new()).unwrap();
    let state = empty_color.state(Key::top("color")).unwrap();
    assert_eq!(state.value, Some(text("auto")));
    assert!(matches!(state.from, Origin::File(_)));

    let bad_color = Report::of("color = \"16\"\n", Vec::new()).unwrap();
    let state = bad_color.state(Key::top("color")).unwrap();
    assert_eq!(state.value, Some(text("auto")));
    assert!(matches!(state.from, Origin::Wrong(1, _)));
}

#[test]
fn a_theme_is_one_there_is() {
    let file = "[theme]\nclassic = \"내 것\"\ndev = \"gone\"\n";
    let report = Report::of(file, vec!["내 것".into(), "dark".into()]).unwrap();
    assert_eq!(report.themes.iter().filter(|n| *n == "dark").count(), 1);
    let of = |name| report.state(Key::of("theme", name)).unwrap();
    assert_eq!(of("classic").from, Origin::File(2));
    assert!(matches!(&of("dev").from, Origin::Wrong(3, why) if why.contains("gone")));
    assert_eq!(of("dev").value, Some(text("mdir")));
}

/// One setting of a wrong type keeps hdir from taking the whole file; the
/// window still tells it from the others.
#[test]
fn a_file_that_is_not_taken_whole_shows_which_line_is_wrong() {
    let file = "splash = false\nauto_refresh = \"x\"\n";
    let dir = dir_with(file);
    assert!(!load_settings(Some(dir.path())).warnings.is_empty());
    let report = Report::of(file, Vec::new()).unwrap();
    let of = |name| report.state(Key::top(name)).unwrap().clone();
    assert_eq!(of("splash").from, Origin::File(1));
    assert!(matches!(of("auto_refresh").from, Origin::Wrong(2, _)));
    let mended = changed(file, Key::top("auto_refresh"), Some(&Bool(true))).unwrap();
    let dir = dir_with(&mended);
    let settings = load_settings(Some(dir.path()));
    assert!(settings.warnings.is_empty() && !settings.splash);
}

#[test]
fn commands_and_tables_are_only_said_to_be_set() {
    let file = "ide = \"code --token s3cret\"\n\
                [[servers]]\nname = \"a\"\nhost = \"a\"\n";
    let report = Report::of(file, Vec::new()).unwrap();
    let ide = report.state(Key::top("ide")).unwrap();
    assert_eq!((&ide.value, &ide.from), (&None, &Origin::File(1)));
    crate::i18n::set_lang(Lang::Ko);
    assert_eq!(amount(ide.raw.as_ref()), "정해 둠");
    let servers = report.state(Key::top("servers")).unwrap();
    assert_eq!(amount(servers.raw.as_ref()), "1개");
    assert_eq!(amount(None), "없음");
}
