//! Command line (`:`): pure parsing of the internal `cd`, path resolution,
//! input history and the editable line state. No IO.

use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};

use ratatui::crossterm::event::KeyEvent;

use crate::dialog::{self, DialogResult};

/// Where an internal `cd` goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CdTarget {
    /// `cd` / `cd ~`
    Home,
    /// `cd -`: the active panel's previous directory.
    Prev,
    /// An explicit path (`~` already expanded; may be relative).
    Path(PathBuf),
}

/// Split `rest` into shell-like words. `None` when it uses anything beyond
/// plain quoting (variables, globs, pipes, ...), so the real shell must run it.
/// Each word carries whether it started with an unquoted `~`.
fn words(rest: &str) -> Option<Vec<(String, bool)>> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut tilde = false;
    let mut chars = rest.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {
                if in_word {
                    out.push((std::mem::take(&mut cur), tilde));
                    in_word = false;
                    tilde = false;
                }
            }
            '\'' => {
                in_word = true;
                loop {
                    match chars.next()? {
                        '\'' => break,
                        c => cur.push(c),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next()? {
                        '"' => break,
                        '$' | '`' => return None,
                        '\\' => match chars.peek() {
                            Some(&n @ ('"' | '\\')) => {
                                cur.push(n);
                                chars.next();
                            }
                            _ => cur.push('\\'),
                        },
                        c => cur.push(c),
                    }
                }
            }
            '\\' if cfg!(unix) => {
                in_word = true;
                cur.push(chars.next()?);
            }
            ';' | '&' | '|' | '<' | '>' | '(' | ')' | '$' | '`' | '*' | '?' | '[' | '{' | '!'
            | '#' => return None,
            c => {
                if !in_word && c == '~' {
                    tilde = true;
                }
                in_word = true;
                cur.push(c);
            }
        }
    }
    if in_word {
        out.push((cur, tilde));
    }
    Some(out)
}

/// Recognize `cd`, `cd -`, `cd <path>` (quotes and `~` allowed). Anything more
/// complex (`cd a && ls`, `cd $X`, `cd a b`) is `None` and goes to the shell.
pub fn parse_cd(cmd: &str, home: Option<&Path>) -> Option<CdTarget> {
    let cmd = cmd.trim();
    let rest = cmd.strip_prefix("cd")?;
    if !(rest.is_empty() || rest.starts_with(char::is_whitespace)) {
        return None;
    }
    let ws = words(rest)?;
    match ws.as_slice() {
        [] => Some(CdTarget::Home),
        [(w, tilde)] => {
            if w == "-" {
                return Some(CdTarget::Prev);
            }
            if *tilde {
                if w == "~" {
                    return Some(CdTarget::Home);
                }
                let tail = w.strip_prefix("~/")?;
                let home = home?;
                return Some(CdTarget::Path(if tail.is_empty() {
                    home.to_path_buf()
                } else {
                    home.join(tail)
                }));
            }
            if w.is_empty() || w == "--" {
                return None;
            }
            Some(CdTarget::Path(PathBuf::from(w)))
        }
        _ => None,
    }
}

/// `cwd/p` without std's lexical folding: `Path::join` onto a Windows
/// verbatim path resolves `..` textually, which would hide `missing/..`.
///
/// On Windows a path may lack only a part of its root. `D:foo` is taken from
/// `cwd` on its own drive and from the root of any other (hdir has no current
/// folder there, see [`drive_root`]); `\foo` is on the drive of `cwd`.
fn join_raw(cwd: &Path, p: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        use std::path::Prefix;
        let drive = |p: &Path| match p.components().next() {
            Some(Component::Prefix(x)) => match x.kind() {
                Prefix::Disk(d) | Prefix::VerbatimDisk(d) => Some(d.to_ascii_uppercase()),
                _ => None,
            },
            _ => None,
        };
        let has_prefix = matches!(p.components().next(), Some(Component::Prefix(_)));
        if has_prefix && p.has_root() {
            return p.to_path_buf();
        }
        // what `p` is taken from, with no separator at its end
        let mut s = match (drive(p), cwd.components().next()) {
            (Some(d), _) if drive(cwd) != Some(d) => OsString::from(format!("{}:", d as char)),
            (None, Some(Component::Prefix(x))) if p.has_root() => x.as_os_str().to_owned(),
            _ => {
                let cwd = cwd.as_os_str();
                let text = cwd.to_string_lossy();
                match text.strip_suffix(['\\', '/']) {
                    // (a root is plain text)
                    Some(root) => OsString::from(root),
                    None => cwd.to_owned(),
                }
            }
        };
        // one separator before each name: a verbatim `cwd` knows no `/`
        let mut named = false;
        for c in p.components() {
            if matches!(c, Component::Prefix(_) | Component::RootDir) {
                continue;
            }
            s.push(std::path::MAIN_SEPARATOR_STR);
            s.push(c.as_os_str());
            named = true;
        }
        if !named {
            s.push(std::path::MAIN_SEPARATOR_STR);
        }
        PathBuf::from(s)
    }
    #[cfg(not(windows))]
    join_plain(cwd, p)
}

#[cfg(not(windows))]
fn join_plain(cwd: &Path, p: &Path) -> PathBuf {
    if p.has_root() || p.is_absolute() {
        return p.to_path_buf();
    }
    let mut s = cwd.as_os_str().to_owned();
    if !s.to_string_lossy().ends_with(std::path::MAIN_SEPARATOR) {
        s.push(std::path::MAIN_SEPARATOR_STR);
    }
    s.push(p.as_os_str());
    PathBuf::from(s)
}

/// The physical, existing directory `p` points to (every component is
/// resolved through the filesystem, symlinks first, like `cd -P`).
/// Errors if it does not exist or is not a directory.
pub fn canonical_dir(p: &Path) -> std::io::Result<PathBuf> {
    canonical_dir_in(p, &std::env::current_dir().unwrap_or_default())
}

/// [`canonical_dir`] for a relative `p` taken from the folder `base`.
pub fn canonical_dir_in(p: &Path, base: &Path) -> std::io::Result<PathBuf> {
    // a relative `foo.` is made absolute here, as it is (Win32 would strip it)
    let p = &if cfg!(windows) {
        crate::platform::absolute_in(p, base)
    } else {
        base.join(p)
    };
    // Windows resolves `..` lexically before touching the filesystem, which
    // would silently drop `missing/..`: require every folded component to exist.
    let mut acc = PathBuf::new();
    for c in p.components() {
        // A verbatim (`\\?\`) path reports `..` as an ordinary name, and a
        // joined `a/..` as one name with a `/` inside: split those again.
        let parts: Vec<String> = match c {
            Component::Normal(n) if cfg!(windows) => {
                n.to_string_lossy().split('/').map(str::to_string).collect()
            }
            Component::ParentDir => vec!["..".into()],
            Component::CurDir => vec![".".into()],
            other => {
                acc.push(other.as_os_str());
                continue;
            }
        };
        for part in parts {
            match part.as_str() {
                "" | "." => {}
                ".." => {
                    std::fs::metadata(
                        crate::platform::try_exact(&acc).map_err(std::io::Error::other)?,
                    )?;
                    acc.pop();
                }
                name => acc.push(name),
            }
        }
    }
    // Windows has no physical `..` (and verbatim paths reject `.`/`..`):
    // use the folded, existence-checked path there.
    // (`foo.` read plainly is `foo`: the exact spelling names the folder typed)
    let c = crate::platform::canonicalize(&if cfg!(windows) {
        crate::platform::try_exact(&acc).map_err(std::io::Error::other)?
    } else {
        p.to_path_buf()
    })?;
    if !c.is_dir() {
        return Err(std::io::Error::other(crate::i18n::t(
            "디렉터리가 아님",
            "Not a directory",
        )));
    }
    Ok(c)
}

/// Lexically clean `p`: drop `.`, fold `..` (like `cd -L`).
pub fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::RootDir | Component::Prefix(_)) => {}
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                _ => out.push(".."),
            },
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

/// Absolute destination of `target` seen from `cwd`.
pub fn resolve_cd(
    cwd: &Path,
    target: &CdTarget,
    home: Option<&Path>,
    prev: Option<&Path>,
) -> Result<PathBuf, String> {
    match target {
        CdTarget::Home => home.map(Path::to_path_buf).ok_or_else(|| {
            crate::i18n::t("홈 디렉터리를 알 수 없음", "Home directory unknown").to_string()
        }),
        CdTarget::Prev => prev.map(Path::to_path_buf).ok_or_else(|| {
            crate::i18n::t("이전 디렉터리 없음", "No previous directory").to_string()
        }),
        CdTarget::Path(p) => {
            let p = &drive_root(p, cfg!(windows));
            let full = join_raw(cwd, p);
            canonical_dir(&full).map_err(|e| format!("{}: {e}", p.display()))
        }
    }
}

/// Where a typed path ends up: a folder, a file (its folder and name), or a
/// name that is not there in a folder that is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reached {
    Dir(PathBuf),
    Entry {
        dir: PathBuf,
        name: OsString,
    },
    /// `err` is why the whole path is no folder (`cd` reports it).
    Missing {
        dir: PathBuf,
        name: OsString,
        err: String,
    },
}

/// Like the folder case of [`resolve_cd`], but a path that names a file (or
/// anything that is no folder) reaches its folder and name instead of failing.
pub fn reach(cwd: &Path, p: &Path) -> Result<Reached, String> {
    let p = &drive_root(p, cfg!(windows));
    let full = join_raw(cwd, p);
    let err = match canonical_dir(&full) {
        Ok(dir) => return Ok(Reached::Dir(dir)),
        Err(e) => format!("{}: {e}", p.display()),
    };
    // (no name: `..`, a root; no folder above: nothing to go to)
    let (Some(name), Some(parent)) = (full.file_name(), full.parent()) else {
        return Err(err);
    };
    let Ok(dir) = canonical_dir(parent) else {
        return Err(err);
    };
    // read under another spelling, the name could be another item's
    let entry =
        crate::platform::try_exact(&dir.join(name)).map_err(|e| format!("{}: {e}", p.display()))?;
    match std::fs::symlink_metadata(&entry) {
        // a folder that could not be entered is the error `cd` gave
        Ok(_) if std::fs::metadata(&entry).is_ok_and(|m| m.is_dir()) => Err(err),
        Ok(_) => Ok(Reached::Entry {
            dir,
            name: name.to_os_string(),
        }),
        Err(_) => Ok(Reached::Missing {
            dir,
            name: name.to_os_string(),
            err,
        }),
    }
}

/// In-memory command history: newest last, consecutive duplicates dropped.
#[derive(Debug, Clone, Default)]
pub struct History {
    items: Vec<String>,
}

pub const HISTORY_CAP: usize = 100;

impl History {
    pub fn push(&mut self, cmd: &str) {
        if cmd.is_empty() || self.items.last().is_some_and(|l| l == cmd) {
            return;
        }
        self.items.push(cmd.to_string());
        if self.items.len() > HISTORY_CAP {
            self.items.remove(0);
        }
    }

    pub fn items(&self) -> &[String] {
        &self.items
    }
}

/// What a key did to the command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CmdEvent {
    Pending,
    Run(String),
    Cancel,
}

/// The editable command line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CmdLine {
    pub value: String,
    /// Cursor as a char index.
    pub cursor: usize,
    /// Index into the history while browsing it.
    browse: Option<usize>,
    /// What was typed before browsing started.
    draft: String,
}

impl CmdLine {
    /// A command line with `text` typed and the cursor after it.
    pub fn with_text(text: String) -> Self {
        CmdLine {
            cursor: text.chars().count(),
            value: text,
            ..CmdLine::default()
        }
    }

    pub fn key(&mut self, key: KeyEvent, history: &History) -> CmdEvent {
        use ratatui::crossterm::event::KeyCode;
        match key.code {
            KeyCode::Esc => return CmdEvent::Cancel,
            KeyCode::Up => self.older(history),
            KeyCode::Down => self.newer(history),
            _ => {
                let before = self.value.clone();
                if let DialogResult::Submitted(v) =
                    dialog::input_key(&mut self.value, &mut self.cursor, key)
                {
                    return CmdEvent::Run(v);
                }
                if self.value != before {
                    self.browse = None;
                }
            }
        }
        CmdEvent::Pending
    }

    /// Put `value` in as if typed, the cursor where it is told.
    pub fn set(&mut self, value: String, cursor: usize) {
        self.cursor = cursor.min(value.chars().count());
        self.value = value;
        self.browse = None;
    }

    fn show(&mut self, s: String) {
        self.cursor = s.chars().count();
        self.value = s;
    }

    fn older(&mut self, h: &History) {
        let items = h.items();
        let next = match self.browse {
            None if items.is_empty() => return,
            None => {
                self.draft = self.value.clone();
                items.len() - 1
            }
            Some(i) => i.saturating_sub(1),
        };
        self.browse = Some(next);
        self.show(items[next].clone());
    }

    fn newer(&mut self, h: &History) {
        let Some(i) = self.browse else {
            return;
        };
        if i + 1 < h.items().len() {
            self.browse = Some(i + 1);
            self.show(h.items()[i + 1].clone());
        } else {
            self.browse = None;
            let d = std::mem::take(&mut self.draft);
            self.show(d);
        }
    }
}

/// The `:ssh` / `:local` commands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocationCmd {
    Local,
    /// `:ssh host[:/path]`; `host` is a server name, an ssh destination, or
    /// one of them with options ([`parse_ssh_line`]).
    Ssh {
        host: String,
        path: Option<String>,
    },
    /// `:ssh` without a destination.
    SshUsage,
}

/// Is `cmd` nothing but `exit` or `logout`, what ends a session on a server?
/// (On a panel of this computer the line is the shell's.)
pub fn leaves_server(cmd: &str) -> bool {
    let cmd = cmd.trim().trim_start_matches(':').trim();
    matches!(cmd, "exit" | "logout")
}

/// Recognize `ssh <host>[:<path>]` and `local` (a leading `:` is tolerated).
/// Everything else is `None` and goes on to the shell.
pub fn parse_location_cmd(cmd: &str) -> Option<LocationCmd> {
    let cmd = cmd.trim().trim_start_matches(':').trim();
    if cmd == "local" {
        return Some(LocationCmd::Local);
    }
    let rest = cmd.strip_prefix("ssh")?;
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return None; // sshfs, ssh-add, ...
    }
    let arg = rest.trim();
    let (host, path) = match arg.split_once(':') {
        Some((h, p)) => (h, Some(p).filter(|p| !p.is_empty())),
        None => (arg, None),
    };
    if host.is_empty() {
        return Some(LocationCmd::SshUsage);
    }
    Some(LocationCmd::Ssh {
        host: host.to_string(),
        path: path.map(String::from),
    })
}

/// What stands before the path in `:ssh`: a server, and the options of ssh
/// that hdir takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshLine {
    pub server: String,
    pub user: Option<String>,
    pub port: Option<u16>,
}

/// What is wrong with such a line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SshLineError {
    Usage,
    Port(String),
    /// An option of ssh that hdir does not take.
    Option(String),
}

impl SshLine {
    /// What the panel calls the server; `:ssh` with it opens the same again.
    pub fn name(&self) -> String {
        let mut name = self.server.clone();
        if let Some(user) = &self.user {
            name += &format!(" -l {user}");
        }
        if let Some(port) = self.port {
            name += &format!(" -p {port}");
        }
        name
    }
}

/// Read `[-p port] [-l user] server`, the options on either side. Of an
/// option given twice the first counts, as in ssh.
pub fn parse_ssh_line(words: &str) -> Result<SshLine, SshLineError> {
    let mut words = words.split_whitespace().peekable();
    let mut server = String::new();
    let (mut user, mut port) = (None, None);
    while let Some(word) = words.next() {
        if !word.starts_with('-') {
            if !server.is_empty() {
                return Err(SshLineError::Usage);
            }
            // (a name of `[[servers]]` may hold spaces)
            server = word.to_string();
            while let Some(more) = words.next_if(|w| !w.starts_with('-')) {
                server = format!("{server} {more}");
            }
            continue;
        }
        let (option, value) = match word.char_indices().nth(2) {
            Some((at, _)) => word.split_at(at),
            None => (word, ""),
        };
        if !matches!(option, "-p" | "-l") {
            // (without what follows it: that may be a password)
            return Err(SshLineError::Option(option.to_string()));
        }
        let value = match value {
            "" => words.next().unwrap_or_default(),
            value => value,
        };
        if option == "-p" {
            match value.parse::<u16>() {
                Ok(n) if n > 0 => port = port.or(Some(n)),
                _ => return Err(SshLineError::Port(value.to_string())),
            }
        } else if value.is_empty() || value.starts_with('-') {
            return Err(SshLineError::Usage);
        } else if user.is_none() && !server.contains('@') {
            // (the user of `user@host` counts when it stands first)
            user = Some(value.to_string());
        }
    }
    if user.is_some()
        && let Some((_, host)) = server.rsplit_once('@')
    {
        server = host.to_string();
    }
    if !crate::remote::is_destination(&server) {
        return Err(SshLineError::Usage);
    }
    Ok(SshLine { server, user, port })
}

#[cfg(test)]
mod tests {
    #[test]
    fn ssh_line_takes_a_port_and_a_user_on_either_side_of_the_server() {
        let line = |server: &str, user: Option<&str>, port| {
            Ok(SshLine {
                server: server.into(),
                user: user.map(String::from),
                port,
            })
        };
        for (words, want) in [
            ("web", line("web", None, None)),
            ("web -p 2222", line("web", None, Some(2222))),
            ("-p 2222 web", line("web", None, Some(2222))),
            ("-p2222 web", line("web", None, Some(2222))),
            ("web -l root -p 1", line("web", Some("root"), Some(1))),
            (
                "-lroot web -p 65535",
                line("web", Some("root"), Some(65535)),
            ),
            ("  -p  22   choi@h  ", line("choi@h", None, Some(22))),
            // a name of `[[servers]]` may hold spaces
            ("My Server -p 22", line("My Server", None, Some(22))),
            // as ssh does: the first of two counts
            ("web -p 1 -p 2", line("web", None, Some(1))),
            ("choi@h -l root", line("choi@h", None, None)),
            ("-l root choi@h", line("h", Some("root"), None)),
        ] {
            assert_eq!(parse_ssh_line(words), want, "{words}");
        }
    }

    #[test]
    fn ssh_line_says_what_it_does_not_take() {
        let port = |s: &str| Err(SshLineError::Port(s.into()));
        let option = |s: &str| Err(SshLineError::Option(s.into()));
        for (words, want) in [
            ("web -p 0", port("0")),
            ("web -p 70000", port("70000")),
            ("web -p x", port("x")),
            ("web -p", port("")),
            ("-A web", option("-A")),
            ("web -i ~/key -p 22", option("-i")),
            ("web --", option("--")),
            ("web -", option("-")),
            ("web -l", Err(SshLineError::Usage)),
            ("web -l -x", Err(SshLineError::Usage)),
            // no value of it: a password may be in there
            ("web -opassword=s3cret", option("-o")),
            ("web -한글", option("-한")),
            // ssh takes no such host either
            ("x@-oProxyCommand=true", Err(SshLineError::Usage)),
            ("x@ -p 22", Err(SshLineError::Usage)),
            ("-p 22", Err(SshLineError::Usage)),
            ("web -p 22 uptime", Err(SshLineError::Usage)),
            ("", Err(SshLineError::Usage)),
        ] {
            assert_eq!(parse_ssh_line(words), want, "{words}");
        }
    }

    #[test]
    fn location_cmd_parsing() {
        let ssh = |h: &str, p: Option<&str>| {
            Some(LocationCmd::Ssh {
                host: h.into(),
                path: p.map(String::from),
            })
        };
        assert_eq!(parse_location_cmd("local"), Some(LocationCmd::Local));
        assert_eq!(parse_location_cmd(" :local "), Some(LocationCmd::Local));
        assert_eq!(parse_location_cmd("local x"), None);
        assert_eq!(parse_location_cmd("ssh web"), ssh("web", None));
        assert_eq!(
            parse_location_cmd("ssh web:/srv/a b"),
            ssh("web", Some("/srv/a b"))
        );
        assert_eq!(
            parse_location_cmd("ssh choi@h:~/x"),
            ssh("choi@h", Some("~/x"))
        );
        assert_eq!(parse_location_cmd("ssh web:"), ssh("web", None));
        assert_eq!(parse_location_cmd("ssh   web  "), ssh("web", None));
        assert_eq!(parse_location_cmd("ssh"), Some(LocationCmd::SshUsage));
        assert_eq!(parse_location_cmd("ssh  "), Some(LocationCmd::SshUsage));
        assert_eq!(parse_location_cmd("ssh :/x"), Some(LocationCmd::SshUsage));
        assert_eq!(parse_location_cmd("sshfs a b"), None);
        assert_eq!(parse_location_cmd("ls ssh"), None);
    }

    use super::*;
    use ratatui::crossterm::event::{KeyCode, KeyModifiers};

    fn home() -> PathBuf {
        PathBuf::from("/home/u")
    }

    fn cd(s: &str) -> Option<CdTarget> {
        parse_cd(s, Some(&home()))
    }

    fn path(s: &str) -> Option<CdTarget> {
        Some(CdTarget::Path(PathBuf::from(s)))
    }

    #[test]
    fn plain_cd_variants() {
        assert_eq!(cd("cd"), Some(CdTarget::Home));
        assert_eq!(cd("  cd  "), Some(CdTarget::Home));
        assert_eq!(cd("cd -"), Some(CdTarget::Prev));
        assert_eq!(cd("cd ~"), Some(CdTarget::Home));
        assert_eq!(cd("cd /tmp"), path("/tmp"));
        assert_eq!(cd("cd sub/dir"), path("sub/dir"));
        assert_eq!(cd("cd .."), path(".."));
        assert_eq!(cd("cd 한글 폴더"), None, "two words");
    }

    #[test]
    fn tilde_expansion() {
        assert_eq!(cd("cd ~/x"), path("/home/u/x"));
        assert_eq!(cd("cd ~/"), path("/home/u"));
        assert_eq!(cd("cd ~root"), None, "other users go to the shell");
        assert_eq!(parse_cd("cd ~/x", None), None);
        assert_eq!(cd("cd '~/x'"), path("~/x"), "quoted tilde is literal");
    }

    #[test]
    fn quoted_paths() {
        assert_eq!(cd("cd \"my dir\""), path("my dir"));
        assert_eq!(cd("cd 'a b'"), path("a b"));
        assert_eq!(cd("cd \"한글 폴더\""), path("한글 폴더"));
        assert_eq!(cd("cd 'it''s'"), path("its"));
        assert_eq!(cd("cd \"a\\\"b\""), path("a\"b"));
        assert_eq!(cd("cd '-'"), Some(CdTarget::Prev), "shell treats it alike");
        assert_eq!(cd("cd \"unterminated"), None);
    }

    #[cfg(unix)]
    #[test]
    fn backslash_escapes_space_on_unix() {
        assert_eq!(cd("cd my\\ dir"), path("my dir"));
    }

    #[test]
    fn complex_commands_go_to_the_shell() {
        for c in [
            "cd a && ls",
            "cd a; ls",
            "cd $HOME",
            "cd \"$HOME/x\"",
            "cd *",
            "cd a | cat",
            "cd a > f",
            "cdx",
            "cdr",
            "ls",
            "cd -- a",
            "cd ''",
        ] {
            assert_eq!(cd(c), None, "{c}");
        }
    }

    #[test]
    fn resolve_relative_home_prev() {
        let d = tempfile::tempdir().unwrap();
        let base = crate::platform::canonicalize(d.path()).unwrap();
        std::fs::create_dir_all(base.join("b/c")).unwrap();
        std::fs::create_dir_all(base.join("x/y")).unwrap();
        let cwd = base.join("b");
        let r = |t: CdTarget, p: Option<&Path>| resolve_cd(&cwd, &t, Some(&home()), p);
        assert_eq!(r(CdTarget::Home, None), Ok(home()));
        assert_eq!(
            r(CdTarget::Prev, Some(Path::new("/z"))),
            Ok(PathBuf::from("/z"))
        );
        assert!(r(CdTarget::Prev, None).is_err());
        assert_eq!(r(CdTarget::Path("c".into()), None), Ok(base.join("b/c")));
        assert_eq!(
            r(CdTarget::Path("../x/./y".into()), None),
            Ok(base.join("x/y"))
        );
        assert_eq!(r(CdTarget::Path(base.join("x")), None), Ok(base.join("x")));
        assert!(resolve_cd(&cwd, &CdTarget::Home, None, None).is_err());
    }

    #[test]
    fn cd_never_drops_a_missing_component_before_dotdot() {
        let d = tempfile::tempdir().unwrap();
        let base = crate::platform::canonicalize(d.path()).unwrap();
        let r = |p: &str| resolve_cd(&base, &CdTarget::Path(p.into()), None, None);
        assert!(r("missing/..").is_err());
        assert!(r("missing/../..").is_err());
        assert_eq!(r("."), Ok(base.clone()));
    }

    #[cfg(unix)]
    #[test]
    fn cd_follows_symlinks_physically_like_cd_dash_p() {
        let d = tempfile::tempdir().unwrap();
        let base = crate::platform::canonicalize(d.path()).unwrap();
        std::fs::create_dir_all(base.join("real/inner")).unwrap();
        std::os::unix::fs::symlink(base.join("real/inner"), base.join("link")).unwrap();
        let r = resolve_cd(&base, &CdTarget::Path("link/..".into()), None, None);
        assert_eq!(r, Ok(base.join("real")));
    }

    #[test]
    fn history_dedups_consecutive_and_caps() {
        let mut h = History::default();
        h.push("ls");
        h.push("ls");
        h.push("pwd");
        h.push("ls");
        h.push("");
        assert_eq!(h.items(), ["ls", "pwd", "ls"]);
        let mut h = History::default();
        for i in 0..150 {
            h.push(&format!("c{i}"));
        }
        assert_eq!(h.items().len(), HISTORY_CAP);
        assert_eq!(h.items()[0], "c50");
        assert_eq!(h.items()[99], "c149");
    }

    fn k(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn typed(line: &mut CmdLine, h: &History, s: &str) {
        for c in s.chars() {
            assert_eq!(line.key(k(KeyCode::Char(c)), h), CmdEvent::Pending);
        }
    }

    #[test]
    fn editing_korean_cursor_ctrl_u_enter_esc() {
        let h = History::default();
        let mut l = CmdLine::default();
        typed(&mut l, &h, "echo 한글");
        assert_eq!(l.value, "echo 한글");
        l.key(k(KeyCode::Left), &h);
        l.key(k(KeyCode::Backspace), &h);
        assert_eq!(l.value, "echo 글");
        l.key(k(KeyCode::Home), &h);
        typed(&mut l, &h, "x");
        assert_eq!(l.value, "xecho 글");
        assert_eq!(l.cursor, 1);
        assert_eq!(
            l.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL), &h),
            CmdEvent::Pending
        );
        assert_eq!(l.value, "");
        assert_eq!(l.key(k(KeyCode::Enter), &h), CmdEvent::Pending, "empty");
        typed(&mut l, &h, "ls");
        assert_eq!(l.key(k(KeyCode::Enter), &h), CmdEvent::Run("ls".into()));
        assert_eq!(l.key(k(KeyCode::Esc), &h), CmdEvent::Cancel);
    }

    #[test]
    fn up_down_browse_history_and_restore_draft() {
        let mut h = History::default();
        h.push("one");
        h.push("two");
        let mut l = CmdLine::default();
        typed(&mut l, &h, "dr");
        l.key(k(KeyCode::Up), &h);
        assert_eq!(l.value, "two");
        l.key(k(KeyCode::Up), &h);
        assert_eq!(l.value, "one");
        l.key(k(KeyCode::Up), &h);
        assert_eq!(l.value, "one", "stops at the oldest");
        l.key(k(KeyCode::Down), &h);
        assert_eq!(l.value, "two");
        l.key(k(KeyCode::Down), &h);
        assert_eq!(l.value, "dr", "draft comes back");
        assert_eq!(l.cursor, 2);
        l.key(k(KeyCode::Down), &h);
        assert_eq!(l.value, "dr");
    }

    #[test]
    fn up_with_empty_history_is_a_noop() {
        let h = History::default();
        let mut l = CmdLine::default();
        l.key(k(KeyCode::Up), &h);
        assert_eq!(l.value, "");
    }
}

/// The kind of a shell, by its file name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellKind {
    PowerShell,
    Cmd,
    /// fish: `-c`, but it quotes differently from sh.
    Fish,
    /// sh, bash, zsh and the like: `-c`.
    Posix,
}

pub fn shell_kind(shell: &OsStr) -> ShellKind {
    // last component by either separator (a Windows path read on unix too)
    let name = shell.to_string_lossy().to_ascii_lowercase();
    let base = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let stem = base.strip_suffix(".exe").unwrap_or(base);
    match stem {
        "pwsh" | "powershell" => ShellKind::PowerShell,
        "cmd" => ShellKind::Cmd,
        "fish" => ShellKind::Fish,
        _ => ShellKind::Posix,
    }
}

/// Argv running the command line `cmd` with `shell`: PowerShell gets
/// `-NoProfile -Command`, cmd.exe `/C`, anything else POSIX `-c`.
pub fn shell_argv(shell: &OsStr, cmd: &str) -> Vec<OsString> {
    let mut v = vec![shell.to_os_string()];
    match shell_kind(shell) {
        ShellKind::PowerShell => v.extend(["-NoProfile", "-Command"].map(OsString::from)),
        ShellKind::Cmd => v.push(OsString::from("/C")),
        ShellKind::Posix | ShellKind::Fish => v.push(OsString::from("-c")),
    }
    v.push(OsString::from(cmd));
    v
}

/// The shell for command line commands: `$SHELL` when set; otherwise on
/// Windows PowerShell 7 (`pwsh`) when it is on `path`, else Windows
/// PowerShell, and `/bin/sh` elsewhere.
pub fn default_shell(
    shell_var: Option<OsString>,
    path: Option<OsString>,
    windows: bool,
) -> OsString {
    if let Some(s) = shell_var.filter(|s| !s.is_empty()) {
        return s;
    }
    if !windows {
        return OsString::from("/bin/sh");
    }
    let has_pwsh = path.is_some_and(|p| {
        // (a relative folder is not one it is started from)
        std::env::split_paths(&p)
            .filter(|d| d.is_absolute())
            .any(|d| d.join("pwsh.exe").is_file() || d.join("pwsh").is_file())
    });
    OsString::from(if has_pwsh { "pwsh" } else { "powershell" })
}

#[cfg(test)]
mod shell_tests {
    use super::*;

    fn s(v: &[OsString]) -> Vec<String> {
        v.iter().map(|a| a.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn the_kind_of_a_shell_comes_from_its_file_name() {
        for (shell, kind) in [
            ("pwsh", ShellKind::PowerShell),
            (
                "C:\\Program Files\\PowerShell\\7\\pwsh.exe",
                ShellKind::PowerShell,
            ),
            ("PowerShell.EXE", ShellKind::PowerShell),
            ("C:\\Windows\\System32\\cmd.exe", ShellKind::Cmd),
            ("/bin/zsh", ShellKind::Posix),
            ("/usr/bin/fish", ShellKind::Fish),
            ("C:\\Program Files\\Git\\bin\\bash.exe", ShellKind::Posix),
            ("", ShellKind::Posix),
        ] {
            assert_eq!(shell_kind(OsStr::new(shell)), kind, "{shell}");
        }
    }

    #[test]
    fn each_shell_gets_its_own_command_flag() {
        assert_eq!(
            s(&shell_argv(OsStr::new("/bin/zsh"), "ls")),
            ["/bin/zsh", "-c", "ls"]
        );
        assert_eq!(
            s(&shell_argv(OsStr::new("pwsh"), "Get-ChildItem")),
            ["pwsh", "-NoProfile", "-Command", "Get-ChildItem"]
        );
        assert_eq!(
            s(&shell_argv(
                OsStr::new(r"C:\Windows\System32\WindowsPowerShell\v1.0\PowerShell.exe"),
                "dir"
            ))[1..],
            ["-NoProfile", "-Command", "dir"]
        );
        assert_eq!(
            s(&shell_argv(OsStr::new("cmd.exe"), "dir"))[1..],
            ["/C", "dir"]
        );
    }

    #[test]
    fn the_default_shell_prefers_shell_then_pwsh() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(
            default_shell(Some("/bin/fish".into()), None, true),
            "/bin/fish"
        );
        assert_eq!(default_shell(Some("".into()), None, false), "/bin/sh");
        assert_eq!(
            default_shell(None, Some(d.path().into()), true),
            "powershell"
        );
        std::fs::write(d.path().join("pwsh.exe"), "").unwrap();
        assert_eq!(default_shell(None, Some(d.path().into()), true), "pwsh");
    }

    /// The panel's shell is not started from one, see `shellpane::pty`.
    #[cfg(unix)]
    #[test]
    fn a_pwsh_in_a_relative_folder_of_the_path_does_not_count() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("pwsh"), "").unwrap();
        let depth = std::env::current_dir().unwrap().components().count() - 1;
        let relative = "../".repeat(depth) + d.path().to_str().unwrap().trim_start_matches('/');
        assert!(std::path::Path::new(&relative).join("pwsh").is_file());
        assert_eq!(
            default_shell(None, Some(relative.into()), true),
            "powershell"
        );
    }
}

/// `D:` alone means the drive's current folder to Windows; hdir has none,
/// so it is that drive's root (`D:\\`). Anything else is unchanged.
pub fn drive_root(p: &Path, windows: bool) -> PathBuf {
    let s = p.as_os_str().to_string_lossy();
    let b = s.as_bytes();
    if windows && b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        return PathBuf::from(format!("{s}\\"));
    }
    p.to_path_buf()
}

#[cfg(test)]
mod drive_tests {
    use super::*;

    #[test]
    fn a_bare_drive_letter_is_its_root_on_windows_only() {
        assert_eq!(drive_root(Path::new("d:"), true), PathBuf::from("d:\\"));
        assert_eq!(drive_root(Path::new("D:"), false), PathBuf::from("D:"));
        for p in ["D:\\x", "DD:", "1:", "x"] {
            assert_eq!(drive_root(Path::new(p), true), PathBuf::from(p));
        }
    }

    #[test]
    fn cd_errors_in_english() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let cwd = Path::new("/");
            assert_eq!(
                resolve_cd(cwd, &CdTarget::Home, None, None).unwrap_err(),
                "Home directory unknown"
            );
            assert_eq!(
                resolve_cd(cwd, &CdTarget::Prev, None, None).unwrap_err(),
                "No previous directory"
            );
        });
    }

    #[test]
    fn alias202_canonical_dir_finds_the_folder_that_was_typed() {
        let d = crate::testutil::AliasDir::look_alikes();
        for (name, inner) in [("foo", "in_foo"), ("foo.", "in_dot"), ("foo ", "in_space")] {
            let got = canonical_dir(&d.root().join(name)).unwrap();
            let kids: Vec<String> = std::fs::read_dir(&got)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert_eq!(kids, [inner], "{name:?} -> {got:?}");
        }
        assert!(canonical_dir(&d.root().join("nope.")).is_err());
    }
}

#[cfg(test)]
mod reach_tests {
    use super::*;
    use crate::platform::same_dir;

    fn base() -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let b = crate::platform::canonicalize(d.path()).unwrap();
        (d, b)
    }

    #[test]
    fn reach_a_folder_is_the_folder() {
        let (_d, b) = base();
        std::fs::create_dir(b.join("sub dir")).unwrap();
        match reach(&b, Path::new("sub dir")).unwrap() {
            Reached::Dir(d) => assert!(same_dir(&d, &b.join("sub dir"))),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn reach_a_file_gives_its_folder_and_name() {
        let (_d, b) = base();
        std::fs::create_dir(b.join("a")).unwrap();
        std::fs::write(b.join("a").join("한글 '파일.txt"), "x").unwrap();
        let want = OsString::from("한글 '파일.txt");
        for p in [
            b.join("a").join(&want),
            PathBuf::from("a").join(&want),
            PathBuf::from("a/../a").join(&want),
        ] {
            match reach(&b, &p).unwrap() {
                Reached::Entry { dir, name } => {
                    assert!(same_dir(&dir, &b.join("a")), "{p:?}");
                    assert_eq!(name, want);
                }
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn reach_a_missing_name_in_an_existing_folder_is_missing() {
        let (_d, b) = base();
        match reach(&b, Path::new("nope.txt")).unwrap() {
            Reached::Missing { dir, name, err } => {
                assert!(same_dir(&dir, &b));
                assert_eq!(name, OsString::from("nope.txt"));
                assert!(err.contains("nope.txt"), "{err}");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn reach_fails_when_the_parent_is_missing_or_there_is_no_name() {
        let (_d, b) = base();
        assert!(reach(&b, Path::new("no/such/file")).is_err());
        assert!(reach(&b, Path::new("missing/..")).is_err());
        // a file in the place of a folder
        std::fs::write(b.join("f"), "x").unwrap();
        assert!(reach(&b, Path::new("f/g")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn reach_a_symlink_to_a_file_stops_at_the_link_and_a_dangling_one_is_an_entry() {
        let (_d, b) = base();
        std::fs::write(b.join("real.txt"), "x").unwrap();
        std::os::unix::fs::symlink(b.join("real.txt"), b.join("ln")).unwrap();
        std::os::unix::fs::symlink(b.join("gone"), b.join("dangling")).unwrap();
        for n in ["ln", "dangling"] {
            match reach(&b, Path::new(n)).unwrap() {
                Reached::Entry { dir, name } => {
                    assert!(same_dir(&dir, &b));
                    assert_eq!(name, OsString::from(n));
                }
                other => panic!("{other:?}"),
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_path_without_a_full_root_is_taken_from_the_folder_it_is_typed_in() {
        for (cwd, p, want) in [
            // the drive of the folder: from that folder, as in cmd
            (r"C:\w", "C:foo", r"C:\w\foo"),
            (r"C:\w", r"c:a\..\b.", r"C:\w\a\..\b."),
            (r"\\?\C:\w.", "C:a/b", r"\\?\C:\w.\a\b"),
            // another drive: hdir has no current folder there, so its root
            (r"C:\w", "D:foo", r"D:\foo"),
            (r"C:\w", r"D:..\foo ", r"D:\..\foo "),
            (r"\\srv\share\w", "D:foo", r"D:\foo"),
            // no drive: the one of the folder, not the one hdir started on
            (r"D:\w", r"\foo.", r"D:\foo."),
            (r"D:\w", "/a/b", r"D:\a\b"),
            (r"\\srv\share\w", r"\foo", r"\\srv\share\foo"),
            (r"D:\w", r"\", r"D:\"),
            // whole paths, and plain relative ones
            (r"C:\w", r"D:\x", r"D:\x"),
            (r"C:\w", r"\\srv\share\x", r"\\srv\share\x"),
            (r"C:\w", r"\\?\D:\x.", r"\\?\D:\x."),
            (r"C:\", "x", r"C:\x"),
            (r"C:\w", r"missing\..", r"C:\w\missing\.."),
        ] {
            let got = join_raw(Path::new(cwd), Path::new(p));
            assert_eq!(got.as_os_str(), want, "{p} in {cwd}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn reach_on_windows_finds_drive_relative_and_dotted_names() {
        let (_d, b) = base();
        let exact = |p: PathBuf| crate::platform::try_exact(&p).unwrap();
        std::fs::write(b.join("f.txt"), "x").unwrap();
        std::fs::write(exact(b.join("dot.")), "x").unwrap();
        std::fs::create_dir(exact(b.join("dir "))).unwrap();
        std::fs::write(exact(b.join("dir ")).join("in.txt"), "x").unwrap();
        let whole = b.to_string_lossy().into_owned();
        assert_eq!(&whole[1..3], ":\\", "a drive path: {whole}");
        let (drive, rooted) = whole.split_at(2);
        // (from the folder that holds them, so on the same drive)
        for (typed, name) in [
            (format!("{drive}f.txt"), "f.txt"),
            (format!("{drive}dot."), "dot."),
            (format!("{rooted}\\dot."), "dot."),
            (format!("{drive}dir /in.txt"), "in.txt"),
        ] {
            match reach(&b, Path::new(&typed)) {
                Ok(Reached::Entry { name: n, .. }) => assert_eq!(n, name, "{typed}"),
                other => panic!("{typed}: {other:?}"),
            }
        }
        for typed in [format!("{drive}dir "), format!("{rooted}\\dir ")] {
            assert!(
                matches!(reach(&b, Path::new(&typed)), Ok(Reached::Dir(_))),
                "{typed}"
            );
        }
        // inside a folder that has only an exact spelling
        match reach(&exact(b.join("dir ")), Path::new("./in.txt")).unwrap() {
            Reached::Entry { name, .. } => assert_eq!(name, "in.txt"),
            other => panic!("{other:?}"),
        }
        // not there: still the folder and the name
        let gone = reach(&b, Path::new(&format!("{drive}gone."))).unwrap();
        assert!(matches!(gone, Reached::Missing { name, .. } if name == "gone."));
    }

    #[cfg(windows)]
    #[test]
    fn reach_on_windows_takes_a_drive_relative_path_from_another_drive() {
        let (_d, b) = base();
        std::fs::write(b.join("f.txt"), "x").unwrap();
        let whole = b.to_string_lossy().into_owned();
        assert_eq!(&whole[1..3], ":\\", "a drive path: {whole}");
        // `C:Users\…` seen from a folder on another drive is taken from the
        // root of C. That folder is only text: its drive need not exist.
        let (drive, rooted) = whole.split_at(2);
        let other = if drive.eq_ignore_ascii_case("q:") {
            r"R:\w"
        } else {
            r"Q:\w"
        };
        let typed = format!("{drive}{}\\f.txt", &rooted[1..]);
        match reach(Path::new(other), Path::new(&typed)) {
            Ok(Reached::Entry { dir, name }) => {
                assert!(same_dir(&dir, &b), "{dir:?}");
                assert_eq!(name, OsString::from("f.txt"));
            }
            got => panic!("{typed}: {got:?}"),
        }
    }

    #[cfg(windows)]
    #[test]
    fn reach_on_windows_takes_drive_forms_and_slashes() {
        let (_d, b) = base();
        std::fs::write(b.join("f.txt"), "x").unwrap();
        let fwd = b.to_string_lossy().replace('\\', "/");
        match reach(Path::new("C:\\"), Path::new(&format!("{fwd}/f.txt"))).unwrap() {
            Reached::Entry { dir, name } => {
                assert!(same_dir(&dir, &b));
                assert_eq!(name, OsString::from("f.txt"));
            }
            other => panic!("{other:?}"),
        }
    }
}
