//! The properties of a server file, for the properties popup.
//!
//! One `sh -c` command ([`stat_cmd`]) prints every value joined with the
//! unit separator (0x1f, which a name can hold but never does): GNU `stat -c`
//! (Linux), BSD `stat -f` (macOS, FreeBSD), the link state, the MIME type
//! from `file` when the server has it and the link target. [`parse_stat`]
//! turns that output into [`Facts`]. Building and parsing are pure;
//! [`collect_remote`] runs the command and blocks: use it on a worker.

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::props::{Facts, Ident, Kind, LinkInfo, LinkState};
use crate::remote::RemoteOs;
use crate::session::RemoteSession;

/// Between two values of the output.
pub const SEP: u8 = 0x1f;

/// `stat` of GNU coreutils: tag, raw mode (hex), size, uid, gid, links,
/// inode, atime, mtime, ctime, birth. The user and group names are asked on
/// their own: a name may hold the separator.
const GNU_FMT: &str = "G${u}%f${u}%s${u}%u${u}%g${u}%h${u}%i${u}%X${u}%Y${u}%Z${u}%W";
/// The same values from BSD `stat` (the raw mode is octal).
const BSD_FMT: &str = "B${u}%p${u}%z${u}%u${u}%g${u}%l${u}%i${u}%a${u}%m${u}%c${u}%B";

/// The remote command that prints the properties of `path`.
///
/// It is `sh -c '<script>'`, so a fish or csh login shell does not read the
/// POSIX syntax; the path appears once, quoted, as `f=...`. Output (no
/// trailing newline): the stat values (see [`GNU_FMT`]), then the link state
/// (`ok`, `broken`, or empty when it is no link), the MIME type (empty when
/// there is no `file` or it is no plain file), the user and group names
/// (with any 0x1f taken out), then the link target (last, so that any byte
/// in it is safe). `stat` runs on the link itself.
pub fn stat_cmd(os: &RemoteOs, path: &[u8]) -> Vec<u8> {
    let gnu = format!("stat -c \"{GNU_FMT}\" -- \"$f\"");
    let bsd = format!("stat -f \"{BSD_FMT}\" -- \"$f\"");
    // a failing stat leaves its own message on stderr
    let get = match os {
        RemoteOs::Linux => format!("s=$({gnu}) || exit 1; "),
        RemoteOs::Bsd => format!("s=$({bsd}) || exit 1; "),
        RemoteOs::Other(_) => format!("s=$({gnu} 2>/dev/null) || s=$({bsd}) || exit 1; "),
    };
    let mut script = b"f=".to_vec();
    script.extend(crate::remote::sh_quote(path));
    script.extend(b"; u=$(printf '\\037'); ");
    script.extend(get.bytes());
    let names = |c: &str, u: &str, g: &str| {
        format!(
            "un=$(stat {c} {u} -- \"$f\" | tr -d '\\037'); gn=$(stat {c} {g} -- \"$f\" | tr -d '\\037'); "
        )
    };
    let gnu_names = names("-c", "%U", "%G");
    let bsd_names = names("-f", "%Su", "%Sg");
    script.extend(
        match os {
            RemoteOs::Linux => gnu_names,
            RemoteOs::Bsd => bsd_names,
            // the tag of the stat that answered says which
            RemoteOs::Other(_) => {
                format!(
                    "case $s in G*) {};; *) {};; esac; ",
                    gnu_names.trim_end().trim_end_matches(';'),
                    bsd_names.trim_end().trim_end_matches(';')
                )
            }
        }
        .bytes(),
    );
    script.extend(
        b"l=; t=; if [ -L \"$f\" ]; then t=$(readlink -- \"$f\"); \
if [ -e \"$f\" ]; then l=ok; else l=broken; fi; fi; \
m=; if [ -f \"$f\" ] && [ ! -L \"$f\" ] && command -v file >/dev/null 2>&1; then \
m=$(file -b --mime-type -- \"$f\" 2>/dev/null | head -n 1); fi; \
printf '%s%s%s%s%s%s%s%s%s%s%s' \"$s\" \"$u\" \"$l\" \"$u\" \"$m\" \"$u\" \"$un\" \"$u\" \"$gn\" \"$u\" \"$t\"",
    );
    let mut cmd = b"sh -c ".to_vec();
    cmd.extend(crate::remote::sh_quote(&script));
    cmd
}

fn text(f: &[u8]) -> String {
    String::from_utf8_lossy(f).into_owned()
}

fn number<T: std::str::FromStr>(f: &[u8]) -> Option<T> {
    std::str::from_utf8(f).ok()?.trim().parse().ok()
}

/// A time of the output; 0 and below ("unknown") are none.
fn moment(f: &[u8]) -> Option<SystemTime> {
    let secs: i64 = number(f)?;
    u64::try_from(secs)
        .ok()
        .filter(|s| *s > 0)
        .map(|s| UNIX_EPOCH + Duration::from_secs(s))
}

fn ident(name: &[u8], id: &[u8]) -> Ident {
    let name = text(name);
    Ident {
        // GNU stat says UNKNOWN for an id no account has
        name: (!name.is_empty() && name != "UNKNOWN").then_some(name),
        id: number(id),
    }
}

fn kind_of_mode(mode: u32) -> Kind {
    match mode & 0o170000 {
        0o100000 => Kind::File,
        0o040000 => Kind::Dir,
        0o120000 => Kind::Symlink,
        0o010000 => Kind::Fifo,
        0o140000 => Kind::Socket,
        0o060000 => Kind::BlockDev,
        0o020000 => Kind::CharDev,
        _ => Kind::Other,
    }
}

/// The last part of a server path (`/` for the root).
fn base_name(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return "/".to_string();
    }
    trimmed.rsplit('/').next().unwrap_or(trimmed).to_string()
}

fn unreadable() -> String {
    crate::tr!(
        "원격 응답을 해석할 수 없음",
        "Cannot parse the remote response"
    )
}

/// Facts from the output of [`stat_cmd`] for `path`.
pub fn parse_stat(path: &[u8], out: &[u8]) -> Result<Facts, String> {
    let f: Vec<&[u8]> = out.splitn(16, |&b| b == SEP).collect();
    if f.len() != 16 {
        return Err(unreadable());
    }
    let radix = match f[0] {
        b"G" => 16,
        b"B" => 8,
        _ => return Err(unreadable()),
    };
    let raw = std::str::from_utf8(f[1])
        .ok()
        .and_then(|t| u32::from_str_radix(t.trim(), radix).ok())
        .ok_or_else(unreadable)?;
    let kind = kind_of_mode(raw);
    let path_text = text(path);
    let link = (kind == Kind::Symlink).then(|| LinkInfo {
        target: (!f[15].is_empty()).then(|| text(f[15])),
        state: match f[11] {
            b"ok" => Some(LinkState::Ok),
            b"broken" => Some(LinkState::Broken),
            _ => None,
        },
        ..LinkInfo::default()
    });
    Ok(Facts {
        name: base_name(&path_text),
        path: Some(path_text),
        kind,
        size: if kind == Kind::Dir {
            None
        } else {
            number(f[2])
        },
        accessed: moment(f[7]),
        modified: moment(f[8]),
        changed: moment(f[9]),
        created: moment(f[10]),
        mode: Some(raw & 0o7777),
        owner: Some(ident(f[13], f[3])),
        group: Some(ident(f[14], f[4])),
        nlink: number(f[5]),
        inode: number(f[6]),
        link,
        mime: Some(text(f[12])).filter(|m| !m.is_empty()),
        ..Facts::default()
    })
}

/// Ask the server for the properties of `path` (blocking).
pub fn collect_remote(s: &RemoteSession, path: &Path) -> Result<Facts, String> {
    let bytes = crate::platform::remote_bytes(path.as_os_str());
    let out = s.exec(&stat_cmd(&s.os, &bytes)).map_err(|e| e.message())?;
    if out.code != Some(0) {
        return Err(crate::session::first_line(
            &out.stderr,
            &crate::tr!("종료 코드 {}", "exit code {}", out.code.unwrap_or(-1)),
        ));
    }
    parse_stat(&bytes, &out.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{Lang, with_lang};
    use crate::props::{Ident, Kind, LinkState};
    use std::time::{Duration, UNIX_EPOCH};

    fn join(parts: &[&str]) -> Vec<u8> {
        parts.join("\x1f").into_bytes()
    }

    /// The record: tag, 10 stat values, then link state, mime, user, group and
    /// the link target (`link` is state, mime, target).
    fn gnu(mode_hex: &str, link: &[&str]) -> Vec<u8> {
        let v = [
            "G", mode_hex, "1536", "1000", "1000", "2", "777", "100", "200", "300", "50", link[0],
            link[1], "choi", "users", link[2],
        ];
        join(&v)
    }

    fn unquote(q: &[u8]) -> Vec<u8> {
        // the inverse of sh_quote: one single-quoted word
        let s = String::from_utf8_lossy(q).into_owned();
        let inner = s.strip_prefix('\'').unwrap().strip_suffix('\'').unwrap();
        inner.replace("'\\''", "'").into_bytes()
    }

    fn script(cmd: &[u8]) -> String {
        let rest = cmd.strip_prefix(b"sh -c ").expect("sh -c ...");
        String::from_utf8(unquote(rest)).unwrap()
    }

    // ---- the command ----

    #[test]
    fn the_command_is_one_sh_c_word() {
        let cmd = stat_cmd(&RemoteOs::Linux, b"/srv/a b");
        assert!(cmd.starts_with(b"sh -c '"));
        assert!(cmd.ends_with(b"'"));
        // what the login shell sees is one quoted word: no bare newline or
        // semicolon outside the quotes
        let s = script(&cmd);
        assert!(s.contains("f='/srv/a b';"), "{s}");
    }

    #[test]
    fn a_path_with_quotes_newlines_and_hangul_is_escaped_twice() {
        let path = "/srv/it's \"a\"\n한글 $(x) `y`;".as_bytes();
        let cmd = stat_cmd(&RemoteOs::Linux, path);
        let s = script(&cmd);
        // inside the script the path is one quoted word again
        let q = crate::remote::sh_quote(path);
        let want = format!("f={};", String::from_utf8_lossy(&q));
        assert!(s.contains(&want), "{s}");
        // and the outer word holds no raw quote that could end it early
        let outer = &cmd[b"sh -c ".len()..];
        assert_eq!(unquote(outer), s.as_bytes());
    }

    #[test]
    fn linux_asks_gnu_stat_and_macos_bsd_stat() {
        let linux = script(&stat_cmd(&RemoteOs::Linux, b"/x"));
        assert!(linux.contains("stat -c "));
        assert!(!linux.contains("stat -f "));
        let bsd = script(&stat_cmd(&RemoteOs::Bsd, b"/x"));
        assert!(bsd.contains("stat -f "));
        assert!(!bsd.contains("stat -c "));
        let other = script(&stat_cmd(&RemoteOs::Other("SunOS".into()), b"/x"));
        let (g, b) = (
            other.find("stat -c ").unwrap(),
            other.find("stat -f ").unwrap(),
        );
        assert!(g < b, "GNU first, BSD as the fallback");
    }

    #[test]
    fn the_stat_never_follows_a_link_and_reads_the_path_after_dashes() {
        for os in [RemoteOs::Linux, RemoteOs::Bsd] {
            let s = script(&stat_cmd(&os, b"/x"));
            assert!(s.contains(" -- \"$f\""), "{s}");
            assert!(!s.contains("stat -L"), "{s}");
        }
    }

    #[test]
    fn mime_comes_from_file_only_when_it_exists_and_for_plain_files() {
        let s = script(&stat_cmd(&RemoteOs::Linux, b"/x"));
        assert!(s.contains("command -v file"));
        assert!(s.contains("file -b --mime-type -- \"$f\""));
        assert!(s.contains("[ -f \"$f\" ]"));
    }

    // ---- the parser ----

    #[test]
    fn gnu_output_fills_the_facts() {
        let f = parse_stat(b"/srv/data/a b.txt", &gnu("81a4", &["", "text/plain", ""])).unwrap();
        assert_eq!(f.name, "a b.txt");
        assert_eq!(f.path.as_deref(), Some("/srv/data/a b.txt"));
        assert_eq!(f.kind, Kind::File);
        assert_eq!(f.mode, Some(0o644));
        assert_eq!(f.size, Some(1536));
        assert_eq!(
            f.owner,
            Some(Ident {
                name: Some("choi".into()),
                id: Some(1000)
            })
        );
        assert_eq!(
            f.group,
            Some(Ident {
                name: Some("users".into()),
                id: Some(1000)
            })
        );
        assert_eq!(f.nlink, Some(2));
        assert_eq!(f.inode, Some(777));
        assert_eq!(f.accessed, Some(UNIX_EPOCH + Duration::from_secs(100)));
        assert_eq!(f.modified, Some(UNIX_EPOCH + Duration::from_secs(200)));
        assert_eq!(f.changed, Some(UNIX_EPOCH + Duration::from_secs(300)));
        assert_eq!(f.created, Some(UNIX_EPOCH + Duration::from_secs(50)));
        assert_eq!(f.mime.as_deref(), Some("text/plain"));
        assert_eq!(f.link, None);
    }

    #[test]
    fn bsd_output_uses_an_octal_mode() {
        let out = join(&[
            "B",
            "100755",
            "42",
            "501",
            "20",
            "1",
            "99",
            "10",
            "20",
            "30",
            "5",
            "",
            "application/x-sh",
            "choi",
            "staff",
            "",
        ]);
        let f = parse_stat(b"/Users/choi/run.sh", &out).unwrap();
        assert_eq!(f.kind, Kind::File);
        assert_eq!(f.mode, Some(0o755));
        assert_eq!(f.size, Some(42));
        assert_eq!(f.created, Some(UNIX_EPOCH + Duration::from_secs(5)));
        assert_eq!(f.group.unwrap().name.as_deref(), Some("staff"));
    }

    #[test]
    fn the_file_type_comes_from_the_mode_bits() {
        let cases = [
            ("41ed", Kind::Dir),
            ("a1ff", Kind::Symlink),
            ("1180", Kind::Fifo),
            ("c1ff", Kind::Socket),
            ("61b0", Kind::BlockDev),
            ("21b6", Kind::CharDev),
            ("81a4", Kind::File),
            ("0", Kind::Other),
        ];
        for (hex, kind) in cases {
            let f = parse_stat(b"/x", &gnu(hex, &["", "", ""])).unwrap();
            assert_eq!(f.kind, kind, "{hex}");
        }
    }

    #[test]
    fn a_folder_has_no_size_and_setuid_bits_stay() {
        let d = parse_stat(b"/x", &gnu("41ed", &["", "", ""])).unwrap();
        assert_eq!(d.size, None);
        let s = parse_stat(b"/x", &gnu("89ed", &["", "", ""])).unwrap();
        assert_eq!(s.mode, Some(0o4755));
    }

    #[test]
    fn a_link_has_its_target_and_state_even_with_odd_characters() {
        let target = "../한글 'q' \"d\"\nnext\x1fline";
        let f = parse_stat(b"/srv/l", &gnu("a1ff", &["ok", "", target])).unwrap();
        let l = f.link.unwrap();
        assert_eq!(l.target.as_deref(), Some(target));
        assert_eq!(l.state, Some(LinkState::Ok));
        let b = parse_stat(b"/srv/l", &gnu("a1ff", &["broken", "", "gone"])).unwrap();
        assert_eq!(b.link.unwrap().state, Some(LinkState::Broken));
    }

    #[test]
    fn names_with_spaces_newlines_quotes_and_hangul_survive() {
        let v: Vec<&str> = vec![
            "G",
            "81a4",
            "1",
            "0",
            "0",
            "1",
            "1",
            "1",
            "1",
            "1",
            "0",
            "",
            "",
            "홍 길\n동",
            "it's \"g\"",
            "",
        ];
        let f = parse_stat("/srv/새 '폴더'\n/파일 \"x\".txt".as_bytes(), &join(&v)).unwrap();
        assert_eq!(f.name, "파일 \"x\".txt");
        assert_eq!(f.owner.unwrap().name.as_deref(), Some("홍 길\n동"));
        assert_eq!(f.group.unwrap().name.as_deref(), Some("it's \"g\""));
    }

    #[test]
    fn unknown_names_and_times_are_not_shown() {
        let out = join(&[
            "G", "81a4", "1", "1234", "5678", "1", "1", "0", "0", "0", "0", "", "", "UNKNOWN",
            "UNKNOWN", "",
        ]);
        let f = parse_stat(b"/x", &out).unwrap();
        assert_eq!(f.owner.unwrap().name, None);
        assert_eq!(f.group.unwrap().id, Some(5678));
        assert_eq!(
            (f.accessed, f.modified, f.created, f.changed),
            (None, None, None, None)
        );
    }

    #[test]
    fn a_missing_value_leaves_its_row_out_and_garbage_is_an_error() {
        let out = join(&[
            "G", "81a4", "?", "x", "y", "?", "?", "?", "?", "?", "?", "", "", "u", "g", "",
        ]);
        let f = parse_stat(b"/x", &out).unwrap();
        assert_eq!(
            (f.size, f.nlink, f.inode, f.modified),
            (None, None, None, None)
        );
        assert!(parse_stat(b"/x", b"").is_err());
        assert!(parse_stat(b"/x", b"G\x1f81a4").is_err());
        assert!(parse_stat(b"/x", &join(&["Z"; 16])).is_err());
        assert!(
            parse_stat(
                b"/x",
                &join(&[
                    "G", "zz", "1", "1", "1", "1", "1", "1", "1", "1", "1", "", "", "u", "g", ""
                ])
            )
            .is_err()
        );
    }

    #[test]
    fn the_root_and_a_trailing_slash_name_sensibly() {
        let root = parse_stat(b"/", &gnu("41ed", &["", "", ""])).unwrap();
        assert_eq!(root.name, "/");
        let dir = parse_stat(b"/srv/data/", &gnu("41ed", &["", "", ""])).unwrap();
        assert_eq!(dir.name, "data");
    }

    #[test]
    fn the_names_come_after_the_numbers_and_lose_the_separator_in_the_script() {
        for os in [RemoteOs::Linux, RemoteOs::Bsd] {
            let s = script(&stat_cmd(&os, b"/x"));
            // the names are asked on their own and cleaned of 0x1f, so one
            // cannot shift the fields that follow it
            assert!(s.contains("tr -d '\\037'"), "{s}");
            assert!(!s.contains("%U${u}") && !s.contains("%Su${u}"), "{s}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_user_name_with_the_separator_cannot_shift_the_fields() {
        let t = tempfile::tempdir().unwrap();
        let real = ["/usr/bin/stat", "/bin/stat"]
            .into_iter()
            .find(|p| Path::new(p).exists())
            .expect("a stat");
        // a `stat` whose names hold the separator
        let shim = t.path().join("stat");
        std::fs::write(
            &shim,
            format!(
                "#!/bin/sh\nfor a in \"$@\"; do case \"$a\" in %U|%Su|%G|%Sg) \
printf 'a\\037b'; exit 0;; esac; done\nexec {real} \"$@\"\n"
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
        let f = t.path().join("plain.txt");
        std::fs::write(&f, "hello").unwrap();
        let os = if cfg!(target_os = "macos") {
            RemoteOs::Bsd
        } else {
            RemoteOs::Linux
        };
        let cmd = stat_cmd(&os, std::os::unix::ffi::OsStrExt::as_bytes(f.as_os_str()));
        let path = format!(
            "{}:{}",
            t.path().display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(String::from_utf8(cmd).unwrap())
            .env("PATH", path)
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let facts = parse_stat(
            std::os::unix::ffi::OsStrExt::as_bytes(f.as_os_str()),
            &out.stdout,
        )
        .unwrap();
        assert_eq!(facts.owner.unwrap().name.as_deref(), Some("ab"));
        assert_eq!(facts.group.unwrap().name.as_deref(), Some("ab"));
        assert_eq!(facts.size, Some(5));
        assert_eq!(facts.mime.is_some(), facts.mime.as_deref() != Some(""));
    }

    #[cfg(unix)]
    #[test]
    fn the_script_for_an_unknown_os_is_valid_sh_and_works_here() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("a b.txt");
        std::fs::write(&f, "hello").unwrap();
        let cmd = stat_cmd(
            &RemoteOs::Other("SunOS".into()),
            std::os::unix::ffi::OsStrExt::as_bytes(f.as_os_str()),
        );
        for shell in ["sh", "dash"] {
            let out = std::process::Command::new(shell)
                .arg("-c")
                .arg(String::from_utf8(cmd.clone()).unwrap())
                .output();
            let Ok(out) = out else { continue }; // no such shell here
            assert_eq!(
                out.status.code(),
                Some(0),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            let facts = parse_stat(b"/x/a b.txt", &out.stdout).unwrap();
            assert_eq!(facts.size, Some(5));
            assert!(facts.owner.unwrap().name.is_some());
        }
    }

    // ---- really running the script here ----

    #[cfg(unix)]
    #[test]
    fn the_script_run_by_a_real_sh_gives_what_the_file_system_says() {
        use std::os::unix::fs::MetadataExt;
        let t = tempfile::tempdir().unwrap();
        let odd = t.path().join("it's a \"한글\" file\nname.txt");
        std::fs::write(&odd, "hello").unwrap();
        let os = if cfg!(target_os = "macos") {
            RemoteOs::Bsd
        } else {
            RemoteOs::Linux
        };
        let run = |p: &Path| {
            let cmd = stat_cmd(&os, std::os::unix::ffi::OsStrExt::as_bytes(p.as_os_str()));
            let argv = String::from_utf8(cmd).unwrap();
            let out = std::process::Command::new("sh")
                .arg("-c")
                .arg(&argv)
                .output()
                .unwrap();
            (out.status.code(), out.stdout, out.stderr)
        };
        let (code, stdout, _) = run(&odd);
        assert_eq!(code, Some(0));
        let f = parse_stat(
            std::os::unix::ffi::OsStrExt::as_bytes(odd.as_os_str()),
            &stdout,
        )
        .unwrap();
        let m = std::fs::symlink_metadata(&odd).unwrap();
        assert_eq!(f.name, "it's a \"한글\" file\nname.txt");
        assert_eq!(f.size, Some(5));
        assert_eq!(f.mode, Some(m.mode() & 0o7777));
        assert_eq!(f.inode, Some(m.ino()));
        assert_eq!(f.nlink, Some(m.nlink()));
        assert_eq!(f.owner.unwrap().id, Some(m.uid()));
        assert_eq!(f.kind, Kind::File);

        // a link: its own facts, target text and state
        let l = t.path().join("a link");
        std::os::unix::fs::symlink("it's gone", &l).unwrap();
        let (_, stdout, _) = run(&l);
        let lf = parse_stat(
            std::os::unix::ffi::OsStrExt::as_bytes(l.as_os_str()),
            &stdout,
        )
        .unwrap();
        assert_eq!(lf.kind, Kind::Symlink);
        let info = lf.link.unwrap();
        assert_eq!(info.target.as_deref(), Some("it's gone"));
        assert_eq!(info.state, Some(LinkState::Broken));

        // a missing file: a failure with a message on stderr
        let (code, stdout, stderr) = run(&t.path().join("nope"));
        assert_ne!(code, Some(0));
        assert!(stdout.is_empty());
        assert!(!stderr.is_empty());
    }

    #[test]
    fn labels_are_read_in_the_right_language() {
        with_lang(Lang::En, || {
            let f = parse_stat(b"/x", &gnu("81a4", &["", "text/plain", ""])).unwrap();
            let rows = crate::props::rows(&f, &|_| "T".into());
            assert!(
                rows.iter()
                    .any(|(l, v)| l == "MIME type" && v == "text/plain")
            );
        });
    }
}
