//! Copy / move when at least one side is a remote panel (M8).
//!
//! Routes (local to local stays in [`crate::fs_ops`]):
//! - local → remote, remote → local and server → server: a tar stream
//!   (`tar -c | ssh host tar -x`, or `ssh a tar -c | ssh b tar -x`), each ssh
//!   through its own session's ControlMaster. Links travel as links and are
//!   never followed, so nothing outside the selection can be read;
//! - two panels on the same server (one session, or two that lead to one
//!   machine: [`one_server`]): `cp -Rp` / a rename run on the server, nothing
//!   goes through this machine.
//!
//! Every item lands in a fresh private staging directory inside the
//! (physical, checked) destination (`.hdir-xfer.XXXXXX`) and is renamed into
//! place only once it arrived in full. So an interrupted transfer (Esc, lost
//! link, full disk) never touches an existing target, and an existing
//! symlink at the target is replaced as a link instead of being written
//! through. A name that was free when checked is placed without replacing
//! anything (a file appearing meanwhile is kept). Esc kills both ends of the
//! stream and the staging directory is removed.
//!
//! Refused:
//! - a destination where someone else could swap the staging dir (the same
//!   parent-by-parent check remote saves use);
//! - a conflict where either side is a directory (skipped): merging cannot
//!   be atomic;
//! - a folder sent into itself (compared by device and inode, unless the
//!   two sides report different boot ids: then they are two machines).
//!
//! A copied folder whose received entry count differs from the source's
//! (names differing only in case, merged) ends as partial, with a warning.
//!
//! A move deletes the source only when the copy is in place and the
//! source's whole tree (identity, size, nanosecond mtime / ctime of every
//! entry) is unchanged since before sending (so a file changed meanwhile,
//! or the same file reached through two connections, stays). Local sources
//! go to the trash; remote ones are first set aside in a private
//! `.hdir-del.*` dir, checked again there and deleted through
//! [`remote_ops::delete`] with its home / `/` protections. On one server a
//! move is a rename. Progress is per item, sized up front (`du -sk` on the
//! host, a walk locally).
//!
//! A server syncs ([`sync_cmd`]) once per batch: before received items
//! replace existing ones, and before the sources of a move are deleted.
//! A sync that fails keeps the old files and the sources. A server without
//! `sync` still replaces; sources that go to the trash are moved, those that
//! would be deleted for good stay. After Esc what has arrived is synced (30 s)
//! and put in place, and no source is deleted.
//!
//! What a server replaces must still be what the user agreed to (one that
//! cannot be identified is not replaced), and a moved source goes only if
//! what was placed is still there, by [`identity_cmd`] and by its ctime.
//! Without `mv -T` the replaced files stay in their stages until the renames
//! are synced.

use crate::job_window::Mark;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::durable::{self, Disk, Unflushed};
use crate::fs_ops::{
    ConflictAction, OpControl, OpOutcome, OpReport, Totals, flush_written, missed_warning,
};
use crate::job::JobKind;
use crate::platform::os_bytes;
use crate::remote::{RemoteOs, UNSAFE_DIR, exec_argv, safe_dirs_check, sh_quote};
use crate::remote_ops;
use crate::session::{CmdOutput, RemoteSession, SessionError, first_line};
use crate::trash::TrashBackend;

/// Exit codes of the remote helper commands.
pub const NOT_THERE: i32 = 43;
pub const IS_DIR: i32 = 44;
pub const IS_OTHER: i32 = 45;
/// [`place_cmd`]: the item is in place but the staging dir could not go.
pub const STAGE_LEFT: i32 = 46;
/// [`place_cmd`]: a real directory appeared at an approved target.
pub const DIR_APPEARED: i32 = 47;
/// [`place_cmd`]: something appeared at a target that was free.
pub const APPEARED: i32 = 48;
/// [`place_cmd`]: a free target, but no hard links to place a file safely.
pub const NO_SAFE_RENAME: i32 = 49;
/// [`place_cmd`]: something took an approved target's place while the old
/// item was set aside; both stay in the stage.
pub const ASIDE_LEFT: i32 = 50;

/// Name prefix of staging directories.
pub const STAGE_PREFIX: &str = ".hdir-xfer.";

/// Shown when the destination (or a parent) could be tampered with.
pub fn unsafe_msg() -> &'static str {
    crate::i18n::t(
        "다른 사용자가 바꿀 수 있는 폴더라 보내지 않음",
        "Not sent: a folder other users can change",
    )
}

fn special_msg() -> &'static str {
    crate::i18n::t("특수 파일은 옮기지 않음", "Special files are not moved")
}

fn appeared_msg() -> &'static str {
    crate::i18n::t(
        "대상에 같은 이름이 새로 생겨 건너뜀",
        "Skipped: the same name just appeared in the destination",
    )
}

/// Where one side of a transfer lives.
#[derive(Clone)]
pub enum Side {
    Local,
    Remote(Arc<RemoteSession>),
}

impl Side {
    pub(crate) fn session(&self) -> Option<&RemoteSession> {
        match self {
            Side::Local => None,
            Side::Remote(s) => Some(s),
        }
    }
}

pub struct TransferSpec {
    pub kind: JobKind,
    pub src: Side,
    pub src_dir: PathBuf,
    /// Plain child names of `src_dir`.
    pub names: Vec<OsString>,
    pub dst: Side,
    pub dest_dir: PathBuf,
    /// Where moved local sources go.
    pub trash: Arc<dyn TrashBackend>,
    /// Optional rsync transport settings (falls back to tar/scp when disabled or unavailable).
    pub rsync: crate::rsync::RsyncConfig,
}

/// What the transfer needs from the job worker beyond [`OpControl`].
pub trait TransferCtl: OpControl {
    fn started(&mut self, totals: Totals);
    fn cancel_flag(&self) -> &AtomicBool;
    /// For what goes to the trash. (Here: nobody watches.)
    fn finder(&self) -> &crate::trash::Watch {
        static NOBODY: std::sync::LazyLock<crate::trash::Watch> =
            std::sync::LazyLock::new(Default::default);
        &NOBODY
    }
}

// ---- command construction ----

fn cat(parts: &[&[u8]]) -> Vec<u8> {
    parts.concat()
}

/// What is at `path`, without following a final symlink: exit
/// [`NOT_THERE`], [`IS_DIR`] or [`IS_OTHER`] (file, symlink, special).
pub fn kind_cmd(path: &[u8]) -> Vec<u8> {
    let q = sh_quote(path);
    cat(&[
        b"if [ -L ",
        &q,
        b" ]; then exit 45; elif [ -d ",
        &q,
        b" ]; then exit 44; elif [ -e ",
        &q,
        b" ]; then exit 45; fi; exit 43",
    ])
}

/// Exit 0 when `path` is a directory (a symlink to one counts),
/// [`NOT_THERE`] when not.
pub fn is_dir_cmd(path: &[u8]) -> Vec<u8> {
    cat(&[
        b"if [ -d ",
        &sh_quote(path),
        b" ]; then exit 0; fi; exit 43",
    ])
}

fn word_list(names: &[&[u8]]) -> Vec<u8> {
    names
        .iter()
        .map(|n| sh_quote(n))
        .collect::<Vec<_>>()
        .join(&b' ')
}

/// For each of `names` in `dir`: its size in KiB, NUL-terminated. Only the
/// number before the first tab of `du` is kept, so a name with a newline
/// cannot shift the list.
pub fn scan_cmd(dir: &[u8], names: &[&[u8]]) -> Vec<u8> {
    cat(&[
        b"cd -- ",
        &sh_quote(dir),
        b" || exit 1; for f in ",
        &word_list(names),
        b"; do k=$(du -sk -- \"$f\" 2>/dev/null | head -n 1 | cut -f 1); \
          printf '%s\\0' \"${k:-0}\"; done",
    ])
}

/// For each of `names` in `dir`: `1` when it is a real folder (not a
/// link), else `0`, one character per name.
pub fn dirs_cmd(dir: &[u8], names: &[&[u8]]) -> Vec<u8> {
    cat(&[
        b"cd -- ",
        &sh_quote(dir),
        b" || exit 1; for f in ",
        &word_list(names),
        b"; do if [ -d \"./$f\" ] && [ ! -L \"./$f\" ]; then printf 1; else printf 0; fi; done",
    ])
}

/// [`dirs_cmd`] output as flags; `None` unless it has exactly `n`.
pub fn parse_dirs(stdout: &[u8], n: usize) -> Option<Vec<bool>> {
    let flags: Vec<bool> = stdout
        .iter()
        .take_while(|c| **c == b'0' || **c == b'1')
        .map(|c| *c == b'1')
        .collect();
    (flags.len() == n).then_some(flags)
}

/// Which names the destination already has as real folders: they are
/// always skipped (a folder is never overwritten or merged), so their
/// trees need no sizing. A check that fails is an error (not "no folder").
fn dest_dirs(spec: &TransferSpec) -> Result<Vec<bool>, String> {
    Ok(match &spec.dst {
        Side::Local => spec
            .names
            .iter()
            .map(|name| {
                std::fs::symlink_metadata(spec.dest_dir.join(name)).is_ok_and(|m| m.is_dir())
            })
            .collect(),
        Side::Remote(s) => {
            let names: Vec<Vec<u8>> = spec
                .names
                .iter()
                .map(|n| os_bytes(n).into_owned())
                .collect();
            let refs: Vec<&[u8]> = names.iter().map(Vec::as_slice).collect();
            let dir = b(&spec.dest_dir);
            // in as many commands as one ssh call can carry
            let mut flags = Vec::with_capacity(refs.len());
            for run in crate::remote::batches(&refs, |r| dirs_cmd(&dir, r)) {
                let got = s
                    .exec(&dirs_cmd(&dir, &run))
                    .ok()
                    .filter(|o| o.code == Some(0))
                    .and_then(|o| parse_dirs(&o.stdout, run.len()));
                let Some(got) = got else {
                    return Err(crate::tr!(
                        "원격 대상 폴더를 확인할 수 없음",
                        "Cannot check the remote destination"
                    ));
                };
                flags.extend(got);
            }
            flags
        }
    })
}

/// Bytes per name from [`scan_cmd`] output; `None` unless it holds exactly
/// `n` records (unknown sizes count as 0).
pub fn parse_scan(stdout: &[u8], n: usize) -> Option<Vec<u64>> {
    if n == 0 {
        return stdout.is_empty().then(Vec::new);
    }
    let body = stdout.strip_suffix(b"\0")?;
    let fields: Vec<&[u8]> = body.split(|&b| b == 0).collect();
    (fields.len() == n).then(|| {
        fields
            .iter()
            .map(|f| {
                std::str::from_utf8(f)
                    .ok()
                    .and_then(|t| t.trim().parse::<u64>().ok())
                    .map_or(0, |k| k.saturating_mul(1024))
            })
            .collect()
    })
}

/// Remote side of a transfer stream: a tar of `dir/name` on stdout. Links
/// are stored as links, never followed; `./` keeps a leading `-` from being
/// an option.
///
/// `id` is the `dev:inode` the folder had when the job started: right after
/// the `cd`, the folder now current must still be that one ([`SRC_MOVED`]
/// otherwise), and tar reads relative to it, so swapping the folder for a
/// link can never make it read elsewhere.
pub fn tar_out_cmd(os: &RemoteOs, dir: &[u8], name: &[u8], id: &[u8], meta: TarMeta) -> Vec<u8> {
    cat(&[
        b"cd -- ",
        &sh_quote(dir),
        b" || exit 1; i=$(",
        dir_id_fmt(os),
        b".) || exit 1; [ \"$i\" = ",
        &sh_quote(id),
        b" ] || exit 51; ",
        &if meta.no_mac {
            MAC_PLAIN_TAR.to_vec()
        } else if meta.in_headers {
            MAC_HEADER_TAR.to_vec()
        } else {
            tar_word(meta)
        },
        b" -cf - ./",
        &sh_quote(name),
    ])
}

/// macOS `tar` without `._` files (AppleDouble) or extended attributes,
/// which only another Mac understands. The system's own: a GNU tar earlier in
/// the path would refuse these options.
const MAC_PLAIN_TAR: &[u8] = b"COPYFILE_DISABLE=1 /usr/bin/tar --no-mac-metadata --no-xattrs";

/// macOS `tar` with all attributes and ACLs in the archive's headers and none
/// in `._` entries: every `._` entry is then a file of the user's. Between
/// Macs, for a source that holds some ([`mac_dot_names_cmd`], HDIR-393).
const MAC_HEADER_TAR: &[u8] = b"COPYFILE_DISABLE=1 /usr/bin/tar --no-mac-metadata --acls";

/// macOS `tar` that does not take a `._` entry for the attributes of the one
/// after it: the file would be gone, and one with other content fails the
/// whole archive (HDIR-392). One that comes after its file is taken all the
/// same, so each is unpacked under a [`stand_in`] name too.
const MAC_TAR_IN: [&str; 3] = ["/usr/bin/tar", "--options", "!mac-ext"];

/// The start of the name a `._name` entry is unpacked under in `stage`, in
/// place of `._`, until it is renamed back ([`take_back`]). The stage's own
/// random name is in it, so no name that is sent can be taken for one.
fn stand_in(stage: &[u8]) -> String {
    let base = stage.rsplit(|&c| c == b'/').find(|p| !p.is_empty());
    let base = base.unwrap_or_default();
    let base = base.strip_prefix(STAGE_PREFIX.as_bytes()).unwrap_or(base);
    let token: String = base
        .iter()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|&c| char::from(c))
        .collect();
    format!(".{token}_")
}

/// The `-s` rule of macOS `tar` for [`stand_in`]: the last part of a path or
/// of a hard link's target, never a symlink's (`S`).
fn stand_in_rule(prefix: &str) -> String {
    format!(r",/\._\([^/]*\)$,/{prefix}\1,S")
}

/// The words of a shell that unpack `from` in `stage` with `tar` (and its
/// options), or as [`MAC_TAR_IN`] on a server that is a `mac`: an old one
/// (libarchive before 3.2) does not know the option, and goes on as it always
/// did.
fn unpack_words(mac: bool, stage: &[u8], tar: &[u8], from: &[u8]) -> Vec<u8> {
    const AS_FILES: &[u8] = b"/usr/bin/tar --options '!mac-ext'";
    if !mac {
        return cat(&[tar, b" -xpof ", from]);
    }
    let prefix = stand_in(stage);
    cat(&[
        b"if ",
        AS_FILES,
        b" -tf /dev/null >/dev/null 2>&1; then ",
        AS_FILES,
        b" -s ",
        &sh_quote(stand_in_rule(&prefix).as_bytes()),
        b" -xpof ",
        from,
        b" && ",
        &take_back_words(&prefix),
        b"; else ",
        tar,
        b" -xpof ",
        from,
        b"; fi",
    ])
}

/// [`take_back`] for a Mac server, in the stage, with BSD tools: depth first,
/// a folder keeps its mode and time, and only a companion gives way.
fn take_back_words(prefix: &str) -> Vec<u8> {
    // `$1` is the prefix; the rest are what was found. No single quotes.
    const EACH: &str = r#"p=$1; shift; for q do d=${q%/*}; n=${q##*/}; to=$d/._${n#"$p"};
if [ -e "$to" ] || [ -L "$to" ]; then
m=; if [ -f "$to" ] && [ ! -L "$to" ]; then m=$(head -c 4 "$to" | od -An -tx1 | tr -d " \t"); fi;
[ "$m" = 00051607 ] || { echo "$to: File exists" >&2; exit 1; }; fi;
w=; case $(/bin/ls -ld "$d") in ??w*) ;; *) chmod u+w "$d" || exit 1; w=1;; esac;
touch -r "$d" "./${p%_}.time" && mv -f "$q" "$to" && touch -m -r "./${p%_}.time" "$d" || exit 1;
if [ -n "$w" ]; then chmod u-w "$d" || exit 1; fi; done"#;
    let time = format!("./{}.time", prefix.trim_end_matches('_'));
    format!(
        "LC_ALL=C find . -depth -name '{prefix}*' -exec sh -c '{EACH}' sh '{prefix}' {{}} + \
         && rm -f '{time}'"
    )
    .into_bytes()
}

/// Gives every `._` file below `stage` its name back ([`stand_in`]). Renaming
/// needs a folder one may write to and changes its time: both are put back.
///
/// Nothing that was sent has such a name yet. On a disk that keeps attributes
/// in `._` files (exFAT) macOS has made some in the meantime, though: there the
/// received one takes the place, as the attributes of the file it is beside.
#[cfg(unix)]
fn take_back(stage: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let prefix = stand_in(&b(stage));
    // a folder is found before what is in it: backwards is depth first
    let (mut found, mut todo) = (Vec::new(), vec![stage.to_path_buf()]);
    while let Some(dir) = todo.pop() {
        for e in std::fs::read_dir(&dir)? {
            let e = e?;
            if e.file_type()?.is_dir() {
                todo.push(e.path());
            }
            if let Some(rest) = e.file_name().as_bytes().strip_prefix(prefix.as_bytes()) {
                let name = OsString::from_vec([&b"._"[..], rest].concat());
                found.push((dir.clone(), e.file_name(), name));
            }
        }
    }
    for (dir, from, to) in found.into_iter().rev() {
        rename_keeping(&dir, &from, &to)?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn take_back(_stage: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Renames `from` to `to` in `dir`, leaving the folder's mode and modification
/// time as they were. Only a companion that macOS made is replaced.
#[cfg(unix)]
fn rename_keeping(dir: &Path, from: &std::ffi::OsStr, to: &std::ffi::OsStr) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let to = dir.join(to);
    if std::fs::symlink_metadata(&to).is_ok_and(|m| !m.is_file() || !starts_as_companion(&to)) {
        return Err(std::io::Error::other(format!(
            "{}: File exists",
            to.display()
        )));
    }
    let was = std::fs::metadata(dir)?;
    let mode = was.permissions().mode();
    let shut = mode & 0o200 == 0;
    if shut {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode | 0o200))?;
    }
    let done = std::fs::rename(dir.join(from), to)
        .and_then(|()| std::fs::File::open(dir)?.set_modified(was.modified()?));
    if shut {
        std::fs::set_permissions(dir, was.permissions())?;
    }
    done
}

/// Whether the file `p` begins as macOS's attribute files do.
#[cfg(unix)]
fn starts_as_companion(p: &Path) -> bool {
    use std::io::Read;
    let mut start = [0; 4];
    std::fs::File::open(p).is_ok_and(|mut f| f.read_exact(&mut start).is_ok())
        && start == crate::apple_double::MAGIC
}

/// Prints `yes` when `dir/name` on a Mac holds `._` names on a disk that keeps
/// attributes by itself (APFS, HFS+): those are the user's. On any other they
/// are where macOS keeps the attributes of its neighbours. With some on each,
/// all are sent as files: that loses none.
fn mac_dot_names_cmd(dir: &[u8], name: &[u8]) -> Vec<u8> {
    cat(&[
        b"cd -- ",
        &sh_quote(dir),
        b" || exit 1; set -f; d=$(/usr/bin/find ./",
        &sh_quote(name),
        // (`%Sd`: the device's name, as `mount` lists it)
        br#" -name '._*' -exec /usr/bin/stat -f %Sd {} +) || exit 1; [ -n "$d" ] || exit 0; m=$(/sbin/mount) || exit 1; for x in $(printf '%s\n' "$d" | LC_ALL=C sort -u); do printf '%s\n' "$m" | LC_ALL=C grep -Eq "^/dev/$x on .* \((apfs|hfs)(, [^()]*)?\)\$" && echo yes && exit 0; done; exit 0"#,
    ])
}

/// What travels in a tar stream besides data and modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TarMeta {
    /// POSIX ACLs (`--acls`).
    pub acls: bool,
    /// Linux `user.*` extended attributes (`--xattrs`, those only).
    pub xattrs: bool,
    /// A Mac sending to something else: leave its metadata out
    /// ([`MAC_PLAIN_TAR`]). Only [`tar_out_cmd`] looks at this.
    pub no_mac: bool,
    /// A Mac receiving what holds no Mac's metadata in `._` entries: a `._`
    /// entry is a file like any other ([`MAC_TAR_IN`]). Only the unpacking
    /// side looks at this.
    pub dot_files: bool,
    /// A Mac sending to a Mac with the metadata in the headers
    /// ([`MAC_HEADER_TAR`]). Only [`tar_out_cmd`] looks at this.
    pub in_headers: bool,
}

impl TarMeta {
    pub const NONE: Self = Self {
        acls: false,
        xattrs: false,
        no_mac: false,
        dot_files: false,
        in_headers: false,
    };
    pub const ACLS: Self = Self {
        acls: true,
        ..Self::NONE
    };
}

/// The tar options for `meta`, as words after `tar`.
fn tar_opts(meta: TarMeta) -> &'static str {
    match (meta.acls, meta.xattrs) {
        (false, false) => "",
        (true, false) => " --acls",
        (false, true) => " --xattrs --xattrs-include='user.*'",
        (true, true) => " --acls --xattrs --xattrs-include='user.*'",
    }
}

/// `tar` with the options for `meta`.
fn tar_word(meta: TarMeta) -> Vec<u8> {
    format!("tar{}", tar_opts(meta)).into_bytes()
}

/// Exit 0 when this side's tar can store and restore `user.*` xattrs.
pub const TAR_XATTRS_PROBE: &[u8] =
    b"tar --xattrs --xattrs-include='user.*' -cf /dev/null -T /dev/null >/dev/null 2>&1";

/// Prints how many entries in `dir/name` (links not followed) carry a
/// `user.*` extended attribute, through python3 or getfattr, whichever the
/// server has; `unknown` with neither. A walk that fails counts as one.
pub fn user_xattr_scan_cmd(dir: &[u8], name: &[u8]) -> Vec<u8> {
    cat(&[
        b"cd -- ",
        &sh_quote(dir),
        b" || exit 1; if command -v python3 >/dev/null 2>&1; then python3 -c '",
        USER_XATTR_PY,
        b"' ./",
        &sh_quote(name),
        b"; elif command -v getfattr >/dev/null 2>&1; then           n=$({ getfattr -R -P -m '^user\\.' -- ./",
        &sh_quote(name),
        b" 2>/dev/null || echo hdir-scan-failed; } | grep -c -e '^user\\.' -e '^hdir-scan-failed$');           echo $((n)); else echo unknown; fi",
    ])
}

/// The python walk behind [`user_xattr_scan_cmd`] (no single quotes).
const USER_XATTR_PY: &[u8] = b"import os,sys
n=0
def bad(e=None):
    global n
    n+=1
def look(p):
    try:
        if any(a.startswith(\"user.\") for a in os.listxattr(p, follow_symlinks=False)):
            bad()
    except OSError as e:
        if e.errno not in (61, 95):
            bad()
top=sys.argv[1]
look(top)
if os.path.isdir(top) and not os.path.islink(top):
    for d,ds,fs in os.walk(top, onerror=bad):
        for x in ds+fs:
            look(os.path.join(d,x))
print(n)";

/// Prints how many extended attributes `dir/name` has on a Mac (a link's own,
/// not its target's) and their total size, leaving out the ones macOS adds on
/// its own; `failed` when a folder could not be read. `ls -ld@` lists each as
/// `<tab>name<tab>size` (there may be no python3 or getfattr), and nothing
/// for an item whose attributes it may not read: tar cannot read a file
/// without read permission either, and one with a deny rule has an ACL,
/// which keeps a moved source. A file name with a newline can only add a
/// false match, which errs on the safe side.
pub fn mac_xattr_scan_cmd(dir: &[u8], name: &[u8]) -> Vec<u8> {
    let awk = format!(
        "BEGIN {{ split(\"{}\", r, \" \"); for (i in r) skip[r[i]] = 1 }} \
         /^hdir-scan-failed$/ {{ bad = 1 }} \
         /^\\t/ && !($2 in skip) {{ n++; size += $3 }} \
         END {{ if (bad) print \"failed\"; else printf \"%.0f %.0f\\n\", n, size }}",
        crate::platform::MAC_ROUTINE_XATTRS.join(" ")
    );
    cat(&[
        b"cd -- ",
        &sh_quote(dir),
        b" || exit 1; { find ./",
        &sh_quote(name),
        b" -exec /bin/ls -ld@ -- {} + || echo hdir-scan-failed; } | LC_ALL=C awk -F '\\t' ",
        &sh_quote(awk.as_bytes()),
    ])
}

/// What to do about the extended attributes of a source in a tar transfer:
/// `user.*` of a Linux one, resource forks and all others of a Mac server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XattrPlan {
    /// None there (or no way to tell): plain tar.
    None,
    /// Both tars carry them.
    Keep,
    /// They cannot travel: a copy warns, a move keeps its source.
    Lost,
    /// Mac to Mac: tar carries them as it is, and the same must arrive.
    KeepMac(MacXattrs),
    /// [`Lost`](Self::Lost), for a Mac server's source.
    LostMac,
    /// A Mac server's source that could not be looked through: treated like
    /// [`LostMac`](Self::LostMac).
    UnknownMac,
}

/// Number and total size of extended attributes ([`mac_xattr_scan_cmd`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MacXattrs {
    pub count: u64,
    pub size: u64,
}

pub fn xattr_plan(has: bool, sender_ok: bool, receiver_ok: bool) -> XattrPlan {
    match (has, sender_ok && receiver_ok) {
        (false, _) => XattrPlan::None,
        (true, true) => XattrPlan::Keep,
        (true, false) => XattrPlan::Lost,
    }
}

/// The answer of [`user_xattr_scan_cmd`]: `Some(true)` when some entry has
/// them, `None` when the server has no way to tell.
pub fn parse_user_xattr_scan(code: Option<i32>, stdout: &[u8]) -> Option<bool> {
    let out = String::from_utf8_lossy(stdout);
    let out = out.trim();
    if code == Some(0) && out == "unknown" {
        return None;
    }
    match (code, out.parse::<u64>()) {
        (Some(0), Ok(n)) => Some(n > 0),
        // failed, or an answer that makes no sense: assume they are there
        _ => Some(true),
    }
}

/// Exit 0 when this side's tar can store and restore POSIX ACLs.
pub const TAR_ACLS_PROBE: &[u8] = b"tar --acls -cf /dev/null -T /dev/null >/dev/null 2>&1";

/// Prints how many entries in `dir/name` (links not followed) carry an ACL.
/// `ls` marks them with `+` after the mode, except macOS, which shows `@`
/// instead when there are xattrs too: there `ls -le` lists the ACL entries
/// and each ACL's first one (` 0: `) is counted. A name with a newline can
/// only add a false match, which errs on the safe side.
pub fn acl_scan_cmd(os: &RemoteOs, dir: &[u8], name: &[u8]) -> Vec<u8> {
    let q = sh_quote(name);
    // a find or ls that fails (an unreadable folder, a vanished item)
    // prints a marker that is counted too: unknown is never "none"
    let plus: &[&[u8]] = &[
        b"n=$({ find ./",
        &q,
        b" ! -type l -exec ls -dn -- {} + || echo hdir-scan-failed; } \
          | grep -c -e '^[^ ]\\{10\\}+' -e '^hdir-scan-failed$')",
    ];
    let mut v = cat(&[b"cd -- ", &sh_quote(dir), b" || exit 1; "]);
    if matches!(os, RemoteOs::Bsd) {
        v.extend_from_slice(b"if [ \"$(uname)\" = Darwin ]; then n=$({ find ./");
        v.extend_from_slice(&q);
        v.extend_from_slice(
            b" ! -type l -exec ls -lden -- {} + || echo hdir-scan-failed; } \
              | grep -c -e '^ 0: ' -e '^hdir-scan-failed$'); else ",
        );
        v.extend(cat(plus));
        v.extend_from_slice(b"; fi");
    } else {
        v.extend(cat(plus));
    }
    v.extend_from_slice(b"; echo $((n))");
    v
}

/// Removes group and other permissions from everything in `stage/name`:
/// used when ACLs that limited them could not travel.
pub fn restrict_cmd(stage: &[u8], name: &[u8]) -> Vec<u8> {
    cat(&[
        b"cd -- ",
        &sh_quote(stage),
        b" || exit 1; find ./",
        &sh_quote(name),
        b" ! -type l -exec chmod go-rwx {} +",
    ])
}

/// Prints, NUL-terminated and relative to `dir`, what in `dir/name` other users
/// may not read (folders: list and enter). What is in such a folder is not
/// listed, nor are links. Fails when some folder cannot be looked into, or
/// `dir` is no longer the folder `id` names.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn private_scan_cmd(os: &RemoteOs, dir: &[u8], name: &[u8], id: &[u8]) -> Vec<u8> {
    cat(&[
        &in_src_dir(os, dir, id),
        b"find ./",
        &sh_quote(name),
        b" ! -type l \\( -type d ! -perm -005 -o ! -type d ! -perm -004 \\) \
          -exec sh -c 'for f do printf \"%s\\0\" \"$f\"; done' sh {} + -prune",
    ])
}

/// The answer of [`private_scan_cmd`] as local paths relative to the stage;
/// `None` when one of them cannot be a path here, or is not in `name`.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn parse_private(out: &[u8], name: &OsString) -> Option<Vec<PathBuf>> {
    if out.is_empty() {
        return Some(Vec::new());
    }
    let mut all = Vec::new();
    'rec: for rec in out.strip_suffix(b"\0")?.split(|&c| c == 0) {
        let mut path = PathBuf::new();
        for raw in rec.strip_prefix(b"./")?.split(|&c| c == b'/') {
            let part = crate::platform::os_from_bytes(raw.to_vec());
            // Windows does not receive such names ([`crate::untar`]): there
            // is nothing to make private, and opening `a:b` would reach
            // into another file, `a`
            let text = std::str::from_utf8(raw);
            let unmade = cfg!(windows)
                && !matches!(raw, b"" | b"." | b"..")
                && !text.is_ok_and(crate::untar::windows_part_ok);
            if unmade {
                continue 'rec;
            }
            if !crate::platform::usable_remote_name(&part) {
                return None;
            }
            path.push(part);
        }
        if !path.starts_with(name) {
            return None;
        }
        all.push(path);
    }
    Some(all)
}

/// What of `list` (paths under `stage`) is there by that name, every part
/// of it, case aside: a name Windows would read as another (`trail.` as
/// `trail`) or an entry that was left out is dropped. Case is ignored as
/// Windows does, so `Keys/id` merged into a received `keys` stays private.
#[cfg_attr(not(windows), allow(dead_code))]
fn only_received(stage: &Path, list: Vec<PathBuf>) -> Vec<PathBuf> {
    use std::collections::{HashMap, HashSet};
    // one upper case letter for each, as NTFS compares names
    let fold = |n: &std::ffi::OsStr| -> String {
        n.to_string_lossy()
            .chars()
            .map(|c| {
                let mut u = c.to_uppercase();
                match (u.next(), u.next()) {
                    (Some(x), None) => x,
                    _ => c,
                }
            })
            .collect()
    };
    // each folder is read once, however many entries lie in it
    let mut names: HashMap<PathBuf, HashSet<String>> = HashMap::new();
    let mut there = |p: &Path| {
        let mut at = PathBuf::new();
        p.components().all(|c| {
            let here = names.entry(at.clone()).or_insert_with(|| {
                std::fs::read_dir(stage.join(&at))
                    .map(|rd| rd.flatten().map(|e| fold(&e.file_name())).collect())
                    .unwrap_or_default()
            });
            let found = here.contains(&fold(c.as_os_str()));
            at.push(c);
            found
        })
    };
    list.into_iter().filter(|p| there(p)).collect()
}

/// What to do about POSIX ACLs in a tar transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AclPlan {
    /// The source has none: plain tar.
    None,
    /// Both tars handle them: `--acls` on both ends.
    Keep,
    /// They cannot travel: strip group and other permissions on arrival, so
    /// nobody the ACL kept out gets in through the plain mode bits.
    Restrict,
}

pub fn acl_plan(has_acls: bool, sender_ok: bool, receiver_ok: bool) -> AclPlan {
    match (has_acls, sender_ok && receiver_ok) {
        (false, _) => AclPlan::None,
        (true, true) => AclPlan::Keep,
        (true, false) => AclPlan::Restrict,
    }
}

/// Exit code of a tar sender whose source folder is no longer the one the
/// job started with.
pub const SRC_MOVED: i32 = 51;

/// [`sync_cmd`]: the server has no `sync`.
pub const SYNC_MISSING: i32 = 53;

/// How long the server's sync may take.
const SYNC_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10 * 60);
/// The one after Esc, which a second Esc does not stop.
const SYNC_AFTER_ESC: std::time::Duration = std::time::Duration::from_secs(30);

/// Put what was received in `dir` on the server's disk. On Linux, GNU
/// coreutils syncs that one file system and tells when it fails; any other
/// `sync` (busybox, old coreutils) syncs everything. The help is asked first,
/// so that a failure of `sync -f` is not followed by a plain one that
/// succeeds. Elsewhere `sync` takes everything and nothing is asked.
pub fn sync_cmd(os: &RemoteOs, dir: &[u8]) -> Vec<u8> {
    const THERE: &[u8] = b"command -v sync >/dev/null 2>&1 || exit 53; ";
    if !matches!(os, RemoteOs::Linux) {
        return cat(&[THERE, b"sync"]);
    }
    cat(&[
        THERE,
        b"d=",
        &sh_quote(dir),
        b"; if [ -r \"$d\" ] && sync --help 2>/dev/null | grep -q -e --file-system; \
          then sync -f -- \"$d\"; else sync; fi",
    ])
}

/// `stat` printing `dev:inode` of the path that follows.
fn dir_id_fmt(os: &RemoteOs) -> &'static [u8] {
    match os {
        RemoteOs::Bsd => b"stat -f %d:%i -- ",
        RemoteOs::Linux | RemoteOs::Other(_) => b"stat -c %d:%i -- ",
    }
}

/// `dev:inode` of the folder `dir` itself (followed), on its side.
fn src_dir_id(side: &Side, dir: &Path) -> Result<String, String> {
    let err = |e: String| {
        crate::tr!(
            "원본 폴더를 확인할 수 없음: {e}",
            "Cannot check the source folder: {e}"
        )
    };
    match side {
        Side::Local => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                let m = std::fs::metadata(dir).map_err(|e| err(e.to_string()))?;
                Ok(format!("{}:{}", m.dev(), m.ino()))
            }
            #[cfg(not(unix))]
            {
                let _ = dir;
                Ok(String::new())
            }
        }
        Side::Remote(s) => {
            let cmd = cat(&[
                b"cd -- ",
                &sh_quote(&b(dir)),
                b" && ",
                dir_id_fmt(&s.os),
                b".",
            ]);
            let out = ran(s.exec(&cmd).map_err(|e| err(e.message()))?).map_err(err)?;
            let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if id.is_empty() {
                return Err(err(crate::i18n::t("빈 응답", "empty response").into()));
            }
            Ok(id)
        }
    }
}

/// Remote side of a transfer stream: unpack stdin into `stage`, keeping
/// modes (`-p`) but not the sender's owners (`-o`).
pub fn tar_in_cmd(stage: &[u8], meta: TarMeta) -> Vec<u8> {
    cat(&[
        b"cd -- ",
        &sh_quote(stage),
        b" || exit 1; ",
        &unpack_words(meta.dot_files, stage, &tar_word(meta), b"-"),
        b" || exit 1; ",
        &if meta.acls {
            tidy_received_acls()
        } else {
            TIDY_RECEIVED.to_vec()
        },
    ])
}

/// Tidies what was unpacked under `.`:
/// - clears setuid / setgid on every regular file: kept modes must not turn
///   a received program into a privilege for whoever unpacked it;
/// - caps each entry's group bits at its other bits ([`cap_group`]): the
///   received group is the receiver's, not the sender's, so it must not get
///   in where everyone else is kept out.
const TIDY_RECEIVED: &[u8] =
    b"find . -type f \\( -perm -4000 -o -perm -2000 \\) -exec chmod ug-s {} + && \
      find . ! -type l -perm -040 ! -perm -004 -exec chmod g-r {} + && \
      find . ! -type l -perm -020 ! -perm -002 -exec chmod g-w {} + && \
      find . ! -type l -perm -010 ! -perm -001 -exec chmod g-x {} +";

/// The first part of [`TIDY_RECEIVED`].
const STRIP_SETID_CMD: &[u8] =
    b"find . -type f \\( -perm -4000 -o -perm -2000 \\) -exec chmod ug-s {} +";

/// [`TIDY_RECEIVED`] when ACLs travelled. On an entry with a POSIX ACL the
/// group bits are its mask, which named users and groups depend on: there
/// only the owning group's own entry (`group::`) is capped at `other::`,
/// and likewise in a folder's default ACL, which what is made in it later
/// inherits. Needs python3 to edit ACLs (ACLs are only sent to a server
/// that has it, [`ACL_TIDY_PROBE`]); without it, it fails: no shell tool
/// can be counted on to cap a default ACL.
fn tidy_received_acls() -> Vec<u8> {
    cat(&[
        STRIP_SETID_CMD,
        b" && if command -v python3 >/dev/null 2>&1; then python3 -c '",
        ACL_CAP_PY,
        b"'; else exit 1; fi",
    ])
}

/// Exit 0 when this server can tidy received ACLs ([`tidy_received_acls`]).
pub const ACL_TIDY_PROBE: &[u8] = b"command -v python3 >/dev/null 2>&1";

/// The python walk of [`tidy_received_acls`] (no single quotes).
const ACL_CAP_PY: &[u8] = br#"import os,stat,struct
N="system.posix_acl_access"
D="system.posix_acl_default"
def ca(p,n):
    try:
        a=os.getxattr(p,n,follow_symlinks=False)
    except OSError:
        return False
    if len(a)<4 or (len(a)-4)%8:
        return False
    e=[list(struct.unpack_from("<HHI",a,4+8*i)) for i in range((len(a)-4)//8)]
    o=[x[1] for x in e if x[0]==0x20]
    if not o:
        return False
    for x in e:
        if x[0]==4:
            x[1]&=o[0]
    b=a[:4]+b"".join(struct.pack("<HHI",*x) for x in e)
    if b!=a:
        os.setxattr(p,n,b,follow_symlinks=False)
    return True
def cap(p):
    st=os.lstat(p)
    if stat.S_ISLNK(st.st_mode):
        return
    if stat.S_ISDIR(st.st_mode):
        ca(p,D)
    if ca(p,N):
        return
    m=st.st_mode&0o7777
    n=(m&~0o070)|(m&0o070&((m&7)<<3))
    if n!=m:
        os.chmod(p,n)
cap(".")
for d,ds,fs in os.walk("."):
    for y in ds+fs:
        cap(os.path.join(d,y))"#;

/// A POSIX ACL (Linux xattr form) with its `group::` entry capped at its
/// `other::` entry; `None` when `acl` is not one.
pub fn cap_acl_group(acl: &[u8]) -> Option<Vec<u8>> {
    if acl.len() < 4 || !(acl.len() - 4).is_multiple_of(8) {
        return None;
    }
    let mut out = acl.to_vec();
    let entries = (acl.len() - 4) / 8;
    let tag = |i: usize| u16::from_le_bytes([acl[4 + 8 * i], acl[5 + 8 * i]]);
    let perm = |i: usize| u16::from_le_bytes([acl[6 + 8 * i], acl[7 + 8 * i]]);
    let other = (0..entries).find(|&i| tag(i) == 0x20).map(perm)?;
    for i in (0..entries).filter(|&i| tag(i) == 0x04) {
        out[6 + 8 * i..8 + 8 * i].copy_from_slice(&(perm(i) & other).to_le_bytes());
    }
    Some(out)
}

/// Linux: cap the `group::` entry of `p`'s access ACL ([`cap_acl_group`]);
/// `false` when `p` has none (then its mode bits are capped instead).
#[cfg(unix)]
fn cap_access_acl(p: &Path) -> std::io::Result<bool> {
    cap_acl_named(p, "system.posix_acl_access")
}

/// Linux: cap the `group::` entry of folder `p`'s default ACL, which what
/// is made in it later inherits; `false` when it has none.
#[cfg(unix)]
fn cap_default_acl(p: &Path) -> std::io::Result<bool> {
    cap_acl_named(p, "system.posix_acl_default")
}

/// Linux: [`cap_acl_group`] on the ACL stored in xattr `n` of `p`.
#[cfg(unix)]
fn cap_acl_named(p: &Path, n: &str) -> std::io::Result<bool> {
    #[cfg(target_os = "linux")]
    {
        let Some(acl) = crate::platform::xattr_get_path(p, n)? else {
            return Ok(false);
        };
        let Some(capped) = cap_acl_group(&acl) else {
            return Ok(false);
        };
        if capped != acl {
            crate::platform::xattr_set_path(p, n, &capped)?;
        }
        Ok(true)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (p, n);
        Ok(false)
    }
}

/// `mode` with its group bits limited to its other bits.
pub fn cap_group(mode: u32) -> u32 {
    let other = mode & 0o007;
    mode & !0o070 | (mode & 0o070 & (other << 3))
}

/// [`TIDY_RECEIVED`] for a local stage (links are never followed);
/// `acls`: like [`tidy_received_acls`].
#[cfg(unix)]
fn tidy_received(dir: &Path, acls: bool) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut todo = vec![dir.to_path_buf()];
    while let Some(q) = todo.pop() {
        let m = std::fs::symlink_metadata(&q)?;
        if m.file_type().is_symlink() {
            continue;
        }
        let old = m.permissions().mode() & 0o7777;
        if acls && m.is_dir() {
            cap_default_acl(&q)?;
        }
        let mut mode = if acls && cap_access_acl(&q)? {
            old
        } else {
            cap_group(old)
        };
        if m.is_file() {
            mode &= !0o6000;
        }
        if mode != old {
            std::fs::set_permissions(&q, std::fs::Permissions::from_mode(mode))?;
        }
        if m.is_dir() {
            for e in std::fs::read_dir(&q)? {
                todo.push(e?.path());
            }
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn tidy_received(_dir: &Path, _acls: bool) -> std::io::Result<()> {
    Ok(())
}

/// Exit 0 when `a` and `b` are on the same filesystem (device), else not.
pub fn same_fs_cmd(os: &RemoteOs, a: &[u8], b: &[u8]) -> Vec<u8> {
    let st: &[u8] = match os {
        RemoteOs::Bsd => b"stat -f %d -- ",
        RemoteOs::Linux | RemoteOs::Other(_) => b"stat -c %d -- ",
    };
    cat(&[
        b"x=$(",
        st,
        &sh_quote(a),
        b") && y=$(",
        st,
        &sh_quote(b),
        b") && [ -n \"$x\" ] && [ \"$x\" = \"$y\" ]",
    ])
}

/// Local `tar` writing `dir/name` to stdout. On macOS without AppleDouble
/// files or extended attributes, which other tars would warn about.
///
/// Like [`tar_out_cmd`], a shell first enters `dir`, checks it is still the
/// folder `id` names and then runs tar there; the paths travel as arguments
/// (`$1` folder, `$2` id, `$3` name), never inside the script.
pub fn local_tar_out(dir: &Path, name: &std::ffi::OsStr, id: &str, meta: TarMeta) -> Vec<OsString> {
    local_tar_of(dir, name, id, meta, None)
}

/// [`local_tar_out`] of only what the file `list` names ([`sent_list`]), its
/// path being `$4`.
fn local_tar_of(
    dir: &Path,
    name: &std::ffi::OsStr,
    id: &str,
    meta: TarMeta,
    list: Option<&Path>,
) -> Vec<OsString> {
    if cfg!(windows) {
        // no POSIX shell: Windows' own tar.exe, path based like local
        // copies there
        let _ = id;
        let mut item = OsString::from("./");
        item.push(name);
        let mut v: Vec<OsString> = ["tar", "-cf", "-", "-C"].map(OsString::from).to_vec();
        v.push(dir.as_os_str().to_os_string());
        v.push(item);
        return v;
    }
    let (stat, tar) = if cfg!(target_os = "linux") {
        ("stat -c %d:%i -- .", format!("tar{}", tar_opts(meta)))
    } else if cfg!(target_os = "macos") {
        (
            "stat -f %d:%i -- .",
            "COPYFILE_DISABLE=1 /usr/bin/tar --no-mac-metadata --no-xattrs".to_string(),
        )
    } else {
        ("stat -f %d:%i -- .", "tar".to_string())
    };
    let what = match list {
        Some(_) => "--no-recursion --null -cf - -T \"$4\"",
        None => "-cf - \"./$3\"",
    };
    let script = format!(
        "cd -- \"$1\" || exit 1; i=$({stat}) || exit 1; \
         [ \"$i\" = \"$2\" ] || {{ echo '원본 폴더가 바뀌어 보내지 않음' >&2; exit 51; }}; \
         exec env {tar} {what}"
    );
    let mut v: Vec<OsString> = ["sh", "-c"].map(OsString::from).to_vec();
    v.push(script.into());
    v.push("sh".into());
    v.push(dir.as_os_str().to_os_string());
    v.push(id.into());
    v.push(name.to_os_string());
    v.extend(list.map(|l| l.as_os_str().to_os_string()));
    v
}

/// The tree at `dir/name` taken apart, all relative to `dir`: what of it a
/// server is to get, a folder before what is in it, and the companions
/// ([`crate::apple_double`]). What was chosen by name is no companion.
#[derive(Default)]
struct Apart {
    sent: Vec<PathBuf>,
    companions: Vec<PathBuf>,
}

impl Apart {
    /// `None` when not all of it can be read, or on Esc.
    fn look(dir: &Path, name: &std::ffi::OsStr, cancel: &AtomicBool) -> Option<Self> {
        let mut out = Self::default();
        // (only macOS has any)
        if !cfg!(any(target_os = "macos", test)) {
            return Some(out);
        }
        let stop = || cancel.load(Ordering::Relaxed);
        let top = dir.join(name);
        let is_dir = std::fs::symlink_metadata(&top).ok()?.is_dir();
        let mut todo = vec![(top, is_dir)];
        while let Some((q, is_dir)) = todo.pop() {
            if stop() {
                return None;
            }
            let rel = q.strip_prefix(dir).ok()?.to_path_buf();
            if !out.sent.is_empty() && crate::apple_double::is_companion(&q) {
                out.companions.push(rel);
                continue;
            }
            // (looked at again: a link put there since would lead elsewhere)
            if is_dir && std::fs::symlink_metadata(&q).ok()?.is_dir() {
                for (i, e) in std::fs::read_dir(&q).ok()?.enumerate() {
                    if i % crate::platform::LIST_POLL == 0 && stop() {
                        return None;
                    }
                    // (the listing tells the kind: no look at each entry, as
                    // every upload from a Mac comes through here)
                    let e = e.ok()?;
                    todo.push((e.path(), e.file_type().ok()?.is_dir()));
                }
            }
            out.sent.push(rel);
        }
        Some(out)
    }
}

/// `text` in a new file of the temp folder.
fn listed(text: &[u8]) -> std::io::Result<tempfile::NamedTempFile> {
    use std::io::Write;
    let mut f = tempfile::NamedTempFile::new()?;
    f.write_all(text)?;
    Ok(f)
}

/// The names of what a server is to get of `dir/name`, for `tar -T`: `./`
/// before each and a NUL after it. `None` when that is everything, or when it
/// cannot be told: then tar goes through it by itself, and says what is wrong.
fn sent_list(
    dir: &Path,
    name: &std::ffi::OsStr,
    cancel: &AtomicBool,
) -> std::io::Result<Option<tempfile::NamedTempFile>> {
    let Some(tree) = Apart::look(dir, name, cancel).filter(|t| !t.companions.is_empty()) else {
        return Ok(None);
    };
    let mut text = Vec::new();
    for rel in &tree.sent {
        text.extend_from_slice(b"./");
        text.extend_from_slice(&os_bytes(rel.as_os_str()));
        text.push(0);
    }
    listed(&text).map(Some)
}

/// `rel`, below the folder that holds the sources, as an rsync pattern for
/// just that: `\` takes the meaning from a character, but only in a pattern
/// that has a wildcard. `None` for what a line cannot hold.
fn rsync_pattern(rel: &Path) -> Option<Vec<u8>> {
    let raw = os_bytes(rel.as_os_str());
    if raw.iter().any(|c| c.is_ascii_control()) {
        return None;
    }
    let wild = raw.iter().any(|c| b"*?[".contains(c));
    let mut out = b"/".to_vec();
    for &c in raw.iter() {
        if wild && b"*?[]\\".contains(&c) {
            out.push(b'\\');
        }
        out.push(c);
    }
    Some(out)
}

/// What rsync is to leave out of `names` in `dir`: their companions, for
/// `--exclude-from`. One line each and no NUL, as `--from0` would hold for
/// `.gitignore` files too.
fn rsync_leaves_out(
    dir: &Path,
    names: &[OsString],
    cancel: &AtomicBool,
) -> std::io::Result<Option<tempfile::NamedTempFile>> {
    let mut text = Vec::new();
    for name in names {
        let tree = Apart::look(dir, name, cancel).unwrap_or_default();
        for line in tree.companions.iter().filter_map(|c| rsync_pattern(c)) {
            text.extend_from_slice(&line);
            text.push(b'\n');
        }
    }
    if text.is_empty() {
        return Ok(None);
    }
    listed(&text).map(Some)
}

/// [`push_children`](crate::platform::push_children) without the companions
/// ([`crate::apple_double`]): they are no entries of their own, whether the
/// tree is sent or was received on a drive that makes them.
fn push_entries(
    dir: &Path,
    todo: &mut Vec<PathBuf>,
    stop: &dyn Fn() -> bool,
) -> std::io::Result<bool> {
    let had = todo.len();
    let read = crate::platform::push_children(dir, todo, stop);
    for (i, p) in todo.split_off(had).into_iter().enumerate() {
        if i % crate::platform::LIST_POLL == 0 && stop() {
            return Ok(false);
        }
        if !crate::apple_double::is_companion(&p) {
            todo.push(p);
        }
    }
    read
}

/// Unpack the package `pkg` (a tar uploaded into `stage`) there, then drop
/// it and tidy modes like [`tar_in_cmd`]. `mac`: the server is one
/// ([`MAC_TAR_IN`]).
pub fn unpack_cmd(stage: &[u8], pkg: &[u8], mac: bool) -> Vec<u8> {
    let p = sh_quote(pkg);
    cat(&[
        b"cd -- ",
        &sh_quote(stage),
        b" || exit 1; ",
        &unpack_words(mac, stage, b"tar", &p),
        b" || exit 1; rm -f -- ",
        &p,
        b" || exit 1; ",
        TIDY_RECEIVED,
    ])
}

/// Name of the package uploaded next to the item: never the item's own.
fn pkg_name(item: &[u8]) -> &'static [u8] {
    if item == b"o.tar" { b"p.tar" } else { b"o.tar" }
}

/// The first entry in `dir/name` (the item itself first, links not
/// followed or looked at) that `closed` says was shut off from other users,
/// relative to `dir`. `go_on` is told each entry before it is looked at
/// (for progress); `None` when there is none, or once `go_on` says stop.
pub fn first_closed_off(
    dir: &Path,
    name: &std::ffi::OsStr,
    closed: &dyn Fn(&Path) -> bool,
    go_on: &mut dyn FnMut(&Path) -> bool,
) -> Option<PathBuf> {
    let mut todo = vec![PathBuf::from(name)];
    while let Some(rel) = todo.pop() {
        let full = dir.join(&rel);
        if !go_on(&full) {
            return None;
        }
        let Ok(m) = std::fs::symlink_metadata(&full) else {
            continue;
        };
        if m.file_type().is_symlink() || is_reparse(&m) {
            continue;
        }
        if closed(&full) {
            return Some(rel);
        }
        if m.is_dir() {
            let Ok(rd) = std::fs::read_dir(&full) else {
                continue;
            };
            // a folder with very many entries: asked again while listing
            for (i, e) in rd.flatten().enumerate() {
                if i % 1024 == 1023 && !go_on(&full) {
                    return None;
                }
                todo.push(rel.join(e.file_name()));
            }
        }
    }
    None
}

/// Says yes at most once per `gap`, for progress that need not be shown
/// more often.
pub struct Every {
    gap: std::time::Duration,
    last: Option<std::time::Instant>,
}

impl Every {
    pub fn new(gap: std::time::Duration) -> Self {
        Self { gap, last: None }
    }

    /// Whether it is time at `now` (the first time always is).
    pub fn due(&mut self, now: std::time::Instant) -> bool {
        let due = self.last.is_none_or(|l| now.duration_since(l) >= self.gap);
        if due {
            self.last = Some(now);
        }
        due
    }
}

/// The first item in the local folder `dir/name` (the item itself first) whose
/// name Win32 would read as another (a trailing dot or space), as a path;
/// `None` elsewhere, when there is none, or once `stop` says so. Links and
/// reparse points are not looked into, and a folder of such a name is
/// reported, never opened (a plain path would open its look-alike).
pub fn first_alias_below(
    dir: &Path,
    name: &std::ffi::OsStr,
    stop: &dyn Fn() -> bool,
) -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    // (path, whether it may be a folder to open): the listing already knows
    // what each entry is, so a file is never stat'ed
    let first = dir.join(name);
    let mut todo = vec![(
        first.clone(),
        std::fs::symlink_metadata(&first).is_ok_and(|m| m.is_dir()),
    )];
    while let Some((p, is_dir)) = todo.pop() {
        if stop() {
            return None;
        }
        if p.file_name()
            .is_some_and(|n| crate::platform::part_is_alias(&n.to_string_lossy()))
        {
            return Some(p);
        }
        if !is_dir || std::fs::symlink_metadata(&p).is_ok_and(|m| is_reparse(&m)) {
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&p) else {
            continue;
        };
        todo.extend(rd.flatten().map(|e| {
            let dir = e.file_type().is_ok_and(|t| t.is_dir() && !t.is_symlink());
            (p.join(e.file_name()), dir)
        }));
    }
    None
}

/// Why a transfer must not start: a local side that a plain path (tar, ssh,
/// the stage folder) would read as another item. Windows only. The names are
/// checked before anything is sent.
fn alias_refusal(spec: &TransferSpec, stop: &dyn Fn() -> bool) -> Option<String> {
    if !cfg!(windows) {
        return None;
    }
    if matches!(spec.src, Side::Local) {
        if let Err(why) = crate::platform::plain_only(&spec.src_dir) {
            return Some(why);
        }
        for name in &spec.names {
            if let Some(p) = first_alias_below(&spec.src_dir, name, stop) {
                return crate::platform::plain_only(&p).err();
            }
        }
    }
    if matches!(spec.dst, Side::Local)
        && let Err(why) = crate::platform::plain_only(&spec.dest_dir)
    {
        return Some(why);
    }
    None
}

/// Windows: a junction or other reparse point, not looked into.
fn is_reparse(m: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        m.file_attributes() & 0x400 != 0 // FILE_ATTRIBUTE_REPARSE_POINT
    }
    #[cfg(not(windows))]
    {
        let _ = m;
        false
    }
}

/// What to tell after an upload when `item` was shut off from other users
/// here: the server unpacks with its own default permissions.
pub fn closed_off_warning(item: &Path) -> String {
    crate::tr!(
        "서버에서는 기본 권한으로 풀림: 이 PC에서 권한을 따로 정해 둔 항목({} 등)도 서버에서는 다른 사용자가 읽을 수 있음. 필요하면 서버에서 chmod로 막으세요",
        "Unpacked with the server's default permissions: items with their own access rules here ({} and maybe more) may be readable by other users there. Use chmod on the server if needed",
        item.display()
    )
}

/// Whether the rules of the item at `p` were cut off from its folder's and
/// set apart (Windows): it was shut off from other users on purpose.
#[cfg(windows)]
fn closed_here(p: &Path) -> bool {
    crate::platform::has_own_rules(p).unwrap_or(false)
}

#[cfg(not(windows))]
fn closed_here(_: &Path) -> bool {
    false
}

/// Windows upload (its ssh.exe hangs when fed data on stdin): tar the item
/// into a local package in a folder of `temp` that is closed to others, scp the
/// package into the stage, unpack it there. `open`: set when the folder could
/// not be closed.
fn send_up_packaged(
    d: &RemoteSession,
    src_dir: &Path,
    name: &OsString,
    stage: &[u8],
    temp: &Path,
    cancel: &AtomicBool,
    open: &mut bool,
) -> Result<(), String> {
    if !crate::platform::tar_reads(name) {
        return Err(crate::tr!(
            "이 Windows의 코드 페이지에 없는 글자가 이름에 있어 보내지 않음 (다른 파일이 갈 수 있음). 이름을 바꿔서 올리세요",
            "Not sent: this Windows' code page lacks some characters of the name, so another file could be picked. Rename it first"
        ));
    }
    let folder = crate::temp_copy::folder(crate::temp_copy::PACKAGE, temp).map_err(|e| {
        crate::tr!(
            "임시 파일을 만들 수 없음: {e}",
            "Cannot create temp file: {e}"
        )
    })?;
    *open = !crate::temp_copy::is_private(&folder);
    let pkg = folder.path().join("package.tar");
    if !crate::platform::tar_reads(pkg.as_os_str()) {
        return Err(crate::tr!(
            "임시 폴더 경로에 이 Windows의 코드 페이지에 없는 글자가 있어 보낼 수 없음. TEMP를 영문 경로로 바꾸세요: {}",
            "Cannot send: this Windows' code page lacks some characters of the temp folder's path. Set TEMP to a plain path: {}",
            pkg.display()
        ));
    }
    let mut item = OsString::from("./");
    item.push(name);
    let mut tar: Vec<OsString> = ["tar", "-cf"].map(OsString::from).to_vec();
    tar.push(pkg.as_os_str().to_os_string());
    tar.push("-C".into());
    tar.push(src_dir.as_os_str().to_os_string());
    tar.push(item);
    // Esc during a step: the next one never starts
    let stopped = || {
        cancel
            .load(Ordering::Relaxed)
            .then(|| crate::i18n::t("취소됨", "Cancelled").to_string())
    };
    let packed = d.run_local(&tar, cancel);
    // an NTSTATUS (0xC0000005 …): tar.exe itself crashed, as some versions do
    // on names the code page lacks
    if packed.code.is_some_and(|c| c < 0) && packed.stderr.trim_ascii().is_empty() {
        return Err(crate::tr!(
            "Windows의 tar.exe가 중단됨. 안에 이모지처럼 이 Windows의 코드 페이지에 없는 글자가 든 이름이 있으면 바꿔서 올리세요",
            "Windows' tar.exe crashed. If a name inside has characters this Windows' code page lacks (such as emoji), rename it first"
        ));
    }
    ran(packed)?;
    if let Some(e) = stopped() {
        return Err(e);
    }
    let remote_pkg = cat(&[&into_dir(stage), pkg_name(&os_bytes(name))]);
    let argv = crate::remote::scp_argv(
        &crate::remote::Endpoint::Local(&pkg),
        &crate::remote::Endpoint::Remote(&d.target, &remote_pkg),
        d.scp_mode,
    )?;
    ran(d.scp_cancellable(&argv, cancel).map_err(|e| e.message())?)?;
    if let Some(e) = stopped() {
        return Err(e);
    }
    let cmd = unpack_cmd(stage, pkg_name(&os_bytes(name)), is_mac(Some(d)));
    ran(d.exec_cancellable(&cmd, cancel).map_err(|e| e.message())?).map(drop)
}

/// Local `tar` unpacking stdin into `stage`.
/// On Windows the stream is unpacked in this process instead
/// ([`crate::untar`]): tar.exe composes decomposed names and reads them in
/// the code page, and NTFS keeps no POSIX ACLs or xattrs anyway.
pub fn local_tar_in(stage: &Path, meta: TarMeta) -> Vec<OsString> {
    if cfg!(windows) {
        return vec![crate::untar::UNTAR.into(), stage.as_os_str().to_os_string()];
    }
    let mut v: Vec<OsString> = if meta.dot_files {
        let mut v = MAC_TAR_IN.map(OsString::from).to_vec();
        let rule = stand_in_rule(&stand_in(&os_bytes(stage.as_os_str())));
        v.extend(["-s".into(), rule.into()]);
        v
    } else {
        vec!["tar".into()]
    };
    if meta.acls {
        v.push("--acls".into());
    }
    if meta.xattrs {
        v.extend(["--xattrs", "--xattrs-include=user.*"].map(OsString::from));
    }
    v.extend(["-xpof", "-"].map(OsString::from));
    v.push("-C".into());
    v.push(stage.as_os_str().to_os_string());
    v
}

/// `dir` with exactly one trailing `/`.
fn into_dir(dir: &[u8]) -> Vec<u8> {
    let mut d = dir.to_vec();
    while d.len() > 1 && d.ends_with(b"/") {
        d.pop();
    }
    if d != b"/" {
        d.push(b'/');
    }
    d
}

/// Create a private (mode 700) staging dir in the physical `dest_dir`,
/// after checking that nobody else can swap entries in it or any parent
/// ([`safe_dirs_check`], exit [`UNSAFE_DIR`]). Prints the physical
/// directory and the staging path, each NUL-terminated.
pub fn stage_cmd(os: &RemoteOs, dest_dir: &[u8]) -> Vec<u8> {
    // Without GNU -T, placing cannot be made race-free against names other
    // users create, so a sticky (shared) destination is refused there.
    let sticky: &[u8] = if matches!(os, RemoteOs::Linux) {
        b""
    } else {
        b"k=$(find \"$d0\" -prune -perm -1000) || exit 1; [ -z \"$k\" ] || exit 37; "
    };
    cat(&[
        b"cd -- ",
        &sh_quote(dest_dir),
        b" || exit 1; d0=$(pwd -P && echo x) || exit 1; d0=${d0%?x}; ",
        sticky,
        &safe_dirs_check(os, b"\"$d0\""),
        b"case $d0 in /) t=/",
        STAGE_PREFIX.as_bytes(),
        b"XXXXXX;; *) t=$d0/",
        STAGE_PREFIX.as_bytes(),
        b"XXXXXX;; esac; d=$(mktemp -d \"$t\") || exit 1; printf '%s\\0%s\\0' \"$d0\" \"$d\"",
    ])
}

/// The physical destination and staging path printed by [`stage_cmd`]. The
/// staging path must be a direct child of that directory with the staging
/// prefix (anything else is refused, so a confused reply can never become
/// an `rm -rf` target).
pub fn parse_stage(stdout: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    let mut f = stdout.split(|&b| b == 0);
    let (dir, stage) = (f.next()?, f.next()?);
    if f.next() != Some(&b""[..]) || f.next().is_some() || dir.first() != Some(&b'/') {
        return None;
    }
    let prefix = cat(&[&into_dir(dir), STAGE_PREFIX.as_bytes()]);
    let rest = stage.strip_prefix(prefix.as_slice())?;
    (!rest.is_empty() && !rest.contains(&b'/')).then(|| (dir.to_vec(), stage.to_vec()))
}

/// [`placing_cmd`]: what was to be replaced is not what the user agreed to.
pub const CHANGED_SINCE: i32 = 55;
/// [`placing_cmd`]: placed; what it replaced is still in the stage.
pub const OLD_KEPT: i32 = 54;

/// How a received item is put in place on a server.
#[derive(Default, Clone, Copy)]
pub struct Placing<'a> {
    pub replace: bool,
    /// Without `mv -T`: leave what is replaced in the stage ([`OLD_KEPT`]).
    pub keep_old: bool,
    /// Replace only this: the [`identity_cmd`] answer and the name.
    pub approved: Option<(&'a [u8], &'a [u8])>,
    /// Its [`ctime_cmd`] answer then; `None`: it could not be read.
    pub approved_ctime: Option<&'a [u8]>,
    /// Tell, however it ends, what is at the target then: its inode and
    /// ctime, ended by a NUL ([`parse_identity`]).
    pub stamp: bool,
}

/// `path` without its last name.
fn parent_of(path: &[u8]) -> &[u8] {
    match path.iter().rposition(|&c| c == b'/') {
        Some(0) => b"/",
        Some(i) => &path[..i],
        None => b".",
    }
}

/// [`place_cmd`] with the checks of `how`.
pub fn placing_cmd(os: &RemoteOs, from: &[u8], to: &[u8], stage: &[u8], how: &Placing) -> Vec<u8> {
    let mut cmd = Vec::new();
    if how.stamp {
        // a trap: read after all the body does, whichever way it leaves
        cmd = cat(&[
            b"hdir_to=",
            &sh_quote(to),
            b"; hdir_after() { printf '%s\\0' \"$(",
            ctime_cmd(os),
            b" -- \"$hdir_to\" 2>/dev/null)\"; }; trap hdir_after EXIT; ",
        ]);
    }
    if let Some((approved, name)) = how.approved {
        cmd = cat(&[
            &cmd,
            b"i=$( ",
            &identity_cmd(os, parent_of(to), name),
            b" ); [ \"$i\" = ",
            &sh_quote(approved),
            format!(" ] || exit {CHANGED_SINCE}; ").as_bytes(),
        ]);
    }
    if let Some(ctime) = how.approved_ctime {
        cmd = cat(&[
            &cmd,
            b"[ \"$(",
            ctime_cmd(os),
            b" -- ",
            &sh_quote(to),
            b" 2>/dev/null)\" = ",
            &sh_quote(ctime),
            format!(" ] || exit {CHANGED_SINCE}; ").as_bytes(),
        ]);
    }
    cat(&[
        &cmd,
        &place_body(os, from, to, stage, how.replace, how.keep_old),
    ])
}

/// Inode and ctime of one entry: a rewrite that puts size and modification
/// time back still changes it. A rename and a removed hard link do too, so
/// it is read after those.
fn ctime_cmd(os: &RemoteOs) -> &'static [u8] {
    match os {
        RemoteOs::Bsd => b"TZ=UTC0 stat -f '%i:%Fc'",
        RemoteOs::Linux | RemoteOs::Other(_) => b"TZ=UTC0 stat -c '%i:%z'",
    }
}

/// What `dir/name` is now: a link's target, or a checksum of the inodes,
/// sizes and modification times of the tree. A rename does not change it.
///
/// With `stat`: `%y` has nanoseconds on GNU and busybox (whose `%.9Y` is
/// whole seconds). Without it, what `ls` shows (times to the minute).
pub fn identity_cmd(os: &RemoteOs, dir: &[u8], name: &[u8]) -> Vec<u8> {
    let stat: &[u8] = match os {
        RemoteOs::Bsd => b"stat -f '%d:%i:%z:%Fm:%N'",
        RemoteOs::Linux | RemoteOs::Other(_) => b"stat -c '%d:%i:%s:%y:%n'",
    };
    let n = cat(&[b"./", &sh_quote(name)]);
    cat(&[
        b"cd -- ",
        &sh_quote(dir),
        b" || exit 1; if [ -L ",
        &n,
        b" ]; then printf 'l '; readlink ",
        &n,
        b"; else export LC_ALL=C TZ=UTC0; s=$(find ",
        &n,
        b" -exec ",
        stat,
        b" {} + 2>/dev/null) && [ -n \"$s\" ] || s=$(find ",
        &n,
        b" -exec ls -lnid {} \\;) || exit 1; [ -n \"$s\" ] || exit 1; \
          printf '%s\\n' \"$s\" | sort | cksum; fi",
    ])
}

/// [`identity_cmd`], [`ctime_cmd`] and [`count_cmd`] in one round trip.
pub fn recheck_cmd(os: &RemoteOs, dir: &[u8], name: &[u8]) -> Vec<u8> {
    cat(&[
        b"( ",
        &identity_cmd(os, dir, name),
        b" ); printf '\\0'; ",
        ctime_cmd(os),
        b" -- ",
        &sh_quote(&cat(&[&into_dir(dir), name])),
        b" 2>/dev/null; printf '\\0'; ( ",
        &count_cmd(dir, name),
        b" )",
    ])
}

/// What a command printed, without the newlines at its end (as `$(...)`
/// drops them); `None` when nothing is left.
fn told(out: &[u8]) -> Option<Vec<u8>> {
    let end = out.iter().rposition(|&c| c != b'\n')? + 1;
    Some(out[..end].to_vec())
}

/// [`told`] of what stands before the first NUL.
pub fn parse_identity(stdout: &[u8]) -> Option<Vec<u8>> {
    let end = stdout.iter().position(|&c| c == 0)?;
    told(&stdout[..end])
}

/// What [`recheck_cmd`] printed: identity, ctime, entry count.
pub fn parse_recheck(stdout: &[u8]) -> Option<(Vec<u8>, Vec<u8>, u64)> {
    let mut parts = stdout.split(|&c| c == 0);
    let (id, ctime) = (told(parts.next()?)?, told(parts.next()?)?);
    let count = std::str::from_utf8(parts.next()?).ok()?;
    Some((id, ctime, count.trim().parse().ok()?))
}

/// What the user is asked to replace: [`identity_cmd`], then [`ctime_cmd`]
/// (which catches a rewrite that put size and modification time back).
pub fn approval_cmd(os: &RemoteOs, dir: &[u8], name: &[u8]) -> Vec<u8> {
    cat(&[
        b"( ",
        &identity_cmd(os, dir, name),
        b" ) || exit 1; printf '\\0'; ",
        ctime_cmd(os),
        b" -- ",
        &sh_quote(&cat(&[&into_dir(dir), name])),
        b" 2>/dev/null; true",
    ])
}

/// The identity, and the ctime where it could be read.
pub fn parse_approval(stdout: &[u8]) -> Option<(Vec<u8>, Option<Vec<u8>>)> {
    let mut parts = stdout.split(|&c| c == 0);
    let id = told(parts.next()?)?;
    Some((id, parts.next().and_then(told)))
}

/// Ask a server for the [`identity_cmd`] of `dir/name`; Esc stops it.
fn identity_of(s: &RemoteSession, dir: &[u8], name: &[u8], cancel: &AtomicBool) -> Option<Vec<u8>> {
    let out = s
        .exec_cancellable(&identity_cmd(&s.os, dir, name), cancel)
        .ok()?;
    (out.code == Some(0)).then(|| told(&out.stdout)).flatten()
}

/// Rename `from` onto `to`, never following `to`, then remove the (empty)
/// staging dir `stage` ([`STAGE_LEFT`] when that fails).
///
/// `replace` (the user approved overwriting): a symlink at `to`, even one to
/// a directory, is set aside in the stage and replaced as a link (and put
/// back if the rename fails); a real directory there is refused
/// ([`DIR_APPEARED`]).
///
/// Not `replace` (`to` was free when checked): anything there now is kept
/// ([`APPEARED`]). A regular file is placed with `ln` (which never
/// replaces) and the staged name removed; where hard links do not work it
/// is refused ([`NO_SAFE_RENAME`]) rather than raced. Other kinds are
/// renamed after a last check (rename(2) cannot replace a file or a
/// non-empty directory with a directory).
pub fn place_cmd(os: &RemoteOs, from: &[u8], to: &[u8], stage: &[u8], replace: bool) -> Vec<u8> {
    place_body(os, from, to, stage, replace, false)
}

fn place_body(
    os: &RemoteOs,
    from: &[u8],
    to: &[u8],
    stage: &[u8],
    replace: bool,
    keep_old: bool,
) -> Vec<u8> {
    let (f, t, st) = (sh_quote(from), sh_quote(to), sh_quote(stage));
    // The set-aside link gets a one-letter name that differs from the
    // staged item's own name, so they can never collide.
    let base = from.rsplit(|&c| c == b'/').next().unwrap_or_default();
    let spare: &[u8] = if base == b"o" { b"p" } else { b"o" };
    let aside = sh_quote(&cat(&[&into_dir(stage), spare]));
    let inside = sh_quote(&cat(&[&into_dir(to), base]));
    let there: &[u8] = b"if [ -e $T ] || [ -L $T ]; then exit 48; fi; ";
    let linux = matches!(os, RemoteOs::Linux);
    let body: Vec<u8> = match (replace, linux) {
        // GNU -T: the target is never taken as a directory to move into, so
        // a link there (even to a directory) is replaced in one rename.
        (true, true) => b"if [ -d $T ] && [ ! -L $T ]; then exit 47; fi; \
                          mv -fT -- $F $T || exit 1; "
            .to_vec(),
        // No -T: whatever is at the target is first set aside in the stage
        // (a fresh name there), then the item goes in with -n, which never
        // writes over anything. Whether it landed on the name itself (and
        // not in a folder or a link to one that took the name meanwhile) is
        // checked by inode; if not, it is taken back and the set-aside item
        // stays in the stage ([`ASIDE_LEFT`]) rather than being lost.
        (true, false) => b"set -- $(ls -di -- $F) || exit 1; i=$1; s=; \
              if [ -e $T ] || [ -L $T ]; then \
              if [ -d $T ] && [ ! -L $T ]; then exit 47; fi; \
              mv -n -- $T $A || exit 1; \
              if [ -d $A ] && [ ! -L $A ]; then mv -n -- $A $T; exit 47; fi; \
              if [ -e $T ] || [ -L $T ]; then mv -n -- $A $T; exit 1; fi; s=1; fi; \
              mv -n -- $F $T || { if [ -n \"$s\" ]; then \
              if [ -e $T ] || [ -L $T ]; then exit 50; fi; mv -n -- $A $T; \
              if [ -e $A ] || [ -L $A ]; then exit 50; fi; fi; exit 1; }; \
              set -- $(ls -di -- $T 2>/dev/null) x; \
              if [ \"$1\" != \"$i\" ] || [ -e $F ] || [ -L $F ]; then \
              if [ ! -e $F ] && [ ! -L $F ]; then mv -n -- $I $F; fi; \
              if [ -n \"$s\" ]; then exit 50; fi; exit 48; fi; "
            .to_vec(),
        // Nothing is ever renamed over a name that may have been taken: a
        // file is hard-linked, a symlink re-created (both fail when the name
        // exists), a directory renamed with -T (which cannot replace a file,
        // a link or a non-empty directory).
        (false, true) => cat(&[
            there,
            b"if [ -L $F ]; then l=$(readlink -- $F && echo x) || exit 1; l=${l%?x}; \
              if ln -sT -- \"$l\" $T 2>/dev/null; then rm -f -- $F; else ",
            there,
            b"exit 1; fi; \
              elif [ -f $F ]; then \
              if ln -T -- $F $T 2>/dev/null; then rm -f -- $F; else ",
            there,
            b"exit 49; fi; \
              elif [ -d $F ]; then mv -nT -- $F $T 2>/dev/null || { ",
            there,
            b"exit 1; }; \
              if [ -e $F ] || [ -L $F ]; then exit 48; fi; \
              else exit 49; fi; ",
        ]),
        // Without -T, `ln` and `mv` go into a directory that appeared
        // meanwhile: that is detected afterwards (`-ef`, the link's own
        // target, the inode), undone and refused; `ln -n` never follows a
        // link that appeared there.
        (false, false) => cat(&[
            there,
            b"if [ -L $F ]; then l=$(readlink -- $F && echo x) || exit 1; l=${l%?x}; \
              if ln -sn -- \"$l\" $T 2>/dev/null; then \
              r=$(readlink -- $T 2>/dev/null && echo x); \
              if [ -L $T ] && [ \"${r%?x}\" = \"$l\" ]; then rm -f -- $F; else \
              b=${l##*/}; if [ -n \"$b\" ]; then \
              q=$(readlink -- $T/\"$b\" 2>/dev/null && echo x); \
              if [ -L $T/\"$b\" ] && [ \"${q%?x}\" = \"$l\" ]; then rm -f -- $T/\"$b\"; fi; fi; \
              exit 48; fi; else ",
            there,
            b"exit 1; fi; \
              elif [ -f $F ]; then \
              if ln -- $F $T 2>/dev/null; then \
              if [ $T -ef $F ]; then rm -f -- $F; else rm -f -- $I; exit 48; fi; else ",
            there,
            b"exit 49; fi; \
              elif [ -d $F ]; then set -- $(ls -di -- $F) || exit 1; i=$1; \
              mv -- $F $T || exit 1; set -- $(ls -di -- $T) || exit 1; \
              if [ \"$1\" != \"$i\" ]; then mv -- $I $F; exit 48; fi; \
              else exit 49; fi; ",
        ]),
    };
    // without `mv -T` the old one was set aside: it goes now, or later
    let body = match (replace && !linux, keep_old) {
        (false, _) => body,
        (true, false) => cat(&[&body, b"if [ -n \"$s\" ]; then rm -f -- $A; fi; "]),
        (true, true) => cat(&[
            &body,
            format!("if [ -n \"$s\" ]; then exit {OLD_KEPT}; fi; ").as_bytes(),
        ]),
    };
    let body = fill(
        &body,
        &[(b"$T", &t), (b"$F", &f), (b"$A", &aside), (b"$I", &inside)],
    );
    cat(&[&body, b"rmdir -- ", &st, b" || exit 46"])
}

/// `text` with every slot replaced by its bytes, in one pass (a path that
/// itself contains `$F` is never substituted again).
fn fill(text: &[u8], slots: &[(&[u8], &[u8])]) -> Vec<u8> {
    let mut o = Vec::with_capacity(text.len());
    let mut i = 0;
    'outer: while i < text.len() {
        for (slot, with) in slots {
            if text[i..].starts_with(slot) {
                o.extend_from_slice(with);
                i += slot.len();
                continue 'outer;
            }
        }
        o.push(text[i]);
        i += 1;
    }
    o
}

/// The `stat` calls of a fingerprint: of the top entry (without its ctime)
/// and of what is below it.
fn stat_words(os: &RemoteOs) -> (&'static [u8], &'static [u8]) {
    match os {
        RemoteOs::Bsd => (
            b"stat -f '%d:%i:%z:%Fm:%N'",
            b"stat -f '%d:%i:%z:%Fm:%Fc:%N'",
        ),
        RemoteOs::Linux | RemoteOs::Other(_) => (
            b"stat -c '%d:%i:%s:%.9Y:%n'",
            b"stat -c '%d:%i:%s:%.9Y:%.9Z:%n'",
        ),
    }
}

/// A checksum over `dev:inode:size:mtime:ctime:name` (nanoseconds) of
/// `dir/name` and everything under it, links not followed: any change to
/// the tree (content, a rename, a new file) changes it.
pub fn stamp_cmd(os: &RemoteOs, dir: &[u8], name: &[u8]) -> Vec<u8> {
    // The top entry leaves out its ctime: setting it aside before deletion
    // (a rename) changes that, and nothing else.
    let (top, fmt) = stat_words(os);
    let n = cat(&[b"./", &sh_quote(name)]);
    cat(&[
        b"cd -- ",
        &sh_quote(dir),
        b" || exit 1; c=$(",
        ctime_fmt(os),
        &n,
        b") || exit 1; t=$(",
        top,
        b" -- ",
        &n,
        b") || exit 1; s=$(find ",
        &n,
        b" -mindepth 1 -exec ",
        fmt,
        b" {} +) || exit 1; printf '%s ' \"$c\"; \
          printf '%s\\n%s\\n' \"$t\" \"$s\" | LC_ALL=C sort | cksum",
    ])
}

/// Print how many entries the tree at `dir/name` has (itself included,
/// links not followed); names with newlines count once.
pub fn count_cmd(dir: &[u8], name: &[u8]) -> Vec<u8> {
    let n = cat(&[b"./", &sh_quote(name)]);
    cat(&[
        b"cd -- ",
        &sh_quote(dir),
        b" || exit 1; [ -e ",
        &n,
        b" ] || [ -L ",
        &n,
        b" ] || exit 1; n=$(find ",
        &n,
        b" -exec sh -c 'for f do printf .; done' sh {} + | wc -c) || exit 1; echo $((n))",
    ])
}

/// `stat` printing the ctime (nanoseconds) of the path that follows.
fn ctime_fmt(os: &RemoteOs) -> &'static [u8] {
    match os {
        RemoteOs::Bsd => b"stat -f %Fc -- ",
        RemoteOs::Linux | RemoteOs::Other(_) => b"stat -c %.9Z -- ",
    }
}

/// [`quarantine_cmd`]: the item changed since it was fingerprinted.
pub const SOURCE_CHANGED: i32 = 50;

/// Prefix of the dir a remote source is set aside in before deletion.
pub const QUARANTINE_PREFIX: &str = ".hdir-del.";

/// Move `dir/name` into a fresh private `dir/.hdir-del.XXXXXX` (printed,
/// NUL-terminated, relative to `dir`). The name inside stays `name`.
///
/// Refused when someone else could swap that dir before it is deleted from
/// (the physical `dir` and its parents fail [`safe_dirs_check`]:
/// [`UNSAFE_DIR`]), and when the item's ctime is no longer `ctime` (its
/// fingerprint's top entry, which the rename itself would change:
/// [`SOURCE_CHANGED`]), and for the home, or a directory containing it
/// ([`crate::remote::DELETE_PROTECTED`]), before anything moves.
pub fn quarantine_cmd(os: &RemoteOs, dir: &[u8], name: &[u8], ctime: &[u8]) -> Vec<u8> {
    cat(&[
        b"cd -- ",
        &sh_quote(dir),
        b" || exit 1; d0=$(pwd -P && echo x) || exit 1; d0=${d0%?x}; ",
        &safe_dirs_check(os, b"\"$d0\""),
        b"c=$(",
        ctime_fmt(os),
        b"./",
        &sh_quote(name),
        b") || exit 1; [ \"$c\" = ",
        &sh_quote(ctime),
        b" ] || exit 50; ",
        // never set aside the home, `/` or a parent of the home: the delete
        // would refuse it and leave it in the quarantine
        b"h=$(cd -- \"$HOME\" && pwd -P && echo x) || exit 42; h=${h%?x}; \
          if [ -d ./",
        &sh_quote(name),
        b" ] && [ ! -L ./",
        &sh_quote(name),
        b" ]; then p=$(cd -- ./",
        &sh_quote(name),
        b" && pwd -P && echo x) || exit 1; p=${p%?x}; \
          case \"$h/\" in \"$p\"/*) exit 42;; esac; fi; q=$(mktemp -d ",
        QUARANTINE_PREFIX.as_bytes(),
        b"XXXXXX) || exit 1; mv -- ./",
        &sh_quote(name),
        b" \"$q/\" || { rmdir -- \"$q\"; exit 1; }; printf '%s\\0' \"$q\"",
    ])
}

/// The dir name printed by [`quarantine_cmd`]: the prefix plus something,
/// no `/` (never anything else, so it cannot point elsewhere).
pub fn parse_quarantine(stdout: &[u8]) -> Option<Vec<u8>> {
    let end = stdout.iter().position(|&b| b == 0)?;
    let q = &stdout[..end];
    let rest = q.strip_prefix(QUARANTINE_PREFIX.as_bytes())?;
    (!rest.is_empty() && !rest.contains(&b'/') && stdout.len() == end + 1).then(|| q.to_vec())
}

/// After a failed same-server move into `stage`: put `stage/name` back to
/// `src` without replacing anything there ([`place_cmd`], so [`APPEARED`]
/// when `src` was taken meanwhile and the stage then stays), or just remove
/// the stage when the item never got there.
pub fn unmove_cmd(os: &RemoteOs, stage: &[u8], name: &[u8], src: &[u8]) -> Vec<u8> {
    let staged = cat(&[&into_dir(stage), name]);
    let q = sh_quote(&staged);
    cat(&[
        b"if [ -e ",
        &q,
        b" ] || [ -L ",
        &q,
        b" ]; then ",
        &place_cmd(os, &staged, src, stage, false),
        b"; else rmdir -- ",
        &sh_quote(stage),
        b"; fi",
    ])
}

fn id_fmt(os: &RemoteOs) -> &'static [u8] {
    match os {
        RemoteOs::Bsd => b"stat -f '%d:%i' -- ",
        RemoteOs::Linux | RemoteOs::Other(_) => b"stat -c '%d:%i' -- ",
    }
}

/// `dev:inode` of the physical `dir` and of every parent up to `/`, one
/// per line.
pub fn chain_cmd(os: &RemoteOs, dir: &[u8]) -> Vec<u8> {
    cat(&[
        b"cd -- ",
        &sh_quote(dir),
        b" || exit 1; c=$(pwd -P && echo x) || exit 1; c=${c%?x}; while :; do ",
        id_fmt(os),
        b"\"$c\" || exit 1; [ \"$c\" = / ] && break; c=${c%/*}; [ -n \"$c\" ] || c=/; done",
    ])
}

/// `dev:inode` of `path` when it is a real directory, else nothing.
pub fn dir_id_cmd(os: &RemoteOs, path: &[u8]) -> Vec<u8> {
    let q = sh_quote(path);
    cat(&[
        b"if [ -d ",
        &q,
        b" ] && [ ! -L ",
        &q,
        b" ]; then ",
        id_fmt(os),
        &q,
        b"; fi",
    ])
}

/// Remove a staging dir and whatever a failed transfer left in it.
pub fn unstage_cmd(stage: &[u8]) -> Vec<u8> {
    cat(&[b"rm -rf -- ", &sh_quote(stage)])
}

/// Copy `src` into `dir` on the same host.
pub fn cp_cmd(os: &RemoteOs, src_dir: &[u8], name: &[u8], id: &[u8], dir: &[u8]) -> Vec<u8> {
    cp_keep_cmd(os, src_dir, name, id, dir, false)
}

/// [`cp_cmd`]; `xattrs`: GNU cp keeps extended attributes too, and fails
/// when it cannot (`-p` alone drops them).
pub fn cp_keep_cmd(
    os: &RemoteOs,
    src_dir: &[u8],
    name: &[u8],
    id: &[u8],
    dir: &[u8],
    xattrs: bool,
) -> Vec<u8> {
    let cp: &[u8] = if xattrs {
        b"cp -Rp --preserve=xattr -- ./"
    } else {
        b"cp -Rp -- ./"
    };
    cat(&[
        &in_src_dir(os, src_dir, id),
        cp,
        &sh_quote(name),
        b" ",
        &sh_quote(&into_dir(dir)),
    ])
}

/// Enter `src_dir` and make sure it is still the folder `id` names
/// ([`SRC_MOVED`]), so what follows works relative to exactly that folder.
fn in_src_dir(os: &RemoteOs, src_dir: &[u8], id: &[u8]) -> Vec<u8> {
    cat(&[
        b"cd -- ",
        &sh_quote(src_dir),
        b" || exit 1; i=$(",
        dir_id_fmt(os),
        b".) || exit 1; [ \"$i\" = ",
        &sh_quote(id),
        b" ] || exit 51; ",
    ])
}

/// [`host_mv_cmd`]: not a file, folder or link (a FIFO, a device).
pub const SPECIAL: i32 = 52;

/// Rename `src_dir/name` to `into` on the same server, relative to the
/// checked source folder; special files are refused ([`SPECIAL`]) before
/// anything moves, as the place step could not put them anywhere.
pub fn host_mv_cmd(os: &RemoteOs, src_dir: &[u8], name: &[u8], id: &[u8], into: &[u8]) -> Vec<u8> {
    let n = cat(&[b"./", &sh_quote(name)]);
    cat(&[
        &in_src_dir(os, src_dir, id),
        b"if [ -L ",
        &n,
        b" ] || [ -f ",
        &n,
        b" ] || [ -d ",
        &n,
        b" ]; then :; else exit 52; fi; mv -- ",
        &n,
        b" ",
        &sh_quote(into),
    ])
}

// ---- running ----

enum Route<'a> {
    Up(&'a RemoteSession),
    Down(&'a RemoteSession),
    SameHost(&'a RemoteSession),
    Between(&'a RemoteSession, &'a RemoteSession),
}

fn same_address(a: &RemoteSession, b: &RemoteSession) -> bool {
    a.target.host == b.target.host && a.target.port == b.target.port
}

/// Do two connections lead to one server, for a transfer to `dest`? Panels
/// connected one after the other have one each. The address is the same, and
/// on both the machine tells the same boot ([`HOST_ID_CMD`]), the user is the
/// same and `dest` is the same folder: two containers of one computer share
/// its boot. What cannot be told counts as two.
fn one_server(a: &RemoteSession, b: &RemoteSession, dest: &Path) -> bool {
    if std::ptr::eq(a, b) {
        return true;
    }
    if !same_address(a, b) || a.os != b.os || a.is_sftp() || b.is_sftp() {
        return false;
    }
    let told = |s: &RemoteSession| {
        s.exec(&where_cmd(&s.os, dest))
            .ok()
            .filter(|o| o.code == Some(0))
    };
    told(a).is_some_and(|one| told(b).is_some_and(|two| one.stdout == two.stdout))
}

/// The boot of the machine, the user and the folder `dir`, for
/// [`one_server`]; fails where one of them cannot be told.
fn where_cmd(os: &RemoteOs, dir: &Path) -> Vec<u8> {
    let dir = b(&crate::remote_look::followed(dir));
    cat(&[
        b"b=$(",
        HOST_ID_CMD,
        b") && [ -n \"$b\" ] && u=$(id -u) && d=$(",
        dir_id_fmt(os),
        &sh_quote(&dir),
        b") && printf '%s\\n' \"$b\" \"$u\" \"$d\"",
    ])
}

fn route(spec: &TransferSpec) -> Result<Route<'_>, String> {
    Ok(match (spec.src.session(), spec.dst.session()) {
        (None, None) => {
            return Err(crate::tr!(
                "로컬 간 복사는 원격 전송이 아님",
                "Copying between local folders is not a remote transfer"
            ));
        }
        (None, Some(d)) => Route::Up(d),
        (Some(s), None) => Route::Down(s),
        (Some(s), Some(d)) if one_server(s, d, &spec.dest_dir) => Route::SameHost(s),
        (Some(s), Some(d)) => Route::Between(s, d),
    })
}

/// A remote path as bytes (see [`crate::platform::remote_bytes`]).
fn b(p: &Path) -> Vec<u8> {
    crate::platform::remote_bytes(p.as_os_str()).into_owned()
}

fn code_err(out: &CmdOutput) -> String {
    first_line(
        &out.stderr,
        &crate::tr!("종료 코드 {}", "exit code {}", out.code.unwrap_or(-1)),
    )
}

fn ran(out: CmdOutput) -> Result<CmdOutput, String> {
    if out.code == Some(0) {
        Ok(out)
    } else {
        Err(code_err(&out))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Missing,
    Dir,
    Other,
}

fn kind(side: &Side, path: &Path) -> Result<Kind, String> {
    match side {
        Side::Local => match std::fs::symlink_metadata(path) {
            Ok(m) if m.is_dir() => Ok(Kind::Dir),
            Ok(_) => Ok(Kind::Other),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Kind::Missing),
            Err(e) => Err(e.to_string()),
        },
        Side::Remote(s) => {
            let out = s.exec(&kind_cmd(&b(path))).map_err(|e| e.message())?;
            match out.code {
                Some(NOT_THERE) => Ok(Kind::Missing),
                Some(IS_DIR) => Ok(Kind::Dir),
                Some(IS_OTHER) => Ok(Kind::Other),
                _ => Err(code_err(&out)),
            }
        }
    }
}

/// Check the destination folder. A local one is resolved and checked for
/// safety here, once; the physical path is what staging and placing use.
pub(crate) fn dest_dir_ok(side: &Side, dir: &Path) -> Result<Option<PathBuf>, String> {
    match side {
        Side::Local => {
            if !dir.is_dir() {
                return Err(crate::tr!("대상 폴더 없음", "Destination folder missing"));
            }
            let real = std::fs::canonicalize(dir).map_err(|e| e.to_string())?;
            local_dest_safe(&real)?;
            Ok(Some(real))
        }
        Side::Remote(s) => {
            let out = s.exec(&is_dir_cmd(&b(dir))).map_err(|e| e.message())?;
            match out.code {
                Some(0) => Ok(None),
                Some(NOT_THERE) => Err(crate::tr!("대상 폴더 없음", "Destination folder missing")),
                _ => Err(code_err(&out)),
            }
        }
    }
}

/// The same parent-by-parent check remote saves use ([`safe_dirs_check`]:
/// owner, write-granting ACLs, others / non-private group write unless
/// sticky), run with the local `sh` on the physical path `real`.
#[cfg(unix)]
fn local_dest_safe(real: &Path) -> Result<(), String> {
    use std::os::unix::ffi::OsStrExt;
    let os = if cfg!(target_os = "linux") {
        RemoteOs::Linux
    } else {
        RemoteOs::Bsd
    };
    let script = cat(&[&safe_dirs_check(&os, &sh_quote(&b(real))), b"exit 0"]);
    let out = std::process::Command::new("sh")
        .arg("-c")
        .arg(std::ffi::OsStr::from_bytes(&script))
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| {
            crate::tr!(
                "대상 폴더를 확인할 수 없음: {e}",
                "Cannot check the destination folder: {e}"
            )
        })?;
    match out.status.code() {
        Some(0) => Ok(()),
        Some(UNSAFE_DIR) => Err(unsafe_msg().into()),
        _ => Err(crate::tr!(
            "대상 폴더를 확인할 수 없음: {}",
            "Cannot check the destination folder: {}",
            first_line(&out.stderr, crate::i18n::t("검사 실패", "check failed"))
        )),
    }
}

#[cfg(not(unix))]
fn local_dest_safe(_real: &Path) -> Result<(), String> {
    Ok(())
}

/// `dev:inode` of the destination and all its parents, on its side.
fn dest_chain(side: &Side, dir: &Path) -> Result<Vec<String>, String> {
    let err = |e: String| {
        crate::tr!(
            "대상 폴더를 확인할 수 없음: {e}",
            "Cannot check the destination folder: {e}"
        )
    };
    match side {
        Side::Local => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                let real = std::fs::canonicalize(dir).map_err(|e| err(e.to_string()))?;
                real.ancestors()
                    .map(|a| {
                        std::fs::metadata(a)
                            .map(|m| format!("{}:{}", m.dev(), m.ino()))
                            .map_err(|e| err(e.to_string()))
                    })
                    .collect()
            }
            #[cfg(not(unix))]
            {
                let _ = dir;
                Ok(Vec::new())
            }
        }
        Side::Remote(s) => {
            let out = s
                .exec(&chain_cmd(&s.os, &b(dir)))
                .map_err(|e| err(e.message()))?;
            let out = ran(out).map_err(err)?;
            Ok(String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect())
        }
    }
}

/// Prints an id of this boot of the machine: Linux's boot id, macOS's boot
/// session, or the BSD boot time. Two sides that print different ids are
/// different machines (a cloned VM can share inode numbers, never a boot).
pub const HOST_ID_CMD: &[u8] = b"cat /proc/sys/kernel/random/boot_id 2>/dev/null || \
      sysctl -n kern.bootsessionuuid 2>/dev/null || sysctl -n kern.boottime 2>/dev/null";

/// [`HOST_ID_CMD`] run here, once per run of hdir.
fn local_host_id() -> Option<String> {
    static ID: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    ID.get_or_init(|| {
        if cfg!(windows) {
            return None;
        }
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(std::str::from_utf8(HOST_ID_CMD).unwrap_or("false"))
            .stdin(std::process::Stdio::null())
            .output()
            .ok()?;
        host_id_of(out.status.success(), &out.stdout)
    })
    .clone()
}

fn host_id_of(ok: bool, stdout: &[u8]) -> Option<String> {
    let id = String::from_utf8_lossy(stdout).trim().to_string();
    (ok && !id.is_empty()).then_some(id)
}

/// The boot id of a side; `None` when it cannot be told.
fn host_id(side: &Side) -> Option<String> {
    match side {
        Side::Local => local_host_id(),
        Side::Remote(s) => s.host_id(|| {
            let o = s.exec(HOST_ID_CMD).ok()?;
            host_id_of(o.code == Some(0), &o.stdout)
        }),
    }
}

/// Whether two sides may be one machine: only different known boot ids
/// tell them apart.
pub fn maybe_same_host(a: Option<&str>, b: Option<&str>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}

/// `dev:inode` of `path` if it is a real directory.
fn dir_id(side: &Side, path: &Path) -> Result<Option<String>, String> {
    match side {
        Side::Local => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                Ok(std::fs::symlink_metadata(path)
                    .ok()
                    .filter(|m| m.is_dir())
                    .map(|m| format!("{}:{}", m.dev(), m.ino())))
            }
            #[cfg(not(unix))]
            {
                let _ = path;
                Ok(None)
            }
        }
        Side::Remote(s) => {
            let out = ran(s
                .exec(&dir_id_cmd(&s.os, &b(path)))
                .map_err(|e| e.message())?)?;
            let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
            Ok((!id.is_empty()).then_some(id))
        }
    }
}

/// Size of a local item; unreadable parts count as 0. `None` when
/// cancelled.
fn scan_local(p: &Path, stop: &AtomicBool) -> Option<u64> {
    let mut bytes = 0;
    let mut todo = vec![p.to_path_buf()];
    while let Some(q) = todo.pop() {
        if stop.load(Ordering::Relaxed) {
            return None;
        }
        let Ok(m) = std::fs::symlink_metadata(&q) else {
            continue;
        };
        if m.is_dir() {
            let stop = || stop.load(Ordering::Relaxed);
            if let Ok(false) = push_entries(&q, &mut todo, &stop) {
                return None;
            }
        } else if m.is_file() {
            bytes += m.len();
        }
    }
    Some(bytes)
}

/// Size of every item; `Ok(None)` when cancelled. A same-server move is a
/// rename, so nothing is read for it.
fn scan(
    spec: &TransferSpec,
    route: &Route,
    cancel: &AtomicBool,
) -> Result<Option<Vec<u64>>, String> {
    let n = spec.names.len();
    if spec.kind == JobKind::Move && matches!(route, Route::SameHost(_)) {
        return Ok(Some(vec![0; n]));
    }
    // names that will be skipped anyway are not sized (0 bytes)
    let skip = dest_dirs(spec)?;
    let wanted: Vec<usize> = (0..n).filter(|&i| !skip[i]).collect();
    let mut sizes = vec![0; n];
    match &spec.src {
        Side::Local => {
            for &i in &wanted {
                match scan_local(&spec.src_dir.join(&spec.names[i]), cancel) {
                    Some(b) => sizes[i] = b,
                    None => return Ok(None),
                }
            }
        }
        Side::Remote(s) if !wanted.is_empty() => {
            let names: Vec<Vec<u8>> = wanted
                .iter()
                .map(|&i| os_bytes(&spec.names[i]).into_owned())
                .collect();
            let refs: Vec<&[u8]> = names.iter().map(Vec::as_slice).collect();
            let dir = b(&spec.src_dir);
            // in as many commands as one ssh call can carry
            let mut v = Vec::with_capacity(refs.len());
            for run in crate::remote::batches(&refs, |r| scan_cmd(&dir, r)) {
                let res = s.exec_cancellable(&scan_cmd(&dir, &run), cancel);
                if cancel.load(Ordering::SeqCst) {
                    return Ok(None);
                }
                let out = ran(res.map_err(|e| e.message())?)?;
                let Some(got) = parse_scan(&out.stdout, run.len()) else {
                    return Err(crate::tr!(
                        "원격 항목을 확인할 수 없음",
                        "Cannot check the remote items"
                    ));
                };
                v.extend(got);
            }
            for (&i, b) in wanted.iter().zip(v) {
                sizes[i] = b;
            }
        }
        Side::Remote(_) => {}
    }
    Ok(Some(sizes))
}

/// A local staging directory only this user can look into.
pub(crate) type LocalStage = crate::temp_copy::Folder;

/// A new [`LocalStage`] in `dir`: private while it fills, so others cannot
/// list, open or change what lands.
pub(crate) fn local_stage(dir: &Path) -> std::io::Result<LocalStage> {
    crate::temp_copy::folder(STAGE_PREFIX, dir)
}

/// A staging directory inside the destination.
pub(crate) enum Stage<'a> {
    /// The staging dir and the physical destination dir.
    Local(LocalStage, PathBuf),
    /// Session, physical destination dir, staging dir.
    Remote(&'a RemoteSession, Vec<u8>, Vec<u8>),
}

/// `real`: the checked physical local destination from [`dest_dir_ok`].
fn make_stage<'a>(
    dst: &'a Side,
    dest_dir: &Path,
    real: Option<&Path>,
) -> Result<Stage<'a>, String> {
    match dst {
        Side::Local => {
            let real = real
                .ok_or_else(|| {
                    crate::tr!(
                        "대상 폴더를 확인하지 않음",
                        "Destination folder not checked"
                    )
                })?
                .to_path_buf();
            local_stage(&real)
                .map(|t| Stage::Local(t, real))
                .map_err(|e| {
                    crate::tr!(
                        "임시 폴더를 만들 수 없음: {e}",
                        "Cannot create temp folder: {e}"
                    )
                })
        }
        Side::Remote(s) => {
            let out = s
                .exec(&stage_cmd(&s.os, &b(dest_dir)))
                .map_err(|e| e.message())?;
            if out.code == Some(UNSAFE_DIR) {
                return Err(unsafe_msg().into());
            }
            let out = ran(out).map_err(|e| {
                crate::tr!(
                    "임시 폴더를 만들 수 없음: {e}",
                    "Cannot create temp folder: {e}"
                )
            })?;
            parse_stage(&out.stdout)
                .map(|(dir, p)| Stage::Remote(s, dir, p))
                .ok_or_else(|| {
                    crate::tr!(
                        "임시 폴더 경로를 알 수 없음",
                        "Cannot determine the temp folder path"
                    )
                })
        }
    }
}

fn left_behind(path: &str) -> String {
    crate::tr!(
        "임시 폴더가 남음: {path}",
        "Temp folder left behind: {path}"
    )
}

/// How placing went.
#[derive(Debug)]
pub(crate) enum Placed {
    /// In place; maybe with a warning (the stage stayed).
    Done(Option<String>),
    /// In place on a server ([`Placing`]): its ctime, and the stage that
    /// still holds what it replaced.
    Server {
        warning: Option<String>,
        ctime: Option<Vec<u8>>,
        old: Option<Vec<u8>>,
    },
    /// What was to be replaced changed since the user agreed.
    Changed(Option<String>),
    /// The target was taken meanwhile; nothing was replaced.
    Taken,
}

/// Windows: `rename` the staged item `src` to `to`. It takes the rules of its
/// stage along, so it is then given those of its new folder, unless it was
/// made private ([`keep_private`]). A warning when it stayed private.
#[cfg(windows)]
fn rename_and_share(
    src: &Path,
    to: &Path,
    rename: &dyn Fn() -> std::io::Result<()>,
) -> (std::io::Result<()>, Option<String>) {
    use crate::platform::{ItemId, Shared, inherit_from_folder};
    let was = ItemId::of_path(src);
    if let Err(e) = rename() {
        return (Err(e), None);
    }
    // Opened anew: on a network share a handle from before still goes by the
    // old place, and would inherit from the stage again.
    let shared = match was {
        Ok(id) if id.is_private() => Ok(Shared::Followed),
        Ok(id) => inherit_from_folder(to, id),
        Err(e) => Err(e),
    };
    let w = match shared {
        Ok(Shared::Followed) => None,
        Ok(Shared::Yours) => Some(crate::tr!(
            "대상 폴더가 물려주는 권한이 부족해 현재 사용자만 쓸 수 있게 받음: {}",
            "Received for you only: the destination folder hands down too few permissions: {}",
            to.display()
        )),
        Err(e) => Some(share_warning(&e)),
    };
    (Ok(()), w)
}

/// What to tell when the destination folder's rules could not be given to a
/// placed item. If its rules were emptied and not set again, nobody can open
/// it: that is not the same as one only this user may use.
#[cfg(windows)]
fn share_warning(e: &std::io::Error) -> String {
    if crate::platform::is_emptied_rules(e) {
        crate::tr!(
            "권한이 비어 아무도 열 수 없음 - 속성에서 권한을 다시 지정하세요 ({e})",
            "Nobody can open it: its permissions are empty. Set them again in Properties ({e})"
        )
    } else {
        crate::tr!(
            "대상 폴더의 권한을 적용하지 못해 현재 사용자만 쓸 수 있음 ({e})",
            "Only you can use it: the destination folder's permissions could not be applied ({e})"
        )
    }
}

/// Put the staged item onto `dest_dir/name`; see [`place_cmd`] for what
/// `replace` allows. The stage is removed either way, except that when the
/// item cannot be placed and `restore` is given (a same-server move: the
/// staged item *is* the source), it is first moved back there; if that
/// fails too, the stage is kept and named.
pub(crate) fn place(
    stage: Stage,
    name: &OsString,
    how: Placing,
    restore: Option<&Path>,
) -> Result<Placed, String> {
    let replace = how.replace;
    match stage {
        Stage::Local(t, real) => {
            let (src, to) = (t.path().join(name), real.join(name));
            // rename(2) replaces a file or symlink at the target and never
            // follows it (on Windows also a read-only file, once approved);
            // the no-replace form keeps anything there.
            let rename = || {
                if replace {
                    crate::platform::rename_replace(&src, &to)
                } else {
                    crate::fs_ops::rename_noreplace(&src, &to)
                }
            };
            #[cfg(not(windows))]
            let (res, shut) = (rename(), None);
            #[cfg(windows)]
            let (res, shut) = if t.is_private() {
                rename_and_share(&src, &to, &rename)
            } else {
                (rename(), None) // it has the folder's rules already
            };
            let path = t.path().to_string_lossy().into_owned();
            match res {
                Ok(()) => {
                    let left = t.close().err().map(|_| left_behind(&path));
                    let w: Vec<String> = [shut, left].into_iter().flatten().collect();
                    Ok(Placed::Done((!w.is_empty()).then(|| w.join(" · "))))
                }
                Err(e) => {
                    let taken = e.kind() == std::io::ErrorKind::AlreadyExists;
                    let left = t.close().err().map(|_| left_behind(&path));
                    match (taken, left) {
                        (true, None) => Ok(Placed::Taken),
                        (_, Some(w)) => Err(format!("{e} · {w}")),
                        (false, None) => Err(e.to_string()),
                    }
                }
            }
        }
        Stage::Remote(s, dir, p) => {
            let to = cat(&[&into_dir(&dir), &os_bytes(name)]);
            let from = cat(&[&into_dir(&p), &os_bytes(name)]);
            let out = match s.exec(&placing_cmd(&s.os, &from, &to, &p, &how)) {
                Ok(o) => o,
                // A same-server move: the stage holds the only copy. Try to
                // put it back (the connection may be gone) and name it.
                Err(e) if restore.is_some() => {
                    return Err(unmove_or_name(s, &p, name, restore, e.message()));
                }
                Err(e) => {
                    let left = discard(Stage::Remote(s, dir, p));
                    return Err(match left {
                        Some(w) => format!("{} · {w}", e.message()),
                        None => e.message(),
                    });
                }
            };
            let ctime = how.stamp.then(|| parse_identity(&out.stdout)).flatten();
            let placed = |warning, old| {
                Ok(Placed::Server {
                    warning,
                    ctime,
                    old,
                })
            };
            match out.code {
                Some(0) => return placed(None, None),
                Some(OLD_KEPT) if how.keep_old => return placed(None, Some(p)),
                Some(STAGE_LEFT) => {
                    let w = left_behind(&String::from_utf8_lossy(&p));
                    return placed(Some(w), None);
                }
                Some(CHANGED_SINCE) if restore.is_none() => {
                    return Ok(Placed::Changed(discard(Stage::Remote(s, dir, p))));
                }
                _ => {}
            }
            let e = match out.code {
                Some(APPEARED) => appeared_msg().to_string(),
                Some(DIR_APPEARED) => crate::i18n::t(
                    "대상에 폴더가 생겨 옮기지 않음",
                    "Not moved: a folder appeared in the destination",
                )
                .to_string(),
                Some(NO_SAFE_RENAME) => crate::i18n::t(
                    "이 파일시스템은 안전한 이름 변경을 지원하지 않음",
                    "This filesystem does not support safe renaming",
                )
                .to_string(),
                // both the copy and the item it was replacing are in the
                // stage: never discard it
                Some(ASIDE_LEFT) => {
                    return Err(crate::tr!(
                        "대상에 다른 항목이 생겨 옮기지 않음 · 받은 항목과 원래 항목이 임시 폴더에 남음: {}",
                        "Not moved: something took the destination's place · the copy and the original stayed in the temp folder: {}",
                        String::from_utf8_lossy(&p)
                    ));
                }
                _ => code_err(&out),
            };
            if restore.is_some() {
                // put back without replacing; the stage goes with it
                let m = unmove_or_name(s, &p, name, restore, e.clone());
                return if out.code == Some(APPEARED) && m == e {
                    Ok(Placed::Taken)
                } else {
                    Err(m)
                };
            }
            let left = discard(Stage::Remote(s, dir, p));
            match (out.code, left) {
                (Some(APPEARED), None) => Ok(Placed::Taken),
                (_, Some(w)) => Err(format!("{e} · {w}")),
                (_, None) => Err(e),
            }
        }
    }
}

/// Put a same-server move's staged source back ([`unmove_cmd`]); the
/// error `e`, plus where the item stayed when that did not work.
fn unmove_or_name(
    s: &RemoteSession,
    stage: &[u8],
    name: &OsString,
    back: Option<&Path>,
    e: String,
) -> String {
    let Some(back) = back else {
        return e;
    };
    let cmd = unmove_cmd(&s.os, stage, &os_bytes(name), &b(back));
    match s.exec(&cmd) {
        Ok(o) if o.code == Some(0) => e,
        _ => crate::tr!(
            "{e} · 옮기던 항목이 임시 폴더에 남음: {}",
            "{e} · The item being moved stayed in the temp folder: {}",
            String::from_utf8_lossy(&cat(&[&into_dir(stage), &os_bytes(name)]))
        ),
    }
}

/// Remove a staging dir after a failed transfer; a warning when it stays.
fn discard(stage: Stage) -> Option<String> {
    let (ok, path) = match stage {
        Stage::Local(t, _) => {
            let p = t.path().to_string_lossy().into_owned();
            (t.close().is_ok(), p)
        }
        Stage::Remote(s, _, p) => {
            let ok = matches!(s.exec(&unstage_cmd(&p)), Ok(o) if o.code == Some(0));
            (ok, String::from_utf8_lossy(&p).into_owned())
        }
    };
    (!ok).then(|| left_behind(&path))
}

/// Whether `dir/name` on the sending side (`None`: local) carries ACLs
/// (POSIX, or macOS / BSD ones, which can deny what the mode bits allow).
/// A check that fails counts as yes.
fn has_acls(
    side: Option<&RemoteSession>,
    dir: &Path,
    name: &OsString,
    cancel: &AtomicBool,
) -> bool {
    match side {
        None => crate::platform::tree_has_posix_acl(&dir.join(name), cancel),
        Some(s) => {
            match s.exec_cancellable(&acl_scan_cmd(&s.os, &b(dir), &os_bytes(name)), cancel) {
                Ok(o) if o.code == Some(0) => String::from_utf8_lossy(&o.stdout)
                    .trim()
                    .parse::<u64>()
                    .map_or(true, |n| n > 0),
                _ => true,
            }
        }
    }
}

/// Whether `dir/name` on a Linux sending side (`None`: local) has `user.*`
/// xattrs; `None` when that server has no way to tell. Other systems say
/// no.
fn has_user_xattrs(
    side: Option<&RemoteSession>,
    dir: &Path,
    name: &OsString,
    cancel: &AtomicBool,
) -> Option<bool> {
    match side {
        None => Some(
            cfg!(target_os = "linux")
                && crate::platform::tree_has_lost_xattrs(&dir.join(name), cancel),
        ),
        Some(s) if matches!(s.os, RemoteOs::Linux) => {
            let out = s.exec_cancellable(&user_xattr_scan_cmd(&b(dir), &os_bytes(name)), cancel);
            match out {
                Ok(o) => parse_user_xattr_scan(o.code, &o.stdout),
                Err(_) => Some(true),
            }
        }
        Some(_) => Some(false),
    }
}

/// Whether this side's tar can carry `user.*` xattrs (`None`: local).
fn tar_xattrs_ok(side: Option<&RemoteSession>) -> bool {
    static LOCAL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    match side {
        None => *LOCAL.get_or_init(|| {
            cfg!(target_os = "linux")
                && std::process::Command::new("sh")
                    .arg("-c")
                    .arg(std::str::from_utf8(TAR_XATTRS_PROBE).unwrap_or("false"))
                    .stdin(std::process::Stdio::null())
                    .status()
                    .is_ok_and(|st| st.success())
        }),
        Some(s) => s.tar_xattrs(|| {
            matches!(s.os, RemoteOs::Linux)
                && matches!(s.exec(TAR_XATTRS_PROBE), Ok(o) if o.code == Some(0))
        }),
    }
}

/// Whether this side (`None`: local) runs macOS. A server that does not
/// answer counts as one: its attributes then get checked, never skipped.
fn is_mac(side: Option<&RemoteSession>) -> bool {
    match side {
        None => cfg!(target_os = "macos"),
        Some(s) => {
            matches!(s.os, RemoteOs::Bsd)
                && s.mac(|| match s.exec(b"uname -s") {
                    Ok(o) if o.code == Some(0) => o.stdout.trim_ascii() == b"Darwin",
                    _ => true,
                })
        }
    }
}

/// The answer of [`mac_xattr_scan_cmd`] on a Mac `side` (`None`: local, run
/// through `runner`); `None` when it cannot be told.
fn mac_xattrs(
    runner: &RemoteSession,
    side: Option<&RemoteSession>,
    dir: &Path,
    name: &OsString,
    cancel: &AtomicBool,
) -> Option<MacXattrs> {
    let cmd = mac_xattr_scan_cmd(&b(dir), &os_bytes(name));
    let out = match side {
        Some(s) => s.exec_cancellable(&cmd, cancel).ok()?,
        None => {
            let argv = [
                "sh".into(),
                "-c".into(),
                crate::platform::os_from_bytes(cmd),
            ];
            runner.run_local(&argv, cancel)
        }
    };
    (out.code == Some(0)).then_some(())?;
    let out = String::from_utf8(out.stdout).ok()?;
    let (count, size) = out.trim().split_once(' ')?;
    Some(MacXattrs {
        count: count.parse().ok()?,
        size: size.parse().ok()?,
    })
}

/// The answer of [`mac_dot_names_cmd`]. None is an error: the usual way would
/// leave the user's `._` files out.
fn mac_holds_dot_names(
    s: &RemoteSession,
    dir: &Path,
    name: &OsString,
    cancel: &AtomicBool,
) -> Result<bool, String> {
    let cmd = mac_dot_names_cmd(&b(dir), &os_bytes(name));
    let out = ran(s.exec_cancellable(&cmd, cancel).map_err(|e| e.message())?).map_err(|e| {
        crate::tr!(
            "원본에 `._` 파일이 있는지 확인하지 못함: {e}",
            "Cannot tell whether the source holds `._` files: {e}"
        )
    })?;
    Ok(out.stdout.trim_ascii() == b"yes")
}

/// [`XattrPlan`] for sending `src_dir/name` over `route` (tar routes only).
fn xattrs_for(route: &Route, src_dir: &Path, name: &OsString, cancel: &AtomicBool) -> XattrPlan {
    let (from, to) = match route {
        Route::Up(d) => (None, Some(*d)),
        Route::Down(s) => (Some(*s), None),
        Route::Between(s, d) => (Some(*s), Some(*d)),
        // one server: GNU cp keeps them (or fails, which keeps a source)
        Route::SameHost(s) => {
            let has = matches!(s.os, RemoteOs::Linux)
                && has_user_xattrs(Some(*s), src_dir, name, cancel) == Some(true);
            return if has {
                XattrPlan::Keep
            } else {
                XattrPlan::None
            };
        }
    };
    if let Some(s) = from.filter(|s| is_mac(Some(s))) {
        return match mac_xattrs(s, from, src_dir, name, cancel) {
            None => XattrPlan::UnknownMac,
            Some(x) if x.count == 0 => XattrPlan::None,
            Some(x) if is_mac(to) => XattrPlan::KeepMac(x),
            Some(_) => XattrPlan::LostMac,
        };
    }
    match has_user_xattrs(from, src_dir, name, cancel) {
        Some(false) => XattrPlan::None,
        Some(true) => xattr_plan(true, tar_xattrs_ok(from), tar_xattrs_ok(to)),
        // no way to tell: carried along when both tars can (harmless if
        // there are none); otherwise, as before, not known to be lost
        None if tar_xattrs_ok(from) && tar_xattrs_ok(to) => XattrPlan::Keep,
        None => XattrPlan::None,
    }
}

/// Whether this side's tar can carry POSIX ACLs (`None`: local). Asked
/// once per connection, and once per run for the local tar.
fn tar_acls_ok(side: Option<&RemoteSession>) -> bool {
    static LOCAL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    match side {
        None => *LOCAL.get_or_init(|| {
            cfg!(target_os = "linux")
                && std::process::Command::new("sh")
                    .arg("-c")
                    .arg(std::ffi::OsStr::new(
                        std::str::from_utf8(TAR_ACLS_PROBE).unwrap_or("false"),
                    ))
                    .stdin(std::process::Stdio::null())
                    .status()
                    .is_ok_and(|st| st.success())
        }),
        Some(s) => s.tar_acls(|| {
            matches!(s.os, RemoteOs::Linux)
                && matches!(s.exec(TAR_ACLS_PROBE), Ok(o) if o.code == Some(0))
        }),
    }
}

/// Whether this side can tidy the ACLs it receives (`None`: local, done in
/// Rust). Asked once per connection.
fn acl_tidy_ok(side: Option<&RemoteSession>) -> bool {
    side.is_none_or(|s| s.acl_tidy(|| matches!(s.exec(ACL_TIDY_PROBE), Ok(o) if o.code == Some(0))))
}

/// [`restrict_cmd`] on the received item in `stage`.
fn restrict(stage: &Stage, name: &OsString) -> Result<(), String> {
    match stage {
        Stage::Local(t, _) => {
            let item = t.path().join(name);
            #[cfg(windows)]
            let r = if t.is_private() {
                crate::platform::make_private(&item)
            } else {
                return Ok(()); // the warning says so
            };
            #[cfg(not(windows))]
            let r = crate::platform::strip_group_other(&item);
            r.map_err(|e| e.to_string())
        }
        Stage::Remote(s, _, p) => ran(s
            .exec(&restrict_cmd(p, &os_bytes(name)))
            .map_err(|e| e.message())?)
        .map(drop),
    }
}

/// What in `src_dir/name` other users of the server `s` cannot read
/// ([`private_scan_cmd`]); `None` when that cannot be told.
#[cfg(windows)]
fn private_entries(
    s: &RemoteSession,
    src_dir: &Path,
    src_id: &str,
    name: &OsString,
    cancel: &AtomicBool,
) -> Option<Vec<PathBuf>> {
    let cmd = private_scan_cmd(&s.os, &b(src_dir), &os_bytes(name), src_id.as_bytes());
    let out = s.exec_cancellable(&cmd, cancel).ok()?;
    (out.code == Some(0)).then_some(())?;
    parse_private(&out.stdout, name)
}

/// Whether a folder above `rel` (relative to `root`) is a link or junction, or
/// cannot be looked at: opening `root/rel` would then reach outside `root`
/// (or something else than what the listing meant).
#[cfg(windows)]
fn behind_link(root: &Path, rel: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    const REPARSE_POINT: u32 = 0x400; // FILE_ATTRIBUTE_REPARSE_POINT
    let mut cur = root.to_path_buf();
    let mut parts = rel.components().peekable();
    while let Some(c) = parts.next() {
        if parts.peek().is_none() {
            return false; // the entry itself: a link is refused on opening
        }
        cur.push(c);
        match std::fs::symlink_metadata(&cur) {
            Ok(m) if m.file_attributes() & REPARSE_POINT == 0 => {}
            _ => return true,
        }
    }
    false
}

/// Windows has no mode bits: give the received item the meaning of those it had
/// on the server. `private`: what other users could not read there; it is
/// made private here, with all that is in it. If that cannot be told (`None`)
/// or done for every entry, the whole item is, with a warning. Only a warning
/// where nothing can be private.
#[cfg(windows)]
pub(crate) fn keep_private(
    private: Option<Vec<PathBuf>>,
    name: &OsString,
    stage: &LocalStage,
    cancel: &AtomicBool,
) -> Result<Option<String>, String> {
    use crate::platform::make_private;
    let item = stage.path().join(name);
    // a link has no mode, and the one it points to is not ours to change
    if std::fs::symlink_metadata(&item).is_ok_and(|m| m.is_symlink()) {
        return Ok(None);
    }
    if !stage.is_private() {
        return Ok((!private.is_some_and(|l| l.is_empty())).then(|| {
            crate::tr!(
                "이 위치에는 권한을 지정할 수 없어, 서버에서 비공개인 항목도 대상 폴더의 권한을 따름: {}",
                "Permissions cannot be set here: what was private on the server follows the destination folder too: {}",
                lossy(name)
            )
        }));
    }
    let mut all = private.is_some();
    for p in private.iter().flatten() {
        if cancel.load(Ordering::Relaxed) {
            return Err(crate::i18n::t("취소됨", "Cancelled").to_string());
        }
        all = all && !behind_link(stage.path(), p) && make_private(&stage.path().join(p)).is_ok();
    }
    if all {
        return Ok(None);
    }
    make_private(&item).map_err(|e| {
        crate::tr!(
            "서버의 권한을 적용하지 못함: {e}",
            "Cannot apply the server's permissions: {e}"
        )
    })?;
    Ok(Some(crate::tr!(
        "서버의 권한을 모두 확인하지 못해 현재 사용자만 쓸 수 있게 받음: {}",
        "Received for you only, as its permissions on the server could not all be checked: {}",
        lossy(name)
    )))
}

/// Copy `src_dir/name` into `stage` over the route: a tar stream between
/// the two sides (links stay links), or `cp -Rp` on one server (which
/// keeps ACLs itself). `Ok(Some(warning))` when ACLs could not travel and
/// the copy was made private instead. `left_out` is set to the warning of
/// [`crate::untar`] when it left entries out of a download (Windows can not
/// make them): the rest arrived.
#[allow(clippy::too_many_arguments)]
fn send(
    route: &Route,
    src_dir: &Path,
    src_id: &str,
    name: &OsString,
    stage: &Stage,
    xattrs: bool,
    cancel: &AtomicBool,
    left_out: &mut Option<crate::untar::Left>,
    open: &mut bool,
) -> Result<Option<String>, String> {
    let (n, sd) = (os_bytes(name).into_owned(), b(src_dir));
    let plan = match route {
        Route::Up(d) => Some((None, Some(*d))),
        Route::Down(s) => Some((Some(*s), None)),
        Route::Between(s, d) => Some((Some(*s), Some(*d))),
        Route::SameHost(_) => None,
    }
    .map_or(AclPlan::None, |(from, to)| {
        if has_acls(from, src_dir, name, cancel) {
            acl_plan(true, tar_acls_ok(from), tar_acls_ok(to) && acl_tidy_ok(to))
        } else {
            AclPlan::None
        }
    });
    let in_headers = match route {
        Route::Down(s) => {
            is_mac(Some(s)) && is_mac(None) && mac_holds_dot_names(s, src_dir, name, cancel)?
        }
        Route::Between(s, d) => {
            is_mac(Some(s)) && is_mac(Some(d)) && mac_holds_dot_names(s, src_dir, name, cancel)?
        }
        Route::Up(_) | Route::SameHost(_) => false,
    };
    let meta = TarMeta {
        in_headers,
        acls: plan == AclPlan::Keep,
        xattrs,
        no_mac: match route {
            Route::Down(s) => is_mac(Some(s)) && !is_mac(None),
            Route::Between(s, d) => is_mac(Some(s)) && !is_mac(Some(d)),
            Route::Up(_) | Route::SameHost(_) => false,
        },
        dot_files: in_headers
            || match route {
                Route::Up(d) => is_mac(Some(d)),
                Route::Down(s) => is_mac(None) && !is_mac(Some(s)),
                Route::Between(s, d) => is_mac(Some(d)) && !is_mac(Some(s)),
                Route::SameHost(_) => false,
            },
    };
    let remote_in = |d: &RemoteSession| match stage {
        Stage::Remote(_, _, p) => Ok(exec_argv(&d.target, &tar_in_cmd(p, meta))),
        Stage::Local(..) => Err(crate::tr!(
            "임시 폴더가 원격이 아님",
            "temp folder is not remote"
        )),
    };
    let local_in = || match stage {
        Stage::Local(t, _) => Ok(local_tar_in(t.path(), meta)),
        Stage::Remote(..) => Err(crate::tr!(
            "임시 폴더가 로컬이 아님",
            "temp folder is not local"
        )),
    };
    let remote_out = |s: &RemoteSession| {
        exec_argv(
            &s.target,
            &tar_out_cmd(&s.os, &sd, &n, src_id.as_bytes(), meta),
        )
    };
    if cfg!(windows) {
        match (route, stage) {
            (Route::Up(d), Stage::Remote(_, _, p)) => {
                let temp = std::env::temp_dir();
                return send_up_packaged(d, src_dir, name, p, &temp, cancel, open).map(|()| None);
            }
            (Route::Between(..), _) => {
                return Err(crate::tr!(
                    "Windows에서는 서버 간 직접 전송을 지원하지 않음: 로컬을 거쳐 복사하세요",
                    "Direct server-to-server transfer is not supported on Windows: copy via a local folder"
                ));
            }
            _ => {}
        }
    }
    // (read by tar until the pipe is through)
    let list = match route {
        Route::Up(_) => sent_list(src_dir, name, cancel).map_err(|e| {
            crate::tr!(
                "임시 파일을 만들 수 없음: {e}",
                "Cannot create temp file: {e}"
            )
        })?,
        _ => None,
    };
    // (runner, from argv, the ssh session behind `from`, to argv, ... `to`)
    let (runner, from, from_s, to, to_s) = match route {
        Route::Up(d) => (
            *d,
            local_tar_of(src_dir, name, src_id, meta, list.as_ref().map(|l| l.path())),
            None,
            remote_in(d)?,
            Some(*d),
        ),
        Route::Down(s) => (*s, remote_out(s), Some(*s), local_in()?, None),
        Route::Between(s, d) => (*s, remote_out(s), Some(*s), remote_in(d)?, Some(*d)),
        Route::SameHost(s) => {
            let Stage::Remote(_, _, p) = stage else {
                return Err(crate::tr!(
                    "임시 폴더가 원격이 아님",
                    "temp folder is not remote"
                ));
            };
            let cmd = cp_keep_cmd(
                &s.os,
                &b(src_dir),
                &os_bytes(name),
                src_id.as_bytes(),
                p,
                xattrs,
            );
            let out = s.exec_cancellable(&cmd, cancel).map_err(|e| e.message())?;
            if out.code == Some(SRC_MOVED) {
                return Err(crate::tr!(
                    "원본 폴더가 바뀌어 보내지 않음",
                    "Not sent: the source folder changed"
                ));
            }
            return ran(out).map(|_| None);
        }
    };
    let (oa, ob) = runner.pipe(&from, &to, cancel).map_err(|e| e.message())?;
    // ssh exits 255 when the connection itself failed
    for (o, s) in [(&oa, from_s), (&ob, to_s)] {
        if let (Some(255), Some(s)) = (o.code, s) {
            s.set_alive(false);
            return Err(SessionError::Disconnected.message());
        }
    }
    if oa.code == Some(SRC_MOVED) {
        return Err(crate::tr!(
            "원본 폴더가 바뀌어 보내지 않음",
            "Not sent: the source folder changed"
        ));
    }
    match (oa.code, ob.code) {
        (Some(0), Some(0)) => {
            if matches!(stage, Stage::Local(..)) {
                *left_out = crate::untar::skipped_in(&ob.stdout);
            }
            if let Stage::Local(t, _) = stage {
                if meta.dot_files {
                    take_back(t.path()).map_err(|e| {
                        crate::tr!(
                            "받은 `._` 파일의 이름을 되돌리지 못함: {e}",
                            "Cannot give received `._` files their names back: {e}"
                        )
                    })?;
                }
                tidy_received(t.path(), meta.acls).map_err(|e| {
                    crate::tr!(
                        "받은 파일 권한 정리 실패: {e}",
                        "Cannot fix permissions of received files: {e}"
                    )
                })?;
            }
            if plan != AclPlan::Restrict {
                return Ok(None);
            }
            restrict(stage, name).map_err(|e| {
                crate::tr!(
                    "ACL을 옮길 수 없는데 받은 항목의 권한을 줄이지 못함: {e}",
                    "ACLs could not travel and the received item could not be made private: {e}"
                )
            })?;
            #[cfg(windows)]
            if matches!(stage, Stage::Local(t, _) if !t.is_private()) {
                return Ok(Some(crate::tr!(
                    "ACL을 옮길 수 없음, 받은 폴더의 Windows 권한을 따름: {}",
                    "ACLs could not travel, the destination folder's Windows permissions apply: {}",
                    lossy(name)
                )));
            }
            Ok(Some(if cfg!(windows) {
                crate::tr!(
                    "ACL을 옮길 수 없어 현재 사용자만 쓸 수 있게 받음: {}",
                    "ACLs could not travel, received for you only: {}",
                    lossy(name)
                )
            } else {
                crate::tr!(
                    "ACL을 옮길 수 없어 그룹·기타 권한을 뺐음: {}",
                    "ACLs could not travel, group and other permissions removed: {}",
                    lossy(name)
                )
            }))
        }
        // the side that failed first; a reader that died leaves the writer
        // with a broken pipe, and a writer that died leaves a short archive
        (Some(0), _) => Err(code_err(&ob)),
        (_, Some(0)) => Err(code_err(&oa)),
        _ if !oa.stderr.is_empty() => Err(code_err(&oa)),
        _ => Err(code_err(&ob)),
    }
}

/// Fingerprint of `dir/name` and its whole tree on its side (see
/// [`stamp_cmd`]; unix only locally); `None` when it cannot be told.
fn stamp(side: &Side, dir: &Path, name: &OsString, cancel: &AtomicBool) -> Option<String> {
    match side {
        Side::Local => local_stamp(&dir.join(name), cancel),
        Side::Remote(s) => {
            let out = s
                .exec_cancellable(&stamp_cmd(&s.os, &b(dir), &os_bytes(name)), cancel)
                .ok()?;
            let id = String::from_utf8(out.stdout).ok()?.trim().to_string();
            (out.code == Some(0) && !id.is_empty()).then_some(id)
        }
    }
}

/// Entries in the local tree at `path` (itself included, links not
/// followed, companions left out as in [`sent_list`]); `None` when it cannot be
/// read or on Esc.
fn local_count(path: &Path, cancel: &AtomicBool) -> Option<u64> {
    let mut n = 0;
    let mut todo = vec![path.to_path_buf()];
    while let Some(q) = todo.pop() {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        n += 1;
        if std::fs::symlink_metadata(&q).ok()?.is_dir() {
            let stop = || cancel.load(Ordering::Relaxed);
            push_entries(&q, &mut todo, &stop).ok()?.then_some(())?;
        }
    }
    Some(n)
}

/// Entries in the tree at `dir/name` on its side ([`local_count`],
/// [`count_cmd`]); `None` when it cannot be told.
fn count(side: &Side, dir: &Path, name: &OsString, cancel: &AtomicBool) -> Option<u64> {
    match side {
        Side::Local => local_count(&dir.join(name), cancel),
        Side::Remote(s) => {
            let out = s
                .exec_cancellable(&count_cmd(&b(dir), &os_bytes(name)), cancel)
                .ok()?;
            (out.code == Some(0)).then_some(())?;
            String::from_utf8(out.stdout).ok()?.trim().parse().ok()
        }
    }
}

#[cfg(unix)]
pub(crate) fn local_stamp(path: &Path, cancel: &AtomicBool) -> Option<String> {
    use std::hash::{Hash, Hasher};
    use std::os::unix::fs::MetadataExt;
    let mut all = Vec::new();
    let mut top_ctime = String::new();
    let mut todo = vec![path.to_path_buf()];
    while let Some(q) = todo.pop() {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let m = std::fs::symlink_metadata(&q).ok()?;
        if m.is_dir() {
            let stop = || cancel.load(Ordering::Relaxed);
            crate::platform::push_children(&q, &mut todo, &stop)
                .ok()?
                .then_some(())?;
        }
        // like the remote stamp, the top entry's ctime is kept apart
        let top = q == path;
        if top {
            top_ctime = format!("{}.{:09}", m.ctime(), m.ctime_nsec());
        }
        all.push((
            q.strip_prefix(path.parent().unwrap_or(path))
                .map(Path::to_path_buf)
                .unwrap_or_default(),
            [m.dev(), m.ino(), m.len()],
            [
                m.mtime(),
                m.mtime_nsec(),
                if top { 0 } else { m.ctime() },
                if top { 0 } else { m.ctime_nsec() },
            ],
        ));
    }
    all.sort();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    all.hash(&mut h);
    Some(format!("{top_ctime} {:016x}:{}", h.finish(), all.len()))
}

/// Hash of a file's content (Windows move fingerprints); `None` when it
/// cannot be read or the job was cancelled.
#[cfg(not(unix))]
fn content_hash(p: &Path, cancel: &AtomicBool) -> Option<u64> {
    use std::hash::Hasher;
    use std::io::Read;
    let mut f = std::fs::File::open(p).ok()?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            return Some(h.finish());
        }
        h.write(&buf[..n]);
    }
}

/// Windows: no inodes or ctime; the tree's relative paths, kinds, sizes,
/// modification times (100 ns) and file contents.
#[cfg(not(unix))]
pub(crate) fn local_stamp(path: &Path, cancel: &AtomicBool) -> Option<String> {
    use std::hash::{Hash, Hasher};
    let mut all = Vec::new();
    let mut todo = vec![path.to_path_buf()];
    while let Some(q) = todo.pop() {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let m = std::fs::symlink_metadata(&q).ok()?;
        if m.is_dir() {
            let stop = || cancel.load(Ordering::Relaxed);
            crate::platform::push_children(&q, &mut todo, &stop)
                .ok()?
                .then_some(())?;
        }
        let mtime = m
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let rel = q.strip_prefix(path).ok()?.to_string_lossy().into_owned();
        // no ctime here: the content itself is hashed, so a same-size edit
        // with its mtime put back still shows
        let content = if m.is_file() {
            content_hash(&q, cancel)?
        } else {
            0
        };
        all.push((rel, m.is_dir(), m.len(), mtime, content));
    }
    all.sort();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    all.hash(&mut h);
    Some(format!("- {:016x}:{}", h.finish(), all.len()))
}

/// Remove a moved source once its copy is in place.
pub(crate) fn delete_source(
    spec: &TransferSpec,
    name: &OsString,
    finder: &crate::trash::Watch,
) -> Result<(), String> {
    match &spec.src {
        Side::Local => {
            let src = spec.src_dir.join(name);
            // such a name may have appeared since the start: the trash reads
            // plain paths, so the source stays, and the user is told
            if let Some(p) = first_alias_below(&spec.src_dir, name, &|| false) {
                return Err(crate::tr!(
                    "원본을 지우지 않음, 이름이 점이나 공백으로 끝나는 항목이 생김: {}",
                    "Source kept: an item whose name ends in a dot or space appeared: {}",
                    crate::platform::shown(&p)
                ));
            }
            let one = std::slice::from_ref(&src);
            let mut went = spec
                .trash
                .delete_watched(one, &mut Default::default(), finder);
            match went.pop() {
                Some((_, r)) => r,
                None => Err(crate::tr!(
                    "휴지통 이동 결과 없음",
                    "No result from moving to trash"
                )),
            }
        }
        Side::Remote(s) => remote_ops::delete(s, &spec.src_dir, std::slice::from_ref(name)),
    }
}

fn report(outcome: OpOutcome) -> OpReport {
    OpReport {
        outcome,
        ..OpReport::failed("")
    }
}

/// How one item ended.
enum Step<'a> {
    Done,
    Skipped(Option<String>),
    /// The copy is in place but the source stayed; the warning says why.
    Partial(String),
    Stop(OpOutcome),
    /// Moved: its source goes after the flush of the batch.
    Later(Waiting),
    /// Received by a server: it replaces the old one after the sync of the
    /// batch.
    Staged(Box<Staged<'a>>),
}

/// A received item that is not in place yet.
struct Staged<'a> {
    name: OsString,
    stage: Stage<'a>,
    overwrite: bool,
    on_host_move: bool,
    src_is_dir: bool,
    /// [`identity_cmd`] of what a server replaces, as the user agreed to it.
    approved: Option<(Vec<u8>, Option<Vec<u8>>)>,
    /// [`stamp`] of a move's source before it was sent.
    before: Option<Option<String>>,
    /// Something there was shut off from other users here (Windows).
    closed: Option<PathBuf>,
    acls_lost: bool,
    left_out: Option<crate::untar::Left>,
    xattrs: XattrPlan,
}

/// A moved source whose copy is in place and not yet known to be on the disk.
struct Waiting {
    name: OsString,
    /// [`stamp`] of the source before it was sent.
    before: Option<String>,
    /// The entries sent.
    count: Option<u64>,
    /// What was put at the destination.
    placed: Option<Landed>,
    /// Its [`identity_cmd`] answer and ctime, on a server.
    id: Option<(Vec<u8>, Vec<u8>)>,
    /// A later item of this job was written over it.
    replaced: bool,
}

/// Mark the waiting items `name` was written over.
fn mark_replaced(waiting: &mut [Waiting], name: &OsString) {
    let written = fold_name(name);
    for w in waiting {
        w.replaced |= fold_name(&w.name) == written;
    }
}

/// Which entry a path names: another one put in its place is not it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Landed {
    folder: bool,
    id: Option<LandedId>,
    /// Of a file; a folder's change as things are made in it.
    len: u64,
    modified: Option<std::time::SystemTime>,
}

#[cfg(unix)]
type LandedId = (u64, u64);
#[cfg(windows)]
type LandedId = crate::platform::ItemId;

/// The entry at `path` now; `None`: none, or it cannot be looked at.
fn landed(path: &Path) -> Option<Landed> {
    let m = std::fs::symlink_metadata(path).ok()?;
    #[cfg(unix)]
    let id = {
        use std::os::unix::fs::MetadataExt;
        Some((m.dev(), m.ino()))
    };
    #[cfg(windows)]
    let id = crate::platform::ItemId::of_path(path).ok();
    let folder = m.is_dir();
    Some(Landed {
        folder,
        id,
        len: if folder { 0 } else { m.len() },
        modified: (!folder).then(|| m.modified().ok()).flatten(),
    })
}

fn lossy(n: &OsString) -> String {
    n.to_string_lossy().into_owned()
}

/// Transfer one item. `real`: the checked local destination, if local.
#[allow(clippy::too_many_arguments)]
fn item<'a>(
    spec: &'a TransferSpec,
    route: &Route,
    real: Option<&Path>,
    chain: &[String],
    src_id: &str,
    name: &OsString,
    ctl: &mut dyn TransferCtl,
    r: &mut OpReport,
    incoming: &mut Received,
) -> Step<'a> {
    let fail = |m: String| Step::Stop(OpOutcome::Failed(format!("{}: {m}", lossy(name))));
    let src = spec.src_dir.join(name);
    let dest = spec.dest_dir.join(name);
    let mut overwrite = false;
    let mut approved = None;
    match kind(&spec.dst, &dest) {
        Ok(Kind::Missing) => {}
        Ok(dk) => {
            let sk = match kind(&spec.src, &src) {
                Ok(k) => k,
                Err(e) => return fail(e),
            };
            if dk == Kind::Dir || sk == Kind::Dir {
                return Step::Skipped(Some(crate::tr!(
                    "폴더는 덮어쓸 수 없어 건너뜀: {}",
                    "Skipped: a folder cannot be overwritten: {}",
                    lossy(name)
                )));
            }
            // what the user is about to agree to
            if let Some(s) = spec.dst.session() {
                let (dir, name) = (b(&spec.dest_dir), os_bytes(name));
                approved = s
                    .exec_cancellable(&approval_cmd(&s.os, &dir, &name), ctl.cancel_flag())
                    .ok()
                    .filter(|o| o.code == Some(0))
                    .and_then(|o| parse_approval(&o.stdout));
                if ctl.is_cancelled() {
                    return Step::Stop(OpOutcome::Cancelled);
                }
            }
            match ctl.on_conflict(&dest) {
                ConflictAction::Overwrite => {
                    overwrite = true;
                    // (a folder is never overwritten or merged here)
                    r.tops.replaced.push(src.clone());
                }
                ConflictAction::Skip => return Step::Skipped(None),
                ConflictAction::Cancel => return Step::Stop(OpOutcome::Cancelled),
            }
        }
        Err(e) => return fail(e),
    }
    let is_move = spec.kind == JobKind::Move;
    // A folder sent into itself (one machine seen through two names, ssh
    // to localhost): the copy would keep copying its own stage.
    let src_is_dir = match dir_id(&spec.src, &src) {
        Ok(Some(id))
            if chain.contains(&id)
                && maybe_same_host(
                    host_id(&spec.src).as_deref(),
                    host_id(&spec.dst).as_deref(),
                ) =>
        {
            return fail(crate::tr!(
                "폴더를 그 안으로 보낼 수 없음",
                "Cannot send a folder into itself"
            ));
        }
        Ok(id) => id.is_some(),
        Err(e) => return fail(e),
    };
    let stage = match make_stage(&spec.dst, &spec.dest_dir, real) {
        Ok(st) => st,
        Err(e) => return fail(e),
    };
    // A move on one server is a rename, but only within one filesystem:
    // across them `mv` copies and deletes, unchecked, so that case takes the
    // copy, check and delete path of the other routes.
    let on_host_move = is_move
        && match (route, &stage) {
            (Route::SameHost(s), Stage::Remote(_, _, p)) => {
                let cmd = same_fs_cmd(&s.os, &b(&src), p);
                matches!(s.exec(&cmd), Ok(o) if o.code == Some(0))
            }
            _ => false,
        };
    // what replaces something on a server waits for the sync: without the
    // identity of what was agreed to, that could be anything by then
    if overwrite && !on_host_move && approved.is_none() && spec.dst.session().is_some() {
        r.warnings.extend(discard(stage));
        return Step::Skipped(Some(crate::tr!(
            "덮어쓸 파일을 확인할 수 없어 덮어쓰지 않음: {}",
            "Not replaced: the old file could not be identified: {}",
            lossy(name)
        )));
    }
    // A move deletes the source only if it is still what was sent: not
    // changed meanwhile, and not replaced by the copy (the same file reached
    // through two connections, ssh to localhost).
    let before = (is_move && !on_host_move)
        .then(|| stamp(&spec.src, &spec.src_dir, name, ctl.cancel_flag()));
    if ctl.is_cancelled() {
        r.warnings.extend(discard(stage));
        return Step::Stop(OpOutcome::Cancelled);
    }
    // Linux `user.*` xattrs ride along when both tars can carry them, and
    // a Mac's between Macs.
    let xattrs = if on_host_move {
        XattrPlan::None
    } else {
        xattrs_for(route, &spec.src_dir, name, ctl.cancel_flag())
    };
    // Asked before and after the transfer, as what is private may come, go
    // or change its mode meanwhile.
    #[cfg(windows)]
    let private = match route {
        Route::Down(s) => private_entries(s, &spec.src_dir, src_id, name, ctl.cancel_flag()),
        _ => None,
    };
    // On one server a move first renames the source into the stage (a copy
    // there when it crosses filesystems), then places it like any item, so
    // an existing target is never written over in place.
    let mut left_out = None;
    let mut open = false;
    let sent = if on_host_move {
        let Stage::Remote(s, _, p) = &stage else {
            return fail(crate::tr!(
                "임시 폴더가 원격이 아님",
                "temp folder is not remote"
            ));
        };
        let into = cat(&[&into_dir(p), &os_bytes(name)]);
        let cmd = host_mv_cmd(
            &s.os,
            &b(&spec.src_dir),
            &os_bytes(name),
            src_id.as_bytes(),
            &into,
        );
        // Not cancellable: a killed client could leave the server's mv
        // running while the stage is cleaned up.
        match s.exec_long(&cmd).map_err(|e| e.message()) {
            Ok(o) if o.code == Some(SPECIAL) => Err(special_msg().to_string()),
            Ok(o) if o.code == Some(SRC_MOVED) => Err(crate::tr!(
                "원본 폴더가 바뀌어 보내지 않음",
                "Not sent: the source folder changed"
            )),
            Ok(o) => ran(o).map(|_| None),
            Err(e) => Err(e),
        }
    } else {
        send(
            route,
            &spec.src_dir,
            src_id,
            name,
            &stage,
            xattrs == XattrPlan::Keep,
            ctl.cancel_flag(),
            &mut left_out,
            &mut open,
        )
    };
    if open && !r.warnings.iter().any(|w| w == crate::temp_copy::open_msg()) {
        r.warnings.push(crate::temp_copy::open_msg().into());
    }
    // Windows upload: the server unpacks with its own permissions; told
    // when something was shut off from other users here
    let closed = match (&sent, route) {
        (Ok(_), Route::Up(_)) if cfg!(windows) => {
            // shown as progress, a few times a second: a big folder takes a while
            let mut every = Every::new(std::time::Duration::from_millis(100));
            let mut go_on = |p: &Path| {
                if every.due(std::time::Instant::now()) {
                    ctl.on_progress(0, p);
                }
                !ctl.is_cancelled()
            };
            let found = first_closed_off(&spec.src_dir, name, &closed_here, &mut go_on);
            ctl.on_progress(0, &spec.src_dir.join(name));
            found
        }
        _ => None,
    };
    // ACLs that could not travel (the copy was made private instead)
    let acls_lost = matches!(sent, Ok(Some(_)));
    #[cfg(windows)]
    let some_left_out = left_out.is_some();
    #[cfg(windows)]
    let sent = match (sent, route, &stage) {
        (Ok(None), Route::Down(s), Stage::Local(t, _)) => {
            let after = private_entries(s, &spec.src_dir, src_id, name, ctl.cancel_flag());
            if ctl.is_cancelled() {
                Err(crate::i18n::t("취소됨", "Cancelled").to_string())
            } else {
                // both lists, or nothing to go by
                let both = private.zip(after).map(|(mut a, b)| {
                    a.extend(b);
                    a.sort();
                    a.dedup();
                    a
                });
                // what Windows could not make has no rules to keep
                let both = both.map(|l| {
                    if some_left_out {
                        only_received(t.path(), l)
                    } else {
                        l
                    }
                });
                // A move still deletes its source after a warning here: the
                // data is safe, and Windows could not keep the modes anyway.
                keep_private(both, name, t, ctl.cancel_flag())
            }
        }
        (sent, ..) => sent,
    };
    let sent = sent.map(|w| r.warnings.extend(w));
    if let Err(e) = sent {
        let cancelled = ctl.is_cancelled();
        r.warnings.extend(match (on_host_move, stage) {
            // the stage may hold the source itself: put it back, never rm -rf
            (true, Stage::Remote(s, _, p)) => {
                let cmd = unmove_cmd(&s.os, &p, &os_bytes(name), &b(&src));
                (!matches!(s.exec(&cmd), Ok(o) if o.code == Some(0))).then(|| {
                    crate::tr!(
                        "옮기던 항목이 임시 폴더에 남았을 수 있음: {}",
                        "The item being moved may have stayed in the temp folder: {}",
                        String::from_utf8_lossy(&p)
                    )
                })
            }
            (_, stage) => discard(stage),
        });
        return if cancelled {
            Step::Stop(OpOutcome::Cancelled)
        } else if e == special_msg() {
            Step::Skipped(Some(format!("{}: {}", special_msg(), lossy(name))))
        } else {
            fail(e)
        };
    }
    // Esc during a same-server move (its rename cannot be interrupted):
    // nothing is placed and the source goes back. An item that arrived in
    // full by any other route is still placed.
    if on_host_move && ctl.is_cancelled() {
        r.warnings.extend(match stage {
            Stage::Remote(s, _, p) => {
                let cmd = unmove_cmd(&s.os, &p, &os_bytes(name), &b(&src));
                (!matches!(s.exec(&cmd), Ok(o) if o.code == Some(0))).then(|| {
                    crate::tr!(
                        "옮기던 항목이 임시 폴더에 남았을 수 있음: {}",
                        "The item being moved may have stayed in the temp folder: {}",
                        String::from_utf8_lossy(&p)
                    )
                })
            }
            stage => discard(stage),
        });
        return Step::Stop(OpOutcome::Cancelled);
    }
    let staged = Staged {
        name: name.clone(),
        stage,
        overwrite,
        on_host_move,
        src_is_dir,
        approved,
        before,
        closed,
        acls_lost,
        left_out,
        xattrs,
    };
    // a server renames over the old file without a sync: that waits for one
    if overwrite && !on_host_move && matches!(staged.stage, Stage::Remote(..)) {
        return Step::Staged(Box::new(staged));
    }
    finish_item(spec, route, staged, ctl, r, incoming, &mut Vec::new())
}

/// Put a received item in place and check it.
fn finish_item<'a>(
    spec: &TransferSpec,
    route: &Route,
    staged: Staged<'a>,
    ctl: &mut dyn TransferCtl,
    r: &mut OpReport,
    incoming: &mut Received,
    aside: &mut Vec<Vec<u8>>,
) -> Step<'a> {
    let Staged {
        name,
        stage,
        overwrite,
        on_host_move,
        src_is_dir,
        approved,
        before,
        closed,
        acls_lost,
        left_out,
        xattrs,
    } = staged;
    let name = &name;
    let fail = |m: String| Step::Stop(OpOutcome::Failed(format!("{}: {m}", lossy(name))));
    let src = spec.src_dir.join(name);
    let dest = spec.dest_dir.join(name);
    let is_move = spec.kind == JobKind::Move;
    let restore = on_host_move.then_some(src.as_path());
    // where a download lands on this side
    let received = match &stage {
        Stage::Local(_, real) => Some(real.join(name)),
        Stage::Remote(..) => None,
    };
    if overwrite
        && let Stage::Local(t, _) = &stage
        && let Err(e) = flush_staged(&*incoming.disk, &t.path().join(name), &dest)
    {
        r.warnings.extend(discard(stage));
        return fail(crate::tr!(
            "디스크에 쓰지 못함: {e}",
            "Could not write to the disk: {e}"
        ));
    }
    let raw = os_bytes(name);
    // one that waited for the sync of its batch
    let deferred = overwrite && !on_host_move;
    // a move's item is identified while only we can reach it, and can be
    // stopped there; after Esc its source stays anyway
    let mut identity = None;
    if before.is_some()
        && !ctl.is_cancelled()
        && let Stage::Remote(s, _, p) = &stage
    {
        identity = identity_of(s, p, &raw, ctl.cancel_flag());
    }
    let agreed = approved.as_ref().filter(|_| deferred);
    let how = Placing {
        replace: overwrite,
        keep_old: deferred,
        approved: agreed.map(|(id, _)| (id.as_slice(), &*raw)),
        approved_ctime: agreed.and_then(|(_, ctime)| ctime.as_deref()),
        stamp: identity.is_some(),
    };
    let mut id = None;
    match place(stage, name, how, restore) {
        Ok(Placed::Done(w)) => {
            r.warnings.extend(w);
            if let Some(path) = &received {
                incoming.take_in(path, ctl);
                r.marks.note(&dest);
            }
        }
        Ok(Placed::Server {
            warning,
            ctime,
            old,
        }) => {
            r.warnings.extend(warning);
            id = identity.zip(ctime);
            aside.extend(old);
        }
        Ok(Placed::Changed(warning)) => {
            r.warnings.extend(warning);
            return Step::Skipped(Some(crate::tr!(
                "승인한 뒤에 대상이 바뀌었거나 확인할 수 없어 덮어쓰지 않음: {}",
                "Not replaced: the target changed after you agreed, or cannot be told: {}",
                lossy(name)
            )));
        }
        Ok(Placed::Taken) => {
            return Step::Skipped(Some(format!("{}: {}", appeared_msg(), lossy(name))));
        }
        Err(e) => {
            return fail(crate::tr!(
                "제자리로 옮기지 못함: {e}",
                "Cannot move into place: {e}"
            ));
        }
    }
    r.warnings.extend(closed.map(|p| closed_off_warning(&p)));
    r.overwritten += usize::from(overwrite);
    // what Windows could not make is not in the copy: told, and a move's
    // source stays (it is the only place those entries are left)
    r.warnings
        .extend(left_out.as_ref().map(|l| l.warning.clone()));
    // entries that arrived and were left out make what the server counted
    let left_out_n = left_out.as_ref().map_or(0, |l| l.count as u64);
    let left_out = left_out.is_some();
    if acls_lost && before.is_some() {
        return Step::Partial(crate::tr!(
            "ACL을 옮길 수 없어 원본을 지우지 않음: {}",
            "Source kept: its ACLs could not travel: {}",
            lossy(name)
        ));
    }
    if left_out && before.is_some() {
        return Step::Partial(crate::tr!(
            "Windows에서 만들 수 없는 항목이 있어 원본을 지우지 않음: {}",
            "Source kept: Windows cannot make some of its entries: {}",
            lossy(name)
        ));
    }
    let xattrs = match (xattrs, route) {
        // a disk or another tar may still have dropped them
        (XattrPlan::KeepMac(sent), Route::Down(s) | Route::Between(s, _)) => {
            let to = spec.dst.session();
            let got = mac_xattrs(s, to, &spec.dest_dir, name, ctl.cancel_flag());
            if ctl.is_cancelled() {
                return if is_move {
                    Step::Partial(crate::tr!(
                        "취소되어 원본을 지우지 않음: {}",
                        "Cancelled, source kept: {}",
                        lossy(name)
                    ))
                } else {
                    Step::Done
                };
            }
            match got {
                Some(got) if got == sent => XattrPlan::None,
                Some(_) => XattrPlan::LostMac,
                None => XattrPlan::UnknownMac,
            }
        }
        (plan, _) => plan,
    };
    let lost = match xattrs {
        XattrPlan::None | XattrPlan::Keep | XattrPlan::KeepMac(_) => None,
        XattrPlan::Lost => Some(crate::tr!(
            "{}: 확장 속성(user.*)은 옮겨지지 않음",
            "{}: extended attributes (user.*) did not travel",
            lossy(name)
        )),
        XattrPlan::LostMac => Some(crate::tr!(
            "{}: 리소스 포크·확장 속성이 옮겨지지 않음",
            "{}: resource forks and extended attributes did not travel",
            lossy(name)
        )),
        XattrPlan::UnknownMac => Some(crate::tr!(
            "{}: 리소스 포크·확장 속성이 옮겨졌는지 확인하지 못함",
            "{}: could not check whether resource forks and extended attributes travelled",
            lossy(name)
        )),
    };
    if let Some(msg) = lost {
        if before.is_some() {
            return Step::Partial(crate::tr!(
                "{msg}, 원본을 지우지 않음",
                "{msg}, source kept"
            ));
        }
        r.warnings.push(msg);
    }
    let Some(before) = before else {
        // a copied folder: names differing only in case may have become one
        // on the way (a move checks this below, before deleting)
        if src_is_dir && !on_host_move {
            let sent = count(&spec.src, &spec.src_dir, name, ctl.cancel_flag());
            let got =
                count(&spec.dst, &spec.dest_dir, name, ctl.cancel_flag()).map(|n| n + left_out_n);
            if ctl.is_cancelled() {
                return Step::Done;
            }
            if sent.is_none() || got.is_none() {
                return Step::Partial(crate::tr!(
                    "복사는 했지만 받은 항목 수를 원본과 맞춰 보지 못함: {}",
                    "Copied, but the received entry count could not be checked against the source: {}",
                    lossy(name)
                ));
            }
            if got != sent {
                return Step::Partial(crate::tr!(
                    "받은 항목 수가 원본과 달라 일부가 합쳐졌을 수 있음(대소문자만 다른 이름 등): {}",
                    "Fewer entries arrived than were sent; some may have merged (names differing only in case?): {}",
                    lossy(name)
                ));
            }
        }
        return Step::Done;
    };
    match kind(&spec.dst, &dest) {
        Ok(Kind::Missing) => {
            return fail(crate::tr!(
                "전송 후 대상이 없어 원본을 지우지 않음",
                "Source kept: the destination is missing after the transfer"
            ));
        }
        Err(e) => {
            return fail(crate::tr!(
                "전송 확인 실패, 원본을 지우지 않음 ({e})",
                "Transfer check failed, source kept ({e})"
            ));
        }
        Ok(_) => {}
    }
    // A remote source is deleted for good, so it is first set aside in a
    // private dir next to it: whatever is checked below is exactly what
    // gets deleted, even if someone recreates the name meanwhile.
    // Names that differ only in case (`a`, `A`) become one on a disk that
    // ignores case: then fewer entries arrived than were sent. (A change to
    // the source meanwhile is caught by its fingerprint below.)
    let sent = count(&spec.src, &spec.src_dir, name, ctl.cancel_flag());
    let got = count(&spec.dst, &spec.dest_dir, name, ctl.cancel_flag());
    if ctl.is_cancelled() {
        return Step::Partial(crate::tr!(
            "취소되어 원본을 지우지 않음: {}",
            "Cancelled, source kept: {}",
            lossy(name)
        ));
    }
    if sent.is_none() || got != sent {
        return Step::Partial(crate::tr!(
            "받은 항목 수를 원본과 맞춰 보지 못해(대소문자만 다른 이름 등) 원본을 지우지 않음: {}",
            "Source kept: cannot match the received item count to the source (names differing only in case?): {}",
            lossy(name)
        ));
    }
    // the source goes only once this copy is on the disk
    Step::Later(Waiting {
        name: name.clone(),
        before,
        count: sent,
        placed: received.as_deref().and_then(landed),
        id,
        replaced: false,
    })
}

/// Delete a moved local source (to the trash) if it is still what was sent.
fn delete_local_source(
    spec: &TransferSpec,
    name: &OsString,
    before: Option<String>,
    ctl: &mut dyn TransferCtl,
) -> Step<'static> {
    let src = spec.src_dir.join(name);
    let cancelled = || {
        Step::Partial(crate::tr!(
            "취소되어 원본을 지우지 않음: {}",
            "Cancelled, source kept: {}",
            lossy(name)
        ))
    };
    let after = stamp(&spec.src, &spec.src_dir, name, ctl.cancel_flag());
    if ctl.is_cancelled() {
        return cancelled();
    }
    if before.is_none() || after != before {
        return Step::Partial(changed_msg(name));
    }
    // The local tar to a server leaves out resource forks and Finder data
    // (macOS): the copy lacks them, so the source stays. (Linux ones are
    // the xattr plan's above.)
    if cfg!(target_os = "macos") && crate::platform::tree_has_lost_xattrs(&src, ctl.cancel_flag()) {
        if ctl.is_cancelled() {
            return cancelled();
        }
        return Step::Partial(crate::tr!(
            "리소스 포크·확장 속성은 서버로 옮겨지지 않아 원본을 지우지 않음: {}",
            "Source kept: resource forks and extended attributes do not travel to the server: {}",
            lossy(name)
        ));
    }
    match delete_source(spec, name, ctl.finder()) {
        Ok(()) => Step::Done,
        Err(e) if e == crate::trash::finder_cancelled_msg() => Step::Partial(crate::tr!(
            "{}: 복사는 끝났고 원본은 그대로 둠 ({e}){}",
            "{}: copied, and the source stays ({e}){}",
            lossy(name),
            ctl.finder().box_note()
        )),
        Err(e) => Step::Partial(crate::tr!(
            "{}: 원본을 지우지 못함 ({e})",
            "{}: cannot delete the source ({e})",
            lossy(name)
        )),
    }
}

/// Move a quarantined source back to where it was, never replacing
/// anything there; `why`, plus where it stayed when that did not work.
fn put_back(
    s: &RemoteSession,
    spec: &TransferSpec,
    qdir: &Path,
    name: &OsString,
    why: String,
    lost: &mut bool,
) -> String {
    let back = place_cmd(
        &s.os,
        &b(&qdir.join(name)),
        &b(&spec.src_dir.join(name)),
        &b(qdir),
        false,
    );
    let out = s.exec(&back);
    *lost |= out.is_err();
    match out {
        Ok(o) if o.code == Some(0) => why,
        _ => crate::tr!(
            "{why} · 원본이 격리 폴더에 남음: {}",
            "{why} · The source stayed in the quarantine folder: {}",
            qdir.join(name).to_string_lossy()
        ),
    }
}

fn changed_msg(name: &OsString) -> String {
    crate::tr!(
        "{}: 원본이 전송 중 바뀌었거나 대상과 같은 파일이라 원본을 지우지 않음",
        "{}: source kept, it changed during the transfer or is the same file as the target",
        lossy(name)
    )
}

/// Move `src_dir/name` into a fresh `.hdir-del.*` dir, re-check its
/// fingerprint there and delete it only if it still matches `before`;
/// otherwise put it back without replacing anything.
fn delete_remote_source(
    s: &RemoteSession,
    spec: &TransferSpec,
    name: &OsString,
    before: Option<String>,
    cancel: &AtomicBool,
    lost: &mut bool,
) -> Step<'static> {
    let keep = Step::Partial;
    // "<top ctime> <tree checksum>": the ctime is checked by the quarantine
    // itself, right before the rename that changes it.
    let Some((c0, t0)) = before.as_deref().and_then(|b| b.split_once(' ')) else {
        return keep(changed_msg(name));
    };
    let cmd = quarantine_cmd(&s.os, &b(&spec.src_dir), &os_bytes(name), c0.as_bytes());
    let out = match s.exec(&cmd) {
        Ok(o) if o.code == Some(0) => o,
        Ok(o) if o.code == Some(SOURCE_CHANGED) => return keep(changed_msg(name)),
        Ok(o) if o.code == Some(crate::remote::DELETE_PROTECTED) => {
            return keep(crate::tr!(
                "삭제 거부: 홈 디렉터리 또는 그 상위라 원본을 지우지 않음: {}",
                "Delete refused: the source is the home directory or above, kept: {}",
                lossy(name)
            ));
        }
        Ok(o) if o.code == Some(UNSAFE_DIR) => {
            return keep(crate::tr!(
                "다른 사용자가 바꿀 수 있는 폴더라 원본을 지우지 않음: {}",
                "Source kept: a folder other users can change: {}",
                lossy(name)
            ));
        }
        Ok(o) => {
            return keep(crate::tr!(
                "{}: 원본을 지우지 못함 ({})",
                "{}: cannot delete the source ({})",
                lossy(name),
                code_err(&o)
            ));
        }
        Err(e) => {
            *lost = true;
            // the answer may be what was lost, after the source was set aside
            return keep(crate::tr!(
                "{}: 원본을 지우지 못함 ({}) · {}의 격리 폴더(.hdir-del.*)에 있을 수 있음",
                "{}: cannot delete the source ({}) · it may be in a quarantine folder (.hdir-del.*) in {}",
                lossy(name),
                e.message(),
                spec.src_dir.display()
            ));
        }
    };
    let Some(q) = parse_quarantine(&out.stdout) else {
        return keep(crate::tr!(
            "{}: 원본을 지우지 못함 (격리 폴더를 알 수 없음)",
            "{}: cannot delete the source (quarantine folder unknown)",
            lossy(name)
        ));
    };
    let qdir = spec.src_dir.join(crate::platform::os_from_bytes(q));
    let cmd = stamp_cmd(&s.os, &b(&qdir), &os_bytes(name));
    let after = match s.exec_cancellable(&cmd, cancel) {
        Ok(o) => (o.code == Some(0))
            .then(|| String::from_utf8(o.stdout).ok())
            .flatten(),
        Err(e) if !cancel.load(Ordering::Relaxed) => {
            // no point in asking for it back: nothing answers
            *lost = true;
            return keep(crate::tr!(
                "{}: 원본을 지우지 못함 ({}) · 원본이 격리 폴더에 남음: {}",
                "{}: cannot delete the source ({}) · The source stayed in the quarantine folder: {}",
                lossy(name),
                e.message(),
                qdir.join(name).to_string_lossy()
            ));
        }
        Err(_) => None,
    };
    let tree = after
        .as_deref()
        .and_then(|a| a.trim().split_once(' '))
        .map(|(_, t)| t);
    let cancelled = || cancel.load(Ordering::Relaxed);
    if cancelled() || tree != Some(t0) {
        let why = if cancelled() {
            crate::tr!(
                "{}: 취소되어 원본을 지우지 않음",
                "{}: cancelled, source kept",
                lossy(name)
            )
        } else {
            changed_msg(name)
        };
        return keep(put_back(s, spec, &qdir, name, why, lost));
    }
    let ends = std::sync::Mutex::new(Vec::new());
    if let Err(e) = remote_ops::delete_telling(s, &qdir, std::slice::from_ref(name), cancel, &ends)
    {
        let left = crate::sftp_ops::End::Left;
        let began = ends
            .lock()
            .is_ok_and(|ends| ends.iter().any(|e| *e != left));
        // Half of a folder under its old name would pass for the whole.
        if cancelled() && began {
            return keep(crate::tr!(
                "{}: 취소함 · 복사는 끝났고 원본은 일부나 전부가 지워졌을 수 있음 · 남은 원본: {}",
                "{}: cancelled · it was copied, and its source may be partly or wholly gone · what is left of it: {}",
                lossy(name),
                qdir.join(name).to_string_lossy()
            ));
        }
        let mut why = crate::tr!(
            "{}: 원본을 지우지 못함 ({e})",
            "{}: cannot delete the source ({e})",
            lossy(name)
        );
        if began {
            why.push_str(crate::i18n::t(
                " · 일부는 이미 지워졌을 수 있음",
                " · some of it may be gone already",
            ));
        }
        return keep(put_back(s, spec, &qdir, name, why, lost));
    }
    // The item is gone; an empty dir left behind is only cosmetic.
    let _ = remote_ops::rmdir(s, &qdir);
    Step::Done
}

thread_local! {
    /// Per thread: [`run`] runs on the caller's thread, and tests run on
    /// many at once (a process-wide flag was reset by another test's run).
    static LAST_RUN_USED_RSYNC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Test/diagnostic hook: whether the most recent [`run`] call on this
/// thread executed `rsync`.
#[doc(hidden)]
pub fn last_run_used_rsync() -> bool {
    LAST_RUN_USED_RSYNC.with(std::cell::Cell::get)
}

/// What [`run`] found out about the two folders before the transfer.
struct Checked {
    /// The physical path of a local destination ([`dest_dir_ok`]).
    real: Option<PathBuf>,
    /// [`src_dir_id`]
    src_id: String,
    /// [`dest_chain`]
    chain: Vec<String>,
    /// [`fs_clock`] of the destination just before rsync was started.
    since: std::cell::Cell<Option<(i64, i64)>>,
}

impl Checked {
    fn new(spec: &TransferSpec) -> Result<Checked, String> {
        let real = dest_dir_ok(&spec.dst, &spec.dest_dir)?;
        // Senders check the source folder is still this one before reading.
        let src_id = src_dir_id(&spec.src, &spec.src_dir)?;
        let chain = dest_chain(&spec.dst, &spec.dest_dir)?;
        Ok(Checked {
            real,
            src_id,
            chain,
            since: Default::default(),
        })
    }

    /// The folders are still the same ones (the destination is looked at last).
    fn still_holds(&self, spec: &TransferSpec) -> bool {
        src_dir_id(&spec.src, &spec.src_dir).as_ref() == Ok(&self.src_id)
            && dest_chain(&spec.dst, &spec.dest_dir).as_ref() == Ok(&self.chain)
    }
}

fn try_rsync(
    spec: &TransferSpec,
    route: &Route<'_>,
    checked: &Checked,
    ctl: &mut dyn TransferCtl,
) -> Option<OpReport> {
    let bin = std::ffi::OsStr::new("rsync");
    try_rsync_with_bin(spec, route, checked, ctl, bin, true)
}

/// Which of the items rsync has named, from its `-v` lines.
struct Seen<'a> {
    names: std::collections::HashSet<&'a std::ffi::OsStr>,
    /// Their names, the last one named last.
    tops: Vec<OsString>,
    /// The item of the file being copied. Lines about folders and links may
    /// come in between: they are not about a copy.
    copying: Option<OsString>,
    /// The items named by something inside them.
    folders: std::collections::HashSet<OsString>,
}

impl<'a> Seen<'a> {
    fn new(names: &'a [OsString]) -> Self {
        Self {
            names: names.iter().map(OsString::as_os_str).collect(),
            tops: Vec::new(),
            copying: None,
            folders: Default::default(),
        }
    }

    /// Takes the line `rel`; true when a file named by it is copied now.
    /// Lines that are about no item (a login message) are left out.
    fn line(&mut self, rel: &str) -> bool {
        let first =
            |s: &str| OsString::from(s.trim_end_matches('/').split('/').next().unwrap_or(""));
        let mut top = first(rel);
        // a link's line ends in ` -> target` (a name can hold that as well)
        let mut link = false;
        if !self.names.contains(top.as_os_str())
            && let Some((name, _)) = rel.split_once(" -> ")
        {
            top = first(name);
            link = true;
        }
        if !self.names.contains(top.as_os_str()) {
            return false;
        }
        if !link && rel.contains('/') {
            self.folders.insert(top.clone());
        }
        self.tops.retain(|t| *t != top);
        self.tops.push(top.clone());
        let file = !link && !rel.ends_with('/');
        if file {
            self.copying = Some(top);
        }
        file
    }

    /// The items rsync is through with. After a cancel the one named last and
    /// the one being copied may have been cut off (with --partial it sits at
    /// its final name), so they do not count.
    fn completed(&self, cancelled: bool) -> std::collections::HashSet<OsString> {
        let mut done: std::collections::HashSet<OsString> = self.tops.iter().cloned().collect();
        if cancelled {
            for cut in self.tops.last().into_iter().chain(&self.copying) {
                done.remove(cut);
            }
        }
        done
    }
}

/// What tells a whole copy from a broken one, of the items `names` in `dir`:
/// a file's size and its time in seconds (older rsyncs send no more), None for
/// a link. Folders are left out. One listing, however many names there are.
fn stamps(
    side: &Side,
    dir: &Path,
    names: &std::collections::HashSet<OsString>,
) -> Option<std::collections::HashMap<OsString, Option<(u64, u64)>>> {
    let crate::panel::Listed { entries, .. } = match side {
        Side::Local => crate::panel::read_listing(dir, true),
        Side::Remote(s) => s.list(dir, true),
    }
    .ok()?;
    let of = |e: crate::panel::Entry| {
        let what = match e.kind {
            crate::panel::EntryKind::File => {
                let since = e.modified?.duration_since(std::time::UNIX_EPOCH).ok()?;
                Some((e.size, since.as_secs()))
            }
            crate::panel::EntryKind::Symlink { .. } => None,
            _ => return None,
        };
        names.contains(&e.os_name).then_some((e.os_name, what))
    };
    Some(entries.into_iter().filter_map(of).collect())
}

/// Which of `names` are at the destination as whole copies after a run that
/// did not end well. With `--partial` rsync leaves a file that failed its
/// check under its final name, filled up to the full size; only the time of
/// the source is not given to it. What cannot be told does not count: folders,
/// and everything when a side does not answer.
fn arrived(
    spec: &TransferSpec,
    names: &std::collections::HashSet<OsString>,
) -> std::collections::HashSet<OsString> {
    looked_up(spec, names).unwrap_or_default()
}

/// [`arrived`], with `None` when a side does not answer.
fn looked_up(
    spec: &TransferSpec,
    names: &std::collections::HashSet<OsString>,
) -> Option<std::collections::HashSet<OsString>> {
    if names.is_empty() {
        return Some(Default::default());
    }
    let from = stamps(&spec.src, &spec.src_dir, names)?;
    let mut to = stamps(&spec.dst, &spec.dest_dir, names)?;
    to.retain(|n, stamp| from.get(n) == Some(stamp));
    Some(to.into_keys().collect())
}

/// Names that are one name on a disk that ignores case or the way a letter is
/// composed (APFS): one would overwrite the other.
fn fold_together(names: &[OsString]) -> bool {
    let mut seen = std::collections::HashSet::with_capacity(names.len());
    names.iter().any(|n| !seen.insert(fold_name(n)))
}

/// `name` as such a disk tells names apart.
fn fold_name(name: &OsString) -> String {
    use unicode_normalization::UnicodeNormalization;
    name.to_string_lossy().to_lowercase().nfd().collect()
}

fn try_rsync_with_bin(
    spec: &TransferSpec,
    route: &Route<'_>,
    checked: &Checked,
    ctl: &mut dyn TransferCtl,
    local_bin: &std::ffi::OsStr,
    check_on_path: bool,
) -> Option<OpReport> {
    use crate::rsync::{self, BuildError, Direction, RsyncEvent, RunOutcome, Transport};

    if cfg!(windows) {
        return None;
    }
    let (dir, sess) = match route {
        Route::Up(s) => (Direction::Upload, *s),
        Route::Down(s) => (Direction::Download, *s),
        _ => return None,
    };
    if !spec.rsync.enabled || spec.kind != JobKind::Copy {
        return None;
    }
    if fold_together(&spec.names) {
        return None;
    }

    let local_present = if check_on_path {
        let path_env = std::env::var_os("PATH");
        let bin_str = local_bin.to_string_lossy();
        crate::clipboard::on_path(&bin_str, path_env.as_deref())
    } else {
        true
    };
    let local_probe = if local_present {
        rsync::probe_local_version(local_bin)
    } else {
        None
    };
    let remote_probe = if local_probe.is_some() {
        sess.exec(rsync::remote_probe_cmd())
            .ok()
            .filter(|out| out.code == Some(0))
    } else {
        None
    };
    if rsync::decide_transport(
        &spec.rsync,
        true,
        true,
        !cfg!(windows),
        local_probe.is_some(),
        remote_probe.is_some(),
    ) != Transport::Rsync
    {
        return None;
    }

    let local_ver = local_probe.flatten();
    let remote_ver = remote_probe
        .as_ref()
        .and_then(|out| rsync::parse_rsync_version(&String::from_utf8_lossy(&out.stdout)));
    let mode = rsync::choose_args_mode(local_ver, remote_ver);

    let sources: Vec<PathBuf> = spec
        .names
        .iter()
        .map(|n| match dir {
            Direction::Upload => spec.src_dir.join(n),
            Direction::Download => crate::clipboard::full_path(&spec.src_dir, n, true),
        })
        .collect();
    // a local destination by the path that was checked, with no link in it
    let dest_dir = checked.real.as_ref().unwrap_or(&spec.dest_dir);
    let mut argv = match rsync::build_argv(dir, &sess.target, &sources, dest_dir, &spec.rsync, mode)
    {
        Ok(a) => a,
        Err(BuildError::Fallback(_)) => return None,
        Err(BuildError::Invalid(e)) => return Some(OpReport::failed(e)),
    };

    // first of the rules (kept until rsync is through)
    let left_out = match dir {
        Direction::Upload => {
            match rsync_leaves_out(&spec.src_dir, &spec.names, ctl.cancel_flag()) {
                Ok(l) => l,
                Err(_) => return None, // the built-in transfer says what is wrong
            }
        }
        Direction::Download => None,
    };
    if let Some(l) = &left_out {
        let mut rule = OsString::from("--exclude-from=");
        rule.push(l.path());
        argv.insert(0, rule);
    }

    // Check destination existence right before spawning rsync (after all SSH
    // version probes) so existing files/folders/dangling links always go
    // through the built-in conflict prompt (ctl.on_conflict) instead of being
    // silently overwritten or merged.
    for name in &spec.names {
        let dest = spec.dest_dir.join(name);
        match kind(&spec.dst, &dest) {
            Ok(Kind::Missing) => {}
            Ok(_) | Err(_) => return None,
        }
    }
    // The probes above took a while. If a folder was replaced since, the
    // built-in transfer finds out and says so. (rsync looks the paths up again
    // itself, so a swap in the moment until then cannot be ruled out.)
    if !checked.still_holds(spec) {
        return None;
    }

    // before rsync writes anything
    if matches!(spec.dst, Side::Local) {
        checked.since.set(fs_clock(dest_dir));
    }
    LAST_RUN_USED_RSYNC.with(|f| f.set(true));
    let count = spec.names.len() as u64;
    ctl.started(Totals {
        files: count,
        bytes: 0,
    });
    let mut prev_file_bytes = 0u64;
    let mut current = sources
        .first()
        .cloned()
        .unwrap_or_else(|| spec.dest_dir.clone());
    let mut seen = Seen::new(&spec.names);
    // whatever rsync said, also what is not understood
    let mut began = false;
    // the items whose line is out already
    let mut told = std::collections::HashSet::new();
    let outcome = rsync::run_program_polling(local_bin, &argv, |ev| {
        began |= ev.is_some();
        match ev {
            Some(RsyncEvent::Item(rel)) => {
                let before = seen.copying.clone();
                if seen.line(&rel) {
                    // rsync is on the next item: the one before is through.
                    // A folder waits for the end: whether it arrived cannot
                    // be looked up, should the run not end well
                    if let Some(done) = before
                        .filter(|b| Some(b) != seen.copying.as_ref() && !seen.folders.contains(b))
                        && let Some(i) = spec.names.iter().position(|n| *n == done)
                        && told.insert(done)
                    {
                        ctl.on_line(Mark::Done, &sources[i]);
                    }
                    prev_file_bytes = 0;
                    current = spec.src_dir.join(&rel);
                }
            }
            Some(RsyncEvent::Progress(p)) => {
                let delta = p.bytes.saturating_sub(prev_file_bytes);
                prev_file_bytes = p.bytes;
                if delta > 0 {
                    ctl.on_progress(delta, &current);
                }
            }
            Some(RsyncEvent::Other | RsyncEvent::Line(_)) | None => {}
        }
        ctl.is_cancelled()
    });
    // The connection was lost before rsync did anything: the built-in transfer
    // starts from the beginning. Not when the server is still gone (the message
    // of ssh says more), nor when rsync was to leave something out (the
    // built-in transfer copies everything).
    let lost = matches!(
        &outcome,
        RunOutcome::Failed {
            code: Some(rsync::SSH_FAILED),
            ..
        }
    );
    let picks = spec.rsync.respect_gitignore || !spec.rsync.exclude.is_empty();
    if lost && !began {
        if ctl.is_cancelled() {
            return Some(report(OpOutcome::Cancelled));
        }
        let untouched = || {
            let mut names = spec.names.iter().map(|n| spec.dest_dir.join(n));
            names.all(|dest| kind(&spec.dst, &dest) == Ok(Kind::Missing))
        };
        if !picks && checked.still_holds(spec) && untouched() {
            LAST_RUN_USED_RSYNC.with(|f| f.set(false));
            return None;
        }
    }
    // After an incomplete run a name in the output is no proof that the item
    // has arrived.
    let cancelled = matches!(outcome, RunOutcome::Cancelled);
    let mut completed = seen.completed(cancelled);
    if cancelled {
        let there = arrived(spec, &completed);
        completed.retain(|n| there.contains(n));
    }
    // What is at the destination after a run that did not end well, asked
    // once: of the items to report, and of those told as copied.
    let ended_badly = matches!(
        outcome,
        RunOutcome::Partial { .. } | RunOutcome::Failed { .. }
    );
    let mut there = None;
    if matches!(outcome, RunOutcome::Partial { .. }) {
        let asked = completed.union(&told).cloned().collect();
        there = looked_up(spec, &asked);
        completed.retain(|n| there.as_ref().is_some_and(|t| t.contains(n)));
    }
    if matches!(outcome, RunOutcome::Failed { .. }) {
        completed.clear(); // the report says that nothing is known to be done
        there = looked_up(spec, &told);
    }
    let done_sources: Vec<PathBuf> = spec
        .names
        .iter()
        .zip(&sources)
        .filter(|(n, _)| completed.contains(*n))
        .map(|(_, s)| s.clone())
        .collect();
    // A line told as copied stands unless the item is seen not to be there:
    // then it is failed too, after it. With no answer nothing is taken back.
    for (n, s) in spec.names.iter().zip(&sources) {
        let done = completed.contains(n);
        if done {
            ctl.on_item_done(s);
        }
        if !told.contains(n) {
            if done {
                ctl.on_line(Mark::Done, s);
            } else if ended_badly {
                ctl.on_line(Mark::Failed, s);
            }
        } else if !done && there.as_ref().is_some_and(|t| !t.contains(n)) {
            ctl.on_line(Mark::Failed, s);
        }
    }
    // Of an item rsync named and did not get through, some may have arrived.
    let cut = matches!(outcome, RunOutcome::Partial { .. } | RunOutcome::Cancelled);
    let partly: Vec<PathBuf> = spec
        .names
        .iter()
        .zip(&sources)
        .filter(|(n, _)| cut && !completed.contains(*n) && seen.tops.contains(n))
        .map(|(_, s)| s.clone())
        .collect();
    let report = match outcome {
        RunOutcome::Done { .. } => Some(OpReport {
            outcome: OpOutcome::Done,
            unfinished: Vec::new(),
            denied: None,
            tops: Default::default(),
            moved: Vec::new(),
            marks: Default::default(),
            overwritten: 0,
            skipped: 0,
            copied: done_sources.len(),
            partial: 0,
            removed_dirs: Vec::new(),
            warnings: Vec::new(),
            done_sources,
            changed: 0,
            not_on_disk: false,
        }),
        RunOutcome::Vanished { message, .. } => Some(OpReport {
            outcome: OpOutcome::Done,
            unfinished: Vec::new(),
            denied: None,
            tops: Default::default(),
            moved: Vec::new(),
            marks: Default::default(),
            overwritten: 0,
            skipped: 0,
            copied: done_sources.len(),
            partial: 0,
            removed_dirs: Vec::new(),
            warnings: vec![message],
            done_sources,
            changed: 0,
            not_on_disk: false,
        }),
        RunOutcome::Partial { message, .. } => Some(OpReport {
            outcome: OpOutcome::Done,
            unfinished: Vec::new(),
            denied: None,
            tops: Default::default(),
            moved: Vec::new(),
            marks: Default::default(),
            overwritten: 0,
            skipped: 0,
            copied: done_sources.len(),
            partial: spec.names.len().saturating_sub(done_sources.len()).max(1),
            removed_dirs: Vec::new(),
            warnings: vec![message],
            done_sources,
            changed: 0,
            not_on_disk: false,
        }),
        RunOutcome::Cancelled => Some(OpReport {
            outcome: OpOutcome::Cancelled,
            unfinished: Vec::new(),
            denied: None,
            tops: Default::default(),
            moved: Vec::new(),
            marks: Default::default(),
            overwritten: 0,
            skipped: 0,
            copied: done_sources.len(),
            partial: 0,
            removed_dirs: Vec::new(),
            warnings: vec![
                crate::i18n::t(
                    "전송이 취소되어 대상에 일부 부분 파일이 남을 수 있음",
                    "Transfer cancelled; partial files may remain at the destination",
                )
                .to_string(),
            ],
            done_sources,
            changed: 0,
            not_on_disk: false,
        }),
        // (--partial leaves a file that was cut off under its final name)
        RunOutcome::Failed { message, .. } if began && spec.rsync.partial => {
            Some(OpReport::failed(crate::tr!(
                "{} (대상에 일부 부분 파일이 남을 수 있음)",
                "{} (partial files may remain at the destination)",
                message
            )))
        }
        RunOutcome::Failed { message, .. } => Some(OpReport::failed(message)),
    };
    report.map(|mut r| {
        r.tops.partly = partly;
        r
    })
}

// ---- received files and the disk ----

/// What a download put in place and is not yet known to be on the disk. tar,
/// scp and rsync write without flushing.
pub(crate) struct Received {
    disk: Arc<dyn Disk>,
    set: Unflushed,
    missed: Vec<PathBuf>,
    /// Why a flush of what is in `set` or before cannot be relied on.
    broken: Option<Unsure>,
    /// Only what changed from then on ([`fs_clock`]) was written by us.
    since: Option<(i64, i64)>,
}

/// Why what was received may not be on the disk.
#[derive(Debug, Clone)]
enum Unsure {
    /// These could not be opened to be flushed.
    Missed(Vec<PathBuf>),
    /// Esc while flushing.
    GivenUp,
    Failed(String),
}

impl Received {
    pub(crate) fn new() -> Self {
        Received {
            disk: durable::disk(),
            set: Unflushed::default(),
            missed: Vec::new(),
            broken: None,
            since: None,
        }
    }

    /// Whether the `waiting` sources have waited for a flush long enough.
    pub(crate) fn batch_is_full(&self, waiting: usize) -> bool {
        let (files, bytes) = self.disk.batch();
        waiting > 0 && (self.set.files.len().max(waiting) >= files || self.set.bytes >= bytes)
    }

    /// Note `path` and everything below it, now in place.
    pub(crate) fn take_in(&mut self, path: &Path, ctl: &mut dyn TransferCtl) {
        // a cancel from before does not stop it, as for the flush itself
        let before = ctl.is_cancelled();
        let mut todo = vec![path.to_path_buf()];
        while let Some(p) = todo.pop() {
            if !before && ctl.is_cancelled() {
                self.broken = Some(Unsure::GivenUp);
                return;
            }
            if let Err(e) = self.take_one(&p, &mut todo, ctl) {
                self.broken = Some(Unsure::Failed(crate::tr!(
                    "디스크에 쓰지 못함: {e}",
                    "Could not write to the disk: {e}"
                )));
                return;
            }
        }
    }

    fn take_one(
        &mut self,
        path: &Path,
        todo: &mut Vec<PathBuf>,
        ctl: &mut dyn TransferCtl,
    ) -> std::io::Result<()> {
        let meta = std::fs::symlink_metadata(path)?;
        let ours = self.since.is_none_or(|since| changed_at(&meta) >= since);
        if meta.is_dir() {
            if ours {
                self.set.folder(path);
            }
            for e in std::fs::read_dir(path)? {
                todo.push(e?.path());
            }
        } else if !ours {
            return Ok(());
        } else if meta.is_file() {
            match durable::open_written(path)? {
                Some(f) => {
                    self.disk.written(&f, path)?;
                    self.set.file(path, Some(&f), meta.len());
                }
                None => self.missed.push(path.to_path_buf()),
            }
        } else {
            self.set.entry(path);
        }
        // one huge folder: the list does not grow without end
        if self.set.len() >= self.disk.within() {
            let set = std::mem::take(&mut self.set);
            match flush_written(ctl, Arc::clone(&self.disk), set) {
                Ok(missed) => self.missed.extend(missed),
                Err(e) => self.broken = Some(unsure(e)),
            }
        }
        Ok(())
    }

    /// The one flush of everything taken in since the last. `Err`: it may not
    /// be on the disk.
    fn flush(&mut self, ctl: &mut dyn TransferCtl, r: &mut OpReport) -> Result<(), Unsure> {
        let set = std::mem::take(&mut self.set);
        let done = flush_written(ctl, Arc::clone(&self.disk), set);
        let mut missed = std::mem::take(&mut self.missed);
        if let Ok(more) = &done {
            missed.extend_from_slice(more);
        }
        // told however the flush went
        let told = missed_warning(&missed).map(|w| r.warnings.push(w));
        let why = self.broken.take().or_else(|| match done {
            Err(e) => Some(unsure(e)),
            Ok(_) => told.map(|()| Unsure::Missed(missed)),
        });
        let Some(why) = why else {
            return Ok(());
        };
        r.not_on_disk = true;
        if let Unsure::Failed(e) = &why {
            r.warnings.push(e.clone());
        }
        Err(why)
    }

    /// Flush what was taken in; `false`: it may not be on the disk, and
    /// that is how the job ends.
    pub(crate) fn flush_or_end(&mut self, ctl: &mut dyn TransferCtl, r: &mut OpReport) -> bool {
        self.flush(ctl, r)
            .map_err(|why| ended_unsure(r, why))
            .is_ok()
    }

    /// [`Received::flush`] at the end of the job: a failure is how it ended.
    pub(crate) fn finish(mut self, ctl: &mut dyn TransferCtl, r: &mut OpReport) {
        if let Err(why) = self.flush(ctl, r) {
            ended_unsure(r, why);
        }
    }
}

/// A flush that failed or was given up is how the job ended.
fn ended_unsure(r: &mut OpReport, why: Unsure) {
    match why {
        Unsure::Failed(e) if !matches!(r.outcome, OpOutcome::Failed(_)) => {
            r.outcome = OpOutcome::Failed(e);
        }
        Unsure::GivenUp if r.outcome == OpOutcome::Done => r.outcome = OpOutcome::Cancelled,
        _ => {}
    }
}

/// When the entry was last changed, by the file system's clock. Unlike the
/// modification time no program can set it.
#[cfg(unix)]
fn changed_at(meta: &std::fs::Metadata) -> (i64, i64) {
    use std::os::unix::fs::MetadataExt;
    (meta.ctime(), meta.ctime_nsec())
}

#[cfg(not(unix))]
fn changed_at(_: &std::fs::Metadata) -> (i64, i64) {
    (0, 0)
}

/// Now, by the clock of the file system `dir` is on: what [`changed_at`] is
/// held against. `None`: it keeps no change time to go by.
#[cfg(unix)]
fn fs_clock(dir: &Path) -> Option<(i64, i64)> {
    let probe = tempfile::Builder::new()
        .prefix(".hdir-mark-")
        .tempfile_in(dir)
        .ok()?;
    let file = probe.as_file();
    let now = changed_at(&file.metadata().ok()?);
    // an old modification time must not take the change time back with it
    file.set_modified(std::time::UNIX_EPOCH).ok()?;
    (changed_at(&file.metadata().ok()?) >= now).then_some(now)
}

/// Windows has no such time: everything is taken in.
#[cfg(not(unix))]
fn fs_clock(_: &Path) -> Option<(i64, i64)> {
    None
}

/// The sources waiting for a flush: flush, then delete each whose copy is on
/// the disk, and tell of the others as kept.
fn settle_sources(
    spec: &TransferSpec,
    real: Option<&Path>,
    waiting: &mut Vec<Waiting>,
    incoming: &mut Received,
    ctl: &mut dyn TransferCtl,
    r: &mut OpReport,
) -> Result<(), Unsure> {
    let flushed = incoming.flush(ctl, r);
    // counted over the whole job, not over this batch
    let of = spec.names.len();
    // nothing more is asked of a server that stopped answering
    let mut lost = matches!(&spec.src, Side::Remote(s) if !s.is_alive());
    let mut shown = false;
    for w in std::mem::take(waiting) {
        let name = lossy(&w.name);
        let there = real.map(|d| d.join(&w.name));
        let on_disk = there.as_ref().is_some_and(|there| match &flushed {
            Ok(()) => true,
            Err(Unsure::Missed(m)) => !m.iter().any(|p| p.starts_with(there)),
            Err(_) => false,
        });
        let cancelled = || {
            Step::Partial(crate::tr!(
                "취소되어 원본을 지우지 않음 (복사는 됨): {name}",
                "Cancelled. Copied, source kept: {name}"
            ))
        };
        let step = match (&spec.src, there) {
            (Side::Remote(s), Some(there)) if on_disk => {
                if ctl.is_cancelled() {
                    cancelled()
                } else if lost {
                    Step::Partial(crate::tr!(
                        "연결이 응답하지 않아 원본을 지우지 않음 (복사는 됨): {name}",
                        "The server stopped answering. Copied, source kept: {name}"
                    ))
                } else if w.replaced {
                    Step::Partial(crate::tr!(
                        "이번 전송의 다른 항목이 덮어써 원본을 지우지 않음: {name}",
                        "Source kept: another item of this transfer replaced what was received: {name}"
                    ))
                } else if w.placed.is_none() || landed(&there) != w.placed {
                    Step::Partial(crate::tr!(
                        "받은 것이 다른 것으로 바뀌었거나 없어져 원본을 지우지 않음: {name}",
                        "Source kept: what was received is gone or another item took its place: {name}"
                    ))
                } else {
                    let now = count(&spec.dst, &spec.dest_dir, &w.name, ctl.cancel_flag());
                    match now {
                        // the count itself gives up on Esc
                        _ if ctl.is_cancelled() => cancelled(),
                        None => Step::Partial(crate::tr!(
                            "받은 항목을 확인하지 못해 원본을 지우지 않음: {name}",
                            "Source kept: what was received could not be checked: {name}"
                        )),
                        now if now != w.count => Step::Partial(crate::tr!(
                            "받은 항목이 바뀌어 원본을 지우지 않음: {name}",
                            "Source kept, what was received has changed: {name}"
                        )),
                        _ => {
                            let at = r.copied + r.partial + r.skipped + 1;
                            ctl.on_deleting(Some((at, of)));
                            shown = true;
                            let cancel = ctl.cancel_flag();
                            delete_remote_source(s, spec, &w.name, w.before, cancel, &mut lost)
                        }
                    }
                }
            }
            _ => Step::Partial(crate::tr!(
                "받은 항목은 대상에 있지만 디스크에 다 써졌는지 몰라 원본을 지우지 않음: {name}",
                "Source kept: the item is at the destination but may not be on the disk yet: {name}"
            )),
        };
        tally(spec.src_dir.join(&w.name), step, ctl, r);
    }
    if shown {
        ctl.on_deleting(None);
    }
    if lost {
        ended_lost(r);
    }
    flushed
}

// ---- what a server received, and its disk ----

/// What of a job to a server waits for its sync, besides the sources.
#[derive(Default)]
struct ServerBatch<'a> {
    /// Items that replace something once the server has synced.
    pending: Vec<Staged<'a>>,
    /// Bytes of the items waiting for a sync.
    bytes: u64,
    /// Stages that hold what was replaced, until the renames are synced.
    aside: Vec<Vec<u8>>,
    /// The server has no `sync`: asked once, told once at the end.
    no_sync: bool,
    /// Moved sources kept because of that.
    kept: usize,
}

impl ServerBatch<'_> {
    fn is_full(&self, waiting: usize, (files, bytes): (usize, u64)) -> bool {
        let n = self.pending.len() + waiting;
        n > 0 && (n >= files || self.bytes >= bytes)
    }

    /// The one line about a server without `sync`.
    fn tell(&self, spec: &TransferSpec, r: &mut OpReport) {
        if !self.no_sync {
            return;
        }
        r.warnings.push(if self.kept > 0 {
            crate::tr!(
                "서버에 sync 명령이 없어 원본 {}개를 지우지 않음 (복사는 됨)",
                "The server has no sync command: {} sources were kept (they are copied)",
                self.kept
            )
        } else if spec.kind == JobKind::Move {
            crate::i18n::t(
                "서버에 sync 명령이 없어 옮긴 것이 아직 디스크에 없을 수 있음 (원본은 휴지통에 있음)",
                "The server has no sync command: what was moved may not be on its disk yet (the sources are in the trash)",
            )
            .to_string()
        } else {
            crate::i18n::t(
                "서버에 sync 명령이 없어 덮어쓴 것이 아직 디스크에 없을 수 있음",
                "The server has no sync command: what replaced files may not be on its disk yet",
            )
            .to_string()
        });
    }
}

/// How a sync of the server ended.
#[derive(Debug, Clone)]
enum Synced {
    Yes,
    NoCommand,
    Not(Unsure),
    Lost,
}

/// Sync the file system `dir` is on, on its server ([`sync_cmd`]).
fn server_sync(
    s: &RemoteSession,
    dir: &Path,
    limit: std::time::Duration,
    // `None`: the job's own flag
    cancel: Option<&AtomicBool>,
    ctl: &mut dyn TransferCtl,
) -> Synced {
    if !s.is_alive() {
        return Synced::Lost;
    }
    ctl.on_flushing(true);
    let cmd = sync_cmd(&s.os, &b(dir));
    let flag = cancel.unwrap_or_else(|| ctl.cancel_flag());
    let out = s.exec_with_stdin(&cmd, b"", limit, flag);
    ctl.on_flushing(false);
    let failed = |e: String| {
        Synced::Not(Unsure::Failed(crate::tr!(
            "디스크에 쓰지 못함: {e}",
            "Could not write to the disk: {e}"
        )))
    };
    let done = match out {
        Ok(o) => match o.code {
            Some(0) => return Synced::Yes,
            Some(SYNC_MISSING) => return Synced::NoCommand,
            Some(255) => {
                s.set_alive(false);
                return Synced::Lost;
            }
            None => failed(first_line(&o.stderr, "sync")),
            Some(_) => failed(code_err(&o)),
        },
        Err(SessionError::Disconnected) => return Synced::Lost,
        Err(e) => failed(e.message()),
    };
    if cancel
        .unwrap_or_else(|| ctl.cancel_flag())
        .load(Ordering::Relaxed)
    {
        Synced::Not(Unsure::GivenUp)
    } else {
        done
    }
}

/// The sync of a batch. As in local copies, what has arrived is synced after
/// Esc too: then with a short limit, and deaf to a second Esc.
fn batch_sync(s: &RemoteSession, dir: &Path, ctl: &mut dyn TransferCtl) -> Synced {
    if !ctl.is_cancelled() {
        let done = server_sync(s, dir, SYNC_TIMEOUT, None, ctl);
        if !(ctl.is_cancelled() && matches!(done, Synced::Not(_))) {
            return done;
        }
    }
    let never = AtomicBool::new(false);
    server_sync(s, dir, SYNC_AFTER_ESC, Some(&never), ctl)
}

/// The batch of a job to a server: sync, put what replaces something in
/// place, sync again and delete the sources of a move.
#[allow(clippy::too_many_arguments)]
fn settle_server<'a>(
    spec: &TransferSpec,
    route: &Route,
    server: &mut ServerBatch<'a>,
    waiting: &mut Vec<Waiting>,
    incoming: &mut Received,
    ctl: &mut dyn TransferCtl,
    r: &mut OpReport,
) -> Result<(), Unsure> {
    let Some(dst) = spec.dst.session() else {
        return Ok(());
    };
    if server.pending.is_empty() && waiting.is_empty() && server.aside.is_empty() {
        return Ok(());
    }
    server.bytes = 0;
    let mut failed = None;
    let pending = std::mem::take(&mut server.pending);
    if !pending.is_empty() {
        let synced = if server.no_sync {
            Synced::NoCommand
        } else {
            batch_sync(dst, &spec.dest_dir, ctl)
        };
        let mut go = match synced {
            Synced::Yes => true,
            Synced::NoCommand => {
                server.no_sync = true;
                true
            }
            Synced::Not(why) => {
                failed = Some(why);
                false
            }
            Synced::Lost => false,
        };
        for staged in pending {
            let name = staged.name.clone();
            let src = spec.src_dir.join(&name);
            if !go || !dst.is_alive() {
                // the old one stays, the received one goes
                r.warnings.extend(discard(staged.stage));
                let why = crate::tr!(
                    "덮어쓰지 않아 원래 파일이 그대로임: {}",
                    "Not replaced, the old one stays: {}",
                    lossy(&name)
                );
                tally(src, Step::Skipped(Some(why)), ctl, r);
                continue;
            }
            let overwritten = r.overwritten;
            let step = finish_item(spec, route, staged, ctl, r, incoming, &mut server.aside);
            if r.overwritten > overwritten {
                mark_replaced(waiting, &name);
            }
            match step {
                Step::Later(w) => waiting.push(w),
                step => {
                    go &= !matches!(step, Step::Stop(_));
                    tally(src, step, ctl, r);
                }
            }
        }
    }
    // the renames, and what was received without replacing anything
    if !waiting.is_empty() || !server.aside.is_empty() {
        let synced = if let Some(why) = &failed {
            Synced::Not(why.clone())
        } else if server.no_sync {
            Synced::NoCommand
        } else {
            batch_sync(dst, &spec.dest_dir, ctl)
        };
        match &synced {
            Synced::NoCommand => server.no_sync = true,
            Synced::Not(why) => {
                r.not_on_disk = true;
                failed = Some(why.clone());
            }
            _ => {}
        }
        let aside = std::mem::take(&mut server.aside);
        remove_old(dst, &spec.dest_dir, aside, &synced, ctl, r);
        delete_sent(spec, server, std::mem::take(waiting), synced, ctl, r);
    }
    if ctl.is_cancelled() && r.outcome == OpOutcome::Done {
        r.outcome = OpOutcome::Cancelled;
    }
    if !dst.is_alive() && spec.kind == JobKind::Move {
        ended_lost(r);
    } else if !dst.is_alive() && !matches!(r.outcome, OpOutcome::Failed(_)) {
        r.outcome = OpOutcome::Failed(crate::tr!(
            "서버가 응답하지 않아 덮어쓰지 못함",
            "The server stopped answering: files were not replaced"
        ));
    }
    match failed {
        Some(why) => {
            if let Unsure::Failed(e) = &why {
                r.warnings.push(e.clone());
            }
            Err(why)
        }
        None => Ok(()),
    }
}

/// How long removing what was replaced may take.
const REMOVE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Remove the stages in `dir` that hold what was replaced, once the renames
/// are on the disk (or the server has no `sync`, as before). Otherwise they
/// stay, told in one line.
fn remove_old(
    dst: &RemoteSession,
    dir: &Path,
    stages: Vec<Vec<u8>>,
    synced: &Synced,
    ctl: &mut dyn TransferCtl,
    r: &mut OpReport,
) {
    let refs: Vec<&[u8]> = stages.iter().map(Vec::as_slice).collect();
    let safe = matches!(synced, Synced::Yes | Synced::NoCommand);
    let mut left = 0;
    for run in crate::remote::batches(&refs, unstage_all_cmd) {
        // after Esc nothing more is removed
        let gone = safe && !ctl.is_cancelled() && {
            let cmd = unstage_all_cmd(&run);
            let out = dst.exec_with_stdin(&cmd, b"", REMOVE_TIMEOUT, ctl.cancel_flag());
            let code = out.ok().and_then(|o| o.code);
            if code == Some(255) {
                dst.set_alive(false);
            }
            code == Some(0)
        };
        if !gone {
            left += run.len();
        }
    }
    if left > 0 {
        r.warnings.push(crate::tr!(
            "덮어쓰기 전의 파일 {}개가 {}의 임시 폴더(.hdir-xfer.*)에 남음",
            "{} replaced files stayed in temp folders (.hdir-xfer.*) in {}",
            left,
            dir.display()
        ));
    }
}

/// [`unstage_cmd`] for several stages.
fn unstage_all_cmd(stages: &[&[u8]]) -> Vec<u8> {
    let mut cmd = b"rm -rf --".to_vec();
    for s in stages {
        cmd.push(b' ');
        cmd.extend(sh_quote(s));
    }
    cmd
}

/// Delete the sources whose copies a server has on its disk. A source deleted
/// for good stays when that cannot be known; one that goes to the trash is
/// moved all the same when the server has no `sync`.
fn delete_sent(
    spec: &TransferSpec,
    server: &mut ServerBatch,
    waiting: Vec<Waiting>,
    synced: Synced,
    ctl: &mut dyn TransferCtl,
    r: &mut OpReport,
) {
    let Some(dst) = spec.dst.session() else {
        return;
    };
    let of = spec.names.len();
    let mut src_lost = matches!(&spec.src, Side::Remote(s) if !s.is_alive());
    let mut shown = false;
    for w in waiting {
        let name = lossy(&w.name);
        let src = spec.src_dir.join(&w.name);
        let lost = src_lost || !dst.is_alive();
        let step = if ctl.is_cancelled() {
            Step::Partial(crate::tr!(
                "취소되어 원본을 지우지 않음 (복사는 됨): {name}",
                "Cancelled. Copied, source kept: {name}"
            ))
        } else if lost {
            Step::Partial(crate::tr!(
                "연결이 응답하지 않아 원본을 지우지 않음 (복사는 됨): {name}",
                "The server stopped answering. Copied, source kept: {name}"
            ))
        } else if matches!(synced, Synced::Not(_) | Synced::Lost) {
            Step::Partial(crate::tr!(
                "받은 항목은 대상에 있지만 디스크에 다 써졌는지 몰라 원본을 지우지 않음: {name}",
                "Source kept: the item is at the destination but may not be on the disk yet: {name}"
            ))
        } else if matches!(synced, Synced::NoCommand) && matches!(spec.src, Side::Remote(_)) {
            // told in one line at the end
            server.kept += 1;
            r.partial += 1;
            r.tops.partly.push(src.clone());
            ctl.on_line(Mark::Failed, &src);
            continue;
        } else if w.replaced {
            Step::Partial(crate::tr!(
                "이번 전송의 다른 항목이 덮어써 원본을 지우지 않음: {name}",
                "Source kept: another item of this transfer replaced what was received: {name}"
            ))
        } else {
            let cmd = recheck_cmd(&dst.os, &b(&spec.dest_dir), &os_bytes(&w.name));
            let out = dst.exec_cancellable(&cmd, ctl.cancel_flag()).ok();
            // what the server said, a folder it may not read above all
            let why = out
                .as_ref()
                .map(|o| first_line(&o.stderr, ""))
                .filter(|w| !w.is_empty())
                .map_or_else(String::new, |w| format!(" ({w})"));
            let now = out
                .filter(|o| o.code == Some(0))
                .and_then(|o| parse_recheck(&o.stdout));
            match now {
                _ if ctl.is_cancelled() => Step::Partial(crate::tr!(
                    "취소되어 원본을 지우지 않음 (복사는 됨): {name}",
                    "Cancelled. Copied, source kept: {name}"
                )),
                None => Step::Partial(crate::tr!(
                    "{name}: 받은 항목을 확인하지 못해 원본을 지우지 않음{why}",
                    "{name}: source kept, what was received could not be checked{why}"
                )),
                Some((id, ctime, count))
                    if Some(count) != w.count
                        || w.id.as_ref().is_none_or(|(i, c)| *i != id || *c != ctime) =>
                {
                    Step::Partial(crate::tr!(
                        "받은 항목이 바뀌었거나 확인할 수 없어 원본을 지우지 않음: {name}",
                        "Source kept, what was received has changed or cannot be told: {name}"
                    ))
                }
                _ => {
                    let at = r.copied + r.partial + r.skipped + 1;
                    ctl.on_deleting(Some((at, of)));
                    shown = true;
                    match &spec.src {
                        Side::Local => delete_local_source(spec, &w.name, w.before, ctl),
                        Side::Remote(s) => {
                            let cancel = ctl.cancel_flag();
                            delete_remote_source(s, spec, &w.name, w.before, cancel, &mut src_lost)
                        }
                    }
                }
            }
        };
        tally(src, step, ctl, r);
    }
    if shown {
        ctl.on_deleting(None);
    }
    if src_lost {
        ended_lost(r);
    }
}

/// A server that stopped answering is how the job ended.
fn ended_lost(r: &mut OpReport) {
    if !matches!(r.outcome, OpOutcome::Failed(_)) {
        r.outcome = OpOutcome::Failed(crate::tr!(
            "서버가 응답하지 않아 원본을 지우지 못함",
            "The server stopped answering: sources were not deleted"
        ));
    }
}

/// Count one item and give its line.
fn tally(src: PathBuf, step: Step, ctl: &mut dyn TransferCtl, r: &mut OpReport) {
    match step {
        Step::Done => {
            ctl.on_line(Mark::Done, &src);
            r.copied += 1;
            r.done_sources.push(src);
        }
        Step::Skipped(w) => {
            ctl.on_line(Mark::Skipped, &src);
            r.skipped += 1;
            r.warnings.extend(w);
        }
        Step::Partial(w) => {
            ctl.on_line(Mark::Failed, &src);
            r.partial += 1;
            r.tops.partly.push(src);
            r.warnings.push(w);
        }
        Step::Stop(o) => {
            if matches!(o, OpOutcome::Failed(_)) {
                ctl.on_line(Mark::Failed, &src);
            }
            r.outcome = o;
        }
        Step::Later(_) | Step::Staged(_) => {}
    }
}

fn unsure(e: Option<std::io::Error>) -> Unsure {
    e.map_or(Unsure::GivenUp, |e| Unsure::Failed(e.to_string()))
}

/// The staged file that is about to replace `dest` gets to the drive before the
/// rename does: a power cut must leave the old file or the new one.
pub(crate) fn flush_staged(disk: &dyn Disk, staged: &Path, dest: &Path) -> std::io::Result<()> {
    if !std::fs::symlink_metadata(staged)?.is_file() {
        return Ok(()); // a link: nothing but its entry
    }
    let f = durable::open_written(staged)?
        .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::PermissionDenied))?;
    disk.written(&f, dest)?;
    disk.before_replace(&f, dest)
}

/// After rsync, which renames into place itself: flush what it received.
fn settle_rsync(
    dir: &Path,
    since: Option<(i64, i64)>,
    r: &mut OpReport,
    ctl: &mut dyn TransferCtl,
) {
    let mut incoming = Received::new();
    incoming.since = since;
    for name in r.done_sources.iter().filter_map(|s| s.file_name()) {
        incoming.take_in(&dir.join(name), ctl);
    }
    incoming.finish(ctl, r);
}

/// How [`note_landed`] looks: whether the job's cancel stops it, and for how
/// long at most. A job already cancelled has put what it put, so it is still
/// looked at, but only briefly (hdir waits 5 seconds for a job as it quits).
pub fn look_terms(cancelled: bool) -> (bool, std::time::Duration) {
    match cancelled {
        true => (false, std::time::Duration::from_secs(3)),
        false => (true, crate::remote_look::ONE_LIMIT),
    }
}

/// What a move within one server is about to take. A rename keeps the device
/// and inode, and the size and time of a file: what differs in one of them
/// later is not what was moved.
#[derive(Debug, Default)]
pub struct Leaving {
    /// The folder it is taken from, a link to it followed.
    pub folder: Option<(u64, u64)>,
    pub items: std::collections::HashMap<PathBuf, crate::journal_undo::Found>,
}

impl Leaving {
    /// Is `found` the item that left as `source`? (A freed inode may be given
    /// to another file at once. The time of a folder is not looked at.)
    fn is(&self, source: &Path, found: &crate::journal_undo::Found) -> bool {
        self.items.get(source).is_some_and(|was| {
            let same_file = (was.len, was.mtime) == (found.len, found.mtime);
            was.id == found.id && was.dir == found.dir && (found.dir || same_file)
        })
    }
}

/// The server of a move within it that can be looked at.
fn moved_within(spec: &TransferSpec) -> Option<&Arc<RemoteSession>> {
    match (&spec.src, &spec.dst) {
        (Side::Remote(from), Side::Remote(to))
            if spec.kind == JobKind::Move
                && crate::remote_look::can_look(from)
                && one_server(from, to, &spec.dest_dir) =>
        {
            Some(from)
        }
        _ => None,
    }
}

/// Look at what the job is to move, when that is a move within one server
/// (of many items, those a record has names for). Blocking.
pub fn note_leaving(spec: &TransferSpec, cancel: &AtomicBool) -> Leaving {
    let Some(server) = moved_within(spec) else {
        return Leaving::default();
    };
    let folder = crate::remote_look::followed(&spec.src_dir);
    let names = spec.names.iter().take(crate::journal::MAX_ITEMS);
    let items: Vec<PathBuf> = names.map(|n| spec.src_dir.join(n)).collect();
    let mut asked = vec![(folder.as_path(), false)];
    asked.extend(items.iter().map(|p| (p.as_path(), false)));
    let limit = crate::remote_look::ONE_LIMIT;
    let Ok(got) = crate::remote_look::look(server, &asked, cancel, limit) else {
        return Leaving::default();
    };
    let mut got = got.into_iter().map(|at| match at {
        crate::remote_look::At::There { found, .. } => Some(found),
        _ => None,
    });
    Leaving {
        folder: got.next().flatten().and_then(|found| found.id),
        items: (items.into_iter().zip(got))
            .filter_map(|(path, found)| Some((path, found?)))
            .collect(),
    }
}

/// Look at what the job put on a server, for its record (HDIR-585): the
/// files and folders uploaded to it, and what a move within it put in
/// another folder. Only what is surely this job's gets an identity:
/// - an uploaded file while it has the size and the time (whole seconds) of
///   the file here: else somebody wrote to one of them since;
/// - a moved item that is still the one that `left`: another program may have
///   put its own file there;
/// - no companion that went along unsent, and no item that two sources
///   became (a disk that folds case).
///
/// A failed look leaves the record as it was. `cancel` is the job's: it stops
/// the look, and a job already cancelled (or quit) waits for it only briefly.
/// Blocking.
pub fn note_landed(
    spec: &TransferSpec,
    report: &mut OpReport,
    left: &Leaving,
    cancel: &AtomicBool,
) {
    let (dst, within) = match (&spec.src, &spec.dst) {
        (Side::Local, Side::Remote(dst)) if spec.kind == JobKind::Copy => (dst, false),
        (Side::Remote(_), Side::Remote(dst)) if left.folder.is_some() => (dst, true),
        _ => return,
    };
    if !crate::remote_look::can_look(dst) {
        return;
    }
    let unsent = without_companions(spec).map_or_else(Vec::new, |(_, along)| along);
    let apart: std::collections::HashSet<&PathBuf> = (report.tops.partly.iter())
        .chain(&report.tops.merged)
        .chain(unsent.iter().map(|(companion, _)| companion))
        .collect();
    let done: std::collections::HashSet<&PathBuf> = report.done_sources.iter().collect();
    let sources: Vec<PathBuf> = spec.names.iter().map(|n| spec.src_dir.join(n)).collect();
    // (those the record names)
    let (named, _) = crate::journal::named(sources.len(), |i| done.contains(&sources[i]));
    let (sources, paths): (Vec<&PathBuf>, Vec<PathBuf>) = named
        .into_iter()
        .filter(|&i| done.contains(&sources[i]) && !apart.contains(&sources[i]))
        .map(|i| (&sources[i], spec.dest_dir.join(&spec.names[i])))
        .unzip();
    let asked: Vec<(&Path, bool)> = paths.iter().map(|p| (p.as_path(), false)).collect();
    let (stops, limit) = look_terms(cancel.load(Ordering::Relaxed));
    let never = AtomicBool::new(false);
    let cancel = if stops { cancel } else { &never };
    let Ok(got) = crate::remote_look::look(dst, &asked, cancel, limit) else {
        return;
    };
    let mut times = std::collections::HashMap::new();
    for at in &got {
        if let crate::remote_look::At::There { found, .. } = at {
            *times.entry(found.id).or_insert(0) += 1;
        }
    }
    for (source, at) in sources.into_iter().zip(got) {
        let crate::remote_look::At::There { found, .. } = at else {
            continue;
        };
        let ours = match within {
            true => left.is(source, &found),
            false => !found.file || as_sent(source, &found),
        };
        if ours && times[&found.id] == 1 {
            report.tops.landed.push((source.clone(), found));
        }
    }
    report.tops.left = left.folder.filter(|_| within);
}

/// Has `copy` the size and the time of the file `source` of this computer?
fn as_sent(source: &Path, copy: &crate::journal_undo::Found) -> bool {
    let secs = |nanos: i64| nanos.div_euclid(1_000_000_000);
    std::fs::symlink_metadata(source).is_ok_and(|m| {
        let time = m.modified().ok().and_then(crate::journal::nanos);
        m.is_file() && m.len() == copy.len && time.map(secs) == copy.mtime.map(secs)
    })
}

/// Run the whole job (blocking; called on the job worker thread).
pub fn run(spec: &TransferSpec, ctl: &mut dyn TransferCtl) -> OpReport {
    let Some((spec, along)) = without_companions(spec) else {
        return run_all(spec, ctl);
    };
    let mut r = run_all(&spec, ctl);
    // these are through when the file they belong to is
    let done: std::collections::HashSet<&PathBuf> = r.done_sources.iter().collect();
    let along: Vec<PathBuf> = (along.into_iter())
        .filter_map(|(companion, of)| done.contains(&of).then_some(companion))
        .collect();
    r.done_sources.extend(along);
    r
}

/// `spec` without the companions chosen together with the entry they belong
/// to, and those: each with that entry. `None` when there are none.
fn without_companions(spec: &TransferSpec) -> Option<(TransferSpec, Vec<(PathBuf, PathBuf)>)> {
    if !matches!(spec.src, Side::Local) {
        return None;
    }
    let chosen: std::collections::HashSet<PathBuf> =
        spec.names.iter().map(|n| spec.src_dir.join(n)).collect();
    let mut along = Vec::new();
    let mut names = Vec::with_capacity(spec.names.len());
    for name in &spec.names {
        let path = spec.src_dir.join(name);
        match crate::apple_double::companion_of(&path).filter(|of| chosen.contains(of)) {
            Some(of) => along.push((path, of)),
            None => names.push(name.clone()),
        }
    }
    (!along.is_empty()).then(|| {
        let spec = TransferSpec {
            kind: spec.kind,
            src: spec.src.clone(),
            src_dir: spec.src_dir.clone(),
            names,
            dst: spec.dst.clone(),
            dest_dir: spec.dest_dir.clone(),
            trash: Arc::clone(&spec.trash),
            rsync: spec.rsync.clone(),
        };
        (spec, along)
    })
}

/// [`run`] for every name in `spec`.
fn run_all(spec: &TransferSpec, ctl: &mut dyn TransferCtl) -> OpReport {
    LAST_RUN_USED_RSYNC.with(|f| f.set(false));
    // a server without `sh` takes none of what follows
    if [&spec.src, &spec.dst]
        .iter()
        .any(|side| side.session().is_some_and(|s| s.is_sftp()))
    {
        return crate::sftp_copy::run(spec, ctl);
    }
    if let Some(why) = alias_refusal(spec, &|| ctl.is_cancelled()) {
        return OpReport::failed(why);
    }
    let same_target = match (spec.src.session(), spec.dst.session()) {
        (Some(a), Some(b)) => same_address(a, b),
        _ => false,
    };
    if same_target && spec.dest_dir == spec.src_dir {
        return OpReport::failed(crate::tr!(
            "같은 폴더로는 보낼 수 없음",
            "Cannot send into the same folder"
        ));
    }
    if same_target
        && spec
            .names
            .iter()
            .any(|n| spec.dest_dir.starts_with(spec.src_dir.join(n)))
    {
        return OpReport::failed(crate::tr!(
            "폴더를 그 안으로 보낼 수 없음",
            "Cannot send a folder into itself"
        ));
    }
    // (may ask both servers which machine they are)
    let route = match route(spec) {
        Ok(r) => r,
        Err(e) => return OpReport::failed(e),
    };
    let checked = match Checked::new(spec) {
        Ok(c) => c,
        Err(e) => return OpReport::failed(e),
    };
    if let Some(mut report) = try_rsync(spec, &route, &checked, ctl) {
        if matches!(spec.dst, Side::Local) {
            let dir = checked.real.as_deref().unwrap_or(&spec.dest_dir);
            settle_rsync(dir, checked.since.get(), &mut report, ctl);
            // (rsync tells nothing of one item until all have landed)
            let names = report.done_sources.iter().filter_map(|s| s.file_name());
            let landed: Vec<PathBuf> = names.map(|n| spec.dest_dir.join(n)).collect();
            landed.iter().for_each(|p| report.marks.note(p));
        }
        return report;
    }
    let Checked {
        real,
        src_id,
        chain,
        ..
    } = checked;
    let scanned = match scan(spec, &route, ctl.cancel_flag()) {
        Ok(Some(v)) => v,
        Ok(None) => return report(OpOutcome::Cancelled),
        Err(e) => return OpReport::failed(e),
    };
    ctl.started(Totals {
        files: spec.names.len() as u64,
        bytes: scanned.iter().sum(),
    });
    let mut r = report(OpOutcome::Done);
    let is_move = spec.kind == JobKind::Move;
    let mut incoming = Received::new();
    let mut waiting: Vec<Waiting> = Vec::new();
    let to_server = spec.dst.session().is_some();
    let mut server = ServerBatch::default();
    for (name, &sc) in spec.names.iter().zip(&scanned) {
        if ctl.is_cancelled() {
            r.outcome = OpOutcome::Cancelled;
            break;
        }
        // a name that opens a waiting folder too (case ignored): that one
        // is done with first
        let there = real.as_ref().and_then(|d| landed(&d.join(name)));
        if there.is_some_and(|t| {
            t.folder
                && waiting
                    .iter()
                    .any(|w: &Waiting| w.placed.as_ref() == Some(&t))
        }) && let Err(why @ (Unsure::Failed(_) | Unsure::GivenUp)) = settle_sources(
            spec,
            real.as_deref(),
            &mut waiting,
            &mut incoming,
            ctl,
            &mut r,
        ) {
            ended_unsure(&mut r, why);
            break;
        }
        // one as big as a batch: what is held goes first
        let held = !(server.pending.is_empty() && waiting.is_empty());
        if to_server && held && sc >= incoming.disk.batch().1 {
            if let Err(why @ (Unsure::Failed(_) | Unsure::GivenUp)) = settle_server(
                spec,
                &route,
                &mut server,
                &mut waiting,
                &mut incoming,
                ctl,
                &mut r,
            ) {
                ended_unsure(&mut r, why);
                break;
            }
            if matches!(r.outcome, OpOutcome::Failed(_)) || ctl.is_cancelled() {
                break;
            }
        }
        let src = spec.src_dir.join(name);
        ctl.on_progress(0, &src);
        let overwritten = r.overwritten;
        let step = item(
            spec,
            &route,
            real.as_deref(),
            &chain,
            &src_id,
            name,
            ctl,
            &mut r,
            &mut incoming,
        );
        if r.overwritten > overwritten {
            mark_replaced(&mut waiting, name);
        }
        match step {
            Step::Later(w) => {
                server.bytes += sc;
                waiting.push(w);
            }
            Step::Staged(staged) => {
                server.bytes += sc;
                server.pending.push(*staged);
            }
            step @ Step::Stop(_) => {
                tally(src, step, ctl, &mut r);
                break;
            }
            step => tally(src.clone(), step, ctl, &mut r),
        }
        ctl.on_progress(sc, &src);
        ctl.on_item_done(&src);
        let full = if to_server {
            server.is_full(waiting.len(), incoming.disk.batch())
        } else {
            incoming.batch_is_full(waiting.len())
        };
        if full {
            let settled = if to_server {
                settle_server(
                    spec,
                    &route,
                    &mut server,
                    &mut waiting,
                    &mut incoming,
                    ctl,
                    &mut r,
                )
            } else {
                settle_sources(
                    spec,
                    real.as_deref(),
                    &mut waiting,
                    &mut incoming,
                    ctl,
                    &mut r,
                )
            };
            if let Err(why @ (Unsure::Failed(_) | Unsure::GivenUp)) = settled {
                ended_unsure(&mut r, why);
                break;
            }
            if matches!(r.outcome, OpOutcome::Failed(_)) {
                break;
            }
        }
    }
    // also after a stop: what is in place stays, and what arrived is moved
    if to_server {
        if let Err(why) = settle_server(
            spec,
            &route,
            &mut server,
            &mut waiting,
            &mut incoming,
            ctl,
            &mut r,
        ) {
            ended_unsure(&mut r, why);
        }
        server.tell(spec, &mut r);
    } else if waiting.is_empty() {
        incoming.finish(ctl, &mut r);
    } else if let Err(why) = settle_sources(
        spec,
        real.as_deref(),
        &mut waiting,
        &mut incoming,
        ctl,
        &mut r,
    ) {
        ended_unsure(&mut r, why);
    }
    // Esc that left a source behind, whenever it came
    if is_move && ctl.is_cancelled() && r.partial > 0 && r.outcome == OpOutcome::Done {
        r.outcome = OpOutcome::Cancelled;
    }
    r
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::job::{ConflictAnswer, ConflictPolicy};
    use crate::session::cancelled_msg;
    use crate::testutil::{FakeCmd, code, fail, fake_mktemp, ok, pipe_ends, remote_cmd, session};
    use crate::trash::FakeTrash;
    use std::collections::VecDeque;
    use std::fs;
    use std::sync::Mutex;

    // ---- command construction ----

    #[test]
    fn kind_and_dir_checks_quote_the_path() {
        assert_eq!(
            kind_cmd(b"/a b/it's"),
            b"if [ -L '/a b/it'\\''s' ]; then exit 45; elif [ -d '/a b/it'\\''s' ]; then exit 44; \
              elif [ -e '/a b/it'\\''s' ]; then exit 45; fi; exit 43"
                .to_vec()
        );
        assert_eq!(
            is_dir_cmd(b"/srv/x"),
            b"if [ -d '/srv/x' ]; then exit 0; fi; exit 43".to_vec()
        );
    }

    #[test]
    fn staging_commands_stay_inside_the_destination() {
        let st = String::from_utf8(stage_cmd(&RemoteOs::Linux, b"/dst/it's")).unwrap();
        assert!(
            st.starts_with(
                "cd -- '/dst/it'\\''s' || exit 1; d0=$(pwd -P && echo x) || exit 1; d0=${d0%?x}; me=$(id -u)"
            ),
            "{st}"
        );
        assert!(st.contains("c=\"$d0\"; while :; do chk \"$c\";"), "{st}");
        assert!(
            st.ends_with(
                "case $d0 in /) t=/.hdir-xfer.XXXXXX;; *) t=$d0/.hdir-xfer.XXXXXX;; esac; \
                 d=$(mktemp -d \"$t\") || exit 1; printf '%s\\0%s\\0' \"$d0\" \"$d\""
            ),
            "{st}"
        );
        let pl = String::from_utf8(place_cmd(&RemoteOs::Bsd, b"/d/S/x", b"/d/x", b"/d/S", true))
            .unwrap();
        for part in [
            "set -- $(ls -di -- '/d/S/x') || exit 1; i=$1; s=; ",
            "if [ -d '/d/x' ] && [ ! -L '/d/x' ]; then exit 47; fi; mv -n -- '/d/x' '/d/S/o' || exit 1;",
            "mv -n -- '/d/S/x' '/d/x' || {",
            "set -- $(ls -di -- '/d/x' 2>/dev/null) x;",
            "mv -n -- '/d/x/x' '/d/S/x'",
            "if [ -n \"$s\" ]; then exit 50; fi; exit 48; fi;",
            "if [ -n \"$s\" ]; then rm -f -- '/d/S/o'; fi; rmdir -- '/d/S' || exit 46",
        ] {
            assert!(pl.contains(part), "missing {part}\nin {pl}");
        }
        assert!(!pl.contains("mv -f"), "never an overwriting mv: {pl}");
        let pl = String::from_utf8(place_cmd(
            &RemoteOs::Bsd,
            b"/d/S/x",
            b"/d/x",
            b"/d/S",
            false,
        ))
        .unwrap();
        for part in [
            "if [ -e '/d/x' ] || [ -L '/d/x' ]; then exit 48; fi; ",
            "if ln -sn -- \"$l\" '/d/x' 2>/dev/null; then \
             r=$(readlink -- '/d/x' 2>/dev/null && echo x); \
             if [ -L '/d/x' ] && [ \"${r%?x}\" = \"$l\" ]; then rm -f -- '/d/S/x'; else \
             b=${l##*/}; if [ -n \"$b\" ]; then",
            "if [ -L '/d/x'/\"$b\" ] && [ \"${q%?x}\" = \"$l\" ]; then rm -f -- '/d/x'/\"$b\"; fi; fi; \
             exit 48; fi;",
            "if ln -- '/d/S/x' '/d/x' 2>/dev/null; then \
             if [ '/d/x' -ef '/d/S/x' ]; then rm -f -- '/d/S/x'; else rm -f -- '/d/x/x'; exit 48; fi;",
            "elif [ -d '/d/S/x' ]; then set -- $(ls -di -- '/d/S/x') || exit 1; i=$1; \
             mv -- '/d/S/x' '/d/x' || exit 1;",
            "else exit 49; fi; rmdir",
            "if [ \"$1\" != \"$i\" ]; then mv -- '/d/x/x' '/d/S/x'; exit 48; fi;",
        ] {
            assert!(pl.contains(part), "missing {part}\nin {pl}");
        }
        assert!(pl.ends_with("rmdir -- '/d/S' || exit 46"), "{pl}");
        // GNU: -T never takes the target as a directory to go into
        let pl = String::from_utf8(place_cmd(
            &RemoteOs::Linux,
            b"/d/S/x",
            b"/d/x",
            b"/d/S",
            true,
        ));
        assert_eq!(
            pl.unwrap(),
            "if [ -d '/d/x' ] && [ ! -L '/d/x' ]; then exit 47; fi; \
             mv -fT -- '/d/S/x' '/d/x' || exit 1; rmdir -- '/d/S' || exit 46"
        );
        let pl = String::from_utf8(place_cmd(
            &RemoteOs::Linux,
            b"/d/S/x",
            b"/d/x",
            b"/d/S",
            false,
        ));
        let pl = pl.unwrap();
        for part in [
            "if ln -sT -- \"$l\" '/d/x' 2>/dev/null; then rm -f -- '/d/S/x';",
            "if ln -T -- '/d/S/x' '/d/x' 2>/dev/null; then rm -f -- '/d/S/x';",
            "elif [ -d '/d/S/x' ]; then mv -nT -- '/d/S/x' '/d/x' 2>/dev/null || { \
             if [ -e '/d/x' ] || [ -L '/d/x' ]; then exit 48; fi; exit 1; }; \
             if [ -e '/d/S/x' ] || [ -L '/d/S/x' ]; then exit 48; fi; else exit 49; fi; \
             rmdir -- '/d/S' || exit 46",
        ] {
            assert!(pl.contains(part), "missing {part}\nin {pl}");
        }
        let um = String::from_utf8(unmove_cmd(&RemoteOs::Linux, b"/d/S", b"b", b"/s/b")).unwrap();
        assert!(
            um.starts_with("if [ -e '/d/S/b' ] || [ -L '/d/S/b' ]; then if [ -e '/s/b' ]"),
            "{um}"
        );
        assert!(um.ends_with("; else rmdir -- '/d/S'; fi"), "{um}");
        // paths are substituted once: a name containing a slot stays as is
        let odd = String::from_utf8(place_cmd(
            &RemoteOs::Bsd,
            b"/s/a$Tb",
            b"/d/$F",
            b"/d/S",
            false,
        ))
        .unwrap();
        assert!(
            odd.contains("'/s/a$Tb'") && odd.contains("'/d/$F'"),
            "{odd}"
        );
        assert_eq!(
            unstage_cmd(b"/d/.hdir-xfer.1"),
            b"rm -rf -- '/d/.hdir-xfer.1'".to_vec()
        );
        assert_eq!(
            cp_cmd(&RemoteOs::Linux, b"/a", b"x", b"5:6", b"/dst//"),
            b"cd -- '/a' || exit 1; i=$(stat -c %d:%i -- .) || exit 1; \
              [ \"$i\" = '5:6' ] || exit 51; cp -Rp -- ./'x' '/dst/'"
                .to_vec()
        );
        let mv =
            String::from_utf8(host_mv_cmd(&RemoteOs::Linux, b"/a", b"x", b"5:6", b"/S/x")).unwrap();
        assert!(
            mv.ends_with("if [ -L ./'x' ] || [ -f ./'x' ] || [ -d ./'x' ]; then :; else exit 52; fi; mv -- ./'x' '/S/x'"),
            "{mv}"
        );
        assert_eq!(
            String::from_utf8(stamp_cmd(&RemoteOs::Linux, b"/s", b"a b")).unwrap(),
            "cd -- '/s' || exit 1; c=$(stat -c %.9Z -- ./'a b') || exit 1; \
             t=$(stat -c '%d:%i:%s:%.9Y:%n' -- ./'a b') || exit 1; \
             s=$(find ./'a b' -mindepth 1 -exec stat -c '%d:%i:%s:%.9Y:%.9Z:%n' {} +) || exit 1; \
             printf '%s ' \"$c\"; printf '%s\\n%s\\n' \"$t\" \"$s\" | LC_ALL=C sort | cksum"
        );
        let bsd = String::from_utf8(stamp_cmd(&RemoteOs::Bsd, b"/s", b"a")).unwrap();
        assert!(
            bsd.contains("-exec stat -f '%d:%i:%z:%Fm:%Fc:%N' {} +"),
            "{bsd}"
        );
        // the set-aside name never equals the staged item's name
        let o = String::from_utf8(place_cmd(&RemoteOs::Bsd, b"/d/S/o", b"/d/o", b"/d/S", true))
            .unwrap();
        assert!(o.contains("'/d/S/p'") && !o.contains("'/d/S/o' ||"), "{o}");
        assert_eq!(
            tar_out_cmd(&RemoteOs::Linux, b"/s it's", b"-x", b"5:6", TarMeta::NONE),
            b"cd -- '/s it'\\''s' || exit 1; i=$(stat -c %d:%i -- .) || exit 1; \
              [ \"$i\" = '5:6' ] || exit 51; tar -cf - ./'-x'"
                .to_vec()
        );
        assert_eq!(
            tar_in_cmd(b"/d/.hdir-xfer.1", TarMeta::NONE),
            b"cd -- '/d/.hdir-xfer.1' || exit 1; tar -xpof - || exit 1; \
              find . -type f \\( -perm -4000 -o -perm -2000 \\) -exec chmod ug-s {} + && \
              find . ! -type l -perm -040 ! -perm -004 -exec chmod g-r {} + && \
              find . ! -type l -perm -020 ! -perm -002 -exec chmod g-w {} + && \
              find . ! -type l -perm -010 ! -perm -001 -exec chmod g-x {} +"
                .to_vec()
        );
        // the paths are arguments, never part of the script
        let out = local_tar_out(
            Path::new("/s 'x'"),
            std::ffi::OsStr::new("-x"),
            "5:6",
            TarMeta::NONE,
        );
        let tail: Vec<&str> = out[3..].iter().map(|a| a.to_str().unwrap()).collect();
        assert_eq!(tail, ["sh", "/s 'x'", "5:6", "-x"]);
        assert!(!out[2].to_str().unwrap().contains("/s"), "{:?}", out[2]);
        assert_eq!(
            local_tar_in(Path::new("/st"), TarMeta::NONE),
            ["tar", "-xpof", "-", "-C", "/st"]
                .map(OsString::from)
                .to_vec()
        );
    }

    #[test]
    fn acl_commands_carry_acls_or_strip_group_and_other() {
        let out = tar_out_cmd(&RemoteOs::Linux, b"/s", b"a", b"5:6", TarMeta::ACLS);
        assert!(
            out.ends_with(b"tar --acls -cf - ./'a'"),
            "{}",
            lossy_b(&out)
        );
        let inn = tar_in_cmd(b"/d/S", TarMeta::ACLS);
        assert!(
            inn.starts_with(b"cd -- '/d/S' || exit 1; tar --acls -xpof - || exit 1; "),
            "{}",
            lossy_b(&inn)
        );
        assert_eq!(
            local_tar_in(Path::new("/st"), TarMeta::ACLS),
            ["tar", "--acls", "-xpof", "-", "-C", "/st"]
                .map(OsString::from)
                .to_vec()
        );
        let lo = local_tar_out(
            Path::new("/s"),
            std::ffi::OsStr::new("a"),
            "5:6",
            TarMeta::ACLS,
        );
        if cfg!(target_os = "linux") {
            assert!(
                lo[2].to_str().unwrap().contains("tar --acls -cf -"),
                "{lo:?}"
            );
        }
        let bsd = String::from_utf8(acl_scan_cmd(&RemoteOs::Bsd, b"/s", b"a")).unwrap();
        assert!(
            bsd.contains(
                "if [ \"$(uname)\" = Darwin ]; then n=$({ find ./'a' ! -type l \
                 -exec ls -lden -- {} + || echo hdir-scan-failed; } \
                 | grep -c -e '^ 0: ' -e '^hdir-scan-failed$')"
            ),
            "{bsd}"
        );
        assert!(
            bsd.contains("else n=$({ find ./'a' ! -type l -exec ls -dn -- {} +"),
            "{bsd}"
        );
        assert_eq!(
            acl_scan_cmd(&RemoteOs::Linux, b"/s it's", b"-a"),
            b"cd -- '/s it'\\''s' || exit 1; \
              n=$({ find ./'-a' ! -type l -exec ls -dn -- {} + || echo hdir-scan-failed; } \
              | grep -c -e '^[^ ]\\{10\\}+' -e '^hdir-scan-failed$'); \
              echo $((n))"
                .to_vec()
        );
        assert_eq!(
            restrict_cmd(b"/d/S", b"-a"),
            b"cd -- '/d/S' || exit 1; find ./'-a' ! -type l -exec chmod go-rwx {} +".to_vec()
        );
        assert_eq!(
            TAR_ACLS_PROBE,
            b"tar --acls -cf /dev/null -T /dev/null >/dev/null 2>&1"
        );
    }

    #[test]
    fn acl_plan_keeps_acls_only_when_both_tars_can() {
        assert_eq!(acl_plan(false, false, false), AclPlan::None);
        assert_eq!(acl_plan(false, true, true), AclPlan::None);
        assert_eq!(acl_plan(true, true, true), AclPlan::Keep);
        assert_eq!(acl_plan(true, true, false), AclPlan::Restrict);
        assert_eq!(acl_plan(true, false, true), AclPlan::Restrict);
    }

    fn lossy_b(v: &[u8]) -> String {
        String::from_utf8_lossy(v).into_owned()
    }

    #[test]
    fn a_stage_path_must_be_a_fresh_child_of_the_reported_directory() {
        let pair = |d: &[u8], s: &[u8]| Some((d.to_vec(), s.to_vec()));
        assert_eq!(
            parse_stage(b"/real/dst\0/real/dst/.hdir-xfer.Ab12Cd\0"),
            pair(b"/real/dst", b"/real/dst/.hdir-xfer.Ab12Cd")
        );
        assert_eq!(
            parse_stage(b"/\0/.hdir-xfer.x\0"),
            pair(b"/", b"/.hdir-xfer.x")
        );
        for bad in [
            &b"/dst\0/etc\0"[..],
            b"/dst\0/dst/.hdir-xfer.\0",
            b"/dst\0/dst/.hdir-xfer.a/b\0",
            b"/dst\0/dst/sub/.hdir-xfer.a\0",
            b"/dst\0/dst/.hdir-xfer.a",
            b"/dst\0/dst/.hdir-xfer.a\0junk\0",
            b"dst\0dst/.hdir-xfer.a\0",
            b"",
        ] {
            assert_eq!(parse_stage(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn scan_output_needs_one_record_per_name() {
        assert_eq!(parse_scan(b"1\x002\x00", 2), Some(vec![1024, 2048]));
        assert_eq!(parse_scan(b"x\x00", 1), Some(vec![0]));
        assert_eq!(parse_scan(b"1\x00", 2), None);
        assert_eq!(parse_scan(b"1", 1), None);
        assert_eq!(parse_scan(b"", 0), Some(vec![]));
    }

    #[test]
    fn a_received_group_gets_no_more_than_others() {
        assert_eq!(cap_group(0o640), 0o600);
        assert_eq!(cap_group(0o664), 0o644);
        assert_eq!(cap_group(0o770), 0o700);
        assert_eq!(cap_group(0o755), 0o755);
        assert_eq!(cap_group(0o604), 0o604, "never adds");
        assert_eq!(cap_group(0o1775), 0o1755, "sticky kept");
    }

    fn sh(cmd: &[u8]) -> std::process::Output {
        use std::os::unix::ffi::OsStrExt;
        std::process::Command::new("sh")
            .arg("-c")
            .arg(std::ffi::OsStr::from_bytes(cmd))
            .output()
            .unwrap()
    }

    #[test]
    fn real_scan_sizes_items_with_odd_names() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("a\nb"), vec![0u8; 5000]).unwrap();
        fs::create_dir(t.path().join("-d")).unwrap();
        fs::write(t.path().join("-d/f"), vec![1u8; 9000]).unwrap();
        let names: [&[u8]; 3] = [b"a\nb", b"-d", b"missing"];
        let out = sh(&scan_cmd(&b(t.path()), &names));
        assert!(out.status.success(), "{out:?}");
        let v = parse_scan(&out.stdout, 3).expect("parsed");
        assert!(v[0] >= 4096 && v[1] >= 8192, "{v:?}");
        assert_eq!(v[2], 0);
    }

    #[test]
    fn real_restrict_strips_group_and_other_but_not_through_links() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("-d x");
        fs::create_dir(&d).unwrap();
        fs::write(d.join("f"), "x").unwrap();
        fs::set_permissions(d.join("f"), fs::Permissions::from_mode(0o664)).unwrap();
        fs::write(t.path().join("outside"), "o").unwrap();
        fs::set_permissions(t.path().join("outside"), fs::Permissions::from_mode(0o644)).unwrap();
        std::os::unix::fs::symlink(t.path().join("outside"), d.join("l")).unwrap();
        let out = sh(&restrict_cmd(&b(t.path()), b"-d x"));
        assert!(out.status.success(), "{out:?}");
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&d.join("f")), 0o600);
        assert_eq!(mode(&d) & 0o077, 0);
        assert_eq!(mode(&t.path().join("outside")), 0o644);
    }

    /// A tree the scan cannot fully read counts as having ACLs (never "none"
    /// because `find` or `ls` failed).
    #[cfg(unix)]
    #[test]
    fn real_acl_scan_that_cannot_read_everything_counts_as_acls() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        fs::create_dir_all(t.path().join("d/locked/inner")).unwrap();
        fs::set_permissions(t.path().join("d/locked"), fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read_dir(t.path().join("d/locked")).is_ok() {
            // root reads everything: nothing to check
            fs::set_permissions(t.path().join("d/locked"), fs::Permissions::from_mode(0o700))
                .unwrap();
            return;
        }
        for os in [RemoteOs::Linux, RemoteOs::Bsd] {
            let out = sh(&acl_scan_cmd(&os, &b(t.path()), b"d"));
            let n: u64 = String::from_utf8_lossy(&out.stdout)
                .trim()
                .parse()
                .unwrap_or(0);
            assert!(n > 0, "{os:?}: {out:?}");
        }
        // a missing item also counts
        let out = sh(&acl_scan_cmd(&RemoteOs::Linux, &b(t.path()), b"gone"));
        let n: u64 = String::from_utf8_lossy(&out.stdout)
            .trim()
            .parse()
            .unwrap_or(1);
        assert!(n > 0 || out.status.code() != Some(0), "{out:?}");
        fs::set_permissions(t.path().join("d/locked"), fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn real_acl_scan_counts_nothing_in_a_plain_tree() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("-d")).unwrap();
        fs::write(t.path().join("-d/f\nx"), "x").unwrap();
        let out = sh(&acl_scan_cmd(
            &crate::testutil::local_os(),
            &b(t.path()),
            b"-d",
        ));
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "0", "{out:?}");
    }

    /// Linux with ACL support: the scan sees an ACL deep inside, and a
    /// `--acls` stream carries it while a plain one drops it.
    #[cfg(target_os = "linux")]
    #[test]
    fn real_acls_are_found_and_carried_by_tar() {
        let t = tempfile::tempdir().unwrap();
        let src = private_dir(t.path(), "src");
        fs::create_dir_all(src.join("d/e")).unwrap();
        fs::write(src.join("d/e/f"), "x").unwrap();
        if !crate::platform::try_test_acl(&src.join("d/e/f")) || !tar_acls_ok(None) {
            eprintln!("no ACL support here, skipped");
            return;
        }
        let out = sh(&acl_scan_cmd(&crate::testutil::local_os(), &b(&src), b"d"));
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "1", "{out:?}");
        let id = src_dir_id(&Side::Local, &src).unwrap();
        let no = AtomicBool::new(false);
        for acls in [true, false] {
            let stage = private_dir(t.path(), if acls { "with" } else { "without" });
            let (oa, ob) = crate::session::run_pipe_cancellable(
                &local_tar_out(
                    &src,
                    std::ffi::OsStr::new("d"),
                    &id,
                    TarMeta {
                        acls,
                        xattrs: false,
                        ..TarMeta::NONE
                    },
                ),
                &local_tar_in(
                    &stage,
                    TarMeta {
                        acls,
                        xattrs: false,
                        ..TarMeta::NONE
                    },
                ),
                std::time::Duration::from_secs(30),
                &no,
            );
            assert_eq!((oa.code, ob.code), (Some(0), Some(0)), "{oa:?} {ob:?}");
            assert_eq!(
                crate::platform::tree_has_posix_acl(&stage.join("d"), &no),
                acls,
                "acls={acls}"
            );
            if acls {
                // the same entries: the group stays shut out
                assert_eq!(
                    crate::platform::test_acl_of(&stage.join("d/e/f")),
                    Some(crate::platform::test_acl_value(65534))
                );
            }
        }
    }

    #[test]
    fn real_a_tar_stream_keeps_links_as_links_and_odd_names() {
        let t = tempfile::tempdir().unwrap();
        let src = private_dir(t.path(), "src");
        let stage = private_dir(t.path(), "stage");
        let d = src.join("-d it's");
        fs::create_dir_all(d.join("sub")).unwrap();
        fs::write(d.join("sub/f\nx"), "data").unwrap();
        std::os::unix::fs::symlink(t.path().join("secret"), d.join("ln")).unwrap();
        fs::write(t.path().join("secret"), "never sent").unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(d.join("sub/f\nx"), fs::Permissions::from_mode(0o640)).unwrap();
        let from: Vec<OsString> = vec!["sh".into(), "-c".into(), {
            use std::os::unix::ffi::OsStrExt;
            std::ffi::OsStr::from_bytes(&tar_out_cmd(
                &crate::testutil::local_os(),
                &b(&src),
                b"-d it's",
                src_dir_id(&Side::Local, &src).unwrap().as_bytes(),
                TarMeta::NONE,
            ))
            .to_os_string()
        }];
        let no = AtomicBool::new(false);
        let (oa, ob) = crate::session::run_pipe_cancellable(
            &from,
            &local_tar_in(&stage, TarMeta::NONE),
            std::time::Duration::from_secs(30),
            &no,
        );
        assert_eq!((oa.code, ob.code), (Some(0), Some(0)), "{oa:?} {ob:?}");
        let got = stage.join("-d it's");
        assert_eq!(fs::read(got.join("sub/f\nx")).unwrap(), b"data");
        assert_eq!(
            fs::metadata(got.join("sub/f\nx"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o640
        );
        assert_eq!(
            fs::read_link(got.join("ln")).unwrap(),
            t.path().join("secret")
        );
        // and the other way: local tar out, shell tar in
        let back = private_dir(t.path(), "back");
        let to: Vec<OsString> = vec!["sh".into(), "-c".into(), {
            use std::os::unix::ffi::OsStrExt;
            std::ffi::OsStr::from_bytes(&tar_in_cmd(&b(&back), TarMeta::NONE)).to_os_string()
        }];
        let (oa, ob) = crate::session::run_pipe_cancellable(
            &local_tar_out(
                &src,
                std::ffi::OsStr::new("-d it's"),
                &src_dir_id(&Side::Local, &src).unwrap(),
                TarMeta::NONE,
            ),
            &to,
            std::time::Duration::from_secs(30),
            &no,
        );
        assert_eq!((oa.code, ob.code), (Some(0), Some(0)), "{oa:?} {ob:?}");
        assert!(
            fs::symlink_metadata(back.join("-d it's/ln"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            fs::read_dir(&back).unwrap().count(),
            1,
            "no AppleDouble files"
        );
    }

    #[test]
    fn real_kind_check_does_not_follow_links() {
        let t = tempfile::tempdir().unwrap();
        let code_of = |p: &Path| sh(&kind_cmd(&b(p))).status.code();
        std::os::unix::fs::symlink("/nonexistent/x", t.path().join("dangling")).unwrap();
        std::os::unix::fs::symlink(t.path(), t.path().join("to-dir")).unwrap();
        fs::write(t.path().join("f"), "x").unwrap();
        assert_eq!(code_of(&t.path().join("dangling")), Some(IS_OTHER));
        assert_eq!(code_of(&t.path().join("to-dir")), Some(IS_OTHER));
        assert_eq!(code_of(&t.path().join("f")), Some(IS_OTHER));
        assert_eq!(code_of(t.path()), Some(IS_DIR));
        assert_eq!(code_of(&t.path().join("gone 'q'")), Some(NOT_THERE));
        assert_eq!(
            sh(&is_dir_cmd(&b(&t.path().join("to-dir")))).status.code(),
            Some(0)
        );
    }

    /// A private directory (0700 whatever the umask) inside `t`.
    fn private_dir(t: &Path, name: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let d = t.join(name);
        fs::create_dir(&d).unwrap();
        fs::set_permissions(&d, fs::Permissions::from_mode(0o700)).unwrap();
        d
    }

    fn stage_in(dest: &Path) -> (Vec<u8>, Vec<u8>, PathBuf) {
        let out = sh(&stage_cmd(&crate::testutil::local_os(), &b(dest)));
        assert!(out.status.success(), "{out:?}");
        let (dir, stage) = parse_stage(&out.stdout).expect("stage path");
        let p = PathBuf::from(String::from_utf8(stage.clone()).unwrap());
        (dir, stage, p)
    }

    #[test]
    fn real_placing_replaces_links_instead_of_writing_through_them() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let dest = private_dir(t.path(), "dest");
        fs::write(t.path().join("outside"), "keep").unwrap();
        let outside_dir = private_dir(t.path(), "outside-dir");
        std::os::unix::fs::symlink(t.path().join("outside"), dest.join("it's")).unwrap();
        std::os::unix::fs::symlink(&outside_dir, dest.join("to-dir")).unwrap();
        for name in ["it's", "to-dir"] {
            let (dir, stage, sp) = stage_in(&dest);
            assert_eq!(dir, b(&fs::canonicalize(&dest).unwrap()));
            assert_eq!(
                fs::metadata(&sp).unwrap().permissions().mode() & 0o777,
                0o700
            );
            fs::write(sp.join(name), "new").unwrap();
            let to = cat(&[&dir, b"/", name.as_bytes()]);
            let from = cat(&[&stage, b"/", name.as_bytes()]);
            let out = sh(&place_cmd(
                &crate::testutil::local_os(),
                &from,
                &to,
                &stage,
                true,
            ));
            assert!(out.status.success(), "{name}: {out:?}");
            let m = fs::symlink_metadata(dest.join(name)).unwrap();
            assert!(m.is_file(), "{name} is a plain file now");
            assert_eq!(fs::read(dest.join(name)).unwrap(), b"new");
            assert!(!sp.exists());
        }
        assert_eq!(fs::read(t.path().join("outside")).unwrap(), b"keep");
        assert_eq!(fs::read_dir(&outside_dir).unwrap().count(), 0);
        // a real directory at the target is never moved into
        fs::create_dir(dest.join("real")).unwrap();
        let (dir, stage, sp) = stage_in(&dest);
        fs::write(sp.join("real"), "new").unwrap();
        let to = cat(&[&dir, b"/real"]);
        let from = cat(&[&stage, b"/real"]);
        assert_eq!(
            sh(&place_cmd(
                &crate::testutil::local_os(),
                &from,
                &to,
                &stage,
                true
            ))
            .status
            .code(),
            Some(DIR_APPEARED)
        );
        assert_eq!(fs::read_dir(dest.join("real")).unwrap().count(), 0);
        // a discarded stage goes with its content
        fs::create_dir(sp.join("half")).unwrap();
        fs::write(sp.join("half/x"), "x").unwrap();
        assert!(sh(&unstage_cmd(&stage)).status.success());
        assert!(!sp.exists());
    }

    /// `script` run by `sh` with a `mv` shim first on PATH: just before the
    /// `mv` whose last two arguments are `from` and `to`, it plants `plant`
    /// (a folder holding `victim`, or a link to `outside`) at `to`, as a
    /// racing user would.
    fn sh_with_planting_mv(script: &[u8], t: &Path, plant: &str) -> std::process::Output {
        sh_with_planting("mv", script, t, plant)
    }

    /// [`sh_with_planting_mv`] for any command `cmd` (`mv`, `ln`).
    fn sh_with_planting(cmd: &str, script: &[u8], t: &Path, plant: &str) -> std::process::Output {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::PermissionsExt;
        let bin = t.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let real = [format!("/bin/{cmd}"), format!("/usr/bin/{cmd}")]
            .into_iter()
            .find(|m| Path::new(m).exists())
            .unwrap();
        let shim = format!(
            "#!/bin/sh\n\
             for a do to=$a; done\n\
             if [ \"$to\" = \"$PLANT_AT\" ] && [ ! -e \"$PLANT_AT.done\" ] && \
             [ \"$(eval echo \\\"\\${{$(($#-1))}}\\\")\" = \"$PLANT_FROM\" ]; then\n\
               : > \"$PLANT_AT.done\"; rm -f \"$PLANT_AT\"\n\
               case $PLANT in\n\
                 dir) mkdir \"$PLANT_AT\" && printf victim > \"$PLANT_AT/$PLANT_NAME\";;\n\
                 link) ln -s \"$PLANT_OUTSIDE\" \"$PLANT_AT\";;\n\
               esac\n\
             fi\n\
             exec {real} \"$@\"\n"
        );
        fs::write(bin.join(cmd), shim).unwrap();
        fs::set_permissions(bin.join(cmd), fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        std::process::Command::new("sh")
            .arg("-c")
            .arg(std::ffi::OsStr::from_bytes(script))
            .env("PATH", path)
            .env("PLANT", plant)
            .output()
            .unwrap()
    }

    /// BSD `mv` has no -T: an approved overwrite must never go into a
    /// folder (or a link to one) that took the target's place meanwhile, and
    /// never lose the file it was replacing.
    #[test]
    fn real_bsd_overwrite_never_lands_in_a_folder_that_appeared() {
        for plant in ["dir", "link"] {
            let t = tempfile::tempdir().unwrap();
            let dest = private_dir(t.path(), "dest");
            let outside = private_dir(t.path(), "outside");
            fs::write(outside.join("a.txt"), "victim").unwrap();
            fs::write(dest.join("a.txt"), "old").unwrap();
            let (dir, stage, sp) = stage_in(&dest);
            fs::write(sp.join("a.txt"), "new").unwrap();
            let to = cat(&[&dir, b"/a.txt"]);
            let from = cat(&[&stage, b"/a.txt"]);
            let script = place_cmd(&RemoteOs::Bsd, &from, &to, &stage, true);
            let script = cat(&[
                b"PLANT_AT=",
                &sh_quote(&to),
                b"; PLANT_FROM=",
                &sh_quote(&from),
                b"; PLANT_NAME=a.txt; PLANT_OUTSIDE=",
                &sh_quote(&b(&outside)),
                b"; export PLANT_AT PLANT_FROM PLANT_NAME PLANT_OUTSIDE; ",
                &script,
            ]);
            let out = sh_with_planting_mv(&script, t.path(), plant);
            assert_ne!(out.status.code(), Some(0), "{plant}: {out:?}");
            assert_eq!(
                fs::read(outside.join("a.txt")).unwrap(),
                b"victim",
                "{plant}"
            );
            if plant == "dir" {
                assert_eq!(fs::read(dest.join("a.txt/a.txt")).unwrap(), b"victim");
            }
            // the new copy and the replaced file both survive in the stage
            let kept: Vec<Vec<u8>> = fs::read_dir(&sp)
                .unwrap()
                .flatten()
                .map(|e| fs::read(e.path()).unwrap_or_default())
                .collect();
            assert!(kept.contains(&b"new".to_vec()), "{plant}: {kept:?}");
            assert!(kept.contains(&b"old".to_vec()), "{plant}: {kept:?}");
            assert_eq!(out.status.code(), Some(ASIDE_LEFT), "{plant}: {out:?}");
        }
    }

    #[test]
    fn a_stage_holding_the_replaced_item_is_never_discarded() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("a"), "new").unwrap();
        let f = identifying(|a| {
            if a[0] == "pipe" {
                return fake_scp(a);
            }
            let c = remote_cmd(a).unwrap_or_default();
            if c.ends_with("|| exit 46") {
                return code(ASIDE_LEFT);
            }
            answer(c, &[], &["/dst/a"], "0\x000\x00")
        });
        let s = spec(
            JobKind::Move,
            Side::Local,
            t.path(),
            &["a"],
            Side::Remote(session(Arc::clone(&f))),
            &p("/dst"),
        );
        let r = run(&s, &mut Ctl::answering(&[ConflictAnswer::Overwrite]));
        assert!(
            matches!(&r.outcome, OpOutcome::Failed(m) if m.contains(STAGE)),
            "{:?}",
            r.outcome
        );
        let unstage = String::from_utf8(unstage_cmd(STAGE.as_bytes())).unwrap();
        assert!(!f.remote_cmds().contains(&unstage), "{:?}", f.remote_cmds());
        assert_eq!(
            fs::read(t.path().join("a")).unwrap(),
            b"new",
            "move source kept"
        );
    }

    /// A link placed on a free name while a folder takes that name: the
    /// link `ln` made inside the folder is removed again.
    #[test]
    fn real_bsd_link_placing_leaves_nothing_in_a_folder_that_appeared() {
        let t = tempfile::tempdir().unwrap();
        let dest = private_dir(t.path(), "dest");
        let (dir, stage, sp) = stage_in(&dest);
        std::os::unix::fs::symlink("target-x", sp.join("a")).unwrap();
        let to = cat(&[&dir, b"/a"]);
        let from = cat(&[&stage, b"/a"]);
        let script = cat(&[
            b"PLANT_AT=",
            &sh_quote(&to),
            b"; PLANT_FROM=target-x; PLANT_NAME=a; export PLANT_AT PLANT_FROM PLANT_NAME; ",
            &place_cmd(&RemoteOs::Bsd, &from, &to, &stage, false),
        ]);
        let out = sh_with_planting("ln", &script, t.path(), "dir");
        assert_eq!(out.status.code(), Some(APPEARED), "{out:?}");
        let inside: Vec<String> = fs::read_dir(dest.join("a"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(inside, ["a"], "only the folder's own file");
        assert_eq!(fs::read(dest.join("a/a")).unwrap(), b"victim");
        assert_eq!(fs::read_link(sp.join("a")).unwrap(), Path::new("target-x"));
    }

    #[test]
    fn real_bsd_overwrite_replaces_files_and_links_in_place() {
        let t = tempfile::tempdir().unwrap();
        let dest = private_dir(t.path(), "dest");
        let outside = private_dir(t.path(), "outside");
        fs::write(dest.join("f"), "old").unwrap();
        std::os::unix::fs::symlink(&outside, dest.join("l")).unwrap();
        for name in ["f", "l", "new-name"] {
            let (dir, stage, sp) = stage_in(&dest);
            fs::write(sp.join(name), "new").unwrap();
            let to = cat(&[&dir, b"/", name.as_bytes()]);
            let from = cat(&[&stage, b"/", name.as_bytes()]);
            let out = sh(&place_cmd(&RemoteOs::Bsd, &from, &to, &stage, true));
            assert!(out.status.success(), "{name}: {out:?}");
            assert!(fs::symlink_metadata(dest.join(name)).unwrap().is_file());
            assert_eq!(fs::read(dest.join(name)).unwrap(), b"new");
            assert!(!sp.exists(), "{name}: stage gone");
        }
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    }

    #[test]
    fn real_placing_puts_a_dir_link_back_when_the_rename_fails() {
        let t = tempfile::tempdir().unwrap();
        let dest = private_dir(t.path(), "dest");
        let outside_dir = private_dir(t.path(), "outside-dir");
        std::os::unix::fs::symlink(&outside_dir, dest.join("l")).unwrap();
        let (dir, stage, sp) = stage_in(&dest);
        let to = cat(&[&dir, b"/l"]);
        let missing = cat(&[&stage, b"/l"]); // nothing staged: mv fails
        assert_eq!(
            sh(&place_cmd(
                &crate::testutil::local_os(),
                &missing,
                &to,
                &stage,
                true
            ))
            .status
            .code(),
            Some(1)
        );
        assert_eq!(fs::read_link(dest.join("l")).unwrap(), outside_dir);
        assert_eq!(fs::read_dir(&sp).unwrap().count(), 0, "nothing left aside");
    }

    #[test]
    fn real_placing_onto_a_free_name_never_replaces_what_appeared() {
        let t = tempfile::tempdir().unwrap();
        let dest = private_dir(t.path(), "dest");
        // a file goes in with ln; a directory with mv
        for (name, is_dir) in [("f $F", false), ("d", true)] {
            let (dir, stage, sp) = stage_in(&dest);
            if is_dir {
                fs::create_dir(sp.join(name)).unwrap();
                fs::write(sp.join(name).join("x"), "x").unwrap();
            } else {
                fs::write(sp.join(name), "new").unwrap();
            }
            let to = cat(&[&dir, b"/", name.as_bytes()]);
            let from = cat(&[&stage, b"/", name.as_bytes()]);
            let out = sh(&place_cmd(
                &crate::testutil::local_os(),
                &from,
                &to,
                &stage,
                false,
            ));
            assert!(out.status.success(), "{name}: {out:?}");
            assert!(dest.join(name).exists() && !sp.exists(), "{name}");
        }
        // something appeared meanwhile: kept, refused with APPEARED
        for appeared_dir in [false, true] {
            let name = "taken";
            let _ = fs::remove_file(dest.join(name));
            let _ = fs::remove_dir(dest.join(name));
            if appeared_dir {
                fs::create_dir(dest.join(name)).unwrap();
            } else {
                fs::write(dest.join(name), "theirs").unwrap();
            }
            let (dir, stage, sp) = stage_in(&dest);
            fs::write(sp.join(name), "mine").unwrap();
            let to = cat(&[&dir, b"/", name.as_bytes()]);
            let from = cat(&[&stage, b"/", name.as_bytes()]);
            assert_eq!(
                sh(&place_cmd(
                    &crate::testutil::local_os(),
                    &from,
                    &to,
                    &stage,
                    false
                ))
                .status
                .code(),
                Some(APPEARED)
            );
            if appeared_dir {
                assert_eq!(fs::read_dir(dest.join(name)).unwrap().count(), 0);
            } else {
                assert_eq!(fs::read(dest.join(name)).unwrap(), b"theirs");
            }
            assert!(sh(&unstage_cmd(&stage)).status.success());
        }
    }

    #[test]
    fn real_staging_is_refused_where_others_can_swap_it() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let open = private_dir(t.path(), "open");
        let below = private_dir(&open, "below");
        fs::set_permissions(&open, fs::Permissions::from_mode(0o777)).unwrap();
        for d in [&open, &below] {
            let out = sh(&stage_cmd(&crate::testutil::local_os(), &b(d)));
            assert_eq!(out.status.code(), Some(UNSAFE_DIR), "{d:?}");
            assert!(
                matches!(local_dest_safe(d), Err(m) if m == unsafe_msg()),
                "{d:?}"
            );
        }
        assert_eq!(fs::read_dir(&below).unwrap().count(), 0, "nothing created");
        // sticky (like /tmp) is fine
        fs::set_permissions(&open, fs::Permissions::from_mode(0o1777)).unwrap();
        let (_, stage, sp) = stage_in(&below);
        assert!(sh(&unstage_cmd(&stage)).status.success());
        assert!(!sp.exists());
        assert!(local_dest_safe(&below).is_ok());
    }

    #[test]
    fn real_stamps_see_any_change_in_the_tree() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("d");
        fs::create_dir_all(d.join("sub")).unwrap();
        fs::write(d.join("sub/f"), "abc").unwrap();
        fs::write(t.path().join("b"), "x").unwrap();
        std::os::unix::fs::symlink("/etc", d.join("ln")).unwrap();
        let remote = |n: &str| {
            let out = sh(&stamp_cmd(
                &crate::testutil::local_os(),
                &b(t.path()),
                n.as_bytes(),
            ));
            assert!(out.status.success(), "{out:?}");
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        };
        let local = |n: &str| {
            stamp(
                &Side::Local,
                t.path(),
                &OsString::from(n),
                &AtomicBool::new(false),
            )
            .unwrap()
        };
        let (r0, l0) = (remote("d"), local("d"));
        assert_eq!(
            (remote("d"), local("d")),
            (r0.clone(), l0.clone()),
            "stable"
        );
        assert_ne!(remote("b"), r0);
        // same size, same second: a deep content change still shows (ctime ns)
        fs::write(d.join("sub/f"), "xyz").unwrap();
        let (r1, l1) = (remote("d"), local("d"));
        assert_ne!(r1, r0, "remote sees a deep change");
        assert_ne!(l1, l0, "local sees a deep change");
        fs::write(d.join("sub/new"), "").unwrap();
        assert_ne!(remote("d"), r1);
        assert_ne!(local("d"), l1);
        assert!(
            stamp(
                &Side::Local,
                t.path(),
                &OsString::from("gone"),
                &AtomicBool::new(false)
            )
            .is_none()
        );
        assert!(
            !sh(&stamp_cmd(
                &crate::testutil::local_os(),
                &b(t.path()),
                b"gone"
            ))
            .status
            .success()
        );
    }

    #[test]
    fn real_placing_a_file_without_hard_links_is_refused_not_raced() {
        let t = tempfile::tempdir().unwrap();
        let dest = private_dir(t.path(), "dest");
        let (dir, stage, sp) = stage_in(&dest);
        fs::write(sp.join("f"), "new").unwrap();
        let to = cat(&[&dir, b"/f"]);
        let from = cat(&[&stage, b"/f"]);
        // `ln` fails (no hard links here); a racing writer is behind `mv`
        let script = cat(&[
            b"ln() { return 1; }; mv() { echo theirs > ",
            &sh_quote(&to),
            b"; command mv \"$@\"; }; ",
            &place_cmd(&crate::testutil::local_os(), &from, &to, &stage, false),
        ]);
        assert_eq!(sh(&script).status.code(), Some(NO_SAFE_RENAME));
        assert!(!dest.join("f").exists(), "nothing placed, nothing replaced");
        assert_eq!(
            fs::read(sp.join("f")).unwrap(),
            b"new",
            "the copy stays staged"
        );
    }

    #[test]
    fn real_same_host_copy_into_a_stage_keeps_links_as_links() {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("src");
        fs::create_dir_all(src.join("d")).unwrap();
        std::os::unix::fs::symlink("/etc", src.join("d/ln")).unwrap();
        let st = t.path().join("st");
        fs::create_dir(&st).unwrap();
        let id = src_dir_id(&Side::Local, &src).unwrap();
        let os = crate::testutil::local_os();
        assert!(
            sh(&cp_cmd(&os, &b(&src), b"d", id.as_bytes(), &b(&st)))
                .status
                .success()
        );
        let m = fs::symlink_metadata(st.join("d/ln")).unwrap();
        assert!(m.file_type().is_symlink());
    }

    // ---- running ----

    struct Ctl {
        cancel: Arc<AtomicBool>,
        answers: VecDeque<ConflictAnswer>,
        policy: ConflictPolicy,
        conflicts: Vec<PathBuf>,
        totals: Option<Totals>,
        bytes: u64,
        items: Vec<PathBuf>,
        /// Runs while a conflict is being "asked".
        on_ask: Option<Box<dyn FnMut()>>,
        lines: Vec<(Mark, PathBuf)>,
        deleting: Vec<Option<(usize, usize)>>,
        /// Esc once this many sources are being deleted.
        esc_at: Option<usize>,
        /// Once set, Esc comes right after the next look for it.
        esc_after_look: Arc<AtomicBool>,
        finder: crate::trash::Watch,
    }

    impl Ctl {
        fn new() -> Self {
            Self::answering(&[])
        }
        fn answering(a: &[ConflictAnswer]) -> Self {
            Self {
                cancel: Arc::new(AtomicBool::new(false)),
                answers: a.iter().copied().collect(),
                policy: ConflictPolicy::default(),
                conflicts: vec![],
                totals: None,
                bytes: 0,
                items: vec![],
                on_ask: None,
                lines: vec![],
                deleting: vec![],
                esc_at: None,
                esc_after_look: Arc::default(),
                finder: Default::default(),
            }
        }
    }

    impl OpControl for Ctl {
        fn on_progress(&mut self, delta: u64, _current: &Path) {
            self.bytes += delta;
        }
        fn on_item_done(&mut self, src: &Path) {
            self.items.push(src.to_path_buf());
        }
        fn on_line(&mut self, mark: Mark, path: &Path) {
            self.lines.push((mark, path.to_path_buf()));
        }
        fn on_deleting(&mut self, progress: Option<(usize, usize)>) {
            self.deleting.push(progress);
            if self.esc_at.is_some() && progress.map(|p| p.0) == self.esc_at {
                self.cancel.store(true, Ordering::SeqCst);
            }
        }
        fn is_cancelled(&self) -> bool {
            if self.esc_after_look.swap(false, Ordering::SeqCst) {
                self.cancel.store(true, Ordering::SeqCst);
                return false;
            }
            self.cancel.load(Ordering::SeqCst)
        }
        fn on_conflict(&mut self, dest: &Path) -> ConflictAction {
            self.conflicts.push(dest.to_path_buf());
            if let Some(f) = self.on_ask.as_mut() {
                f();
            }
            if let Some(a) = self.policy.remembered() {
                return a;
            }
            let a = self.answers.pop_front().unwrap_or(ConflictAnswer::Cancel);
            self.policy.decide(a)
        }
    }

    impl TransferCtl for Ctl {
        fn started(&mut self, totals: Totals) {
            self.totals = Some(totals);
        }
        fn cancel_flag(&self) -> &AtomicBool {
            &self.cancel
        }
        fn finder(&self) -> &crate::trash::Watch {
            &self.finder
        }
    }

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    fn spec(
        kind: JobKind,
        src: Side,
        src_dir: &Path,
        n: &[&str],
        dst: Side,
        dest: &Path,
    ) -> TransferSpec {
        TransferSpec {
            kind,
            src,
            src_dir: src_dir.to_path_buf(),
            names: n.iter().map(OsString::from).collect(),
            dst,
            dest_dir: dest.to_path_buf(),
            trash: Arc::new(FakeTrash::new()),
            rsync: Default::default(),
        }
    }

    /// The single-quoted path right after `prefix` in `c`.
    fn quoted_after<'a>(c: &'a str, prefix: &str) -> Option<&'a str> {
        c.strip_prefix(prefix)?.split_once('\'').map(|(p, _)| p)
    }

    /// A fake scp: a download writes `new` into the local target dir.
    /// A fake transfer stream: unpacking into a local stage writes `new`.
    fn fake_scp(a: &[String]) -> CmdOutput {
        let (src, dst) = pipe_ends(a);
        if !dst.starts_with("prod-web:") && !dst.starts_with("other-host:") {
            let name = Path::new(src.split_once(':').map_or(src.as_str(), |x| x.1))
                .file_name()
                .unwrap()
                .to_owned();
            fs::write(Path::new(&dst).join(name), "new").unwrap();
        }
        ok("")
    }

    /// Remote answers: `dirs` / `files` exist (as directory / file), the
    /// destination folders `/dst` and `/srv` exist, the scan answers `scan`.
    fn answer(c: &str, dirs: &[&str], files: &[&str], scan: &str) -> CmdOutput {
        if c.starts_with("if [ -d '") || c.ends_with("|| exit 46") {
            return code(0); // destination dir check, rename into place
        }
        if let Some(path) = quoted_after(c, "if [ -L '") {
            return code(if dirs.contains(&path) {
                IS_DIR
            } else if files.contains(&path) {
                IS_OTHER
            } else {
                NOT_THERE
            });
        }
        if let Some(o) = fake_mktemp(c) {
            return o;
        }
        if let Some(o) = crate::testutil::fake_quarantine(c) {
            return o;
        }
        if c.ends_with("&& stat -c %d:%i -- .") {
            return ok("5:6\n"); // the source folder's dev:inode
        }
        if c.contains("| cksum") {
            return ok("1 2\n");
        }
        if c.contains("ls -dn --") {
            return ok("0\n"); // no ACLs
        }
        if c.contains("then python3 -c '") {
            return ok("0\n"); // no user.* xattrs
        }
        if c.contains("for f do printf .") {
            return ok("1\n"); // the entry count
        }
        if c.contains("then printf 1; else printf 0; fi") {
            // which names are real folders in the destination
            let base = quoted_after(c, "cd -- '").unwrap_or("");
            let list = c.split_once("for f in ").unwrap().1;
            let list = list.split_once("; do").unwrap().0;
            let out: String = list
                .split("' '")
                .map(|n| n.trim_matches('\''))
                .map(|n| {
                    if dirs.contains(&format!("{base}/{n}").as_str()) {
                        '1'
                    } else {
                        '0'
                    }
                })
                .collect();
            return ok(&out);
        }
        if c.starts_with("cd -- ") && c.contains("du -sk") {
            // the up-front scan has every name, the re-check before sending one
            let list = c.split_once("for f in ").unwrap().1;
            let list = list.split_once("; do").unwrap().0;
            let n = list.matches("' '").count() + 1;
            let recs: Vec<&str> = scan.split_terminator('\0').collect();
            if recs.len() < n {
                return ok(scan);
            }
            let first: String = recs[..n].iter().map(|r| format!("{r}\0")).collect();
            return ok(&first);
        }
        ok("")
    }

    /// A fake whose server also tells identities ([`identity_cmd`]), the
    /// same one whenever asked; the rest of those commands goes to `respond`.
    fn identifying(
        respond: impl Fn(&[String]) -> CmdOutput + Send + Sync + 'static,
    ) -> Arc<FakeCmd> {
        FakeCmd::new(move |a| {
            let c = remote_cmd(a).unwrap_or_default();
            if !c.contains("printf 'l '") && !c.contains("trap hdir_after") {
                return respond(a);
            }
            let after = |mut o: CmdOutput, head: &[u8]| {
                if o.code == Some(0) || o.code == Some(OLD_KEPT) {
                    o.stdout = [head, &o.stdout].concat();
                }
                o
            };
            if c.ends_with("|| exit 46") {
                return after(respond(a), b"9 c\n\0");
            }
            let Some((_, count)) = c.split_once("printf '\\0'; ( ") else {
                return ok("7 1\n");
            };
            let mut a = a.to_vec();
            let at = a.iter().position(|w| w == "--").unwrap() + 2;
            a[at] = count.strip_suffix(" )").unwrap().to_string();
            after(respond(&a), b"7 1\n\x009 c\n\0")
        })
    }

    /// What the identity commands are answered with: beside a placing,
    /// before the entry count, or alone.
    fn identified(c: &str, id: &str, n: u64) -> Option<CmdOutput> {
        if c.contains("trap hdir_after") {
            return Some(ok("9 c\n\0"));
        }
        c.contains("printf 'l '").then(|| {
            if c.ends_with("|| exit 46") {
                ok("")
            } else if c.contains("| wc -c") {
                ok(&format!("{id}\n\x009 c\n\0{n}\n"))
            } else {
                ok(&format!("{id}\n"))
            }
        })
    }

    fn host(
        dirs: &'static [&'static str],
        files: &'static [&'static str],
        scan: &'static str,
    ) -> Arc<FakeCmd> {
        identifying(move |a| {
            if a[0] == "pipe" {
                return fake_scp(a);
            }
            answer(remote_cmd(a).unwrap_or_default(), dirs, files, scan)
        })
    }

    /// [`host`] whose received folders hold `n` entries (the copy check).
    fn host_holding(n: u64) -> Arc<FakeCmd> {
        identifying(move |a| {
            if a[0] == "pipe" {
                return fake_scp(a);
            }
            let c = remote_cmd(a).unwrap_or_default();
            if c.contains("for f do printf .") {
                return ok(&format!("{n}\n"));
            }
            answer(c, &[], &[], "")
        })
    }

    fn scp_pairs(f: &FakeCmd) -> Vec<(String, String)> {
        f.pipe_calls().iter().map(|a| pipe_ends(a)).collect()
    }

    fn stages_in(dir: &Path) -> usize {
        fs::read_dir(dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(STAGE_PREFIX))
            .count()
    }

    const STAGE: &str = "/dst/.hdir-xfer.ABC123";

    /// What the job window would list for `s`, run by the real job worker;
    /// every question is answered "skip".
    fn lines_of(s: TransferSpec) -> Vec<(Mark, PathBuf)> {
        let h = crate::job::JobHandle::spawn_transfer(s);
        let start = std::time::Instant::now();
        loop {
            for ev in h.try_events() {
                match ev {
                    crate::job::JobEvent::Conflict { .. } => h.answer(ConflictAnswer::Skip),
                    crate::job::JobEvent::Finished { .. } => {
                        let batch = h.lines().take();
                        return batch.lines.into_iter().map(|l| (l.mark, l.path)).collect();
                    }
                    _ => {}
                }
            }
            assert!(start.elapsed().as_secs() < 60, "timeout");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    fn upload_of(t: &Path, names: &[&str], f: &Arc<FakeCmd>) -> TransferSpec {
        spec(
            JobKind::Copy,
            Side::Local,
            t,
            names,
            Side::Remote(session(Arc::clone(f))),
            &p("/dst"),
        )
    }

    #[test]
    fn lines_of_an_upload_say_sent_and_skipped() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("a b '한글'"), "12345").unwrap();
        fs::write(t.path().join("there"), "1").unwrap();
        let f = host(&[], &["/dst/there"], "");
        assert_eq!(
            lines_of(upload_of(t.path(), &["a b '한글'", "there"], &f)),
            [
                (Mark::Done, t.path().join("a b '한글'")),
                (Mark::Skipped, t.path().join("there")),
            ]
        );
    }

    #[test]
    fn lines_of_an_upload_that_breaks_say_failed() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("a"), "12345").unwrap();
        let f = identifying(|a| {
            if a[0] == "pipe" {
                return crate::testutil::fail(1, "connection lost");
            }
            answer(remote_cmd(a).unwrap_or_default(), &[], &[], "")
        });
        assert_eq!(
            lines_of(upload_of(t.path(), &["a"], &f)),
            [(Mark::Failed, t.path().join("a"))]
        );
    }

    #[test]
    fn lines_of_a_download_say_received() {
        let t = tempfile::tempdir().unwrap();
        let f = host(&[], &[], "1\x000\x00");
        let s = spec(
            JobKind::Copy,
            Side::Remote(session(Arc::clone(&f))),
            &p("/srv"),
            &["a"],
            Side::Local,
            t.path(),
        );
        assert_eq!(lines_of(s), [(Mark::Done, p("/srv/a"))]);
    }

    #[test]
    fn folders_already_in_the_destination_are_not_sized_first() {
        // remote source: the scan leaves out names the destination has as folders
        let f = host(&["/dst/big"], &[], "7\x00");
        let s = spec(
            JobKind::Copy,
            Side::Remote(session(Arc::clone(&f))),
            &p("/srv"),
            &["big", "small"],
            Side::Remote(Arc::clone(&session(Arc::clone(&f)))),
            &p("/dst"),
        );
        let mut c = Ctl::new();
        let r = run(&s, &mut c);
        assert_eq!(
            r.skipped,
            1,
            "{:?} {:?} {:?}",
            r.outcome,
            r.warnings,
            f.remote_cmds()
        );
        let scans: Vec<String> = f
            .remote_cmds()
            .into_iter()
            .filter(|c| c.contains("du -sk"))
            .collect();
        assert!(scans.iter().all(|c| !c.contains("'big'")), "{scans:?}");
        assert!(scans.iter().any(|c| c.contains("'small'")), "{scans:?}");
        // local source: its tree is never walked, so it adds no bytes
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("big")).unwrap();
        fs::write(t.path().join("big/data"), vec![0u8; 50_000]).unwrap();
        fs::write(t.path().join("small"), "12345").unwrap();
        let f = host(&["/dst/big"], &[], "");
        let s = spec(
            JobKind::Copy,
            Side::Local,
            t.path(),
            &["big", "small"],
            Side::Remote(session(Arc::clone(&f))),
            &p("/dst"),
        );
        let mut c = Ctl::new();
        let r = run(&s, &mut c);
        assert_eq!(r.skipped, 1);
        assert_eq!(c.totals.map(|t| t.bytes), Some(5), "big is not counted");
    }

    /// 3000 names of 20 Hangul syllables: one command would pass the
    /// 128 KiB a single ssh argument may hold.
    fn many_hangul() -> Vec<String> {
        (0..3000)
            .map(|i| format!("{}{i}", "한".repeat(20)))
            .collect()
    }

    #[test]
    fn sizing_and_the_folder_check_go_in_runs_one_ssh_call_can_carry() {
        use crate::remote::{WRAPPED_BUDGET, login_safe_len};
        let names = many_hangul();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let f = identifying(|a| {
            let c = crate::testutil::remote_cmd(a).unwrap_or("");
            let count = c
                .matches("한한한한한한한한한한한한한한한한한한한한")
                .count();
            if c.contains("printf 1; else printf 0") {
                return ok(&"0".repeat(count));
            }
            ok(&"4\0".repeat(count))
        });
        let sess = session(Arc::clone(&f));
        let dst = tempfile::tempdir().unwrap();
        // upload: the folder check runs on the server
        let up = spec(
            JobKind::Copy,
            Side::Local,
            dst.path(),
            &refs,
            Side::Remote(Arc::clone(&sess)),
            &p("/srv/dst"),
        );
        assert_eq!(dest_dirs(&up).unwrap().len(), names.len());
        // download: the sizing runs on the server
        let down = spec(
            JobKind::Copy,
            Side::Remote(Arc::clone(&sess)),
            &p("/srv/src"),
            &refs,
            Side::Local,
            dst.path(),
        );
        let sizes = scan(&down, &route(&down).unwrap(), &AtomicBool::new(false))
            .unwrap()
            .unwrap();
        assert_eq!(sizes, vec![4096; names.len()]);
        let cmds = f.remote_cmds();
        assert!(cmds.len() > 2, "{}", cmds.len());
        for c in &cmds {
            assert!(
                login_safe_len(c.as_bytes()) <= WRAPPED_BUDGET,
                "{}",
                c.len()
            );
        }
    }

    #[test]
    fn a_folder_check_that_fails_is_an_error_not_no_folder() {
        let f = identifying(|_| fail(1, "boom\n"));
        let sess = session(Arc::clone(&f));
        let src = tempfile::tempdir().unwrap();
        let up = spec(
            JobKind::Copy,
            Side::Local,
            src.path(),
            &["a", "b"],
            Side::Remote(Arc::clone(&sess)),
            &p("/srv/dst"),
        );
        assert!(dest_dirs(&up).is_err());
        // a short answer is no answer either
        let f = identifying(|_| ok("1"));
        let up = spec(
            JobKind::Copy,
            Side::Local,
            src.path(),
            &["a", "b"],
            Side::Remote(session(Arc::clone(&f))),
            &p("/srv/dst"),
        );
        assert!(dest_dirs(&up).is_err());
    }

    #[test]
    fn dirs_cmd_quotes_names_and_tells_folders() {
        assert_eq!(
            dirs_cmd(b"/d it's", &[b"a b", b"-x"]),
            b"cd -- '/d it'\\''s' || exit 1; for f in 'a b' '-x'; do \
              if [ -d \"./$f\" ] && [ ! -L \"./$f\" ]; then printf 1; else printf 0; fi; done"
                .to_vec()
        );
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("dir x")).unwrap();
        fs::write(t.path().join("-f"), "").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(t.path().join("dir x"), t.path().join("ln")).unwrap();
        let out = sh(&dirs_cmd(&b(t.path()), &[b"dir x", b"-f", b"ln", b"none"]));
        assert_eq!(out.stdout, b"1000", "{out:?}");
        assert_eq!(parse_dirs(b"1001", 4), Some(vec![true, false, false, true]));
        assert_eq!(parse_dirs(b"10", 3), None);
    }

    #[test]
    fn upload_goes_through_a_stage_and_is_renamed_into_place() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("a"), "12345").unwrap();
        fs::create_dir(t.path().join("d")).unwrap();
        fs::write(t.path().join("d/x"), "123").unwrap();
        let f = host_holding(2); // d and its one entry
        let s = spec(
            JobKind::Copy,
            Side::Local,
            t.path(),
            &["a", "d"],
            Side::Remote(session(Arc::clone(&f))),
            &p("/dst"),
        );
        let mut c = Ctl::new();
        let r = run(&s, &mut c);
        assert_eq!(r.outcome, OpOutcome::Done);
        assert_eq!((r.copied, r.done_sources.len()), (2, 2));
        assert_eq!(c.totals, Some(Totals { files: 2, bytes: 8 }));
        assert_eq!(c.bytes, 8);
        let a = t.path().join("a").to_string_lossy().into_owned();
        let d = t.path().join("d").to_string_lossy().into_owned();
        let to = format!("prod-web:{STAGE}");
        assert_eq!(scp_pairs(&f), vec![(a, to.clone()), (d, to)]);
        let from = format!("{STAGE}/a");
        let place = String::from_utf8(place_cmd(
            &RemoteOs::Linux,
            from.as_bytes(),
            b"/dst/a",
            STAGE.as_bytes(),
            false,
        ));
        let place = place.unwrap();
        assert!(f.remote_cmds().contains(&place), "{:?}", f.remote_cmds());
    }

    #[test]
    fn download_replaces_an_existing_link_and_never_writes_through_it() {
        let t = tempfile::tempdir().unwrap();
        let dest = t.path().join("dest");
        fs::create_dir(&dest).unwrap();
        fs::write(t.path().join("outside"), "keep").unwrap();
        std::os::unix::fs::symlink(t.path().join("outside"), dest.join("a")).unwrap();
        let f = host(&[], &[], "1\x000\x00");
        let s = spec(
            JobKind::Copy,
            Side::Remote(session(Arc::clone(&f))),
            &p("/srv"),
            &["a"],
            Side::Local,
            &dest,
        );
        let mut c = Ctl::answering(&[ConflictAnswer::Overwrite]);
        let r = run(&s, &mut c);
        assert_eq!(
            (r.outcome, r.copied, r.overwritten),
            (OpOutcome::Done, 1, 1)
        );
        assert_eq!(r.tops.replaced.len(), 1, "the journal knows");
        assert!(r.marks.seen(&dest.join("a")).is_some(), "what landed");
        assert_eq!(
            c.totals,
            Some(Totals {
                files: 1,
                bytes: 1024
            })
        );
        assert_eq!(fs::read(dest.join("a")).unwrap(), b"new");
        assert!(
            !fs::symlink_metadata(dest.join("a"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read(t.path().join("outside")).unwrap(), b"keep");
        assert_eq!(stages_in(&dest), 0);
        assert!(
            scp_pairs(&f)[0].1.contains("/.hdir-xfer."),
            "{:?}",
            scp_pairs(&f)
        );
    }

    #[test]
    fn esc_during_a_download_keeps_the_old_file_and_leaves_no_stage() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("a"), "old").unwrap();
        let c = Ctl::answering(&[ConflictAnswer::Overwrite]);
        let flag = Arc::clone(&c.cancel);
        let f = identifying(move |a| {
            if a[0] == "pipe" {
                let dst = &a[a.len() - 1];
                fs::write(Path::new(dst).join("a"), "ne").unwrap(); // half done
                flag.store(true, Ordering::SeqCst);
                return CmdOutput {
                    code: None,
                    stdout: vec![],
                    stderr: cancelled_msg().as_bytes().to_vec(),
                };
            }
            answer(
                remote_cmd(a).unwrap_or_default(),
                &[],
                &[],
                "0\x000\x000\x000\x00",
            )
        });
        let s = spec(
            JobKind::Move,
            Side::Remote(session(Arc::clone(&f))),
            &p("/srv"),
            &["a", "b"],
            Side::Local,
            t.path(),
        );
        let mut c = c;
        let r = run(&s, &mut c);
        assert_eq!(r.outcome, OpOutcome::Cancelled);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert_eq!(fs::read(t.path().join("a")).unwrap(), b"old");
        assert_eq!(stages_in(t.path()), 0);
        assert_eq!(f.pipe_calls().len(), 1, "b never starts");
        assert!(
            !f.remote_cmds().iter().any(|c| c.contains("rm -rf")),
            "source kept"
        );
    }

    #[test]
    fn esc_during_an_upload_removes_the_remote_stage() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("a"), "x").unwrap();
        let c = Ctl::new();
        let flag = Arc::clone(&c.cancel);
        let f = identifying(move |a| {
            if a[0] == "pipe" {
                flag.store(true, Ordering::SeqCst);
                return CmdOutput {
                    code: None,
                    stdout: vec![],
                    stderr: cancelled_msg().as_bytes().to_vec(),
                };
            }
            answer(remote_cmd(a).unwrap_or_default(), &[], &[], "")
        });
        let s = spec(
            JobKind::Copy,
            Side::Local,
            t.path(),
            &["a"],
            Side::Remote(session(Arc::clone(&f))),
            &p("/dst"),
        );
        let mut c = c;
        let r = run(&s, &mut c);
        assert_eq!(r.outcome, OpOutcome::Cancelled);
        let unstage = String::from_utf8(unstage_cmd(STAGE.as_bytes())).unwrap();
        assert_eq!(f.remote_cmds().last(), Some(&unstage));
        assert!(r.warnings.is_empty());
    }

    #[test]
    fn a_stage_that_cannot_be_removed_is_named() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("a"), "x").unwrap();
        let f = identifying(|a| {
            if a[0] == "pipe" {
                return fail(1, "scp: write failed\n");
            }
            let c = remote_cmd(a).unwrap_or_default();
            if c.starts_with("rm -rf") {
                return fail(1, "busy\n");
            }
            answer(c, &[], &[], "")
        });
        let s = spec(
            JobKind::Copy,
            Side::Local,
            t.path(),
            &["a"],
            Side::Remote(session(Arc::clone(&f))),
            &p("/dst"),
        );
        let r = run(&s, &mut Ctl::new());
        assert_eq!(r.outcome, OpOutcome::Failed("a: scp: write failed".into()));
        assert_eq!(r.warnings, vec![format!("임시 폴더가 남음: {STAGE}")]);
    }

    #[test]
    fn items_with_links_travel_as_links() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("d")).unwrap();
        std::os::unix::fs::symlink("/etc", t.path().join("d/secret")).unwrap();
        fs::write(t.path().join("ok"), "x").unwrap();
        let f = host_holding(2); // d and its one entry
        let s = spec(
            JobKind::Copy,
            Side::Local,
            t.path(),
            &["d", "ok"],
            Side::Remote(session(Arc::clone(&f))),
            &p("/dst"),
        );
        let r = run(&s, &mut Ctl::new());
        assert_eq!((r.outcome, r.copied, r.skipped), (OpOutcome::Done, 2, 0));
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert_eq!(f.pipe_calls().len(), 2);
    }

    #[test]
    fn a_remote_scan_that_cannot_be_read_stops_before_sending() {
        // two records for three names
        let f = host(&[], &[], "1\x002\x00");
        let t = tempfile::tempdir().unwrap();
        let s = spec(
            JobKind::Copy,
            Side::Remote(session(Arc::clone(&f))),
            &p("/srv"),
            &["a", "b", "c"],
            Side::Local,
            t.path(),
        );
        let r = run(&s, &mut Ctl::new());
        assert_eq!(
            r.outcome,
            OpOutcome::Failed("원격 항목을 확인할 수 없음".into())
        );
        assert!(f.pipe_calls().is_empty());
    }

    #[test]
    fn folder_conflicts_are_skipped_without_asking() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("d")).unwrap();
        fs::write(t.path().join("f"), "x").unwrap();
        let f = host(&["/dst/d", "/dst/f"], &[], "");
        let s = spec(
            JobKind::Copy,
            Side::Local,
            t.path(),
            &["d", "f"],
            Side::Remote(session(Arc::clone(&f))),
            &p("/dst"),
        );
        let mut c = Ctl::new();
        let r = run(&s, &mut c);
        assert_eq!((r.outcome, r.skipped), (OpOutcome::Done, 2));
        assert!(c.conflicts.is_empty());
        assert_eq!(
            r.warnings,
            vec![
                "폴더는 덮어쓸 수 없어 건너뜀: d".to_string(),
                "폴더는 덮어쓸 수 없어 건너뜀: f".to_string()
            ]
        );
        assert!(f.pipe_calls().is_empty());
    }

    #[test]
    fn file_conflicts_ask_and_follow_the_answer() {
        let t = tempfile::tempdir().unwrap();
        for n in ["a", "b", "c"] {
            fs::write(t.path().join(n), "old").unwrap();
        }
        let f = host(&[], &[], "0\x000\x000\x000\x000\x000\x000\x000\x00");
        let s = spec(
            JobKind::Copy,
            Side::Remote(session(Arc::clone(&f))),
            &p("/srv"),
            &["a", "b", "c", "new"],
            Side::Local,
            t.path(),
        );
        let mut c = Ctl::answering(&[
            ConflictAnswer::Skip,
            ConflictAnswer::Overwrite,
            ConflictAnswer::SkipAll,
        ]);
        let r = run(&s, &mut c);
        assert_eq!(r.outcome, OpOutcome::Done);
        assert_eq!((r.copied, r.skipped, r.overwritten), (2, 2, 1));
        assert_eq!(c.conflicts.len(), 3);
        let read = |n: &str| fs::read_to_string(t.path().join(n)).unwrap();
        assert_eq!(
            (read("a"), read("b"), read("c"), read("new")),
            ("old".into(), "new".into(), "old".into(), "new".into())
        );
        assert_eq!(c.items.len(), 4, "skipped items still advance progress");
    }

    #[test]
    fn a_conflict_cancelled_stops_before_any_transfer() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("a"), "x").unwrap();
        let f = host(&[], &["/dst/a"], "");
        let s = spec(
            JobKind::Copy,
            Side::Local,
            t.path(),
            &["a"],
            Side::Remote(session(Arc::clone(&f))),
            &p("/dst"),
        );
        let mut c = Ctl::answering(&[ConflictAnswer::Cancel]);
        assert_eq!(run(&s, &mut c).outcome, OpOutcome::Cancelled);
        assert_eq!(c.conflicts, vec![p("/dst/a")]);
        assert!(f.pipe_calls().is_empty());
    }

    #[test]
    fn same_server_copy_stages_and_move_is_one_rename_without_a_scan() {
        let f = host(&[], &[], "0\x001\x00");
        let sess = session(Arc::clone(&f));
        let s = spec(
            JobKind::Copy,
            Side::Remote(Arc::clone(&sess)),
            &p("/srv"),
            &["a"],
            Side::Remote(Arc::clone(&sess)),
            &p("/dst"),
        );
        let r = run(&s, &mut Ctl::new());
        assert_eq!(
            (r.outcome, r.copied),
            (OpOutcome::Done, 1),
            "links are fine for cp"
        );
        let s = spec(
            JobKind::Move,
            Side::Remote(Arc::clone(&sess)),
            &p("/srv"),
            &["b"],
            Side::Remote(sess),
            &p("/dst"),
        );
        let before = f.remote_cmds().len();
        let r = run(&s, &mut Ctl::new());
        assert_eq!((r.outcome, r.copied), (OpOutcome::Done, 1));
        assert!(f.pipe_calls().is_empty());
        let long: Vec<String> = f
            .long_cmds()
            .into_iter()
            .filter(|c| !c.contains("du -sk"))
            .collect();
        // the copy asked about user.* xattrs (for cp), the move did not
        let scans = long.iter().filter(|c| c.contains("python3 -c")).count();
        assert_eq!(scans, 1, "{long:?}");
        let long: Vec<String> = long
            .into_iter()
            .filter(|c| !c.contains("python3 -c"))
            .collect();
        let cp = String::from_utf8(cp_cmd(
            &RemoteOs::Linux,
            b"/srv",
            b"a",
            b"5:6",
            STAGE.as_bytes(),
        ));
        let into = format!("{STAGE}/b");
        let into_stage = String::from_utf8(host_mv_cmd(
            &RemoteOs::Linux,
            b"/srv",
            b"b",
            b"5:6",
            into.as_bytes(),
        ));
        let (cp, into_stage) = (cp.unwrap(), into_stage.unwrap());
        assert_eq!(
            long,
            vec![cp, into_stage],
            "a move on one host is a rename, not a copy"
        );
        let moved: Vec<String> = f.remote_cmds()[before..].to_vec();
        let from = format!("{STAGE}/b");
        let mv = String::from_utf8(place_cmd(
            &RemoteOs::Linux,
            from.as_bytes(),
            b"/dst/b",
            STAGE.as_bytes(),
            false,
        ));
        assert!(moved.contains(&mv.unwrap()), "{moved:?}");
        assert!(!moved.iter().any(|c| c.contains("du -sk")), "{moved:?}");
        assert!(!moved.iter().any(|c| c.contains("rm -rf")), "{moved:?}");
    }

    /// A server whose `/srv` items carry ACLs (`acl_scan` answers that) and
    /// whose tar answers the `--acls` probe with `probe`.
    fn acl_host(acl_scan: &'static str, probe: i32) -> Arc<FakeCmd> {
        identifying(move |a| {
            if a[0] == "pipe" {
                return fake_scp(a);
            }
            let c = remote_cmd(a).unwrap_or_default();
            if c.contains("ls -dn --") {
                return ok(acl_scan);
            }
            if c.as_bytes() == TAR_ACLS_PROBE {
                return code(probe);
            }
            answer(c, &[], &[], "0\x000\x00")
        })
    }

    fn to_other(f: &Arc<FakeCmd>) -> Side {
        Side::Remote(Arc::new(RemoteSession::new(
            "other".into(),
            crate::remote::SshTarget {
                host: "other-host".into(),
                port: None,
                control_path: p("/tmp/hdir-1/cm-other"),
            },
            crate::remote::RemoteOs::Linux,
            crate::remote::ScpMode::Sftp,
            Arc::clone(f) as Arc<dyn crate::session::Cmd>,
        )))
    }

    #[test]
    fn acls_travel_between_two_servers_whose_tars_can_carry_them() {
        let (from, to) = (acl_host("2\n", 0), acl_host("0\n", 0));
        let s = spec(
            JobKind::Copy,
            Side::Remote(session(Arc::clone(&from))),
            &p("/srv"),
            &["a"],
            to_other(&to),
            &p("/dst"),
        );
        let r = run(&s, &mut Ctl::new());
        assert_eq!(r.outcome, OpOutcome::Done);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        let joined = from.pipe_calls()[0].join(" ");
        assert!(joined.contains("tar --acls -cf -"), "{joined}");
        assert!(joined.contains("tar --acls -xpof -"), "{joined}");
        assert!(!to.remote_cmds().iter().any(|c| c.contains("go-rwx")));
    }

    /// A Linux server whose items carry `user.*` xattrs (`scan` answers
    /// that) and whose tar can carry them when `probe` is 0.
    fn xattr_host(scan: &'static str, probe: i32) -> Arc<FakeCmd> {
        identifying(move |a| {
            if a[0] == "pipe" {
                return fake_scp(a);
            }
            let c = remote_cmd(a).unwrap_or_default();
            if c.contains("then python3 -c '") {
                return ok(scan);
            }
            if c.as_bytes() == TAR_XATTRS_PROBE {
                return code(probe);
            }
            answer(c, &[], &[], "0\x000\x00")
        })
    }

    #[test]
    fn user_xattrs_travel_between_servers_whose_tars_can_carry_them() {
        let (from, to) = (xattr_host("3\n", 0), xattr_host("0\n", 0));
        let s = spec(
            JobKind::Copy,
            Side::Remote(session(Arc::clone(&from))),
            &p("/srv"),
            &["a"],
            to_other(&to),
            &p("/dst"),
        );
        let r = run(&s, &mut Ctl::new());
        assert_eq!(r.outcome, OpOutcome::Done);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        let joined = from.pipe_calls()[0].join(" ");
        assert_eq!(
            joined.matches("--xattrs --xattrs-include=").count(),
            2,
            "{joined}"
        );
        assert!(
            joined.contains("-cf -") && joined.contains("-xpof -"),
            "{joined}"
        );
    }

    #[test]
    fn user_xattrs_that_cannot_travel_warn_a_copy_and_keep_a_moved_source() {
        for kind in [JobKind::Copy, JobKind::Move] {
            let (from, to) = (xattr_host("1\n", 0), xattr_host("0\n", 2));
            let s = spec(
                kind,
                Side::Remote(session(Arc::clone(&from))),
                &p("/srv"),
                &["a"],
                to_other(&to),
                &p("/dst"),
            );
            let r = run(&s, &mut Ctl::new());
            assert_eq!(r.outcome, OpOutcome::Done, "{kind:?}");
            assert!(
                r.warnings
                    .iter()
                    .any(|w| w.contains("user.*") && w.contains('a')),
                "{kind:?} {:?}",
                r.warnings
            );
            assert!(!from.pipe_calls()[0].join(" ").contains("--xattrs"));
            if kind == JobKind::Move {
                assert_eq!(r.partial, 1);
                assert!(
                    !from.remote_cmds().iter().any(|c| c.contains(".hdir-del.")),
                    "the source was not set aside for deleting: {:?}",
                    from.remote_cmds()
                );
            } else {
                assert_eq!(r.copied, 1);
            }
        }
    }

    #[test]
    fn a_same_server_copy_with_user_xattrs_keeps_them_with_cp() {
        let f = xattr_host("2\n", 0);
        let sess = session(Arc::clone(&f));
        let s = spec(
            JobKind::Copy,
            Side::Remote(Arc::clone(&sess)),
            &p("/srv"),
            &["a"],
            Side::Remote(sess),
            &p("/dst"),
        );
        let r = run(&s, &mut Ctl::new());
        assert_eq!(r.outcome, OpOutcome::Done, "{:?}", r.warnings);
        assert!(
            f.long_cmds()
                .iter()
                .any(|c| c.contains("cp -Rp --preserve=xattr -- ./'a'")),
            "{:?}",
            f.long_cmds()
        );
    }

    #[test]
    fn a_move_whose_acls_could_not_travel_keeps_the_source() {
        let (from, to) = (acl_host("1\n", 0), acl_host("0\n", 2));
        let s = spec(
            JobKind::Move,
            Side::Remote(session(Arc::clone(&from))),
            &p("/srv"),
            &["a"],
            to_other(&to),
            &p("/dst"),
        );
        let r = run(&s, &mut Ctl::new());
        assert_eq!(
            (r.outcome, r.partial),
            (OpOutcome::Done, 1),
            "{:?}",
            r.warnings
        );
        assert!(
            r.warnings
                .iter()
                .any(|w| w.contains("ACL을 옮길 수 없어 원본을 지우지 않음")),
            "{:?}",
            r.warnings
        );
        assert!(!from.remote_cmds().iter().any(|c| c.contains(".hdir-del.")));
    }

    /// Linux: `cp --preserve=xattr` really keeps a `user.*` attribute.
    #[cfg(target_os = "linux")]
    #[test]
    fn real_same_host_cp_keeps_user_xattrs() {
        let t = tempfile::tempdir().unwrap();
        let src = private_dir(t.path(), "src");
        let st = private_dir(t.path(), "st");
        fs::write(src.join("f"), "x").unwrap();
        if let Err(e) = crate::platform::xattr_set_path(&src.join("f"), "user.hdir", b"v") {
            assert!(
                matches!(e.raw_os_error(), Some(c) if c == libc::ENOTSUP || c == libc::EOPNOTSUPP),
                "{e}"
            );
            return;
        }
        let os = crate::testutil::local_os();
        let id = src_dir_id(&Side::Local, &src).unwrap();
        let out = sh(&cp_keep_cmd(
            &os,
            &b(&src),
            b"f",
            id.as_bytes(),
            &b(&st),
            true,
        ));
        assert!(out.status.success(), "{out:?}");
        assert_eq!(
            crate::platform::xattr_get_path(&st.join("f"), "user.hdir").unwrap(),
            Some(b"v".to_vec())
        );
    }

    #[test]
    fn a_server_that_cannot_tell_still_sends_xattrs_when_both_tars_can() {
        let (from, to) = (xattr_host("unknown\n", 0), xattr_host("0\n", 0));
        let s = spec(
            JobKind::Copy,
            Side::Remote(session(Arc::clone(&from))),
            &p("/srv"),
            &["a"],
            to_other(&to),
            &p("/dst"),
        );
        let r = run(&s, &mut Ctl::new());
        assert_eq!(r.outcome, OpOutcome::Done, "{:?}", r.warnings);
        let joined = from.pipe_calls()[0].join(" ");
        assert_eq!(
            joined.matches("--xattrs --xattrs-include=").count(),
            2,
            "{joined}"
        );
    }

    /// An ACL blob (Linux xattr form) from (tag, perm, id) entries.
    fn acl_blob(entries: &[(u16, u16, u32)]) -> Vec<u8> {
        let mut acl = 2u32.to_le_bytes().to_vec();
        for (tag, perm, id) in entries {
            acl.extend(tag.to_le_bytes());
            acl.extend(perm.to_le_bytes());
            acl.extend(id.to_le_bytes());
        }
        acl
    }

    // user::rw- user:65534:r-- group::r-- mask::r-- other::---
    const SHARED: [(u16, u16, u32); 5] = [
        (1, 6, u32::MAX),
        (2, 4, 65534),
        (4, 4, u32::MAX),
        (0x10, 4, u32::MAX),
        (0x20, 0, u32::MAX),
    ];

    #[test]
    fn an_acls_owning_group_entry_is_capped_at_other() {
        let mut want = SHARED;
        want[2].1 = 0; // group:: only; the named user and the mask stay
        assert_eq!(cap_acl_group(&acl_blob(&SHARED)), Some(acl_blob(&want)));
        let open = [(1, 6, u32::MAX), (4, 4, u32::MAX), (0x20, 4, u32::MAX)];
        assert_eq!(cap_acl_group(&acl_blob(&open)), Some(acl_blob(&open)));
        assert_eq!(cap_acl_group(b"\x02\0\0\0\x01"), None, "torn");
        assert_eq!(cap_acl_group(&acl_blob(&[(1, 6, 0)])), None, "no other::");
    }

    /// Linux: with ACLs kept, an entry with one keeps its mode (the mask,
    /// which named users depend on) and only its `group::` is capped; one
    /// without has its mode capped. Through python3 and in Rust alike.
    #[cfg(target_os = "linux")]
    #[test]
    fn real_kept_acls_keep_their_mask_and_cap_the_owning_group() {
        use std::os::unix::fs::PermissionsExt;
        const N: &str = "system.posix_acl_access";
        const DEF: &str = "system.posix_acl_default";
        let python = sh(b"command -v python3").status.success();
        let t = tempfile::tempdir().unwrap();
        let d = private_dir(t.path(), "d");
        let (with, plain, sub) = (d.join("with acl"), d.join("plain"), d.join("sub"));
        let reset = || {
            for f in [&with, &plain] {
                fs::write(f, "x").unwrap();
                fs::set_permissions(f, fs::Permissions::from_mode(0o640)).unwrap();
            }
            let _ = fs::remove_dir_all(&sub);
            fs::create_dir(&sub).unwrap();
            fs::set_permissions(&sub, fs::Permissions::from_mode(0o750)).unwrap();
            crate::platform::xattr_set_path(&with, N, &acl_blob(&SHARED))?;
            crate::platform::xattr_set_path(&sub, DEF, &acl_blob(&SHARED))
        };
        if let Err(e) = reset() {
            // only a filesystem without ACLs skips
            assert!(
                matches!(e.raw_os_error(), Some(c) if c == libc::ENOTSUP || c == libc::EOPNOTSUPP),
                "{e}"
            );
            return;
        }
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let mut want = SHARED;
        want[2].1 = 0;
        let check = || {
            assert_eq!((mode(&with), mode(&plain)), (0o640, 0o600));
            let got = crate::platform::xattr_get_path(&with, N).unwrap().unwrap();
            assert_eq!(got, acl_blob(&want));
            // a received folder hands the capped group:: on to what is made
            // in it later
            assert_eq!(mode(&sub), 0o700);
            let def = crate::platform::xattr_get_path(&sub, DEF).unwrap().unwrap();
            assert_eq!(def, acl_blob(&want));
            let later = sub.join("later");
            fs::write(&later, "y").unwrap();
            let inherited = crate::platform::xattr_get_path(&later, N).unwrap().unwrap();
            let group = (4..inherited.len())
                .step_by(8)
                .find(|&i| inherited[i..i + 2] == [4, 0])
                .map(|i| inherited[i + 2]);
            assert_eq!(group, Some(0), "{inherited:?}");
        };
        if python {
            let out = sh(&cat(&[
                b"cd -- ",
                &sh_quote(&b(&d)),
                b" && ",
                &tidy_received_acls(),
            ]));
            assert!(out.status.success(), "{out:?}");
            check();
            reset().unwrap();
        }
        tidy_received(&d, true).unwrap();
        check();
    }

    #[test]
    fn xattr_options_scan_answers_and_plans() {
        assert_eq!(tar_word(TarMeta::NONE), b"tar");
        assert_eq!(tar_word(TarMeta::ACLS), b"tar --acls");
        let both = TarMeta {
            acls: true,
            xattrs: true,
            ..TarMeta::NONE
        };
        assert_eq!(
            tar_word(both),
            b"tar --acls --xattrs --xattrs-include='user.*'"
        );
        let x = TarMeta {
            acls: false,
            xattrs: true,
            ..TarMeta::NONE
        };
        assert_eq!(
            local_tar_in(Path::new("/st"), x),
            [
                "tar",
                "--xattrs",
                "--xattrs-include=user.*",
                "-xpof",
                "-",
                "-C",
                "/st"
            ]
            .map(OsString::from)
        );
        assert!(tar_in_cmd(b"/st", x).starts_with(b"cd -- '/st' || exit 1; tar --xattrs"));
        // with ACLs kept, entries that have one are not capped
        let acl_in = String::from_utf8(tar_in_cmd(b"/st", TarMeta::ACLS)).unwrap();
        assert!(acl_in.contains("system.posix_acl_access"), "{acl_in}");
        assert!(acl_in.contains("system.posix_acl_default"), "{acl_in}");
        let plain_in = String::from_utf8(tar_in_cmd(b"/st", TarMeta::NONE)).unwrap();
        assert!(!plain_in.contains("python3"), "{plain_in}");
        assert!(
            !String::from_utf8_lossy(ACL_CAP_PY).contains('\''),
            "no single quotes"
        );
        assert_eq!(xattr_plan(false, false, false), XattrPlan::None);
        assert_eq!(xattr_plan(true, true, true), XattrPlan::Keep);
        assert_eq!(xattr_plan(true, true, false), XattrPlan::Lost);
        assert_eq!(parse_user_xattr_scan(Some(0), b"0\n"), Some(false));
        assert_eq!(parse_user_xattr_scan(Some(0), b"4\n"), Some(true));
        assert_eq!(parse_user_xattr_scan(Some(0), b"unknown\n"), None);
        assert_eq!(parse_user_xattr_scan(Some(1), b""), Some(true), "failed");
        assert_eq!(parse_user_xattr_scan(Some(0), b"junk"), Some(true));
        // the names are arguments, quoted
        let c = String::from_utf8(user_xattr_scan_cmd(b"/s it's", b"-a")).unwrap();
        assert!(c.starts_with("cd -- '/s it'\\''s' || exit 1; "), "{c}");
        assert!(c.contains("' ./'-a'; elif"), "{c}");
        assert!(c.contains("getfattr -R -P -m '^user\\.' -- ./'-a'"), "{c}");
    }

    /// Linux: the scan finds a `user.*` attribute, and the tar commands
    /// really carry it.
    #[cfg(target_os = "linux")]
    #[test]
    fn real_user_xattrs_are_found_and_carried() {
        let t = tempfile::tempdir().unwrap();
        let src = private_dir(t.path(), "src");
        fs::create_dir(src.join("d")).unwrap();
        fs::write(src.join("d/f"), "x").unwrap();
        let count = |name: &[u8]| {
            let out = sh(&user_xattr_scan_cmd(&b(&src), name));
            parse_user_xattr_scan(out.status.code(), &out.stdout)
        };
        let python = sh(b"command -v python3").status.success();
        let check = |want: bool| {
            let got = count(b"d");
            if python {
                assert_eq!(got, Some(want));
            } else {
                assert_ne!(got, Some(!want));
            }
        };
        check(false);
        if let Err(e) = crate::platform::xattr_set_path(&src.join("d/f"), "user.hdir", b"v") {
            assert!(
                matches!(e.raw_os_error(), Some(c) if c == libc::ENOTSUP || c == libc::EOPNOTSUPP),
                "{e}"
            );
            return;
        }
        check(true);
        if !sh(TAR_XATTRS_PROBE).status.success() {
            return; // this tar cannot carry them
        }
        let meta = TarMeta {
            acls: false,
            xattrs: true,
            ..TarMeta::NONE
        };
        let stage = private_dir(t.path(), "in");
        let to: Vec<OsString> = vec!["sh".into(), "-c".into(), {
            use std::os::unix::ffi::OsStrExt;
            std::ffi::OsStr::from_bytes(&tar_in_cmd(&b(&stage), meta)).to_os_string()
        }];
        let (oa, ob) = crate::session::run_pipe_cancellable(
            &local_tar_out(
                &src,
                std::ffi::OsStr::new("d"),
                &src_dir_id(&Side::Local, &src).unwrap(),
                meta,
            ),
            &to,
            std::time::Duration::from_secs(30),
            &AtomicBool::new(false),
        );
        assert_eq!((oa.code, ob.code), (Some(0), Some(0)), "{oa:?} {ob:?}");
        assert_eq!(
            crate::platform::xattr_get_path(&stage.join("d/f"), "user.hdir").unwrap(),
            Some(b"v".to_vec())
        );
    }

    /// Linux: with no python3 on the PATH the scan falls back to getfattr,
    /// which finds an attribute, finds none, and counts a walk that fails;
    /// with neither the server cannot tell. Needs getfattr (package `attr`)
    /// for all but the last case.
    #[cfg(target_os = "linux")]
    #[test]
    fn real_user_xattr_scan_through_getfattr() {
        use std::os::unix::fs::symlink;
        let which = |tool: &str| {
            let out = sh(format!("command -v {tool}").as_bytes());
            out.status
                .success()
                .then(|| PathBuf::from(String::from_utf8(out.stdout).unwrap().trim()))
        };
        let t = tempfile::tempdir().unwrap();
        let src = private_dir(t.path(), "src");
        fs::create_dir(src.join("d")).unwrap();
        fs::write(src.join("d/f"), "x").unwrap();
        // a PATH with only the tools the getfattr branch needs: no python3
        let bin = private_dir(t.path(), "bin");
        let bare = private_dir(t.path(), "bare");
        symlink(which("grep").unwrap(), bin.join("grep")).unwrap();
        symlink(which("grep").unwrap(), bare.join("grep")).unwrap();
        let count = |path: &Path, name: &[u8]| {
            use std::os::unix::ffi::OsStrExt;
            let out = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(std::ffi::OsStr::from_bytes(&user_xattr_scan_cmd(
                    &b(&src),
                    name,
                )))
                .env("PATH", path)
                .output()
                .unwrap();
            parse_user_xattr_scan(out.status.code(), &out.stdout)
        };
        assert_eq!(count(&bare, b"d"), None, "neither python3 nor getfattr");
        let Some(getfattr) = which("getfattr") else {
            eprintln!("getfattr is not installed (package attr): its branch was not run");
            return;
        };
        symlink(getfattr, bin.join("getfattr")).unwrap();
        assert_eq!(count(&bin, b"d"), Some(false), "no attribute");
        assert_eq!(count(&bin, b"missing"), Some(true), "a walk that fails");
        if let Err(e) = crate::platform::xattr_set_path(&src.join("d/f"), "user.hdir", b"v") {
            assert!(
                matches!(e.raw_os_error(), Some(c) if c == libc::ENOTSUP || c == libc::EOPNOTSUPP),
                "{e}"
            );
            eprintln!("this file system has no user.* attributes: not checked with one");
            return;
        }
        assert_eq!(count(&bin, b"d"), Some(true), "an attribute");
    }

    #[test]
    fn the_first_item_shut_off_from_others_is_found() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir_all(t.path().join("top/a/deep")).unwrap();
        fs::write(t.path().join("top/a/deep/f"), "x").unwrap();
        fs::write(t.path().join("top/b"), "x").unwrap();
        fs::write(t.path().join("one"), "x").unwrap();
        let no = AtomicBool::new(false);
        let find = |name: &str, shut: &[&str], cancel: &AtomicBool| {
            let shut: Vec<PathBuf> = shut.iter().map(|p| t.path().join(p)).collect();
            first_closed_off(
                t.path(),
                name.as_ref(),
                &|p| shut.iter().any(|s| s == p),
                &mut |_| !cancel.load(Ordering::Relaxed),
            )
        };
        assert_eq!(find("top", &[], &no), None);
        assert_eq!(find("top", &["top"], &no), Some(PathBuf::from("top")));
        let deep = find("top", &["top/a/deep/f"], &no);
        assert_eq!(
            deep,
            Some(Path::new("top").join("a").join("deep").join("f"))
        );
        assert_eq!(find("one", &["one"], &no), Some(PathBuf::from("one")));
        assert_eq!(find("one", &["top"], &no), None, "only the item sent");
        assert_eq!(find("missing", &[], &no), None);
        assert_eq!(find("top", &["top/b"], &AtomicBool::new(true)), None, "Esc");
        // every entry passes by the progress hook, until it says stop
        let mut seen = Vec::new();
        let r = first_closed_off(t.path(), "top".as_ref(), &|_| false, &mut |p| {
            seen.push(p.strip_prefix(t.path()).unwrap().to_path_buf());
            seen.len() < 3
        });
        assert_eq!((r, seen.len()), (None, 3), "{seen:?}");
        assert_eq!(seen[0], Path::new("top"));
        // a big folder is asked about again while it is listed
        let big = t.path().join("big");
        fs::create_dir(&big).unwrap();
        for i in 0..1100 {
            fs::write(big.join(i.to_string()), "").unwrap();
        }
        let mut asked = 0;
        let r = first_closed_off(t.path(), "big".as_ref(), &|_| false, &mut |_| {
            asked += 1;
            asked < 2
        });
        assert_eq!((r, asked), (None, 2), "stopped inside the listing");
    }

    #[test]
    fn progress_is_shown_at_most_once_per_gap() {
        use std::time::{Duration, Instant};
        let mut e = Every::new(Duration::from_millis(100));
        let t0 = Instant::now();
        assert!(e.due(t0), "the first time");
        assert!(!e.due(t0 + Duration::from_millis(50)));
        assert!(e.due(t0 + Duration::from_millis(100)));
        assert!(!e.due(t0 + Duration::from_millis(150)));
        assert!(e.due(t0 + Duration::from_millis(250)));
        let w = closed_off_warning(Path::new("top/b"));
        assert!(w.contains("top/b"), "{w}");
    }

    /// A link is neither followed nor looked at: what it points to is not
    /// sent.
    #[cfg(unix)]
    #[test]
    fn a_link_is_not_followed_when_looking_for_shut_items() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir_all(t.path().join("top")).unwrap();
        fs::create_dir_all(t.path().join("out")).unwrap();
        fs::write(t.path().join("out/f"), "x").unwrap();
        std::os::unix::fs::symlink(t.path().join("out"), t.path().join("top/ln")).unwrap();
        let seen = std::sync::Mutex::new(Vec::new());
        let r = first_closed_off(
            t.path(),
            "top".as_ref(),
            &|p| {
                seen.lock().unwrap().push(p.to_path_buf());
                p.starts_with(t.path().join("out")) || p.ends_with("ln")
            },
            &mut |_| true,
        );
        assert_eq!(r, None, "{:?}", seen.lock().unwrap());
    }

    #[test]
    fn each_server_is_asked_about_tar_acls_once_per_connection() {
        let (from, to) = (acl_host("1\n", 0), acl_host("0\n", 0));
        let s = spec(
            JobKind::Copy,
            Side::Remote(session(Arc::clone(&from))),
            &p("/srv"),
            &["a", "b"],
            to_other(&to),
            &p("/dst"),
        );
        assert_eq!(run(&s, &mut Ctl::new()).outcome, OpOutcome::Done);
        let probe = String::from_utf8(TAR_ACLS_PROBE.to_vec()).unwrap();
        for f in [&from, &to] {
            let n = f.remote_cmds().iter().filter(|c| **c == probe).count();
            assert_eq!(n, 1, "{:?}", f.remote_cmds());
        }
    }

    #[test]
    fn without_acl_support_on_the_receiver_the_copy_is_made_private() {
        let (from, to) = (acl_host("1\n", 0), acl_host("0\n", 2));
        let s = spec(
            JobKind::Copy,
            Side::Remote(session(Arc::clone(&from))),
            &p("/srv"),
            &["a"],
            to_other(&to),
            &p("/dst"),
        );
        let r = run(&s, &mut Ctl::new());
        assert_eq!(r.outcome, OpOutcome::Done);
        let joined = from.pipe_calls()[0].join(" ");
        assert!(!joined.contains("--acls"), "{joined}");
        let restrict = String::from_utf8(restrict_cmd(STAGE.as_bytes(), b"a")).unwrap();
        assert!(
            to.remote_cmds().contains(&restrict),
            "{:?}",
            to.remote_cmds()
        );
        assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
        assert!(r.warnings[0].contains("ACL"), "{:?}", r.warnings);
    }

    /// A receiver whose tar carries ACLs but that has no python3 cannot cap
    /// the received ACLs (a folder's default ACL above all): they are not
    /// sent, and the copy is made private, as without ACL support.
    #[test]
    fn a_receiver_that_cannot_tidy_acls_gets_a_private_copy() {
        let from = acl_host("1\n", 0);
        let to = identifying(|a| {
            let c = remote_cmd(a).unwrap_or_default();
            if c.as_bytes() == ACL_TIDY_PROBE {
                return code(1);
            }
            if c.as_bytes() == TAR_ACLS_PROBE {
                return code(0);
            }
            answer(c, &[], &[], "0\x000\x00")
        });
        let s = spec(
            JobKind::Copy,
            Side::Remote(session(Arc::clone(&from))),
            &p("/srv"),
            &["a", "b"],
            to_other(&to),
            &p("/dst"),
        );
        let r = run(&s, &mut Ctl::new());
        assert_eq!(r.outcome, OpOutcome::Done);
        let joined = from.pipe_calls()[0].join(" ");
        assert!(!joined.contains("--acls"), "{joined}");
        assert!(
            r.warnings.iter().any(|w| w.contains("ACL")),
            "{:?}",
            r.warnings
        );
        let probe = String::from_utf8(ACL_TIDY_PROBE.to_vec()).unwrap();
        let asked = to.remote_cmds().iter().filter(|c| **c == probe).count();
        assert_eq!(asked, 1, "asked once per connection");
        // and should python3 be gone by the time it unpacks, it stops
        // rather than leave the ACLs as they came
        let tidy = String::from_utf8(tidy_received_acls()).unwrap();
        assert!(tidy.ends_with("else exit 1; fi"), "{tidy}");
    }

    #[test]
    fn a_copy_that_cannot_be_made_private_is_never_placed_or_moved() {
        for kind in [JobKind::Copy, JobKind::Move] {
            let from = acl_host("1\n", 0);
            let to = identifying(|a| {
                let c = remote_cmd(a).unwrap_or_default();
                if c.contains("chmod go-rwx") {
                    return code(1);
                }
                if c.as_bytes() == TAR_ACLS_PROBE {
                    return code(2);
                }
                answer(c, &[], &[], "0\x000\x00")
            });
            let s = spec(
                kind,
                Side::Remote(session(Arc::clone(&from))),
                &p("/srv"),
                &["a"],
                to_other(&to),
                &p("/dst"),
            );
            let r = run(&s, &mut Ctl::new());
            assert!(
                matches!(&r.outcome, OpOutcome::Failed(m) if m.contains("ACL")),
                "{kind:?} {:?}",
                r.outcome
            );
            let cmds = to.remote_cmds();
            assert!(
                !cmds.iter().any(|c| c.ends_with("|| exit 46")),
                "never placed: {cmds:?}"
            );
            let unstage = String::from_utf8(unstage_cmd(STAGE.as_bytes())).unwrap();
            assert!(cmds.contains(&unstage), "stage dropped: {cmds:?}");
            assert!(
                !from.remote_cmds().iter().any(|c| c.contains(".hdir-del.")),
                "{kind:?}: source kept: {:?}",
                from.remote_cmds()
            );
        }
    }

    #[test]
    fn a_source_without_acls_or_a_failed_scan() {
        // none: plain tar, no probes
        let (from, to) = (acl_host("0\n", 0), acl_host("0\n", 0));
        let s = spec(
            JobKind::Copy,
            Side::Remote(session(Arc::clone(&from))),
            &p("/srv"),
            &["a"],
            to_other(&to),
            &p("/dst"),
        );
        let r = run(&s, &mut Ctl::new());
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert!(!from.pipe_calls()[0].join(" ").contains("--acls"));
        let probe = String::from_utf8(TAR_ACLS_PROBE.to_vec()).unwrap();
        assert!(!to.remote_cmds().contains(&probe));
        // a scan that answers nonsense counts as ACLs present
        let (from, to) = (acl_host("", 0), acl_host("0\n", 0));
        let s = spec(
            JobKind::Copy,
            Side::Remote(session(Arc::clone(&from))),
            &p("/srv"),
            &["a"],
            to_other(&to),
            &p("/dst"),
        );
        run(&s, &mut Ctl::new());
        assert!(from.pipe_calls()[0].join(" ").contains("tar --acls"));
    }

    #[cfg(unix)]
    #[test]
    fn a_download_with_acls_is_kept_or_made_private_by_the_local_tar() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let from = acl_host("1\n", 0);
        let s = spec(
            JobKind::Copy,
            Side::Remote(session(Arc::clone(&from))),
            &p("/srv"),
            &["a"],
            Side::Local,
            t.path(),
        );
        let r = run(&s, &mut Ctl::new());
        assert_eq!(r.outcome, OpOutcome::Done);
        let joined = from.pipe_calls()[0].join(" ");
        let mode = fs::metadata(t.path().join("a"))
            .unwrap()
            .permissions()
            .mode();
        if tar_acls_ok(None) {
            assert!(joined.contains("tar --acls -cf -"), "{joined}");
            assert!(joined.contains("--acls -xpof"), "{joined}");
            assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        } else {
            assert!(!joined.contains("--acls"), "{joined}");
            assert_eq!(mode & 0o077, 0, "{mode:o}");
            assert!(r.warnings[0].contains("ACL"), "{:?}", r.warnings);
        }
    }

    #[test]
    fn two_servers_stream_through_their_own_masters_into_the_stage() {
        let fs_ = host(&[], &[], "0\x000\x00");
        let fd = host(&[], &[], "");
        let dst = RemoteSession::new(
            "other".into(),
            crate::remote::SshTarget {
                host: "other-host".into(),
                port: None,
                control_path: p("/tmp/hdir-1/cm-other"),
            },
            crate::remote::RemoteOs::Linux,
            crate::remote::ScpMode::Sftp,
            Arc::clone(&fd) as Arc<dyn crate::session::Cmd>,
        );
        let s = spec(
            JobKind::Copy,
            Side::Remote(session(Arc::clone(&fs_))),
            &p("/srv"),
            &["a"],
            Side::Remote(Arc::new(dst)),
            &p("/dst"),
        );
        assert_eq!(run(&s, &mut Ctl::new()).outcome, OpOutcome::Done);
        let calls = fs_.pipe_calls();
        // each end goes through its own session's master
        let joined = calls[0].join(" ");
        assert!(
            joined.contains("ControlPath=/tmp/hdir-1/cm-%C -o BatchMode=yes"),
            "{joined}"
        );
        assert!(
            joined.contains("ControlPath=/tmp/hdir-1/cm-other"),
            "{joined}"
        );
        assert_eq!(
            scp_pairs(&fs_),
            vec![("prod-web:/srv/a".into(), format!("other-host:{STAGE}"))]
        );
        let from = format!("{STAGE}/a");
        let place = String::from_utf8(place_cmd(
            &RemoteOs::Linux,
            from.as_bytes(),
            b"/dst/a",
            STAGE.as_bytes(),
            false,
        ));
        let place = place.unwrap();
        assert!(fd.remote_cmds().contains(&place));
    }

    #[test]
    fn a_missing_destination_folder_fails_before_anything_runs() {
        let f = identifying(|_| code(NOT_THERE));
        let t = tempfile::tempdir().unwrap();
        let s = spec(
            JobKind::Copy,
            Side::Local,
            t.path(),
            &["a"],
            Side::Remote(session(Arc::clone(&f))),
            &p("/nope"),
        );
        let r = run(&s, &mut Ctl::new());
        assert_eq!(r.outcome, OpOutcome::Failed("대상 폴더 없음".into()));
        assert_eq!(f.log.lock().unwrap().len(), 1);
    }

    #[test]
    fn the_same_folder_or_a_folder_into_itself_is_refused_on_one_host() {
        let f = host(&[], &[], "");
        let sess = session(Arc::clone(&f));
        let one = |dest: &str| {
            let s = spec(
                JobKind::Move,
                Side::Remote(Arc::clone(&sess)),
                &p("/srv"),
                &["d"],
                Side::Remote(Arc::clone(&sess)),
                &p(dest),
            );
            run(&s, &mut Ctl::new()).outcome
        };
        assert!(matches!(one("/srv"), OpOutcome::Failed(m) if m.contains("같은 폴더")));
        assert!(matches!(one("/srv/d/sub"), OpOutcome::Failed(m) if m.contains("그 안으로")));
        assert!(
            f.log.lock().unwrap().is_empty(),
            "refused before any command"
        );
        assert_eq!(one("/srv/dd"), OpOutcome::Done);
    }

    #[test]
    fn a_stage_reply_outside_the_destination_is_never_used() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("a"), "x").unwrap();
        let f = identifying(|a| {
            if a[0] == "pipe" {
                return ok("");
            }
            let c = remote_cmd(a).unwrap_or_default();
            if c.contains("mktemp -d") {
                return ok("/etc\0");
            }
            answer(c, &[], &[], "")
        });
        let s = spec(
            JobKind::Copy,
            Side::Local,
            t.path(),
            &["a"],
            Side::Remote(session(Arc::clone(&f))),
            &p("/dst"),
        );
        let r = run(&s, &mut Ctl::new());
        assert_eq!(
            r.outcome,
            OpOutcome::Failed("a: 임시 폴더 경로를 알 수 없음".into())
        );
        assert!(f.pipe_calls().is_empty());
        assert!(!f.remote_cmds().iter().any(|c| c.contains("rm -rf")));
    }

    #[test]
    fn a_failed_scp_stops_the_job_and_removes_the_stage() {
        let t = tempfile::tempdir().unwrap();
        let f = identifying(|a| {
            if a[0] == "pipe" {
                return fail(1, "scp: /dst/a: Permission denied\n");
            }
            answer(remote_cmd(a).unwrap_or_default(), &[], &[], "")
        });
        let s = spec(
            JobKind::Move,
            Side::Local,
            t.path(),
            &["a", "b"],
            Side::Remote(session(Arc::clone(&f))),
            &p("/dst"),
        );
        let r = run(&s, &mut Ctl::new());
        assert_eq!(
            r.outcome,
            OpOutcome::Failed("a: scp: /dst/a: Permission denied".into())
        );
        assert_eq!((f.pipe_calls().len(), r.copied), (1, 0));
        let unstage = String::from_utf8(unstage_cmd(STAGE.as_bytes())).unwrap();
        assert_eq!(f.remote_cmds().last(), Some(&unstage));
    }

    #[test]
    fn a_dropped_connection_is_reported_as_such() {
        let t = tempfile::tempdir().unwrap();
        let f = identifying(|a| {
            if a[0] == "pipe" {
                return code(255);
            }
            answer(remote_cmd(a).unwrap_or_default(), &[], &[], "")
        });
        let sess = session(Arc::clone(&f));
        let s = spec(
            JobKind::Copy,
            Side::Local,
            t.path(),
            &["a"],
            Side::Remote(Arc::clone(&sess)),
            &p("/dst"),
        );
        let r = run(&s, &mut Ctl::new());
        assert!(
            matches!(&r.outcome, OpOutcome::Failed(m) if m.contains("연결 끊김")),
            "{:?}",
            r.outcome
        );
        assert!(!sess.is_alive());
    }

    #[test]
    fn a_cancel_after_one_item_stops_before_the_next() {
        let t = tempfile::tempdir().unwrap();
        let c = Ctl::new();
        let flag = Arc::clone(&c.cancel);
        let f = identifying(move |a| {
            if a[0] == "pipe" {
                flag.store(true, Ordering::SeqCst); // Esc right after it finished
                return ok("");
            }
            answer(remote_cmd(a).unwrap_or_default(), &[], &[], "")
        });
        let s = spec(
            JobKind::Copy,
            Side::Local,
            t.path(),
            &["a", "b"],
            Side::Remote(session(Arc::clone(&f))),
            &p("/dst"),
        );
        let mut c = c;
        let r = run(&s, &mut c);
        assert_eq!((r.outcome, r.copied), (OpOutcome::Cancelled, 1));
        assert!(r.warnings.is_empty());
    }

    /// Remote `[ -L` answers: missing until the item was placed, then a file.
    fn appears_after_scp() -> Arc<FakeCmd> {
        let sent = Arc::new(AtomicBool::new(false));
        identifying(move |a| {
            if a[0] == "pipe" {
                return fake_scp(a);
            }
            let c = remote_cmd(a).unwrap_or_default();
            if c.as_bytes() == TAR_XATTRS_PROBE {
                return code(2); // a tar without --xattrs
            }
            if c.ends_with("|| exit 46") {
                sent.store(true, Ordering::SeqCst); // in place only now
                return code(0);
            }
            if c.starts_with("if [ -L '") && !c.ends_with("|| exit 46") {
                return code(if sent.load(Ordering::SeqCst) {
                    IS_OTHER
                } else {
                    NOT_THERE
                });
            }
            answer(c, &[], &[], "")
        })
    }

    #[test]
    fn moving_up_trashes_the_local_source_only_after_the_copy_is_in_place() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("a"), "x").unwrap();
        let f = appears_after_scp();
        let trash = Arc::new(FakeTrash::new());
        let mut s = spec(
            JobKind::Move,
            Side::Local,
            t.path(),
            &["a"],
            Side::Remote(session(Arc::clone(&f))),
            &p("/dst"),
        );
        s.trash = Arc::clone(&trash) as Arc<dyn TrashBackend>;
        let r = run(&s, &mut Ctl::new());
        assert_eq!((r.outcome, r.copied), (OpOutcome::Done, 1));
        assert_eq!(*trash.trashed.lock().unwrap(), vec![t.path().join("a")]);
        assert!(r.moved.is_empty(), "remote moves are not undoable");
    }

    /// The Finder does not answer and the user cancels (HDIR-410).
    #[test]
    fn moving_up_keeps_the_source_that_the_finder_was_not_waited_for() {
        /// Asks until it is cancelled, or cut off.
        struct Silent(AtomicBool, bool);
        impl TrashBackend for Silent {
            fn delete(&self, _: &[PathBuf]) -> Vec<(PathBuf, Result<(), String>)> {
                panic!("nobody could cancel this")
            }
            fn delete_watched(
                &self,
                paths: &[PathBuf],
                _: &mut crate::recycle::Load,
                watch: &crate::trash::Watch,
            ) -> Vec<(PathBuf, Result<(), String>)> {
                // (the user's part of it)
                match self.1 {
                    true => watch.cut(),
                    false => watch.cancel(),
                }
                self.0.store(watch.cancelled(), Ordering::SeqCst);
                let why = crate::trash::finder_cancelled_msg();
                paths.iter().map(|p| (p.clone(), Err(why.into()))).collect()
            }
            fn list(&self) -> Result<Vec<crate::trash::TrashEntry>, String> {
                Ok(Vec::new())
            }
            fn restore(&self, _: &[crate::trash::TrashEntry]) -> crate::trash::RestoreResult {
                unreachable!()
            }
            fn purge(&self, _: &[crate::trash::TrashEntry]) -> Result<(), String> {
                unreachable!()
            }
            fn open_os_trash(&self) -> Result<(), String> {
                unreachable!()
            }
            fn supports_view(&self) -> bool {
                false
            }
        }
        for cut in [true, false] {
            let t = tempfile::tempdir().unwrap();
            fs::write(t.path().join("a"), "x").unwrap();
            let trash = Arc::new(Silent(AtomicBool::new(false), cut));
            let mut s = spec(
                JobKind::Move,
                Side::Local,
                t.path(),
                &["a"],
                Side::Remote(session(appears_after_scp())),
                &p("/dst"),
            );
            s.trash = Arc::clone(&trash) as Arc<dyn TrashBackend>;
            let mut ctl = Ctl::new();
            let r = run(&s, &mut ctl);
            assert!(trash.0.load(Ordering::SeqCst) && ctl.finder.cancelled());
            assert_eq!((r.copied, r.partial), (0, 1));
            assert!(t.path().join("a").exists());
            let told = r.warnings.join(" ");
            let kept = told.contains("a: 복사는 끝났고 원본은 그대로 둠 (취소함)");
            assert!(kept, "{told}");
            // (only one that was cut off has left a box)
            let boxed = told.contains(crate::trash::finder_box_msg());
            assert_eq!(boxed, cut, "{told}");
        }
    }

    /// tar to a server drops resource forks, Finder data (macOS) and `user.*`
    /// attributes (Linux), so a source carrying them is kept, with a warning.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn moving_up_keeps_a_source_whose_xattrs_cannot_travel() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("a"), "x").unwrap();
        let attr = if cfg!(target_os = "macos") {
            "com.apple.ResourceFork"
        } else {
            "user.hdir"
        };
        // only a filesystem without xattrs skips; any other error fails
        if let Err(e) = crate::platform::xattr_set_path(&t.path().join("a"), attr, b"f") {
            assert!(
                matches!(e.raw_os_error(), Some(c) if c == libc::ENOTSUP || c == libc::EOPNOTSUPP),
                "{e}"
            );
            eprintln!("no xattrs here, skipped");
            return;
        }
        let f = appears_after_scp();
        let trash = Arc::new(FakeTrash::new());
        let mut s = spec(
            JobKind::Move,
            Side::Local,
            t.path(),
            &["a"],
            Side::Remote(session(Arc::clone(&f))),
            &p("/dst"),
        );
        s.trash = Arc::clone(&trash) as Arc<dyn TrashBackend>;
        let r = run(&s, &mut Ctl::new());
        assert!(trash.trashed.lock().unwrap().is_empty(), "source kept");
        assert!(
            r.warnings
                .iter()
                .any(|w| w.contains("원본을 지우지 않음") && w.contains('a')),
            "{:?}",
            r.warnings
        );
        assert!(t.path().join("a").exists());
    }

    #[test]
    fn real_private_entries_are_listed() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let top = t.path().join("d it's");
        let mode = |p: &Path, m: u32| {
            fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();
        };
        for (d, m) in [
            ("", 0o755),
            ("shut", 0o700),
            ("by-name", 0o711),
            ("open", 0o755),
        ] {
            fs::create_dir(top.join(d)).unwrap();
            mode(&top.join(d), m);
        }
        for (f, m) in [
            ("pub", 0o644),
            ("key\nline", 0o600),
            ("group", 0o640),
            ("open/key", 0o600),
            ("shut/in", 0o600), // covered by its folder
        ] {
            fs::write(top.join(f), "x").unwrap();
            mode(&top.join(f), m);
        }
        std::os::unix::fs::symlink("nowhere", top.join("ln")).unwrap();
        let os = crate::testutil::local_os();
        let id = src_dir_id(&Side::Local, t.path()).unwrap();
        let list = |name: &str| {
            let out = sh(&private_scan_cmd(
                &os,
                &b(t.path()),
                name.as_bytes(),
                id.as_bytes(),
            ));
            assert!(out.status.success(), "{out:?}");
            let mut v = parse_private(&out.stdout, &name.into()).unwrap();
            v.sort();
            v
        };
        let mut want: Vec<PathBuf> = ["shut", "by-name", "key\nline", "group", "open/key"]
            .iter()
            .map(|p| Path::new("d it's").join(p))
            .collect();
        want.sort();
        assert_eq!(list("d it's"), want);
        mode(&top, 0o700);
        assert_eq!(list("d it's"), [PathBuf::from("d it's")], "the item itself");
        fs::write(t.path().join("f"), "x").unwrap();
        mode(&t.path().join("f"), 0o644);
        assert!(list("f").is_empty());
        let gone = sh(&private_scan_cmd(&os, &b(t.path()), b"gone", id.as_bytes()));
        assert!(!gone.status.success());
        let moved = sh(&private_scan_cmd(&os, &b(t.path()), b"f", b"1:1"));
        assert_eq!(moved.status.code(), Some(SRC_MOVED), "another folder");
    }

    #[test]
    fn a_private_listing_that_makes_no_sense_is_refused() {
        let a = OsString::from("a");
        assert_eq!(parse_private(b"", &a), Some(vec![]));
        assert_eq!(parse_private(b"./a/b\0", &a), Some(vec!["a/b".into()]));
        for bad in [
            &b"./a"[..],
            b"a\0",
            b"./b\0",
            b"./a/../b\0",
            b"./a//b\0",
            b"\0",
        ] {
            assert_eq!(parse_private(bad, &a), None, "{bad:?}");
        }
    }

    #[test]
    fn mac_scan_and_plain_tar_commands() {
        let c = String::from_utf8(mac_xattr_scan_cmd(b"/s it's", b"-a")).unwrap();
        assert!(
            c.starts_with("cd -- '/s it'\\''s' || exit 1; { find ./'-a' -exec /bin/ls -ld@ --"),
            "{c}"
        );
        assert!(c.contains("com.apple.provenance"), "{c}");
        let meta = TarMeta {
            no_mac: true,
            ..TarMeta::NONE
        };
        let out = String::from_utf8(tar_out_cmd(&RemoteOs::Bsd, b"/s", b"a", b"5:6", meta));
        let out = out.unwrap();
        assert!(out.ends_with(&format!("exit 51; {CLEAN_TAR}'a'")), "{out}");
    }

    /// The scan counts what a user made, the stream to another system has no
    /// `._` files, and the one to a Mac carries everything.
    #[cfg(target_os = "macos")]
    #[test]
    fn real_mac_xattrs_are_counted_carried_or_left_out() {
        let t = tempfile::tempdir().unwrap();
        let src = private_dir(t.path(), "src");
        let d = src.join("d 한글's");
        fs::create_dir(&d).unwrap();
        for f in ["tag", "fork", "plain", "new\nline"] {
            fs::write(d.join(f), "x").unwrap();
        }
        std::os::unix::fs::symlink("tag", d.join("ln")).unwrap();
        let name = b(Path::new("d 한글's"));
        let scan = |dir: &Path| {
            let out = sh(&mac_xattr_scan_cmd(&b(dir), &name));
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        };
        let set = |p: &Path, n: &str| crate::platform::xattr_set_path(p, n, b"v").unwrap();
        set(&d.join("plain"), "com.apple.quarantine");
        assert_eq!(scan(&src), "0 0", "what macOS adds itself does not count");
        set(&d, "user.folder");
        set(&d.join("tag"), "com.apple.metadata:_kMDItemUserTags");
        set(&d.join("tag"), "name with spaces");
        set(&d.join("fork"), "com.apple.ResourceFork");
        // a link's own, not its target's
        let link = sh(&cat(&[
            b"/usr/bin/xattr -s -w on.link v ",
            &sh_quote(&b(&d.join("ln"))),
        ]));
        assert!(link.status.success(), "{link:?}");
        assert_eq!(scan(&src), "5 5");

        let id = src_dir_id(&Side::Local, &src).unwrap();
        for (no_mac, xattrs) in [(true, "0 0"), (false, "5 5")] {
            let into = private_dir(t.path(), if no_mac { "other" } else { "mac" });
            let meta = TarMeta {
                no_mac,
                ..TarMeta::NONE
            };
            let tar = t.path().join("s.tar");
            let out = sh(&tar_out_cmd(
                &RemoteOs::Bsd,
                &b(&src),
                &name,
                id.as_bytes(),
                meta,
            ));
            assert!(out.status.success(), "{out:?}");
            fs::write(&tar, &out.stdout).unwrap();
            let apple_double = out.stdout.windows(3).any(|w| w == b"/._");
            assert_eq!(apple_double, !no_mac);
            let x = cat(&[
                b"tar -xpf ",
                &sh_quote(&b(&tar)),
                b" -C ",
                &sh_quote(&b(&into)),
            ]);
            assert!(sh(&x).status.success());
            assert_eq!(scan(&into), xattrs);
        }
        // a folder that cannot be read is not "none"
        use std::os::unix::fs::PermissionsExt;
        let shut = private_dir(&d, "shut");
        fs::set_permissions(&shut, fs::Permissions::from_mode(0o000)).unwrap();
        let got = scan(&src);
        fs::set_permissions(&shut, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(got, "failed");
    }

    /// A macOS server whose items carry `scan` extended attributes that a
    /// user made; `arrived` is what the same scan finds at a local target.
    fn mac_host(scan: &'static str, arrived: &'static str) -> Arc<FakeCmd> {
        identifying(move |a| {
            if a[0] == "pipe" {
                return fake_scp(a);
            }
            if a[0] == "sh" {
                assert!(a[2].contains("/bin/ls -ld@"), "{a:?}");
                return ok(arrived);
            }
            let c = remote_cmd(a).unwrap_or_default();
            if c == "uname -s" {
                return ok("Darwin\n");
            }
            if c.contains("ls -ld@") {
                return ok(scan);
            }
            if c.ends_with("&& stat -f %d:%i -- .") {
                return ok("5:6\n");
            }
            answer(c, &[], &[], "0\x000\x00")
        })
    }

    fn mac_side(f: &Arc<FakeCmd>) -> Side {
        let mut s = Arc::into_inner(session(Arc::clone(f))).unwrap();
        s.os = RemoteOs::Bsd;
        Side::Remote(Arc::new(s))
    }

    const CLEAN_TAR: &str =
        "COPYFILE_DISABLE=1 /usr/bin/tar --no-mac-metadata --no-xattrs -cf - ./";

    /// HDIR-119: to a server that is not a Mac, resource forks and extended
    /// attributes cannot travel: no `._` files are sent in their place, a
    /// copy warns and a move keeps its source.
    #[test]
    fn a_mac_server_source_whose_xattrs_cannot_travel_is_kept() {
        for (kind, scan) in [
            (JobKind::Copy, "2 9\n"),
            (JobKind::Move, "2 9\n"),
            (JobKind::Move, "failed\n"), // unknown is never "none"
        ] {
            let (from, to) = (mac_host(scan, ""), appears_after_scp());
            let s = spec(
                kind,
                mac_side(&from),
                &p("/srv"),
                &["a"],
                to_other(&to),
                &p("/dst"),
            );
            let r = run(&s, &mut Ctl::new());
            assert_eq!(r.outcome, OpOutcome::Done, "{:?}", r.warnings);
            let joined = from.pipe_calls()[0].join(" ");
            assert!(joined.contains(CLEAN_TAR), "{joined}");
            let kept = r.warnings.iter().any(|w| w.contains("원본을 지우지 않음"));
            assert!(
                r.warnings.iter().any(|w| w.contains("리소스 포크")),
                "{:?}",
                r.warnings
            );
            let moved = kind == JobKind::Move;
            assert_eq!(kept, moved, "{:?}", r.warnings);
            assert_eq!(r.partial, usize::from(moved));
            assert!(!from.remote_cmds().iter().any(|c| c.contains(".hdir-del.")));
        }
    }

    /// Nothing of the user's to lose: the move goes through, still without
    /// `._` files (macOS itself marks nearly every file).
    #[test]
    fn a_mac_server_source_without_user_xattrs_moves_cleanly() {
        let (from, to) = (mac_host("0 0\n", ""), appears_after_scp());
        let s = spec(
            JobKind::Move,
            mac_side(&from),
            &p("/srv"),
            &["a"],
            to_other(&to),
            &p("/dst"),
        );
        let r = run(&s, &mut Ctl::new());
        assert_eq!(r.outcome, OpOutcome::Done);
        assert_eq!((r.copied, r.partial), (1, 0), "{:?}", r.warnings);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert!(from.pipe_calls()[0].join(" ").contains(CLEAN_TAR));
        assert!(from.remote_cmds().iter().any(|c| c.contains(".hdir-del.")));
    }

    /// Mac to Mac: tar carries them, and the source goes only once the same
    /// ones arrived.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_mac_to_mac_move_deletes_the_source_only_when_the_xattrs_arrived() {
        for (kind, arrived, warning) in [
            (JobKind::Move, "2 9\n", None),
            (JobKind::Move, "1 9\n", Some("옮겨지지 않음")),
            (JobKind::Move, "2 8\n", Some("옮겨지지 않음")), // cut short
            (JobKind::Move, "failed\n", Some("확인하지 못함")),
            (JobKind::Copy, "1 9\n", Some("옮겨지지 않음")),
        ] {
            let t = tempfile::tempdir().unwrap();
            let f = mac_host("2 9\n", arrived);
            let s = spec(
                kind,
                mac_side(&f),
                &p("/srv"),
                &["a"],
                Side::Local,
                t.path(),
            );
            let r = run(&s, &mut Ctl::new());
            assert_eq!(r.outcome, OpOutcome::Done);
            let kept = kind == JobKind::Move && warning.is_some();
            assert_eq!(r.partial, usize::from(kept), "{arrived:?} {:?}", r.warnings);
            match warning {
                Some(m) => assert!(r.warnings.iter().any(|w| w.contains(m)), "{:?}", r.warnings),
                None => assert!(r.warnings.is_empty(), "{:?}", r.warnings),
            }
            assert_eq!(
                f.remote_cmds().iter().any(|c| c.contains(".hdir-del.")),
                kind == JobKind::Move && !kept
            );
            let joined = f.pipe_calls()[0].join(" ");
            assert!(joined.contains("; tar -cf - ./"), "{joined}");
        }
    }

    /// Between two Mac servers the arrival is checked on the receiving one.
    #[test]
    fn between_mac_servers_the_xattrs_are_checked_where_they_arrive() {
        for (arrived, partial) in [("2 9\n", 0), ("0 0\n", 1)] {
            let from = mac_host("2 9\n", "");
            let there = appears_after_scp();
            let to = identifying(move |a| {
                let c = remote_cmd(a).unwrap_or_default();
                if c == "uname -s" {
                    return ok("Darwin\n");
                }
                if c.contains("ls -ld@") {
                    return ok(arrived);
                }
                if a[0] == "pipe" {
                    return fake_scp(a);
                }
                crate::session::Cmd::run(&*there, &a.iter().map(OsString::from).collect::<Vec<_>>())
            });
            let Side::Remote(mut d) = to_other(&to) else {
                unreachable!()
            };
            Arc::get_mut(&mut d).unwrap().os = RemoteOs::Bsd;
            let s = spec(
                JobKind::Move,
                mac_side(&from),
                &p("/srv"),
                &["a"],
                Side::Remote(d),
                &p("/dst"),
            );
            let r = run(&s, &mut Ctl::new());
            assert_eq!(r.outcome, OpOutcome::Done);
            assert_eq!(r.partial, partial, "{:?}", r.warnings);
            assert!(from.pipe_calls()[0].join(" ").contains("; tar -cf - ./"));
        }
    }

    /// The other BSDs share `RemoteOs::Bsd` but know none of this.
    #[test]
    fn only_darwin_counts_as_a_mac() {
        for (uname, mac) in [
            (ok("Darwin\n"), true),
            (ok("FreeBSD\n"), false),
            (code(1), true), // unknown: checked rather than skipped
        ] {
            let f = identifying(move |_| uname.clone());
            let Side::Remote(s) = mac_side(&f) else {
                unreachable!()
            };
            assert_eq!(is_mac(Some(&s)), mac);
        }
        let f = identifying(|_| ok("Darwin\n"));
        assert!(!is_mac(Some(&session(f))), "a Linux session is never asked");
    }

    #[test]
    fn a_move_whose_copy_is_missing_keeps_the_source() {
        let t = tempfile::tempdir().unwrap();
        let f = host(&[], &[], "");
        let trash = Arc::new(FakeTrash::new());
        let mut s = spec(
            JobKind::Move,
            Side::Local,
            t.path(),
            &["a"],
            Side::Remote(session(Arc::clone(&f))),
            &p("/dst"),
        );
        s.trash = Arc::clone(&trash) as Arc<dyn TrashBackend>;
        let r = run(&s, &mut Ctl::new());
        assert!(
            matches!(&r.outcome, OpOutcome::Failed(m) if m.contains("원본을 지우지 않음")),
            "{:?}",
            r.outcome
        );
        assert!(trash.trashed.lock().unwrap().is_empty());
    }

    #[test]
    fn moving_down_deletes_the_remote_source_after_the_copy_landed() {
        let t = tempfile::tempdir().unwrap();
        let order = Arc::new(Mutex::new(Vec::<String>::new()));
        let o2 = Arc::clone(&order);
        let f = identifying(move |a| {
            if a[0] == "pipe" {
                o2.lock().unwrap().push("scp".into());
                return fake_scp(a);
            }
            let c = remote_cmd(a).unwrap_or_default();
            if c.contains("rm -rf") {
                o2.lock().unwrap().push("rm".into());
            }
            answer(c, &[], &[], "0\x000\x00")
        });
        let s = spec(
            JobKind::Move,
            Side::Remote(session(Arc::clone(&f))),
            &p("/srv"),
            &["a"],
            Side::Local,
            t.path(),
        );
        let r = run(&s, &mut Ctl::new());
        assert_eq!((r.outcome, r.copied), (OpOutcome::Done, 1));
        assert_eq!(fs::read(t.path().join("a")).unwrap(), b"new");
        assert_eq!(*order.lock().unwrap(), vec!["scp", "rm"]);
        let rm: Vec<String> = f
            .remote_cmds()
            .into_iter()
            .filter(|c| c.contains("rm -rf"))
            .collect();
        assert!(rm[0].contains("'a'"), "{}", rm[0]);
    }

    #[test]
    fn a_source_that_cannot_be_deleted_is_a_partial_move_with_a_warning() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("a"), "x").unwrap();
        let f = appears_after_scp();
        let trash = Arc::new(FakeTrash::new());
        trash
            .fail_paths
            .lock()
            .unwrap()
            .insert(t.path().join("a"), "busy".into());
        let mut s = spec(
            JobKind::Move,
            Side::Local,
            t.path(),
            &["a"],
            Side::Remote(session(Arc::clone(&f))),
            &p("/dst"),
        );
        s.trash = Arc::clone(&trash) as Arc<dyn TrashBackend>;
        let r = run(&s, &mut Ctl::new());
        assert_eq!(r.outcome, OpOutcome::Done);
        assert_eq!((r.copied, r.partial), (0, 1));
        assert!(r.done_sources.is_empty(), "the source stays selected");
        assert_eq!(r.warnings, vec!["a: 원본을 지우지 못함 (busy)".to_string()]);
    }

    #[test]
    fn a_move_onto_the_same_file_keeps_it() {
        // ssh to this very machine: the remote target is the local source.
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("a");
        fs::write(&src, "only copy").unwrap();
        let src2 = src.clone();
        let f = identifying(move |a| {
            if a[0] == "pipe" {
                return ok("");
            }
            let c = remote_cmd(a).unwrap_or_default();
            if c.ends_with("|| exit 46") {
                // renaming the (already written) copy into place replaces
                // the source itself, like the real `mv` would
                let staged = src2.with_file_name("staged");
                fs::write(&staged, "only copy").unwrap();
                fs::rename(&staged, &src2).unwrap();
                return code(0);
            }
            answer(c, &[], &["/dst/a"], "")
        });
        let trash = Arc::new(FakeTrash::new());
        let mut s = spec(
            JobKind::Move,
            Side::Local,
            t.path(),
            &["a"],
            Side::Remote(session(Arc::clone(&f))),
            &p("/dst"),
        );
        s.trash = Arc::clone(&trash) as Arc<dyn TrashBackend>;
        let r = run(&s, &mut Ctl::answering(&[ConflictAnswer::Overwrite]));
        assert_eq!((r.outcome, r.partial, r.copied), (OpOutcome::Done, 1, 0));
        assert_eq!(
            r.warnings,
            vec![
                "a: 원본이 전송 중 바뀌었거나 대상과 같은 파일이라 원본을 지우지 않음".to_string()
            ]
        );
        assert!(trash.trashed.lock().unwrap().is_empty());
        assert_eq!(fs::read(&src).unwrap(), b"only copy");
    }

    #[test]
    fn a_remote_move_over_a_target_checks_the_source_identity() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("a"), "old").unwrap();
        let ids = Arc::new(Mutex::new(vec!["1 1\n", "1 1\n"]));
        let i2 = Arc::clone(&ids);
        let f = identifying(move |a| {
            if a[0] == "pipe" {
                return fake_scp(a);
            }
            let c = remote_cmd(a).unwrap_or_default();
            if c.contains("| cksum") {
                return ok(i2.lock().unwrap().remove(0));
            }
            answer(c, &[], &[], "0\x000\x00")
        });
        let s = spec(
            JobKind::Move,
            Side::Remote(session(Arc::clone(&f))),
            &p("/srv"),
            &["a"],
            Side::Local,
            t.path(),
        );
        let r = run(&s, &mut Ctl::answering(&[ConflictAnswer::Overwrite]));
        assert_eq!(
            (r.outcome, r.copied, r.overwritten),
            (OpOutcome::Done, 1, 1)
        );
        assert!(ids.lock().unwrap().is_empty(), "checked before and after");
        assert!(
            f.remote_cmds().iter().any(|c| c.contains("rm -rf")),
            "unchanged: deleted"
        );
    }

    #[test]
    fn the_same_folder_on_one_host_reached_twice_is_refused() {
        let fa = host(&[], &[], "");
        let fb = host(&[], &[], "");
        let twin = RemoteSession::new(
            "again".into(),
            crate::remote::SshTarget {
                host: "prod-web".into(),
                port: None,
                control_path: p("/tmp/hdir-1/cm-again"),
            },
            RemoteOs::Linux,
            crate::remote::ScpMode::Sftp,
            Arc::clone(&fb) as Arc<dyn crate::session::Cmd>,
        );
        let s = spec(
            JobKind::Move,
            Side::Remote(session(Arc::clone(&fa))),
            &p("/srv"),
            &["a"],
            Side::Remote(Arc::new(twin)),
            &p("/srv"),
        );
        let r = run(&s, &mut Ctl::new());
        assert!(matches!(&r.outcome, OpOutcome::Failed(m) if m.contains("같은 폴더")));
        assert!(fa.log.lock().unwrap().is_empty() && fb.log.lock().unwrap().is_empty());
    }

    #[test]
    fn a_failed_rename_into_place_keeps_the_source_and_the_old_target() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("a"), "x").unwrap();
        let f = identifying(|a| {
            if a[0] == "pipe" {
                return ok("");
            }
            let c = remote_cmd(a).unwrap_or_default();
            if c.ends_with("|| exit 46") {
                return fail(1, "mv: Permission denied\n");
            }
            answer(c, &[], &[], "")
        });
        let trash = Arc::new(FakeTrash::new());
        let mut s = spec(
            JobKind::Move,
            Side::Local,
            t.path(),
            &["a"],
            Side::Remote(session(Arc::clone(&f))),
            &p("/dst"),
        );
        s.trash = Arc::clone(&trash) as Arc<dyn TrashBackend>;
        let r = run(&s, &mut Ctl::new());
        assert_eq!(
            r.outcome,
            OpOutcome::Failed("a: 제자리로 옮기지 못함: mv: Permission denied".into())
        );
        assert!(trash.trashed.lock().unwrap().is_empty());
        let unstage = String::from_utf8(unstage_cmd(STAGE.as_bytes())).unwrap();
        assert_eq!(f.remote_cmds().last(), Some(&unstage));
    }

    #[test]
    fn an_unsafe_destination_is_refused_before_sending() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("a"), "x").unwrap();
        let f = identifying(|a| {
            if a[0] == "pipe" {
                return ok("");
            }
            let c = remote_cmd(a).unwrap_or_default();
            if c.contains("mktemp -d") {
                return code(UNSAFE_DIR);
            }
            answer(c, &[], &[], "")
        });
        let s = spec(
            JobKind::Copy,
            Side::Local,
            t.path(),
            &["a"],
            Side::Remote(session(Arc::clone(&f))),
            &p("/dst"),
        );
        let r = run(&s, &mut Ctl::new());
        assert_eq!(r.outcome, OpOutcome::Failed(format!("a: {}", unsafe_msg())));
        assert!(f.pipe_calls().is_empty());
        // locally too
        use std::os::unix::fs::PermissionsExt;
        let open = tempfile::tempdir().unwrap();
        fs::set_permissions(open.path(), fs::Permissions::from_mode(0o777)).unwrap();
        let f = host(&[], &[], "0\x000\x00");
        let s = spec(
            JobKind::Copy,
            Side::Remote(session(Arc::clone(&f))),
            &p("/srv"),
            &["a"],
            Side::Local,
            open.path(),
        );
        let r = run(&s, &mut Ctl::new());
        assert_eq!(
            r.outcome,
            OpOutcome::Failed(unsafe_msg().into()),
            "checked once, up front"
        );
        assert!(f.pipe_calls().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_local_stage_is_private_to_the_user() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let seen = Arc::new(Mutex::new(None));
        let s2 = Arc::clone(&seen);
        let f = identifying(move |a| {
            if a[0] == "pipe" {
                let (_, dst) = pipe_ends(a);
                let mode = fs::metadata(&dst).unwrap().permissions().mode() & 0o777;
                *s2.lock().unwrap() = Some(mode);
                return fake_scp(a);
            }
            answer(remote_cmd(a).unwrap_or_default(), &[], &[], "0\x000\x00")
        });
        let s = spec(
            JobKind::Copy,
            Side::Remote(session(Arc::clone(&f))),
            &p("/srv"),
            &["a"],
            Side::Local,
            t.path(),
        );
        assert_eq!(run(&s, &mut Ctl::new()).outcome, OpOutcome::Done);
        assert_eq!(*seen.lock().unwrap(), Some(0o700), "others cannot look in");
    }

    #[test]
    fn a_local_file_that_appears_during_the_download_is_kept() {
        let t = tempfile::tempdir().unwrap();
        let dest = t.path().to_path_buf();
        let f = identifying(move |a| {
            if a[0] == "pipe" {
                fs::write(dest.join("a"), "theirs").unwrap(); // someone else
                return fake_scp(a);
            }
            answer(remote_cmd(a).unwrap_or_default(), &[], &[], "0\x000\x00")
        });
        let s = spec(
            JobKind::Copy,
            Side::Remote(session(Arc::clone(&f))),
            &p("/srv"),
            &["a"],
            Side::Local,
            t.path(),
        );
        let mut c = Ctl::new();
        let r = run(&s, &mut c);
        assert_eq!((r.outcome, r.copied, r.skipped), (OpOutcome::Done, 0, 1));
        assert!(c.conflicts.is_empty(), "it was free when checked");
        assert_eq!(r.warnings, vec![format!("{}: a", appeared_msg())]);
        assert_eq!(fs::read(t.path().join("a")).unwrap(), b"theirs");
        assert_eq!(stages_in(t.path()), 0);
    }

    #[test]
    fn a_remote_name_that_appears_during_the_upload_is_kept() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("a"), "x").unwrap();
        let f = identifying(|a| {
            if a[0] == "pipe" {
                return ok("");
            }
            let c = remote_cmd(a).unwrap_or_default();
            if c.ends_with("|| exit 46") {
                return code(APPEARED);
            }
            answer(c, &[], &[], "")
        });
        let s = spec(
            JobKind::Move,
            Side::Local,
            t.path(),
            &["a"],
            Side::Remote(session(Arc::clone(&f))),
            &p("/dst"),
        );
        let r = run(&s, &mut Ctl::new());
        assert_eq!((r.outcome, r.skipped), (OpOutcome::Done, 1));
        assert_eq!(r.warnings, vec![format!("{}: a", appeared_msg())]);
        assert!(t.path().join("a").exists(), "source kept");
        let unstage = String::from_utf8(unstage_cmd(STAGE.as_bytes())).unwrap();
        assert_eq!(f.remote_cmds().last(), Some(&unstage));
    }

    #[test]
    fn a_source_changed_during_a_move_is_kept() {
        let t = tempfile::tempdir().unwrap();
        // "<top ctime> <tree checksum>": the tree changed after it was sent
        let stamps = Arc::new(Mutex::new(vec!["7.1 11 2\n", "8.2 99 2\n"]));
        let s2 = Arc::clone(&stamps);
        let f = identifying(move |a| {
            if a[0] == "pipe" {
                return fake_scp(a);
            }
            let c = remote_cmd(a).unwrap_or_default();
            if c.contains("| cksum") {
                return ok(s2.lock().unwrap().remove(0));
            }
            answer(c, &[], &[], "0\x000\x00")
        });
        let s = spec(
            JobKind::Move,
            Side::Remote(session(Arc::clone(&f))),
            &p("/srv"),
            &["a"],
            Side::Local,
            t.path(),
        );
        let r = run(&s, &mut Ctl::new());
        assert_eq!((r.outcome, r.partial), (OpOutcome::Done, 1));
        assert!(r.warnings[0].contains("바뀌었거나"), "{:?}", r.warnings);
        assert!(stamps.lock().unwrap().is_empty(), "both fingerprints taken");
        let cmds = f.remote_cmds();
        assert!(!cmds.iter().any(|c| c.contains("rm -rf")), "source kept");
        assert!(
            cmds.iter().any(|c| c.starts_with("if [ -e '/srv/a' ]")),
            "put back from the quarantine: {cmds:?}"
        );
        assert_eq!(
            fs::read(t.path().join("a")).unwrap(),
            b"new",
            "copy in place"
        );
    }

    /// A remote that answers the entry count with `n` and the rest like
    /// [`answer`].
    fn counting(n: &'static str) -> Arc<FakeCmd> {
        counting_with(n, &[])
    }

    fn counting_with(n: &'static str, dirs: &'static [&'static str]) -> Arc<FakeCmd> {
        identifying(move |a| {
            if a[0] == "pipe" {
                return fake_scp(a);
            }
            let c = remote_cmd(a).unwrap_or_default();
            if c.contains("ls -dn --") {
                return ok("0\n"); // no ACLs
            }
            if c.contains("for f do printf .") {
                return ok(n);
            }
            answer(c, dirs, &[], "0\x000\x00")
        })
    }

    #[test]
    fn a_move_that_arrives_with_fewer_entries_keeps_the_remote_source() {
        // `a` and `A` in one remote folder land as one file on a disk that
        // ignores case: the remote tree has 3 entries, 1 arrived.
        let t = tempfile::tempdir().unwrap();
        let f = counting("3\n");
        let s = spec(
            JobKind::Move,
            Side::Remote(session(Arc::clone(&f))),
            &p("/srv"),
            &["a"],
            Side::Local,
            t.path(),
        );
        let r = run(&s, &mut Ctl::new());
        assert_eq!((r.outcome, r.partial), (OpOutcome::Done, 1));
        assert!(r.warnings[0].contains("대소문자"), "{:?}", r.warnings);
        let cmds = f.remote_cmds();
        assert!(!cmds.iter().any(|c| c.contains("rm -rf")), "source kept");
        assert!(
            !cmds.iter().any(|c| c.contains(QUARANTINE_PREFIX)),
            "not even set aside: {cmds:?}"
        );
        assert_eq!(fs::read(t.path().join("a")).unwrap(), b"new");
        // a count that cannot be told keeps it too
        let t = tempfile::tempdir().unwrap();
        let f = counting("");
        let s = spec(
            JobKind::Move,
            Side::Remote(session(Arc::clone(&f))),
            &p("/srv"),
            &["a"],
            Side::Local,
            t.path(),
        );
        assert_eq!(run(&s, &mut Ctl::new()).partial, 1);
        // the same move with every entry there goes ahead
        let t = tempfile::tempdir().unwrap();
        let f = counting("1\n");
        let s = spec(
            JobKind::Move,
            Side::Remote(session(Arc::clone(&f))),
            &p("/srv"),
            &["a"],
            Side::Local,
            t.path(),
        );
        let r = run(&s, &mut Ctl::new());
        assert_eq!(
            (r.outcome, r.partial),
            (OpOutcome::Done, 0),
            "{:?}",
            r.warnings
        );
        assert!(f.remote_cmds().iter().any(|c| c.contains("rm -rf")));
    }

    #[test]
    fn an_upload_that_arrives_with_fewer_entries_keeps_the_local_source() {
        // a remote disk that ignores case (macOS) merges `a` and `A`
        fn up(n: &'static str) -> Arc<FakeCmd> {
            let sent = Arc::new(AtomicBool::new(false));
            identifying(move |a| {
                if a[0] == "pipe" {
                    sent.store(true, Ordering::SeqCst);
                    return ok("");
                }
                let c = remote_cmd(a).unwrap_or_default();
                if c.contains("ls -dn --") {
                    return ok("0\n"); // no ACLs
                }
                if c.contains("for f do printf .") {
                    return ok(n);
                }
                if c.starts_with("if [ -L '") && !c.ends_with("|| exit 46") {
                    // there once it was sent
                    return code(if sent.load(Ordering::SeqCst) {
                        IS_DIR
                    } else {
                        NOT_THERE
                    });
                }
                answer(c, &[], &[], "")
            })
        }
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("d")).unwrap();
        fs::write(t.path().join("d/a"), "1").unwrap();
        fs::write(t.path().join("d/b"), "2").unwrap();
        let s = spec(
            JobKind::Move,
            Side::Local,
            t.path(),
            &["d"],
            Side::Remote(session(up("2\n"))),
            &p("/dst"),
        );
        let r = run(&s, &mut Ctl::new());
        assert_eq!(
            (r.outcome, r.partial),
            (OpOutcome::Done, 1),
            "{:?}",
            r.warnings
        );
        assert!(r.warnings[0].contains("대소문자"), "{:?}", r.warnings);
        assert!(t.path().join("d/b").exists(), "source kept");
        let trash = Arc::new(FakeTrash::new());
        let mut s = spec(
            JobKind::Move,
            Side::Local,
            t.path(),
            &["d"],
            Side::Remote(session(up("3\n"))),
            &p("/dst"),
        );
        s.trash = Arc::clone(&trash) as Arc<dyn TrashBackend>;
        let r = run(&s, &mut Ctl::new());
        assert_eq!(
            (r.outcome, r.partial),
            (OpOutcome::Done, 0),
            "{:?}",
            r.warnings
        );
        assert_eq!(trash.trashed.lock().unwrap().len(), 1, "moved to the trash");
    }

    #[test]
    fn real_count_has_every_entry_once() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir_all(t.path().join("d it's/sub")).unwrap();
        fs::write(t.path().join("d it's/sub/f"), "abc").unwrap();
        fs::write(t.path().join("d it's/two\nlines"), "x").unwrap();
        let out = sh(&count_cmd(&b(t.path()), b"d it's"));
        assert!(out.status.success(), "{out:?}");
        assert_eq!(String::from_utf8(out.stdout).unwrap(), "4\n");
        let no = AtomicBool::new(false);
        assert_eq!(local_count(&t.path().join("d it's"), &no), Some(4));
        assert!(!sh(&count_cmd(&b(t.path()), b"gone")).status.success());
    }

    /// HDIR-392: `._` files a Mac once left on a server, or by which the user
    /// called their own: a Mac's tar takes them for attributes.
    #[test]
    fn dot_underscore_files_arrive_as_files() {
        let t = tempfile::tempdir().unwrap();
        let src = private_dir(t.path(), "src");
        fs::create_dir(src.join("d")).unwrap();
        let own = ["._a", "._b", "._none", "a", "b"];
        for n in own {
            fs::write(src.join("d").join(n), format!("text of {n}")).unwrap();
        }
        let meta = TarMeta {
            dot_files: cfg!(target_os = "macos"),
            ..TarMeta::NONE
        };
        let id = src_dir_id(&Side::Local, &src).unwrap();
        let (here, there) = (
            private_dir(t.path(), "here"),
            private_dir(t.path(), "there"),
        );
        let shell = |cmd: Vec<u8>| -> Vec<OsString> {
            vec![
                "sh".into(),
                "-c".into(),
                crate::platform::os_from_bytes(cmd),
            ]
        };
        for (to, dest) in [
            (local_tar_in(&here, meta), &here),
            (shell(tar_in_cmd(&b(&there), meta)), &there),
        ] {
            let (oa, ob) = crate::session::run_pipe_cancellable(
                &local_tar_out(&src, std::ffi::OsStr::new("d"), &id, TarMeta::NONE),
                &to,
                std::time::Duration::from_secs(30),
                &AtomicBool::new(false),
            );
            assert_eq!((oa.code, ob.code), (Some(0), Some(0)), "{oa:?} {ob:?}");
            // (a server's command has done it already)
            take_back(dest).unwrap();
            assert_eq!(inside(&dest.join("d")), own);
            for n in own {
                let text = fs::read_to_string(dest.join("d").join(n)).unwrap();
                assert_eq!(text, format!("text of {n}"));
            }
        }
        // the package of a Windows PC, unpacked on a Mac
        let stage = private_dir(t.path(), "stage");
        let tar = cat(&[
            b"cd -- ",
            &sh_quote(&b(&src)),
            b" && COPYFILE_DISABLE=1 tar -cf ",
            &sh_quote(&b(&stage.join("o.tar"))),
            b" ./d",
        ]);
        assert!(sh(&tar).status.success());
        let out = sh(&unpack_cmd(&b(&stage), b"o.tar", cfg!(target_os = "macos")));
        assert!(out.status.success(), "{out:?}");
        assert_eq!(inside(&stage.join("d")), own);
    }

    /// Only a Mac needs telling, and not when another Mac's attributes come
    /// that way.
    #[test]
    fn only_a_mac_is_told_to_leave_dot_underscore_files_alone() {
        const TOLD: &str = "/usr/bin/tar --options !mac-ext -s ,/";
        const TOLD_THERE: &str = "/usr/bin/tar --options '!mac-ext' -s ',/\\._\\([^/]*\\)$,/.";
        let here = cfg!(target_os = "macos");
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("f"), "x").unwrap();
        let linux = || host(&[], &[], "0\x000\x00");
        let other = |f: &Arc<FakeCmd>| Side::Remote(session(Arc::clone(f)));

        let down = |f: &Arc<FakeCmd>, from: Side| {
            let dest = private_dir(t.path(), "in");
            run(
                &spec(JobKind::Copy, from, &p("/srv"), &["a"], Side::Local, &dest),
                &mut Ctl::new(),
            );
            fs::remove_dir_all(&dest).unwrap();
            f.pipe_calls()[0].join(" ")
        };
        let f = linux();
        assert_eq!(down(&f, other(&f)).contains(TOLD), here);
        let f = mac_host("0 0\n", "0 0\n");
        assert!(!down(&f, mac_side(&f)).contains("mac-ext"), "a Mac's own");

        let up = |f: &Arc<FakeCmd>, to: Side| {
            let s = spec(JobKind::Copy, Side::Local, t.path(), &["f"], to, &p("/dst"));
            run(&s, &mut Ctl::new());
            f.pipe_calls()[0].join(" ")
        };
        let f = linux();
        assert!(!up(&f, other(&f)).contains("mac-ext"));
        let f = mac_host("0 0\n", "0 0\n");
        assert!(up(&f, mac_side(&f)).contains(TOLD_THERE));

        // the commands themselves, the same on a system that is no Mac
        let meta = TarMeta {
            dot_files: true,
            ..TarMeta::NONE
        };
        let there = String::from_utf8(tar_in_cmd(b"/s", meta)).unwrap();
        assert!(there.contains(TOLD_THERE), "{there}");
        assert!(
            there.contains("; else tar -xpof -; fi || exit 1"),
            "{there}"
        );
        let package = String::from_utf8(unpack_cmd(b"/s", b"it's", true)).unwrap();
        assert!(
            package.contains("\\1,S' -xpof 'it'\\''s' && LC_ALL=C find . -depth -name '.s_*' ")
                && package.contains("; else tar -xpof 'it'\\''s'; fi || exit 1"),
            "{package}"
        );
        if !cfg!(windows) {
            let here = local_tar_in(Path::new("/s"), meta);
            let want = [
                "/usr/bin/tar",
                "--options",
                "!mac-ext",
                "-s",
                r",/\._\([^/]*\)$,/.s_\1,S",
                "-xpof",
                "-",
                "-C",
                "/s",
            ];
            assert_eq!(here, want.map(OsString::from));
        }
    }

    /// HDIR-393: between Macs a `._` file by itself is a file like any other.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_lone_dot_underscore_file_between_macs_arrives() {
        for kind in [JobKind::Copy, JobKind::Move] {
            let t = tempfile::tempdir().unwrap();
            let src = private_dir(t.path(), "src");
            fs::write(src.join("._x"), "my own text").unwrap();
            let dest = private_dir(t.path(), "dest");
            let server = Side::Remote(crate::testutil::local_session(t.path()));
            let mut s = spec(kind, server, &src, &["._x"], Side::Local, &dest);
            s.trash = Arc::new(FakeTrash::beside(&src));
            let r = run(&s, &mut Ctl::new());
            assert_eq!(
                (r.outcome, r.copied, r.partial, r.warnings),
                (OpOutcome::Done, 1, 0, vec![]),
                "{kind:?}"
            );
            assert_eq!(inside(&dest), ["._x"]);
            assert_eq!(fs::read_to_string(dest.join("._x")).unwrap(), "my own text");
            assert_eq!(src.join("._x").exists(), kind == JobKind::Copy);
        }
    }

    // ---- receiving on a Mac under a stand-in name (HDIR-393) ----

    /// Each entry below `d`: name, mode, modification time and what it holds.
    #[cfg(target_os = "macos")]
    fn tree(d: &Path) -> Vec<(String, u32, i64, Vec<u8>)> {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::MetadataExt;
        let mut out = Vec::new();
        let mut todo = vec![d.to_path_buf()];
        while let Some(q) = todo.pop() {
            for e in fs::read_dir(&q).unwrap() {
                let p = e.unwrap().path();
                let m = fs::symlink_metadata(&p).unwrap();
                let holds = if m.is_dir() {
                    todo.push(p.clone());
                    Vec::new()
                } else if m.is_symlink() {
                    fs::read_link(&p).unwrap().as_os_str().as_bytes().to_vec()
                } else {
                    fs::read(&p).unwrap()
                };
                // (a link's own time is not what is compared here)
                // (whole seconds: tar's default format keeps no more for a
                // plain name)
                let time = if m.is_symlink() { 0 } else { m.mtime() };
                use unicode_normalization::UnicodeNormalization;
                let rel = p.strip_prefix(d).unwrap().to_str().unwrap();
                out.push((rel.nfc().collect(), m.mode(), time, holds));
            }
        }
        out.sort();
        out
    }

    #[cfg(target_os = "macos")]
    fn run_ok(cmd: &str, dir: &Path) {
        let out = std::process::Command::new("sh")
            .args(["-c", cmd])
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "{cmd}: {out:?}");
    }

    /// The bytes of a real AppleDouble file, as macOS's tar writes one.
    #[cfg(target_os = "macos")]
    fn apple_double_bytes(t: &Path) -> Vec<u8> {
        let d = private_dir(t, "made");
        run_ok(
            "echo f > f && /usr/bin/xattr -w user.hdir value f && /usr/bin/tar -cf a.tar ./f \
             && mkdir out && /usr/bin/tar --options '!mac-ext' -xf a.tar -C out",
            &d,
        );
        let bytes = fs::read(d.join("out/._f")).unwrap();
        assert!(bytes.starts_with(&crate::apple_double::MAGIC));
        bytes
    }

    /// Whatever a `._` file holds and wherever it stands in the archive, each
    /// of the three ways of receiving on a Mac gives it as a file.
    #[cfg(target_os = "macos")]
    #[test]
    fn dot_underscore_files_after_their_files_arrive_by_every_way_of_receiving() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let src = private_dir(t.path(), "src");
        let genuine = apple_double_bytes(t.path());
        let broken = [&crate::apple_double::MAGIC[..], b"broken"].concat();
        fs::create_dir_all(src.join("d/._dir/sub")).unwrap();
        fs::create_dir(src.join("d/ro")).unwrap();
        let files: [(&str, &[u8]); 14] = [
            ("d/x", b"x"),
            ("d/._x", &genuine),
            ("d/y", b"y"),
            ("d/._y", &broken),
            ("d/z", b"z"),
            ("d/._z", b"text"),
            ("d/._", b"bare"),
            ("d/._new\nline", b"nl"),
            ("d/._-C '한글' \"q\" *", b"odd"),
            ("d/._dir/sub/f", b"deep"),
            ("d/._dir/._in", &genuine),
            ("d/ro/f", b"f"),
            ("d/ro/._f", &genuine),
            ("d/._hard", b"twice"),
        ];
        for (n, holds) in files {
            fs::write(src.join(n), holds).unwrap();
        }
        fs::hard_link(src.join("d/._hard"), src.join("d/hard")).unwrap();
        std::os::unix::fs::symlink("._x", src.join("d/to")).unwrap();
        std::os::unix::fs::symlink("._z", src.join("d/._link")).unwrap();
        run_ok("touch -t 200102030405.06 d/ro d/._dir d", &src);
        fs::set_permissions(src.join("d/ro"), fs::Permissions::from_mode(0o500)).unwrap();

        // in this order: each `._` file after what it is beside
        let mut order = vec!["./d", "./d/._dir", "./d/._dir/sub", "./d/ro"]
            .into_iter()
            .map(String::from)
            .collect::<Vec<_>>();
        order.extend(files.iter().map(|(n, _)| format!("./{n}")));
        order.extend(["./d/hard", "./d/to", "./d/._link"].map(String::from));
        let list = t.path().join("list");
        fs::write(&list, order.join("\0")).unwrap();
        let archive = t.path().join("a.tar");
        let made = std::process::Command::new("/usr/bin/tar")
            .env("COPYFILE_DISABLE", "1")
            .args(["--no-mac-metadata", "--no-xattrs", "-n", "--null", "-cf"])
            .arg(&archive)
            .arg("-C")
            .arg(&src)
            .arg("-T")
            .arg(&list)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");

        let meta = TarMeta {
            dot_files: true,
            ..TarMeta::NONE
        };
        let stage = |n: &str| private_dir(t.path(), n);
        let pipe = |to: &[OsString]| {
            let from = ["cat".into(), archive.clone().into_os_string()];
            let (oa, ob) = crate::session::run_pipe_cancellable(
                &from,
                to,
                std::time::Duration::from_secs(30),
                &AtomicBool::new(false),
            );
            assert_eq!((oa.code, ob.code), (Some(0), Some(0)), "{oa:?} {ob:?}");
        };

        let here = stage(".hdir-xfer.Ab12Cd");
        pipe(&local_tar_in(&here, meta));
        take_back(&here).unwrap();

        let there = stage("there");
        let cmd = crate::platform::os_from_bytes(tar_in_cmd(&b(&there), meta));
        pipe(&["sh".into(), "-c".into(), cmd]);

        let packed = stage("packed");
        fs::copy(&archive, packed.join("o.tar")).unwrap();
        let out = sh(&unpack_cmd(&b(&packed), b"o.tar", true));
        assert!(out.status.success(), "{out:?}");

        let sent = tree(&src);
        let got: Vec<_> = [&here, &there, &packed].map(|d| tree(d)).into();
        // (so the temporary folders can be removed)
        for d in [&src, &here, &there, &packed] {
            let _ = fs::set_permissions(d.join("d/ro"), fs::Permissions::from_mode(0o700));
        }
        for (got, way) in got.into_iter().zip(["here", "a server", "a package"]) {
            let off: Vec<_> = sent.iter().filter(|e| !got.contains(e)).collect();
            assert_eq!((off, got.len()), (vec![], sent.len()), "{way}");
        }
        use std::os::unix::fs::MetadataExt;
        for d in [&here, &there, &packed] {
            let ino = |n: &str| fs::metadata(d.join(n)).unwrap().ino();
            assert_eq!(ino("d/hard"), ino("d/._hard"));
        }
    }

    /// The extended attributes and ACLs below `d`, as `ls` tells them.
    #[cfg(target_os = "macos")]
    fn marks(d: &Path) -> String {
        let out = std::process::Command::new("sh")
            .args([
                "-c",
                "find . | LC_ALL=C sort | while IFS= read -r p; do echo \"== $p\"; \
                 /bin/ls -lde@ -- \"$p\" | sed 1d | grep -v com.apple.provenance; \
                 for a in $(/usr/bin/xattr -s \"$p\"); do [ $a = com.apple.provenance ] || \
                 /usr/bin/xattr -s -px $a \"$p\"; done; done",
            ])
            .current_dir(d)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    /// Between Macs, a tree with `._` files of the user's keeps attributes and
    /// ACLs; a move takes the source when all of it arrived.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_mac_to_mac_tree_with_dot_underscore_files_keeps_its_attributes() {
        for (kind, acl, between) in [
            (JobKind::Copy, true, false),
            (JobKind::Move, false, false),
            (JobKind::Move, true, false),
            (JobKind::Copy, true, true),
            (JobKind::Move, false, true),
        ] {
            let t = tempfile::tempdir().unwrap();
            let src = private_dir(t.path(), "src");
            let genuine = apple_double_bytes(t.path());
            fs::create_dir_all(src.join("d/sub")).unwrap();
            fs::write(src.join("d/x"), "x").unwrap();
            fs::write(src.join("d/._x"), &genuine).unwrap();
            fs::write(src.join("d/sub/._lone"), "my own text").unwrap();
            run_ok(
                "/usr/bin/xattr -w user.hdir value d/x && \
                 /usr/bin/xattr -w com.apple.ResourceFork fork d/x && \
                 /usr/bin/xattr -wx com.apple.FinderInfo \
                 0000000000000000000400000000000000000000000000000000000000000000 d/x && \
                 /usr/bin/xattr -w user.own theirs d/sub/._lone",
                &src,
            );
            if acl {
                run_ok("chmod +a 'everyone deny chown' d/x d/sub/._lone", &src);
            }
            let before = (marks(&src.join("d")), inside(&src.join("d")));
            let dest = private_dir(t.path(), "dest");
            // (two sessions are two servers)
            let server = || Side::Remote(crate::testutil::local_session(t.path()));
            let to = if between { server() } else { Side::Local };
            let mut s = spec(kind, server(), &src, &["d"], to, &dest);
            let trash = Arc::new(FakeTrash::beside(&src));
            s.trash = Arc::clone(&trash) as Arc<dyn TrashBackend>;
            let r = run(&s, &mut Ctl::new());
            assert_eq!(r.outcome, OpOutcome::Done, "{:?}", r.warnings);
            assert_eq!((marks(&dest.join("d")), inside(&dest.join("d"))), before);
            assert_eq!(fs::read(dest.join("d/._x")).unwrap(), genuine);
            // an ACL keeps a moved source, as before
            let kept = kind == JobKind::Move && acl;
            assert_eq!(r.partial, usize::from(kept), "{:?}", r.warnings);
            let gone = kind == JobKind::Move && !acl;
            assert_eq!(src.join("d").exists(), !gone, "{kind:?} {acl} {between}");
        }
    }

    /// The look at a Mac server's source, run for real.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_check_for_dot_underscore_names_answers_on_this_disk() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let name = "-d 'q' \"\n한";
        fs::create_dir_all(t.path().join(name).join("sub")).unwrap();
        let ask = || {
            let out = sh(&mac_dot_names_cmd(&b(t.path()), name.as_bytes()));
            (out.status.success(), String::from_utf8(out.stdout).unwrap())
        };
        assert_eq!(ask(), (true, String::new()));
        fs::write(t.path().join(name).join("sub/._x y\n"), "x").unwrap();
        assert_eq!(ask(), (true, "yes\n".to_string()));
        // a folder that cannot be read is no answer
        let shut = private_dir(&t.path().join(name), "shut");
        fs::set_permissions(&shut, fs::Permissions::from_mode(0o000)).unwrap();
        let got = ask();
        fs::set_permissions(&shut, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(got, (false, String::new()));
    }

    /// On a disk that keeps attributes in `._` files (exFAT), macOS has put one
    /// beside `x` before the user's `._x` gets its name back: that one gives
    /// way, and nothing else does.
    #[cfg(unix)]
    #[test]
    fn only_a_companion_gives_way_to_a_received_dot_underscore_file() {
        let t = tempfile::tempdir().unwrap();
        let companion = [&crate::apple_double::MAGIC[..], b"attributes"].concat();
        for (what, holds, gives_way) in [
            ("companion", &companion[..], true),
            ("text", b"somebody's text", false),
            ("short", &companion[..3], false),
        ] {
            for there in [false, true] {
                let stage = private_dir(t.path(), &format!("{what}{there}"));
                let prefix = stand_in(&b(&stage));
                fs::create_dir(stage.join("d")).unwrap();
                let waits = stage.join(format!("d/{prefix}x"));
                fs::write(&waits, "mine").unwrap();
                fs::write(stage.join("d/._x"), holds).unwrap();
                let done = if there {
                    let cmd = cat(&[
                        b"cd -- ",
                        &sh_quote(&b(&stage)),
                        b" && ",
                        &take_back_words(&prefix),
                    ]);
                    sh(&cmd).status.success()
                } else {
                    take_back(&stage).is_ok()
                };
                assert_eq!(done, gives_way, "{what} {there}");
                let now = fs::read(stage.join("d/._x")).unwrap();
                assert_eq!(
                    now,
                    if gives_way { b"mine" } else { holds },
                    "{what} {there}"
                );
                assert_eq!(waits.exists(), !gives_way, "{what} {there}");
            }
        }
        // a folder by that name takes nothing in
        let stage = private_dir(t.path(), "folder");
        let prefix = stand_in(&b(&stage));
        fs::write(stage.join(format!("{prefix}x")), "mine").unwrap();
        fs::create_dir(stage.join("._x")).unwrap();
        assert!(take_back(&stage).is_err());
        let cmd = cat(&[
            b"cd -- ",
            &sh_quote(&b(&stage)),
            b" && ",
            &take_back_words(&prefix),
        ]);
        assert!(!sh(&cmd).status.success());
        assert_eq!(inside(&stage.join("._x")), [""; 0]);
    }

    /// The stand-in is longer than `._`: a name at the limit of the disk fails
    /// out loud and stays where it was.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_dot_underscore_name_too_long_for_a_stand_in_fails_and_stays() {
        let t = tempfile::tempdir().unwrap();
        let name = format!("._{}", "a".repeat(250));
        let server = || Side::Remote(crate::testutil::local_session(t.path()));
        for up in [true, false] {
            let src = private_dir(t.path(), if up { "src-up" } else { "src-down" });
            let dest = private_dir(t.path(), if up { "up" } else { "down" });
            fs::write(src.join(&name), "long").unwrap();
            let (from, to) = match up {
                true => (Side::Local, server()),
                false => (server(), Side::Local),
            };
            let mut s = spec(JobKind::Move, from, &src, &[&name], to, &dest);
            s.trash = Arc::new(FakeTrash::beside(&src));
            let r = run(&s, &mut Ctl::new());
            let OpOutcome::Failed(m) = &r.outcome else {
                panic!("up {up}: {r:?}");
            };
            assert!(m.contains("File name too long"), "{m}");
            assert_eq!(fs::read_to_string(src.join(&name)).unwrap(), "long");
            assert_eq!(inside(&dest), [""; 0]);
        }
    }

    /// A Mac server's source is sent with its attributes in the headers only
    /// when it says it holds `._` names on a disk that keeps attributes.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_mac_source_is_sent_another_way_only_for_dot_underscore_names() {
        let t = tempfile::tempdir().unwrap();
        for (answer_, other) in [("yes\n", true), ("", false), ("no\n", false)] {
            let plain = mac_host("0 0\n", "0 0\n");
            let f = identifying(move |a| {
                let c = remote_cmd(a).unwrap_or_default();
                if c.contains("-name '._*'") {
                    return ok(answer_);
                }
                crate::session::Cmd::run(&*plain, &a.iter().map(OsString::from).collect::<Vec<_>>())
            });
            let dest = tempfile::tempdir_in(t.path()).unwrap();
            let s = spec(
                JobKind::Copy,
                mac_side(&f),
                &p("/srv"),
                &["a"],
                Side::Local,
                dest.path(),
            );
            run(&s, &mut Ctl::new());
            let piped = f.pipe_calls()[0].join(" ");
            let headers = "COPYFILE_DISABLE=1 /usr/bin/tar --no-mac-metadata --acls -cf - ./'a'";
            assert_eq!(piped.contains(headers), other, "{piped}");
            assert_eq!(piped.contains("; tar -cf - ./'a'"), !other, "{piped}");
            assert_eq!(
                piped.contains("| tar -xpof - -C "),
                !other,
                "unchanged: {piped}"
            );
        }
    }

    /// Without an answer whether there are `._` files, nothing is sent: the
    /// usual way would leave them out without a word.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_mac_source_that_cannot_be_looked_through_is_not_sent() {
        let plain = mac_host("0 0\n", "0 0\n");
        let f = identifying(move |a| {
            if remote_cmd(a).unwrap_or_default().contains("-name '._*'") {
                return fail(1, "find: ./a/b: Permission denied\n");
            }
            crate::session::Cmd::run(&*plain, &a.iter().map(OsString::from).collect::<Vec<_>>())
        });
        let dest = tempfile::tempdir().unwrap();
        let s = spec(
            JobKind::Copy,
            mac_side(&f),
            &p("/srv"),
            &["a"],
            Side::Local,
            dest.path(),
        );
        let r = run(&s, &mut Ctl::new());
        let OpOutcome::Failed(m) = &r.outcome else {
            panic!("{r:?}");
        };
        assert!(m.contains("Permission denied"), "{m}");
        assert_eq!(f.pipe_calls().len(), 0);
    }

    /// A Mac whose tar does not know the option unpacks as before.
    #[test]
    fn a_tar_without_the_option_unpacks_as_before() {
        let t = tempfile::tempdir().unwrap();
        let old = t.path().join("old tar");
        crate::testutil::write_script(
            &old,
            "#!/bin/sh\ncase \"$*\" in *--options*) echo 'Undefined option' >&2; exit 1;; esac\necho \"old $*\"\n",
        );
        let old = String::from_utf8(sh_quote(&b(&old))).unwrap();
        let cmd = String::from_utf8(unpack_words(true, b"/s", b"tar", b"-")).unwrap();
        let cmd = cmd
            .replace("/usr/bin/tar", &old)
            .replace("else tar", &format!("else {old}"));
        let out = sh(cmd.as_bytes());
        assert!(out.status.success(), "{out:?}");
        assert_eq!(String::from_utf8_lossy(&out.stdout), "old -xpof -\n");
    }

    // ---- `._` companions, as on exFAT (HDIR-388) ----

    /// `d` with companions of `sub`, `f` and an odd name, a file of the
    /// user's beside `lone`, and one beside nothing.
    fn with_companions(t: &Path) -> PathBuf {
        use crate::apple_double::write_companion;
        let src = private_dir(t, "src");
        fs::create_dir_all(src.join("d/sub")).unwrap();
        for f in ["d/f", "d/sub/-C 'q' [한]*", "d/lone"] {
            fs::write(src.join(f), "x").unwrap();
        }
        for c in ["._d", "d/._sub", "d/._f", "d/sub/._-C 'q' [한]*"] {
            write_companion(src.join(c));
        }
        fs::write(src.join("d/._lone"), "my own text").unwrap();
        write_companion(src.join("d/._gone"));
        src
    }

    const SENT: [&str; 6] = ["._gone", "._lone", "f", "lone", "sub", "sub/-C 'q' [한]*"];

    /// What is in the folder `d`, in order (a Mac's tar takes letters apart).
    fn inside(d: &Path) -> Vec<String> {
        use unicode_normalization::UnicodeNormalization;
        let mut out = Vec::new();
        let mut todo = vec![d.to_path_buf()];
        while let Some(q) = todo.pop() {
            for e in fs::read_dir(&q).unwrap() {
                let e = e.unwrap().path();
                out.push(e.strip_prefix(d).unwrap().to_str().unwrap().nfc().collect());
                if e.is_dir() {
                    todo.push(e);
                }
            }
        }
        out.sort();
        out
    }

    fn on_exfat<T>(f: impl FnOnce() -> T) -> T {
        crate::apple_double::with_look(crate::apple_double::exfat_look, f)
    }

    #[test]
    fn an_upload_leaves_companions_out_and_a_move_takes_the_source() {
        for kind in [JobKind::Copy, JobKind::Move] {
            let t = tempfile::tempdir().unwrap();
            let src = with_companions(t.path());
            let dest = private_dir(t.path(), "dest");
            let trash = Arc::new(FakeTrash::new());
            let mut s = spec(
                kind,
                Side::Local,
                &src,
                &["d"],
                Side::Remote(crate::testutil::local_session(t.path())),
                &dest,
            );
            s.trash = Arc::clone(&trash) as Arc<dyn TrashBackend>;
            let r = on_exfat(|| run(&s, &mut Ctl::new()));
            assert_eq!(
                (r.outcome, r.copied, r.partial, r.warnings),
                (OpOutcome::Done, 1, 0, vec![]),
                "{kind:?}"
            );
            assert_eq!(inside(&dest.join("d")), SENT, "{kind:?}");
            let gone = trash.trashed.lock().unwrap().clone();
            assert_eq!(gone.len(), usize::from(kind == JobKind::Move), "{gone:?}");
        }
    }

    #[test]
    fn a_companion_chosen_with_its_file_goes_along_and_alone_it_is_sent() {
        let t = tempfile::tempdir().unwrap();
        let src = with_companions(t.path());
        let to = |dest: &Path, names: &[&str]| {
            let server = Side::Remote(crate::testutil::local_session(t.path()));
            let s = spec(JobKind::Copy, Side::Local, &src, names, server, dest);
            on_exfat(|| run(&s, &mut Ctl::new()))
        };
        let both = private_dir(t.path(), "both");
        let r = to(&both, &["._d", "d"]);
        assert_eq!((r.outcome, r.copied), (OpOutcome::Done, 1));
        assert!(!both.join("._d").exists());
        assert_eq!(inside(&both.join("d")), SENT);
        // the job is through with both of them
        let mut done = r.done_sources;
        done.sort();
        assert_eq!(done, [src.join("._d"), src.join("d")]);

        let alone = private_dir(t.path(), "alone");
        let r = to(&alone, &["._d"]);
        assert_eq!((r.outcome, r.copied), (OpOutcome::Done, 1));
        assert_eq!(inside(&alone), ["._d"]);
    }

    /// The names whose identity [`note_landed`] gives after `s` ran.
    fn known_after(s: &TransferSpec) -> Vec<String> {
        let never = AtomicBool::new(false);
        let left = note_leaving(s, &never);
        let mut r = run(s, &mut Ctl::new());
        note_landed(s, &mut r, &left, &never);
        let landed = r.tops.landed.iter();
        let mut names: Vec<String> = landed
            .map(|(source, _)| source.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn same_time(from: &Path, to: &Path) {
        let at = fs::metadata(from).unwrap().modified().unwrap();
        let file = fs::File::options().write(true).open(to).unwrap();
        file.set_modified(at).unwrap();
    }

    /// (HDIR-585) A companion goes along unsent, so one that is on the
    /// server already is none of this job's.
    #[test]
    fn a_companion_that_was_there_is_not_recorded_as_uploaded() {
        let t = tempfile::tempdir().unwrap();
        let src = with_companions(t.path());
        fs::write(src.join("f"), "1").unwrap();
        fs::copy(src.join("._d"), src.join("._f")).unwrap();
        let dest = private_dir(t.path(), "dest");
        fs::copy(src.join("._f"), dest.join("._f")).unwrap();
        same_time(&src.join("._f"), &dest.join("._f"));
        let server = Side::Remote(crate::testutil::local_session(t.path()));
        let s = spec(
            JobKind::Copy,
            Side::Local,
            &src,
            &["._f", "f"],
            server,
            &dest,
        );
        assert_eq!(on_exfat(|| known_after(&s)), ["f"]);
    }

    /// An equal file that was there and is skipped is not this job's either.
    #[test]
    fn a_skipped_upload_is_not_recorded_as_uploaded() {
        let t = tempfile::tempdir().unwrap();
        let (src, dest) = (private_dir(t.path(), "src"), private_dir(t.path(), "dest"));
        for name in ["a", "b"] {
            fs::write(src.join(name), "1").unwrap();
        }
        fs::write(dest.join("a"), "1").unwrap();
        same_time(&src.join("a"), &dest.join("a"));
        let server = Side::Remote(crate::testutil::local_session(t.path()));
        let s = spec(JobKind::Copy, Side::Local, &src, &["a", "b"], server, &dest);
        let never = AtomicBool::new(false);
        let mut r = run(&s, &mut Ctl::answering(&[ConflictAnswer::Skip]));
        note_landed(&s, &mut r, &Leaving::default(), &never);
        assert_eq!(r.tops.landed.len(), 1);
        assert_eq!(r.tops.landed[0].0, src.join("b"));
    }

    /// Two names that are one file there (a disk that folds case).
    #[test]
    fn two_sources_that_are_one_file_there_have_no_identity() {
        let t = tempfile::tempdir().unwrap();
        let (src, dest) = (private_dir(t.path(), "src"), private_dir(t.path(), "dest"));
        for name in ["a", "b", "c"] {
            fs::write(src.join(name), "1").unwrap();
            same_time(&src.join("a"), &src.join(name));
        }
        fs::copy(src.join("a"), dest.join("a")).unwrap();
        same_time(&src.join("a"), &dest.join("a"));
        fs::hard_link(dest.join("a"), dest.join("b")).unwrap();
        fs::copy(src.join("c"), dest.join("c")).unwrap();
        same_time(&src.join("c"), &dest.join("c"));
        let server = Side::Remote(crate::testutil::local_session(t.path()));
        let s = spec(
            JobKind::Copy,
            Side::Local,
            &src,
            &["a", "b", "c"],
            server,
            &dest,
        );
        let mut r = report(OpOutcome::Done);
        r.done_sources = ["a", "b", "c"].map(|n| src.join(n)).to_vec();
        note_landed(&s, &mut r, &Leaving::default(), &AtomicBool::new(false));
        assert_eq!(r.tops.landed.len(), 1);
        assert_eq!(r.tops.landed[0].0, src.join("c"));
    }

    /// Two connections to one server are one server; to two machines, two
    /// containers or two users behind one address, or where the machine does
    /// not tell, they are two.
    #[test]
    fn two_connections_are_one_server_when_the_machine_says_so() {
        use crate::testutil::{local_session_at, server_program};
        let t = tempfile::tempdir().unwrap();
        let dest = private_dir(t.path(), "dest");
        // `of` are the programs of the second login that answer otherwise
        let same = |host: &str, of: &[(&str, &str)]| {
            let other = tempfile::tempdir().unwrap();
            for (name, text) in of {
                server_program(other.path(), name, text);
            }
            let s = spec(
                JobKind::Move,
                Side::Remote(local_session_at(t.path(), "web")),
                t.path(),
                &["x"],
                Side::Remote(local_session_at(other.path(), host)),
                &dest,
            );
            matches!(route(&s).unwrap(), Route::SameHost(_))
        };
        assert!(same("web", &[]));
        assert!(!same("db", &[]), "another address");
        assert!(!same("web", &[("cat", "echo another-boot")]));
        assert!(!same("web", &[("id", "echo 4711")]), "another user");
        // a container beside the other: one kernel, another disk
        let stat = "echo 9:9";
        assert!(!same("web", &[("stat", stat)]));
        assert!(!same("web", &[("cat", "exit 1"), ("sysctl", "exit 1")]));
    }

    /// Real exFAT: what macOS puts beside each file there is neither sent, by
    /// tar or by rsync, nor missed on arrival. Makes, mounts and removes a
    /// 40 MB image in a temporary folder:
    /// `cargo test --lib real_exfat -- --ignored`
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "makes and mounts a disk image with hdiutil"]
    fn real_exfat_a_server_gets_and_gives_no_companions() {
        let image = crate::fs_ops::flush_tests::ExFat::new();
        let t = tempfile::tempdir().unwrap();
        let server = || Side::Remote(crate::testutil::local_session(t.path()));
        let there = |n: &str| t.path().join(n);
        let src = image.mount();
        let make = |name: &str| {
            let d = src.join(name);
            fs::create_dir_all(d.join("sub [x]")).unwrap();
            for f in ["-C", "sub [x]/g", "한 'd'"] {
                fs::write(d.join(f), "x").unwrap();
            }
            assert!(
                inside(&d).contains(&"sub [x]/._g".to_string()),
                "{:?}",
                inside(&d)
            );
        };
        // what is beside its files here is no file of the user's: such a
        // source is sent the usual way
        make("asked");
        let out = sh(&mac_dot_names_cmd(&b(&src), b"asked"));
        assert!(out.status.success() && out.stdout.is_empty(), "{out:?}");
        let whole = ["-C", "sub [x]", "sub [x]/g", "한 'd'"];
        let own = [
            "-C",
            "._gone",
            "._lone",
            "lone",
            "sub [x]",
            "sub [x]/g",
            "한 'd'",
        ];
        for n in ["plain", "own"] {
            make(n);
        }
        fs::write(src.join("own/lone"), "x").unwrap();
        fs::write(src.join("own/._lone"), "my own text").unwrap();
        fs::write(src.join("own/._gone"), "mine too").unwrap();

        let go = |kind, from: Side, dir: &Path, name: &str, to: Side, dest: &Path| {
            fs::create_dir(dest).unwrap();
            let trash = Arc::new(FakeTrash::beside(&src));
            let mut s = spec(kind, from, dir, &[name], to, dest);
            s.trash = Arc::clone(&trash) as Arc<dyn TrashBackend>;
            let r = run(&s, &mut Ctl::new());
            assert_eq!(
                (r.outcome, r.copied, r.partial, r.warnings),
                (OpOutcome::Done, 1, 0, vec![]),
                "{kind:?} {name}"
            );
            assert_eq!(
                trash.trashed.lock().unwrap().len(),
                usize::from(kind == JobKind::Move)
            );
        };
        go(
            JobKind::Copy,
            Side::Local,
            &src,
            "own",
            server(),
            &there("copied"),
        );
        assert_eq!(inside(&there("copied/own")), own);
        go(
            JobKind::Move,
            Side::Local,
            &src,
            "plain",
            server(),
            &there("moved"),
        );
        assert_eq!(inside(&there("moved/plain")), whole);

        // chosen with its file, the attribute file goes to the trash with it
        make("pair");
        assert!(src.join("._pair").exists());
        fs::create_dir(there("pairs")).unwrap();
        let names = ["._pair", "pair"];
        let mut s = spec(
            JobKind::Move,
            Side::Local,
            &src,
            &names,
            server(),
            &there("pairs"),
        );
        s.trash = Arc::new(FakeTrash::beside(&src));
        let r = run(&s, &mut Ctl::new());
        assert_eq!((r.outcome, r.done_sources.len()), (OpOutcome::Done, 2));
        for n in names {
            assert!(fs::symlink_metadata(src.join(n)).is_err(), "{n} is left");
        }
        assert_eq!(inside(&there("pairs")).len(), whole.len() + 1);

        // back: each file gets its companion, and none is said to be missing
        let back = src.join("back");
        go(
            JobKind::Copy,
            server(),
            &there("moved"),
            "plain",
            Side::Local,
            &back,
        );
        assert!(inside(&back.join("plain")).contains(&"sub [x]/._g".to_string()));

        // from a server's folder with `._` files of its own: here a genuine
        // one can only be the attributes of the file it is beside, any other
        // is a file
        let theirs = private_dir(t.path(), "theirs");
        fs::create_dir_all(theirs.join("genuine")).unwrap();
        fs::create_dir_all(theirs.join("text")).unwrap();
        let genuine = apple_double_bytes(t.path());
        fs::write(theirs.join("genuine/x"), "x").unwrap();
        fs::write(theirs.join("genuine/._x"), &genuine).unwrap();
        for (n, holds) in [("x", "x"), ("._x", "my own text"), ("._alone", "alone")] {
            fs::write(theirs.join("text").join(n), holds).unwrap();
        }
        let got = src.join("got text");
        go(JobKind::Copy, server(), &theirs, "text", Side::Local, &got);
        for (n, holds) in [("x", "x"), ("._x", "my own text"), ("._alone", "alone")] {
            assert_eq!(fs::read_to_string(got.join("text").join(n)).unwrap(), holds);
        }
        let got = src.join("got genuine");
        fs::create_dir(&got).unwrap();
        let s = spec(
            JobKind::Move,
            server(),
            &theirs,
            &["genuine"],
            Side::Local,
            &got,
        );
        let r = run(&s, &mut Ctl::new());
        assert_eq!(
            (r.outcome, r.partial),
            (OpOutcome::Done, 1),
            "{:?}",
            r.warnings
        );
        assert!(theirs.join("genuine/._x").exists(), "the source stays");
        run_ok(
            "[ \"$(/usr/bin/xattr -p user.hdir genuine/x)\" = value ]",
            &got,
        );

        // some of them on a disk that keeps attributes: those must not be lost
        let root = src.parent().unwrap();
        fs::write(root.join("._mine"), "mine").unwrap();
        let out = sh(&mac_dot_names_cmd(
            &b(root.parent().unwrap()),
            &os_bytes(root.file_name().unwrap()),
        ));
        assert_eq!(out.stdout, b"yes\n", "{out:?}");

        // the rsync that every Mac has
        // the rsync that every Mac has
        let no = AtomicBool::new(false);
        let list = rsync_leaves_out(&src, &["own".into()], &no)
            .unwrap()
            .unwrap();
        fs::create_dir(there("synced")).unwrap();
        let mut rule = OsString::from("--exclude-from=");
        rule.push(list.path());
        let out = std::process::Command::new("/usr/bin/rsync")
            .args([rule, "-rlpt".into(), "--".into()])
            .args([src.join("own"), there("synced")])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(inside(&there("synced/own")), own);
    }

    #[test]
    fn a_companion_is_not_counted_nor_sized() {
        let t = tempfile::tempdir().unwrap();
        let d = with_companions(t.path()).join("d");
        let no = AtomicBool::new(false);
        // one more: `d` itself
        let all = inside(&d).len() as u64 + 1;
        assert_eq!(local_count(&d, &no), Some(all), "another disk");
        on_exfat(|| {
            assert_eq!(local_count(&d, &no), Some(SENT.len() as u64 + 1));
            // three of one byte, the user's text and the one beside nothing
            assert_eq!(scan_local(&d, &no), Some(3 + 11 + 9));
        });
        let stop = AtomicBool::new(true);
        assert_eq!(on_exfat(|| local_count(&d, &stop)), None);
    }

    /// The kind of an entry comes from the listing: one that is a link by the
    /// time its turn comes is sent as that, and not looked into.
    #[test]
    fn a_folder_that_became_a_link_is_not_entered() {
        const FOLDERS: [&str; 6] = ["1", "2", "3", "4", "5", "6"];
        let t = tempfile::tempdir().unwrap();
        let src = with_companions(t.path());
        let outside = private_dir(t.path(), "outside");
        fs::write(outside.join("secret"), "x").unwrap();
        for n in FOLDERS {
            fs::create_dir(src.join("d").join(n)).unwrap();
        }
        // the first `._` file of `d` that is looked at makes them all links:
        // in whatever order they come, some are not entered yet
        let look: fn(&Path) -> Option<crate::apple_double::Look> = |p| {
            let d = p.parent().unwrap();
            for n in FOLDERS {
                if fs::remove_dir(d.join(n)).is_ok() {
                    std::os::unix::fs::symlink("../../outside", d.join(n)).unwrap();
                }
            }
            crate::apple_double::exfat_look(p)
        };
        let no = AtomicBool::new(false);
        let tree = crate::apple_double::with_look(look, || {
            Apart::look(&src, std::ffi::OsStr::new("d"), &no)
        });
        let sent = tree.unwrap().sent;
        assert!(src.join("d/1/secret").exists(), "a link now");
        assert!(sent.iter().any(|p| p.ends_with("d/1")), "{sent:?}");
        assert!(!sent.iter().any(|p| p.ends_with("secret")), "{sent:?}");
    }

    #[test]
    fn a_tree_without_companions_is_left_to_tar() {
        let t = tempfile::tempdir().unwrap();
        let src = with_companions(t.path());
        let no = AtomicBool::new(false);
        let d = std::ffi::OsStr::new("d");
        assert!(sent_list(&src, d, &no).unwrap().is_none(), "another disk");
        let list = on_exfat(|| sent_list(&src, d, &no)).unwrap().unwrap();
        let text = fs::read_to_string(list.path()).unwrap();
        let mut names: Vec<&str> = text.split_terminator('\0').collect();
        assert_eq!(names[0], "./d", "a folder comes before what is in it");
        names.sort();
        let mut want: Vec<String> = SENT.iter().map(|n| format!("./d/{n}")).collect();
        want.insert(0, "./d".into());
        want.sort();
        assert_eq!(names, want);
        // tar tells better what it cannot read
        let gone = std::ffi::OsStr::new("gone");
        assert!(on_exfat(|| sent_list(&src, gone, &no)).unwrap().is_none());
    }

    #[test]
    fn a_local_destination_reached_through_a_link_is_used_by_its_real_path() {
        let t = tempfile::tempdir().unwrap();
        let real = private_dir(t.path(), "real");
        std::os::unix::fs::symlink(&real, t.path().join("via")).unwrap();
        let f = host(&[], &[], "0\x000\x00");
        let s = spec(
            JobKind::Copy,
            Side::Remote(session(Arc::clone(&f))),
            &p("/srv"),
            &["a"],
            Side::Local,
            &t.path().join("via"),
        );
        assert_eq!(run(&s, &mut Ctl::new()).outcome, OpOutcome::Done);
        let staged = PathBuf::from(&scp_pairs(&f)[0].1);
        assert_eq!(
            staged.parent(),
            Some(fs::canonicalize(&real).unwrap().as_path())
        );
        assert_eq!(fs::read(real.join("a")).unwrap(), b"new");
    }

    #[test]
    fn a_folder_changed_deep_inside_during_a_move_is_kept() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir_all(t.path().join("d/sub")).unwrap();
        fs::write(t.path().join("d/sub/f"), "abc").unwrap();
        let inner = t.path().join("d/sub/f");
        let sent = Arc::new(AtomicBool::new(false));
        let s2 = Arc::clone(&sent);
        let f = identifying(move |a| {
            if a[0] == "pipe" {
                fs::write(&inner, "xyz").unwrap(); // same size, edited meanwhile
                s2.store(true, Ordering::SeqCst);
                return ok("");
            }
            let c = remote_cmd(a).unwrap_or_default();
            if c.contains("ls -dn --") {
                return ok("0\n"); // no ACLs
            }
            if c.contains("for f do printf .") {
                return ok("3\n"); // all arrived
            }
            if c.starts_with("if [ -L '") && !c.ends_with("|| exit 46") {
                return code(if s2.load(Ordering::SeqCst) {
                    IS_DIR
                } else {
                    NOT_THERE
                });
            }
            answer(c, &[], &[], "")
        });
        let trash = Arc::new(FakeTrash::new());
        let mut s = spec(
            JobKind::Move,
            Side::Local,
            t.path(),
            &["d"],
            Side::Remote(session(Arc::clone(&f))),
            &p("/dst"),
        );
        s.trash = Arc::clone(&trash) as Arc<dyn TrashBackend>;
        let r = run(&s, &mut Ctl::new());
        assert!(sent.load(Ordering::SeqCst));
        assert_eq!((r.outcome, r.partial), (OpOutcome::Done, 1));
        assert!(r.warnings[0].contains("바뀌었거나"), "{:?}", r.warnings);
        assert!(trash.trashed.lock().unwrap().is_empty());
        assert_eq!(fs::read(t.path().join("d/sub/f")).unwrap(), b"xyz");
    }

    #[test]
    fn real_a_folder_appearing_right_before_ln_gets_nothing_put_inside() {
        let t = tempfile::tempdir().unwrap();
        let dest = private_dir(t.path(), "dest");
        let (dir, stage, sp) = stage_in(&dest);
        fs::write(sp.join("f"), "mine").unwrap();
        let to = cat(&[&dir, b"/f"]);
        let from = cat(&[&stage, b"/f"]);
        // someone makes `f` a directory between the last check and `ln`
        let script = cat(&[
            b"ln() { mkdir -- ",
            &sh_quote(&to),
            b"; command ln \"$@\"; }; ",
            &place_cmd(&crate::testutil::local_os(), &from, &to, &stage, false),
        ]);
        assert_eq!(sh(&script).status.code(), Some(APPEARED));
        assert_eq!(
            fs::read_dir(dest.join("f")).unwrap().count(),
            0,
            "nothing inside"
        );
        assert_eq!(fs::read(sp.join("f")).unwrap(), b"mine");
    }

    #[test]
    fn a_failed_same_server_move_puts_the_source_back_without_replacing() {
        let f = identifying(|a| {
            let c = remote_cmd(a).unwrap_or_default();
            if c.ends_with("|| exit 46") {
                return code(APPEARED);
            }
            answer(c, &[], &[], "")
        });
        let sess = session(Arc::clone(&f));
        let s = spec(
            JobKind::Move,
            Side::Remote(Arc::clone(&sess)),
            &p("/srv"),
            &["b"],
            Side::Remote(sess),
            &p("/dst"),
        );
        let r = run(&s, &mut Ctl::new());
        assert_eq!((r.outcome, r.skipped), (OpOutcome::Done, 1));
        let cmds = f.remote_cmds();
        let back = String::from_utf8(unmove_cmd(
            &RemoteOs::Linux,
            STAGE.as_bytes(),
            b"b",
            b"/srv/b",
        ));
        assert!(
            cmds.contains(&back.unwrap()),
            "put back without replacing: {cmds:?}"
        );
        assert!(
            !cmds.iter().any(|c| c.starts_with("rm -rf")),
            "the stage holds the source: {cmds:?}"
        );
    }

    #[test]
    fn a_same_server_move_that_fails_never_removes_the_stage_recursively() {
        let f = identifying(|a| {
            let c = remote_cmd(a).unwrap_or_default();
            if c.contains("; mv -- ./'b' ") {
                return code(255); // connection lost mid-move
            }
            answer(c, &[], &[], "")
        });
        let sess = session(Arc::clone(&f));
        let s = spec(
            JobKind::Move,
            Side::Remote(Arc::clone(&sess)),
            &p("/srv"),
            &["b"],
            Side::Remote(sess),
            &p("/dst"),
        );
        let r = run(&s, &mut Ctl::new());
        assert!(matches!(r.outcome, OpOutcome::Failed(_)), "{:?}", r.outcome);
        assert!(!f.remote_cmds().iter().any(|c| c.starts_with("rm -rf")));
        assert!(
            r.warnings[0].contains("임시 폴더에 남았을 수 있음"),
            "{:?}",
            r.warnings
        );
    }

    #[test]
    fn esc_while_checking_the_source_before_a_move_stops_it() {
        let t = tempfile::tempdir().unwrap();
        let c = Ctl::new();
        let flag = Arc::clone(&c.cancel);
        let f = identifying(move |a| {
            if a[0] == "pipe" {
                return ok("");
            }
            let cm = remote_cmd(a).unwrap_or_default();
            if cm.contains("| cksum") {
                flag.store(true, Ordering::SeqCst);
                return CmdOutput {
                    code: None,
                    stdout: vec![],
                    stderr: cancelled_msg().as_bytes().to_vec(),
                };
            }
            answer(cm, &[], &[], "0\x000\x00")
        });
        let s = spec(
            JobKind::Move,
            Side::Remote(session(Arc::clone(&f))),
            &p("/srv"),
            &["a"],
            Side::Local,
            t.path(),
        );
        let mut c = c;
        let r = run(&s, &mut c);
        assert_eq!(r.outcome, OpOutcome::Cancelled);
        assert!(f.pipe_calls().is_empty());
        assert!(
            f.cancellable
                .lock()
                .unwrap()
                .iter()
                .any(|a| remote_cmd(a).is_some_and(|c| c.contains("| cksum"))),
            "the source check goes through the cancellable runner"
        );
    }

    #[test]
    fn a_folder_into_itself_is_refused_on_one_host_reached_twice() {
        let fa = host(&[], &[], "");
        let fb = host(&[], &[], "");
        let twin = RemoteSession::new(
            "again".into(),
            crate::remote::SshTarget {
                host: "prod-web".into(),
                port: None,
                control_path: p("/tmp/hdir-1/cm-again"),
            },
            RemoteOs::Linux,
            crate::remote::ScpMode::Sftp,
            Arc::clone(&fb) as Arc<dyn crate::session::Cmd>,
        );
        let s = spec(
            JobKind::Copy,
            Side::Remote(session(Arc::clone(&fa))),
            &p("/srv"),
            &["d"],
            Side::Remote(Arc::new(twin)),
            &p("/srv/d/inner"),
        );
        let r = run(&s, &mut Ctl::new());
        assert!(matches!(&r.outcome, OpOutcome::Failed(m) if m.contains("그 안으로")));
    }

    #[test]
    fn real_a_staged_link_is_recreated_and_never_replaces_a_file() {
        for os in [RemoteOs::Bsd, crate::testutil::local_os()] {
            let t = tempfile::tempdir().unwrap();
            let dest = private_dir(t.path(), "dest");
            let (dir, stage, sp) = stage_in(&dest);
            std::os::unix::fs::symlink("target\nwith newline", sp.join("ln")).unwrap();
            let to = cat(&[&dir, b"/ln"]);
            let from = cat(&[&stage, b"/ln"]);
            let out = sh(&place_cmd(&os, &from, &to, &stage, false));
            assert!(out.status.success(), "{os:?} {out:?}");
            assert_eq!(
                fs::read_link(dest.join("ln")).unwrap(),
                PathBuf::from("target\nwith newline")
            );
            assert!(!sp.exists());
            // a file took the name meanwhile: kept
            let (dir, stage, sp) = stage_in(&dest);
            std::os::unix::fs::symlink("x", sp.join("f")).unwrap();
            let to = cat(&[&dir, b"/f"]);
            let from = cat(&[&stage, b"/f"]);
            let script = cat(&[
                // past the first check: the file appears right before ln
                b"ln() { printf theirs > ",
                &sh_quote(&to),
                b"; command ln \"$@\"; }; ",
                &place_cmd(&os, &from, &to, &stage, false)[..],
            ]);
            assert_eq!(sh(&script).status.code(), Some(APPEARED), "{os:?}");
            assert_eq!(fs::read(dest.join("f")).unwrap(), b"theirs");
        }
    }

    #[test]
    fn real_a_folder_never_ends_up_inside_one_that_appeared() {
        let t = tempfile::tempdir().unwrap();
        let dest = private_dir(t.path(), "dest");
        let (dir, stage, sp) = stage_in(&dest);
        fs::create_dir(sp.join("d")).unwrap();
        fs::write(sp.join("d/x"), "mine").unwrap();
        let to = cat(&[&dir, b"/d"]);
        let from = cat(&[&stage, b"/d"]);
        // without -T: `d` appears as a directory right before the rename
        let script = cat(&[
            b"m=0; mv() { if [ $m = 0 ]; then m=1; mkdir -- ",
            &sh_quote(&to),
            b"; fi; command mv \"$@\"; }; ",
            &place_cmd(&RemoteOs::Bsd, &from, &to, &stage, false),
        ]);
        assert_eq!(sh(&script).status.code(), Some(APPEARED));
        assert_eq!(
            fs::read_dir(dest.join("d")).unwrap().count(),
            0,
            "theirs, empty"
        );
        assert_eq!(
            fs::read(sp.join("d/x")).unwrap(),
            b"mine",
            "ours back in the stage"
        );
    }

    #[test]
    fn real_putting_a_moved_source_back_never_replaces_a_new_one() {
        let t = tempfile::tempdir().unwrap();
        let dest = private_dir(t.path(), "dest");
        let src_dir = private_dir(t.path(), "src");
        let (_, stage, sp) = stage_in(&dest);
        fs::write(sp.join("b"), "moved").unwrap();
        let src = b(&src_dir.join("b"));
        fs::write(src_dir.join("b"), "new one").unwrap();
        let os = crate::testutil::local_os();
        assert_eq!(
            sh(&unmove_cmd(&os, &stage, b"b", &src)).status.code(),
            Some(APPEARED)
        );
        assert_eq!(fs::read(src_dir.join("b")).unwrap(), b"new one");
        assert_eq!(
            fs::read(sp.join("b")).unwrap(),
            b"moved",
            "kept in the stage"
        );
        // free again: it goes back and the stage goes
        fs::remove_file(src_dir.join("b")).unwrap();
        assert!(sh(&unmove_cmd(&os, &stage, b"b", &src)).status.success());
        assert_eq!(fs::read(src_dir.join("b")).unwrap(), b"moved");
        assert!(!sp.exists());
        // nothing staged: only the stage goes
        let (_, stage, sp) = stage_in(&dest);
        assert!(sh(&unmove_cmd(&os, &stage, b"b", &src)).status.success());
        assert!(!sp.exists());
    }

    #[test]
    fn real_a_folder_on_this_os_is_never_placed_over_one_that_appeared() {
        let t = tempfile::tempdir().unwrap();
        let dest = private_dir(t.path(), "dest");
        let (dir, stage, sp) = stage_in(&dest);
        fs::create_dir(sp.join("d")).unwrap();
        fs::write(sp.join("d/x"), "mine").unwrap();
        let to = cat(&[&dir, b"/d"]);
        let from = cat(&[&stage, b"/d"]);
        let script = cat(&[
            b"m=0; mv() { if [ $m = 0 ]; then m=1; mkdir -- ",
            &sh_quote(&to),
            b"; fi; command mv \"$@\"; }; ",
            &place_cmd(&crate::testutil::local_os(), &from, &to, &stage, false),
        ]);
        assert_eq!(sh(&script).status.code(), Some(APPEARED));
        assert_eq!(
            fs::read_dir(dest.join("d")).unwrap().count(),
            0,
            "theirs, empty"
        );
        assert_eq!(fs::read(sp.join("d/x")).unwrap(), b"mine");
    }

    #[test]
    fn real_special_files_are_not_placed_without_a_safe_rename() {
        let t = tempfile::tempdir().unwrap();
        let dest = private_dir(t.path(), "dest");
        let (dir, stage, sp) = stage_in(&dest);
        let fifo = sp.join("p");
        let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let to = cat(&[&dir, b"/p"]);
        let from = cat(&[&stage, b"/p"]);
        for os in [RemoteOs::Bsd, RemoteOs::Linux] {
            assert_eq!(
                sh(&place_cmd(&os, &from, &to, &stage, false)).status.code(),
                Some(NO_SAFE_RENAME),
                "{os:?}"
            );
        }
        assert!(!dest.join("p").exists());
    }

    #[test]
    fn real_a_shared_sticky_destination_is_refused_without_gnu_tools() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let shared = private_dir(t.path(), "shared");
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o1700)).unwrap();
        let out = sh(&stage_cmd(&RemoteOs::Bsd, &b(&shared)));
        assert_eq!(out.status.code(), Some(UNSAFE_DIR));
        assert_eq!(fs::read_dir(&shared).unwrap().count(), 0);
        if cfg!(target_os = "linux") {
            let out = sh(&stage_cmd(&RemoteOs::Linux, &b(&shared)));
            assert!(out.status.success(), "-T makes sticky dirs fine: {out:?}");
        }
    }

    #[test]
    fn a_folder_sent_into_itself_through_another_name_is_refused() {
        // "ssh localhost": the remote destination is inside the local source
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("d");
        fs::create_dir_all(d.join("inner")).unwrap();
        let id = {
            use std::os::unix::fs::MetadataExt;
            let m = fs::metadata(&d).unwrap();
            format!("{}:{}", m.dev(), m.ino())
        };
        let f = identifying(move |a| {
            if a[0] == "pipe" {
                return ok("");
            }
            let c = remote_cmd(a).unwrap_or_default();
            if c.contains("; c=$(pwd -P && echo x)") {
                return ok(&format!("7:7\n{id}\n2:2\n"));
            }
            answer(c, &[], &[], "")
        });
        let s = spec(
            JobKind::Copy,
            Side::Local,
            t.path(),
            &["d"],
            Side::Remote(session(Arc::clone(&f))),
            &p("/alias/d/inner"),
        );
        let r = run(&s, &mut Ctl::new());
        assert_eq!(
            r.outcome,
            OpOutcome::Failed("d: 폴더를 그 안으로 보낼 수 없음".into())
        );
        assert!(f.pipe_calls().is_empty());
    }

    #[test]
    fn hosts_with_different_boot_ids_are_never_the_same_machine() {
        assert!(maybe_same_host(Some("a"), Some("a")));
        assert!(!maybe_same_host(Some("a"), Some("b")));
        // unknown on either side: the dev:inode check still runs
        assert!(maybe_same_host(None, Some("b")));
        assert!(maybe_same_host(Some("a"), None));
    }

    #[test]
    fn a_folder_on_another_machine_with_matching_ids_is_sent() {
        // a cloned VM: the destination's parent has the source's dev:inode,
        // but the machine booted separately
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("d");
        fs::create_dir_all(&d).unwrap();
        let id = {
            use std::os::unix::fs::MetadataExt;
            let m = fs::metadata(&d).unwrap();
            format!("{}:{}", m.dev(), m.ino())
        };
        assert!(local_host_id().is_some(), "this machine tells its boot id");
        let f = identifying(move |a| {
            if a[0] == "pipe" {
                return ok("");
            }
            let c = remote_cmd(a).unwrap_or_default();
            if c.contains("; c=$(pwd -P && echo x)") {
                return ok(&format!("7:7\n{id}\n2:2\n"));
            }
            if c == String::from_utf8_lossy(HOST_ID_CMD) {
                return ok("another-boot\n");
            }
            if c.contains("for f do printf .") {
                return ok("1\n");
            }
            answer(c, &[], &[], "")
        });
        let s = spec(
            JobKind::Copy,
            Side::Local,
            t.path(),
            &["d"],
            Side::Remote(session(Arc::clone(&f))),
            &p("/clone/d/inner"),
        );
        let r = run(&s, &mut Ctl::new());
        assert_eq!(r.outcome, OpOutcome::Done, "{:?}", r.warnings);
        assert_eq!(f.pipe_calls().len(), 1);
    }

    #[test]
    fn a_copied_folder_that_lost_entries_is_partial() {
        // `a` and `A` became one on a destination that ignores case
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("d")).unwrap();
        fs::write(t.path().join("d/a"), "1").unwrap();
        fs::write(t.path().join("d/b"), "2").unwrap();
        let f = identifying(move |a| {
            if a[0] == "pipe" {
                return ok("");
            }
            let c = remote_cmd(a).unwrap_or_default();
            if c.contains("for f do printf .") {
                return ok("2\n"); // d and one file, 3 were sent
            }
            answer(c, &[], &[], "")
        });
        let s = spec(
            JobKind::Copy,
            Side::Local,
            t.path(),
            &["d"],
            Side::Remote(session(Arc::clone(&f))),
            &p("/dst"),
        );
        let r = run(&s, &mut Ctl::new());
        assert_eq!((r.outcome, r.copied, r.partial), (OpOutcome::Done, 0, 1));
        assert!(
            r.warnings
                .iter()
                .any(|w| w.contains("대소문자") && w.contains('d')),
            "{:?}",
            r.warnings
        );
    }

    #[test]
    fn a_copied_folder_whose_count_cannot_be_read_is_partial() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("d")).unwrap();
        for answer_count in [fail(1, "find: denied\n"), ok("not a number\n")] {
            let f = identifying(move |a| {
                if a[0] == "pipe" {
                    return ok("");
                }
                let c = remote_cmd(a).unwrap_or_default();
                if c.contains("for f do printf .") {
                    return answer_count.clone();
                }
                answer(c, &[], &[], "")
            });
            let s = spec(
                JobKind::Copy,
                Side::Local,
                t.path(),
                &["d"],
                Side::Remote(session(Arc::clone(&f))),
                &p("/dst"),
            );
            let r = run(&s, &mut Ctl::new());
            assert_eq!((r.copied, r.partial), (0, 1));
            assert!(
                r.warnings.iter().any(|w| w.contains("맞춰 보지 못함")),
                "{:?}",
                r.warnings
            );
        }
    }

    #[test]
    fn real_host_id_command_matches_the_local_one() {
        let out = sh(HOST_ID_CMD);
        assert!(out.status.success(), "{out:?}");
        let id = String::from_utf8(out.stdout).unwrap().trim().to_string();
        assert!(!id.is_empty());
        assert_eq!(local_host_id().as_deref(), Some(id.as_str()));
    }

    #[test]
    fn real_destination_parents_and_folder_ids_line_up() {
        let t = tempfile::tempdir().unwrap();
        let inner = t.path().join("d/inner");
        fs::create_dir_all(&inner).unwrap();
        fs::write(t.path().join("f"), "x").unwrap();
        let os = crate::testutil::local_os();
        let out = sh(&chain_cmd(&os, &b(&inner)));
        assert!(out.status.success(), "{out:?}");
        let remote: Vec<String> = String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        assert_eq!(remote, dest_chain(&Side::Local, &inner).unwrap());
        let out = sh(&dir_id_cmd(&os, &b(&t.path().join("d"))));
        let did = String::from_utf8(out.stdout).unwrap().trim().to_string();
        assert!(remote.contains(&did), "d is a parent of d/inner");
        assert_eq!(
            Some(did),
            dir_id(&Side::Local, &t.path().join("d")).unwrap()
        );
        assert!(
            sh(&dir_id_cmd(&os, &b(&t.path().join("f"))))
                .stdout
                .is_empty()
        );
        assert_eq!(dir_id(&Side::Local, &t.path().join("f")).unwrap(), None);
    }

    #[test]
    fn a_quarantine_reply_must_be_a_plain_prefixed_name() {
        assert_eq!(
            parse_quarantine(b".hdir-del.Ab12\0"),
            Some(b".hdir-del.Ab12".to_vec())
        );
        for bad in [
            &b".hdir-del.\0"[..],
            b"../x\0",
            b".hdir-del.a/b\0",
            b"/tmp/.hdir-del.a\0",
            b".hdir-del.a",
            b".hdir-del.a\0junk",
            b"",
        ] {
            assert_eq!(parse_quarantine(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn real_a_set_aside_source_keeps_its_fingerprint_until_it_changes() {
        let t = tempfile::tempdir().unwrap();
        let src = private_dir(t.path(), "src");
        fs::create_dir_all(src.join("d it's/sub")).unwrap();
        fs::write(src.join("d it's/sub/f"), "abc").unwrap();
        let os = crate::testutil::local_os();
        let name = OsString::from("d it's");
        let remote = |dir: &Path| {
            let out = sh(&stamp_cmd(&os, &b(dir), b"d it's"));
            assert!(out.status.success(), "{out:?}");
            let s = String::from_utf8(out.stdout).unwrap();
            let (c, t) = s.trim().split_once(' ').unwrap();
            (c.to_string(), t.to_string())
        };
        let tree = |s: String| s.split_once(' ').unwrap().1.to_string();
        let no = AtomicBool::new(false);
        let (c0, t0) = remote(&src);
        let l0 = stamp(&Side::Local, &src, &name, &no).unwrap();
        // a stale ctime (the item changed): refused, nothing moved
        let out = sh(&quarantine_cmd(&os, &b(&src), b"d it's", b"1.000000000"));
        assert_eq!(out.status.code(), Some(SOURCE_CHANGED));
        assert!(src.join("d it's").exists());
        let out = sh(&quarantine_cmd(&os, &b(&src), b"d it's", c0.as_bytes()));
        assert!(out.status.success(), "{out:?}");
        let q = parse_quarantine(&out.stdout).expect("quarantine dir");
        let qdir = src.join(String::from_utf8(q).unwrap());
        assert!(!src.join("d it's").exists() && qdir.join("d it's/sub/f").exists());
        assert_eq!(remote(&qdir).1, t0, "a rename keeps the tree part");
        assert_eq!(
            tree(stamp(&Side::Local, &qdir, &name, &no).unwrap()),
            tree(l0),
            "locally too"
        );
        fs::write(qdir.join("d it's/sub/f"), "xyz").unwrap();
        assert_ne!(remote(&qdir).1, t0, "a change below still shows");
        // a missing source: nothing is created, the command fails
        let out = sh(&quarantine_cmd(&os, &b(&src), b"gone", b"0"));
        assert!(!out.status.success());
        assert_eq!(
            fs::read_dir(&src).unwrap().count(),
            1,
            "only the first quarantine dir"
        );
    }

    #[test]
    fn real_a_top_file_edited_with_its_mtime_restored_is_caught() {
        let t = tempfile::tempdir().unwrap();
        let src = private_dir(t.path(), "src");
        let f = src.join("f");
        fs::write(&f, "abc").unwrap();
        let os = crate::testutil::local_os();
        let no = AtomicBool::new(false);
        let name = OsString::from("f");
        let l0 = stamp(&Side::Local, &src, &name, &no).unwrap();
        let out = sh(&stamp_cmd(&os, &b(&src), b"f"));
        let c0 = String::from_utf8(out.stdout)
            .unwrap()
            .split_once(' ')
            .unwrap()
            .0
            .to_string();
        let mtime = fs::metadata(&f).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&f, "xyz").unwrap(); // same size
        fs::File::options()
            .write(true)
            .open(&f)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
        assert_ne!(
            stamp(&Side::Local, &src, &name, &no).unwrap(),
            l0,
            "local sees it"
        );
        let out = sh(&quarantine_cmd(&os, &b(&src), b"f", c0.as_bytes()));
        assert_eq!(out.status.code(), Some(SOURCE_CHANGED), "remote refuses it");
        assert!(f.exists());
    }

    #[test]
    fn real_a_source_folder_others_can_swap_is_not_deleted_from() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let open = private_dir(t.path(), "open");
        fs::write(open.join("f"), "x").unwrap();
        fs::set_permissions(&open, fs::Permissions::from_mode(0o777)).unwrap();
        let os = crate::testutil::local_os();
        let out = sh(&stamp_cmd(&os, &b(&open), b"f"));
        let c0 = String::from_utf8(out.stdout)
            .unwrap()
            .split_once(' ')
            .unwrap()
            .0
            .to_string();
        let out = sh(&quarantine_cmd(&os, &b(&open), b"f", c0.as_bytes()));
        assert_eq!(out.status.code(), Some(UNSAFE_DIR));
        assert!(open.join("f").exists());
        assert_eq!(fs::read_dir(&open).unwrap().count(), 1);
    }

    #[test]
    fn a_remote_source_is_deleted_from_its_quarantine_only() {
        let t = tempfile::tempdir().unwrap();
        let f = host(&[], &[], "0\x000\x00");
        let s = spec(
            JobKind::Move,
            Side::Remote(session(Arc::clone(&f))),
            &p("/srv"),
            &["a"],
            Side::Local,
            t.path(),
        );
        let r = run(&s, &mut Ctl::new());
        assert_eq!(
            (r.outcome, r.copied),
            (OpOutcome::Done, 1),
            "{:?}",
            r.warnings
        );
        let cmds = f.remote_cmds();
        let qi = cmds
            .iter()
            .position(|c| {
                c.starts_with("cd -- '/srv' || exit 1; d0=") && c.contains("mktemp -d .hdir-del.")
            })
            .expect("set aside first");
        let stamps: Vec<usize> = (0..cmds.len())
            .filter(|&i| cmds[i].contains("| cksum"))
            .collect();
        assert_eq!(stamps.len(), 2);
        assert!(stamps[1] > qi && cmds[stamps[1]].starts_with("cd -- '/srv/.hdir-del.Q1'"));
        let rm = cmds
            .iter()
            .position(|c| c.contains("rm -rf"))
            .expect("deleted");
        assert!(rm > stamps[1]);
        assert!(cmds[rm].contains("/srv/.hdir-del.Q1"), "{}", cmds[rm]);
        assert!(cmds.iter().any(|c| c == "rmdir -- '/srv/.hdir-del.Q1'"));
    }

    #[test]
    fn a_remote_source_changed_by_the_time_it_is_set_aside_goes_back() {
        let t = tempfile::tempdir().unwrap();
        let stamps = Arc::new(Mutex::new(vec!["1 2\n", "9 9\n"]));
        let s2 = Arc::clone(&stamps);
        let f = identifying(move |a| {
            if a[0] == "pipe" {
                return fake_scp(a);
            }
            let c = remote_cmd(a).unwrap_or_default();
            if c.contains("| cksum") {
                return ok(s2.lock().unwrap().remove(0));
            }
            answer(c, &[], &[], "0\x000\x00")
        });
        let s = spec(
            JobKind::Move,
            Side::Remote(session(Arc::clone(&f))),
            &p("/srv"),
            &["a"],
            Side::Local,
            t.path(),
        );
        let r = run(&s, &mut Ctl::new());
        assert_eq!((r.outcome, r.partial), (OpOutcome::Done, 1));
        let back = String::from_utf8(place_cmd(
            &RemoteOs::Linux,
            b"/srv/.hdir-del.Q1/a",
            b"/srv/a",
            b"/srv/.hdir-del.Q1",
            false,
        ))
        .unwrap();
        let cmds = f.remote_cmds();
        assert!(cmds.contains(&back), "put back without replacing: {cmds:?}");
        assert!(
            !cmds.iter().any(|c| c.contains("rm -rf")),
            "nothing deleted"
        );
    }

    #[test]
    fn real_the_home_or_a_parent_of_it_is_never_set_aside() {
        let t = tempfile::tempdir().unwrap();
        let src = private_dir(t.path(), "src");
        fs::create_dir_all(src.join("top/me")).unwrap();
        fs::create_dir(src.join("other")).unwrap();
        let os = crate::testutil::local_os();
        let home = fs::canonicalize(src.join("top/me")).unwrap();
        let run_q = |name: &[u8]| {
            let st = sh(&stamp_cmd(&os, &b(&src), name));
            let c0 = String::from_utf8(st.stdout)
                .unwrap()
                .split_once(' ')
                .unwrap()
                .0
                .to_string();
            let script = cat(&[
                b"HOME=",
                &sh_quote(&b(&home)),
                b"; export HOME; ",
                &quarantine_cmd(&os, &b(&src), name, c0.as_bytes()),
            ]);
            sh(&script)
        };
        let protected = crate::remote::DELETE_PROTECTED;
        assert_eq!(
            run_q(b"top").status.code(),
            Some(protected),
            "a parent of the home"
        );
        assert_eq!(
            run_q(b"top/me").status.code(),
            Some(protected),
            "the home itself"
        );
        assert!(src.join("top/me").is_dir(), "nothing moved");
        assert!(
            run_q(b"other").status.success(),
            "an unrelated folder is fine"
        );
    }

    /// It may take hours. What is left is not put back: half of a folder
    /// under its old name would pass for the whole.
    #[test]
    fn the_delete_of_a_remote_source_is_stopped_by_esc() {
        let t = tempfile::tempdir().unwrap();
        let f = host(&[], &[], "0\x000\x00");
        let streams = crate::testutil::FakeStreamCmd::new();
        let (entered, child) = (streams.entered(), streams.child());
        f.streams_of("rm -rf", streams);
        let s = spec(
            JobKind::Move,
            Side::Remote(session(Arc::clone(&f))),
            &p("/srv"),
            &["a"],
            Side::Local,
            t.path(),
        );
        let mut ctl = Ctl::new();
        let cancel = Arc::clone(&ctl.cancel);
        let esc = std::thread::spawn(move || {
            let limit = std::time::Duration::from_secs(20);
            entered.recv_timeout(limit).expect("the delete began");
            cancel.store(true, Ordering::SeqCst);
            let start = std::time::Instant::now();
            while !child.killed() && start.elapsed() < limit {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let killed = child.killed();
            // (else the transfer would wait for it)
            child.end(Some(0));
            killed
        });
        let r = run(&s, &mut ctl);
        assert!(esc.join().unwrap(), "the delete was not stopped");
        assert_eq!((r.copied, r.partial), (0, 1), "{:?}", r.warnings);
        let w = &r.warnings[0];
        assert_eq!(
            w,
            "a: 취소함 · 복사는 끝났고 원본은 일부나 전부가 지워졌을 수 있음 · 남은 원본: /srv/.hdir-del.Q1/a"
        );
        let cmds = f.remote_cmds();
        let back = |c: &String| c.starts_with("if [ -e '/srv/a' ]");
        assert!(!cmds.iter().any(back), "{cmds:?}");
    }

    #[test]
    fn a_source_whose_delete_is_refused_goes_back_or_is_named() {
        for put_back_ok in [true, false] {
            let t = tempfile::tempdir().unwrap();
            let f = identifying(move |a| {
                if a[0] == "pipe" {
                    return fake_scp(a);
                }
                let c = remote_cmd(a).unwrap_or_default();
                if c.contains("rm -rf") {
                    return fail(1, "rm: busy\n");
                }
                if c.starts_with("if [ -e '/srv/a' ]") {
                    return code(if put_back_ok { 0 } else { APPEARED });
                }
                answer(c, &[], &[], "0\x000\x00")
            });
            let s = spec(
                JobKind::Move,
                Side::Remote(session(Arc::clone(&f))),
                &p("/srv"),
                &["a"],
                Side::Local,
                t.path(),
            );
            let r = run(&s, &mut Ctl::new());
            assert_eq!((r.outcome, r.partial), (OpOutcome::Done, 1));
            let w = &r.warnings[0];
            // (`rm` may have deleted some of it before it failed)
            let why = "a: 원본을 지우지 못함 (rm: busy) · 일부는 이미 지워졌을 수 있음";
            assert!(w.starts_with(why), "{w}");
            assert_eq!(
                w.contains("원본이 격리 폴더에 남음: /srv/.hdir-del.Q1/a"),
                !put_back_ok,
                "{w}"
            );
            let cmds = f.remote_cmds();
            assert!(
                cmds.iter().any(|c| c.starts_with("if [ -e '/srv/a' ]")),
                "{cmds:?}"
            );
        }
    }

    #[test]
    fn real_received_items_lose_setid_and_extra_group_access() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let src = private_dir(t.path(), "src");
        fs::create_dir(src.join("d")).unwrap();
        fs::write(src.join("d/prog"), "#!/bin/sh\n").unwrap();
        fs::set_permissions(src.join("d/prog"), fs::Permissions::from_mode(0o4755)).unwrap();
        fs::write(src.join("d/plain"), "x").unwrap();
        fs::set_permissions(src.join("d/plain"), fs::Permissions::from_mode(0o640)).unwrap();
        fs::write(src.join("d/shared"), "x").unwrap();
        fs::set_permissions(src.join("d/shared"), fs::Permissions::from_mode(0o664)).unwrap();
        fs::create_dir(src.join("d/sub")).unwrap();
        fs::set_permissions(src.join("d/sub"), fs::Permissions::from_mode(0o750)).unwrap();
        if fs::metadata(src.join("d/prog"))
            .unwrap()
            .permissions()
            .mode()
            & 0o4000
            == 0
        {
            return; // this filesystem drops setuid itself
        }
        let no = AtomicBool::new(false);
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o7777;
        // shell side (remote receiver)
        let shell_in = private_dir(t.path(), "shell-in");
        let to: Vec<OsString> = vec!["sh".into(), "-c".into(), {
            use std::os::unix::ffi::OsStrExt;
            std::ffi::OsStr::from_bytes(&tar_in_cmd(&b(&shell_in), TarMeta::NONE)).to_os_string()
        }];
        let (oa, ob) = crate::session::run_pipe_cancellable(
            &local_tar_out(
                &src,
                std::ffi::OsStr::new("d"),
                &src_dir_id(&Side::Local, &src).unwrap(),
                TarMeta::NONE,
            ),
            &to,
            std::time::Duration::from_secs(30),
            &no,
        );
        assert_eq!((oa.code, ob.code), (Some(0), Some(0)), "{oa:?} {ob:?}");
        // the received group is not the sender's: it gets no more than others
        let expect = |base: &Path| {
            assert_eq!(mode(&base.join("d/prog")), 0o755);
            assert_eq!(mode(&base.join("d/plain")), 0o600);
            assert_eq!(mode(&base.join("d/shared")), 0o644);
            assert_eq!(mode(&base.join("d/sub")), 0o700);
        };
        expect(&shell_in);
        // local receiver
        let local_in = private_dir(t.path(), "local-in");
        let (oa, ob) = crate::session::run_pipe_cancellable(
            &local_tar_out(
                &src,
                std::ffi::OsStr::new("d"),
                &src_dir_id(&Side::Local, &src).unwrap(),
                TarMeta::NONE,
            ),
            &local_tar_in(&local_in, TarMeta::NONE),
            std::time::Duration::from_secs(30),
            &no,
        );
        assert_eq!((oa.code, ob.code), (Some(0), Some(0)));
        tidy_received(&local_in, false).unwrap();
        expect(&local_in);
    }

    #[test]
    fn a_same_server_move_across_filesystems_is_copied_checked_and_deleted() {
        let placed = Arc::new(AtomicBool::new(false));
        let p2 = Arc::clone(&placed);
        let f = identifying(move |a| {
            let c = remote_cmd(a).unwrap_or_default();
            if c.starts_with("x=$(stat") {
                return code(1); // different devices
            }
            if c.ends_with("|| exit 46") {
                p2.store(true, Ordering::SeqCst);
                return code(0);
            }
            if c.starts_with("if [ -L '/dst/b'") && p2.load(Ordering::SeqCst) {
                return code(IS_OTHER);
            }
            answer(c, &[], &[], "0\x00")
        });
        let sess = session(Arc::clone(&f));
        let s = spec(
            JobKind::Move,
            Side::Remote(Arc::clone(&sess)),
            &p("/srv"),
            &["b"],
            Side::Remote(sess),
            &p("/dst"),
        );
        let r = run(&s, &mut Ctl::new());
        assert_eq!(
            (r.outcome, r.copied),
            (OpOutcome::Done, 1),
            "{:?}",
            r.warnings
        );
        let cmds = f.remote_cmds();
        assert!(
            !cmds
                .iter()
                .any(|c| c.contains("else exit 52; fi; mv -- ./'b' ")),
            "no cross-filesystem mv: {cmds:?}"
        );
        let cp = cp_cmd(&RemoteOs::Linux, b"/srv", b"b", b"5:6", STAGE.as_bytes());
        assert!(cmds.contains(&String::from_utf8(cp).unwrap()), "{cmds:?}");
        let q = cmds
            .iter()
            .position(|c| c.contains("mktemp -d .hdir-del."))
            .expect("set aside");
        let rm = cmds
            .iter()
            .position(|c| c.contains("rm -rf"))
            .expect("deleted");
        assert!(q < rm);
    }

    #[test]
    fn a_failing_sender_keeps_source_and_target_and_drops_the_stage() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("a"), "old").unwrap();
        let f = identifying(|a| {
            if a[0] == "pipe" {
                return fail(2, "from: tar: ./a: Cannot open: Permission denied\n");
            }
            answer(remote_cmd(a).unwrap_or_default(), &[], &[], "0\x00")
        });
        let s = spec(
            JobKind::Move,
            Side::Remote(session(Arc::clone(&f))),
            &p("/srv"),
            &["a"],
            Side::Local,
            t.path(),
        );
        let r = run(&s, &mut Ctl::answering(&[ConflictAnswer::Overwrite]));
        assert_eq!(
            r.outcome,
            OpOutcome::Failed("a: from: tar: ./a: Cannot open: Permission denied".into())
        );
        assert_eq!(fs::read(t.path().join("a")).unwrap(), b"old");
        assert_eq!(stages_in(t.path()), 0);
        assert!(
            !f.remote_cmds()
                .iter()
                .any(|c| c.contains("rm -rf") || c.contains(".hdir-del."))
        );
    }

    #[test]
    fn a_download_through_run_strips_setuid_and_setgid() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let f = identifying(|a| {
            if a[0] == "pipe" {
                let (_, dst) = pipe_ends(a);
                let d = Path::new(&dst).join("d");
                fs::create_dir(&d).unwrap();
                for (n, m) in [
                    ("u", 0o4755),
                    ("g", 0o2755),
                    ("ug", 0o6750),
                    ("plain", 0o640),
                ] {
                    fs::write(d.join(n), "x").unwrap();
                    fs::set_permissions(d.join(n), fs::Permissions::from_mode(m)).unwrap();
                }
                return ok("");
            }
            answer(remote_cmd(a).unwrap_or_default(), &[], &[], "0\x00")
        });
        let s = spec(
            JobKind::Copy,
            Side::Remote(session(Arc::clone(&f))),
            &p("/srv"),
            &["d"],
            Side::Local,
            t.path(),
        );
        // a filesystem that cannot keep setuid / setgid bits: nothing to test
        let probe = t.path().join("probe");
        fs::write(&probe, "x").unwrap();
        fs::set_permissions(&probe, fs::Permissions::from_mode(0o6750)).unwrap();
        let kept = fs::metadata(&probe).unwrap().permissions().mode() & 0o7777;
        fs::remove_file(&probe).unwrap();
        if kept != 0o6750 {
            eprintln!("setuid / setgid not kept here ({kept:o}), skipped");
            return;
        }
        assert_eq!(run(&s, &mut Ctl::new()).outcome, OpOutcome::Done);
        let mode = |n: &str| {
            fs::metadata(t.path().join("d").join(n))
                .unwrap()
                .permissions()
                .mode()
                & 0o7777
        };
        assert_eq!(
            [mode("u"), mode("g"), mode("ug"), mode("plain")],
            // and the receiving group gets no more than others
            [0o755, 0o755, 0o700, 0o600]
        );
    }

    #[test]
    fn esc_during_a_same_server_move_puts_the_source_back() {
        let c = Ctl::new();
        let flag = Arc::clone(&c.cancel);
        let f = identifying(move |a| {
            let cm = remote_cmd(a).unwrap_or_default();
            if cm.contains("; mv -- ./'b' ") {
                flag.store(true, Ordering::SeqCst); // Esc while it ran
                return ok("");
            }
            answer(cm, &[], &[], "")
        });
        let sess = session(Arc::clone(&f));
        let s = spec(
            JobKind::Move,
            Side::Remote(Arc::clone(&sess)),
            &p("/srv"),
            &["b"],
            Side::Remote(sess),
            &p("/dst"),
        );
        let mut c = c;
        let r = run(&s, &mut c);
        assert_eq!(r.outcome, OpOutcome::Cancelled);
        let cmds = f.remote_cmds();
        let back = String::from_utf8(unmove_cmd(
            &RemoteOs::Linux,
            STAGE.as_bytes(),
            b"b",
            b"/srv/b",
        ));
        assert!(cmds.contains(&back.unwrap()), "{cmds:?}");
        assert!(
            !cmds
                .iter()
                .any(|c| c.ends_with("|| exit 46") && c.contains("'/dst/b'")),
            "not placed"
        );
    }

    #[test]
    fn real_a_source_folder_swapped_after_the_start_sends_nothing() {
        let t = tempfile::tempdir().unwrap();
        let src = private_dir(t.path(), "src");
        let secret = private_dir(t.path(), "secret");
        fs::write(src.join("f"), "mine").unwrap();
        fs::write(secret.join("f"), "SECRET").unwrap();
        let id = src_dir_id(&Side::Local, &src).unwrap();
        // the folder becomes a link to another folder with the same names
        fs::rename(&src, t.path().join("src.old")).unwrap();
        std::os::unix::fs::symlink(&secret, &src).unwrap();
        let no = AtomicBool::new(false);
        let sink: Vec<OsString> = vec!["sh".into(), "-c".into(), "cat".into()];
        let (oa, ob) = crate::session::run_pipe_cancellable(
            &local_tar_out(&src, std::ffi::OsStr::new("f"), &id, TarMeta::NONE),
            &sink,
            std::time::Duration::from_secs(30),
            &no,
        );
        assert_eq!(oa.code, Some(SRC_MOVED), "{oa:?}");
        assert!(ob.stdout.is_empty(), "nothing read");
        // the remote sender checks the same way
        let out = sh(&tar_out_cmd(
            &crate::testutil::local_os(),
            &b(&src),
            b"f",
            id.as_bytes(),
            TarMeta::NONE,
        ));
        assert_eq!(out.status.code(), Some(SRC_MOVED));
        assert!(out.stdout.is_empty());
    }

    #[test]
    fn real_same_server_copy_and_move_check_the_source_folder_and_kinds() {
        let t = tempfile::tempdir().unwrap();
        let src = private_dir(t.path(), "src");
        let st = private_dir(t.path(), "stage");
        let secret = private_dir(t.path(), "secret");
        fs::write(src.join("f"), "mine").unwrap();
        fs::write(secret.join("f"), "SECRET").unwrap();
        let fifo = std::ffi::CString::new(src.join("p").to_str().unwrap()).unwrap();
        // SAFETY: valid path.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let os = crate::testutil::local_os();
        let id = src_dir_id(&Side::Local, &src).unwrap();
        // a special file never moves
        let into = b(&st.join("p"));
        let out = sh(&host_mv_cmd(&os, &b(&src), b"p", id.as_bytes(), &into));
        assert_eq!(out.status.code(), Some(SPECIAL));
        assert!(src.join("p").exists() && !st.join("p").exists());
        // the folder swapped for a link: nothing copied or moved
        fs::rename(&src, t.path().join("src.old")).unwrap();
        std::os::unix::fs::symlink(&secret, &src).unwrap();
        let out = sh(&cp_cmd(&os, &b(&src), b"f", id.as_bytes(), &b(&st)));
        assert_eq!(out.status.code(), Some(SRC_MOVED));
        let into = b(&st.join("f"));
        let out = sh(&host_mv_cmd(&os, &b(&src), b"f", id.as_bytes(), &into));
        assert_eq!(out.status.code(), Some(SRC_MOVED));
        assert_eq!(fs::read_dir(&st).unwrap().count(), 0);
        assert_eq!(fs::read(secret.join("f")).unwrap(), b"SECRET");
    }

    #[test]
    fn real_unpacking_a_package_keeps_links_drops_the_package_and_setuid() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let src = private_dir(t.path(), "src");
        let stage = private_dir(t.path(), "stage");
        fs::create_dir(src.join("d")).unwrap();
        fs::write(src.join("d/prog"), "x").unwrap();
        fs::set_permissions(src.join("d/prog"), fs::Permissions::from_mode(0o4755)).unwrap();
        std::os::unix::fs::symlink("/etc", src.join("d/ln")).unwrap();
        let pkg = stage.join("o.tar");
        let out = std::process::Command::new("tar")
            .arg("-cf")
            .arg(&pkg)
            .arg("-C")
            .arg(&src)
            .arg("./d")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert!(
            sh(&unpack_cmd(&b(&stage), b"o.tar", false))
                .status
                .success()
        );
        assert!(!pkg.exists());
        assert!(
            fs::symlink_metadata(stage.join("d/ln"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let mode = fs::metadata(stage.join("d/prog"))
            .unwrap()
            .permissions()
            .mode()
            & 0o7777;
        assert_eq!(mode & 0o6000, 0, "{mode:o}");
    }

    #[test]
    fn real_a_link_appearing_as_a_folder_link_gets_nothing_inside_it() {
        let t = tempfile::tempdir().unwrap();
        let dest = private_dir(t.path(), "dest");
        let elsewhere = private_dir(t.path(), "elsewhere");
        let (dir, stage, sp) = stage_in(&dest);
        std::os::unix::fs::symlink("target", sp.join("ln")).unwrap();
        let to = cat(&[&dir, b"/ln"]);
        let from = cat(&[&stage, b"/ln"]);
        // right before ln, the name becomes a link to another folder
        let script = cat(&[
            b"ln() { command ln -s ",
            &sh_quote(&b(&elsewhere)),
            b" ",
            &sh_quote(&to),
            b"; command ln \"$@\"; }; ",
            &place_cmd(&RemoteOs::Bsd, &from, &to, &stage, false),
        ]);
        assert_eq!(sh(&script).status.code(), Some(APPEARED));
        assert_eq!(
            fs::read_dir(&elsewhere).unwrap().count(),
            0,
            "nothing inside"
        );
        assert_eq!(
            fs::read_link(dest.join("ln")).unwrap(),
            elsewhere,
            "theirs kept"
        );
        assert!(sp.join("ln").exists() || fs::symlink_metadata(sp.join("ln")).is_ok());
    }

    // ---- received files and the disk (HDIR-353) ----

    mod flush {
        use super::*;
        use crate::durable::with_disk;
        use crate::fs_ops::flush_tests::Recorder;

        fn download(kind: JobKind, f: &Arc<FakeCmd>, names: &[&str], dest: &Path) -> TransferSpec {
            spec(
                kind,
                Side::Remote(session(Arc::clone(f))),
                &p("/srv"),
                names,
                Side::Local,
                dest,
            )
        }

        #[test]
        fn a_download_flushes_the_new_file_before_the_rename_and_once_at_the_end() {
            let t = tempfile::tempdir().unwrap();
            let dest = t.path().join("dest");
            fs::create_dir(&dest).unwrap();
            fs::write(dest.join("a"), "old").unwrap();
            let f = host(&[], &[], "1\x001\x00");
            let s = download(JobKind::Copy, &f, &["a", "새 파일 'x'"], &dest);
            let disk = Arc::new(Recorder::default());
            let mut c = Ctl::answering(&[ConflictAnswer::Overwrite]);
            let r = with_disk(disk.clone(), || run(&s, &mut c));
            assert_eq!((&r.outcome, r.copied), (&OpOutcome::Done, 2), "{r:?}");
            assert_eq!(
                disk.lines(),
                [
                    "written a",
                    "replace a (old)",
                    "written a",
                    "written 새 파일 'x'",
                    "folders dest",
                    "settle a,새 파일 'x'",
                ]
            );
        }

        #[test]
        fn a_download_that_cannot_be_flushed_keeps_the_old_file() {
            let t = tempfile::tempdir().unwrap();
            fs::write(t.path().join("a"), "old").unwrap();
            let f = host(&[], &[], "1\x00");
            let s = download(JobKind::Copy, &f, &["a"], t.path());
            let disk = Arc::new(Recorder {
                fail: true,
                ..Recorder::default()
            });
            let mut c = Ctl::answering(&[ConflictAnswer::Overwrite]);
            let r = with_disk(disk, || run(&s, &mut c));
            assert!(matches!(r.outcome, OpOutcome::Failed(_)), "{r:?}");
            assert_eq!(fs::read(t.path().join("a")).unwrap(), b"old");
            assert_eq!(stages_in(t.path()), 0);
        }

        fn server_source_deleted(f: &FakeCmd) -> bool {
            f.remote_cmds().iter().any(|c| c.contains("rm -rf"))
        }

        #[test]
        fn a_move_from_a_server_flushes_before_it_deletes_the_source() {
            let t = tempfile::tempdir().unwrap();
            let f = host(&[], &[], "1\x00");
            let s = download(JobKind::Move, &f, &["a"], t.path());
            let mut disk = Recorder::default();
            let (log, seen) = (Arc::clone(&disk.log), Arc::clone(&f));
            disk.meanwhile = Some(Box::new(move || {
                let gone = server_source_deleted(&seen);
                log.lock().unwrap().push(format!("source deleted: {gone}"));
            }));
            let disk = Arc::new(disk);
            let r = with_disk(disk.clone(), || run(&s, &mut Ctl::new()));
            assert_eq!((&r.outcome, r.copied), (&OpOutcome::Done, 1), "{r:?}");
            assert!(server_source_deleted(&f), "{:?}", f.remote_cmds());
            assert_eq!(disk.lines().last().unwrap(), "source deleted: false");
        }

        #[test]
        fn a_move_from_a_server_keeps_the_source_when_the_flush_fails() {
            let t = tempfile::tempdir().unwrap();
            let f = host(&[], &[], "1\x00");
            let s = download(JobKind::Move, &f, &["a"], t.path());
            let disk = Arc::new(Recorder {
                fail: true,
                ..Recorder::default()
            });
            let r = with_disk(disk, || run(&s, &mut Ctl::new()));
            assert_eq!((r.copied, r.partial), (0, 1), "{r:?}");
            assert!(r.not_on_disk, "{r:?}");
            assert!(!server_source_deleted(&f), "{:?}", f.remote_cmds());
            assert_eq!(fs::read(t.path().join("a")).unwrap(), b"new");
        }

        /// rsync puts files in place itself: they are flushed afterwards.
        #[test]
        fn what_rsync_received_is_flushed_too() {
            let t = tempfile::tempdir().unwrap();
            fs::create_dir_all(t.path().join("d/sub")).unwrap();
            fs::write(t.path().join("d/sub/x"), "1").unwrap();
            let mut r = report(OpOutcome::Done);
            r.done_sources = vec![p("/srv/d")];
            let disk = Arc::new(Recorder::default());
            with_disk(disk.clone(), || {
                settle_rsync(t.path(), None, &mut r, &mut Ctl::new())
            });
            let lines = disk.lines();
            assert_eq!(lines[0], "written x");
            assert_eq!(lines.last().unwrap(), "settle x");
            assert!(!r.not_on_disk);
        }

        // ---- batches of a move ----

        const FIVE: [&str; 5] = ["a", "b 한글", "c's", "d", "e"];
        const SCAN5: &str = "1\x001\x001\x001\x001\x00";

        fn deletions(f: &FakeCmd) -> usize {
            f.remote_cmds()
                .iter()
                .filter(|c| c.contains("rm -rf"))
                .count()
        }

        /// A disk that notes, at each flush, how many sources are gone.
        fn counting(f: &Arc<FakeCmd>, batch: usize) -> Recorder {
            let mut disk = Recorder {
                batch,
                ..Recorder::default()
            };
            let (log, seen) = (Arc::clone(&disk.log), Arc::clone(f));
            disk.meanwhile = Some(Box::new(move || {
                let n = deletions(&seen);
                log.lock().unwrap().push(format!("deleted {n}"));
            }));
            disk
        }

        fn flushes(disk: &Recorder) -> Vec<String> {
            let mut l = disk.lines();
            l.retain(|l| l.starts_with("deleted"));
            l
        }

        #[test]
        fn a_move_of_many_items_flushes_once_then_deletes() {
            let t = tempfile::tempdir().unwrap();
            let f = host(&[], &[], SCAN5);
            let s = download(JobKind::Move, &f, &FIVE, t.path());
            let disk = Arc::new(counting(&f, 0));
            let mut c = Ctl::new();
            let r = with_disk(disk.clone(), || run(&s, &mut c));
            assert_eq!((&r.outcome, r.copied), (&OpOutcome::Done, 5), "{r:?}");
            assert_eq!(flushes(&disk), ["deleted 0"]);
            assert_eq!(deletions(&f), 5);
            assert_eq!(r.done_sources.len(), 5);
            assert_eq!(c.items.len(), 5);
        }

        #[test]
        fn a_long_move_deletes_batch_by_batch() {
            let t = tempfile::tempdir().unwrap();
            let f = host(&[], &[], SCAN5);
            let s = download(JobKind::Move, &f, &FIVE, t.path());
            let disk = Arc::new(counting(&f, 2));
            let r = with_disk(disk.clone(), || run(&s, &mut Ctl::new()));
            assert_eq!((&r.outcome, r.copied), (&OpOutcome::Done, 5), "{r:?}");
            assert_eq!(flushes(&disk), ["deleted 0", "deleted 2", "deleted 4"]);
            assert_eq!(deletions(&f), 5);
        }

        /// `c` fails to arrive: `how` says what the server does from then on.
        fn stops_at_c(code_of_c: i32, gone: bool, cancel: Option<Arc<AtomicBool>>) -> Arc<FakeCmd> {
            let dropped = AtomicBool::new(false);
            identifying(move |a| {
                if dropped.load(Ordering::SeqCst) {
                    return code(255);
                }
                if a[0] == "pipe" {
                    if pipe_ends(a).0.ends_with("c's") || a.iter().any(|x| x.contains("c'\\''s")) {
                        dropped.store(gone, Ordering::SeqCst);
                        if let Some(flag) = &cancel {
                            flag.store(true, Ordering::SeqCst);
                        }
                        return code(code_of_c);
                    }
                    return fake_scp(a);
                }
                answer(remote_cmd(a).unwrap_or_default(), &[], &[], SCAN5)
            })
        }

        #[test]
        fn an_error_still_flushes_and_deletes_what_arrived() {
            let t = tempfile::tempdir().unwrap();
            let f = stops_at_c(2, false, None);
            let s = download(JobKind::Move, &f, &FIVE, t.path());
            let disk = Arc::new(counting(&f, 0));
            let r = with_disk(disk.clone(), || run(&s, &mut Ctl::new()));
            assert!(matches!(r.outcome, OpOutcome::Failed(_)), "{r:?}");
            assert_eq!(flushes(&disk), ["deleted 0"]);
            assert_eq!((r.copied, r.partial, deletions(&f)), (2, 0, 2), "{r:?}");
        }

        #[test]
        fn a_dropped_connection_tells_the_pending_sources_as_kept() {
            let t = tempfile::tempdir().unwrap();
            let f = stops_at_c(255, true, None);
            let s = download(JobKind::Move, &f, &FIVE, t.path());
            let r = with_disk(Arc::new(Recorder::default()), || run(&s, &mut Ctl::new()));
            assert!(matches!(r.outcome, OpOutcome::Failed(_)), "{r:?}");
            assert_eq!((r.copied, r.partial, deletions(&f)), (0, 2, 0), "{r:?}");
            assert!(r.done_sources.is_empty());
            for name in ["a", "b 한글"] {
                assert!(
                    r.warnings.iter().any(|w| w.contains(name)),
                    "{name}: {:?}",
                    r.warnings
                );
            }
        }

        #[test]
        fn after_esc_the_flush_runs_and_no_source_is_deleted() {
            let t = tempfile::tempdir().unwrap();
            let mut c = Ctl::new();
            let f = stops_at_c(2, false, Some(Arc::clone(&c.cancel)));
            let s = download(JobKind::Move, &f, &FIVE, t.path());
            let disk = Arc::new(counting(&f, 0));
            let r = with_disk(disk.clone(), || run(&s, &mut c));
            assert_eq!(r.outcome, OpOutcome::Cancelled, "{r:?}");
            assert_eq!(flushes(&disk), ["deleted 0"]);
            assert_eq!((r.copied, r.partial, deletions(&f)), (0, 2, 0), "{r:?}");
            assert!(r.done_sources.is_empty());
            for name in ["a", "b 한글"] {
                assert!(r.warnings.iter().any(|w| kept_as_copied(w, name)), "{r:?}");
            }
        }

        fn kept_as_copied(w: &str, name: &str) -> bool {
            w.ends_with(name) && (w.contains("복사는 됨") || w.contains("Copied, source kept"))
        }

        #[test]
        fn esc_between_deletes_keeps_the_rest() {
            let t = tempfile::tempdir().unwrap();
            let f = host(&[], &[], SCAN5);
            let s = download(JobKind::Move, &f, &FIVE, t.path());
            let mut c = Ctl::new();
            c.esc_at = Some(2);
            let r = with_disk(Arc::new(Recorder::default()), || run(&s, &mut c));
            assert_eq!(r.outcome, OpOutcome::Cancelled, "{r:?}");
            // the second was under way: it is put back
            assert_eq!((r.copied, r.partial, deletions(&f)), (1, 4, 1), "{r:?}");
            assert!(r.warnings.iter().any(|w| kept_as_copied(w, "e")), "{r:?}");
        }

        #[test]
        fn the_deletes_on_the_server_are_counted() {
            let t = tempfile::tempdir().unwrap();
            let f = host(&[], &[], "1\x001\x001\x00");
            let s = download(JobKind::Move, &f, &["a", "b", "c"], t.path());
            let mut c = Ctl::new();
            let disk = Recorder {
                batch: 2,
                ..Recorder::default()
            };
            with_disk(Arc::new(disk), || run(&s, &mut c));
            // counted over the whole job, not over each batch
            let want = [Some((1, 3)), Some((2, 3)), None, Some((3, 3)), None];
            assert_eq!(c.deleting, want);
        }

        #[test]
        fn a_failed_flush_says_the_items_are_there_and_the_sources_kept() {
            let t = tempfile::tempdir().unwrap();
            let f = host(&[], &[], "1\x001\x00");
            let s = download(JobKind::Move, &f, &["a", "b 한글"], t.path());
            let disk = Arc::new(Recorder {
                fail: true,
                ..Recorder::default()
            });
            let r = with_disk(disk, || run(&s, &mut Ctl::new()));
            assert_eq!((r.copied, r.partial, deletions(&f)), (0, 2, 0), "{r:?}");
            for name in ["a", "b 한글"] {
                assert!(
                    r.warnings.iter().any(|w| w.contains(name)
                        && (w.contains("대상에 있") || w.contains("at the destination"))),
                    "{name}: {:?}",
                    r.warnings
                );
            }
        }

        #[test]
        fn one_file_the_flush_missed_keeps_only_its_source() {
            let t = tempfile::tempdir().unwrap();
            let dest = t.path().canonicalize().unwrap();
            let f = host(&[], &[], "1\x001\x00");
            let s = download(JobKind::Move, &f, &["a", "b"], &dest);
            let disk = Arc::new(Recorder {
                missed: vec![dest.join("a")],
                ..Recorder::default()
            });
            let r = with_disk(disk, || run(&s, &mut Ctl::new()));
            assert_eq!((r.copied, r.partial, deletions(&f)), (1, 1, 1), "{r:?}");
            assert_eq!(r.done_sources, [p("/srv/b")]);
            assert!(r.not_on_disk);
        }

        #[test]
        fn a_copy_that_went_missing_before_the_delete_keeps_its_source() {
            let t = tempfile::tempdir().unwrap();
            let f = host(&[], &[], "1\x00");
            let s = download(JobKind::Move, &f, &["a"], t.path());
            let copy = t.path().join("a");
            let disk = Recorder {
                meanwhile: Some(Box::new(move || fs::remove_file(&copy).unwrap())),
                ..Recorder::default()
            };
            let r = with_disk(Arc::new(disk), || run(&s, &mut Ctl::new()));
            assert_eq!((r.copied, r.partial, deletions(&f)), (0, 1, 0), "{r:?}");
        }

        // ---- what was placed is still there ----

        /// Where names ignore case `a` takes the place of `A`, with as many
        /// entries as before. On a disk that tells case apart the two do not
        /// meet: the test then asserts nothing about replacing.
        #[test]
        fn a_file_another_item_replaced_keeps_its_source() {
            let t = tempfile::tempdir().unwrap();
            fs::write(t.path().join("Probe"), "").unwrap();
            let blind = t.path().join("probe").exists();
            fs::remove_file(t.path().join("Probe")).unwrap();
            let f = host(&[], &[], "1\x001\x00");
            let s = download(JobKind::Move, &f, &["A", "a"], t.path());
            let mut c = Ctl::answering(&[ConflictAnswer::Overwrite]);
            let r = with_disk(Arc::new(Recorder::default()), || run(&s, &mut c));
            if blind {
                assert_eq!((r.copied, r.partial, deletions(&f)), (1, 1, 1), "{r:?}");
                assert_eq!(r.done_sources, [p("/srv/a")]);
                // known from the names, whatever the file system says of ids
                assert!(
                    r.warnings
                        .iter()
                        .any(|w| w.contains("다른 항목")
                            || w.contains("another item of this transfer")),
                    "{r:?}"
                );
            } else {
                assert_eq!((r.copied, deletions(&f)), (2, 2), "{r:?}");
            }
        }

        #[test]
        fn another_file_of_the_same_size_and_time_is_not_what_was_placed() {
            let t = tempfile::tempdir().unwrap();
            let f = host(&[], &[], "1\x00");
            let s = download(JobKind::Move, &f, &["a"], t.path());
            let (copy, other) = (t.path().join("a"), t.path().join("other"));
            let disk = Recorder {
                meanwhile: Some(Box::new(move || {
                    let when = fs::metadata(&copy).unwrap().modified().unwrap();
                    fs::write(&other, "NEW").unwrap();
                    let open = fs::File::options().write(true).open(&other).unwrap();
                    open.set_modified(when).unwrap();
                    fs::rename(&other, &copy).unwrap();
                })),
                ..Recorder::default()
            };
            let r = with_disk(Arc::new(disk), || run(&s, &mut Ctl::new()));
            assert_eq!((r.copied, r.partial, deletions(&f)), (0, 1, 0), "{r:?}");
        }

        /// A folder and a name that opens it too: the batch is settled first.
        /// Asserts nothing on a disk that tells case apart.
        #[test]
        fn an_item_that_lands_on_a_waiting_folder_waits_for_the_batch() {
            let t = tempfile::tempdir().unwrap();
            fs::write(t.path().join("Probe"), "").unwrap();
            if !t.path().join("probe").exists() {
                return; // names that differ in case are two entries here
            }
            fs::remove_file(t.path().join("Probe")).unwrap();
            let f = identifying(|a| {
                if a[0] == "pipe" {
                    fs::create_dir(Path::new(&pipe_ends(a).1).join("D")).unwrap();
                    return ok("");
                }
                let c = remote_cmd(a).unwrap_or_default();
                answer(c, &["/srv/D"], &[], "1\x001\x00")
            });
            let s = download(JobKind::Move, &f, &["D", "d"], t.path());
            let mut c = Ctl::new();
            with_disk(Arc::new(Recorder::default()), || run(&s, &mut c));
            let marks: Vec<Mark> = c.lines.iter().map(|l| l.0).collect();
            assert_eq!(marks, [Mark::Done, Mark::Skipped], "{:?}", c.lines);
        }

        fn waiting_for(name: &str) -> Waiting {
            Waiting {
                name: name.into(),
                before: None,
                count: None,
                placed: None,
                id: None,
                replaced: false,
            }
        }

        #[test]
        fn what_is_written_over_under_another_spelling_is_marked() {
            // 한글 composed and decomposed
            let (composed, apart) = ("\u{ac00}.txt", "\u{1100}\u{1161}.TXT");
            let mut waiting = vec![
                waiting_for("Read Me"),
                waiting_for(composed),
                waiting_for("other"),
            ];
            mark_replaced(&mut waiting, &"read me".into());
            mark_replaced(&mut waiting, &apart.into());
            let marked: Vec<bool> = waiting.iter().map(|w| w.replaced).collect();
            assert_eq!(marked, [true, true, false]);
        }

        #[test]
        fn esc_during_the_last_count_is_a_cancel() {
            let t = tempfile::tempdir().unwrap();
            let f = host(&[], &[], "1\x00");
            let s = download(JobKind::Move, &f, &["a"], t.path());
            let mut c = Ctl::new();
            let armed = Arc::clone(&c.esc_after_look);
            let disk = Recorder {
                meanwhile: Some(Box::new(move || armed.store(true, Ordering::SeqCst))),
                ..Recorder::default()
            };
            let r = with_disk(Arc::new(disk), || run(&s, &mut c));
            assert_eq!(r.outcome, OpOutcome::Cancelled, "{r:?}");
            assert_eq!((r.partial, deletions(&f)), (1, 0), "{r:?}");
            assert!(kept_as_copied(&r.warnings[0], "a"), "{r:?}");
        }

        #[test]
        fn a_copy_that_cannot_be_counted_is_not_said_to_have_changed() {
            use std::os::unix::fs::PermissionsExt;
            let t = tempfile::tempdir().unwrap();
            let f = identifying(|a| {
                if a[0] == "pipe" {
                    let into = Path::new(&pipe_ends(a).1).join("D/sub");
                    fs::create_dir_all(into).unwrap();
                    return ok("");
                }
                let c = remote_cmd(a).unwrap_or_default();
                if c.contains("for f do printf .") {
                    return ok("2\n");
                }
                answer(c, &["/srv/D"], &[], "1\x00")
            });
            let s = download(JobKind::Move, &f, &["D"], t.path());
            let copy = t.path().join("D");
            let mode = |p: &Path, m| fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();
            let shut = copy.clone();
            let disk = Recorder {
                meanwhile: Some(Box::new(move || mode(&shut, 0o000))),
                ..Recorder::default()
            };
            let r = with_disk(Arc::new(disk), || run(&s, &mut Ctl::new()));
            mode(&copy, 0o700);
            assert_eq!((r.partial, deletions(&f)), (1, 0), "{r:?}");
            assert!(
                r.warnings
                    .iter()
                    .any(|w| w.contains("확인하지 못") || w.contains("could not be checked")),
                "{r:?}"
            );
        }

        #[test]
        fn without_a_checked_destination_the_source_is_kept() {
            let t = tempfile::tempdir().unwrap();
            let f = host(&[], &[], "");
            let s = download(JobKind::Move, &f, &["a"], t.path());
            let mut waiting = vec![Waiting {
                name: "a".into(),
                before: Some("1 2".into()),
                count: None,
                placed: None,
                id: None,
                replaced: false,
            }];
            let mut r = report(OpOutcome::Done);
            let done = settle_sources(
                &s,
                None,
                &mut waiting,
                &mut Received::new(),
                &mut Ctl::new(),
                &mut r,
            );
            assert!(done.is_ok());
            assert_eq!((r.partial, f.remote_cmds().len()), (1, 0), "{r:?}");
        }

        // ---- the connection stops answering ----

        /// Every command that names `what` gets no answer.
        fn silent_on(what: &'static str) -> Arc<FakeCmd> {
            identifying(move |a| {
                if a[0] == "pipe" {
                    return fake_scp(a);
                }
                let c = remote_cmd(a).unwrap_or_default();
                if c.contains(what) {
                    return CmdOutput {
                        code: None,
                        stdout: vec![],
                        stderr: b"timed out".to_vec(),
                    };
                }
                answer(c, &[], &[], "1\x001\x001\x00")
            })
        }

        fn asked(f: &FakeCmd, what: &str) -> usize {
            f.remote_cmds().iter().filter(|c| c.contains(what)).count()
        }

        #[test]
        fn after_one_lost_answer_the_rest_is_not_tried() {
            let t = tempfile::tempdir().unwrap();
            let f = silent_on("mktemp -d .hdir-del.");
            let s = download(JobKind::Move, &f, &["a", "b", "c"], t.path());
            let r = with_disk(Arc::new(Recorder::default()), || run(&s, &mut Ctl::new()));
            assert_eq!(asked(&f, "mktemp -d .hdir-del."), 1);
            assert_eq!((r.copied, r.partial), (0, 3), "{r:?}");
            assert!(matches!(r.outcome, OpOutcome::Failed(_)), "{r:?}");
            // the first may have been set aside before the answer was lost
            assert!(r.warnings[0].contains(".hdir-del."), "{r:?}");
            assert!(r.warnings[0].starts_with("a: "), "{r:?}");
            assert!(!r.warnings[1].contains(".hdir-del."), "{r:?}");
        }

        #[test]
        fn a_source_left_in_the_quarantine_is_named() {
            let t = tempfile::tempdir().unwrap();
            // the fingerprint of the source once it is set aside
            let f = silent_on("/srv/.hdir-del.Q1");
            let s = download(JobKind::Move, &f, &["a", "b", "c"], t.path());
            let r = with_disk(Arc::new(Recorder::default()), || run(&s, &mut Ctl::new()));
            assert_eq!(asked(&f, "mktemp -d .hdir-del."), 1);
            assert_eq!(asked(&f, "/srv/.hdir-del.Q1"), 1, "{:?}", f.remote_cmds());
            assert_eq!(r.partial, 3, "{r:?}");
            assert!(matches!(r.outcome, OpOutcome::Failed(_)), "{r:?}");
            assert!(r.warnings[0].contains("/srv/.hdir-del.Q1/a"), "{r:?}");
            assert!(r.warnings[0].starts_with("a: "), "{r:?}");
        }

        /// The journal finds the reason of an item by the name before the
        /// first `: `; here the line ends with where the source is.
        #[test]
        fn what_tells_of_a_source_left_behind_begins_with_its_name() {
            let t = tempfile::tempdir().unwrap();
            let f = FakeCmd::new(|_| fail(1, "no"));
            let s = download(JobKind::Move, &f, &["a"], t.path());
            let there = s.src.session().unwrap();
            let name = OsString::from("a");
            let why = changed_msg(&name);
            let line = put_back(there, &s, Path::new("/srv/q"), &name, why, &mut false);
            assert!(
                line.starts_with("a: ") && line.ends_with("/srv/q/a"),
                "{line}"
            );
        }

        #[test]
        fn the_clock_mark_is_made_only_when_rsync_runs() {
            let t = tempfile::tempdir().unwrap();
            let folder = fs::File::open(t.path()).unwrap();
            folder.set_modified(std::time::UNIX_EPOCH).unwrap();
            // a move never goes by rsync, and this one stops at the scan
            let f = identifying(|a| {
                let c = remote_cmd(a).unwrap_or_default();
                if c.contains("du -sk") {
                    return fail(1, "no");
                }
                answer(c, &[], &[], "")
            });
            let mut s = download(JobKind::Move, &f, &["a"], t.path());
            s.rsync.enabled = true;
            let r = run(&s, &mut Ctl::new());
            assert!(matches!(r.outcome, OpOutcome::Failed(_)), "{r:?}");
            assert_eq!(
                fs::metadata(t.path()).unwrap().modified().unwrap(),
                std::time::UNIX_EPOCH
            );
        }

        #[test]
        fn after_rsync_only_what_it_wrote_is_flushed() {
            let t = tempfile::tempdir().unwrap();
            fs::create_dir_all(t.path().join("d/old sub")).unwrap();
            fs::write(t.path().join("d/old"), "1").unwrap();
            fs::write(t.path().join("d/old sub/x"), "1").unwrap();
            // just after the last of the old files
            let (sec, nsec) = changed_at(&fs::metadata(t.path().join("d/old sub/x")).unwrap());
            let start = (sec, nsec + 1);
            // a new file with an old time of its own, as rsync -t leaves it;
            // made again should the file system's clock not have ticked
            let path = t.path().join("d/새 it's");
            for attempt in 0.. {
                assert!(attempt < 1000, "the file system's clock does not move");
                let new = fs::File::create(&path).unwrap();
                new.set_modified(std::time::UNIX_EPOCH).unwrap();
                // (the clock may tick between the two: the folder's time is
                // that of the first)
                let folder = fs::metadata(t.path().join("d")).unwrap();
                if changed_at(&new.metadata().unwrap()).min(changed_at(&folder)) >= start {
                    break;
                }
                fs::remove_file(&path).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            let mut r = report(OpOutcome::Done);
            r.done_sources = vec![p("/srv/d")];
            let disk = Arc::new(Recorder::default());
            with_disk(disk.clone(), || {
                settle_rsync(t.path(), Some(start), &mut r, &mut Ctl::new())
            });
            let lines = disk.lines();
            assert_eq!(lines.len(), 3, "{lines:?}");
            assert_eq!(lines[0], "written 새 it's");
            // the folder of the item, and the one holding it
            assert!(lines[1].ends_with(",d"), "{lines:?}");
            assert_eq!(lines[2], "settle 새 it's");
        }

        #[test]
        fn a_failed_flush_still_tells_what_could_not_be_opened() {
            use std::os::unix::fs::PermissionsExt;
            let t = tempfile::tempdir().unwrap();
            fs::create_dir(t.path().join("d")).unwrap();
            fs::write(t.path().join("d/x"), "1").unwrap();
            fs::write(t.path().join("d/shut"), "1").unwrap();
            fs::set_permissions(t.path().join("d/shut"), fs::Permissions::from_mode(0o000))
                .unwrap();
            let mut r = report(OpOutcome::Done);
            r.done_sources = vec![p("/srv/d")];
            let disk = Arc::new(Recorder {
                fail: true,
                ..Recorder::default()
            });
            with_disk(disk, || {
                settle_rsync(t.path(), None, &mut r, &mut Ctl::new())
            });
            assert_eq!(r.warnings.len(), 2, "{:?}", r.warnings);
        }
    }

    // ---- the server's sync (HDIR-373) ----

    fn is_sync(c: &str) -> bool {
        c.starts_with("command -v sync")
    }

    /// What was asked of the server, in order.
    fn steps(f: &FakeCmd) -> Vec<&'static str> {
        let log = f.log.lock().unwrap().clone();
        log.iter()
            .filter_map(|a| {
                if a[0] == "pipe" {
                    return Some("send");
                }
                let c = remote_cmd(a)?;
                Some(if is_sync(c) {
                    "sync"
                } else if c.ends_with("|| exit 46") {
                    "place"
                } else if c.contains("mktemp -d .hdir-del.") {
                    "quarantine"
                } else if c.starts_with("rm -rf -- '/dst/.hdir-xfer.") {
                    "unstage"
                } else {
                    return None;
                })
            })
            .collect()
    }

    /// A receiving server: `there` exists from the start, anything else once
    /// it is placed. `on_sync` answers the sync.
    fn receiver(
        there: &[&str],
        on_sync: impl Fn() -> CmdOutput + Send + Sync + 'static,
    ) -> Arc<FakeCmd> {
        let there: Mutex<Vec<String>> = Mutex::new(there.iter().map(|s| s.to_string()).collect());
        identifying(move |a| {
            if a[0] == "pipe" {
                return fake_scp(a);
            }
            let c = remote_cmd(a).unwrap_or_default();
            if is_sync(c) {
                return on_sync();
            }
            if c.ends_with("|| exit 46") {
                let mut there = there.lock().unwrap();
                for n in ["a", "b", "c", "d", "e"] {
                    if c.contains(&format!("'/dst/{n}'")) {
                        there.push(format!("/dst/{n}"));
                    }
                }
                return code(0);
            }
            if let Some(path) = quoted_after(c, "if [ -L '") {
                return code(if there.lock().unwrap().iter().any(|p| p == path) {
                    IS_OTHER
                } else {
                    NOT_THERE
                });
            }
            answer(c, &[], &[], "")
        })
    }

    /// Local files `names`, sent to `f`; the trash they would go to.
    fn sending(
        kind: JobKind,
        names: &[&str],
        f: &Arc<FakeCmd>,
    ) -> (tempfile::TempDir, TransferSpec, Arc<FakeTrash>) {
        let t = tempfile::tempdir().unwrap();
        for n in names {
            fs::write(t.path().join(n), "x").unwrap();
        }
        let trash = Arc::new(FakeTrash::new());
        let mut s = spec(
            kind,
            Side::Local,
            t.path(),
            names,
            Side::Remote(session(Arc::clone(f))),
            &p("/dst"),
        );
        s.trash = Arc::clone(&trash) as Arc<dyn TrashBackend>;
        (t, s, trash)
    }

    fn overwriting() -> Ctl {
        Ctl::answering(&[ConflictAnswer::OverwriteAll])
    }

    #[test]
    fn an_uploaded_file_is_synced_before_it_replaces_the_old_one() {
        let f = receiver(&["/dst/a"], || ok(""));
        let (_t, s, _) = sending(JobKind::Copy, &["a"], &f);
        let r = run(&s, &mut overwriting());
        assert_eq!(
            (&r.outcome, r.copied, r.overwritten),
            (&OpOutcome::Done, 1, 1)
        );
        assert_eq!(steps(&f), ["send", "sync", "place"]);
    }

    #[test]
    fn many_replaced_files_share_one_sync_and_new_ones_need_none() {
        let f = receiver(&["/dst/a", "/dst/b", "/dst/c"], || ok(""));
        let (_t, s, _) = sending(JobKind::Copy, &["a", "b", "c", "d"], &f);
        let r = run(&s, &mut overwriting());
        assert_eq!((r.copied, r.overwritten), (4, 3));
        assert_eq!(
            steps(&f),
            [
                "send", "send", "send", "send", "place", "sync", "place", "place", "place"
            ]
        );
        let f = receiver(&[], || ok(""));
        let (_t, s, _) = sending(JobKind::Copy, &["a", "b"], &f);
        assert_eq!(run(&s, &mut Ctl::new()).copied, 2);
        assert_eq!(steps(&f), ["send", "place", "send", "place"]);
    }

    #[test]
    fn a_move_to_a_server_syncs_once_before_the_sources_go() {
        let at_sync = Arc::new(Mutex::new(Vec::new()));
        let trash_then: Arc<Mutex<Option<Arc<FakeTrash>>>> = Arc::default();
        let (seen, of) = (Arc::clone(&at_sync), Arc::clone(&trash_then));
        let f = receiver(&[], move || {
            let trash = of.lock().unwrap().clone().unwrap();
            seen.lock()
                .unwrap()
                .push(trash.trashed.lock().unwrap().len());
            ok("")
        });
        let (_t, s, trash) = sending(JobKind::Move, &["a", "b", "c"], &f);
        *trash_then.lock().unwrap() = Some(Arc::clone(&trash));
        let r = run(&s, &mut Ctl::new());
        assert_eq!(
            (&r.outcome, r.copied),
            (&OpOutcome::Done, 3),
            "{:?}",
            r.warnings
        );
        assert_eq!(
            steps(&f),
            ["send", "place", "send", "place", "send", "place", "sync"]
        );
        assert_eq!(*at_sync.lock().unwrap(), [0], "nothing trashed before");
        assert_eq!(trash.trashed.lock().unwrap().len(), 3);
    }

    #[test]
    fn a_move_that_replaces_syncs_before_the_rename_and_before_the_delete() {
        let f = receiver(&["/dst/a"], || ok(""));
        let (_t, s, trash) = sending(JobKind::Move, &["a"], &f);
        assert_eq!(run(&s, &mut overwriting()).copied, 1);
        assert_eq!(steps(&f), ["send", "sync", "place", "sync"]);
        assert_eq!(trash.trashed.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_move_syncs_once_per_batch() {
        let f = receiver(&[], || ok(""));
        let (_t, s, trash) = sending(JobKind::Move, &["a", "b", "c", "d", "e"], &f);
        let disk = Arc::new(crate::fs_ops::flush_tests::Recorder {
            batch: 2,
            ..Default::default()
        });
        let r = crate::durable::with_disk(disk, || run(&s, &mut Ctl::new()));
        assert_eq!(r.copied, 5, "{:?}", r.warnings);
        assert_eq!(steps(&f).iter().filter(|s| **s == "sync").count(), 3);
        assert_eq!(trash.trashed.lock().unwrap().len(), 5);
    }

    #[test]
    fn a_failed_sync_keeps_the_sources_of_a_move() {
        let f = receiver(&[], || fail(1, "sync: error syncing: I/O error"));
        let (_t, s, trash) = sending(JobKind::Move, &["a", "b"], &f);
        let r = run(&s, &mut Ctl::new());
        assert!(
            matches!(&r.outcome, OpOutcome::Failed(m) if m.contains("I/O error")),
            "{:?}",
            r.outcome
        );
        assert_eq!((r.copied, r.partial, r.not_on_disk), (0, 2, true));
        assert!(trash.trashed.lock().unwrap().is_empty());
        let kept = |w: &&String| {
            w.contains("may not be on the disk") || w.contains("디스크에 다 써졌는지")
        };
        assert_eq!(
            r.warnings.iter().filter(kept).count(),
            2,
            "{:?}",
            r.warnings
        );
    }

    #[test]
    fn a_failed_sync_keeps_the_old_file_on_the_server() {
        let f = receiver(&["/dst/a"], || fail(1, "I/O error"));
        let (_t, s, trash) = sending(JobKind::Move, &["a"], &f);
        let r = run(&s, &mut overwriting());
        assert!(matches!(r.outcome, OpOutcome::Failed(_)), "{:?}", r.outcome);
        assert_eq!((r.copied, r.overwritten, r.skipped), (0, 0, 1));
        assert_eq!(steps(&f), ["send", "sync", "unstage"]);
        assert!(trash.trashed.lock().unwrap().is_empty());
    }

    fn cut_off() -> CmdOutput {
        CmdOutput {
            code: None,
            stdout: vec![],
            stderr: cancelled_msg().into(),
        }
    }

    #[test]
    fn esc_during_the_sync_syncs_again_and_places_but_deletes_nothing() {
        for (again, there) in [(true, true), (false, true), (true, false)] {
            let mut ctl = overwriting();
            let cancel = Arc::clone(&ctl.cancel);
            let asked = AtomicBool::new(false);
            let f = receiver(if there { &["/dst/a"] } else { &[] }, move || {
                cancel.store(true, Ordering::SeqCst);
                if asked.swap(true, Ordering::SeqCst) && again {
                    ok("")
                } else {
                    cut_off()
                }
            });
            let (_t, s, trash) = sending(JobKind::Move, &["a"], &f);
            let r = run(&s, &mut ctl);
            assert!(trash.trashed.lock().unwrap().is_empty());
            let done = steps(&f);
            assert_eq!(done.contains(&"place"), again || !there, "{done:?}");
            assert_eq!(done.contains(&"unstage"), !again, "{done:?}");
            // nothing was renamed without its data on the disk
            assert!(!r.not_on_disk, "{done:?} {:?}", r.warnings);
            if again {
                assert_eq!(r.outcome, OpOutcome::Cancelled);
            }
        }
    }

    #[test]
    fn esc_puts_what_has_arrived_in_place_of_the_old_files() {
        let mut ctl = overwriting();
        let cancel = Arc::clone(&ctl.cancel);
        let inner = receiver(&["/dst/a", "/dst/b"], || ok(""));
        // Esc while the second one is being sent
        let sends = std::sync::atomic::AtomicUsize::new(0);
        let f = {
            let inner = Arc::clone(&inner);
            identifying(move |a| {
                if a[0] == "pipe" && sends.fetch_add(1, Ordering::SeqCst) == 1 {
                    cancel.store(true, Ordering::SeqCst);
                    return cut_off();
                }
                crate::session::Cmd::run(&*inner, &a.iter().map(OsString::from).collect::<Vec<_>>())
            })
        };
        let (_t, s, _) = sending(JobKind::Copy, &["a", "b"], &f);
        let r = run(&s, &mut ctl);
        assert_eq!(r.outcome, OpOutcome::Cancelled);
        assert_eq!((r.copied, r.overwritten), (1, 1), "{:?}", r.warnings);
        assert_eq!(steps(&f), ["send", "send", "unstage", "sync", "place"]);
    }

    /// The limits the syncs are given.
    struct Timed {
        inner: Arc<FakeCmd>,
        esc: Arc<AtomicBool>,
        given: Mutex<Vec<(u64, bool)>>,
    }

    impl crate::session::Cmd for Timed {
        fn run(&self, a: &[OsString]) -> CmdOutput {
            self.inner.run(a)
        }
        fn run_interactive(&self, a: &[OsString]) -> CmdOutput {
            self.inner.run_interactive(a)
        }
        fn run_pipe(
            &self,
            from: &[OsString],
            to: &[OsString],
            cancel: &AtomicBool,
        ) -> (CmdOutput, CmdOutput) {
            self.inner.run_pipe(from, to, cancel)
        }
        fn run_with_stdin(
            &self,
            a: &[OsString],
            stdin: &[u8],
            limit: std::time::Duration,
            cancel: &AtomicBool,
        ) -> Result<CmdOutput, String> {
            self.given
                .lock()
                .unwrap()
                .push((limit.as_secs(), cancel.load(Ordering::SeqCst)));
            let out = self.inner.run_with_stdin(a, stdin, limit, cancel);
            self.esc.store(true, Ordering::SeqCst);
            out
        }
    }

    #[test]
    fn the_sync_after_esc_has_thirty_seconds_and_does_not_hear_it() {
        let mut ctl = overwriting();
        let timed = Arc::new(Timed {
            inner: {
                let asked = AtomicBool::new(false);
                receiver(&["/dst/a"], move || {
                    if asked.swap(true, Ordering::SeqCst) {
                        ok("")
                    } else {
                        cut_off()
                    }
                })
            },
            esc: Arc::clone(&ctl.cancel),
            given: Mutex::default(),
        });
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("a"), "x").unwrap();
        let session = Arc::new(RemoteSession::new(
            "prod".into(),
            crate::remote::SshTarget {
                host: "prod-web".into(),
                port: None,
                control_path: p("/tmp/hdir-1/cm-%C"),
            },
            RemoteOs::Linux,
            crate::remote::ScpMode::Sftp,
            Arc::clone(&timed) as Arc<dyn crate::session::Cmd>,
        ));
        let s = spec(
            JobKind::Move,
            Side::Local,
            t.path(),
            &["a"],
            Side::Remote(session),
            &p("/dst"),
        );
        // Esc cuts the first sync off: the second one is the one after it
        run(&s, &mut ctl);
        assert_eq!(*timed.given.lock().unwrap(), [(600, false), (30, false)]);
    }

    #[test]
    fn a_sync_that_runs_out_of_time_keeps_the_source() {
        let f = receiver(&[], || CmdOutput {
            code: None,
            stdout: vec![],
            stderr: crate::session::timeout_msg().into(),
        });
        let (_t, s, trash) = sending(JobKind::Move, &["a"], &f);
        let r = run(&s, &mut Ctl::new());
        assert!(matches!(r.outcome, OpOutcome::Failed(_)), "{:?}", r.outcome);
        assert!(trash.trashed.lock().unwrap().is_empty());
    }

    #[test]
    fn a_connection_lost_at_the_sync_is_asked_nothing_more() {
        for there in [vec![], vec!["/dst/a"]] {
            let f = receiver(&there, || code(255));
            let (_t, s, trash) = sending(JobKind::Move, &["a", "b"], &f);
            let r = run(&s, &mut overwriting());
            assert!(matches!(r.outcome, OpOutcome::Failed(_)), "{:?}", r.outcome);
            assert!(trash.trashed.lock().unwrap().is_empty());
            let done = steps(&f);
            assert_eq!(done.last(), Some(&"sync"), "{done:?}");
            if !there.is_empty() {
                let left = r.warnings.iter().filter(|w| w.contains(STAGE)).count();
                assert_eq!(left, 1, "{:?}", r.warnings);
            }
        }
    }

    #[test]
    fn a_copy_that_loses_the_server_says_nothing_about_sources() {
        let f = receiver(&["/dst/a"], || code(255));
        let (_t, s, _) = sending(JobKind::Copy, &["a"], &f);
        let r = run(&s, &mut overwriting());
        assert!(
            matches!(&r.outcome, OpOutcome::Failed(m) if !m.contains("source") && !m.contains("원본")),
            "{:?}",
            r.outcome
        );
    }

    #[test]
    fn a_sync_cut_off_by_esc_leaves_a_move_not_known_to_be_on_the_disk() {
        let mut ctl = Ctl::new();
        let cancel = Arc::clone(&ctl.cancel);
        let f = receiver(&[], move || {
            cancel.store(true, Ordering::SeqCst);
            CmdOutput {
                code: None,
                stdout: vec![],
                stderr: cancelled_msg().into(),
            }
        });
        let (_t, s, _) = sending(JobKind::Move, &["a"], &f);
        let r = run(&s, &mut ctl);
        assert!(r.not_on_disk);
    }

    fn no_sync_command() -> CmdOutput {
        code(SYNC_MISSING)
    }

    #[test]
    fn without_a_sync_command_an_upload_still_moves_and_says_so_once() {
        let f = receiver(&["/dst/a"], no_sync_command);
        let (_t, s, trash) = sending(JobKind::Move, &["a", "b"], &f);
        let r = run(&s, &mut overwriting());
        assert_eq!((&r.outcome, r.copied), (&OpOutcome::Done, 2));
        assert_eq!(trash.trashed.lock().unwrap().len(), 2);
        assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
        assert!(r.warnings[0].contains("sync"), "{:?}", r.warnings);
        assert_eq!(steps(&f).iter().filter(|s| **s == "sync").count(), 1);
        let f = receiver(&["/dst/a"], no_sync_command);
        let (_t, s, _) = sending(JobKind::Copy, &["a"], &f);
        let r = run(&s, &mut overwriting());
        assert_eq!((r.copied, r.overwritten, r.warnings.len()), (1, 1, 1));
    }

    fn between(
        kind: JobKind,
        names: &[&str],
        from: &Arc<FakeCmd>,
        to: &Arc<FakeCmd>,
    ) -> TransferSpec {
        spec(
            kind,
            Side::Remote(session(Arc::clone(from))),
            &p("/srv"),
            names,
            to_other(to),
            &p("/dst"),
        )
    }

    #[test]
    fn a_move_between_servers_deletes_after_the_receiver_has_synced() {
        for (sync, deletes) in [(0, true), (1, false), (SYNC_MISSING, false)] {
            let from = host(&[], &[], "0\x000\x00");
            let at_sync: Arc<Mutex<Vec<usize>>> = Arc::default();
            let (seen, src) = (Arc::clone(&at_sync), Arc::clone(&from));
            let to = receiver(&[], move || {
                seen.lock()
                    .unwrap()
                    .push(steps(&src).iter().filter(|s| **s == "quarantine").count());
                code(sync)
            });
            let r = run(
                &between(JobKind::Move, &["a", "b"], &from, &to),
                &mut Ctl::new(),
            );
            assert_eq!(*at_sync.lock().unwrap(), [0], "{sync}");
            let gone = steps(&from).iter().filter(|s| **s == "quarantine").count();
            assert_eq!(gone, if deletes { 2 } else { 0 }, "{sync} {:?}", r.warnings);
            assert_eq!(steps(&from).iter().filter(|s| **s == "sync").count(), 0);
            if sync == SYNC_MISSING {
                assert_eq!((&r.outcome, r.partial), (&OpOutcome::Done, 2));
                assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
                assert!(r.warnings[0].contains("sync"), "{:?}", r.warnings);
            }
        }
    }

    #[test]
    fn the_sync_command_takes_any_folder_name() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("-a b '한글' \"q\" $x\nz");
        fs::create_dir(&dir).unwrap();
        let q = b(&dir);
        // the real one of this machine
        let os = crate::testutil::local_os();
        assert!(sh(&sync_cmd(&os, &q)).status.success());
        let run = |sync: &str| {
            let out = sh(&cat(&[
                sync.as_bytes(),
                b"; ",
                &sync_cmd(&RemoteOs::Linux, &q),
            ]));
            (out.status.code(), String::from_utf8(out.stdout).unwrap())
        };
        // GNU coreutils: the one file system
        let gnu = "sync() { if [ \"$1\" = --help ]; then echo '  -f, --file-system'; \
                   else printf '%s|' \"$@\"; fi; }";
        assert_eq!(run(gnu), (Some(0), format!("-f|--|{}|", dir.display())));
        // busybox, macOS, old coreutils: everything
        let plain = "sync() { if [ \"$1\" != --help ]; then echo \"all $#\"; fi; }";
        assert_eq!(run(plain), (Some(0), "all 0\n".into()));
        // a failure is not hidden by a second, plain one
        let failing = "sync() { if [ \"$1\" = --help ]; then echo --file-system; \
                       elif [ $# = 0 ]; then return 0; else return 1; fi; }";
        assert_eq!(run(failing).0, Some(1));
        assert_eq!(run("PATH=/nonexistent").0, Some(SYNC_MISSING));
        // elsewhere nothing is asked: its `sync` takes everything
        for os in [RemoteOs::Bsd, RemoteOs::Other("SunOS".into())] {
            let c = String::from_utf8(sync_cmd(&os, &q)).unwrap();
            assert!(!c.contains("--help") && c.ends_with("; sync"), "{c}");
        }
    }

    // ---- what was placed is still there (HDIR-373, review) ----

    #[test]
    fn a_source_stays_unless_the_placed_item_is_known_to_be_the_same() {
        // replaced by another client, or its identity not to be had
        for (staged, later) in [("7 1", "8 1"), ("", "7 1")] {
            for between_servers in [true, false] {
                let from = host(&[], &[], "0\x00");
                let to = registered(instead(receiver(&[], || ok("")), move |c| {
                    if c.contains("| wc -c") && c.contains("printf 'l '") {
                        identified(c, later, 1)
                    } else {
                        asks_identity(c, STAGE).then(|| ok(&format!("{staged}\n")))
                    }
                }));
                let (r, gone) = if between_servers {
                    let s = between(JobKind::Move, &["a"], &from, &to);
                    let r = run(&s, &mut Ctl::new());
                    let gone = steps(&from).contains(&"quarantine");
                    (r, gone)
                } else {
                    let (_t, s, trash) = sending(JobKind::Move, &["a"], &to);
                    let r = run(&s, &mut Ctl::new());
                    let gone = !trash.trashed.lock().unwrap().is_empty();
                    (r, gone)
                };
                assert!(!gone, "{staged} {later} {between_servers}");
                assert_eq!((r.copied, r.partial), (0, 1), "{:?}", r.warnings);
            }
        }
    }

    /// `f`, with anything it was asked to place found there afterwards.
    fn registered(f: Arc<FakeCmd>) -> Arc<FakeCmd> {
        let sent = AtomicBool::new(false);
        instead(f, move |c| {
            if c.ends_with("|| exit 46") {
                sent.store(true, Ordering::SeqCst);
            }
            (sent.load(Ordering::SeqCst) && c.starts_with("if [ -L '")).then(|| code(IS_OTHER))
        })
    }

    #[test]
    fn the_identity_of_a_placed_item_is_that_of_the_staged_one() {
        let t = tempfile::tempdir().unwrap();
        let os = crate::testutil::local_os();
        let dest = private_dir(t.path(), "dest");
        for (i, kind) in ["file", "folder", "link"].iter().enumerate() {
            let name = format!("-{i} 한글 it's \"q\"\nx");
            let (dir, stage, sp) = stage_in(&dest);
            let staged = sp.join(&name);
            match *kind {
                "file" => fs::write(&staged, "new").unwrap(),
                "folder" => {
                    fs::create_dir(&staged).unwrap();
                    fs::write(staged.join("in"), "x").unwrap();
                }
                _ => std::os::unix::fs::symlink("to where", &staged).unwrap(),
            }
            let n = name.as_bytes();
            let from = cat(&[&stage, b"/", n]);
            let to = cat(&[&dir, b"/", n]);
            let identity = told(&sh(&identity_cmd(&os, &stage, n)).stdout).expect("told");
            let how = Placing {
                stamp: true,
                ..Placing::default()
            };
            let out = sh(&placing_cmd(&os, &from, &to, &stage, &how));
            assert_eq!(out.status.code(), Some(0), "{kind} {out:?}");
            let ctime = parse_identity(&out.stdout).expect("a ctime");
            let count = if *kind == "folder" { 2 } else { 1 };
            let now = sh(&recheck_cmd(&os, &dir, n));
            let want = Some((identity.clone(), ctime.clone(), count));
            assert_eq!(parse_recheck(&now.stdout), want, "{kind}");
            if *kind == "file" {
                // rewritten in place, size and modification time put back
                let at = dest.join(&name);
                let was = fs::metadata(&at).unwrap().modified().unwrap();
                std::thread::sleep(std::time::Duration::from_millis(30));
                fs::write(&at, "NEW").unwrap();
                fs::File::options()
                    .write(true)
                    .open(&at)
                    .unwrap()
                    .set_modified(was)
                    .unwrap();
                let now = parse_recheck(&sh(&recheck_cmd(&os, &dir, n)).stdout).unwrap();
                assert_eq!(now.0, identity);
                assert_ne!(now.1, ctime);
            }
            // another one put in its place
            let at = dest.join(&name);
            match *kind {
                "folder" => fs::write(at.join("in"), "changed").unwrap(),
                _ => {
                    fs::remove_file(&at).unwrap();
                    fs::write(&at, "theirs!").unwrap();
                }
            }
            let now = sh(&recheck_cmd(&os, &dir, n));
            assert_ne!(parse_recheck(&now.stdout).unwrap().0, identity, "{kind}");
        }
    }

    // ---- the approval (HDIR-373, review) ----

    #[test]
    fn an_old_file_changed_after_the_approval_is_left_alone() {
        let t = tempfile::tempdir().unwrap();
        let os = crate::testutil::local_os();
        let dest = private_dir(t.path(), "dest");
        let name = "한글 it's \"q\"";
        fs::write(dest.join(name), "old").unwrap();
        let (dir, stage, sp) = stage_in(&dest);
        fs::write(sp.join(name), "new").unwrap();
        let n = name.as_bytes();
        let approved = sh(&identity_cmd(&os, &dir, n)).stdout;
        let approved = parse_identity(&cat(&[&approved, b"\0"])).unwrap();
        fs::write(dest.join(name), "theirs").unwrap();
        let from = cat(&[&stage, b"/", n]);
        let to = cat(&[&dir, b"/", n]);
        let how = Placing {
            replace: true,
            approved: Some((&approved, n)),
            ..Placing::default()
        };
        let cmd = placing_cmd(&os, &from, &to, &stage, &how);
        let stamped = Placing { stamp: true, ..how };
        let with = placing_cmd(&os, &from, &to, &stage, &stamped);
        assert_eq!(sh(&with).status.code(), Some(CHANGED_SINCE));
        assert_eq!(sh(&cmd).status.code(), Some(CHANGED_SINCE));
        assert_eq!(fs::read_to_string(dest.join(name)).unwrap(), "theirs");
        assert_eq!(fs::read_to_string(sp.join(name)).unwrap(), "new");
        // unchanged: placed
        let approved = sh(&identity_cmd(&os, &dir, n)).stdout;
        let approved = parse_identity(&cat(&[&approved, b"\0"])).unwrap();
        let how = Placing {
            approved: Some((&approved, n)),
            ..how
        };
        let cmd = placing_cmd(&os, &from, &to, &stage, &how);
        assert_eq!(sh(&cmd).status.code(), Some(0));
        assert_eq!(fs::read_to_string(dest.join(name)).unwrap(), "new");
    }

    #[test]
    fn a_replacement_refused_as_changed_counts_as_skipped() {
        let inner = receiver(&["/dst/a"], || ok(""));
        let f = {
            let inner = Arc::clone(&inner);
            identifying(move |a| {
                if a[0] == "pipe" {
                    return fake_scp(a);
                }
                let c = remote_cmd(a).unwrap_or_default();
                if c.ends_with("|| exit 46") {
                    assert!(c.contains("= '7 1' ] || exit 55"), "{c}");
                    return code(CHANGED_SINCE);
                }
                let a: Vec<OsString> = a.iter().map(OsString::from).collect();
                crate::session::Cmd::run(&*inner, &a)
            })
        };
        let (_t, s, trash) = sending(JobKind::Move, &["a"], &f);
        let r = run(&s, &mut overwriting());
        assert_eq!(r.outcome, OpOutcome::Done, "{:?}", r.warnings);
        assert_eq!((r.copied, r.overwritten, r.skipped), (0, 0, 1));
        assert!(trash.trashed.lock().unwrap().is_empty());
        assert_eq!(steps(&f), ["send", "sync", "place", "unstage"]);
        assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
    }

    // ---- without `mv -T` the old one waits for a sync (HDIR-373, review) ----

    fn bsd_session(f: &Arc<FakeCmd>) -> Side {
        Side::Remote(Arc::new(RemoteSession::new(
            "mac".into(),
            crate::remote::SshTarget {
                host: "prod-web".into(),
                port: None,
                control_path: p("/tmp/hdir-1/cm-%C"),
            },
            RemoteOs::Bsd,
            crate::remote::ScpMode::Sftp,
            Arc::clone(f) as Arc<dyn crate::session::Cmd>,
        )))
    }

    #[test]
    fn a_real_bsd_placing_keeps_the_old_file_aside() {
        let t = tempfile::tempdir().unwrap();
        let dest = private_dir(t.path(), "dest");
        fs::write(dest.join("f"), "old").unwrap();
        let (dir, stage, sp) = stage_in(&dest);
        fs::write(sp.join("f"), "new").unwrap();
        let how = Placing {
            replace: true,
            keep_old: true,
            ..Placing::default()
        };
        let from = cat(&[&stage, b"/f"]);
        let to = cat(&[&dir, b"/f"]);
        let out = sh(&placing_cmd(&RemoteOs::Bsd, &from, &to, &stage, &how));
        assert_eq!(out.status.code(), Some(OLD_KEPT), "{out:?}");
        assert_eq!(fs::read_to_string(dest.join("f")).unwrap(), "new");
        assert_eq!(fs::read_to_string(sp.join("o")).unwrap(), "old");
    }

    #[test]
    fn without_mv_t_the_old_files_go_after_a_sync_of_the_renames() {
        for (kind, second) in [(JobKind::Copy, 0), (JobKind::Move, 0), (JobKind::Copy, 1)] {
            let syncs = std::sync::atomic::AtomicUsize::new(0);
            let inner = receiver(&["/dst/a", "/dst/b"], move || {
                code(if syncs.fetch_add(1, Ordering::SeqCst) == 1 {
                    second
                } else {
                    0
                })
            });
            let f = {
                let inner = Arc::clone(&inner);
                identifying(move |a| {
                    if a[0] == "pipe" {
                        return fake_scp(a);
                    }
                    let c = remote_cmd(a).unwrap_or_default();
                    if c.ends_with("|| exit 46") && c.contains("exit 54") {
                        return CmdOutput {
                            code: Some(OLD_KEPT),
                            ..identified(c, "7 1", 1).unwrap_or_else(|| ok(""))
                        };
                    }
                    let a: Vec<OsString> = a.iter().map(OsString::from).collect();
                    crate::session::Cmd::run(&*inner, &a)
                })
            };
            let (_t, mut s, trash) = sending(kind, &["a", "b"], &f);
            s.dst = bsd_session(&f);
            let r = run(&s, &mut overwriting());
            assert_eq!(r.overwritten, 2, "{:?}", r.warnings);
            let mut want = vec!["send", "send", "sync", "place", "place", "sync"];
            if second == 0 {
                want.push("unstage");
                assert_eq!(r.outcome, OpOutcome::Done, "{:?}", r.warnings);
            } else {
                assert!(matches!(r.outcome, OpOutcome::Failed(_)));
                let left: Vec<_> = r.warnings.iter().filter(|w| w.contains("/dst")).collect();
                assert_eq!(left.len(), 1, "{:?}", r.warnings);
                assert!(left[0].contains('2'), "{left:?}");
            }
            assert_eq!(steps(&f), want, "{kind:?} {second}");
            let moved = if kind == JobKind::Move { 2 } else { 0 };
            assert_eq!(trash.trashed.lock().unwrap().len(), moved);
        }
    }

    // ---- batches of a job between servers (HDIR-373, review) ----

    /// Sizes as `du -sk` tells them, in KiB.
    fn between_of(sizes: &str, names: &[&str]) -> Vec<&'static str> {
        let scan = sizes.to_string();
        let inner = receiver(&[], || ok(""));
        let from = identifying(move |a| {
            if a[0] == "pipe" {
                return fake_scp(a);
            }
            let c = remote_cmd(a).unwrap_or_default();
            answer(c, &[], &[], &scan)
        });
        let r = run(
            &between(JobKind::Move, names, &from, &inner),
            &mut Ctl::new(),
        );
        assert_eq!(r.copied, names.len(), "{:?}", r.warnings);
        // what the receiver was asked, without what the sender sent
        steps(&inner)
    }

    #[test]
    fn sizes_from_a_server_fill_a_batch_in_bytes() {
        // 100000 KiB each: three are over 256 MiB
        let done = between_of(
            "100000\x00100000\x00100000\x00100000\x00",
            &["a", "b", "c", "d"],
        );
        assert_eq!(done, ["place", "place", "place", "sync", "place", "sync"]);
    }

    #[test]
    fn an_item_over_a_whole_batch_has_one_to_itself() {
        let done = between_of("1\x00300000\x001\x00", &["a", "b", "c"]);
        assert_eq!(done, ["place", "sync", "place", "sync", "place", "sync"]);
    }

    // ---- second review (HDIR-373) ----

    /// `inner`, with the commands `but` answers itself.
    fn instead(
        inner: Arc<FakeCmd>,
        but: impl Fn(&str) -> Option<CmdOutput> + Send + Sync + 'static,
    ) -> Arc<FakeCmd> {
        FakeCmd::new(move |a| {
            if a[0] == "pipe" {
                return fake_scp(a);
            }
            if let Some(o) = but(remote_cmd(a).unwrap_or_default()) {
                return o;
            }
            let words: Vec<OsString> = a.iter().map(OsString::from).collect();
            crate::session::Cmd::run(&*inner, &words)
        })
    }

    /// An identity query on its own, of something under `dir`.
    fn asks_identity(c: &str, dir: &str) -> bool {
        c.trim_start_matches("( ")
            .starts_with(&format!("cd -- '{dir}' "))
            && c.contains("printf 'l '")
    }

    #[test]
    fn an_old_file_that_cannot_be_identified_is_not_replaced() {
        for kind in [JobKind::Copy, JobKind::Move] {
            let f = instead(receiver(&["/dst/a"], || ok("")), |c| {
                asks_identity(c, "/dst").then(|| fail(1, "stat: not found"))
            });
            let (_t, s, trash) = sending(kind, &["a"], &f);
            let r = run(&s, &mut overwriting());
            assert_eq!(r.outcome, OpOutcome::Done, "{:?}", r.warnings);
            assert_eq!((r.copied, r.overwritten, r.skipped), (0, 0, 1));
            assert_eq!(steps(&f), ["unstage"]);
            assert!(trash.trashed.lock().unwrap().is_empty());
            assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
        }
    }

    #[test]
    fn esc_while_the_old_file_is_looked_at_is_a_cancel() {
        let mut ctl = overwriting();
        // the answer was given before, for all of them
        ctl.policy.decide(ConflictAnswer::OverwriteAll);
        let cancel = Arc::clone(&ctl.cancel);
        let f = instead(receiver(&["/dst/a"], || ok("")), move |c| {
            asks_identity(c, "/dst").then(|| {
                cancel.store(true, Ordering::SeqCst);
                cut_off()
            })
        });
        let (_t, s, _) = sending(JobKind::Copy, &["a"], &f);
        let r = run(&s, &mut ctl);
        assert_eq!(r.outcome, OpOutcome::Cancelled, "{:?}", r.warnings);
        assert!(steps(&f).is_empty(), "{:?}", steps(&f));
        assert!(ctl.conflicts.is_empty());
    }

    #[test]
    fn the_staged_item_is_identified_on_its_own_before_it_is_placed() {
        for esc in [false, true] {
            let mut ctl = Ctl::new();
            let cancel = Arc::clone(&ctl.cancel);
            let f = instead(receiver(&[], || ok("")), move |c| {
                (esc && asks_identity(c, STAGE)).then(|| {
                    cancel.store(true, Ordering::SeqCst);
                    cut_off()
                })
            });
            let (_t, s, trash) = sending(JobKind::Move, &["a"], &f);
            run(&s, &mut ctl);
            let cmds = f.remote_cmds();
            let asked = cmds.iter().position(|c| asks_identity(c, STAGE));
            let placed = cmds.iter().position(|c| c.ends_with("|| exit 46"));
            assert!(asked.unwrap() < placed.unwrap(), "{cmds:?}");
            assert!(!cmds[placed.unwrap()].contains("cksum"), "{cmds:?}");
            // it can be stopped
            let cancellable = f.cancellable.lock().unwrap().clone();
            assert!(
                cancellable
                    .iter()
                    .any(|a| remote_cmd(a).is_some_and(|c| asks_identity(c, STAGE)))
            );
            // Esc: what arrived is placed, the source stays
            assert_eq!(trash.trashed.lock().unwrap().is_empty(), esc);
        }
    }

    #[test]
    fn esc_at_the_recheck_keeps_the_source() {
        let mut ctl = Ctl::new();
        let cancel = Arc::clone(&ctl.cancel);
        let f = instead(receiver(&[], || ok("")), move |c| {
            (c.contains("| wc -c") && c.contains("printf 'l '")).then(|| {
                cancel.store(true, Ordering::SeqCst);
                cut_off()
            })
        });
        let (_t, s, trash) = sending(JobKind::Move, &["a"], &f);
        let r = run(&s, &mut ctl);
        assert!(trash.trashed.lock().unwrap().is_empty(), "{:?}", r.warnings);
    }

    /// The ctime read right after the rename, and again before deleting.
    #[test]
    fn a_source_stays_unless_the_ctime_of_what_was_placed_is_the_same() {
        for (placed, later, goes) in [
            ("9 c", "9 c", true),
            // rewritten in place, its size and mtime as before
            ("9 c", "9 d", false),
            ("", "9 c", false),
            ("9 c", "", false),
        ] {
            let f = instead(receiver(&[], || ok("")), move |c| {
                if c.ends_with("|| exit 46") {
                    Some(ok(&format!("{placed}\n\0")))
                } else if c.contains("| wc -c") && c.contains("printf 'l '") {
                    Some(ok(&format!("7 1\n\0{later}\n\x001\n")))
                } else {
                    asks_identity(c, STAGE).then(|| ok("7 1\n"))
                }
            });
            let f = registered(f);
            let (_t, s, trash) = sending(JobKind::Move, &["a"], &f);
            let r = run(&s, &mut Ctl::new());
            let gone = !trash.trashed.lock().unwrap().is_empty();
            assert_eq!(gone, goes, "{placed:?} {later:?} {:?}", r.warnings);
        }
    }

    #[test]
    fn a_link_target_keeps_its_trailing_spaces() {
        assert_eq!(
            parse_identity(b"l to where  \n\0"),
            Some(b"l to where  ".to_vec())
        );
    }

    /// Without `stat` there is still something to go by.
    #[test]
    fn an_identity_without_stat_still_tells_a_change() {
        let t = tempfile::tempdir().unwrap();
        let tools = t.path().join("tools");
        fs::create_dir(&tools).unwrap();
        for tool in ["find", "ls", "sort", "cksum", "readlink"] {
            let at = ["/usr/bin", "/bin"]
                .iter()
                .map(|d| Path::new(d).join(tool))
                .find(|p| p.exists())
                .unwrap();
            std::os::unix::fs::symlink(at, tools.join(tool)).unwrap();
        }
        let file = t.path().join("-a '한글'");
        fs::write(&file, "one").unwrap();
        let os = crate::testutil::local_os();
        let cmd = cat(&[
            b"PATH=",
            &sh_quote(&b(&tools)),
            b"; ",
            &identity_cmd(&os, &b(t.path()), b"-a '\xed\x95\x9c\xea\xb8\x80'"),
        ]);
        let before = sh(&cmd);
        assert!(
            before.status.success() && !before.stdout.is_empty(),
            "{before:?}"
        );
        assert_eq!(sh(&cmd).stdout, before.stdout);
        fs::write(&file, "three").unwrap();
        assert_ne!(sh(&cmd).stdout, before.stdout);
    }

    // ---- third review (HDIR-373) ----

    #[test]
    fn the_approved_ctime_is_checked_before_the_rename() {
        let f = instead(receiver(&["/dst/a"], || ok("")), |c| {
            asks_identity(c, "/dst").then(|| ok("7 1\n\x009 c\n"))
        });
        let (_t, s, _) = sending(JobKind::Copy, &["a"], &f);
        run(&s, &mut overwriting());
        let cmds = f.remote_cmds();
        let placed = cmds.iter().find(|c| c.ends_with("|| exit 46")).unwrap();
        assert!(placed.contains("= '9 c' ] || exit 55"), "{placed}");
    }

    #[test]
    fn a_rewrite_in_place_after_the_approval_is_noticed() {
        let t = tempfile::tempdir().unwrap();
        let os = crate::testutil::local_os();
        let dest = private_dir(t.path(), "dest");
        let name = "-한글 it's \"q\"";
        let at = dest.join(name);
        fs::write(&at, "old").unwrap();
        let (dir, stage, sp) = stage_in(&dest);
        fs::write(sp.join(name), "new").unwrap();
        let n = name.as_bytes();
        let asked = sh(&approval_cmd(&os, &dir, n));
        assert!(asked.status.success(), "{asked:?}");
        let (approved, ctime) = parse_approval(&asked.stdout).expect("told");
        // the same size, and the modification time put back
        let was = fs::metadata(&at).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        fs::write(&at, "OLD").unwrap();
        fs::File::options()
            .write(true)
            .open(&at)
            .unwrap()
            .set_modified(was)
            .unwrap();
        let from = cat(&[&stage, b"/", n]);
        let to = cat(&[&dir, b"/", n]);
        let how = Placing {
            replace: true,
            approved: Some((&approved, n)),
            approved_ctime: ctime.as_deref(),
            ..Placing::default()
        };
        let cmd = placing_cmd(&os, &from, &to, &stage, &how);
        assert_eq!(sh(&cmd).status.code(), Some(CHANGED_SINCE));
        assert_eq!(fs::read_to_string(&at).unwrap(), "OLD");
        // no ctime to be had when asked: the identity alone decides
        let how = Placing {
            approved_ctime: None,
            ..how
        };
        let cmd = placing_cmd(&os, &from, &to, &stage, &how);
        assert_eq!(sh(&cmd).status.code(), Some(0));
        assert_eq!(fs::read_to_string(&at).unwrap(), "new");
    }

    /// Copy over two files on a server without `mv -T`, with what was
    /// replaced left in the stages; `on_sync` sees each sync.
    fn bsd_overwrite(
        ctl: &mut Ctl,
        on_sync: impl Fn(usize) -> CmdOutput + Send + Sync + 'static,
        kept: bool,
    ) -> (Arc<Timed>, OpReport) {
        let syncs = std::sync::atomic::AtomicUsize::new(0);
        let inner = receiver(&["/dst/a", "/dst/b"], move || {
            on_sync(syncs.fetch_add(1, Ordering::SeqCst))
        });
        let f = instead(inner, move |c| {
            (kept && c.ends_with("|| exit 46")).then(|| code(OLD_KEPT))
        });
        let timed = Arc::new(Timed {
            inner: f,
            esc: Arc::default(),
            given: Mutex::default(),
        });
        let (_t, mut s, _) = sending(JobKind::Copy, &["a", "b"], &timed.inner);
        s.dst = Side::Remote(Arc::new(RemoteSession::new(
            "mac".into(),
            crate::remote::SshTarget {
                host: "prod-web".into(),
                port: None,
                control_path: p("/tmp/hdir-1/cm-%C"),
            },
            RemoteOs::Bsd,
            crate::remote::ScpMode::Sftp,
            Arc::clone(&timed) as Arc<dyn crate::session::Cmd>,
        )));
        let r = run(&s, ctl);
        (timed, r)
    }

    #[test]
    fn removing_the_replaced_files_has_a_limit_and_hears_esc() {
        let (timed, r) = bsd_overwrite(&mut overwriting(), |_| ok(""), true);
        assert_eq!(r.overwritten, 2, "{:?}", r.warnings);
        // two syncs, then the removal
        let given = timed.given.lock().unwrap().clone();
        assert_eq!(given, [(600, false), (600, false), (30, false)]);
        // Esc at the sync of the renames: nothing is removed, and told
        let mut ctl = overwriting();
        let cancel = Arc::clone(&ctl.cancel);
        let (timed, r) = bsd_overwrite(
            &mut ctl,
            move |n| {
                if n == 1 {
                    cancel.store(true, Ordering::SeqCst);
                }
                ok("")
            },
            true,
        );
        assert!(!steps(&timed.inner).contains(&"unstage"));
        let left: Vec<_> = r.warnings.iter().filter(|w| w.contains("/dst")).collect();
        assert_eq!(left.len(), 1, "{:?}", r.warnings);
    }

    #[test]
    fn a_recheck_that_fails_names_why() {
        let f = registered(instead(receiver(&[], || ok("")), |c| {
            if c.contains("| wc -c") && c.contains("printf 'l '") {
                Some(fail(1, "find: './d/x': Permission denied\n"))
            } else {
                asks_identity(c, STAGE).then(|| ok("7 1\n"))
            }
        }));
        let (_t, s, trash) = sending(JobKind::Move, &["a"], &f);
        let r = run(&s, &mut Ctl::new());
        assert!(trash.trashed.lock().unwrap().is_empty());
        assert!(
            r.warnings[0].contains("Permission denied"),
            "{:?}",
            r.warnings
        );
    }
}

/// The Windows upload path ([`send_up_packaged`]) on every platform, with a
/// fake ssh: each step's failure, or Esc, stops the ones after it.
#[cfg(test)]
mod packaged_upload_tests {
    use super::*;
    use crate::testutil::{FakeCmd, fail, ok, remote_cmd, session};
    use std::fs;

    const STAGE: &str = "/dst/.hdir-xfer.ABC123";

    /// A fake answering tar (local), scp and the unpack with these codes;
    /// `esc_on`: the step during which Esc is pressed.
    fn fake(
        tar: i32,
        scp: i32,
        unpack: i32,
        esc_on: Option<&'static str>,
        cancel: Arc<AtomicBool>,
    ) -> Arc<FakeCmd> {
        FakeCmd::new(move |a| {
            let step = if a[0] == "tar" {
                "tar"
            } else if a[0] == "scp" {
                "scp"
            } else {
                "unpack"
            };
            if esc_on == Some(step) {
                cancel.store(true, Ordering::SeqCst);
            }
            let c = match step {
                "tar" => tar,
                "scp" => scp,
                _ => unpack,
            };
            if c == 0 { ok("") } else { fail(c, "broken\n") }
        })
    }

    fn steps(f: &FakeCmd) -> Vec<String> {
        f.log
            .lock()
            .unwrap()
            .iter()
            .map(|a| match a[0].as_str() {
                "tar" | "scp" => a[0].clone(),
                _ => remote_cmd(a).map_or("?".into(), |_| "unpack".into()),
            })
            .collect()
    }

    fn send(f: &Arc<FakeCmd>, cancel: &AtomicBool) -> Result<(), String> {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("a"), "x").unwrap();
        let s = session(Arc::clone(f));
        let (name, st) = (OsString::from("a"), STAGE.as_bytes());
        let temp = tempfile::tempdir().unwrap();
        let mut open = false;
        let r = send_up_packaged(&s, t.path(), &name, st, temp.path(), cancel, &mut open);
        assert!(!open);
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);
        // tar reads from the source folder
        assert_eq!(f.log.lock().unwrap()[0][4], t.path().to_string_lossy());
        r
    }

    #[test]
    fn a_packaged_upload_tars_locally_then_scps_then_unpacks() {
        let cancel = Arc::new(AtomicBool::new(false));
        let f = fake(0, 0, 0, None, Arc::clone(&cancel));
        send(&f, &cancel).unwrap();
        assert_eq!(steps(&f), ["tar", "scp", "unpack"]);
        let log = f.log.lock().unwrap().clone();
        assert_eq!(log[0][..2], ["tar", "-cf"]);
        assert_eq!(log[0][3], "-C");
        assert_eq!(log[0][5], "./a");
        // the package tar wrote is the file scp sends
        let n = log[1].len();
        assert_eq!(log[1][n - 2], log[0][2], "{:?}", log[1]);
        assert_eq!(log[1].last().unwrap(), &format!("prod-web:{STAGE}/o.tar"));
        let unpack = String::from_utf8(unpack_cmd(STAGE.as_bytes(), b"o.tar", false)).unwrap();
        assert_eq!(remote_cmd(&log[2]), Some(unpack.as_str()));
        assert_eq!(pkg_name(b"o.tar"), b"p.tar", "never the item's own name");
        assert!(
            !std::path::Path::new(&log[0][2]).exists(),
            "the local package is gone"
        );
    }

    /// The package holds the user's files: `tar` finds its folder closed
    /// before it writes a byte, though the temp folder is open to all.
    #[cfg(windows)]
    #[test]
    fn a_package_is_closed_before_it_is_there() {
        use crate::platform::test_lets_everyone_in as everyone;
        for rules in [true, false] {
            let (_t, temp) = crate::temp_copy::tests::open_temp();
            let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
            let to = Arc::clone(&seen);
            let f = FakeCmd::new(move |a| {
                if a[0] == "tar" {
                    let pkg = Path::new(&a[2]);
                    to.lock().unwrap().push(everyone(pkg.parent().unwrap()));
                    fs::write(pkg, "x").unwrap();
                    to.lock().unwrap().push(everyone(pkg));
                }
                ok("")
            });
            let (no, mut open) = (AtomicBool::new(false), false);
            let (s, src) = (session(f), tempfile::tempdir().unwrap());
            crate::temp_copy::NO_RULES.set(!rules);
            let st = STAGE.as_bytes();
            let r = send_up_packaged(&s, src.path(), &"a".into(), st, &temp, &no, &mut open);
            crate::temp_copy::NO_RULES.set(false);
            r.unwrap();
            assert_eq!(*seen.lock().unwrap(), [!rules, !rules]);
            assert_eq!(open, !rules);
            let left = fs::read_dir(&temp).unwrap().flatten();
            assert_eq!(left.filter(|e| e.file_name() != "probe").count(), 0);
        }
    }

    #[test]
    fn a_crash_of_tar_says_what_to_do() {
        let no = AtomicBool::new(false);
        let t = tempfile::tempdir().unwrap();
        let f = FakeCmd::new(|_| fail(0xC000_0005_u32 as i32, ""));
        let (name, st) = ("a".into(), STAGE.as_bytes());
        let (temp, mut open) = (std::env::temp_dir(), false);
        let r = send_up_packaged(&session(f), t.path(), &name, st, &temp, &no, &mut open);
        let e = r.unwrap_err();
        assert!(e.contains("tar.exe") && e.contains("이모지"), "{e}");
    }

    #[test]
    fn a_failed_step_stops_the_ones_after_it() {
        for (tar, scp, unpack, want) in [
            (2, 0, 0, vec!["tar"]),
            (0, 1, 0, vec!["tar", "scp"]),
            (0, 0, 2, vec!["tar", "scp", "unpack"]),
        ] {
            let cancel = Arc::new(AtomicBool::new(false));
            let f = fake(tar, scp, unpack, None, Arc::clone(&cancel));
            let r = send(&f, &cancel);
            assert!(r.is_err(), "{want:?}");
            assert_eq!(steps(&f), want);
            let pkg = f.log.lock().unwrap()[0][2].clone();
            assert!(!std::path::Path::new(&pkg).exists(), "package removed");
        }
    }

    #[test]
    fn esc_during_a_step_stops_the_ones_after_it() {
        for (on, want) in [("tar", vec!["tar"]), ("scp", vec!["tar", "scp"])] {
            let cancel = Arc::new(AtomicBool::new(false));
            let f = fake(0, 0, 0, Some(on), Arc::clone(&cancel));
            assert!(send(&f, &cancel).is_err(), "{on}");
            assert_eq!(steps(&f), want, "{on}");
        }
    }

    #[cfg(windows)]
    struct Ctl(Arc<AtomicBool>);

    #[cfg(windows)]
    impl OpControl for Ctl {
        fn on_progress(&mut self, _: u64, _: &Path) {}
        fn is_cancelled(&self) -> bool {
            self.0.load(Ordering::SeqCst)
        }
        fn on_conflict(&mut self, dest: &Path) -> ConflictAction {
            panic!("no conflict here: {dest:?}")
        }
    }

    #[cfg(windows)]
    impl TransferCtl for Ctl {
        fn started(&mut self, _: Totals) {}
        fn cancel_flag(&self) -> &AtomicBool {
            &self.0
        }
    }

    /// Moving up from Windows, the whole way: the source goes to the trash
    /// only when every step worked, and the stage on the server is removed
    /// when one did not.
    #[cfg(windows)]
    #[test]
    fn a_move_up_keeps_the_source_unless_every_step_worked() {
        use crate::testutil::{code, fake_mktemp};
        // (step, whether it fails, whether Esc is pressed during it)
        for (bad, fails, esc) in [
            (None, false, false),
            // something shut off from other users here: moved all the same
            (Some("shut"), false, false),
            (Some("tar"), true, false),
            (Some("scp"), true, false),
            (Some("unpack"), true, false),
            (Some("place"), true, false),
            (Some("tar"), true, true),
            (Some("scp"), true, true),
            (Some("unpack"), true, true),
            (Some("tar"), false, true),
            (Some("scp"), false, true),
            (Some("unpack"), false, true),
            // the source gets more text while it is sent
            (Some("changed"), true, false),
            // what is checked between the placing and the trash
            (Some("there"), true, false),
            (Some("count"), true, false),
            (Some("other"), true, false),
            (Some("rewritten"), true, false),
        ] {
            let t = tempfile::tempdir().unwrap();
            let file = t.path().join("a");
            fs::write(&file, "x").unwrap();
            let shut = bad == Some("shut");
            if shut {
                crate::platform::make_private(&file).unwrap();
            }
            let cancel = Arc::new(AtomicBool::new(false));
            let (flag, placed) = (Arc::clone(&cancel), AtomicBool::new(false));
            let sent = file.clone();
            let f = FakeCmd::new(move |a| {
                let c = remote_cmd(a).unwrap_or_default();
                let step = match a[0].as_str() {
                    "tar" | "scp" => a[0].as_str(),
                    _ if c.contains("tar -xpof") => "unpack",
                    _ if c.ends_with("|| exit 46") => "place",
                    _ => "",
                };
                if !step.is_empty() && bad == Some(step) {
                    if esc {
                        flag.store(true, Ordering::SeqCst);
                    }
                    if fails {
                        return fail(1, "broken\n");
                    }
                }
                if step == "scp" && bad == Some("changed") {
                    fs::write(&sent, "x and more").unwrap();
                }
                if step == "place" {
                    placed.store(true, Ordering::SeqCst);
                    return ok("7:5\n\0");
                }
                if c.starts_with("if [ -L '") && step.is_empty() {
                    let there = placed.load(Ordering::SeqCst) && bad != Some("there");
                    return code(if there { IS_OTHER } else { NOT_THERE });
                }
                let count = if bad == Some("count") { "2\n" } else { "1\n" };
                // what is there: asked in the stage, then before the trash
                if c.contains("printf 'l '") {
                    if !c.contains("for f do printf .") {
                        return ok("9 1\n");
                    }
                    let id = if bad == Some("other") { "8 1" } else { "9 1" };
                    let ctime = if bad == Some("rewritten") {
                        "7:6"
                    } else {
                        "7:5"
                    };
                    return ok(&format!("{id}\n\0{ctime}\n\0{count}"));
                }
                if c.contains("for f do printf .") {
                    return ok(count);
                }
                fake_mktemp(c).unwrap_or_else(|| ok(""))
            });
            let trash = Arc::new(crate::trash::FakeTrash::new());
            // Windows' ssh has no master, so no socket
            let server = Arc::new(RemoteSession::new(
                "prod".into(),
                crate::remote::SshTarget {
                    host: "prod-web".into(),
                    port: None,
                    control_path: PathBuf::new(),
                },
                RemoteOs::Linux,
                crate::remote::ScpMode::Sftp,
                Arc::clone(&f) as Arc<dyn crate::session::Cmd>,
            ));
            let spec = TransferSpec {
                kind: JobKind::Move,
                src: Side::Local,
                src_dir: t.path().to_path_buf(),
                names: vec!["a".into()],
                dst: Side::Remote(Arc::clone(&server)),
                dest_dir: PathBuf::from("/dst"),
                trash: Arc::clone(&trash) as Arc<dyn TrashBackend>,
                rsync: Default::default(),
            };
            let r = run(&spec, &mut Ctl(cancel));
            let case = format!(
                "{bad:?} fails={fails} esc={esc}: {r:?}\n{:?}",
                f.remote_cmds()
            );
            let unstage = String::from_utf8(unstage_cmd(STAGE.as_bytes())).unwrap();
            let cleaned = f.remote_cmds().contains(&unstage);
            if bad.is_none() || shut {
                assert_eq!((&r.outcome, r.copied), (&OpOutcome::Done, 1), "{case}");
                assert_eq!(*trash.trashed.lock().unwrap(), vec![file], "{case}");
                let told = r
                    .warnings
                    .iter()
                    .any(|w| w.contains("(a ") && w.contains("chmod"));
                assert_eq!(told, shut, "{case}");
                assert_eq!(r.warnings.len(), usize::from(shut), "only that: {case}");
                continue;
            }
            assert_eq!(r.copied, 0, "{case}");
            assert!(trash.trashed.lock().unwrap().is_empty(), "{case}");
            assert!(fs::read(&file).unwrap().starts_with(b"x"), "{case}");
            let arrived = matches!(
                bad,
                Some("there" | "count" | "changed" | "other" | "rewritten")
            );
            if arrived || (bad == Some("unpack") && !fails) {
                let says = !r.warnings.is_empty() || matches!(r.outcome, OpOutcome::Failed(_));
                assert!(says, "{case}");
                continue; // in place: no stage is left
            }
            assert_eq!(r.outcome == OpOutcome::Cancelled, esc, "{case}");
            assert!(cleaned, "{case}");
        }
    }
}

#[cfg(all(test, windows))]
mod windows_stamp_tests {
    use super::*;

    #[test]
    fn a_same_size_edit_with_its_mtime_put_back_is_seen() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("f");
        std::fs::write(&f, "abc").unwrap();
        let no = AtomicBool::new(false);
        let name = OsString::from("f");
        let before = stamp(&Side::Local, t.path(), &name, &no).unwrap();
        let mtime = std::fs::metadata(&f).unwrap().modified().unwrap();
        std::fs::write(&f, "xyz").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&f)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
        assert_ne!(stamp(&Side::Local, t.path(), &name, &no).unwrap(), before);
    }
}

/// tar.exe reads its arguments in the system's code page. No code page holds
/// both Hangul and Thai, so a test with both fails on every system when that
/// matters.
#[cfg(all(test, windows))]
mod windows_tar_name_tests {
    use super::*;
    use crate::testutil::{FakeCmd, ok, session};
    use std::fs;
    use std::io::{Seek, Write};
    use std::time::Duration;

    const NAME: &str = "한글ไทย";

    /// An archive of one empty file as GNU tar writes it: the name's bytes as
    /// they are, nothing about their encoding.
    fn archive(name: &str) -> fs::File {
        let mut h = [0u8; 512];
        h[..name.len()].copy_from_slice(name.as_bytes());
        h[100..108].copy_from_slice(b"0000644\0");
        h[108..116].copy_from_slice(b"0000000\0");
        h[116..124].copy_from_slice(b"0000000\0");
        h[124..136].copy_from_slice(b"00000000000\0");
        h[136..148].copy_from_slice(b"00000000000\0");
        h[148..156].fill(b' ');
        h[156] = b'0';
        h[257..265].copy_from_slice(b"ustar  \0");
        let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
        h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        let mut f = tempfile::tempfile().unwrap();
        f.write_all(&h).unwrap();
        f.write_all(&[0; 1024]).unwrap();
        f.rewind().unwrap();
        f
    }

    #[test]
    fn names_are_read_as_utf8_into_any_folder() {
        let t = tempfile::tempdir().unwrap();
        for dir in ["plain", NAME] {
            let d = t.path().join(dir);
            fs::create_dir(&d).unwrap();
            // as a panel gives it (`\\?\`), and as typed
            for d in [
                d.clone(),
                crate::platform::canonicalize(&d).unwrap(),
                fs::canonicalize(&d).unwrap(),
            ] {
                // unpacked here, not by tar.exe: names the code page lacks
                // and decomposed ones (HDIR-132) are kept as sent
                for name in ["a", "한글", NAME, "\u{1112}\u{1161}\u{11ab}e\u{301}"] {
                    let argv = local_tar_in(&d, TarMeta::NONE);
                    assert_eq!(argv, [crate::untar::UNTAR.as_ref(), d.as_os_str()]);
                    let f = archive(&format!("./{name}"));
                    let r = crate::untar::unpack(f, &d, &AtomicBool::new(false));
                    assert_eq!(r, Ok(crate::untar::Skips::default()), "{d:?} {name}");
                    let got: Vec<_> = fs::read_dir(&d)
                        .unwrap()
                        .map(|e| e.unwrap().file_name())
                        .collect();
                    assert_eq!(got, [name], "{d:?}");
                    fs::remove_file(d.join(name)).unwrap();
                }
            }
        }
    }

    /// What tar.exe would take for another file (`?` is a wildcard to it, and
    /// `ő` may become `o`) is not sent at all.
    #[test]
    fn a_name_tar_would_misread_is_refused() {
        let t = tempfile::tempdir().unwrap();
        for n in [NAME, "ab", "xไทยő한", "a＂b한ไ"] {
            let f = FakeCmd::new(|_| ok(""));
            let no = AtomicBool::new(false);
            let (s, temp, mut open) = (session(Arc::clone(&f)), std::env::temp_dir(), false);
            let r = send_up_packaged(&s, t.path(), &n.into(), b"/st", &temp, &no, &mut open);
            let ran = !f.log.lock().unwrap().is_empty();
            assert_eq!((r.is_ok(), ran), (n == "ab", n == "ab"), "{n}: {r:?}");
        }
    }

    /// The real tar.exe, from a folder it could not be told the name of.
    #[test]
    fn an_upload_is_packed_from_any_folder() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join(NAME);
        fs::create_dir(&d).unwrap();
        fs::write(d.join("a"), "x").unwrap();
        let (out, no) = (t.path().join("o.tar"), AtomicBool::new(false));
        let argv = [
            "tar".into(),
            "-cf".into(),
            out.clone().into_os_string(),
            "-C".into(),
            d.into_os_string(),
            OsString::from("./a"),
        ];
        let o = crate::session::run_cancellable(&argv, Duration::from_secs(30), &no);
        assert_eq!(o.code, Some(0), "{o:?}");
        assert!(fs::read(&out).unwrap().starts_with(b"./a\0"));
    }
}

/// HDIR-139/140: a download whose unpack left entries out (told by the
/// run's stdout) is a copy with a warning, and a move that keeps its source.
#[cfg(all(test, windows))]
mod windows_skip_tests {
    use super::*;
    use crate::testutil::{FakeCmd, code, fake_mktemp, ok, remote_cmd, session};
    use std::fs;

    /// A tar stream of folders (`/` at the end) and one-byte files, names as
    /// given.
    fn tar_of(names: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        for n in names {
            let dir = n.ends_with('/');
            let mut h = tar::Header::new_gnu();
            h.as_old_mut().name[..n.len()].copy_from_slice(n.as_bytes());
            h.set_entry_type(if dir {
                tar::EntryType::Directory
            } else {
                tar::EntryType::Regular
            });
            h.set_mode(0o644);
            h.set_mtime(1_600_000_000);
            h.set_size(u64::from(!dir));
            h.set_cksum();
            out.extend_from_slice(h.as_bytes());
            if !dir {
                out.extend_from_slice(&[b'x'; 1]);
                out.resize(out.len().div_ceil(512) * 512, 0);
            }
        }
        out.extend_from_slice(&[0; 1024]);
        out
    }

    const GOOD_AND_BAD: [&str; 3] = ["d/", "d/good.txt", "d/a:b"];
    const COLLIDING: [&str; 4] = ["d/", "d/Readme", "d/README", "d/a:b"];

    struct Quiet(Arc<AtomicBool>);

    impl OpControl for Quiet {
        fn on_progress(&mut self, _: u64, _: &Path) {}
        fn is_cancelled(&self) -> bool {
            self.0.load(Ordering::SeqCst)
        }
        fn on_conflict(&mut self, dest: &Path) -> ConflictAction {
            panic!("no conflict here: {dest:?}")
        }
    }

    impl TransferCtl for Quiet {
        fn started(&mut self, _: Totals) {}
        fn cancel_flag(&self) -> &AtomicBool {
            &self.0
        }
    }

    /// Downloads the folder `/srv/d` that holds a good file and `a:b` into
    /// `dest`; the server counts `remote_count` entries. The pipe is
    /// answered as the real one would: the stream unpacked by
    /// [`crate::untar::unpack`], told as `session::untar_file` tells it.
    fn download(
        kind: JobKind,
        dest: &Path,
        remote_count: &'static str,
        sent: &'static [&'static str],
    ) -> (OpReport, Arc<FakeCmd>, Arc<crate::trash::FakeTrash>) {
        let f = FakeCmd::new(move |a| {
            if a[0] == "pipe" {
                let stage = Path::new(a.last().unwrap());
                let tarball = tar_of(sent);
                let skips = crate::untar::unpack(&tarball[..], stage, &AtomicBool::new(false))
                    .expect("the good file is received");
                return crate::session::CmdOutput {
                    code: Some(0),
                    stdout: skips.to_stdout(),
                    stderr: Vec::new(),
                };
            }
            let c = remote_cmd(a).unwrap_or_default();
            if c.starts_with("if [ -d '") {
                return ok("7:8\n"); // the source is a folder: its dev:inode
            }
            if c.starts_with("if [ -L '") {
                return code(IS_DIR);
            }
            if c.contains("for f do printf .") {
                return ok(remote_count);
            }
            if c.starts_with("cd -- ") && c.contains("du -sk") {
                return ok("0\0"); // the size scan: one record
            }
            if c.ends_with("&& stat -c %d:%i -- .") {
                return ok("5:6\n");
            }
            if c.contains("| cksum") {
                return ok("1 2\n");
            }
            if c.contains("ls -dn --") || c.contains("then python3 -c '") {
                return ok("0\n"); // no ACLs, no user.* xattrs
            }
            if let Some(o) = crate::testutil::fake_quarantine(c) {
                return o;
            }
            fake_mktemp(c).unwrap_or_else(|| ok(""))
        });
        let trash = Arc::new(crate::trash::FakeTrash::new());
        let spec = TransferSpec {
            kind,
            src: Side::Remote(session(Arc::clone(&f))),
            src_dir: PathBuf::from("/srv"),
            names: vec!["d".into()],
            dst: Side::Local,
            dest_dir: dest.to_path_buf(),
            trash: Arc::clone(&trash) as Arc<dyn TrashBackend>,
            rsync: Default::default(),
        };
        let r = run(&spec, &mut Quiet(Arc::new(AtomicBool::new(false))));
        (r, f, trash)
    }

    #[test]
    fn a_copy_that_left_names_out_is_done_with_a_warning() {
        let t = tempfile::tempdir().unwrap();
        // d, good.txt and a:b: two arrived and one was left out
        let (r, _, _) = download(JobKind::Copy, t.path(), "3\n", &GOOD_AND_BAD);
        assert_eq!(
            (&r.outcome, r.copied, r.partial),
            (&OpOutcome::Done, 1, 0),
            "{r:?}"
        );
        assert_eq!(fs::read(t.path().join("d").join("good.txt")).unwrap(), b"x");
        assert!(!t.path().join("d").join("a:b").exists());
        assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
        assert!(r.warnings[0].contains("a:b"), "{:?}", r.warnings);
    }

    /// What was left out is added to what arrived before comparing with the
    /// server's count: a case-only collision still shows.
    #[test]
    fn a_collision_is_still_seen_when_something_was_left_out() {
        let t = tempfile::tempdir().unwrap();
        // d, Readme, README, a:b: README replaced Readme on this disk
        let (r, _, _) = download(JobKind::Copy, t.path(), "4\n", &COLLIDING);
        assert_eq!((r.copied, r.partial), (0, 1), "{r:?}");
        assert!(
            r.warnings.iter().any(|w| w.contains("a:b")),
            "{:?}",
            r.warnings
        );
        assert!(
            r.warnings
                .iter()
                .any(|w| w.contains("합쳐졌을") || w.contains("merged")),
            "{:?}",
            r.warnings
        );
    }

    #[test]
    fn a_move_that_left_names_out_keeps_the_source() {
        let t = tempfile::tempdir().unwrap();
        // as many entries as arrived (d and good.txt): only the skip tells
        let (r, f, trash) = download(JobKind::Move, t.path(), "2\n", &GOOD_AND_BAD);
        assert_eq!(
            (&r.outcome, r.copied, r.partial),
            (&OpOutcome::Done, 0, 1),
            "{r:?}"
        );
        assert!(
            !f.remote_cmds().iter().any(|c| c.contains("rm -rf")),
            "the server's source stays: {:?}",
            f.remote_cmds()
        );
        assert!(trash.trashed.lock().unwrap().is_empty());
        assert_eq!(fs::read(t.path().join("d").join("good.txt")).unwrap(), b"x");
        assert!(
            r.warnings.iter().any(|w| w.contains("a:b")),
            "what was left out is told: {:?}",
            r.warnings
        );
        assert!(
            r.warnings
                .iter()
                .any(|w| w.contains("원본") || w.contains("ource")),
            "and that the source stayed: {:?}",
            r.warnings
        );
    }
}

#[cfg(all(test, windows))]
mod windows_place_tests {
    use super::*;
    use std::fs;

    #[test]
    fn an_approved_overwrite_replaces_a_read_only_file() {
        let t = tempfile::tempdir().unwrap();
        let dest = t.path().join("dest");
        fs::create_dir(&dest).unwrap();
        let old = dest.join("a.txt");
        fs::write(&old, "old").unwrap();
        let mut ro = fs::metadata(&old).unwrap().permissions();
        ro.set_readonly(true);
        fs::set_permissions(&old, ro).unwrap();
        let stage = local_stage(&dest).unwrap();
        fs::write(stage.path().join("a.txt"), "new").unwrap();
        let r = place(
            Stage::Local(stage, dest.clone()),
            &"a.txt".into(),
            Placing {
                replace: true,
                ..Default::default()
            },
            None,
        );
        assert!(matches!(r, Ok(Placed::Done(None))), "{r:?}");
        assert_eq!(fs::read(&old).unwrap(), b"new");
    }

    fn icacls(args: &[&std::ffi::OsStr]) {
        let o = std::process::Command::new("icacls").args(args).output();
        let o = o.unwrap();
        assert!(o.status.success(), "{o:?}");
    }

    /// `grant` for this user is the only rule of the folder `d`.
    ///
    /// `/inheritance:r` alone does not do that everywhere: in a folder whose
    /// rules are not marked as inherited automatically (the temporary folder
    /// of GitHub's runners) it keeps what `d` got from there as rules of its
    /// own, and `d` hands down all that is needed (HDIR-237).
    fn only_mine(d: &Path, grant: &str) {
        let me = std::env::var("USERNAME").unwrap();
        let d = d.as_os_str();
        icacls(&[d, "/inheritance:r".as_ref()]);
        // SYSTEM, Administrators
        for who in ["*S-1-5-18", "*S-1-5-32-544", &me] {
            icacls(&[d, "/remove".as_ref(), who.as_ref()]);
        }
        // (the owner may still set rules)
        icacls(&[d, "/grant".as_ref(), format!("{me}:{grant}").as_ref()]);
        let sddl = crate::platform::test_sddl(Path::new(d));
        assert_eq!(sddl.matches("(A;").count(), 1, "{sddl}");
    }

    use crate::platform::test_lets_everyone_in as everyone;

    fn shared(t: &Path) -> PathBuf {
        let d = t.join("shared");
        fs::create_dir(&d).unwrap();
        icacls(&[
            d.as_os_str(),
            "/grant".as_ref(),
            "*S-1-1-0:(OI)(CI)(F)".as_ref(),
        ]);
        assert!(everyone(&d));
        d
    }

    #[test]
    fn a_stage_in_a_shared_folder_is_private_and_stays_put() {
        let t = tempfile::tempdir().unwrap();
        let d = shared(t.path());
        let st = local_stage(&d).unwrap();
        let p = st.path().to_path_buf();
        fs::write(p.join("f"), "x").unwrap();
        assert!(!everyone(&p) && !everyone(&p.join("f")));
        assert!(fs::rename(&p, d.join("swapped")).is_err(), "held in place");
        assert!(fs::rename(&d, t.path().join("other")).is_err(), "above too");
        st.close().unwrap();
        assert!(!p.exists());
        let p = {
            let st = local_stage(&d).unwrap();
            st.path().to_path_buf()
        };
        assert!(!p.exists(), "removed on drop");
    }

    /// A directory link at `link` to `target`: a symlink where the account
    /// may make one, else a junction (which needs no right).
    fn link_dir(target: &Path, link: &Path) {
        match std::os::windows::fs::symlink_dir(target, link) {
            Ok(()) => {}
            // ERROR_PRIVILEGE_NOT_HELD: no symlink right on this account
            Err(e) if e.raw_os_error() == Some(1314) => {
                let o = std::process::Command::new("cmd")
                    .args(["/c", "mklink", "/J"])
                    .arg(link)
                    .arg(target)
                    .output()
                    .unwrap();
                assert!(o.status.success(), "{o:?}");
            }
            Err(e) => panic!("{e}"),
        }
    }

    /// Only items with rules of their own are found, and a junction to a
    /// private folder is not looked into (tar does not send what is behind
    /// it).
    #[test]
    fn items_with_their_own_rules_are_found_but_not_behind_a_junction() {
        let t = tempfile::tempdir().unwrap();
        let no = AtomicBool::new(false);
        let find = |name: &str| {
            first_closed_off(t.path(), name.as_ref(), &closed_here, &mut |_| {
                !no.load(Ordering::Relaxed)
            })
        };
        fs::create_dir_all(t.path().join("top/d")).unwrap();
        fs::write(t.path().join("top/d/f"), "x").unwrap();
        assert_eq!(find("top"), None, "rules from the folder");
        let shut = t.path().join("shut");
        fs::create_dir(&shut).unwrap();
        crate::platform::make_private(&shut).unwrap();
        let o = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(t.path().join("top").join("j"))
            .arg(&shut)
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
        assert_eq!(find("top"), None, "behind a junction");
        let f = t.path().join("top").join("d").join("f");
        crate::platform::make_private(&f).unwrap();
        assert_eq!(find("top"), Some(Path::new("top").join("d").join("f")));
        assert_eq!(find("shut"), Some(PathBuf::from("shut")));
    }

    #[test]
    fn placed_items_follow_their_folder_except_private_ones() {
        let t = tempfile::tempdir().unwrap();
        let d = shared(t.path());
        let st = local_stage(&d).unwrap();
        let top = st.path().join("top");
        fs::create_dir_all(top.join("shut")).unwrap();
        for f in ["pub", "key", "shut\\in"] {
            fs::write(top.join(f), "x").unwrap();
        }
        for p in ["key", "shut"] {
            crate::platform::make_private(&top.join(p)).unwrap();
        }
        assert!(matches!(
            place(
                Stage::Local(st, d.clone()),
                &"top".into(),
                Placing {
                    replace: false,
                    ..Default::default()
                },
                None
            ),
            Ok(Placed::Done(None))
        ));
        for (p, open) in [
            ("", true),
            ("pub", true),
            ("key", false),
            ("shut", false),
            ("shut\\in", false),
        ] {
            assert_eq!(everyone(&d.join("top").join(p)), open, "{p:?}");
        }
    }

    /// What a link in the received item points to is left alone, as is a link
    /// that is the item itself.
    #[test]
    fn links_in_placed_items_leave_their_targets_alone() {
        let t = tempfile::tempdir().unwrap();
        let d = shared(t.path());
        let outside = t.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("mine"), "x").unwrap();
        assert!(!everyone(&outside.join("mine")));
        let st = local_stage(&d).unwrap();
        let top = st.path().join("top");
        fs::create_dir(&top).unwrap();
        link_dir(&outside, &top.join("ln"));
        assert!(matches!(
            place(
                Stage::Local(st, d.clone()),
                &"top".into(),
                Placing {
                    replace: false,
                    ..Default::default()
                },
                None
            ),
            Ok(Placed::Done(None))
        ));
        assert!(!everyone(&outside) && !everyone(&outside.join("mine")));
        // a link as the item itself: what it points to is left alone
        let st = local_stage(&d).unwrap();
        link_dir(&outside, &st.path().join("ln"));
        assert!(crate::platform::make_private(&st.path().join("ln")).is_err());
        assert!(matches!(
            place(
                Stage::Local(st, d.clone()),
                &"ln".into(),
                Placing {
                    replace: false,
                    ..Default::default()
                },
                None
            ),
            Ok(Placed::Done(None))
        ));
        assert!(!everyone(&outside) && !everyone(&outside.join("mine")));
    }

    /// A listing that goes through a link in the received item (`item/ln/x`,
    /// `ln` pointing out of the stage) must not change what is outside: the
    /// entry cannot be applied, so the whole item is made private.
    #[test]
    fn a_listed_entry_behind_a_link_is_never_followed() {
        let no = AtomicBool::new(false);
        let t = tempfile::tempdir().unwrap();
        let d = shared(t.path());
        let outside = t.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("x"), "x").unwrap();
        let before = crate::platform::test_sddl(&outside.join("x"));
        let st = local_stage(&d).unwrap();
        let item = st.path().join("item");
        fs::create_dir(&item).unwrap();
        link_dir(&outside, &item.join("ln"));
        let listed = Some(vec![PathBuf::from("item").join("ln").join("x")]);
        let w = keep_private(listed, &"item".into(), &st, &no).unwrap();
        assert!(w.is_some(), "not applied, so said: {w:?}");
        assert_eq!(crate::platform::test_sddl(&outside.join("x")), before);
        assert!(!everyone(&item), "the whole item is private");
    }

    /// A folder that hands its rules down too little (to subfolders only, or
    /// to nothing): what is received there is made this user's, said so when
    /// others lose access the folder gave them, and a link received there
    /// keeps rules too (HDIR-129, HDIR-137).
    #[test]
    fn a_folder_that_hands_down_too_little_makes_received_items_yours() {
        let t = tempfile::tempdir().unwrap();
        for (name, everyone_gets) in [
            ("dirs", "*S-1-1-0:(CI)(F)"),
            ("files", "*S-1-1-0:(OI)(F)"),
            ("self", "*S-1-1-0:(F)"),
        ] {
            let d = t.path().join(name);
            fs::create_dir(&d).unwrap();
            only_mine(&d, "(F)");
            icacls(&[d.as_os_str(), "/grant".as_ref(), everyone_gets.as_ref()]);
            let st = local_stage(&d).unwrap();
            let item = st.path().join("item");
            fs::create_dir(&item).unwrap();
            fs::write(item.join("f"), "x").unwrap();
            let to = d.join("item");
            let (r, w) = rename_and_share(&item, &to, &|| fs::rename(&item, &to));
            assert!(r.is_ok(), "{name}: {r:?}");
            // told only where others lose what the folder gave them
            let w = w.unwrap_or_default();
            let told = w.contains("물려주는") || w.contains("hands down");
            assert_eq!(told, name != "self", "{name}: {w}");
            assert_eq!(fs::read(to.join("f")).unwrap(), b"x", "{name}");
            assert!(!everyone(&to), "{name}");
            // a folder link (a junction without the symlink right) received
            // there: rules on the link itself, none through it
            let outside = t.path().join(format!("outside-{name}"));
            fs::create_dir(&outside).unwrap();
            fs::write(outside.join("mine"), "x").unwrap();
            let before = (
                crate::platform::test_sddl(&outside),
                crate::platform::test_sddl(&outside.join("mine")),
            );
            let j = st.path().join("j");
            link_dir(&outside, &j);
            let to = d.join("j");
            let (r, _) = rename_and_share(&j, &to, &|| fs::rename(&j, &to));
            assert!(r.is_ok(), "{name}: {r:?}");
            let sddl = crate::platform::test_sddl(&to);
            assert!(
                sddl.contains("(A;"),
                "{name}: the folder link keeps rules: {sddl}"
            );
            let after = (
                crate::platform::test_sddl(&outside),
                crate::platform::test_sddl(&outside.join("mine")),
            );
            assert_eq!(after, before, "{name}: nothing changed through it");
            fs::remove_dir(&to).unwrap();
            // a file link received there
            let ln = st.path().join("ln");
            if let Err(e) = std::os::windows::fs::symlink_file("f-target", &ln) {
                assert_eq!(e.raw_os_error(), Some(1314), "{e}");
                continue;
            }
            let to = d.join("ln");
            let (r, _) = rename_and_share(&ln, &to, &|| fs::rename(&ln, &to));
            assert!(r.is_ok(), "{name}: {r:?}");
            let sddl = crate::platform::test_sddl(&to);
            assert!(sddl.contains("(A;"), "{name}: the link keeps rules: {sddl}");
            fs::remove_file(&to).unwrap();
        }
    }

    /// A folder with rules for itself only (or only for subfolders) hands
    /// nothing down: what is received there is still this user's to use.
    #[test]
    fn items_in_a_folder_that_hands_no_rules_down_stay_usable() {
        for grant in ["(F)", "(CI)(F)"] {
            let t = tempfile::tempdir().unwrap();
            let d = t.path().join("own");
            fs::create_dir(&d).unwrap();
            only_mine(&d, grant);
            for name in ["file", "dir"] {
                let st = local_stage(&d).unwrap();
                if name == "dir" {
                    fs::create_dir(st.path().join(name)).unwrap();
                    fs::write(st.path().join("dir").join("in"), "x").unwrap();
                } else {
                    fs::write(st.path().join(name), "x").unwrap();
                }
                let r = place(
                    Stage::Local(st, d.clone()),
                    &name.into(),
                    Placing {
                        replace: false,
                        ..Default::default()
                    },
                    None,
                );
                assert!(matches!(r, Ok(Placed::Done(None))), "{r:?}");
            }
            for f in ["file", "dir\\in"] {
                let got = fs::read(d.join(f));
                assert_eq!(got.ok().as_deref(), Some(&b"x"[..]), "{grant} {f}");
            }
        }
    }

    /// A file server that refuses such rules: the item has those of its
    /// folder all along, and nothing is said.
    #[test]
    fn a_stage_that_could_not_be_private_still_works() {
        let t = tempfile::tempdir().unwrap();
        let d = shared(t.path());
        let st = LocalStage::create(STAGE_PREFIX, &d, false).unwrap();
        assert!(!st.is_private() && everyone(st.path()));
        fs::write(st.path().join("a"), "x").unwrap();
        let r = place(
            Stage::Local(st, d.clone()),
            &"a".into(),
            Placing {
                replace: false,
                ..Default::default()
            },
            None,
        );
        assert!(matches!(r, Ok(Placed::Done(None))), "{r:?}");
        assert!(everyone(&d.join("a")));
    }

    /// What the server said decides who may read.
    #[test]
    fn an_unclear_permission_scan_keeps_the_whole_item_private() {
        let no = AtomicBool::new(false);
        let l = |v: &[&str]| Some(v.iter().map(PathBuf::from).collect::<Vec<_>>());
        for (listed, private, warned) in [
            (l(&[]), false, false),
            (l(&["a"]), true, false),
            (l(&["a/gone"]), true, true),
            (None, true, true),
        ] {
            let t = tempfile::tempdir().unwrap();
            let d = shared(t.path());
            let st = local_stage(&d).unwrap();
            assert!(st.is_private());
            fs::write(st.path().join("a"), "x").unwrap();
            let w = keep_private(listed.clone(), &"a".into(), &st, &no).unwrap();
            assert_eq!(w.is_some(), warned, "{listed:?} {w:?}");
            let r = place(
                Stage::Local(st, d.clone()),
                &"a".into(),
                Placing {
                    replace: false,
                    ..Default::default()
                },
                None,
            );
            assert!(matches!(r, Ok(Placed::Done(None))), "{r:?}");
            assert_eq!(!everyone(&d.join("a")), private, "{listed:?}");
            // where nothing can be private: received all the same, and said
            let st = LocalStage::create(STAGE_PREFIX, &d, false).unwrap();
            fs::write(st.path().join("a"), "x").unwrap();
            let w = keep_private(listed.clone(), &"a".into(), &st, &no).unwrap();
            assert_eq!(w.is_some(), listed != l(&[]), "{listed:?} {w:?}");
            restrict(&Stage::Local(st, d.clone()), &"a".into()).unwrap();
        }
        let t = tempfile::tempdir().unwrap();
        let st = local_stage(t.path()).unwrap();
        let stop = AtomicBool::new(true);
        assert!(keep_private(l(&["a"]), &"a".into(), &st, &stop).is_err());
    }

    /// A listed `item/foo.` is not the received `item/foo` (Win32 would read
    /// both as one): it cannot be applied, so the whole item is made private
    /// and said so, and `foo` is not taken for what was listed.
    #[test]
    fn a_listed_name_win32_would_rewrite_makes_the_whole_item_private() {
        let no = AtomicBool::new(false);
        let t = tempfile::tempdir().unwrap();
        let d = shared(t.path());
        let st = local_stage(&d).unwrap();
        let item = st.path().join("item");
        fs::create_dir(&item).unwrap();
        fs::write(item.join("foo"), "x").unwrap();
        let listed = Some(vec![PathBuf::from("item").join("foo.")]);
        let w = keep_private(listed, &"item".into(), &st, &no).unwrap();
        assert!(w.is_some(), "the entry could not be applied: {w:?}");
        assert!(!everyone(&item), "the whole item is private");
    }

    #[test]
    fn an_item_left_with_empty_rules_is_not_reported_as_only_yours() {
        let plain = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        let emptied = crate::platform::emptied_rules(std::io::Error::from(
            std::io::ErrorKind::PermissionDenied,
        ));
        let (a, b) = (share_warning(&plain), share_warning(&emptied));
        assert_ne!(a, b);
        assert!(a.contains("Only you") || a.contains("현재 사용자만"), "{a}");
        assert!(b.contains("empty") || b.contains("비어"), "{b}");
    }

    #[test]
    fn names_windows_does_not_receive_are_left_out_of_the_private_list() {
        // not received ([`crate::untar`]), so nothing to make private; the
        // others are still listed
        for bad in [
            "a/key::$DATA",
            "a/b:c",
            "a/q?x",
            "a/trail.",
            "a/CON",
            "a/trail ",
            "a/under:dir/x",
        ] {
            let rec = format!("./{bad}\0./a/ok\0");
            let got = parse_private(rec.as_bytes(), &"a".into());
            assert_eq!(got, Some(vec!["a/ok".into()]), "{bad}");
        }
        let got = parse_private(b"./a/\xff\0./a/ok\0", &"a".into());
        assert_eq!(got, Some(vec!["a/ok".into()]), "not UTF-8");
        // a hostile listing is still no listing
        assert_eq!(parse_private(b"./a/../b\0", &"a".into()), None);
    }

    /// A private entry that was left out must not make Win32 act on a
    /// sibling (`trail.` is `trail` to it).
    #[test]
    fn only_what_was_received_by_that_exact_name_is_made_private() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("a");
        fs::create_dir_all(d.join("sub")).unwrap();
        fs::write(d.join("trail"), "x").unwrap();
        fs::write(d.join("sub").join("f"), "x").unwrap();
        fs::create_dir(d.join("dir")).unwrap();
        fs::write(d.join("dir").join("x"), "x").unwrap();
        let list: Vec<PathBuf> = [
            "a/trail", "a/trail.", "a/trail ", "a/gone", "a/gone/x", "a/sub/f", "a/sub/g",
            // a folder that was left out as `dir.` would reach `dir`
            "a/dir./x",
            // `Keys/id` beside `keys/` lands in `keys` on Windows: still private
            "a/SUB/f", // and an alias stays an alias whatever its case
            "a/TRAIL.", "a/DIR./x",
        ]
        .iter()
        .map(PathBuf::from)
        .collect();
        let got = only_received(t.path(), list);
        assert_eq!(
            got,
            [
                Path::new("a/trail"),
                Path::new("a/sub/f"),
                Path::new("a/SUB/f")
            ]
        );
    }

    /// Something else under the name after the rename keeps its own rules.
    #[test]
    fn an_item_swapped_in_after_the_rename_keeps_its_rules() {
        let t = tempfile::tempdir().unwrap();
        let d = shared(t.path());
        for private in [true, false] {
            let st = local_stage(&d).unwrap();
            let src = st.path().join("a");
            fs::write(&src, "new").unwrap();
            let mine = st.path().join("mine");
            fs::write(&mine, "secret").unwrap();
            if private {
                crate::platform::make_private(&mine).unwrap();
            }
            let to = d.join(format!("a{private}"));
            let swap = || {
                fs::rename(&src, d.join(format!("away{private}")))?;
                fs::rename(&mine, &to)
            };
            let (r, w) = rename_and_share(&src, &to, &swap);
            assert!(r.is_ok() && w.is_some(), "{r:?} {w:?}");
            assert!(!everyone(&to));
        }
    }

    /// A whole download through `run`: what was private before the transfer
    /// but gone right after it is still not opened up.
    #[test]
    fn a_file_private_before_or_after_the_transfer_stays_private() {
        use crate::testutil::{FakeCmd, ok, session};
        use std::sync::atomic::AtomicUsize;
        for (lists, private) in [
            (["./a\0", ""], true),
            (["", "./a\0"], true),
            (["", ""], false),
        ] {
            let t = tempfile::tempdir().unwrap();
            let d = shared(t.path());
            let asked = std::sync::Arc::new(AtomicUsize::new(0));
            let n = std::sync::Arc::clone(&asked);
            let f = FakeCmd::new(move |a| {
                if a[0] == "pipe" {
                    let stage = Path::new(a.last().unwrap());
                    fs::write(stage.join("a"), "x").unwrap();
                    return ok("");
                }
                let c = crate::testutil::remote_cmd(a).unwrap_or_default();
                if c.contains("! -perm -005") {
                    return ok(lists[n.fetch_add(1, Ordering::SeqCst)]);
                }
                if c.starts_with("if [ -L '") {
                    return crate::testutil::code(IS_OTHER);
                }
                if c.contains("stat -c %d:%i -- .") {
                    return ok("5:6\n");
                }
                if c.contains("du -sk") {
                    return ok("0\x00");
                }
                if c.contains("ls -dn --") || c.contains("python3 -c '") {
                    return ok("0\n");
                }
                ok("")
            });
            let spec = TransferSpec {
                kind: JobKind::Copy,
                src: Side::Remote(session(f)),
                src_dir: "/srv".into(),
                names: vec!["a".into()],
                dst: Side::Local,
                dest_dir: d.clone(),
                trash: std::sync::Arc::new(crate::trash::FakeTrash::new()),
                rsync: Default::default(),
            };
            let r = run(&spec, &mut Quiet(AtomicBool::new(false)));
            assert_eq!(r.outcome, OpOutcome::Done, "{:?}", r.warnings);
            assert!(r.warnings.is_empty(), "{:?}", r.warnings);
            assert_eq!(asked.load(Ordering::SeqCst), 2);
            assert_eq!(!everyone(&d.join("a")), private, "{lists:?}");
        }
    }

    struct Quiet(AtomicBool);

    impl crate::fs_ops::OpControl for Quiet {
        fn on_progress(&mut self, _: u64, _: &Path) {}
        fn is_cancelled(&self) -> bool {
            false
        }
        fn on_conflict(&mut self, _: &Path) -> ConflictAction {
            ConflictAction::Cancel
        }
    }

    impl TransferCtl for Quiet {
        fn started(&mut self, _: Totals) {}
        fn cancel_flag(&self) -> &AtomicBool {
            &self.0
        }
    }

    #[test]
    fn transfer_messages_in_english() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            assert_eq!(unsafe_msg(), "Not sent: a folder other users can change");
            assert_eq!(left_behind("/t/x y"), "Temp folder left behind: /t/x y");
            let name = OsString::from("한글 'a'.txt");
            assert_eq!(
                changed_msg(&name),
                "한글 'a'.txt: source kept, it changed during the transfer or is the same file as the target"
            );
            let d = tempfile::tempdir().unwrap();
            let gone = d.path().join("none");
            assert_eq!(
                dest_dir_ok(&Side::Local, &gone).unwrap_err(),
                "Destination folder missing"
            );
        });
        // the default language is still Korean
        assert_eq!(left_behind("/t"), "임시 폴더가 남음: /t");
    }
}

#[cfg(test)]
mod alias_202_tests {
    use super::*;
    use crate::testutil::AliasDir;
    // ---- HDIR-202: a local side Win32 would read as other items ----

    #[test]
    fn alias202_the_scan_names_the_first_misread_item_below_a_folder() {
        let d = AliasDir::new();
        d.nested("sub");
        let got = first_alias_below(d.root(), std::ffi::OsStr::new("sub"), &|| false);
        if cfg!(windows) {
            let got = got.expect("found");
            let n = got.file_name().unwrap().to_string_lossy().into_owned();
            assert!(n.ends_with('.'), "{got:?}");
            assert!(got.starts_with(d.root().join("sub")));
        } else {
            assert_eq!(got, None, "ordinary names here");
        }
        assert_eq!(
            first_alias_below(d.root(), std::ffi::OsStr::new("sub"), &|| true),
            None,
            "stopped"
        );
        let plain = AliasDir::new();
        plain.dir("p");
        plain.file("p/ok.txt", "x");
        assert_eq!(
            first_alias_below(plain.root(), std::ffi::OsStr::new("p"), &|| false),
            None
        );
    }
}

/// What needs the Windows rule: a refusal that exists only there.
#[cfg(all(test, windows))]
mod alias_202_windows_tests {
    use super::*;
    use crate::fs_ops::{ConflictAction, OpControl, OpOutcome, Totals};
    use crate::testutil::{AliasDir, FakeCmd, ok, session};

    struct Quiet(AtomicBool);
    impl OpControl for Quiet {
        fn on_progress(&mut self, _: u64, _: &Path) {}
        fn is_cancelled(&self) -> bool {
            false
        }
        fn on_conflict(&mut self, _: &Path) -> ConflictAction {
            ConflictAction::Cancel
        }
    }
    impl TransferCtl for Quiet {
        fn started(&mut self, _: Totals) {}
        fn cancel_flag(&self) -> &AtomicBool {
            &self.0
        }
    }

    fn spec(up: bool, local_dir: PathBuf, names: &[&str], cmd: &Arc<FakeCmd>) -> TransferSpec {
        let (src, dst) = if up {
            (Side::Local, Side::Remote(session(Arc::clone(cmd))))
        } else {
            (Side::Remote(session(Arc::clone(cmd))), Side::Local)
        };
        TransferSpec {
            kind: JobKind::Copy,
            src,
            src_dir: if up { local_dir.clone() } else { "/srv".into() },
            names: names.iter().map(OsString::from).collect(),
            dst,
            dest_dir: if up { "/srv/in".into() } else { local_dir },
            trash: Arc::new(crate::trash::FakeTrash::new()),
            rsync: Default::default(),
        }
    }

    #[test]
    fn alias202_an_upload_with_a_misread_name_anywhere_sends_nothing() {
        let d = AliasDir::new();
        d.nested("sub");
        d.file("fine.txt", "ok");
        let cmd = FakeCmd::new(|_| ok(""));
        for names in [&["sub"][..], &["fine.txt", "sub"][..]] {
            let s = spec(true, d.root().to_path_buf(), names, &cmd);
            let r = run(&s, &mut Quiet(AtomicBool::new(false)));
            let OpOutcome::Failed(msg) = &r.outcome else {
                panic!("{r:?}");
            };
            assert!(msg.contains("foo.") || msg.contains("a.txt."), "{msg}");
            assert_eq!(r.copied, 0);
        }
        assert!(cmd.log.lock().unwrap().is_empty(), "nothing was sent");
        // the item itself
        let s = spec(true, d.root().to_path_buf(), &["a.txt."], &cmd);
        let r = run(&s, &mut Quiet(AtomicBool::new(false)));
        assert!(matches!(r.outcome, OpOutcome::Failed(_)), "{r:?}");
        assert!(cmd.log.lock().unwrap().is_empty());
    }

    #[test]
    fn alias202_a_download_into_a_misread_folder_is_refused() {
        let d = AliasDir::look_alikes();
        let cmd = FakeCmd::new(|_| ok(""));
        let s = spec(false, d.at("foo."), &["x"], &cmd);
        let r = run(&s, &mut Quiet(AtomicBool::new(false)));
        let OpOutcome::Failed(msg) = &r.outcome else {
            panic!("{r:?}");
        };
        assert!(msg.contains("foo."), "{msg}");
        assert!(cmd.log.lock().unwrap().is_empty());
        assert_eq!(d.read("foo/in_foo").as_deref(), Some("in_foo"));
        assert_eq!(d.read("foo./in_dot").as_deref(), Some("in_dot"));
    }

    #[test]
    fn alias202_a_moved_source_with_a_new_misread_name_is_kept() {
        let d = AliasDir::new();
        d.nested("sub");
        let cmd = FakeCmd::new(|_| ok(""));
        let fake = Arc::new(crate::trash::FakeTrash::new());
        let mut s = spec(true, d.root().to_path_buf(), &["sub"], &cmd);
        s.kind = JobKind::Move;
        s.trash = fake.clone();
        let err = delete_source(&s, &OsString::from("sub"), &Default::default()).unwrap_err();
        assert!(err.contains("foo.") || err.contains("a.txt."), "{err}");
        assert!(d.exists("sub/foo./x"), "the source stays");
        assert_eq!(fake.count(), 0, "the trash was not asked");
    }
}

#[cfg(test)]
mod rsync_name_tests {
    use super::fold_together;
    use std::ffi::OsString;

    #[test]
    fn names_that_one_disk_takes_for_the_same_are_found() {
        let of = |n: &[&str]| fold_together(&n.iter().map(OsString::from).collect::<Vec<_>>());
        assert!(of(&["A.txt", "a.txt"]));
        // Hangul and an accent, composed and decomposed
        assert!(of(&["\u{ac00}.txt", "\u{1100}\u{1161}.txt"]));
        assert!(of(&["\u{c9}", "e\u{301}"]));
        assert!(!of(&["a.txt", "b.txt", "\u{ac00}"]));
    }
}

#[cfg(all(test, unix))]
mod rsync_transfer_tests {
    use super::*;
    use crate::fs_ops::{ConflictAction, OpControl};
    use crate::remote::{RemoteOs, ScpMode, SshTarget};
    use crate::rsync::RsyncConfig;
    use crate::session::{Cmd, CmdOutput, RemoteSession};
    use crate::testutil::FakeCmd;
    use std::fs;
    use std::sync::atomic::AtomicBool;

    struct TestCtl {
        cancel: AtomicBool,
        progress_bytes: u64,
        progress_paths: Vec<PathBuf>,
        items_done: Vec<PathBuf>,
        lines: Vec<(Mark, PathBuf)>,
    }

    impl TestCtl {
        fn new() -> Self {
            Self {
                cancel: AtomicBool::new(false),
                progress_bytes: 0,
                progress_paths: Vec::new(),
                items_done: Vec::new(),
                lines: Vec::new(),
            }
        }
    }

    impl OpControl for TestCtl {
        fn on_progress(&mut self, bytes: u64, path: &Path) {
            self.progress_bytes += bytes;
            self.progress_paths.push(path.to_path_buf());
        }
        fn on_item_done(&mut self, src: &Path) {
            self.items_done.push(src.to_path_buf());
        }
        fn on_line(&mut self, mark: Mark, path: &Path) {
            self.lines.push((mark, path.to_path_buf()));
        }
        fn on_conflict(&mut self, _: &Path) -> ConflictAction {
            ConflictAction::Skip
        }
        fn is_cancelled(&self) -> bool {
            self.cancel.load(std::sync::atomic::Ordering::Relaxed)
        }
    }

    impl TransferCtl for TestCtl {
        fn started(&mut self, _: Totals) {}
        fn cancel_flag(&self) -> &AtomicBool {
            &self.cancel
        }
    }

    fn fake_session(cmd: Arc<FakeCmd>) -> Arc<RemoteSession> {
        Arc::new(RemoteSession::new(
            "stage".into(),
            SshTarget {
                host: "stage".into(),
                port: Some(2222),
                control_path: PathBuf::from("/tmp/hdir cm/sock"),
            },
            RemoteOs::Linux,
            ScpMode::Sftp,
            cmd as Arc<dyn Cmd>,
        ))
    }

    /// The check [`run`] makes first, then the transfer.
    fn try_rsync_with_bin(
        spec: &TransferSpec,
        route: &Route<'_>,
        ctl: &mut dyn TransferCtl,
        bin: &std::ffi::OsStr,
        check_on_path: bool,
    ) -> Option<OpReport> {
        let checked = Checked::new(spec).unwrap();
        super::try_rsync_with_bin(spec, route, &checked, ctl, bin, check_on_path)
    }

    fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let p = dir.join(name);
        crate::testutil::write_script(&p, body);
        p
    }

    #[test]
    fn fake_rsync_passes_protect_args_tracks_items_and_excludes() {
        let tmp = tempfile::tempdir().unwrap();
        let dst = tmp.path().join("dst");
        fs::create_dir(&dst).unwrap();
        let argv_log = tmp.path().join("argv.txt");
        let fake_rsync = write_script(
            tmp.path(),
            "fake-rsync",
            &format!(
                "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then\n  echo 'rsync  version 3.2.7  protocol version 31'\n  exit 0\nfi\nfor a in \"$@\"; do printf '%s\\n' \"$a\" >> {}; done\nprintf 'sending incremental file list\\n'\nprintf 'keep.txt\\n'\nprintf '  100 100%%  1.00MB/s  0:00:00\\n'\nprintf 'sent 100 bytes  received 20 bytes  240.00 bytes/sec\\n'\nexit 0\n",
                argv_log.display()
            ),
        );
        let cmd = FakeCmd::new(|argv| {
            let joined = argv.join(" ");
            if joined.contains("rsync --version") {
                CmdOutput {
                    code: Some(0),
                    stdout: b"rsync  version 3.2.7  protocol version 31\n".to_vec(),
                    stderr: Vec::new(),
                }
            } else {
                CmdOutput {
                    code: Some(0),
                    stdout: b"1:2\n".to_vec(),
                    stderr: Vec::new(),
                }
            }
        });
        let sess = fake_session(cmd);
        let spec = TransferSpec {
            kind: JobKind::Copy,
            src: Side::Remote(Arc::clone(&sess)),
            src_dir: PathBuf::from("/srv/proj"),
            names: vec![OsString::from("keep.txt"), OsString::from("drop.log")],
            dst: Side::Local,
            dest_dir: dst.clone(),
            trash: Arc::new(crate::trash::FakeTrash::new()),
            rsync: RsyncConfig {
                enabled: true,
                compress: true,
                partial: true,
                respect_gitignore: false,
                exclude: vec!["*.log".into()],
            },
        };
        let mut ctl = TestCtl::new();
        let r = route(&spec).unwrap();
        let rep = try_rsync_with_bin(&spec, &r, &mut ctl, fake_rsync.as_os_str(), false)
            .expect("rsync should run");
        assert_eq!(rep.outcome, OpOutcome::Done);
        // Only keep.txt was emitted by rsync; drop.log was excluded.
        assert_eq!(rep.copied, 1);
        assert_eq!(rep.done_sources, vec![PathBuf::from("/srv/proj/keep.txt")]);
        assert_eq!(ctl.progress_bytes, 100);
        assert_eq!(
            ctl.lines,
            vec![(Mark::Done, PathBuf::from("/srv/proj/keep.txt"))],
            "lines: rsync names what arrived"
        );
        assert_eq!(
            ctl.progress_paths,
            vec![PathBuf::from("/srv/proj/keep.txt")]
        );

        let logged = fs::read_to_string(&argv_log).unwrap();
        let args: Vec<&str> = logged.lines().collect();
        assert!(args.contains(&"-rlptvz"), "{args:?}");
        assert!(args.contains(&"-s"), "{args:?}");
        assert!(args.contains(&"--partial"), "{args:?}");
        assert!(args.contains(&"--exclude=*.log"), "{args:?}");
        assert!(args.contains(&"stage:/srv/proj/keep.txt"), "{args:?}");
    }

    #[test]
    fn an_upload_by_rsync_leaves_companions_out() {
        use crate::apple_double::{exfat_look, with_look, write_companion};
        use crate::testutil::{code, ok};
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        fs::create_dir_all(src.join("d/[b] {x}")).unwrap();
        for f in ["d/f", "d/[b] {x}/g", "d/lone"] {
            fs::write(src.join(f), "x").unwrap();
        }
        for c in ["d/._f", "d/._[b] {x}", "d/[b] {x}/._g", "d/._gone"] {
            write_companion(src.join(c));
        }
        fs::write(src.join("d/._lone"), "my own text").unwrap();
        let seen = tmp.path().join("seen");
        // keeps the list of what to leave out, and says where it stands
        let bin = write_script(
            tmp.path(),
            "fake-rsync",
            &format!(
                "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then\n  echo 'rsync  version 3.2.7  protocol version 31'\n  exit 0\nfi\nfor a in \"$@\"; do\n  case $a in\n    --exclude-from=*) cat \"${{a#*=}}\" > '{0}'; echo first >> '{0}.order';;\n    --exclude=*|--filter=*) echo then >> '{0}.order';;\n    --from0|-0) echo from0 >> '{0}.order';;\n  esac\ndone\nprintf 'd/f\\n'\nexit 0\n",
                seen.display()
            ),
        );
        let cmd = FakeCmd::new(|argv| match argv.join(" ") {
            j if j.contains("rsync --version") => ok("rsync  version 3.2.7  protocol version 31\n"),
            j if j.contains("if [ -L '") => code(NOT_THERE),
            _ => ok("1:2\n"),
        });
        let mut spec = TransferSpec {
            kind: JobKind::Copy,
            src: Side::Local,
            src_dir: src.clone(),
            names: vec![OsString::from("d")],
            dst: Side::Remote(fake_session(cmd)),
            dest_dir: PathBuf::from("/srv"),
            trash: Arc::new(crate::trash::FakeTrash::new()),
            rsync: RsyncConfig {
                enabled: true,
                respect_gitignore: true,
                exclude: vec!["*.log".into()],
                ..RsyncConfig::default()
            },
        };
        let go = |spec: &TransferSpec| {
            let mut ctl = TestCtl::new();
            let r = route(spec).unwrap();
            let rep = try_rsync_with_bin(spec, &r, &mut ctl, bin.as_os_str(), false);
            assert_eq!(rep.expect("rsync should run").outcome, OpOutcome::Done);
        };
        with_look(exfat_look, || go(&spec));
        let text = fs::read_to_string(&seen).unwrap();
        let mut left_out: Vec<&str> = text.lines().collect();
        left_out.sort();
        assert_eq!(
            left_out,
            ["/d/._\\[b\\] {x}", "/d/._f", "/d/\\[b\\] {x}/._g"]
        );
        let order = fs::read_to_string(tmp.path().join("seen.order")).unwrap();
        assert_eq!(
            order, "first\nthen\nthen\n",
            "a NUL would hold for .gitignore too"
        );

        // nothing to leave out: no list
        fs::remove_file(&seen).unwrap();
        spec.rsync = RsyncConfig {
            enabled: true,
            ..RsyncConfig::default()
        };
        go(&spec);
        assert!(!seen.exists());
    }

    /// Records lines and progress in the order they came.
    #[derive(Default)]
    struct Log(Vec<String>, AtomicBool);

    impl OpControl for Log {
        fn on_progress(&mut self, _: u64, path: &Path) {
            self.0.push(format!("bytes {}", path.display()));
        }
        fn on_line(&mut self, mark: Mark, path: &Path) {
            self.0.push(format!("{mark:?} {}", path.display()));
        }
        fn on_conflict(&mut self, _: &Path) -> ConflictAction {
            ConflictAction::Skip
        }
        fn is_cancelled(&self) -> bool {
            false
        }
    }

    impl TransferCtl for Log {
        fn started(&mut self, _: Totals) {}
        fn cancel_flag(&self) -> &AtomicBool {
            &self.1
        }
    }

    /// How the fake server answers when asked what is there.
    #[derive(Clone, Copy, PartialEq)]
    enum Server {
        Lists,
        Silent,
    }

    /// The lines and progress of a download of `names` through an rsync that
    /// names and sends the files `sent`, leaves `whole` as whole copies and
    /// exits `code`.
    fn rsync_log(
        names: &[&str],
        sent: &[&str],
        whole: &[&str],
        code: i32,
        server: Server,
    ) -> Vec<String> {
        let tmp = tempfile::tempdir().unwrap();
        let dst = tmp.path().join("dst");
        fs::create_dir(&dst).unwrap();
        let mut script = String::from(
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then\n  echo 'rsync  version 3.2.7  protocol version 31'\n  exit 0\nfi\nfor d; do :; done\nprintf 'sending incremental file list\\n'\n",
        );
        for name in sent {
            script.push_str(&format!(
                "printf '{name}\\n'\nprintf '  100 100%%  1.00MB/s  0:00:00\\n'\n"
            ));
        }
        for name in whole {
            script.push_str(&format!(
                "head -c 100 /dev/zero > \"$d/{name}\"\nTZ=UTC0 touch -t 197001010016.40 \"$d/{name}\"\n"
            ));
        }
        script.push_str(&format!("exit {code}\n"));
        let bin = write_script(tmp.path(), "fake-rsync", &script);
        let rows: Vec<(String, u64, u64)> =
            sent.iter().map(|n| (n.to_string(), 100, 1000)).collect();
        let cmd = FakeCmd::new(move |argv| {
            if !argv.join(" ").contains("find .") {
                return said(0, VERSION);
            }
            if server == Server::Silent {
                return said(255, "");
            }
            let rows: Vec<(&str, u64, u64)> =
                rows.iter().map(|(n, s, t)| (n.as_str(), *s, *t)).collect();
            listing(&rows)
        });
        let spec = TransferSpec {
            kind: JobKind::Copy,
            src: Side::Remote(fake_session(cmd)),
            src_dir: PathBuf::from("/srv/proj"),
            names: names.iter().map(OsString::from).collect(),
            dst: Side::Local,
            dest_dir: dst,
            trash: Arc::new(crate::trash::FakeTrash::new()),
            rsync: RsyncConfig {
                enabled: true,
                compress: true,
                partial: true,
                respect_gitignore: false,
                exclude: Vec::new(),
            },
        };
        let mut log = Log::default();
        let r = route(&spec).unwrap();
        try_rsync_with_bin(&spec, &r, &mut log, bin.as_os_str(), false)
            .unwrap_or_else(|| panic!("{code}: {:?}", log.0));
        log.0
    }

    /// The marks `name` got, in order.
    fn marks_of(log: &[String], name: &str) -> Vec<String> {
        let end = format!(" /srv/proj/{name}");
        log.iter()
            .filter_map(|l| l.strip_suffix(&end))
            .filter(|w| *w != "bytes")
            .map(str::to_string)
            .collect()
    }

    const AB: [&str; 2] = ["a.txt", "b.txt"];

    #[test]
    fn rsync_gives_a_line_as_each_item_completes() {
        assert_eq!(
            rsync_log(&AB, &AB, &AB, 0, Server::Lists),
            [
                "bytes /srv/proj/a.txt",
                "Done /srv/proj/a.txt",
                "bytes /srv/proj/b.txt",
                "Done /srv/proj/b.txt",
            ]
        );
    }

    #[test]
    fn rsync_that_did_not_end_well_gives_a_failed_line_for_each_unfinished_source() {
        // 23: part of it; 12: the run failed. a.txt was told as copied and is
        // there whole: it is not failed afterwards
        for code in [23, 12] {
            let log = rsync_log(&AB, &AB, &["a.txt"], code, Server::Lists);
            assert_eq!(marks_of(&log, "a.txt"), ["Done"], "{code}: {log:?}");
            assert_eq!(marks_of(&log, "b.txt"), ["Failed"], "{code}: {log:?}");
        }
    }

    #[test]
    fn an_item_told_as_copied_that_did_not_arrive_is_failed_afterwards() {
        // the line is out and stays; the failure is what is true now
        for code in [23, 12] {
            let log = rsync_log(&AB, &AB, &[], code, Server::Lists);
            assert_eq!(
                marks_of(&log, "a.txt"),
                ["Done", "Failed"],
                "{code}: {log:?}"
            );
            assert_eq!(marks_of(&log, "b.txt"), ["Failed"], "{code}: {log:?}");
        }
    }

    #[test]
    fn a_server_that_does_not_say_what_is_there_fails_nothing_told_as_copied() {
        for code in [23, 12] {
            let log = rsync_log(&AB, &AB, &AB, code, Server::Silent);
            assert_eq!(marks_of(&log, "a.txt"), ["Done"], "{code}: {log:?}");
            assert_eq!(marks_of(&log, "b.txt"), ["Failed"], "{code}: {log:?}");
        }
    }

    #[test]
    fn a_folder_is_not_told_before_the_end_as_it_cannot_be_looked_up() {
        let names = ["dir", "b.txt"];
        for code in [23, 12] {
            let log = rsync_log(&names, &["dir/f.txt", "b.txt"], &[], code, Server::Lists);
            let of_dir: Vec<&String> = log
                .iter()
                .filter(|l| l.ends_with(" /srv/proj/dir"))
                .collect();
            assert_eq!(of_dir, ["Failed /srv/proj/dir"], "{code}: {log:?}");
        }
        // all well: its line comes, once
        let log = rsync_log(&names, &["dir/f.txt", "b.txt"], &[], 0, Server::Lists);
        assert_eq!(marks_of(&log, "dir"), ["Done"], "{log:?}");
    }

    #[test]
    fn try_rsync_falls_back_when_missing_or_dest_conflict_exists() {
        let tmp = tempfile::tempdir().unwrap();
        let dst = tmp.path().join("dst");
        fs::create_dir(&dst).unwrap();
        let marker = tmp.path().join("should_not_run");
        let fake_rsync = write_script(
            tmp.path(),
            "fake-rsync",
            &format!(
                "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then\n  echo 'rsync  version 3.2.7  protocol version 31'\n  exit 0\nfi\ntouch {}\nexit 0\n",
                marker.display()
            ),
        );
        let cmd = FakeCmd::new(|_| CmdOutput {
            code: Some(0),
            stdout: b"rsync  version 3.2.7  protocol version 31\n".to_vec(),
            stderr: Vec::new(),
        });
        let sess = fake_session(cmd);

        // 1. Missing local rsync -> None (fallback)
        let spec_missing = TransferSpec {
            kind: JobKind::Copy,
            src: Side::Remote(Arc::clone(&sess)),
            src_dir: PathBuf::from("/srv"),
            names: vec![OsString::from("fresh.txt")],
            dst: Side::Local,
            dest_dir: dst.clone(),
            trash: Arc::new(crate::trash::FakeTrash::new()),
            rsync: RsyncConfig {
                enabled: true,
                ..RsyncConfig::default()
            },
        };
        let mut ctl = TestCtl::new();
        let r = route(&spec_missing).unwrap();
        assert!(
            try_rsync_with_bin(
                &spec_missing,
                &r,
                &mut ctl,
                std::ffi::OsStr::new("/nonexistent/hdir-no-rsync"),
                false
            )
            .is_none()
        );

        // 2. Existing destination file -> None (fallback to built-in conflict flow)
        fs::write(dst.join("existing.txt"), "newer local content").unwrap();
        let spec_conflict = TransferSpec {
            kind: JobKind::Copy,
            src: Side::Remote(Arc::clone(&sess)),
            src_dir: PathBuf::from("/srv"),
            names: vec![OsString::from("existing.txt")],
            dst: Side::Local,
            dest_dir: dst.clone(),
            trash: Arc::new(crate::trash::FakeTrash::new()),
            rsync: RsyncConfig {
                enabled: true,
                ..RsyncConfig::default()
            },
        };
        let r2 = route(&spec_conflict).unwrap();
        assert!(
            try_rsync_with_bin(&spec_conflict, &r2, &mut ctl, fake_rsync.as_os_str(), false)
                .is_none()
        );
        assert!(!marker.exists(), "rsync must not run when dest exists");

        // 3. Existing directory, dangling symlink, and case-folding batch also fall back
        fs::create_dir(dst.join("existing_dir")).unwrap();
        std::os::unix::fs::symlink("/no/such/target", dst.join("dangling")).unwrap();
        for names in [
            vec![OsString::from("existing_dir")],
            vec![OsString::from("dangling")],
            vec![OsString::from("Foo.txt"), OsString::from("foo.txt")],
        ] {
            let s = TransferSpec {
                kind: JobKind::Copy,
                src: Side::Remote(Arc::clone(&sess)),
                src_dir: PathBuf::from("/srv"),
                names,
                dst: Side::Local,
                dest_dir: dst.clone(),
                trash: Arc::new(crate::trash::FakeTrash::new()),
                rsync: RsyncConfig {
                    enabled: true,
                    ..RsyncConfig::default()
                },
            };
            let rt = route(&s).unwrap();
            assert!(try_rsync_with_bin(&s, &rt, &mut ctl, fake_rsync.as_os_str(), false).is_none());
        }
        assert!(!marker.exists(), "rsync must not run on any fallback case");

        // 4. Missing destination directory fails up front in run() even with rsync enabled
        let spec_missing_dst = TransferSpec {
            kind: JobKind::Copy,
            src: Side::Remote(Arc::clone(&sess)),
            src_dir: PathBuf::from("/srv"),
            names: vec![OsString::from("a.txt")],
            dst: Side::Local,
            dest_dir: tmp.path().join("no_such_dest"),
            trash: Arc::new(crate::trash::FakeTrash::new()),
            rsync: RsyncConfig {
                enabled: true,
                ..RsyncConfig::default()
            },
        };
        let rep_missing = run(&spec_missing_dst, &mut ctl);
        assert!(matches!(rep_missing.outcome, OpOutcome::Failed(_)));
    }

    #[test]
    fn try_rsync_handles_exit_24_warning_and_exit_23_partial() {
        let tmp = tempfile::tempdir().unwrap();
        let dst = tmp.path().join("dst");
        fs::create_dir(&dst).unwrap();
        let cmd = FakeCmd::new(|argv| match argv.join(" ").contains("find .") {
            true => listing(&[("a.txt", 0, 1000), ("b.txt", 5, 1000)]),
            false => said(0, VERSION),
        });
        let sess = fake_session(cmd);
        let mk_spec = || TransferSpec {
            kind: JobKind::Copy,
            src: Side::Remote(Arc::clone(&sess)),
            src_dir: PathBuf::from("/srv"),
            names: vec![OsString::from("a.txt"), OsString::from("b.txt")],
            dst: Side::Local,
            dest_dir: dst.clone(),
            trash: Arc::new(crate::trash::FakeTrash::new()),
            rsync: RsyncConfig {
                enabled: true,
                ..RsyncConfig::default()
            },
        };

        // Exit 24: vanished source -> Done + warning
        let rs24 = write_script(
            tmp.path(),
            "rsync24",
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'rsync  version 3.2.7'; exit 0; fi\nprintf 'a.txt\\n'\necho 'file has vanished: b.txt' >&2\nexit 24\n",
        );
        let spec24 = mk_spec();
        let r24 = route(&spec24).unwrap();
        let mut ctl = TestCtl::new();
        let rep24 = try_rsync_with_bin(&spec24, &r24, &mut ctl, rs24.as_os_str(), false).unwrap();
        assert_eq!(rep24.outcome, OpOutcome::Done);
        assert_eq!(rep24.copied, 1);
        assert_eq!(rep24.partial, 0);
        assert_eq!(rep24.warnings.len(), 1);

        // Exit 23: partial -> Done + landed copied + partial count + warning
        let rs23 = write_script(
            tmp.path(),
            "rsync23",
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'rsync  version 3.2.7'; exit 0; fi\nfor d; do :; done; TZ=UTC0 touch -t 197001010016.40 \"$d/a.txt\"\nprintf 'a.txt\\n'\necho 'permission denied: b.txt' >&2\nexit 23\n",
        );
        let spec23 = mk_spec();
        let r23 = route(&spec23).unwrap();
        let mut ctl2 = TestCtl::new();
        let rep23 = try_rsync_with_bin(&spec23, &r23, &mut ctl2, rs23.as_os_str(), false).unwrap();
        assert_eq!(rep23.outcome, OpOutcome::Done);
        assert_eq!(rep23.copied, 1);
        assert_eq!(rep23.partial, 1);
        assert_eq!(rep23.warnings.len(), 1);
    }

    const VERSION: &str = "rsync  version 3.2.7  protocol version 31";

    /// A download of `names` from `/srv` into `dst` through a script standing
    /// in for rsync; `remote` answers the server's other commands.
    fn download(
        tmp: &Path,
        dst: &Path,
        names: &[&str],
        script: &str,
        remote: impl Fn(&str) -> CmdOutput + Send + Sync + 'static,
    ) -> Option<OpReport> {
        let config = RsyncConfig {
            enabled: true,
            ..RsyncConfig::default()
        };
        download_with(tmp, dst, names, script, config, &mut TestCtl::new(), remote)
    }

    fn download_with(
        tmp: &Path,
        dst: &Path,
        names: &[&str],
        script: &str,
        rsync: RsyncConfig,
        ctl: &mut dyn TransferCtl,
        remote: impl Fn(&str) -> CmdOutput + Send + Sync + 'static,
    ) -> Option<OpReport> {
        let bin = write_script(
            tmp,
            "rsync-stand-in",
            &format!(
                "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo '{VERSION}'; exit 0; fi\n\
                 for d; do :; done\ntouch {}\n{script}\n",
                tmp.join("ran").display()
            ),
        );
        let cmd = FakeCmd::new(move |argv| {
            let line = argv.join(" ");
            if line.contains("rsync --version") {
                return said(0, VERSION);
            }
            remote(&line)
        });
        let sess = fake_session(cmd);
        let spec = TransferSpec {
            kind: JobKind::Copy,
            src: Side::Remote(sess),
            src_dir: PathBuf::from("/srv"),
            names: names.iter().map(OsString::from).collect(),
            dst: Side::Local,
            dest_dir: dst.to_path_buf(),
            trash: Arc::new(crate::trash::FakeTrash::new()),
            rsync,
        };
        let r = route(&spec).unwrap();
        try_rsync_with_bin(&spec, &r, ctl, bin.as_os_str(), false)
    }

    #[test]
    fn a_connection_lost_before_anything_was_copied_leaves_it_to_the_built_in_transfer() {
        let tmp = tempfile::tempdir().unwrap();
        let dst = tmp.path().join("dst");
        fs::create_dir(&dst).unwrap();
        let run = |script: &str| {
            let _ = fs::remove_file(tmp.path().join("ran"));
            let rep = download(tmp.path(), &dst, &["a.txt", "b.txt"], script, |_| {
                said(0, "1:2")
            });
            assert!(tmp.path().join("ran").exists(), "rsync was started");
            rep
        };
        assert!(run("echo 'mux: gone' >&2; exit 255").is_none());
        // something was named: starting again could ask about half a copy
        assert!(run("echo a.txt; exit 255").is_some());
        // also under a name that is not readable in the output
        let progress = "      32,768  50%    1.00MB/s    0:00:01";
        let rep = run(&format!(
            "printf 'caf\\351\\n'; echo '{progress}'; exit 255"
        ));
        let OpOutcome::Failed(why) = rep.expect("half a copy may be there").outcome else {
            panic!("a failure");
        };
        assert!(why.contains("부분 파일"), "{why}");
        // nor does it take a line of progress
        assert!(run("printf 'caf\\351\\n'; exit 255").is_some());
        assert!(run("echo 'receiving incremental file list'; exit 255").is_some());
        // something is there although nothing was said
        assert!(run("touch \"$d/a.txt\"; exit 255").is_some());
        fs::remove_file(dst.join("a.txt")).unwrap();
        // another end is not about the connection
        assert!(run("exit 1").is_some());
    }

    #[test]
    fn a_lost_connection_is_told_when_the_built_in_transfer_would_not_do_the_same() {
        let tmp = tempfile::tempdir().unwrap();
        let (ran, dst) = (tmp.path().join("ran"), tmp.path().join("dst"));
        fs::create_dir(&dst).unwrap();
        let script = "echo 'mux: gone' >&2; exit 255";
        // the server is still gone: its own message says more
        let gone = ran.clone();
        let rep = download(tmp.path(), &dst, &["a.txt"], script, move |_| {
            match gone.exists() {
                true => said(255, ""),
                false => said(0, "1:2"),
            }
        });
        let why = format!("{:?}", rep.expect("a report").outcome);
        assert!(why.contains("mux: gone"), "{why}");
        // what was to be left out would be copied
        for (exclude, respect_gitignore) in [(vec!["*.o".to_string()], false), (vec![], true)] {
            let config = RsyncConfig {
                enabled: true,
                exclude,
                respect_gitignore,
                ..RsyncConfig::default()
            };
            let ctl = &mut TestCtl::new();
            let rep = download_with(tmp.path(), &dst, &["a.txt"], script, config, ctl, |_| {
                said(0, "1:2")
            });
            assert!(rep.is_some());
        }
        // Esc while the connection was failing
        let mut ctl = CancelOn {
            on: ran.clone(),
            flag: AtomicBool::new(false),
        };
        fs::remove_file(&ran).unwrap();
        let config = RsyncConfig {
            enabled: true,
            ..RsyncConfig::default()
        };
        let rep = download_with(
            tmp.path(),
            &dst,
            &["a.txt"],
            script,
            config,
            &mut ctl,
            |_| said(0, "1:2"),
        );
        assert_eq!(rep.expect("a report").outcome, OpOutcome::Cancelled);
    }

    #[test]
    fn a_run_that_broke_off_says_that_a_cut_off_file_may_be_left() {
        let tmp = tempfile::tempdir().unwrap();
        let dst = tmp.path().join("dst");
        fs::create_dir(&dst).unwrap();
        let failed = |script: &str| {
            let names = ["a.txt", "b.txt"];
            let rep = download(tmp.path(), &dst, &names, script, |_| said(0, "1:2")).unwrap();
            assert!(rep.done_sources.is_empty());
            match rep.outcome {
                OpOutcome::Failed(why) => why,
                o => panic!("{o:?}"),
            }
        };
        let note = "대상에 일부 부분 파일이 남을 수 있음";
        for code in [11, 12, 20, 30, 255] {
            let why = failed(&format!("echo a.txt; echo 'broken pipe' >&2; exit {code}"));
            assert!(why.contains("broken pipe") && why.contains(note), "{why}");
        }
        // nothing was begun: nothing is left
        assert!(!failed("echo 'bad option' >&2; exit 1").contains(note));
        // without --partial rsync removes what was cut off
        let config = RsyncConfig {
            enabled: true,
            partial: false,
            ..RsyncConfig::default()
        };
        let ctl = &mut TestCtl::new();
        let script = "echo a.txt; exit 12";
        let rep = download_with(tmp.path(), &dst, &["a.txt"], script, config, ctl, |_| {
            said(0, "1:2")
        });
        let why = format!("{:?}", rep.unwrap().outcome);
        assert!(!why.contains(note), "{why}");
    }

    /// What the server's listing says of `files`: name, size, time.
    fn listing(files: &[(&str, u64, u64)]) -> CmdOutput {
        let row = |(n, size, time): &(&str, u64, u64)| match n.strip_suffix('/') {
            Some(n) => format!("d\t{size}\t{time}.25\t755\td\t{n}\0"),
            None => format!("f\t{size}\t{time}.25\t644\tf\t{n}\0"),
        };
        said(0, &files.iter().map(row).collect::<String>())
    }

    /// `name` in `dir` with `size` bytes and the time `secs`.
    fn put(dir: &Path, name: &str, size: usize, secs: u64) {
        let f = fs::File::create(dir.join(name)).unwrap();
        f.set_len(size as u64).unwrap();
        f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs))
            .unwrap();
    }

    fn said(code: i32, out: &str) -> CmdOutput {
        CmdOutput {
            code: Some(code),
            stdout: out.as_bytes().to_vec(),
            stderr: Vec::new(),
        }
    }

    #[test]
    fn after_an_incomplete_download_only_whole_files_are_reported_as_copied() {
        let tmp = tempfile::tempdir().unwrap();
        let dst = tmp.path().join("dst");
        fs::create_dir(&dst).unwrap();
        // what rsync leaves: `short` and `filled` failed their check
        let from = tmp.path().join("from");
        fs::create_dir(&from).unwrap();
        put(&from, "whole", 9, 1000);
        put(&from, "short", 4, 1000);
        put(&from, "filled", 9, 777_000);
        put(&from, "last", 9, 1000);
        fs::create_dir(from.join("dir")).unwrap();
        let names = ["whole", "short", "filled", "dir", "last"];
        let script = format!(
            "cp -Rp {}/* \"$d\"; for n in whole short filled dir/ dir/x last; do echo $n; done; exit 23",
            from.display()
        );
        let on_server = [
            ("whole", 9, 1000),
            ("short", 9, 1000),
            ("filled", 9, 1000),
            ("dir/", 0, 1000),
            ("last", 9, 1000),
        ];
        let lists = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let asked = Arc::clone(&lists);
        let rep = download(tmp.path(), &dst, &names, &script, move |line| {
            if line.contains("find .") {
                asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                return listing(&on_server);
            }
            said(0, "1:2")
        })
        .unwrap();
        assert_eq!(
            rep.done_sources,
            ["/srv/whole", "/srv/last"].map(PathBuf::from)
        );
        assert_eq!((rep.copied, rep.partial), (2, 3));
        assert_eq!(lists.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn nothing_counts_after_an_incomplete_run_when_the_server_does_not_answer() {
        let tmp = tempfile::tempdir().unwrap();
        let dst = tmp.path().join("dst");
        fs::create_dir(&dst).unwrap();
        let rep = download(
            tmp.path(),
            &dst,
            &["a.txt", "dir"],
            "touch \"$d/a.txt\"; mkdir \"$d/dir\"; echo a.txt; echo dir/; echo dir/x; exit 23",
            |line| match line.contains("find .") {
                true => said(255, ""),
                false => said(0, "1:2"),
            },
        )
        .unwrap();
        assert!(rep.done_sources.is_empty());
        assert_eq!((rep.copied, rep.partial), (0, 2));
    }

    #[test]
    fn what_rsync_named_and_did_not_finish_is_told_as_partly() {
        let tmp = tempfile::tempdir().unwrap();
        let dst = tmp.path().join("dst");
        fs::create_dir(&dst).unwrap();
        let rep = download(
            tmp.path(),
            &dst,
            &["a.txt", "dir", "never"],
            "touch \"$d/a.txt\"; mkdir \"$d/dir\"; echo a.txt; echo dir/; echo dir/x; exit 23",
            |line| match line.contains("find .") {
                true => said(255, ""),
                false => said(0, "1:2"),
            },
        )
        .unwrap();
        assert_eq!(
            rep.tops.partly,
            [PathBuf::from("/srv/a.txt"), PathBuf::from("/srv/dir")]
        );
    }

    #[test]
    fn a_name_with_a_leading_space_counts_and_a_stray_line_does_not() {
        let tmp = tempfile::tempdir().unwrap();
        let dst = tmp.path().join("dst");
        fs::create_dir(&dst).unwrap();
        let rep = download(
            tmp.path(),
            &dst,
            &[" a.txt"],
            "echo 'Welcome to the server'; echo ' a.txt'; exit 0",
            |_| said(0, "1:2"),
        )
        .unwrap();
        assert_eq!(rep.done_sources, [PathBuf::from("/srv/ a.txt")]);
    }

    #[test]
    fn rsync_does_not_run_once_a_checked_folder_has_been_replaced() {
        // the source folder is another one when looked at again
        let tmp = tempfile::tempdir().unwrap();
        let dst = tmp.path().join("dst");
        fs::create_dir(&dst).unwrap();
        let asked = std::sync::atomic::AtomicUsize::new(0);
        let rep = download(tmp.path(), &dst, &["a.txt"], "exit 0", move |_| {
            let n = asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            said(0, &format!("1:{n}"))
        });
        assert!(rep.is_none(), "the built-in transfer says what is wrong");
        assert!(!tmp.path().join("ran").exists());

        // the destination is a link that points elsewhere by then
        let (one, two) = (tmp.path().join("one"), tmp.path().join("two"));
        fs::create_dir(&one).unwrap();
        fs::create_dir(&two).unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&one, &link).unwrap();
        let at = link.clone();
        let asked = std::sync::atomic::AtomicUsize::new(0);
        let rep = download(tmp.path(), &link, &["a.txt"], "exit 0", move |_| {
            // (the first question comes from the check before the transfer)
            if asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1 {
                fs::remove_file(&at).unwrap();
                std::os::unix::fs::symlink(&two, &at).unwrap();
            }
            said(0, "1:2")
        });
        assert!(rep.is_none());
        assert!(!tmp.path().join("ran").exists());
    }

    #[test]
    fn a_local_destination_is_handed_to_rsync_by_its_checked_path() {
        let tmp = tempfile::tempdir().unwrap();
        let dst = tmp.path().join("dst");
        fs::create_dir(&dst).unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&dst, &link).unwrap();
        let told = tmp.path().join("told");
        let script = format!("printf '%s' \"$d\" > {}; echo a.txt", told.display());
        download(tmp.path(), &link, &["a.txt"], &script, |_| said(0, "1:2")).unwrap();
        let want = format!("{}/", fs::canonicalize(&dst).unwrap().display());
        assert_eq!(fs::read_to_string(&told).unwrap(), want);
    }

    #[test]
    fn output_lines_are_taken_for_the_items_they_are_about() {
        let names = ["a.txt", "dir", "link", "x -> y.txt", "big"].map(OsString::from);
        let mut seen = Seen::new(&names);
        assert!(!seen.line("Welcome to the server"));
        assert!(seen.line("a.txt") && seen.line("dir/sub.txt"));
        assert!(!seen.line("dir/") && !seen.line("link -> ../target"));
        assert!(seen.line("x -> y.txt"), "a file, not a link");
        assert_eq!(seen.completed(false).len(), 4);
        // `big` is being copied when a folder is named and a stray line comes
        assert!(seen.line("big"));
        assert!(!seen.line("dir/more/") && !seen.line("bye"));
        let mut done: Vec<_> = seen.completed(true).into_iter().collect();
        done.sort();
        assert_eq!(done, ["a.txt", "link", "x -> y.txt"].map(OsString::from));
    }

    #[test]
    fn an_upload_the_server_did_not_take_is_not_reported_as_copied() {
        let tmp = tempfile::tempdir().unwrap();
        for n in ["a.txt", "b.txt", "c.txt"] {
            put(tmp.path(), n, 9, 1000);
        }
        // rsync names all three; one arrives, one is broken, one refused
        let bin = write_script(
            tmp.path(),
            "rsync-stand-in",
            &format!(
                "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo '{VERSION}'; exit 0; fi\n\
                 touch {}\necho a.txt; echo b.txt; echo c.txt; exit 23\n",
                tmp.path().join("ran").display()
            ),
        );
        let cmd = FakeCmd::new(move |argv| {
            let line = argv.join(" ");
            if line.contains("rsync --version") {
                return said(0, VERSION);
            }
            if line.contains("find .") {
                return listing(&[("a.txt", 9, 1000), ("b.txt", 9, 777_000)]);
            }
            let item = ["a.txt", "b.txt", "c.txt"].iter().any(|n| line.contains(n));
            said(if item { NOT_THERE } else { 0 }, "1:2")
        });
        let spec = TransferSpec {
            kind: JobKind::Copy,
            src: Side::Local,
            src_dir: tmp.path().to_path_buf(),
            names: ["a.txt", "b.txt", "c.txt"].map(OsString::from).to_vec(),
            dst: Side::Remote(fake_session(cmd)),
            dest_dir: PathBuf::from("/srv/in"),
            trash: Arc::new(crate::trash::FakeTrash::new()),
            rsync: RsyncConfig {
                enabled: true,
                ..RsyncConfig::default()
            },
        };
        let r = route(&spec).unwrap();
        let rep = try_rsync_with_bin(&spec, &r, &mut TestCtl::new(), bin.as_os_str(), false);
        let rep = rep.unwrap();
        assert_eq!(rep.done_sources, [tmp.path().join("a.txt")]);
        assert_eq!((rep.copied, rep.partial), (1, 2));
    }

    /// Cancelled as soon as the file `on` is there.
    struct CancelOn {
        on: PathBuf,
        flag: AtomicBool,
    }
    impl OpControl for CancelOn {
        fn on_progress(&mut self, _: u64, _: &Path) {}
        fn on_item_done(&mut self, _: &Path) {}
        fn on_conflict(&mut self, _: &Path) -> ConflictAction {
            ConflictAction::Skip
        }
        fn is_cancelled(&self) -> bool {
            self.on.exists()
        }
    }
    impl TransferCtl for CancelOn {
        fn started(&mut self, _: Totals) {}
        fn cancel_flag(&self) -> &AtomicBool {
            &self.flag
        }
    }

    #[test]
    fn a_cancelled_upload_counts_only_what_the_server_has() {
        let tmp = tempfile::tempdir().unwrap();
        for n in ["a.txt", "b.txt", "c.txt"] {
            put(tmp.path(), n, 9, 1000);
        }
        let now = tmp.path().join("now");
        let bin = write_script(
            tmp.path(),
            "rsync-stand-in",
            &format!(
                "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo '{VERSION}'; exit 0; fi\n\
                 echo a.txt; echo b.txt; echo c.txt; sleep 0.3; touch {}; exec sleep 30\n",
                now.display()
            ),
        );
        // `b.txt` was named, and has not arrived
        let cmd = FakeCmd::new(|argv| {
            let line = argv.join(" ");
            if line.contains("rsync --version") {
                return said(0, VERSION);
            }
            if line.contains("find .") {
                return listing(&[("a.txt", 9, 1000)]);
            }
            let item = ["a.txt", "b.txt", "c.txt"].iter().any(|n| line.contains(n));
            said(if item { NOT_THERE } else { 0 }, "1:2")
        });
        let spec = TransferSpec {
            kind: JobKind::Copy,
            src: Side::Local,
            src_dir: tmp.path().to_path_buf(),
            names: ["a.txt", "b.txt", "c.txt"].map(OsString::from).to_vec(),
            dst: Side::Remote(fake_session(cmd)),
            dest_dir: PathBuf::from("/srv/in"),
            trash: Arc::new(crate::trash::FakeTrash::new()),
            rsync: RsyncConfig {
                enabled: true,
                ..RsyncConfig::default()
            },
        };
        let r = route(&spec).unwrap();
        let mut ctl = CancelOn {
            on: now,
            flag: AtomicBool::new(false),
        };
        let rep = try_rsync_with_bin(&spec, &r, &mut ctl, bin.as_os_str(), false).unwrap();
        assert_eq!(rep.outcome, OpOutcome::Cancelled);
        assert_eq!(rep.done_sources, [tmp.path().join("a.txt")]);
    }
}
