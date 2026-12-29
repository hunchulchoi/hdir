//! What the person keeps for hdir on a server (HDIR-500): the favorites, the
//! recent folders and the theme in the config folder of the login there, for
//! the panel that shows that server. It is only read, once after connecting.
//!
//! Building the command ([`read_cmd`]) and reading what it prints
//! ([`parse`]) are pure; [`read`] runs it and blocks: a worker only.
//!
//! The files are another computer's: names are made harmless before they are
//! shown, a file that is too long or cannot be read is left out with a line
//! that says so, and nothing in them runs or changes anything here.

use crate::config::Mode;
use crate::session::RemoteSession;
use crate::theme::Theme;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

/// The longest file that is read.
const FILE_CAP: usize = 256 * 1024;
/// So many theme files are looked at.
const THEME_FILES: usize = 40;
/// All that is taken from a server.
const OUTPUT_CAP: usize = 4 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(20);

const MAX_FAVORITES: usize = 200;
const MAX_RECENT: usize = 50;

/// The name of a file in `themes`, and its text or why there is none.
type ThemeFile = (String, Result<String, String>);

/// A folder of the server in one of the lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub label: Option<String>,
    /// As the server's file has it, `~` written out.
    pub path: String,
    /// The other folder of a pair.
    pub beside: Option<String>,
}

impl Place {
    /// It is a folder of the server the panel shows, in one panel.
    pub fn opens(&self) -> bool {
        self.beside.is_none() && self.path.starts_with('/')
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ServerHome {
    pub favorites: Vec<Place>,
    /// The latest first.
    pub recent: Vec<Place>,
    classic: Option<Theme>,
    dev: Option<Theme>,
    /// What could not be used, a line for each.
    pub notes: Vec<String>,
}

impl ServerHome {
    /// Nothing could be read, for the reason `why`.
    pub fn unread(why: String) -> ServerHome {
        ServerHome {
            notes: vec![why],
            ..ServerHome::default()
        }
    }

    pub fn theme(&self, mode: Mode) -> Option<&Theme> {
        match mode {
            Mode::Classic => self.classic.as_ref(),
            Mode::Dev => self.dev.as_ref(),
        }
    }

    /// The server has something for its panel.
    pub fn is_empty(&self) -> bool {
        self.favorites.is_empty()
            && self.recent.is_empty()
            && self.classic.is_none()
            && self.dev.is_none()
    }
}

/// Prints the home folder, then name and text of each file, all ended by a
/// NUL; a file that may not be read has a `!` before its name, and no text.
/// The folder is where hdir itself looks on unix. It only reads.
pub fn read_cmd() -> Vec<u8> {
    let cap = FILE_CAP + 1;
    let script = format!(
        "LC_ALL=C; export LC_ALL; d=\"${{XDG_CONFIG_HOME:-$HOME/.config}}/hdir\"; \
         one() {{ [ -f \"$d/$1\" ] || return 0; \
         [ -r \"$d/$1\" ] || {{ printf '!%s\\0\\0' \"$1\"; return 0; }}; \
         printf '%s\\0' \"$1\"; head -c {cap} \"$d/$1\" | tr -d '\\000'; printf '\\0'; }}; \
         {{ printf '%s\\0' \"$HOME\"; \
         if [ -d \"$d\" ]; then [ -x \"$d\" ] || printf '!hdir\\0\\0'; one config.toml; one favorites.toml; one visits.toml; n=0; \
         for f in \"$d\"/themes/*.toml \"$d\"/themes/*.json; do \
         [ $n -lt {THEME_FILES} ] || break; n=$((n+1)); one \"themes/${{f##*/}}\"; done; fi; \
         }} | head -c {OUTPUT_CAP}; exit 0"
    );
    let mut cmd = b"sh -c ".to_vec();
    cmd.extend(crate::remote::sh_quote(script.as_bytes()));
    cmd
}

/// What [`read_cmd`] printed.
pub fn parse(out: &[u8]) -> ServerHome {
    let mut parts: Vec<&[u8]> = out.split(|&b| b == 0).collect();
    // what follows the last NUL is nothing, or a file that was cut
    parts.pop();
    let mut parts = parts.into_iter();
    let mut home = ServerHome::default();
    let Some(at) = parts.next().map(String::from_utf8_lossy) else {
        return home;
    };
    let at = at.trim_end_matches('/').to_string();
    let mut themes: Vec<ThemeFile> = Vec::new();
    let mut config = None;
    while let (Some(name), Some(bytes)) = (parts.next(), parts.next()) {
        let name = String::from_utf8_lossy(name).into_owned();
        let (name, denied) = match name.strip_prefix('!') {
            Some(name) => (name.to_string(), true),
            None => (name, false),
        };
        let text = if denied {
            Err(crate::i18n::t("읽을 권한이 없음", "no permission to read it").to_string())
        } else if bytes.len() > FILE_CAP {
            Err(crate::i18n::t("너무 김", "too long").to_string())
        } else {
            String::from_utf8(bytes.to_vec())
                .map_err(|_| crate::i18n::t("UTF-8이 아님", "not UTF-8").to_string())
        };
        if let Some(file) = name.strip_prefix("themes/") {
            themes.push((file.to_string(), text));
            continue;
        }
        let used = text.and_then(|text| match name.as_str() {
            "favorites.toml" => favorites(&text, &at).map(|list| home.favorites = list),
            "visits.toml" => recent(&text).map(|list| home.recent = list),
            "config.toml" => table(&text).map(|t| config = Some(t)),
            _ => Ok(()),
        });
        if let Err(why) = used {
            home.notes.push(note(&name, &why));
        }
    }
    if let Some(config) = config {
        let (user, _) = crate::theme::themes_of(themes.clone());
        let mut named = |mode: Mode| {
            let name = config.get("theme")?.get(mode.key())?.as_str()?;
            if let Some(theirs) = user.iter().find(|t| t.name == name) {
                return Some(theirs.clone());
            }
            let found = crate::theme::builtin(name);
            // a file of theirs that should have been it is told, also where
            // a built-in one takes its place
            if let Some(why) = theme_file_failed(&themes, name, found.is_none()) {
                home.notes.push(why);
            } else if found.is_none() {
                let why = crate::tr!("테마 {name} 없음", "no theme {name}");
                home.notes.push(note("config.toml", &why));
            }
            found
        };
        let (classic, dev) = (named(Mode::Classic), named(Mode::Dev));
        (home.classic, home.dev) = (classic, dev);
        // both modes may name the same one
        home.notes.dedup();
    }
    home
}

/// Why the theme `name` did not come from its file, or, where `any`, from
/// one that could not be read at all (a file may hold themes of other names).
fn theme_file_failed(files: &[ThemeFile], name: &str, any: bool) -> Option<String> {
    let stem = |file: &str| file.rsplit_once('.').map(|(stem, _)| stem.to_string());
    let own = files.iter().find(|(f, _)| stem(f).as_deref() == Some(name));
    let own = own.and_then(|file| {
        let why = match &file.1 {
            Err(why) => why.clone(),
            Ok(_) => {
                let (_, said) = crate::theme::themes_of(vec![file.clone()]);
                let said = said.into_iter().next()?;
                let line = said.lines().next().unwrap_or_default();
                line.trim_start_matches(&format!("{}: ", file.0)).into()
            }
        };
        Some((&file.0, why))
    });
    let unread =
        || (files.iter().filter(|_| any)).find_map(|(f, text)| Some((f, text.clone().err()?)));
    let (file, why) = own.or_else(unread)?;
    Some(note(&format!("themes/{file}"), &why))
}

fn note(file: &str, why: &str) -> String {
    let (file, why) = (
        crate::search_view::clean(file),
        crate::search_view::clean(why),
    );
    crate::tr!(
        "서버의 {file} 못 씀: {why}",
        "{file} of the server not used: {why}"
    )
}

/// The text as TOML, or the first line of what is wrong with it.
fn table(text: &str) -> Result<toml::Table, String> {
    let bare = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    bare.parse::<toml::Table>()
        .map_err(|e| e.message().lines().next().unwrap_or_default().to_string())
}

/// `~` is the home folder of the server, not of this computer.
fn at_home(path: &str, home: &str) -> String {
    match path.strip_prefix('~') {
        Some("") if home.is_empty() => "/".into(),
        Some("") => home.into(),
        Some(rest) if rest.starts_with('/') => format!("{home}{rest}"),
        _ => path.into(),
    }
}

fn favorites(text: &str, home: &str) -> Result<Vec<Place>, String> {
    use crate::places::HotEntry;
    table(text)?;
    let loaded = crate::places::parse_favorites_at(text, &|p| PathBuf::from(at_home(p, home)));
    if loaded.broken {
        return Err(loaded.warnings.into_iter().next().unwrap_or_default());
    }
    let text = |p: &std::path::Path| p.to_string_lossy().into_owned();
    Ok((loaded.list.entries().iter())
        .filter_map(|e| match e {
            HotEntry::Dir { path, label } => Some(Place {
                label: label.clone(),
                path: text(path),
                beside: None,
            }),
            HotEntry::Pair { left, right, label } => Some(Place {
                label: label.clone(),
                path: text(left),
                beside: Some(text(right)),
            }),
            HotEntry::Separator => None,
        })
        .take(MAX_FAVORITES)
        .collect())
}

/// The folders of `visits.toml`, by the last visit. (Not by the module that
/// counts them: which names are the same is this computer's rule there.)
fn recent(text: &str) -> Result<Vec<Place>, String> {
    let table = table(text)?;
    let rows = table.get("dirs").and_then(toml::Value::as_array);
    let mut found: Vec<(i64, &str)> = (rows.into_iter().flatten())
        .filter_map(|row| {
            let path = row.get("path")?.as_str()?;
            let last = row.get("last").and_then(toml::Value::as_integer);
            path.starts_with('/')
                .then_some((last.unwrap_or_default(), path))
        })
        .collect();
    found.sort_by_key(|(last, _)| std::cmp::Reverse(*last));
    Ok(found
        .into_iter()
        .take(MAX_RECENT)
        .map(|(_, path)| Place {
            label: None,
            path: path.into(),
            beside: None,
        })
        .collect())
}

/// Ask the server. Blocks: a worker only. An error is that it did not
/// answer; the connection is as it was.
pub fn read(session: &Arc<RemoteSession>) -> Result<ServerHome, String> {
    let never = AtomicBool::new(false);
    let start = Instant::now();
    // (the server may send more than it was asked for)
    let out =
        crate::monitor_remote::run_streamed(session, &read_cmd(), &never, TIMEOUT, OUTPUT_CAP)
            .map_err(|why| match start.elapsed() < TIMEOUT {
                true => why,
                false => crate::session::timeout_msg().to_string(),
            })?;
    if out.code != Some(0) {
        return Err(crate::session::first_line(
            &out.stderr,
            crate::i18n::t("명령 실패", "the command failed"),
        ));
    }
    Ok(parse(&out.stdout))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn printed(files: &[(&str, &str)]) -> Vec<u8> {
        let mut out = b"/home/choi\0".to_vec();
        for (name, text) in files {
            out.extend([name.as_bytes(), b"\0", text.as_bytes(), b"\0"].concat());
        }
        out
    }

    fn paths(places: &[Place]) -> Vec<&str> {
        places.iter().map(|p| p.path.as_str()).collect()
    }

    #[test]
    fn favorites_are_folders_of_the_server_and_its_home() {
        let text = "[[entries]]\npath = \"~/일 'x'\"\nlabel = \"일\"\n\
                    [[entries]]\nseparator = true\n\
                    [[entries]]\npath = \"/srv/www\"\n\
                    [[entries]]\npath = \"~\"\n\
                    [[entries]]\npath = \"other@host:/data\"\n\
                    [[entries]]\nleft = \"/a\"\nright = \"~/b\"\n";
        let home = parse(&printed(&[("favorites.toml", text)]));
        assert_eq!(
            paths(&home.favorites),
            [
                "/home/choi/일 'x'",
                "/srv/www",
                "/home/choi",
                "other@host:/data",
                "/a"
            ]
        );
        assert_eq!(home.favorites[0].label.as_deref(), Some("일"));
        // another server and a pair are shown, but this list opens neither
        let opens: Vec<bool> = home.favorites.iter().map(Place::opens).collect();
        assert_eq!(opens, [true, true, true, false, false]);
        assert_eq!(home.favorites[4].beside.as_deref(), Some("/home/choi/b"));
        assert!(home.notes.is_empty(), "{:?}", home.notes);
        // not without end
        let entry = |n| format!("[[entries]]\npath = \"/x{n}\"\n");
        let many: String = (0..300).map(entry).collect();
        let home = parse(&printed(&[("favorites.toml", &many)]));
        assert_eq!(home.favorites.len(), MAX_FAVORITES);
        // the list of an older hdir
        let home = parse(&printed(&[("favorites.toml", "paths = [\"~/a\"]\n")]));
        assert_eq!(paths(&home.favorites), ["/home/choi/a"]);
    }

    #[test]
    fn recent_folders_come_the_latest_first_and_not_all() {
        let mut text = String::new();
        for n in 0..80 {
            text += &format!("[[dirs]]\npath = \"/d{n}\"\ncount = 1.0\nlast = {n}\n");
        }
        text += "[[dirs]]\npath = \"relative\"\nlast = 999\n[[dirs]]\ncount = 3\n";
        // names that differ in case are two on the server
        text += "[[dirs]]\npath = \"/D79\"\nlast = 1000\n";
        let home = parse(&printed(&[("visits.toml", &text)]));
        assert_eq!(home.recent.len(), MAX_RECENT);
        assert_eq!(paths(&home.recent)[..3], ["/D79", "/d79", "/d78"]);
    }

    #[test]
    fn the_theme_is_a_built_in_one_or_a_file_of_the_server() {
        let config = "[theme]\nclassic = \"mine\"\ndev = \"nord\"\n";
        let mine = "name = \"mine\"\nbase = \"mdir\"\n[colors]\nbg = \"#010203\"\n";
        let home = parse(&printed(&[
            ("config.toml", config),
            ("themes/some.toml", mine),
        ]));
        assert_eq!(home.notes, Vec::<String>::new());
        assert_eq!(home.theme(Mode::Classic).unwrap().name, "mine");
        assert_eq!(
            home.theme(Mode::Classic).unwrap().bg,
            ratatui::style::Color::Rgb(1, 2, 3)
        );
        assert_eq!(home.theme(Mode::Dev).unwrap().name, "nord");
        // none is named: the panel keeps the theme it has
        let home = parse(&printed(&[("config.toml", "lang = \"ko\"\n")]));
        assert!(home.theme(Mode::Classic).is_none() && home.is_empty());
        assert!(home.notes.is_empty());
        // a file that is broken or too long is named, not `config.toml`
        let long = "#".repeat(FILE_CAP + 1);
        for (file, text, found) in [
            ("themes/mine.toml", "[colors", None),
            ("themes/nord.toml", "[colors", Some("nord")),
            ("themes/all.json", long.as_str(), None),
        ] {
            let name = found.unwrap_or("mine");
            let config = format!("[theme]\nclassic = \"{name}\"\n");
            let home = parse(&printed(&[("config.toml", &config), (file, text)]));
            assert_eq!(home.theme(Mode::Classic).map(|t| t.name.as_str()), found);
            assert_eq!(home.notes.len(), 1, "{:?}", home.notes);
            assert!(home.notes[0].contains(file), "{:?}", home.notes);
        }
        // one that is not there
        let config = "[theme]\nclassic = \"x\\u001b[2J\"\ndev = \"x\\u001b[2J\"\n";
        let home = parse(&printed(&[("config.toml", config)]));
        assert!(home.theme(Mode::Classic).is_none());
        assert_eq!(home.notes.len(), 1, "{:?}", home.notes);
        assert!(!home.notes[0].contains('\u{1b}'));
    }

    #[test]
    fn a_file_that_cannot_be_used_is_left_out_and_the_others_are_not() {
        let long = "#".repeat(FILE_CAP + 1);
        for bad in ["[[entries", long.as_str()] {
            let home = parse(&printed(&[
                ("favorites.toml", bad),
                ("visits.toml", "[[dirs]]\npath = \"/a\"\nlast = 1\n"),
            ]));
            assert!(home.favorites.is_empty());
            assert_eq!(paths(&home.recent), ["/a"]);
            assert_eq!(home.notes.len(), 1);
            assert!(home.notes[0].contains("favorites.toml"));
        }
        let mut out = printed(&[]);
        out.extend(b"visits.toml\0\xff\xfe\0");
        assert_eq!(parse(&out).notes.len(), 1);
        // cut in the middle, and nothing at all
        let whole = printed(&[("favorites.toml", "paths = [\"/a\"]\n")]);
        for end in 0..whole.len() {
            assert!(parse(&whole[..end]).is_empty(), "{end}");
        }
    }

    /// The command as the server's shell runs it, on folders made here.
    #[cfg(unix)]
    #[test]
    fn the_command_prints_what_is_read_and_changes_nothing() {
        use std::fs;
        let run = |home: &std::path::Path, xdg: Option<&std::path::Path>| {
            let cmd = String::from_utf8(read_cmd()).unwrap();
            let mut sh = std::process::Command::new("sh");
            sh.arg("-c").arg(cmd).env("HOME", home);
            match xdg {
                Some(dir) => sh.env("XDG_CONFIG_HOME", dir),
                None => sh.env_remove("XDG_CONFIG_HOME"),
            };
            let out = sh.output().unwrap();
            assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
            parse(&out.stdout)
        };
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("집 'q'");
        fs::create_dir(&home).unwrap();
        assert!(run(&home, None).is_empty(), "no folder of hdir");
        let dir = home.join(".config/hdir");
        fs::create_dir_all(dir.join("themes")).unwrap();
        fs::write(dir.join("favorites.toml"), "paths = [\"~/a\"]\n").unwrap();
        fs::write(dir.join("config.toml"), "[theme]\nclassic = \"m y\"\n").unwrap();
        fs::write(dir.join("themes/m y.toml"), "base = \"mdir\"\n").unwrap();
        // a pipe is no file: nobody waits for one who writes to it
        let fifo = std::ffi::CString::new(dir.join("visits.toml").to_str().unwrap()).unwrap();
        // SAFETY: a valid C string that lives through the call
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let got = run(&home, None);
        assert_eq!(got.favorites[0].path, format!("{}/a", home.display()));
        assert_eq!(got.theme(Mode::Classic).unwrap().name, "m y");
        assert!(got.notes.is_empty(), "{:?}", got.notes);
        let count = || {
            let list = std::process::Command::new("find").arg(&home).output();
            list.unwrap().stdout
        };
        let before = count();
        run(&home, None);
        assert_eq!(before, count());
        // what the login may not read is told (root may read all)
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &std::path::Path, mode| {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        };
        let list = dir.join("favorites.toml");
        mode(&list, 0o000);
        if fs::read(&list).is_err() {
            let got = run(&home, None);
            assert!(got.favorites.is_empty());
            assert_eq!(got.notes.len(), 1, "{:?}", got.notes);
            assert!(got.notes[0].contains("favorites.toml"));
            mode(&dir, 0o600);
            let got = run(&home, None);
            mode(&dir, 0o700);
            assert!(got.is_empty() && got.notes.len() == 1, "{:?}", got.notes);
        }
        mode(&list, 0o600);
        // so many files of themes, and no more
        for n in 0..THEME_FILES + 5 {
            fs::write(
                dir.join(format!("themes/a{n:02}.toml")),
                "base = \"mdir\"\n",
            )
            .unwrap();
        }
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(String::from_utf8(read_cmd()).unwrap())
            .env("HOME", &home)
            .env_remove("XDG_CONFIG_HOME")
            .output()
            .unwrap();
        let names = out.stdout.split(|&b| b == 0);
        let themes = names.filter(|n| n.starts_with(b"themes/")).count();
        assert_eq!(themes, THEME_FILES);
        // the other place of the config folder
        let xdg = t.path().join("xdg");
        fs::create_dir_all(xdg.join("hdir")).unwrap();
        fs::write(xdg.join("hdir/favorites.toml"), "paths = [\"/x\"]\n").unwrap();
        assert_eq!(run(&home, Some(&xdg)).favorites[0].path, "/x");
    }

    /// A server that sends without end is cut, and one that never answers is
    /// not waited for longer than that.
    #[test]
    fn no_more_is_taken_than_was_asked_for() {
        let cmd = crate::testutil::FakeStreamCmd::new();
        let child = cmd.child();
        child.stdout(b"/home/choi\0favorites.toml\0paths = [\"/a\"]\n\0visits.toml\0");
        child.stdout(&vec![b'#'; OUTPUT_CAP]);
        child.stdout(b"\0");
        child.end(Some(0));
        let home = read(&cmd.session()).unwrap();
        assert_eq!(paths(&home.favorites), ["/a"]);
        assert!(home.recent.is_empty() && home.notes.is_empty());
    }
}
