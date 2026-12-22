//! Ctrl+G, go to a typed path: cleaning what was typed or pasted. Pure; the
//! lookup of the path is [`crate::cmdline::reach`] (local) and
//! `remote_ops::resolve_goto` (a server).

use crate::cmdline::Reached;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// The texts to try for what was typed, best first, no two alike: the text
/// itself (less a pasted newline), then without the blanks round it, then
/// without one pair of quotes, then a `file://` URL decoded and, for a local
/// path on Unix, with the terminal's backslashes (`My\ File`) removed. A file
/// may really be named `My\ File` or `'draft'`, so the text as typed comes
/// first; the others are tried only when it names nothing. A server's names
/// say nothing about this machine: for it only the quotes come off.
pub fn candidates(input: &str, local: bool) -> Vec<String> {
    let lit = input.trim_end_matches(['\n', '\r']);
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let quoted = trimmed.len() >= 2
        && (trimmed.starts_with('\'') && trimmed.ends_with('\'')
            || trimmed.starts_with('"') && trimmed.ends_with('"'));
    let dequoted = if quoted {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    };
    let mut forms = vec![lit.to_string(), trimmed.to_string(), dequoted.to_string()];
    if local {
        match file_url(dequoted) {
            Some(path) => forms.push(path),
            None if cfg!(unix) && !quoted => forms.push(unescape(dequoted)),
            None => {}
        }
    }
    let mut out: Vec<String> = Vec::new();
    for f in forms {
        if !f.is_empty() && !out.contains(&f) {
            out.push(f);
        }
    }
    out
}

/// Where a typed path lands (see [`crate::cmdline::Reached`]), with the entry
/// named as the disk spells it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Landing {
    Dir(PathBuf),
    /// `hidden`: the panel would not list it unless hidden files are shown.
    Entry {
        dir: PathBuf,
        name: OsString,
        hidden: bool,
    },
    /// `err` is why the whole path is no folder (`cd` reports it).
    Missing {
        dir: PathBuf,
        name: OsString,
        err: String,
    },
}

/// [`crate::cmdline::reach`], and for a file its name as the disk spells it
/// and whether it is hidden. Reads the disk: run it off the UI thread.
pub fn land(cwd: &Path, path: &Path) -> Result<Landing, String> {
    landing(crate::cmdline::reach(cwd, path)?)
}

/// What [`land`] makes of the answer of [`crate::cmdline::reach`].
pub fn landing(reached: Reached) -> Result<Landing, String> {
    Ok(match reached {
        Reached::Dir(d) => Landing::Dir(d),
        Reached::Entry { dir, name } => entry_landing(dir, &name)?,
        Reached::Missing { dir, name, err } => Landing::Missing { dir, name, err },
    })
}

/// The file `name` of `dir` (it is there): the name as the disk spells it
/// and whether it is hidden. Reads the disk. An error when the name cannot
/// be spelled exactly (read under another spelling it could be another item).
pub fn entry_landing(dir: PathBuf, name: &OsStr) -> Result<Landing, String> {
    let name = on_disk_name(&dir, name)?;
    let exact = crate::platform::try_exact(&dir.join(&name))?;
    let hidden = std::fs::symlink_metadata(exact)
        .is_ok_and(|m| crate::panel::is_hidden(&name.to_string_lossy(), &m));
    Ok(Landing::Entry { dir, name, hidden })
}

/// What was typed, tried in the order of [`candidates`]: the first form that
/// names something wins; else the last form whose folder is there (a missing
/// name); else the last error. Reads the disk: run it off the UI thread.
pub fn land_typed(input: &str, cwd: &Path, home: Option<&Path>) -> Result<Landing, String> {
    let mut missing = None;
    let mut error = None;
    for form in candidates(input, true) {
        let landed = expand_home(&form, home).and_then(|p| land(cwd, &p));
        match landed {
            Ok(l @ Landing::Missing { .. }) => missing = Some(l),
            Ok(l) => return Ok(l),
            Err(e) => error = Some(e),
        }
    }
    match (missing, error) {
        (Some(l), _) => Ok(l),
        (None, Some(e)) => Err(e),
        (None, None) => Err(crate::i18n::t("경로가 비어 있음", "The path is empty").to_string()),
    }
}

/// The entry of `dir` that `name` means: the one spelled so; else, when the
/// disk ignores case, the one that differs in case only (when it is the only one).
/// An error when the typed name cannot be spelled exactly.
pub fn on_disk_name(dir: &Path, name: &OsStr) -> Result<OsString, String> {
    let stat = |n: &OsStr| {
        crate::platform::try_exact(&dir.join(n)).map(|p| std::fs::symlink_metadata(p).is_ok())
    };
    // not there as typed: nothing to fold, whatever the disk
    if !stat(name)? {
        return Ok(name.to_os_string());
    }
    // there as typed, and not under the other case: a disk that tells the
    // cases apart, so the typed name is the exact one (no listing needed)
    let flipped: String = name
        .to_string_lossy()
        .chars()
        .flat_map(|c| -> Vec<char> {
            if c.is_lowercase() {
                c.to_uppercase().collect()
            } else if c.is_uppercase() {
                c.to_lowercase().collect()
            } else {
                vec![c]
            }
        })
        .collect();
    if flipped.as_str() == name.to_string_lossy() || !stat(OsStr::new(&flipped))? {
        return Ok(name.to_os_string());
    }
    // a disk that ignores case (or one holding both spellings): list it
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Ok(name.to_os_string());
    };
    let want = name.to_string_lossy().to_lowercase();
    let (mut like, mut count) = (None, 0);
    for e in rd.flatten() {
        let n = e.file_name();
        if n == name {
            return Ok(n);
        }
        if n.to_string_lossy().to_lowercase() == want {
            like = Some(n);
            count += 1;
        }
    }
    Ok(match like {
        Some(n) if count == 1 => n,
        _ => name.to_os_string(),
    })
}

/// The path of a `file://` URL on this machine (no host, or `localhost`).
fn file_url(t: &str) -> Option<String> {
    let rest = t.get(..7).filter(|p| p.eq_ignore_ascii_case("file://"))?;
    let rest = &t[rest.len()..];
    let slash = rest.find('/')?;
    let host = &rest[..slash];
    if !(host.is_empty() || host.eq_ignore_ascii_case("localhost")) {
        return None;
    }
    let path = percent_decode(&rest[slash..]);
    // `/C:/x` is the drive path `C:/x`
    let b = path.as_bytes();
    if cfg!(windows) && b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' {
        return Some(path[1..].to_string());
    }
    Some(path)
}

/// `%XX` bytes decoded (as UTF-8); a bad escape stays as it is.
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2]))
        {
            out.push((h * 16 + l) as u8);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A backslash before a character that is no letter or digit (`\ `, `\(`,
/// `\'`) is the way a terminal writes that character: the backslash goes.
fn unescape(t: &str) -> String {
    let mut out = String::with_capacity(t.len());
    let mut chars = t.chars().peekable();
    while let Some(c) = chars.next() {
        match (c, chars.peek()) {
            ('\\', Some(&n)) if !n.is_alphanumeric() && n != '\\' => {
                out.push(n);
                chars.next();
            }
            _ => out.push(c),
        }
    }
    out
}

/// `~` and `~/x` (`~\x` on Windows) are the home folder; anything else is the
/// path as typed (relative ones stay relative).
pub fn expand_home(text: &str, home: Option<&Path>) -> Result<PathBuf, String> {
    if text.is_empty() {
        return Err(crate::i18n::t("경로가 비어 있음", "The path is empty").to_string());
    }
    let tail = if text == "~" {
        Some("")
    } else {
        text.strip_prefix("~/")
            .or_else(|| text.strip_prefix("~\\").filter(|_| cfg!(windows)))
    };
    let Some(tail) = tail else {
        return Ok(PathBuf::from(text));
    };
    let home = home.ok_or_else(|| {
        crate::i18n::t("홈 디렉터리를 알 수 없음", "Home directory unknown").to_string()
    })?;
    Ok(if tail.is_empty() {
        home.to_path_buf()
    } else {
        home.join(tail)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_text_as_typed_comes_first_then_the_cleaner_forms() {
        let c = |t: &str| candidates(t, true);
        assert_eq!(c("/a/b"), ["/a/b"]);
        // only a pasted newline goes from the literal form; blanks are kept
        assert_eq!(c("/a/b \n"), ["/a/b ", "/a/b"]);
        assert_eq!(c("/a/b\r\n"), ["/a/b"]);
        assert_eq!(c("  /a b/c\t"), ["  /a b/c\t", "/a b/c"]);
        assert_eq!(c("'/a b/c' "), ["'/a b/c' ", "'/a b/c'", "/a b/c"]);
        assert_eq!(c("\"it's\""), ["\"it's\"", "it's"]);
        assert_eq!(c("'draft'"), ["'draft'", "draft"]);
        assert_eq!(c("'abc"), ["'abc"]);
        assert_eq!(c("'a\""), ["'a\""]);
        assert_eq!(c("'한글 파일.txt'"), ["'한글 파일.txt'", "한글 파일.txt"]);
        assert_eq!(c("'/a b/c '"), ["'/a b/c '", "/a b/c "]);
    }

    #[test]
    fn nothing_typed_gives_no_candidates() {
        assert!(candidates("", true).is_empty());
        assert!(candidates("  \n", true).is_empty());
        assert!(candidates("\r\n", false).is_empty());
        // a pair of quotes round nothing is no path, but is a name as typed
        assert_eq!(candidates("''", true), ["''"]);
    }

    #[test]
    fn a_file_url_is_decoded_after_the_text_as_typed() {
        let c = |t: &str| candidates(t, true);
        assert_eq!(
            c("file:///tmp/a%20b/%ED%95%9C.txt"),
            ["file:///tmp/a%20b/%ED%95%9C.txt", "/tmp/a b/한.txt"]
        );
        assert_eq!(c("FILE://localhost/tmp/x")[1], "/tmp/x");
        assert_eq!(
            c("  'file:///tmp/x%27y' ")[2..],
            ["file:///tmp/x%27y", "/tmp/x'y"]
        );
        // a bad escape stays as typed; another host is not a path here
        assert_eq!(c("file:///tmp/100%")[1], "/tmp/100%");
        assert_eq!(c("file:///tmp/%zz")[1], "/tmp/%zz");
        assert_eq!(c("file://otherhost/tmp/x"), ["file://otherhost/tmp/x"]);
    }

    #[cfg(windows)]
    #[test]
    fn a_windows_file_url_drops_the_slash_before_the_drive() {
        assert!(
            candidates("file:///C:/Users/a%20b/x.txt", true)
                .contains(&"C:/Users/a b/x.txt".to_string())
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_terminal_drop_is_unescaped_only_after_the_text_as_typed() {
        let c = |t: &str| candidates(t, true);
        assert_eq!(
            c("/a/My\\ File\\ \\(1\\).txt "),
            [
                "/a/My\\ File\\ \\(1\\).txt ",
                "/a/My\\ File\\ \\(1\\).txt",
                "/a/My File (1).txt"
            ]
        );
        assert_eq!(c("/a/it\\'s"), ["/a/it\\'s", "/a/it's"]);
        assert_eq!(c("/a/a\\-b"), ["/a/a\\-b", "/a/a-b"]);
        // a letter after the backslash is part of the name
        assert_eq!(c("/a/b\\n"), ["/a/b\\n"]);
        // inside quotes nothing is unescaped
        assert_eq!(c("'/a/b\\ c'"), ["'/a/b\\ c'", "/a/b\\ c"]);
    }

    #[test]
    fn a_server_gets_the_text_as_typed_then_without_quotes_and_no_unescaping() {
        let c = |t: &str| candidates(t, false);
        assert_eq!(c("/a/My\\ File"), ["/a/My\\ File"]);
        assert_eq!(c("'draft'"), ["'draft'", "draft"]);
        assert_eq!(
            c("\"/srv/a b\"  \n"),
            ["\"/srv/a b\"  ", "\"/srv/a b\"", "/srv/a b"]
        );
        assert_eq!(c("file:///srv/x%20y"), ["file:///srv/x%20y"]);
    }

    #[test]
    fn tilde_is_home_and_tilde_slash_is_below_it() {
        let home = Path::new("/home/u");
        let e = |t: &str| expand_home(t, Some(home));
        assert_eq!(e("~"), Ok(PathBuf::from("/home/u")));
        assert_eq!(e("~/a b/c.txt"), Ok(home.join("a b/c.txt")));
        assert_eq!(e("~/"), Ok(PathBuf::from("/home/u")));
        assert_eq!(e("/abs"), Ok(PathBuf::from("/abs")));
        assert_eq!(e("rel/x"), Ok(PathBuf::from("rel/x")));
        // another user's home is not looked up; `~x` is a name
        assert_eq!(e("~x/y"), Ok(PathBuf::from("~x/y")));
    }

    #[test]
    fn tilde_without_a_known_home_is_an_error() {
        assert!(expand_home("~", None).is_err());
        assert!(expand_home("~/x", None).is_err());
        assert_eq!(expand_home("/x", None), Ok(PathBuf::from("/x")));
    }

    #[test]
    fn an_empty_path_is_an_error() {
        assert!(expand_home("", Some(Path::new("/h"))).is_err());
    }

    // ---- the disk ----

    fn tmp() -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let p = crate::platform::canonicalize(d.path()).unwrap();
        (d, p)
    }

    fn entry(l: Result<Landing, String>) -> (PathBuf, OsString, bool) {
        match l {
            Ok(Landing::Entry { dir, name, hidden }) => (dir, name, hidden),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_folder_lands_as_the_folder_and_a_file_as_its_name_with_the_hidden_flag() {
        let (_d, b) = tmp();
        std::fs::create_dir(b.join("sub")).unwrap();
        std::fs::write(b.join("sub/f.txt"), "x").unwrap();
        std::fs::write(b.join("sub/.h"), "x").unwrap();
        assert!(matches!(
            land_typed("sub", &b, None),
            Ok(Landing::Dir(d)) if crate::platform::same_dir(&d, &b.join("sub"))
        ));
        let (dir, name, hidden) = entry(land_typed("sub/f.txt", &b, None));
        assert!(crate::platform::same_dir(&dir, &b.join("sub")));
        assert_eq!((name, hidden), (OsString::from("f.txt"), false));
        let (_, name, hidden) = entry(land_typed("sub/.h", &b, None));
        assert_eq!((name, hidden), (OsString::from(".h"), true));
    }

    #[cfg(unix)]
    #[test]
    fn a_file_really_named_with_a_backslash_or_quotes_is_reached_as_typed() {
        let (_d, b) = tmp();
        for n in ["My\\ File", "'draft'", "a\\-b", "x "] {
            std::fs::write(b.join(n), "x").unwrap();
            // the cleaner name is another file: the typed one must win
            let plain = n
                .trim_matches('\'')
                .replace("\\", "")
                .trim_end()
                .to_string();
            std::fs::write(b.join(&plain), "y").unwrap();
            let typed = format!("{}/{n}", b.display());
            let (_, name, _) = entry(land_typed(&typed, &b, None));
            assert_eq!(name, OsString::from(n), "{n}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_cleaner_forms_are_used_when_the_text_as_typed_is_nothing() {
        let (_d, b) = tmp();
        std::fs::write(b.join("My File"), "x").unwrap();
        std::fs::write(b.join("draft"), "x").unwrap();
        std::fs::write(b.join("a-b"), "x").unwrap();
        for (typed, want) in [
            ("My\\ File", "My File"),
            ("'draft' ", "draft"),
            ("\"draft\"\n", "draft"),
            ("a\\-b", "a-b"),
            ("  draft  ", "draft"),
            ("My File \n", "My File"),
        ] {
            let (_, name, _) = entry(land_typed(typed, &b, None));
            assert_eq!(name, OsString::from(want), "{typed:?}");
        }
    }

    #[test]
    fn a_missing_name_lands_as_the_cleanest_form_and_a_missing_folder_is_an_error() {
        let (_d, b) = tmp();
        match land_typed("'nope.txt' ", &b, None) {
            Ok(Landing::Missing { dir, name, err }) => {
                assert!(crate::platform::same_dir(&dir, &b));
                assert_eq!(name, OsString::from("nope.txt"));
                assert!(err.contains("nope.txt"), "{err}");
            }
            other => panic!("{other:?}"),
        }
        assert!(land_typed("no/such/file", &b, None).is_err());
        assert!(land_typed("  ", &b, None).is_err());
        assert!(land_typed("~/x", &b, None).is_err(), "no home");
    }

    #[test]
    fn the_name_is_the_one_on_the_disk() {
        let (_d, b) = tmp();
        std::fs::write(b.join("readme.md"), "x").unwrap();
        std::fs::write(b.join("Other.TXT"), "x").unwrap();
        let on = |n: &str| on_disk_name(&b, OsStr::new(n)).unwrap();
        assert_eq!(on("readme.md"), OsString::from("readme.md"));
        assert_eq!(on("nothing"), OsString::from("nothing"));
        // does this disk ignore case?
        let blind = b.join("README.MD").exists();
        if blind {
            assert_eq!(on("README.MD"), OsString::from("readme.md"));
            assert_eq!(on("other.txt"), OsString::from("Other.TXT"));
            let (_, name, _) = entry(land_typed("README.MD", &b, None));
            assert_eq!(name, OsString::from("readme.md"));
        } else {
            // only an exact match counts
            assert_eq!(on("README.MD"), OsString::from("README.MD"));
            assert!(matches!(
                land_typed("README.MD", &b, None),
                Ok(Landing::Missing { .. })
            ));
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_exact_name_beats_one_that_differs_in_case_only() {
        let (_d, b) = tmp();
        std::fs::write(b.join("a.txt"), "x").unwrap();
        // (a disk that ignores case cannot hold both)
        if std::fs::write(b.join("A.TXT"), "x").is_ok() && b.join("a.txt").exists() {
            let n = std::fs::read_dir(&b).unwrap().count();
            if n == 2 {
                assert_eq!(
                    on_disk_name(&b, OsStr::new("a.txt")).unwrap(),
                    OsString::from("a.txt")
                );
                assert_eq!(
                    on_disk_name(&b, OsStr::new("A.TXT")).unwrap(),
                    OsString::from("A.TXT")
                );
                // two that differ in case only, none exact: leave it
                assert_eq!(
                    on_disk_name(&b, OsStr::new("A.txt")).unwrap(),
                    OsString::from("A.txt")
                );
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_name_ending_in_a_dot_is_looked_up_as_it_is_spelled() {
        let t = tempfile::tempdir().unwrap();
        // `Foo` is what Win32 makes of `foo.`: another file
        std::fs::write(t.path().join("Foo"), "x").unwrap();
        let dotted = crate::platform::try_exact(&t.path().join("Foo.")).unwrap();
        std::fs::write(&dotted, "x").unwrap();
        let hide = std::process::Command::new("attrib")
            .arg("+h")
            .arg(t.path().join("Foo"))
            .status();
        assert!(hide.unwrap().success());
        let l = super::entry_landing(t.path().to_path_buf(), std::ffi::OsStr::new("foo."));
        let l = l.unwrap();
        match l {
            super::Landing::Entry { name, hidden, .. } => {
                assert_eq!(name, "Foo.");
                assert!(!hidden, "the one without the dot is");
            }
            _ => panic!("not an entry"),
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_name_that_cannot_be_addressed_exactly_is_an_error_not_another_item() {
        // a device path has no exact spelling for `foo.`
        let dir = std::path::Path::new(r"\\.\hdir-none\x");
        let name = std::ffi::OsStr::new("foo.");
        assert!(crate::platform::try_exact(&dir.join(name)).is_err());
        assert!(super::on_disk_name(dir, name).is_err());
        assert!(super::entry_landing(dir.to_path_buf(), name).is_err());
    }
}
