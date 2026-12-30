//! HDIR-429: `sudo -- <hdir> --delete-confirmed ARG...`, what a permanent
//! delete that lacked rights runs after the person agreed.
//!
//! As root, this process deletes only the very items of the first question
//! (the identities in its arguments), through [`crate::permdel`]. It reads no
//! config, writes no log or file, starts no thread and runs no program.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

#[cfg(unix)]
use crate::i18n::Lang;
use crate::permdel::Target;

/// The option, only ever the first argument.
pub const FLAG: &str = "--delete-confirmed";

/// What the delete job hands the app when items failed for lack of rights.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Denied {
    /// Those items, with the records of the first question.
    pub targets: Vec<Target>,
    /// A folder among them may be partly empty already.
    pub partly: bool,
    /// `sudo` was found.
    pub sudo: bool,
    /// The running program; `None` when its file is not there any more.
    pub exe: Option<PathBuf>,
    /// Another user could put something else in its place.
    pub shared: bool,
}

/// Exit code: not all of it was deleted. (1 is `sudo`'s own: it ran nothing.)
pub const SOME_LEFT: u8 = 10;
/// Exit code: refused as a whole, nothing touched.
pub const REFUSED: u8 = 11;

/// Whether root may be asked to delete it: it has a full record.
pub fn can_go(t: &Target) -> bool {
    #[cfg(unix)]
    {
        encode(t).is_some()
    }
    #[cfg(not(unix))]
    {
        let _ = t;
        false
    }
}

/// The command for the terminal:
/// `sudo -- <exe> --delete-confirmed LANGUAGE ARG...`. `None` when there is
/// nothing it could delete.
pub fn argv(exe: &Path, targets: &[Target]) -> Option<Vec<OsString>> {
    #[cfg(unix)]
    {
        let words: Option<Vec<String>> = targets.iter().map(encode).collect();
        let words = words.filter(|w| !w.is_empty())?;
        // root's environment may have another language, and no config is read
        let lang = match crate::i18n::lang() {
            Lang::Ko => "ko",
            Lang::En => "en",
        };
        let mut argv: Vec<OsString> = vec!["sudo".into(), "--".into(), exe.into()];
        argv.extend([FLAG.into(), lang.into()]);
        argv.extend(words.into_iter().map(OsString::from));
        Some(argv)
    }
    #[cfg(not(unix))]
    {
        let _ = (exe, targets);
        None
    }
}

/// Whether the command for `targets` is longer than every system takes.
pub fn too_long(exe: &Path, targets: &[Target]) -> bool {
    const MOST: usize = 100_000;
    argv(exe, targets).is_some_and(|a| a.iter().map(|w| w.len() + 1).sum::<usize>() > MOST)
}

/// Whether `sudo` is there, which file the running program is, and whether
/// another user could change that file. Looks at the disk: for a worker.
pub fn tools() -> (bool, Option<PathBuf>, bool) {
    let path = std::env::var_os("PATH");
    let sudo = crate::sysmon::on_path("sudo", path.as_deref(), cfg!(windows));
    // the whole path, links resolved: it runs from `/`
    let exe = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .ok()
        .filter(|p| p.is_file());
    #[cfg(unix)]
    let shared = exe.as_deref().is_some_and(open_to_others);
    #[cfg(not(unix))]
    let shared = false;
    (sudo, exe, shared)
}

/// What `main` does first: `Some(exit code)` when this process was started as
/// the delete. `args` are those after the program name.
pub fn from_args(args: impl IntoIterator<Item = OsString>) -> Option<u8> {
    #[cfg(unix)]
    {
        use std::io::Write;
        let mut args = args.into_iter();
        if args.next()? != FLAG {
            return None;
        }
        let Some((lang, words)) = language(args.collect()) else {
            let _ = writeln!(
                std::io::stdout(),
                "hdir: {FLAG} is hdir's own, for its sudo delete"
            );
            return Some(REFUSED);
        };
        crate::i18n::set_lang(lang);
        // a deep folder is emptied with one open folder per level
        crate::platform::raise_open_file_limit();
        let who = Who {
            // SAFETY: geteuid has no preconditions.
            euid: unsafe { libc::geteuid() },
            sudo_uid: std::env::var_os("SUDO_UID"),
            home_of: &crate::permdel::account_home_of,
        };
        Some(run(
            &words,
            &who,
            &crate::permdel::system_folders(),
            &crate::permdel::Probe::real(),
            &mut std::io::stdout(),
        ))
    }
    #[cfg(not(unix))]
    {
        let _ = args;
        None
    }
}

/// The language in front of the items, and the items.
#[cfg(unix)]
fn language(mut words: Vec<OsString>) -> Option<(Lang, Vec<OsString>)> {
    let lang = match words.first()?.to_str()? {
        "ko" => Lang::Ko,
        "en" => Lang::En,
        _ => return None,
    };
    words.remove(0);
    Some((lang, words))
}

#[cfg(unix)]
pub use unix::*;

#[cfg(unix)]
mod unix {
    use super::*;
    use crate::compare_view::sanitize;
    use crate::permdel::{FileId, Kind, Probe, Record};
    use std::io::Write;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::path::Component;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    /// Bytes as one ASCII word without `:`.
    fn escape(bytes: &[u8]) -> String {
        let mut out = String::new();
        for &b in bytes {
            if b.is_ascii_alphanumeric() || b"/._~-".contains(&b) {
                out.push(char::from(b));
            } else {
                out.push_str(&format!("%{b:02X}"));
            }
        }
        out
    }

    fn unescape(text: &str) -> Option<PathBuf> {
        let raw = text.as_bytes();
        let mut out = Vec::with_capacity(raw.len());
        let mut i = 0;
        while i < raw.len() {
            if raw[i] == b'%' {
                let hex = text.get(i + 1..i + 3)?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 3;
            } else {
                out.push(raw[i]);
                i += 1;
            }
        }
        (!out.contains(&0)).then(|| PathBuf::from(OsString::from_vec(out)))
    }

    /// Nanoseconds from 1970, before it as a negative number.
    fn nanos(t: SystemTime) -> Option<i128> {
        match t.duration_since(UNIX_EPOCH) {
            Ok(d) => i128::try_from(d.as_nanos()).ok(),
            Err(e) => i128::try_from(e.duration().as_nanos()).ok().map(|n| -n),
        }
    }

    fn time(nanos: i128) -> Option<SystemTime> {
        let n = nanos.unsigned_abs();
        let secs = u64::try_from(n / 1_000_000_000).ok()?;
        let d = Duration::new(secs, (n % 1_000_000_000) as u32);
        if nanos < 0 {
            UNIX_EPOCH.checked_sub(d)
        } else {
            UNIX_EPOCH.checked_add(d)
        }
    }

    /// The one spelling of a path that `decode` takes.
    fn tidy(p: &Path) -> PathBuf {
        p.components().collect()
    }

    /// One item as one argument:
    /// `1:kind:device:inode:created:parent:path`. `None` for an item that
    /// was not recorded as it was listed, or whose disk keeps no creation
    /// times: an inode number alone can come back on a newer file.
    pub fn encode(t: &Target) -> Option<String> {
        let r = t.record.as_ref().ok().filter(|_| !t.listing_stale)?;
        let kind = match t.kind {
            Kind::File => 'f',
            Kind::Dir => 'd',
            Kind::Link => 'l',
        };
        let created = nanos(r.created?)?;
        Some(format!(
            "1:{kind}:{}:{}:{created}:{}:{}",
            r.id.0,
            r.id.1,
            escape(tidy(&r.parent).as_os_str().as_bytes()),
            escape(tidy(&t.path).as_os_str().as_bytes()),
        ))
    }

    /// The item of an argument made by [`encode`], and of nothing else.
    pub fn decode(word: &[u8]) -> Option<Target> {
        let word = std::str::from_utf8(word).ok()?;
        let parts: Vec<&str> = word.split(':').collect();
        let [_, kind, dev, ino, created, parent, path] = parts[..] else {
            return None;
        };
        let kind = match kind {
            "f" => Kind::File,
            "d" => Kind::Dir,
            "l" => Kind::Link,
            _ => return None,
        };
        let created = Some(time(created.parse().ok()?)?);
        let (parent, path) = (unescape(parent)?, unescape(path)?);
        // an absolute path with a name, no `..`, and no other spelling of it
        // (`//`, `/./`, a `/` at the end)
        let plain = |p: &Path| {
            p.is_absolute()
                && !p.components().any(|c| matches!(c, Component::ParentDir))
                && p.components().collect::<PathBuf>().as_os_str() == p.as_os_str()
        };
        if !plain(&parent) || !plain(&path) || path.file_name().is_none() {
            return None;
        }
        let t = Target {
            path,
            kind,
            record: Ok(Record {
                id: FileId(dev.parse().ok()?, ino.parse().ok()?),
                parent,
                created,
            }),
            listing_stale: false,
        };
        // exactly the form `encode` writes: one spelling for each item
        (encode(&t)? == word).then_some(t)
    }

    /// Why nothing inside this place is deleted as root.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Inside {
        Kernel,
        Packages,
    }

    /// Whether `path` is inside a folder of the kernel or of the package
    /// manager (not `/usr/local`). Pure. `mac`: case is ignored and
    /// `/System` counts.
    pub fn inside_system(path: &Path, mac: bool) -> Option<Inside> {
        let names: Vec<String> = path
            .components()
            .filter_map(|c| match c {
                Component::Normal(n) => Some(n.to_string_lossy().into_owned()),
                _ => None,
            })
            .map(|n| if mac { n.to_lowercase() } else { n })
            .collect();
        if names.len() < 2 {
            return None;
        }
        match names[0].as_str() {
            "dev" | "proc" | "sys" => Some(Inside::Kernel),
            "usr" if names[1] == "local" => None,
            "usr" | "bin" | "sbin" | "lib" | "lib32" | "lib64" | "libx32" | "libexec" | "boot" => {
                Some(Inside::Packages)
            }
            "system" if mac => Some(Inside::Packages),
            _ => None,
        }
    }

    /// Whether `path` is where the home folder of a user is (another user's:
    /// the caller's and root's are protected as such). Pure.
    pub fn is_a_home(path: &Path, mac: bool) -> bool {
        let Some(up) = path.parent().and_then(Path::to_str) else {
            return false;
        };
        matches!(up, "/home" | "/var/home") || (mac && up.eq_ignore_ascii_case("/Users"))
    }

    /// Whether the folder at `path`, physically `at`, is the home its owner
    /// has in the account database, wherever that is. (Accounts of the
    /// system, below 500, have their data folders there.)
    fn home_of_its_owner(path: &Path, at: &Path, home_of: &dyn Fn(u32) -> Option<PathBuf>) -> bool {
        use std::os::unix::fs::MetadataExt;
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            return false;
        };
        (meta.uid() >= 500)
            .then(|| home_of(meta.uid()))
            .flatten()
            .is_some_and(|h| h == at || std::fs::canonicalize(&h).is_ok_and(|h| h == at))
    }

    /// Whether a user who is neither root nor `me` could change the file
    /// whose own (owner, group, mode) is the first of `chain`, or put
    /// another in its place: the others are the folders it is in. Group
    /// `None`: a list of rights names others too. `own_group`: the one only
    /// `me` is in. Pure.
    /// (The person's own programs could: they could change what the person
    /// types `sudo` into as well.)
    pub fn others_can_change(
        chain: &[(u32, Option<u32>, u32)],
        me: u32,
        own_group: Option<u32>,
        mac: bool,
    ) -> bool {
        chain.iter().enumerate().any(|(i, &(uid, gid, mode))| {
            // in a sticky folder nobody moves what is another's
            let sticky = i > 0 && mode & 0o1000 != 0;
            // root's, the administrators of a Mac, a group of one's own
            let trusted = gid.is_some_and(|g| g == 0 || (mac && g == 80) || Some(g) == own_group);
            (uid != 0 && uid != me)
                || (mode & 0o002 != 0 && !sticky)
                || (mode & 0o020 != 0 && !sticky && !trusted)
        })
    }

    /// Whether an access list of Linux is on `p`: the group bits of its mode
    /// are then the most that list gives to anyone it names.
    fn has_list(p: &Path) -> bool {
        #[cfg(target_os = "linux")]
        {
            let Ok(p) = std::ffi::CString::new(p.as_os_str().as_bytes()) else {
                return true;
            };
            // SAFETY: both names end in NUL; size 0 only asks for the size.
            let n = unsafe {
                libc::lgetxattr(
                    p.as_ptr(),
                    c"system.posix_acl_access".as_ptr(),
                    std::ptr::null_mut(),
                    0,
                )
            };
            n > 0
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = p;
            false
        }
    }

    /// [`others_can_change`] of the file at `exe`; what cannot be read counts.
    /// (Not seen: rights given by an access list of macOS.)
    pub fn open_to_others(exe: &Path) -> bool {
        use std::os::unix::fs::MetadataExt;
        let look = |p: &Path| {
            let m = std::fs::symlink_metadata(p)?;
            Ok((m.uid(), (!has_list(p)).then(|| m.gid()), m.mode()))
        };
        let chain: std::io::Result<Vec<_>> = exe.ancestors().map(look).collect();
        // SAFETY: getuid and getgid have no preconditions.
        let (me, group) = unsafe { (libc::getuid(), libc::getgid()) };
        // Linux gives a user a group of the same number, with nobody else
        let own = (group == me).then_some(group);
        chain.map_or(true, |c| {
            others_can_change(&c, me, own, cfg!(target_os = "macos"))
        })
    }

    impl Inside {
        fn message(self) -> String {
            match self {
                Inside::Kernel => crate::tr!(
                    "커널이 만드는 폴더 안은 지우지 않음",
                    "Refused: inside a folder of the kernel"
                ),
                Inside::Packages => crate::tr!(
                    "운영체제 파일은 패키지 관리자로 지우기",
                    "Refused: leave these to the package manager"
                ),
            }
        }
    }

    /// Who runs this.
    pub struct Who<'a> {
        pub euid: u32,
        /// `$SUDO_UID`.
        pub sudo_uid: Option<OsString>,
        /// The home folder of a user, from the account database.
        pub home_of: &'a dyn Fn(u32) -> Option<PathBuf>,
    }

    fn line(out: &mut dyn Write, text: &str) {
        // the terminal can be gone: that stops nothing
        let _ = writeln!(out, "{}", sanitize(text));
        let _ = out.flush();
    }

    /// The delete itself. Exit code: 0 all deleted, [`SOME_LEFT`] or
    /// [`REFUSED`].
    pub fn run(
        words: &[OsString],
        who: &Who<'_>,
        system: &[PathBuf],
        probe: &Probe<'_>,
        out: &mut dyn Write,
    ) -> u8 {
        let mut refuse = |why: String| {
            line(out, &format!("hdir: {why}"));
            REFUSED
        };
        if who.euid != 0 {
            return refuse(crate::tr!(
                "{FLAG}는 sudo로만 실행함",
                "{FLAG} only runs under sudo"
            ));
        }
        // the caller's home is protected like root's own
        let home = who
            .sudo_uid
            .as_deref()
            .and_then(|v| v.to_str())
            .filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|v| v.parse().ok())
            .and_then(|uid| (who.home_of)(uid));
        let Some(home) = home else {
            return refuse(crate::tr!(
                "sudo를 부른 사용자를 알 수 없어 아무것도 지우지 않음",
                "who called sudo is unknown: nothing was deleted"
            ));
        };
        let targets: Option<Vec<Target>> = words.iter().map(|w| decode(w.as_bytes())).collect();
        let Some(targets) = targets.filter(|t| !t.is_empty()) else {
            return refuse(crate::tr!(
                "알 수 없는 인자가 있어 아무것도 지우지 않음",
                "an argument is not understood: nothing was deleted"
            ));
        };
        let mac = cfg!(target_os = "macos");
        // judged where it is written and where it was recorded to be: the
        // delete itself refuses when the folder is not that one any more
        let held: Vec<(PathBuf, String)> = targets
            .iter()
            .filter_map(|t| {
                let rec = t.record.as_ref().ok()?;
                let at = rec.parent.join(t.path.file_name()?);
                if t.kind == Kind::Dir
                    && (is_a_home(&t.path, mac)
                        || is_a_home(&at, mac)
                        || home_of_its_owner(&t.path, &at, who.home_of))
                {
                    let why = crate::i18n::t(
                        "사용자의 홈 폴더는 지우지 않음",
                        "Refused: the home folder of a user",
                    );
                    return Some((t.path.clone(), why.into()));
                }
                let why = inside_system(&t.path, mac).or_else(|| inside_system(&at, mac))?;
                Some((t.path.clone(), why.message()))
            })
            .collect();
        let report = crate::permdel::run_all(
            &targets,
            Some(&home),
            system,
            &held,
            probe,
            &|| false,
            &mut |_, _| {},
            &mut |_| {},
            // said as it goes: a Ctrl+C leaves what is gone on the screen
            &mut |path, ended| {
                if ended == crate::permdel::Ended::Gone {
                    let path = path.display();
                    line(out, &crate::tr!("지움: {path}", "Deleted: {path}"));
                }
            },
            &mut |_| None,
        );
        for (path, why) in &report.failed {
            let kept = if report.denied.contains(path) {
                crate::i18n::t(
                    " · 운영체제가 막음 (root도 지울 수 없음)",
                    " · the system does not allow it, not even to root",
                )
            } else {
                ""
            };
            let path = path.display();
            line(
                out,
                &crate::tr!(
                    "못 지움: {path}: {why}{kept}",
                    "Not deleted: {path}: {why}{kept}"
                ),
            );
        }
        let (done, not) = (report.deleted.len(), report.failed.len());
        line(
            out,
            &crate::tr!(
                "{done}개 지움, {not}개 못 지움",
                "{done} deleted, {not} not deleted"
            ),
        );
        if not > 0 { SOME_LEFT } else { 0 }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::i18n::{Lang, with_lang};
    use crate::permdel::{Kind, Mounts, Probe, Record, record_of};
    use std::fs;
    use std::os::unix::ffi::OsStringExt;
    use std::time::{Duration, UNIX_EPOCH};
    use tempfile::{TempDir, tempdir};

    fn item(path: PathBuf, parent: &str) -> Target {
        Target {
            path,
            kind: Kind::File,
            record: Ok(Record {
                id: crate::permdel::FileId(16_777_234, 12_345),
                parent: parent.into(),
                created: Some(UNIX_EPOCH + Duration::new(1_727_000_000, 123_456_789)),
            }),
            listing_stale: false,
        }
    }

    fn raw(b: &[u8]) -> PathBuf {
        PathBuf::from(OsString::from_vec(b.to_vec()))
    }

    #[test]
    fn an_item_is_one_plain_word_and_comes_back_as_it_was() {
        let names: [&[u8]; 8] = [
            b"/w/a b.txt",
            "/w/한글 파일".as_bytes(),
            b"/w/line\nbreak",
            b"/w/100%:sure",
            b"/w/it's \"q\"",
            b"/w/\xff\xfe",
            b"/w/-rf",
            b"/w/$(x);`y`",
        ];
        for name in names {
            let mut t = item(raw(name), "/w");
            for (kind, created) in [
                (Kind::File, t.record.as_ref().unwrap().created),
                (Kind::Dir, Some(UNIX_EPOCH)),
                (Kind::Link, Some(UNIX_EPOCH - Duration::from_nanos(5))),
            ] {
                t.kind = kind;
                t.record.as_mut().unwrap().created = created;
                let word = encode(&t).unwrap();
                assert!(word.starts_with("1:"), "{word}");
                assert!(
                    word.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"/._~-%:".contains(&b)),
                    "{word}"
                );
                assert_eq!(decode(word.as_bytes()), Some(t.clone()), "{word}");
            }
        }
    }

    #[test]
    fn an_item_without_a_record_has_no_word() {
        let mut t = item("/w/a".into(), "/w");
        t.record = Err(None);
        assert_eq!(encode(&t), None);
        let mut t = item("/w/a".into(), "/w");
        t.listing_stale = true;
        assert_eq!(encode(&t), None);
        // an inode number alone is not enough for root
        let mut t = item("/w/a".into(), "/w");
        t.record.as_mut().unwrap().created = None;
        assert_eq!(encode(&t), None);
    }

    #[test]
    fn the_word_of_an_item() {
        let t = item("/w/a b".into(), "/w");
        assert_eq!(
            encode(&t).unwrap(),
            "1:f:16777234:12345:1727000000123456789:/w:/w/a%20b"
        );
    }

    #[test]
    fn any_other_form_is_refused() {
        for word in [
            "",
            "1:",
            "/w/a",
            "-rf",
            "--",
            "2:f:1:2:7:/w:/w/a",
            "1:x:1:2:7:/w:/w/a",
            "1:f:01:2:7:/w:/w/a",
            "1:f:+1:2:7:/w:/w/a",
            "1:f:1:-2:-:/w:/w/a",
            "1:f:1:2::/w:/w/a",
            "1:f:1:2:-:/w:/w/a",
            "1:f:1:2:-0:/w:/w/a",
            "1:f:1:2:999999999999999999999999999999999999999:/w:/w/a",
            "1:f:1:2:7:w:/w/a",
            "1:f:1:2:7:/w:w/a",
            "1:f:1:2:7:/w:",
            "1:f:1:2:7::/w/a",
            "1:f:1:2:7:/w:/",
            "1:f:1:2:7:/w:/w/..",
            "1:f:1:2:7:/w:/w//a",
            "1:f:1:2:7:/w:/w/./a",
            "1:f:1:2:7:/w:/w/a/",
            "1:f:1:2:7:/w:/w/a/.",
            "1:f:1:2:7:/w/:/w/a",
            "1:f:1:2:7://w:/w/a",
            "1:f:1:2:7:/w:/w/a ",
            "1:f:1:2:7:/w:/w/a%2",
            "1:f:1:2:7:/w:/w/a%zz",
            "1:f:1:2:7:/w:/w/a%2f",
            "1:f:1:2:7:/w:/w/%61",
            "1:f:1:2:7:/w:/w/a%00",
            "1:f:1:2:7:/w:/w/a:",
            "1:f:1:2:7:/w:/w/a\n",
        ] {
            assert_eq!(decode(word.as_bytes()), None, "{word:?}");
        }
        assert!(decode(b"1:f:1:2:7:/w:/w/a").is_some());
    }

    #[test]
    fn a_cut_word_is_refused_or_is_only_a_shorter_name() {
        let t = item("/w/dir/name".into(), "/w/dir");
        let word = encode(&t).unwrap();
        for n in 0..word.len() {
            if let Some(got) = decode(&word.as_bytes()[..n]) {
                // only the end of the last name can be missing: it is then
                // not the recorded item and the delete refuses it
                assert_eq!(got.record, t.record, "{n}");
                assert!(
                    t.path
                        .to_str()
                        .unwrap()
                        .starts_with(got.path.to_str().unwrap())
                );
            }
        }
    }

    #[test]
    fn nothing_inside_the_system_is_deleted_as_root() {
        // only decisions: none of these is handed to code that can delete
        for p in ["/dev/x", "/proc/1/x", "/sys/a/b"] {
            assert_eq!(
                inside_system(Path::new(p), false),
                Some(Inside::Kernel),
                "{p}"
            );
        }
        for p in [
            "/usr/bin/x",
            "/usr/lib/x/y",
            "/bin/x",
            "/sbin/x",
            "/lib/x",
            "/lib64/x",
            "/libexec/x",
            "/boot/vmlinuz",
        ] {
            assert_eq!(
                inside_system(Path::new(p), false),
                Some(Inside::Packages),
                "{p}"
            );
        }
        for p in ["/System/x", "/system/x", "/USR/bin/x", "/Bin/x"] {
            assert_eq!(
                inside_system(Path::new(p), true),
                Some(Inside::Packages),
                "{p}"
            );
        }
        for p in [
            "/etc/x",
            "/usr/local/bin/x",
            "/opt/x",
            "/var/log/x",
            "/run/x",
            "/srv/x",
            "/home/a/usr/bin",
            "/Library/x",
            "/libfoo/x",
            "/usr",
        ] {
            assert_eq!(inside_system(Path::new(p), false), None, "{p}");
            assert_eq!(inside_system(Path::new(p), true), None, "{p}");
        }
        assert_eq!(inside_system(Path::new("/System/x"), false), None);
    }

    /// A tempdir with `home`, `root-home` and `w/` holding a file and a folder.
    struct Fx {
        _t: TempDir,
        root: PathBuf,
    }

    impl Fx {
        fn new() -> Fx {
            let t = tempdir().unwrap();
            let root = t.path().canonicalize().unwrap();
            fs::create_dir(root.join("home")).unwrap();
            fs::create_dir(root.join("root-home")).unwrap();
            fs::create_dir_all(root.join("w/d/e")).unwrap();
            fs::write(root.join("w/a b.txt"), "x").unwrap();
            fs::write(root.join("w/d/e/f"), "x").unwrap();
            Fx { _t: t, root }
        }

        fn target(&self, name: &str) -> Target {
            let path = self.root.join(name);
            let meta = fs::symlink_metadata(&path).unwrap();
            Target {
                record: Ok(record_of(&path, &Probe::real()).unwrap()),
                kind: Kind::of_meta(&meta),
                path,
                listing_stale: false,
            }
        }

        fn word(&self, name: &str) -> OsString {
            encode(&self.target(name)).unwrap().into()
        }

        /// Run as root called by uid 501, whose home is `home`.
        fn run(&self, words: &[OsString]) -> (u8, String) {
            self.run_as(words, 0, Some("501"), &[])
        }

        fn run_as(
            &self,
            words: &[OsString],
            euid: u32,
            sudo_uid: Option<&str>,
            system: &[PathBuf],
        ) -> (u8, String) {
            let home = self.root.join("home");
            let home_of = |uid: u32| (uid == 501).then(|| home.clone());
            let who = Who {
                euid,
                sudo_uid: sudo_uid.map(OsString::from),
                home_of: &home_of,
            };
            let root_home = self.root.join("root-home");
            let probe = Probe {
                account_home: &|| Some(root_home.clone()),
                ..Probe::real()
            };
            let mut out = Vec::new();
            let code = with_lang(Lang::En, || run(words, &who, system, &probe, &mut out));
            (code, String::from_utf8(out).unwrap())
        }

        fn whole(&self) -> bool {
            self.root.join("w/a b.txt").exists() && self.root.join("w/d/e/f").exists()
        }
    }

    #[test]
    fn as_root_it_deletes_the_agreed_items_and_says_each() {
        let fx = Fx::new();
        let (code, out) = fx.run(&[fx.word("w/a b.txt"), fx.word("w/d")]);
        assert_eq!(code, 0, "{out}");
        assert!(!fx.root.join("w/a b.txt").exists() && !fx.root.join("w/d").exists());
        assert!(
            out.contains("Deleted: ") && out.contains("a b.txt"),
            "{out}"
        );
        assert!(
            out.trim_end().ends_with("2 deleted, 0 not deleted"),
            "{out}"
        );
    }

    #[test]
    fn without_root_or_a_known_caller_nothing_is_deleted() {
        let fx = Fx::new();
        let words = [fx.word("w/a b.txt"), fx.word("w/d")];
        for (euid, uid) in [
            (501, Some("501")),
            (0, None),
            (0, Some("")),
            (0, Some("x")),
            (0, Some("+501")),
            (0, Some("99")),
        ] {
            let (code, out) = fx.run_as(&words, euid, uid, &[]);
            assert_eq!(code, REFUSED, "{euid} {uid:?} {out}");
            assert_eq!(out.lines().count(), 1, "{out}");
            assert!(fx.whole(), "{euid} {uid:?}");
        }
    }

    #[test]
    fn one_bad_argument_refuses_all_of_them() {
        let fx = Fx::new();
        for bad in ["-rf", "", "1:f:1:2:7:/w:w/a"] {
            let (code, out) = fx.run(&[fx.word("w/a b.txt"), bad.into(), fx.word("w/d")]);
            assert_eq!(code, REFUSED, "{bad} {out}");
            assert!(fx.whole(), "{bad}");
        }
        assert_eq!(fx.run(&[]).0, REFUSED);
    }

    #[test]
    fn the_callers_home_and_roots_home_are_refused() {
        let fx = Fx::new();
        for home in ["home", "root-home"] {
            let (code, out) = fx.run(&[fx.word(home), fx.word("w/d")]);
            assert_eq!(code, SOME_LEFT, "{out}");
            assert!(out.contains("home folder"), "{out}");
            assert!(fx.root.join(home).exists() && fx.whole(), "{home}");
        }
    }

    #[test]
    fn a_folder_that_is_somebodys_home_is_one() {
        for home in ["/home/bob", "/var/home/bob"] {
            assert!(is_a_home(Path::new(home), false), "{home}");
        }
        assert!(is_a_home(Path::new("/Users/Bob"), true));
        assert!(!is_a_home(Path::new("/Users/bob"), false));
        for other in [
            "/home",
            "/home/bob/old",
            "/srv/home",
            "/var/log",
            "/w/home/bob",
        ] {
            assert!(!is_a_home(Path::new(other), true), "{other}");
        }
    }

    #[test]
    fn a_home_that_is_elsewhere_is_known_by_its_owner() {
        use std::os::unix::fs::MetadataExt;
        let fx = Fx::new();
        let d = fx.root.join("w/d");
        if fs::metadata(&d).unwrap().uid() < 500 {
            return;
        }
        let (home, theirs) = (fx.root.join("home"), d.clone());
        let home_of = |uid: u32| {
            Some(if uid == 77 {
                home.clone()
            } else {
                theirs.clone()
            })
        };
        let who = Who {
            euid: 0,
            sudo_uid: Some("77".into()),
            home_of: &home_of,
        };
        let mut out = Vec::new();
        let words = [fx.word("w/d")];
        let code = with_lang(Lang::En, || {
            run(&words, &who, &[], &Probe::real(), &mut out)
        });
        assert_eq!(code, SOME_LEFT);
        assert!(String::from_utf8_lossy(&out).contains("home folder of a user"));
        assert!(d.exists());
    }

    #[test]
    fn a_program_that_others_can_change_does_not_run_as_root() {
        let (own, roots) = ((501, 20, 0o755), (0, 0, 0o755));
        let open = |chain: &[(u32, u32, u32)], mac: bool| {
            let chain: Vec<_> = chain.iter().map(|&(u, g, m)| (u, Some(g), m)).collect();
            others_can_change(&chain, 501, (!mac).then_some(501), mac)
        };
        assert!(!open(&[roots, roots], true));
        assert!(!open(&[own, own, roots], true));
        // Homebrew's folders are the administrators'
        assert!(!open(&[(501, 80, 0o555), (501, 80, 0o775), roots], true));
        assert!(open(&[(501, 80, 0o555), (501, 80, 0o775), roots], false));
        // a group of one's own on Linux
        assert!(!open(&[(501, 501, 0o775), roots], false));
        assert!(others_can_change(
            &[(501, Some(501), 0o775)],
            501,
            None,
            false
        ));
        // an access list: its members are not known here
        let listed = |mode| others_can_change(&[(501, None, mode)], 501, Some(501), false);
        assert!(listed(0o775) && !listed(0o755));
        // another owner, everyone, a group of many, at any height
        for bad in [(502, 20, 0o755), (501, 20, 0o757), (501, 20, 0o775)] {
            assert!(open(&[bad, roots], true), "{bad:?}");
            assert!(open(&[own, bad, roots], true), "{bad:?}");
        }
        // /tmp: only the owner moves what is in it; a file has no such bit
        assert!(!open(&[own, (0, 0, 0o1777), roots], true));
        assert!(open(&[(501, 20, 0o1777), roots], true));
    }

    #[test]
    fn a_file_anybody_may_write_is_open_to_others() {
        use std::os::unix::fs::PermissionsExt;
        let fx = Fx::new();
        let f = fx.root.join("w/a b.txt");
        let mode = |p: &Path, m| fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();
        mode(&f, 0o600);
        mode(&fx.root.join("w"), 0o700);
        assert!(!open_to_others(&f));
        mode(&fx.root.join("w"), 0o777);
        assert!(open_to_others(&f), "its folder");
        mode(&fx.root.join("w"), 0o700);
        mode(&f, 0o666);
        assert!(open_to_others(&f));
        assert!(open_to_others(&fx.root.join("nothing here")));
    }

    #[test]
    fn the_language_comes_first_and_only_as_it_is_written() {
        let words = |w: &[&str]| w.iter().map(OsString::from).collect::<Vec<_>>();
        let (lang, rest) = language(words(&["en", "1:x"])).unwrap();
        assert_eq!((lang, rest), (Lang::En, words(&["1:x"])));
        assert_eq!(language(words(&["ko"])).unwrap().0, Lang::Ko);
        for bad in [&[][..], &["1:x"], &["EN"], &["fr", "1:x"]] {
            assert!(language(words(bad)).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn a_command_line_has_an_end() {
        let one = item(raw(&[b"/w/".as_slice(), &[b'a'; 200]].concat()), "/w");
        let many = vec![one; 1000];
        assert!(!too_long(Path::new("/hdir"), &many[..100]));
        assert!(too_long(Path::new("/hdir"), &many));
    }

    #[test]
    fn a_system_folder_is_refused() {
        let fx = Fx::new();
        let system = [fx.root.join("w/d")];
        let (code, out) = fx.run_as(&[fx.word("w/d")], 0, Some("501"), &system);
        assert_eq!(code, SOME_LEFT, "{out}");
        assert!(fx.whole());
    }

    #[test]
    fn a_changed_item_and_a_swapped_parent_are_left_alone() {
        let fx = Fx::new();
        let word = fx.word("w/a b.txt");
        fs::rename(fx.root.join("w/a b.txt"), fx.root.join("w/old")).unwrap();
        fs::write(fx.root.join("w/a b.txt"), "new").unwrap();
        let (code, out) = fx.run(&[word]);
        assert_eq!(code, SOME_LEFT, "{out}");
        assert_eq!(
            fs::read_to_string(fx.root.join("w/a b.txt")).unwrap(),
            "new"
        );

        let fx = Fx::new();
        let word = fx.word("w/d/e/f");
        fs::create_dir(fx.root.join("other")).unwrap();
        fs::write(fx.root.join("other/f"), "keep").unwrap();
        fs::rename(fx.root.join("w/d/e"), fx.root.join("w/d/e2")).unwrap();
        std::os::unix::fs::symlink(fx.root.join("other"), fx.root.join("w/d/e")).unwrap();
        let (code, out) = fx.run(&[word]);
        assert_eq!(code, SOME_LEFT, "{out}");
        assert!(fx.root.join("other/f").exists() && fx.root.join("w/d/e2/f").exists());
    }

    #[test]
    fn what_the_system_keeps_even_from_root_is_said() {
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        use std::os::unix::fs::PermissionsExt;
        let fx = Fx::new();
        let word = fx.word("w/d/e/f");
        let e = fx.root.join("w/d/e");
        fs::set_permissions(&e, fs::Permissions::from_mode(0o500)).unwrap();
        let (code, out) = fx.run(&[word]);
        fs::set_permissions(&e, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(code, SOME_LEFT, "{out}");
        assert!(out.contains("the system does not allow it"), "{out}");
    }

    #[test]
    fn names_are_printed_without_control_characters() {
        let fx = Fx::new();
        fs::write(fx.root.join("w/a\x1b[2Jb"), "x").unwrap();
        let (code, out) = fx.run(&[fx.word("w/a\x1b[2Jb")]);
        assert_eq!(code, 0, "{out}");
        assert!(!out.contains('\x1b'), "{out:?}");
    }

    #[test]
    fn a_mount_refusal_is_not_left_out() {
        let fx = Fx::new();
        let words = [fx.word("w/d")];
        let table = Mounts::Table(vec![crate::permdel::path_bytes(&fx.root.join("w/d/e"))]);
        let home = fx.root.join("home");
        let home_of = |_| Some(home.clone());
        let who = Who {
            euid: 0,
            sudo_uid: Some("501".into()),
            home_of: &home_of,
        };
        let probe = Probe {
            mounts: &|| table.clone(),
            account_home: &|| Some(home.clone()),
            ..Probe::real()
        };
        let mut out = Vec::new();
        assert_eq!(run(&words, &who, &[], &probe, &mut out), SOME_LEFT);
        assert!(fx.whole());
    }

    #[test]
    fn only_a_first_argument_that_is_the_option_is_the_delete() {
        // (never called with the option here: it would act on this process)
        for args in [
            &[][..],
            &["/w"],
            &["--help"],
            &["/w", FLAG],
            &["--delete-confirmed=x"],
        ] {
            assert_eq!(from_args(args.iter().map(OsString::from)), None, "{args:?}");
        }
    }

    #[test]
    fn the_command_runs_hdir_with_one_word_per_item() {
        let t = [item("/w/a b".into(), "/w"), item("/w/-c".into(), "/w")];
        let got = with_lang(Lang::Ko, || super::argv(Path::new("/o p/hdir"), &t)).unwrap();
        let want = [
            "sudo",
            "--",
            "/o p/hdir",
            "--delete-confirmed",
            "ko",
            "1:f:16777234:12345:1727000000123456789:/w:/w/a%20b",
            "1:f:16777234:12345:1727000000123456789:/w:/w/-c",
        ];
        assert_eq!(got, want.map(OsString::from));
        assert_eq!(super::argv(Path::new("/hdir"), &[]), None);
    }
}
