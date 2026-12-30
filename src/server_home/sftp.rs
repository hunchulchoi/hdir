//! The same files over SFTP (HDIR-543), for a server without `sh`: on
//! Windows hdir keeps them in the roaming application data of the login.

use super::{FILE_CAP, OUTPUT_CAP, Read, ServerHome, THEME_FILES, gather, table};
use crate::session::RemoteSession;
use crate::sftp::{Sftp, SftpError};
use crate::sftp_panel::{NotRead, open_file};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::Duration;

/// So many names of the `themes` folder are looked through.
const NAMES: usize = 1000;

/// [`super::read`] over SFTP, all of it within `limit`. Blocks: a worker only.
pub(super) fn read(s: &RemoteSession, limit: Duration) -> Result<ServerHome, String> {
    let windows = s.sftp_windows();
    let home = s.sftp_home();
    let home = home.strip_suffix(b"/").unwrap_or(home);
    let late = AtomicBool::new(false);
    let files = std::thread::scope(|scope| {
        let (_reading, over) = channel::<()>();
        // (without it each request still has its own limit)
        let _ = std::thread::Builder::new().spawn_scoped(scope, || {
            let over = over;
            if over.recv_timeout(limit) == Err(RecvTimeoutError::Timeout) {
                late.store(true, Ordering::SeqCst);
            }
        });
        s.with_sftp(|sftp| files(sftp, home, windows, &late))
    });
    let files = files.map_err(|e| match e {
        SftpError::Cancelled => crate::session::timeout_msg().to_string(),
        e => s.sftp_why(&e),
    })?;
    // (as for the answer of a shell: `~` opens nothing)
    let home = std::str::from_utf8(home).unwrap_or("~");
    Ok(gather(home, windows, files.into_iter()))
}

/// What is there of the files hdir keeps, for the login with this home.
fn files(
    sftp: &Sftp,
    home: &[u8],
    windows: bool,
    late: &AtomicBool,
) -> Result<Vec<(String, Read)>, SftpError> {
    let below: &[u8] = match windows {
        true => b"/AppData/Roaming/hdir",
        false => b"/.config/hdir",
    };
    let dir = [home, below].concat();
    match sftp.stat(&dir, late) {
        Ok(_) => {}
        Err(SftpError::NoSuchFile) => return Ok(Vec::new()),
        Err(SftpError::Denied) => return Ok(vec![("hdir".into(), Err(super::denied()))]),
        Err(e) => return Err(e),
    }
    let mut found = Vec::new();
    for name in ["config.toml", "favorites.toml", "visits.toml"] {
        let at = [&dir, &b"/"[..], name.as_bytes()].concat();
        if let Some(read) = one(sftp, &at, late)? {
            found.push((name.to_string(), read));
        }
    }
    // the folder of themes is for a theme that is named
    let config = found.iter().find(|(name, _)| name == "config.toml");
    let named = config
        .and_then(|(_, read)| std::str::from_utf8(read.as_ref().ok()?).ok())
        .and_then(|text| table(text).ok())
        .is_some_and(|config| config.contains_key("theme"));
    if !named {
        return Ok(found);
    }
    let themes = [&dir, &b"/themes"[..]].concat();
    let mut names: Vec<Vec<u8>> = match sftp.read_dir(&themes, NAMES, late) {
        Ok((list, _)) => list.into_iter().map(|e| e.name).collect(),
        // (a theme that is not found is told by its name)
        Err(SftpError::NoSuchFile | SftpError::Denied | SftpError::Failure { .. }) => Vec::new(),
        Err(e) => return Err(e),
    };
    names.retain(|n| {
        let theme = n.ends_with(b".toml") || n.ends_with(b".json");
        // (what Windows takes for a device could hang it)
        let plain = !windows || crate::fs_ops::windows_name_ok(&String::from_utf8_lossy(n));
        theme && plain && !n.starts_with(b".") && !n.iter().any(|b| b"/\\\0".contains(b))
    });
    // in the order in which the shell of another server names them
    names.sort_by_key(|n| (n.ends_with(b".json"), n.clone()));
    let mut taken = 0;
    for name in names.into_iter().take(THEME_FILES) {
        let at = [&themes, &b"/"[..], &name].concat();
        if let Some(read) = one(sftp, &at, late)? {
            taken += read.as_ref().map_or(0, Vec::len);
            found.push((format!("themes/{}", String::from_utf8_lossy(&name)), read));
        }
        if taken > OUTPUT_CAP {
            break;
        }
    }
    Ok(found)
}

/// A file as far as it may be long, and one byte more; `None`: no such file.
fn one(sftp: &Sftp, at: &[u8], late: &AtomicBool) -> Result<Option<Read>, SftpError> {
    let read = open_file(sftp, at, late).and_then(|file| {
        let mut bytes = Vec::new();
        file.copy(FILE_CAP as u64 + 1, &mut bytes, late)?;
        Ok(bytes)
    });
    Ok(Some(match read {
        Ok(bytes) => Ok(bytes),
        Err(NotRead::Missing | NotRead::Broken | NotRead::Folder | NotRead::Special) => {
            return Ok(None);
        }
        Err(NotRead::Sftp(SftpError::Denied)) => Err(super::denied()),
        Err(NotRead::Sftp(e @ SftpError::Failure { .. })) => Err(e.message()),
        Err(NotRead::Here(e)) => Err(e.to_string()),
        Err(NotRead::Sftp(e)) => return Err(e),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Mode;
    use crate::sftp_fake::{FakeFs, Node};
    use crate::testutil::{FakeCmd, ok, sftp_session};

    const AT: &str = "/C:/Users/me/AppData/Roaming/hdir";
    const LIMIT: Duration = Duration::from_secs(60);

    fn windows(files: &[(&str, &str)]) -> FakeFs {
        let nodes: Vec<(String, Node)> = files
            .iter()
            .map(|(name, text)| {
                let node = Node::File(text.as_bytes().to_vec());
                (format!("{AT}/{name}"), node)
            })
            .collect();
        let mut nodes: Vec<(&str, Node)> = nodes
            .iter()
            .map(|(at, node)| (at.as_str(), node.clone()))
            .collect();
        nodes.push(("/C:/Users/me/x", Node::Dir));
        FakeFs::new("/C:/Users/me", &nodes)
    }

    fn read_from(fs: &FakeFs, limit: Duration) -> Result<ServerHome, String> {
        read(&sftp_session(FakeCmd::new(|_| ok("")), fs), limit)
    }

    #[test]
    fn a_windows_server_has_them_in_its_application_data() {
        let fs = windows(&[
            (
                "config.toml",
                "[theme]\nclassic = \"mine\"\ndev = \"nord\"\n",
            ),
            (
                "favorites.toml",
                "[[entries]]\npath = 'C:\\일감'\nlabel = \"일\"\n[[entries]]\npath = '~\\x'\n\
                 [[entries]]\npath = '\\\\nas\\share'\n[[entries]]\npath = \"me@other:/x\"\n",
            ),
            (
                "visits.toml",
                "[[dirs]]\npath = 'D:\\'\nlast = 1\n[[dirs]]\npath = 'C:\\Users\\me'\nlast = 2\n",
            ),
            (
                "themes/a.toml",
                "name = \"mine\"\nbase = \"mdir\"\n[colors]\nbg = \"#010203\"\n",
            ),
            ("themes/readme.md", "x"),
            ("themes/NUL.toml", "x"),
        ]);
        let home = read_from(&fs, LIMIT).unwrap();
        assert_eq!(home.notes, Vec::<String>::new());
        // as the panel of the server names its folders
        let list: Vec<(&str, bool)> = home
            .favorites
            .iter()
            .map(|p| (p.path.as_str(), p.opens()))
            .collect();
        assert_eq!(
            list,
            [
                ("/C:/일감", true),
                ("/C:/Users/me/x", true),
                ("\\\\nas\\share", false),
                ("me@other:/x", false)
            ]
        );
        let recent: Vec<&str> = home.recent.iter().map(|p| p.path.as_str()).collect();
        assert_eq!(recent, ["/C:/Users/me", "/D:"]);
        assert_eq!(home.theme(Mode::Classic).unwrap().name, "mine");
        assert_eq!(home.theme(Mode::Dev).unwrap().name, "nord");
        let tree = fs.tree.lock().unwrap();
        assert!(
            tree.log
                .iter()
                .all(|(_, at)| !at.contains("readme") && !at.contains("NUL"))
        );
        // nothing is written, made, renamed or taken away
        let writes = |kind: &u8| matches!(kind, 6 | 9 | 10 | 13 | 14 | 15 | 18 | 20);
        assert!(!tree.log.iter().any(|(kind, _)| writes(kind)));
    }

    #[test]
    fn another_server_without_sh_has_them_below_its_home() {
        let fs = FakeFs::new(
            "/home/choi",
            &[(
                "/home/choi/.config/hdir/favorites.toml",
                Node::File(b"paths = [\"~/a\", \"C:\\\\b\"]\n".to_vec()),
            )],
        );
        let home = read_from(&fs, LIMIT).unwrap();
        let list: Vec<&str> = home.favorites.iter().map(|p| p.path.as_str()).collect();
        assert_eq!(list, ["/home/choi/a", "C:\\b"]);
        assert!(!home.favorites[1].opens());
        // no theme is named: its folder is not looked at
        let log = &fs.tree.lock().unwrap().log;
        assert!(log.iter().all(|(_, at)| !at.contains("themes")), "{log:?}");
    }

    #[test]
    fn what_is_not_there_or_not_allowed_leaves_the_rest() {
        assert_eq!(
            read_from(&windows(&[]), LIMIT).unwrap(),
            ServerHome::default()
        );
        let long = "#".repeat(FILE_CAP + 1);
        let fs = windows(&[
            ("config.toml", "lang = \"ko\"\n"),
            ("favorites.toml", &long),
            ("visits.toml", "[[dirs]]\npath = 'C:\\a'\nlast = 1\n"),
        ]);
        fs.tree
            .lock()
            .unwrap()
            .denied
            .push(format!("{AT}/config.toml"));
        let home = read_from(&fs, LIMIT).unwrap();
        assert_eq!(home.recent.len(), 1);
        assert_eq!(home.notes.len(), 2, "{:?}", home.notes);
        assert!(home.notes[0].contains("config.toml"));
        assert!(home.notes[1].contains("favorites.toml"));
        fs.tree.lock().unwrap().denied.push(AT.into());
        let home = read_from(&fs, LIMIT).unwrap();
        assert!(home.is_empty() && home.notes.len() == 1, "{:?}", home.notes);
    }

    #[test]
    fn no_more_theme_files_are_read_than_from_another_server() {
        let mut files = vec![(
            "config.toml".to_string(),
            "[theme]\nclassic = \"t39\"\ndev = \"t40\"\n",
        )];
        files.extend((0..60).map(|n| (format!("themes/t{n:02}.toml"), "base = \"dark\"\n")));
        let files: Vec<(&str, &str)> = files.iter().map(|(n, t)| (n.as_str(), *t)).collect();
        let home = read_from(&windows(&files), LIMIT).unwrap();
        assert_eq!(home.theme(Mode::Classic).unwrap().name, "t39");
        assert!(home.theme(Mode::Dev).is_none(), "the 41st file");
    }

    #[test]
    fn it_comes_to_an_end_in_time() {
        let files = windows(&[("config.toml", "lang = \"ko\"\n")]);
        // (the lock keeps the server from answering)
        let session = sftp_session(FakeCmd::new(|_| ok("")), &files);
        let held = files.tree.lock().unwrap();
        let begun = std::time::Instant::now();
        let why = read(&session, Duration::from_millis(50)).unwrap_err();
        drop(held);
        assert_eq!(why, crate::session::timeout_msg());
        // (each request has a longer limit of its own)
        assert!(begun.elapsed() < Duration::from_secs(30));
        assert!(session.is_alive(), "the panel goes on");
    }
}
