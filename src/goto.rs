//! Ctrl+G, go to a typed path: cleaning what was typed or pasted. Pure; the
//! lookup of the path is [`crate::cmdline::reach`] (local) and
//! `remote_ops::resolve_goto` (a server).

use std::path::{Path, PathBuf};

/// What was typed, as a path text: surrounding blanks and a pasted newline
/// dropped, one pair of surrounding quotes taken off (what is inside is kept
/// as it is), a `file://` URL decoded and, on Unix, the backslashes a
/// terminal puts before a dropped file's odd characters (`My\ File`) removed.
pub fn clean(input: &str) -> String {
    let t = input.trim();
    let quoted = t.len() >= 2
        && (t.starts_with('\'') && t.ends_with('\'') || t.starts_with('"') && t.ends_with('"'));
    let t = if quoted { &t[1..t.len() - 1] } else { t };
    if let Some(path) = file_url(t) {
        return path;
    }
    if cfg!(unix) && !quoted {
        return unescape(t);
    }
    t.to_string()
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
    fn blanks_and_a_pasted_newline_around_the_path_go() {
        assert_eq!(clean("  /a/b \n"), "/a/b");
        assert_eq!(clean("/a/b\r\n"), "/a/b");
        assert_eq!(clean("\t/a b/c\t"), "/a b/c");
        assert_eq!(clean("   "), "");
    }

    #[test]
    fn one_pair_of_quotes_goes_and_the_inside_is_kept() {
        assert_eq!(clean("'/a b/c'"), "/a b/c");
        assert_eq!(clean("\"/a b/c\"  "), "/a b/c");
        assert_eq!(clean("'/a b/c '"), "/a b/c ");
        assert_eq!(clean("\"it's\""), "it's");
        assert_eq!(clean("'한글 파일.txt'"), "한글 파일.txt");
        // not a pair: left alone
        assert_eq!(clean("'abc"), "'abc");
        assert_eq!(clean("'"), "'");
        assert_eq!(clean("'a\""), "'a\"");
        assert_eq!(clean("''"), "");
    }

    #[test]
    fn a_file_url_is_percent_decoded() {
        assert_eq!(clean("file:///tmp/a%20b/%ED%95%9C.txt"), "/tmp/a b/한.txt");
        assert_eq!(clean("FILE://localhost/tmp/x"), "/tmp/x");
        assert_eq!(clean("  'file:///tmp/x%27y' "), "/tmp/x'y");
        // a bad escape stays as typed; another host is not a path here
        assert_eq!(clean("file:///tmp/100%"), "/tmp/100%");
        assert_eq!(clean("file:///tmp/%zz"), "/tmp/%zz");
        assert_eq!(clean("file://otherhost/tmp/x"), "file://otherhost/tmp/x");
    }

    #[cfg(windows)]
    #[test]
    fn a_windows_file_url_drops_the_slash_before_the_drive() {
        assert_eq!(clean("file:///C:/Users/a%20b/x.txt"), "C:/Users/a b/x.txt");
    }

    #[cfg(unix)]
    #[test]
    fn a_terminal_drop_backslashes_are_removed_on_unix() {
        assert_eq!(clean("/a/My\\ File\\ \\(1\\).txt "), "/a/My File (1).txt");
        assert_eq!(clean("/a/it\\'s"), "/a/it's");
        // a letter after the backslash is part of the name
        assert_eq!(clean("/a/b\\n"), "/a/b\\n");
        // inside quotes nothing is unescaped
        assert_eq!(clean("'/a/b\\ c'"), "/a/b\\ c");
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
}
