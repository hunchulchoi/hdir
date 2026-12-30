//! What the person keeps for hdir on a server (HDIR-500): the favorites, the
//! recent folders and the theme in the config folder of the login there, for
//! the panel that shows that server. It is only read, once after connecting.
//!
//! Building the command ([`read_cmd`]) and reading what it prints
//! ([`parse`]) are pure; [`read`] runs it and blocks: a worker only. A server
//! without `sh` is asked over SFTP ([`sftp`]).
//!
//! The files are another computer's: names are made harmless before they are
//! shown, a file that is too long or cannot be read is left out with a line
//! that says so, and nothing in them runs or changes anything here.

mod sftp;

use crate::config::Mode;
use crate::session::RemoteSession;
use crate::theme::Theme;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

/// The longest file that is read.
const FILE_CAP: usize = 256 * 1024;
/// So much of the server's `os-release` is read.
const RELEASE_CAP: usize = 8 * 1024;
/// So many theme files are looked at.
const THEME_FILES: usize = 40;
/// All that is taken from a server.
const OUTPUT_CAP: usize = 4 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(20);

const MAX_FAVORITES: usize = 200;
const MAX_RECENT: usize = 50;
/// So many entries of the favorites are looked at (lines between them and
/// folders that are there twice are entries too).
const LOOK_AT: usize = 1000;
/// No system opens a longer one.
const MAX_PATH: usize = 4096;

/// The name of a file in `themes`, and its text or why there is none.
type ThemeFile = (String, Result<String, String>);

/// The bytes of a file ([`FILE_CAP`] and one more at most), or why there are
/// none.
type Read = Result<Vec<u8>, String>;

/// A folder of the server in one of the lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub label: Option<String>,
    /// As the server's file has it, `~` written out; a folder on a drive of
    /// a Windows server as its panel has it (`/C:/…`).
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
    /// The server's `/etc/os-release`: the name of its distribution.
    pub os_release: Option<String>,
    /// What could not be used, a line for each.
    pub notes: Vec<String>,
}

impl ServerHome {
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
/// The server's `os-release` is the first of them.
/// The folder is where hdir itself looks on unix (a relative
/// `XDG_CONFIG_HOME` counts for nothing: it would be another folder in each
/// one). It only reads.
pub fn read_cmd() -> Vec<u8> {
    read_cmd_of("/etc/os-release /usr/lib/os-release")
}

/// The first file of `releases` (words of the shell) is the `os-release`.
fn read_cmd_of(releases: &str) -> Vec<u8> {
    let cap = FILE_CAP + 1;
    let script = format!(
        "LC_ALL=C; export LC_ALL; case $XDG_CONFIG_HOME in /*) d=$XDG_CONFIG_HOME;; *) d=$HOME/.config;; esac; d=$d/hdir; \
         one() {{ [ -f \"$d/$1\" ] || return 0; \
         [ -r \"$d/$1\" ] || {{ printf '!%s\\0\\0' \"$1\"; return 0; }}; \
         printf '%s\\0' \"$1\"; head -c {cap} \"$d/$1\" | tr -d '\\000'; printf '\\0'; }}; \
         {{ printf '%s\\0' \"$HOME\"; \
         for f in {releases}; do [ -f \"$f\" ] && [ -r \"$f\" ] || continue; \
         printf 'os-release\\0'; head -c {RELEASE_CAP} \"$f\" | tr -d '\\000'; printf '\\0'; break; done; \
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
    let Some(at) = parts.next() else {
        return ServerHome::default();
    };
    // (a home folder whose name cannot be written here: `~` stays, which
    // opens nothing, and not another folder)
    let at = std::str::from_utf8(at).unwrap_or("~");
    let files = std::iter::from_fn(|| {
        let (name, bytes) = (parts.next()?, parts.next()?);
        let name = String::from_utf8_lossy(name).into_owned();
        Some(match name.strip_prefix('!') {
            Some(name) => (name.to_string(), Err(denied())),
            None => (name, Ok(bytes.to_vec())),
        })
    });
    gather(at.trim_end_matches('/'), false, files)
}

fn denied() -> String {
    crate::i18n::t("읽을 권한이 없음", "no permission to read it").into()
}

/// What the files of the login with the home folder `at` say; `windows`: they
/// were written there.
fn gather(at: &str, windows: bool, files: impl Iterator<Item = (String, Read)>) -> ServerHome {
    let mut home = ServerHome::default();
    let mut themes: Vec<ThemeFile> = Vec::new();
    let mut config = None;
    // why not all of the themes could be read
    let mut themes_cut = None;
    // what was asked for beside the themes, each once ("hdir" is the folder)
    let mut asked = vec![
        "hdir",
        "os-release",
        "themes",
        "config.toml",
        "favorites.toml",
        "visits.toml",
    ];
    for (name, bytes) in files {
        let text = bytes.and_then(|bytes| {
            if bytes.len() > FILE_CAP {
                return Err(crate::i18n::t("너무 김", "too long").to_string());
            }
            String::from_utf8(bytes)
                .map_err(|_| crate::i18n::t("UTF-8이 아님", "not UTF-8").to_string())
        });
        if let Some(file) = name.strip_prefix("themes/") {
            // (the server may send more than it was asked for)
            if themes.len() < THEME_FILES {
                themes.push((file.to_string(), text));
            }
            continue;
        }
        let Some(at_asked) = asked.iter().position(|a| *a == name) else {
            continue;
        };
        asked.remove(at_asked);
        // (nothing is said about one that cannot be read: it is no file of hdir)
        if name == "os-release" {
            home.os_release = text.ok();
            continue;
        }
        let used = text.and_then(|text| match name.as_str() {
            "favorites.toml" => favorites(&text, at, windows).map(|list| home.favorites = list),
            "visits.toml" => recent(&text, windows).map(|list| home.recent = list),
            "config.toml" => table(&text).map(|t| config = Some(t)),
            _ => Ok(()),
        });
        match used {
            Err(why) if name == "themes" => themes_cut = Some(why),
            Err(why) => home.notes.push(note(&name, &why)),
            Ok(()) => {}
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
            if let Some(why) = theme_file_failed(&themes, name) {
                home.notes.push(why);
            } else if let Some(why) = &themes_cut {
                home.notes.push(note("themes", why));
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

/// Why the theme `name` did not come from its file.
fn theme_file_failed(files: &[ThemeFile], name: &str) -> Option<String> {
    let stem = |file: &str| file.rsplit_once('.').map(|(stem, _)| stem.to_string());
    let file = files
        .iter()
        .find(|(f, _)| stem(f).as_deref() == Some(name))?;
    let why = match &file.1 {
        Err(why) => why.clone(),
        Ok(_) => {
            let (_, said) = crate::theme::themes_of(vec![file.clone()]);
            let said = said.into_iter().next()?;
            let line = said.lines().next().unwrap_or_default();
            line.trim_start_matches(&format!("{}: ", file.0)).into()
        }
    };
    Some(note(&format!("themes/{}", file.0), &why))
}

fn note(file: &str, why: &str) -> String {
    // (both may be as long as a file)
    let short = |text: &str| -> String {
        let text: String = text.chars().take(200).collect();
        crate::search_view::clean(&text)
    };
    let (file, why) = (short(file), short(why));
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

/// The folder `path` of a file of the server as its panel has it.
fn there(path: &str, home: &str, windows: bool) -> String {
    if !windows {
        return at_home(path, home);
    }
    let slashes = path.replace('\\', "/");
    match slashes.as_bytes() {
        [b'~'] | [b'~', b'/', ..] => at_home(&slashes, home),
        [d, b':'] | [d, b':', b'/', ..] if d.is_ascii_alphabetic() => {
            format!("/{}", slashes.trim_end_matches('/'))
        }
        [b'/', d, b':'] | [b'/', d, b':', b'/', ..] if d.is_ascii_alphabetic() => {
            slashes.trim_end_matches('/').into()
        }
        // a share of the network, or the drive hdir was on: neither is a
        // folder of the panel, and `/` in front would make it one
        [b'/', ..] => slashes.replace('/', "\\"),
        // (another server)
        _ => path.into(),
    }
}

fn favorites(text: &str, home: &str, windows: bool) -> Result<Vec<Place>, String> {
    use crate::places::HotEntry;
    table(text)?;
    let expand = |p: &str| PathBuf::from(there(p, home, windows));
    let loaded = crate::places::parse_favorites_at(text, &expand, LOOK_AT);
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
        .filter(|p| {
            [Some(&p.path), p.beside.as_ref()]
                .iter()
                .flatten()
                .all(|p| p.len() <= MAX_PATH)
        })
        .take(MAX_FAVORITES)
        .collect())
}

/// The folders of `visits.toml`, by the last visit. (Not by the module that
/// counts them: which names are the same is this computer's rule there.)
fn recent(text: &str, windows: bool) -> Result<Vec<Place>, String> {
    let table = table(text)?;
    let rows = table.get("dirs").and_then(toml::Value::as_array);
    let mut found: Vec<(i64, String)> = (rows.into_iter().flatten())
        .filter_map(|row| {
            let path = there(row.get("path")?.as_str()?, "~", windows);
            let last = row.get("last").and_then(toml::Value::as_integer);
            (path.starts_with('/') && path.len() <= MAX_PATH)
                .then_some((last.unwrap_or_default(), path))
        })
        .collect();
    found.sort_by_key(|(last, _)| std::cmp::Reverse(*last));
    Ok(found
        .into_iter()
        .take(MAX_RECENT)
        .map(|(_, path)| Place {
            label: None,
            path,
            beside: None,
        })
        .collect())
}

/// Ask the server. Blocks: a worker only. An error is that it did not
/// answer; the connection is as it was.
pub fn read(session: &Arc<RemoteSession>) -> Result<ServerHome, String> {
    if session.is_sftp() {
        return sftp::read(session, TIMEOUT);
    }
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
        // a file that is broken or too long is named, not `config.toml`;
        // one of another name says nothing about it
        let long = "#".repeat(FILE_CAP + 1);
        for (file, text, found) in [
            ("themes/mine.toml", "[colors", None),
            ("themes/nord.toml", "[colors", Some("nord")),
            ("themes/mine.json", long.as_str(), None),
            ("themes/all.json", long.as_str(), None),
        ] {
            let name = found.unwrap_or("mine");
            let told = match file {
                "themes/all.json" => "config.toml",
                _ => file,
            };
            let config = format!("[theme]\nclassic = \"{name}\"\n");
            let home = parse(&printed(&[("config.toml", &config), (file, text)]));
            assert_eq!(home.theme(Mode::Classic).map(|t| t.name.as_str()), found);
            assert_eq!(home.notes.len(), 1, "{:?}", home.notes);
            assert!(home.notes[0].contains(told), "{:?}", home.notes);
        }
        // one that is not there
        let config = "[theme]\nclassic = \"x\\u001b[2J\"\ndev = \"x\\u001b[2J\"\n";
        let home = parse(&printed(&[("config.toml", config)]));
        assert!(home.theme(Mode::Classic).is_none());
        assert_eq!(home.notes.len(), 1, "{:?}", home.notes);
        assert!(!home.notes[0].contains('\u{1b}'));
    }

    /// It may send more than it was asked for.
    #[test]
    fn a_server_does_not_decide_how_much_is_looked_at() {
        let mut files = vec![(
            "config.toml".to_string(),
            "[theme]\nclassic = \"t39\"\ndev = \"t40\"\n".to_string(),
        )];
        files.extend((0..60).map(|n| (format!("themes/t{n}.toml"), "base = \"dark\"\n".into())));
        let files: Vec<(&str, &str)> = (files.iter())
            .map(|(name, text)| (name.as_str(), text.as_str()))
            .collect();
        let home = parse(&printed(&files));
        assert_eq!(home.theme(Mode::Classic).unwrap().name, "t39");
        assert!(home.theme(Mode::Dev).is_none(), "the 41st file");
        // what nobody asked for, and a file that comes again
        let home = parse(&printed(&[
            ("!any", ""),
            ("!some", ""),
            ("favorites.toml", "paths = [\"/a\"]\n"),
            ("favorites.toml", "paths = [\"/b\"]\n"),
            ("!favorites.toml", ""),
        ]));
        assert_eq!(paths(&home.favorites), ["/a"]);
        assert_eq!(home.notes, Vec::<String>::new());
        // the same folder over and over, before another one
        let entry = |path: &str| format!("[[entries]]\npath = \"{path}\"\n");
        let many = |n| entry("/a").repeat(n) + &entry("/b");
        let found =
            |text: &str| paths(&parse(&printed(&[("favorites.toml", text)])).favorites).len();
        assert_eq!((found(&many(LOOK_AT - 1)), found(&many(LOOK_AT))), (2, 1));
        let plain = |n| format!("paths = [{}\"/b\"]\n", "\"/a\",".repeat(n));
        assert_eq!((found(&plain(LOOK_AT - 1)), found(&plain(LOOK_AT))), (2, 1));
        // no folder has such a name
        let long = format!("/{}", "x".repeat(MAX_PATH));
        assert_eq!(found(&(entry(&long) + &entry("/b"))), 1);
        let visits = format!("[[dirs]]\npath = \"{long}\"\nlast = 1\n");
        assert!(
            parse(&printed(&[("visits.toml", &visits)]))
                .recent
                .is_empty()
        );
        let name = "\u{301}".repeat(10_000);
        let config = format!("[theme]\nclassic = \"{name}\"\n");
        let home = parse(&printed(&[("config.toml", &config)]));
        assert!(home.notes[0].chars().count() < 300);
    }

    /// `~` is no other folder where the name of the home folder cannot be
    /// written here.
    #[test]
    fn a_home_folder_that_is_not_utf8_opens_nothing_else() {
        let mut out = b"/home/\xff\0favorites.toml\0".to_vec();
        out.extend(b"paths = [\"~/a\", \"/b\"]\n\0");
        let home = parse(&out);
        assert_eq!(paths(&home.favorites), ["~/a", "/b"]);
        assert!(!home.favorites[0].opens() && home.favorites[1].opens());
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

    /// What the command prints for this home folder. One that waits for
    /// something is a failure, not a test without an end.
    #[cfg(unix)]
    fn asked(home: &std::path::Path, xdg: Option<&std::ffi::OsStr>) -> Vec<u8> {
        answer(read_cmd(), home, xdg)
    }

    #[cfg(unix)]
    fn answer(cmd: Vec<u8>, home: &std::path::Path, xdg: Option<&std::ffi::OsStr>) -> Vec<u8> {
        let mut sh = std::process::Command::new("sh");
        sh.arg("-c").arg(String::from_utf8(cmd).unwrap());
        sh.env("HOME", home).stdin(std::process::Stdio::null());
        match xdg {
            Some(dir) => sh.env("XDG_CONFIG_HOME", dir),
            None => sh.env_remove("XDG_CONFIG_HOME"),
        };
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(sh.output()));
        let out = rx.recv_timeout(Duration::from_secs(60));
        let out = out.expect("the command does not end").unwrap();
        assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
        out.stdout
    }

    /// Only a whole path says where the config folder is.
    #[cfg(unix)]
    #[test]
    fn the_config_folder_is_the_one_of_the_environment_if_that_is_a_whole_path() {
        use std::fs;
        let t = tempfile::tempdir().unwrap();
        let list = |dir: PathBuf, path: &str| {
            fs::create_dir_all(dir.join("hdir")).unwrap();
            let text = format!("paths = [\"{path}\"]\n");
            fs::write(dir.join("hdir/favorites.toml"), text).unwrap();
        };
        list(t.path().join(".config"), "/home");
        let other = t.path().join("-x 'y' $z");
        list(other.clone(), "/other");
        let found = |xdg: Option<&std::ffi::OsStr>| {
            let home = parse(&asked(t.path(), xdg));
            home.favorites.first().map(|p| p.path.clone())
        };
        assert_eq!(found(Some(other.as_os_str())).as_deref(), Some("/other"));
        for xdg in [None, Some(""), Some("-c"), Some("src"), Some("~/x")] {
            let got = found(xdg.map(std::ffi::OsStr::new));
            assert_eq!(got.as_deref(), Some("/home"), "{xdg:?}");
        }
    }

    /// HDIR-549: the first `os-release` that is a file, with the files of
    /// hdir after it, or without any of them.
    #[cfg(unix)]
    #[test]
    fn the_command_brings_the_name_of_the_distribution() {
        use std::fs;
        let t = tempfile::tempdir().unwrap();
        let file = |name: &str, text: &str| {
            let at = t.path().join(name);
            fs::write(&at, text).unwrap();
            String::from_utf8(crate::remote::sh_quote(at.to_str().unwrap().as_bytes())).unwrap()
        };
        let one = file("o 'n'", "NAME=\"하나\"\n");
        let two = file("two", "NAME=Two\n");
        let long = file("long", &"x".repeat(RELEASE_CAP * 2));
        // (no file: a folder here, a pipe would do the same)
        let dir = t.path().join("dir");
        fs::create_dir(&dir).unwrap();
        let dir = dir.display();
        let of = |list: String| {
            let home = parse(&answer(read_cmd_of(&list), t.path(), None));
            (home.os_release, home.favorites.len(), home.notes)
        };
        let is = |text: &str, n: usize| (Some(text.to_string()), n, vec![]);
        assert_eq!(of(format!("{one} {two}")), is("NAME=\"하나\"\n", 0));
        assert_eq!(of(format!("{dir}/none {dir} {two}")), is("NAME=Two\n", 0));
        assert_eq!(of(format!("{dir}/none")), (None, 0, vec![]));
        assert_eq!(of(long).0.unwrap().len(), RELEASE_CAP);
        fs::create_dir_all(t.path().join(".config/hdir")).unwrap();
        file(".config/hdir/favorites.toml", "paths = [\"/a\"]\n");
        assert_eq!(of(two), is("NAME=Two\n", 1));
    }

    /// The command as the server's shell runs it, on folders made here.
    #[cfg(unix)]
    #[test]
    fn the_command_prints_what_is_read_and_changes_nothing() {
        use std::fs;
        let run = |home: &std::path::Path| parse(&asked(home, None));
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("집 'q'");
        fs::create_dir(&home).unwrap();
        assert!(run(&home).is_empty(), "no folder of hdir");
        let dir = home.join(".config/hdir");
        fs::create_dir_all(dir.join("themes")).unwrap();
        fs::write(dir.join("favorites.toml"), "paths = [\"~/a\"]\n").unwrap();
        fs::write(dir.join("config.toml"), "[theme]\nclassic = \"m y\"\n").unwrap();
        fs::write(dir.join("themes/m y.toml"), "base = \"mdir\"\n").unwrap();
        // a pipe is no file: nobody waits for one who writes to it
        let fifo = std::ffi::CString::new(dir.join("visits.toml").to_str().unwrap()).unwrap();
        // SAFETY: a valid C string that lives through the call
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let got = run(&home);
        assert_eq!(got.favorites[0].path, format!("{}/a", home.display()));
        assert_eq!(got.theme(Mode::Classic).unwrap().name, "m y");
        assert!(got.notes.is_empty(), "{:?}", got.notes);
        let count = || {
            let list = std::process::Command::new("find").arg(&home).output();
            list.unwrap().stdout
        };
        let before = count();
        run(&home);
        assert_eq!(before, count());
        // what the login may not read is told (root may read all)
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &std::path::Path, mode| {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        };
        let list = dir.join("favorites.toml");
        mode(&list, 0o000);
        if fs::read(&list).is_ok() {
            // SAFETY: it only asks
            let who = unsafe { libc::geteuid() };
            assert_eq!(who, 0, "only root reads a file of mode 0");
        } else {
            let got = run(&home);
            assert!(got.favorites.is_empty());
            assert_eq!(got.notes.len(), 1, "{:?}", got.notes);
            assert!(got.notes[0].contains("favorites.toml"));
            mode(&dir, 0o600);
            let got = run(&home);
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
        let out = asked(&home, None);
        let names = out.split(|&b| b == 0);
        let themes = names.filter(|n| n.starts_with(b"themes/")).count();
        assert_eq!(themes, THEME_FILES);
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
