//! What the Git pane asks git and how the answers are read (HDIR-329): pure
//! functions, see `docs/git.md`. Every command here only reads, and no name
//! of the repository (a branch, a remote, a path) is ever an argument: they
//! are given by hash ([`Oid`]), so none can be taken for an option.

use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};

use crate::platform::os_from_bytes;

/// Commits read at a time.
pub const LOG_PAGE: usize = 200;

/// The hash of an object: 40 or 64 hex digits, nothing else.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Oid(String);

impl Oid {
    /// `None` for anything else, and for the hash of zeros, which stands for
    /// "no object".
    pub fn parse(text: &[u8]) -> Option<Oid> {
        let hex = |c: &u8| matches!(c, b'0'..=b'9' | b'a'..=b'f');
        if !matches!(text.len(), 40 | 64) || !text.iter().all(hex) {
            return None;
        }
        let some = text.iter().any(|c| *c != b'0');
        some.then(|| Oid(String::from_utf8_lossy(text).into_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn short(&self) -> &str {
        &self.0[..7]
    }
}

/// One side of a change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Side {
    /// The file is not there.
    None,
    /// Stored by git.
    Blob { oid: Oid, mode: u32 },
    /// In the work tree (`mode` 0: not told).
    File { mode: u32 },
}

pub const MODE_LINK: u32 = 0o120_000;
pub const MODE_SUBMODULE: u32 = 0o160_000;

impl Side {
    /// `mode` 0 is git's word for "not there".
    fn blob(oid: &[u8], mode: u32) -> Side {
        match Oid::parse(oid) {
            Some(oid) if mode != 0 => Side::Blob { oid, mode },
            _ => Side::None,
        }
    }

    fn file(mode: u32) -> Side {
        if mode == 0 {
            Side::None
        } else {
            Side::File { mode }
        }
    }

    pub fn mode(&self) -> Option<u32> {
        match self {
            Side::None => None,
            Side::Blob { mode, .. } | Side::File { mode } => Some(*mode),
        }
    }
}

/// A changed file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// Below the top of the work tree.
    pub path: OsString,
    /// git's letter: `M`, `A`, `D`, `T`, `U`, `?`.
    pub letter: char,
    pub old: Side,
    pub new: Side,
}

impl Change {
    pub fn is_submodule(&self) -> bool {
        let is = |s: &Side| s.mode() == Some(MODE_SUBMODULE);
        is(&self.old) || is(&self.new)
    }
}

/// The parts of the list of changes, in the order shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Section {
    Conflict,
    Staged,
    Changed,
    Untracked,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub section: Section,
    pub change: Change,
    /// A folder with nothing tracked in it, told as one line.
    pub folder: bool,
}

/// What `git status` said.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    /// The commit checked out; `None` before the first one.
    pub head: Option<Oid>,
    /// `None`: a detached HEAD.
    pub branch: Option<String>,
    pub upstream: Option<String>,
    /// Commits ahead of and behind the upstream (`None`: it is gone, or
    /// there is none).
    pub ahead_behind: Option<(usize, usize)>,
    /// By [`Section`], in git's order within each.
    pub items: Vec<Item>,
    /// The output was cut: there are more.
    pub cut: bool,
}

/// `args`, as arguments.
fn words<const N: usize>(args: [&str; N]) -> impl Iterator<Item = OsString> + use<N> {
    args.map(OsString::from).into_iter()
}

/// The start of every command that reads: what the badges give, in `dir`,
/// with the filter drivers `filters` switched off, and no pager.
fn read_args(dir: &Path, filters: &[String]) -> Vec<OsString> {
    let mut a: Vec<OsString> = words(["--no-pager"]).collect();
    // (git tells of `info/grafts` even when [`crate::git_run`] has it off)
    a.extend(words(["-c", "advice.graftFileDeprecated=false"]));
    a.extend(crate::gitstat::base_args(dir));
    a.extend(crate::gitstat::neutralize_args(filters));
    a
}

/// The file `path` (as git names it) below `top`, for this computer: `None`
/// when the name means something else here (`..`, or `C:` on Windows).
pub fn on_disk(top: &Path, path: &OsStr) -> Option<PathBuf> {
    // git writes `/` everywhere; its parts are joined the way this system does
    let mut out: PathBuf = top.components().collect();
    #[cfg(unix)]
    let parts: Vec<&OsStr> = {
        use std::os::unix::ffi::OsStrExt;
        let parts = path.as_bytes().split(|b| *b == b'/');
        parts.map(OsStr::from_bytes).collect()
    };
    #[cfg(not(unix))]
    let parts: Vec<&OsStr> = path.to_str()?.split('/').map(OsStr::new).collect();
    for part in parts {
        let mut inside = Path::new(part).components();
        match (inside.next(), inside.next()) {
            (Some(Component::Normal(name)), None) if name == part => out.push(name),
            _ => return None,
        }
    }
    Some(out)
}

/// Where the work tree of `dir` and git's own folder are.
pub fn probe_args(dir: &Path) -> Vec<OsString> {
    let mut a = read_args(dir, &[]);
    a.extend(words([
        "rev-parse",
        "--is-inside-work-tree",
        "--show-toplevel",
        "--absolute-git-dir",
    ]));
    a
}

/// The status of the whole work tree at `top` without the files `left_out`.
/// Submodules are told by their commit alone: `all` would hide one that is
/// staged, `none` runs the filters in it.
pub fn status_args(top: &Path, filters: &[String], left_out: &[OsString]) -> Vec<OsString> {
    let mut a = read_args(top, filters);
    a.extend(words(["-c", "status.renames=false"]));
    a.extend(words([
        "status",
        "--porcelain=v2",
        "-z",
        "--branch",
        "--no-renames",
        "--untracked-files=normal",
        "--ignore-submodules=dirty",
        "--",
        ".",
    ]));
    a.extend(left_out.iter().map(|p| crate::gitcloud::left_out_arg(p)));
    a
}

/// The tracked files with their modes (which tell a submodule).
pub fn tracked_args(top: &Path, filters: &[String]) -> Vec<OsString> {
    let mut a = read_args(top, filters);
    a.extend(words(["ls-files", "--stage", "-z", "--", "."]));
    a
}

/// Check whether a single repo-relative `path` is tracked by git (safe
/// read-only args: filters/fsmonitor/hooks disabled).
pub fn tracked_path_args(top: &Path, filters: &[String], path: &OsStr) -> Vec<OsString> {
    let mut a = read_args(top, filters);
    a.extend(words(["ls-files", "-z", "--"]));
    let mut only = OsString::from(":(top,literal)");
    only.push(path);
    a.push(only);
    a
}

/// The files below the folder `path` that are neither tracked nor ignored.
pub fn untracked_args(top: &Path, filters: &[String], path: &OsStr) -> Vec<OsString> {
    let mut a = read_args(top, filters);
    a.extend(words([
        "ls-files",
        "--others",
        "--exclude-standard",
        "-z",
        "--",
    ]));
    let mut only = OsString::from(":(top,literal)");
    only.push(path);
    a.push(only);
    a
}

/// The same for the files that git ignores.
pub fn ignored_args(top: &Path, filters: &[String], path: &OsStr) -> Vec<OsString> {
    let mut a = untracked_args(top, filters, path);
    let at = a.iter().position(|arg| arg == "--others");
    a.insert(at.map_or(a.len(), |at| at + 1), "--ignored".into());
    a
}

/// Whether git's rules ignore `path` (from the top), which need not exist:
/// exit 0 yes, 1 no. (`check-ignore` takes no pathspec magic; the `./` keeps
/// a name that starts with `:` from being read as one.)
pub fn check_ignore_args(top: &Path, filters: &[String], path: &OsStr) -> Vec<OsString> {
    let mut a = read_args(top, filters);
    a.extend(words(["check-ignore", "-q", "--"]));
    let mut only = OsString::from("./");
    only.push(path);
    a.push(only);
    a
}

/// The content of `oid`, as git stores it (no filter, no textconv).
pub fn blob_args(top: &Path, oid: &Oid) -> Vec<OsString> {
    let mut a = read_args(top, &[]);
    a.extend(words(["cat-file", "blob", oid.as_str()]));
    a
}

/// What keeps `log` and `stash list` from running a signature program,
/// reading a mailmap or notes, or writing colours.
/// (No decoration: it would read every ref.)
const PLAIN_LOG: [&str; 6] = [
    "--no-show-signature",
    "--no-mailmap",
    "--no-notes",
    "--no-decorate",
    "--no-color",
    "--encoding=UTF-8",
];

/// `count` commits from `tip` back, after the first `skip`. (`%aN` and
/// `%G?` are not used: the first applies a mailmap whatever is said, the
/// second runs the signature program.)
pub fn log_args(top: &Path, tip: &Oid, skip: usize, count: usize) -> Vec<OsString> {
    let mut a = read_args(top, &[]);
    a.push("log".into());
    a.extend(words(PLAIN_LOG));
    a.push("--format=%H%x00%P%x00%at%x00%an%x00%s".into());
    a.push(format!("--max-count={count}").into());
    a.push(format!("--skip={skip}").into());
    a.extend(words([tip.as_str(), "--"]));
    a
}

/// The first `count` commits of `tip` that `beyond` (arguments) leaves.
pub fn log_beyond_args(top: &Path, tip: &Oid, beyond: &[String], count: usize) -> Vec<OsString> {
    let mut a = log_args(top, tip, 0, count);
    let end = a.pop();
    a.extend(beyond.iter().map(OsString::from));
    a.extend(end);
    a
}

/// `ask`, as a command that only reads.
pub fn ask_args(top: &Path, ask: &[&str]) -> Vec<OsString> {
    let mut a = read_args(top, &[]);
    a.extend(ask.iter().map(OsString::from));
    a
}

/// The files `commit` changed, against `parent` (`None`: it has none). The
/// repository's `.gitmodules` may ask to hide a submodule: not here (only
/// two trees are compared, nothing in the submodule is looked at).
pub fn changes_args(top: &Path, parent: Option<&Oid>, commit: &Oid) -> Vec<OsString> {
    let mut a = read_args(top, &[]);
    a.extend(words([
        "diff-tree",
        "-r",
        "-z",
        "--root",
        "--raw",
        "--no-abbrev",
        "--no-renames",
        "--no-commit-id",
        "--ignore-submodules=none",
    ]));
    a.extend(parent.map(|p| OsString::from(p.as_str())));
    a.push(commit.as_str().into());
    a
}

/// What is staged, by the index alone: no file is read, so none has to be
/// left out (see [`status_args`]) and none is missing from it.
pub fn staged_args(top: &Path) -> Vec<OsString> {
    let mut a = read_args(top, &[]);
    a.extend(words([
        // (`--no-relative` came with git 2.28)
        "-c",
        "diff.relative=false",
        "diff",
        "--cached",
        "--raw",
        "-z",
        "--no-abbrev",
        "--no-renames",
        "--no-ext-diff",
        "--ignore-submodules=none",
        // (in git's own order, whatever `diff.orderFile` says)
        "-O/dev/null",
        "--",
    ]));
    a
}

/// `name <mail> time zone` of who makes a commit here. Fails when git is not
/// told a name.
pub fn author_args(top: &Path) -> Vec<OsString> {
    let mut a = read_args(top, &[]);
    a.extend(words(["var", "GIT_AUTHOR_IDENT"]));
    a
}

/// Where HEAD is: the commit, and the branch by its whole name. Fails
/// before the first commit.
pub fn head_args(top: &Path) -> Vec<OsString> {
    let mut a = read_args(top, &[]);
    a.extend(words(["rev-parse", "HEAD", "--symbolic-full-name", "HEAD"]));
    a
}

/// The whole name of the branch HEAD is on, also before its first commit.
/// Fails when it is on none.
pub fn on_branch_args(top: &Path) -> Vec<OsString> {
    let mut a = read_args(top, &[]);
    a.extend(words(["symbolic-ref", "-q", "HEAD"]));
    a
}

/// `commit name` of the reference with this whole name. Fails without it.
pub fn ref_args(top: &Path, refname: &[u8]) -> Vec<OsString> {
    let mut a = read_args(top, &[]);
    a.extend(words(["show-ref", "--verify", "--"]));
    a.push(crate::platform::os_from_bytes(refname.to_vec()));
    a
}

/// Says `name` again when a branch may have it. (Another name: git takes it
/// for a short way to write that.)
pub fn check_name_args(top: &Path, name: &str) -> Vec<OsString> {
    let mut a = read_args(top, &[]);
    a.extend(words(["check-ref-format", "--branch", name]));
    a
}

/// Asks with `ask` for changed paths, as `--raw -z` tells them: with the
/// objects that stand in for others, as a write uses them.
pub fn raw_args(top: &Path, filters: &[String], ask: &[&str]) -> Vec<OsString> {
    let mut a = read_args(top, filters);
    a.retain(|arg| arg != "--no-replace-objects");
    a.extend(words([ask[0], "--raw", "-z", "--no-renames"]));
    a.extend(words(["--ignore-submodules=all", "--no-abbrev"]));
    a.extend(ask[1..].iter().map(OsString::from));
    // (a file may have the name of a commit)
    a.push("--".into());
    a
}

/// A path in the answer to [`raw_args`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Raw {
    /// The mode and the content before and after: a mode of `000000` is
    /// "not there".
    pub old: (Vec<u8>, Vec<u8>),
    pub new: (Vec<u8>, Vec<u8>),
    pub path: Vec<u8>,
}

impl Raw {
    pub fn gone(&self) -> bool {
        self.new.0 == b"000000"
    }
}

/// `None`: not as git writes it.
pub fn parse_raw(out: &[u8]) -> Option<Vec<Raw>> {
    let mut parts = out.split(|b| *b == 0).filter(|p| !p.is_empty());
    let mut all = Vec::new();
    while let Some(head) = parts.next() {
        let head = head.strip_prefix(b":")?;
        let words: Vec<_> = head.split(|b| *b == b' ').map(<[u8]>::to_vec).collect();
        let [a, b, c, d, _] = <[Vec<u8>; 5]>::try_from(words).ok()?;
        all.push(Raw {
            old: (a, c),
            new: (b, d),
            path: parts.next()?.to_vec(),
        });
    }
    Some(all)
}

/// All files of `commit`, by name.
pub fn names_args(top: &Path, commit: &Oid) -> Vec<OsString> {
    let mut a = read_args(top, &[]);
    a.retain(|arg| arg != "--no-replace-objects");
    a.extend(words([
        "ls-tree",
        "-r",
        "-z",
        "--name-only",
        commit.as_str(),
    ]));
    a
}

/// The tracked files, each with a letter: a small one is "assume unchanged".
pub fn marked_args(top: &Path) -> Vec<OsString> {
    let mut a = read_args(top, &[]);
    a.extend(words(["ls-files", "-v", "-z", "--", "."]));
    a
}

/// What is in the folder `path` of `commit` (empty: in its top), as a checkout
/// would write it: with the objects that stand in for others.
pub fn folder_args(top: &Path, commit: &Oid, path: &OsStr) -> Vec<OsString> {
    let mut a = read_args(top, &[]);
    a.retain(|arg| arg != "--no-replace-objects");
    a.extend(words(["ls-tree", "-z", commit.as_str(), "--"]));
    if !path.is_empty() {
        let mut path = path.to_owned();
        path.push("/");
        a.push(path);
    }
    a
}

/// The type (`blob`, `tree`, `commit`) and the name of all that the answer to
/// [`folder_args`] has. A link is a `blob`.
pub fn parse_folder(out: &[u8]) -> Vec<(String, String)> {
    let entry = |r: &[u8]| {
        let tab = r.iter().position(|b| *b == b'\t')?;
        let kind = r[..tab].split(|b| *b == b' ').nth(1)?;
        let last = r[tab + 1..].rsplit(|b| *b == b'/').next()?;
        Some((text(kind), text(last)))
    };
    records(out, false).filter_map(entry).collect()
}

/// Says something when a branch or a tag has `commit`.
pub fn holds_args(top: &Path, commit: &Oid) -> Vec<OsString> {
    let mut a = read_args(top, &[]);
    a.extend(words([
        "for-each-ref",
        "--count=1",
        "--format=%(refname)",
        "--contains",
        commit.as_str(),
        "refs/heads",
        "refs/remotes",
        "refs/tags",
    ]));
    a
}

/// `commit` as it is stored.
pub fn commit_args(top: &Path, commit: &Oid) -> Vec<OsString> {
    let mut a = read_args(top, &[]);
    a.extend(words(["cat-file", "commit", commit.as_str()]));
    a
}

/// Does the answer to [`commit_args`] name a parent? [`Commit::parents`] is
/// empty too for the oldest commit of a shallow clone.
pub fn has_parent(out: &[u8]) -> bool {
    out.split(|b| *b == b'\n')
        .take_while(|line| !line.is_empty())
        .any(|line| line.starts_with(b"parent "))
}

/// Every file of `commit` (the untracked files of a stash are one).
pub fn tree_args(top: &Path, commit: &Oid) -> Vec<OsString> {
    let mut a = read_args(top, &[]);
    a.extend(words([
        "ls-tree",
        "-r",
        "-z",
        "--full-tree",
        commit.as_str(),
    ]));
    a
}

/// (The day is the one that the history shows for the same commit.)
pub fn branches_args(top: &Path) -> Vec<OsString> {
    for_each_ref(top, "%(authordate:unix)%00%(contents:subject)")
}

/// [`branches_args`] without what the commits say (the time is 0 and the
/// subject empty): no object is read, so none that is gone or damaged
/// spoils the list.
pub fn branch_names_args(top: &Path) -> Vec<OsString> {
    for_each_ref(top, "%00")
}

fn for_each_ref(top: &Path, commit: &str) -> Vec<OsString> {
    // (a flag for the work tree: its path may hold a newline. The whole
    // name of the upstream: for a short one git looks for tags of that name)
    let format = "--format=%(refname)%00%(objectname)%00%(HEAD)%00\
                  %(if)%(worktreepath)%(then)+%(end)%00%(symref)%00%(upstream)%00";
    let mut a = read_args(top, &[]);
    a.push("for-each-ref".into());
    a.push(format!("{format}{commit}").into());
    a.extend(words(["refs/heads", "refs/remotes"]));
    a
}

pub fn stashes_args(top: &Path) -> Vec<OsString> {
    let mut a = read_args(top, &[]);
    a.extend(words(["stash", "list"]));
    a.extend(words(PLAIN_LOG));
    a.push("--format=%gd%x00%H%x00%P%x00%ct%x00%gs".into());
    a
}

/// The answer to [`probe_args`]: the top of the work tree and git's own
/// folder. `None` when the folder is in no work tree (a bare repository, or
/// inside `.git`), or a path holds a newline.
pub fn parse_probe(out: &[u8]) -> Option<(OsString, OsString)> {
    let lines: Vec<&[u8]> = out.strip_suffix(b"\n")?.split(|b| *b == b'\n').collect();
    let [b"true", top, own] = lines[..] else {
        return None;
    };
    Some((os_from_bytes(top.to_vec()), os_from_bytes(own.to_vec())))
}

/// The whole records of a `-z` output; `cut`: the last one is not whole.
fn records(out: &[u8], cut: bool) -> impl Iterator<Item = &[u8]> {
    let end = match out.iter().rposition(|b| *b == 0) {
        Some(end) => end,
        None if cut => 0,
        None => out.len(),
    };
    let whole = &out[..end];
    whole
        .split(|b| *b == 0)
        .take(if whole.is_empty() { 0 } else { usize::MAX })
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn mode(b: &[u8]) -> Option<u32> {
    u32::from_str_radix(std::str::from_utf8(b).ok()?, 8).ok()
}

fn number<T: std::str::FromStr>(b: &[u8]) -> Option<T> {
    std::str::from_utf8(b).ok()?.parse().ok()
}

/// The `n` fields before the path, and the path (which may hold spaces).
fn fields(record: &[u8], n: usize) -> Option<(Vec<&[u8]>, &[u8])> {
    let mut parts: Vec<&[u8]> = record.splitn(n + 1, |b| *b == b' ').collect();
    let path = parts.pop().filter(|p| !p.is_empty())?;
    (parts.len() == n).then_some((parts, path))
}

/// Read the answer to [`status_args`]; a line that is not understood is
/// passed over (a later git may add some).
pub fn parse_status(out: &[u8], cut: bool) -> Status {
    let mut st = Status {
        cut,
        ..Status::default()
    };
    let mut records = records(out, cut);
    while let Some(r) = records.next() {
        match r {
            [b'#', b' ', head @ ..] => read_head(&mut st, head),
            [b'1', b' ', ..] => {
                if let Some((f, path)) = fields(r, 8) {
                    add_ordinary(&mut st.items, &f, path);
                }
            }
            // a rename, though none is asked for: the path it came from
            // follows
            [b'2', b' ', ..] => {
                records.next();
                if let Some((f, path)) = fields(r, 9) {
                    add_ordinary(&mut st.items, &f, path);
                }
            }
            [b'u', b' ', ..] => {
                if let Some((f, path)) = fields(r, 10) {
                    let m = |i: usize| mode(f[i]).unwrap_or(0);
                    add(
                        &mut st.items,
                        Section::Conflict,
                        'U',
                        path,
                        // (stage 2 is this branch's side)
                        (Side::blob(f[8], m(4)), Side::file(m(6))),
                    );
                }
            }
            [b'?', b' ', path @ ..] if !path.is_empty() => {
                let new = Side::File { mode: 0 };
                add(
                    &mut st.items,
                    Section::Untracked,
                    '?',
                    path,
                    (Side::None, new),
                );
            }
            _ => {}
        }
    }
    st.items.sort_by_key(|i| i.section);
    st
}

fn read_head(st: &mut Status, line: &[u8]) {
    let Some(at) = line.iter().position(|b| *b == b' ') else {
        return;
    };
    let value = &line[at + 1..];
    match &line[..at] {
        b"branch.oid" => st.head = Oid::parse(value),
        b"branch.head" => st.branch = (value != b"(detached)").then(|| text(value)),
        b"branch.upstream" => st.upstream = Some(text(value)),
        b"branch.ab" => {
            let mut n = value.split(|b| *b == b' ');
            let mut next = |sign| number(n.next()?.strip_prefix(&[sign])?);
            st.ahead_behind = next(b'+').zip(next(b'-'));
        }
        _ => {}
    }
}

/// `1 XY sub mH mI mW hH hI`, and the path: up to two lines of the list.
fn add_ordinary(items: &mut Vec<Item>, f: &[&[u8]], path: &[u8]) {
    let [x, y] = f[1] else {
        return;
    };
    let m = |i: usize| mode(f[i]).unwrap_or(0);
    let (head, index, file) = (
        Side::blob(f[6], m(3)),
        Side::blob(f[7], m(4)),
        Side::file(m(5)),
    );
    if *x != b'.' {
        add(
            items,
            Section::Staged,
            *x as char,
            path,
            (head, index.clone()),
        );
    }
    if *y != b'.' {
        add(items, Section::Changed, *y as char, path, (index, file));
    }
}

fn add(items: &mut Vec<Item>, section: Section, letter: char, path: &[u8], sides: (Side, Side)) {
    let bare = path.strip_suffix(b"/");
    items.push(Item {
        section,
        folder: section == Section::Untracked && bare.is_some(),
        change: Change {
            path: os_from_bytes(bare.unwrap_or(path).to_vec()),
            letter,
            old: sides.0,
            new: sides.1,
        },
    });
}

/// The answer to [`tracked_args`]: the paths, each with a NUL behind it as
/// `ls-files -z` gives them, and the submodules.
pub fn parse_tracked(out: &[u8]) -> (Vec<u8>, Vec<OsString>) {
    let (mut paths, mut submodules) = (Vec::with_capacity(out.len()), Vec::new());
    for r in records(out, false) {
        let Some(tab) = r.iter().position(|b| *b == b'\t') else {
            continue;
        };
        let path = &r[tab + 1..];
        if r.starts_with(b"160000 ") {
            submodules.push(os_from_bytes(path.to_vec()));
        }
        paths.extend_from_slice(path);
        paths.push(0);
    }
    (paths, submodules)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commit {
    pub oid: Oid,
    pub parents: Vec<Oid>,
    pub author: String,
    /// Seconds since 1970; 0 when git cannot read the date.
    pub time: i64,
    pub subject: String,
}

fn oids(b: &[u8]) -> Vec<Oid> {
    b.split(|b| *b == b' ').filter_map(Oid::parse).collect()
}

/// The lines of `out`, each in `N` fields with NULs between; one that is cut
/// off is left out. git folds the newlines of a text, so no text can make up
/// a line; a NUL in one stays in the last field, where the text is.
fn rows<const N: usize>(out: &[u8], cut: bool) -> impl Iterator<Item = [&[u8]; N]> {
    let end = match out.iter().rposition(|b| *b == b'\n') {
        Some(end) => end,
        None if cut => 0,
        None => out.len(),
    };
    out[..end].split(|b| *b == b'\n').filter_map(|line| {
        let fields: Vec<&[u8]> = line.splitn(N, |b| *b == 0).collect();
        fields.try_into().ok()
    })
}

pub fn parse_log(out: &[u8], cut: bool) -> Vec<Commit> {
    rows(out, cut)
        .filter_map(|[oid, parents, time, author, subject]| {
            Some(Commit {
                oid: Oid::parse(oid)?,
                parents: oids(parents),
                author: one_line(author),
                // (left out, the page would look like the last one)
                time: number(time).unwrap_or(0),
                subject: one_line(subject),
            })
        })
        .collect()
}

/// What is said of a commit, one line of it: git makes one of the whole
/// first paragraph, and that can be megabytes.
fn one_line(bytes: &[u8]) -> String {
    const MOST: usize = 2000;
    if bytes.len() <= MOST {
        return text(bytes);
    }
    // (not in the middle of a character)
    let end = (MOST - 3..=MOST).rev().find(|&i| bytes[i] & 0xC0 != 0x80);
    format!("{}…", text(&bytes[..end.unwrap_or(MOST)]))
}

/// The answer to [`changes_args`]: `:mode mode oid oid letter`, then the path.
pub fn parse_changes(out: &[u8], cut: bool) -> Vec<Change> {
    let mut found = Vec::new();
    let mut records = records(out, cut);
    while let (Some(head), Some(path)) = (records.next(), records.next()) {
        let f: Vec<&[u8]> = head.split(|b| *b == b' ').collect();
        let [m1, m2, o1, o2, [letter, ..]] = f[..] else {
            continue;
        };
        // (a rename or copy, which is not asked for, has two paths)
        let path = match letter {
            b'R' | b'C' => records.next().unwrap_or(path),
            _ => path,
        };
        let m1 = m1.strip_prefix(b":").and_then(mode).unwrap_or(0);
        found.push(Change {
            path: os_from_bytes(path.to_vec()),
            letter: *letter as char,
            old: Side::blob(o1, m1),
            new: Side::blob(o2, mode(m2).unwrap_or(0)),
        });
    }
    found
}

/// The answer to [`tree_args`], every file as one that is new.
pub fn parse_tree(out: &[u8], cut: bool) -> Vec<Change> {
    records(out, cut)
        .filter_map(|r| {
            let tab = r.iter().position(|b| *b == b'\t')?;
            let f: Vec<&[u8]> = r[..tab].split(|b| *b == b' ').collect();
            let [m, _, oid] = f[..] else {
                return None;
            };
            Some(Change {
                path: os_from_bytes(r[tab + 1..].to_vec()),
                letter: 'A',
                old: Side::None,
                new: Side::blob(oid, mode(m)?),
            })
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Branch {
    /// Without `refs/heads/` or `refs/remotes/`.
    pub name: String,
    /// The whole name as git has it, which need not be UTF-8: what a
    /// command is to be given, never [`Branch::name`].
    pub refname: Vec<u8>,
    pub remote: bool,
    pub oid: Oid,
    pub current: bool,
    /// Checked out in some work tree (also this one).
    pub in_worktree: bool,
    pub upstream: Option<String>,
    pub time: i64,
    pub subject: String,
}

/// The name of a branch without the part that all have.
fn bare(refname: &[u8]) -> Option<&[u8]> {
    let local = refname.strip_prefix(b"refs/heads/");
    local.or_else(|| refname.strip_prefix(b"refs/remotes/"))
}

/// The answer to [`branches_args`].
pub fn parse_branches(out: &[u8], cut: bool) -> Vec<Branch> {
    rows(out, cut)
        .filter_map(|[name, oid, head, tree, link, upstream, time, subject]| {
            // `origin/HEAD` only names another
            if !link.is_empty() {
                return None;
            }
            Some(Branch {
                name: text(bare(name)?),
                refname: name.to_vec(),
                remote: !name.starts_with(b"refs/heads/"),
                oid: Oid::parse(oid)?,
                current: head == b"*",
                in_worktree: tree == b"+",
                upstream: (!upstream.is_empty()).then(|| text(bare(upstream).unwrap_or(upstream))),
                time: number(time).unwrap_or(0),
                subject: one_line(subject),
            })
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stash {
    /// `stash@{0}`: its place now, which changes when another is dropped.
    pub place: String,
    pub oid: Oid,
    /// The commit it was made on.
    pub base: Oid,
    /// The commit with the files that were not tracked.
    pub untracked: Option<Oid>,
    pub time: i64,
    pub message: String,
}

pub fn parse_stashes(out: &[u8], cut: bool) -> Vec<Stash> {
    rows(out, cut)
        .filter_map(|[place, oid, parents, time, message]| {
            let mut parents = oids(parents).into_iter();
            Some(Stash {
                place: text(place),
                oid: Oid::parse(oid)?,
                base: parents.next()?,
                // the second is the index
                untracked: parents.nth(1),
                time: number(time).unwrap_or(0),
                message: one_line(message),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
    const ZERO: &str = "0000000000000000000000000000000000000000";

    #[test]
    fn a_subject_without_end_is_cut_between_characters() {
        assert_eq!(one_line("한글".as_bytes()), "한글");
        assert_eq!(one_line(&[b'a'; 2000]).len(), 2000);
        for lead in ["", "a", "ab"] {
            let long = format!("{lead}{}", "한".repeat(100_000));
            let cut = one_line(long.as_bytes());
            assert!(cut.len() < 2010 && cut.len() > 1990, "{}", cut.len());
            assert!(cut.ends_with("한…"), "{lead}");
        }
    }

    fn oid(s: &str) -> Oid {
        Oid::parse(s.as_bytes()).unwrap()
    }

    fn blob(s: &str) -> Side {
        Side::Blob {
            oid: oid(s),
            mode: 0o100_644,
        }
    }

    const FILE: Side = Side::File { mode: 0o100_644 };

    /// The records, each with a NUL behind it.
    fn z(records: &[&str]) -> Vec<u8> {
        records
            .iter()
            .flat_map(|r| [r.as_bytes(), b"\0"].concat())
            .collect()
    }

    /// The lines, the fields of each with NULs between.
    fn lines(rows: &[&[&str]]) -> Vec<u8> {
        let line = |row: &&[&str]| format!("{}\n", row.join("\0"));
        rows.iter().map(line).collect::<String>().into_bytes()
    }

    fn all_commands() -> Vec<Vec<OsString>> {
        let (top, o) = (Path::new("/r"), oid(A));
        let filters = ["lfs".to_string()];
        vec![
            probe_args(top),
            status_args(top, &filters, &[OsString::from("a b")]),
            tracked_args(top, &filters),
            untracked_args(top, &filters, OsStr::new("a b/")),
            blob_args(top, &o),
            log_args(top, &o, 400, LOG_PAGE),
            changes_args(top, Some(&oid(B)), &o),
            commit_args(top, &o),
            tree_args(top, &o),
            branches_args(top),
            branch_names_args(top),
            stashes_args(top),
        ]
    }

    #[test]
    fn a_path_of_git_on_this_computer() {
        let top = Path::new("/r/top");
        let there = |p: &str| on_disk(top, OsStr::new(p));
        let root = std::path::MAIN_SEPARATOR_STR;
        let want: PathBuf = [root, "r", "top", "sub", "한글 이름.txt"].iter().collect();
        assert_eq!(there("sub/한글 이름.txt"), Some(want.clone()));
        // the separators are this system's, those of `top` too
        assert_eq!(
            there("sub/한글 이름.txt").unwrap().as_os_str(),
            want.as_os_str()
        );
        for odd in ["../x", "a/../x", "/x", "a//b", "", "."] {
            assert_eq!(there(odd), None, "{odd:?}");
        }
        #[cfg(windows)]
        for odd in ["C:", "C:x", "a/C:/x", "a\\..\\x", "a\\b"] {
            assert_eq!(there(odd), None, "{odd:?}");
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let raw = OsStr::from_bytes(b"\xff\\C:");
            assert_eq!(on_disk(top, raw), Some(top.join(raw)));
        }
    }

    #[test]
    fn a_hash_is_hex_digits_and_nothing_else() {
        assert_eq!(oid(A).short(), "aaaaaaa");
        assert!(Oid::parse("f".repeat(64).as_bytes()).is_some(), "SHA-256");
        let short = &A[1..];
        let long = format!("{A}a");
        let option = format!("--{}", &A[2..]);
        let upper = A.to_uppercase();
        for bad in ["", short, &long, &option, &upper, ZERO, "HEAD"] {
            assert_eq!(Oid::parse(bad.as_bytes()), None, "{bad}");
        }
    }

    #[test]
    fn every_command_is_guarded_and_has_no_pager() {
        for args in all_commands() {
            let a: Vec<_> = args.iter().map(|a| a.to_str().unwrap()).collect();
            assert_eq!(a[0], "--no-pager");
            for guard in [
                "--no-replace-objects",
                "core.fsmonitor=false",
                "protocol.allow=never",
                "core.hooksPath=/dev/null",
                "--no-optional-locks",
            ] {
                assert!(a.contains(&guard), "{guard}: {a:?}");
            }
            for runs_programs in ["diff", "show", "--ext-diff", "--textconv"] {
                assert!(!a.contains(&runs_programs), "{a:?}");
            }
        }
    }

    #[test]
    fn what_reads_files_has_the_filters_off_and_shows_staged_submodules() {
        let args = status_args(Path::new("/r"), &["lfs".into()], &["a b".into()]);
        let a: Vec<_> = args.iter().map(|a| a.to_str().unwrap()).collect();
        assert!(a.contains(&"filter.lfs.clean="));
        assert!(a.contains(&"--ignore-submodules=dirty"));
        assert!(a.ends_with(&["--", ".", ":(exclude,literal)a b"]));
    }

    #[test]
    fn the_history_runs_no_signature_program_and_starts_at_a_hash() {
        for args in [
            log_args(Path::new("/r"), &oid(A), 400, LOG_PAGE),
            stashes_args(Path::new("/r")),
        ] {
            let a: Vec<_> = args.iter().map(|a| a.to_str().unwrap()).collect();
            assert!(a.contains(&"--no-show-signature"), "{a:?}");
            assert!(!a.iter().any(|a| a.contains("%G") || a.contains("%aN")));
        }
        let args = log_args(Path::new("/r"), &oid(A), 400, LOG_PAGE);
        let a: Vec<_> = args.iter().map(|a| a.to_str().unwrap()).collect();
        assert!(a.ends_with(&["--max-count=200", "--skip=400", A, "--"]));
    }

    #[test]
    fn the_probe_gives_the_top_and_gits_folder() {
        let got = parse_probe(b"true\n/home/u/my repo\n/home/u/my repo/.git\n");
        assert_eq!(
            got,
            Some(("/home/u/my repo".into(), "/home/u/my repo/.git".into()))
        );
        for bad in [
            &b"false\n/a\n"[..],
            b"true\n",
            b"",
            b"true\n/a\nb\n/a\nb/.git\n",
        ] {
            assert_eq!(parse_probe(bad), None);
        }
    }

    fn line(kind: &str, xy: &str, rest: &str) -> String {
        format!("{kind} {xy} N... {rest}")
    }

    #[test]
    fn a_file_staged_and_changed_again_is_in_both_parts() {
        let files = format!("100644 100644 100644 {A} {B} src/한글 \"q\"\n.rs");
        let st = parse_status(&z(&[&line("1", "MM", &files)]), false);
        let path = OsString::from("src/한글 \"q\"\n.rs");
        let item = |section, old, new| Item {
            section,
            folder: false,
            change: Change {
                path: path.clone(),
                letter: 'M',
                old,
                new,
            },
        };
        assert_eq!(
            st.items,
            [
                item(Section::Staged, blob(A), blob(B)),
                item(Section::Changed, blob(B), FILE),
            ]
        );
    }

    #[test]
    fn the_parts_are_in_order_and_a_side_that_is_not_there_is_none() {
        let st = parse_status(
            &z(&[
                &line("1", ".D", &format!("100644 100644 000000 {A} {A} gone")),
                &line("1", "A.", &format!("000000 100644 100644 {ZERO} {B} new")),
                &line(
                    "1",
                    "D.",
                    &format!("100644 000000 000000 {A} {ZERO} dropped"),
                ),
                &line("1", "M.", &format!("160000 160000 160000 {A} {B} sub")),
                &format!("u UU N... 100644 100644 100644 100644 {A} {B} {C} both"),
                "? notes/",
                "? -n",
                "! ignored",
                "x something of a later git",
            ]),
            false,
        );
        let got: Vec<_> = st
            .items
            .iter()
            .map(|i| {
                let c = &i.change;
                (
                    i.section,
                    c.letter,
                    c.path.to_str().unwrap(),
                    c.old.clone(),
                    c.new.clone(),
                )
            })
            .collect();
        let sub = |s| Side::Blob {
            oid: oid(s),
            mode: MODE_SUBMODULE,
        };
        assert_eq!(
            got,
            [
                (Section::Conflict, 'U', "both", blob(B), FILE),
                (Section::Staged, 'A', "new", Side::None, blob(B)),
                (Section::Staged, 'D', "dropped", blob(A), Side::None),
                (Section::Staged, 'M', "sub", sub(A), sub(B)),
                (Section::Changed, 'D', "gone", blob(A), Side::None),
                (
                    Section::Untracked,
                    '?',
                    "notes",
                    Side::None,
                    Side::File { mode: 0 }
                ),
                (
                    Section::Untracked,
                    '?',
                    "-n",
                    Side::None,
                    Side::File { mode: 0 }
                ),
            ]
        );
        let folders: Vec<bool> = st.items.iter().map(|i| i.folder).collect();
        assert_eq!(folders, [false, false, false, false, false, true, false]);
        assert!(st.items[3].change.is_submodule() && !st.items[0].change.is_submodule());
    }

    #[test]
    fn the_head_of_the_status() {
        let head = |lines: &[&str]| parse_status(&z(lines), false);
        let st = head(&[
            &format!("# branch.oid {A}"),
            "# branch.head feat/한글",
            "# branch.upstream origin/feat",
            "# branch.ab +2 -13",
        ]);
        assert_eq!(st.head, Some(oid(A)));
        assert_eq!(st.branch.as_deref(), Some("feat/한글"));
        assert_eq!(st.upstream.as_deref(), Some("origin/feat"));
        assert_eq!(st.ahead_behind, Some((2, 13)));
        let first = head(&["# branch.oid (initial)", "# branch.head main"]);
        assert_eq!((first.head, first.branch.as_deref()), (None, Some("main")));
        let loose = head(&[&format!("# branch.oid {A}"), "# branch.head (detached)"]);
        assert_eq!((loose.head, loose.branch), (Some(oid(A)), None));
        assert_eq!(
            head(&["# branch.ab nonsense", "#", "# x"]).ahead_behind,
            None
        );
    }

    #[test]
    fn an_output_that_was_cut_gives_its_whole_records() {
        let mut out = z(&["? one", "? two"]);
        out.extend(b"? thr");
        let st = parse_status(&out, true);
        assert_eq!(st.items.len(), 2);
        assert!(st.cut);
        assert_eq!(parse_status(b"? on", true).items.len(), 0);
        for empty in [parse_status(b"", false), parse_status(b"", true)] {
            assert!(empty.items.is_empty());
        }
        let mut log = lines(&[&[A, "", "1", "me", "first"], &[B, "", "2", "me", "sec"]]);
        log.pop();
        assert_eq!(parse_log(&log, true).len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_name_that_is_not_text_is_kept_byte_for_byte() {
        use std::os::unix::ffi::OsStrExt;
        let st = parse_status(b"? \xff\xfe x\0", false);
        assert_eq!(st.items[0].change.path.as_bytes(), b"\xff\xfe x");
    }

    #[test]
    fn tracked_files_and_submodules() {
        let one = format!("100644 {A} 0\ta b");
        let sub = format!("160000 {B} 0\tdeps/x");
        let (paths, submodules) = parse_tracked(&z(&[&one, &sub]));
        assert_eq!(paths, b"a b\0deps/x\0");
        assert_eq!(submodules, [OsString::from("deps/x")]);
        assert_eq!(parse_tracked(b""), (vec![], vec![]));
    }

    #[test]
    fn commits_with_none_one_and_two_parents() {
        let two = format!("{A} {B}");
        let out = lines(&[
            &[C, &two, "1700000000", "김 철수", "병합"],
            &[B, A, "2", "a", ""],
            &[A, "", "1", "", "처음"],
        ]);
        let log = parse_log(&out, false);
        assert_eq!(log.len(), 3);
        assert_eq!(log[0].parents, [oid(A), oid(B)]);
        assert_eq!(
            (log[0].author.as_str(), log[0].time),
            ("김 철수", 1_700_000_000)
        );
        assert_eq!((log[1].subject.as_str(), log[1].parents.len()), ("", 1));
        assert!(log[2].parents.is_empty());
        assert!(parse_log(b"", false).is_empty());
        // git tells no time when it cannot read the date of a commit
        let odd = parse_log(&lines(&[&[A, "", "", "a", "odd date"]]), false);
        assert_eq!((odd.len(), odd[0].time), (1, 0));
    }

    /// What a commit says may hold what looks like the start of another one.
    #[test]
    fn a_text_cannot_make_up_another_line() {
        let made_up = ["one", B, "", "9", "me", "not there"].join("\0");
        let out = lines(&[&[A, "", "1", "me", &made_up], &[B, A, "2", "me", "whole"]]);
        let log = parse_log(&out, false);
        let told: Vec<_> = log.iter().map(|c| (c.oid.clone(), c.time)).collect();
        assert_eq!(told, [(oid(A), 1), (oid(B), 2)]);
        assert!(log[0].subject.starts_with("one"));
        let made_up = ["one", "stash@{7}", B, A, "9", "not there"].join("\0");
        let out = lines(&[
            &["stash@{0}", A, B, "1", &made_up],
            &["stash@{1}", B, A, "2", "x"],
        ]);
        let places: Vec<_> = parse_stashes(&out, false)
            .into_iter()
            .map(|s| s.place)
            .collect();
        assert_eq!(places, ["stash@{0}", "stash@{1}"]);
        // and a branch does not go missing for it
        let out = lines(&[&["refs/heads/x", A, " ", "", "", "", "1", "one\0two"]]);
        let branches = parse_branches(&out, false);
        assert_eq!(branches.len(), 1);
        assert!(branches[0].subject.starts_with("one"));
    }

    #[test]
    fn the_files_of_a_commit() {
        let out = z(&[
            &format!(":100644 100755 {A} {B} M"),
            "run me",
            &format!(":000000 120000 {ZERO} {C} A"),
            "link",
            &format!(":100644 000000 {A} {ZERO} D"),
            "old",
        ]);
        let c = parse_changes(&out, false);
        assert_eq!(c.len(), 3);
        assert_eq!(
            (c[0].letter, c[0].old.mode(), c[0].new.mode()),
            ('M', Some(0o100_644), Some(0o100_755))
        );
        assert_eq!(
            (c[1].old.clone(), c[1].new.mode()),
            (Side::None, Some(MODE_LINK))
        );
        assert_eq!(
            (c[2].path.clone(), c[2].new.clone()),
            ("old".into(), Side::None)
        );
        let tree = parse_tree(&z(&[&format!("100644 blob {A}\tu v")]), false);
        assert_eq!(
            tree,
            [Change {
                path: "u v".into(),
                letter: 'A',
                old: Side::None,
                new: blob(A)
            }]
        );
    }

    #[test]
    fn branches_of_both_kinds_without_the_one_that_names_another() {
        let l = |f: [&str; 8]| format!("{}\n", f.join("\0"));
        let out = [
            l([
                "refs/heads/feat/x",
                A,
                "*",
                "+",
                "",
                "refs/remotes/origin/feat/x",
                "9",
                "제목 | 글",
            ]),
            l(["refs/heads/-x", B, " ", "", "", "", "8", ""]),
            l([
                "refs/remotes/origin/HEAD",
                A,
                " ",
                "",
                "refs/remotes/origin/main",
                "",
                "7",
                "s",
            ]),
            l(["refs/remotes/origin/main", A, " ", "", "", "", "7", "s"]),
        ]
        .concat();
        let b = parse_branches(out.as_bytes(), false);
        let names: Vec<_> = b.iter().map(|b| (b.name.as_str(), b.remote)).collect();
        assert_eq!(
            names,
            [("feat/x", false), ("-x", false), ("origin/main", true)]
        );
        assert!(b[0].current && b[0].in_worktree && !b[1].current && !b[1].in_worktree);
        assert_eq!(b[0].upstream.as_deref(), Some("origin/feat/x"));
        assert_eq!((b[0].subject.as_str(), b[0].time), ("제목 | 글", 9));
        assert_eq!(
            parse_branches(&out.as_bytes()[..out.len() - 3], true).len(),
            2
        );
        assert!(parse_branches(b"", false).is_empty());
        assert_eq!(b[2].refname, b"refs/remotes/origin/main");
        // two names that look the same are still two
        let odd = |c: u8| {
            [
                b"refs/heads/",
                &[c][..],
                b"\0",
                A.as_bytes(),
                b"\0\0\0\0\0\0\n",
            ]
            .concat()
        };
        let b = parse_branches(&[odd(0xfe), odd(0xff)].concat(), false);
        assert_eq!(b[0].name, b[1].name);
        assert_eq!(b[1].refname, b"refs/heads/\xff");
    }

    #[test]
    fn a_parent_is_named_in_the_head_of_a_commit() {
        let root = format!("tree {A}\nauthor a <b> 1 +0000\n\nparent {B}\n");
        assert!(!has_parent(root.as_bytes()));
        assert!(has_parent(format!("tree {A}\nparent {B}\n\n").as_bytes()));
        assert!(!has_parent(b""));
    }

    #[test]
    fn a_stash_with_and_without_untracked_files() {
        let three = format!("{A} {B} {C}");
        let two = format!("{A} {B}");
        let out = lines(&[
            &["stash@{0}", C, &three, "5", "On main: 메시지"],
            &["stash@{1}", B, &two, "4", "WIP"],
        ]);
        let s = parse_stashes(&out, false);
        assert_eq!(
            (s[0].base.clone(), s[0].untracked.clone()),
            (oid(A), Some(oid(C)))
        );
        assert_eq!(
            (s[1].place.as_str(), s[1].untracked.clone()),
            ("stash@{1}", None)
        );
        assert_eq!(s[0].message, "On main: 메시지");
    }
}
