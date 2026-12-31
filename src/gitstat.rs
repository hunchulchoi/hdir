//! Git status badges for the panels (local folders only): the command is
//! built and its `-z` output parsed by pure functions; running it is one
//! small step with a timeout. See [`crate::fetcher`] for how the answer
//! reaches the screen.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::fetcher::{Fetched, Provider};
use crate::gitcloud::{self, Ask, Budget, Halt};

/// How long one git process may take before it is killed.
pub const TIMEOUT: Duration = Duration::from_secs(2);

/// The most output of git that is read; the rest is cut (the ignored
/// entries come last).
pub const OUTPUT_CAP: usize = 8 * 1024 * 1024;

/// After a git process timed out for a folder or repository, it is left
/// alone this long.
pub const BACKOFF: Duration = Duration::from_secs(60);

/// The same after an answer whose end did not come: that was quick, and is
/// likely to go well the next time.
pub const BACKOFF_NO_END: Duration = Duration::from_secs(5);

/// How long where a folder is (in which work tree, or in none) is believed.
/// Whether its settings are safe is not kept at all: they are read again
/// for every status.
pub const VERDICT_TTL: Duration = Duration::from_secs(30);

/// What git says about one entry of a folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Badge {
    /// Changed in the work tree (not yet staged).
    Modified,
    /// Changes staged in the index.
    Staged,
    /// Renamed or copied (staged).
    Renamed,
    Untracked,
    /// Unmerged paths.
    Conflicted,
    Ignored,
    /// A folder with changes inside.
    Contains,
}

impl Badge {
    /// The one character shown in the row.
    pub fn marker(self) -> char {
        match self {
            Badge::Modified => 'M',
            Badge::Staged => '+',
            Badge::Renamed => 'R',
            Badge::Untracked => '?',
            Badge::Conflicted => '!',
            Badge::Ignored => '·',
            Badge::Contains => '●',
        }
    }
}

/// Arguments of the probe: is `dir` in a work tree, and where in it.
pub fn probe_args(dir: &Path) -> Vec<OsString> {
    let mut a = base_args(dir);
    a.extend(
        [
            "rev-parse",
            "--is-inside-work-tree",
            "--show-prefix",
            "--show-toplevel",
            // last: see [`parse_probe`]
            "--absolute-git-dir",
        ]
        .map(OsString::from),
    );
    a
}

/// Arguments that list every configuration key with the scope it comes
/// from (includes followed: the keys they pull in are listed too).
pub fn config_args(dir: &Path) -> Vec<OsString> {
    let mut a = plain_args(dir);
    a.extend(["config", "--show-scope", "--name-only", "--list"].map(OsString::from));
    a
}

/// What a repository's own configuration may hold for it to be browsed:
/// keys that are inert for `git status`. Anything else (a filter driver,
/// a promisor remote, `core.sshCommand`, `lfs.*`, `include*`, `diff.*`,
/// `protocol.*`, `extensions.*`, ...) is refused: naming the harmful keys
/// one by one would never be complete.
fn key_is_inert(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    let (section, rest) = key.split_once('.').unwrap_or((&key, ""));
    // `section.subsection.variable` (the subsection may hold dots) or
    // `section.variable`
    let (sub, var) = match rest.rsplit_once('.') {
        Some((sub, var)) => (Some(sub), var),
        None => (None, rest),
    };
    match (section, sub, var) {
        ("core", None, v) => matches!(
            v,
            "repositoryformatversion"
                | "filemode"
                | "bare"
                | "logallrefupdates"
                | "ignorecase"
                | "precomposeunicode"
                | "symlinks"
                | "autocrlf"
                | "eol"
                | "safecrlf"
                // how git shows a path, a hash or a blank: what is read here
                // has `-z`, whole hashes, and no diff
                | "quotepath"
                | "abbrev"
                | "whitespace"
                // [`base_args`] sets it to none
                | "hookspath"
        ),
        // (`gh-*`: the GitHub CLI, `vscode-*` and `base`: editors and tools)
        ("remote", Some(_), v) => matches!(v, "url" | "fetch" | "pushurl" | "gh-resolved"),
        ("branch", Some(_), v) => matches!(
            v,
            "remote"
                | "merge"
                | "rebase"
                | "pushremote"
                | "description"
                | "base"
                | "gh-merge-base"
                | "vscode-merge-base"
        ),
        ("submodule", Some(_), v) => matches!(v, "url" | "active"),
        // (the key is a name, a file or `key::…`, never a command)
        ("user", None, v) => matches!(v, "name" | "email" | "signingkey"),
        ("init", None, v) => v == "defaultbranch",
        ("pull", None, v) => v == "rebase",
        ("push", None, v) => matches!(v, "default" | "autosetupremote"),
        ("fetch", None, v) => v == "prune",
        ("commit" | "tag", None, v) => v == "gpgsign",
        // which kind, and whom to trust. (`gpg.program`, `gpg.*.program` and
        // `gpg.ssh.defaultKeyCommand` are what runs)
        ("gpg", None, v) => v == "format",
        ("gpg", Some("ssh"), v) => v == "allowedsignersfile",
        ("extensions", None, v) => matches!(v, "worktreeconfig" | "objectformat"),
        // (untracked files are named on the command line; the porcelain forms
        // that are read do not know the others, but for a `# stash` line that
        // the Git pane skips)
        ("status", None, v) => matches!(
            v,
            "showuntrackedfiles"
                | "relativepaths"
                | "short"
                | "branch"
                | "showstash"
                | "aheadbehind"
        ),
        ("gui", _, _) | ("color", _, _) => true,
        _ => false,
    }
}

/// Whether the repository's own configuration (local, worktree, or any
/// file it includes) is safe to browse: every key of it is
/// [inert](key_is_inert). `out` is the output of [`config_args`]. The
/// user's global and system settings do not count: they are the user's own.
pub fn config_is_inert(out: &[u8]) -> bool {
    refused_keys(out).is_empty()
}

/// May a repository be browsed with `key`, set in `scope`?
fn is_known(scope: &str, key: &str) -> bool {
    match scope {
        "system" | "global" => true,
        "local" | "worktree" => key_is_inert(key),
        // Apple's git says this of the settings file it comes with
        // (`credential.helper`, `init.defaultBranch`). As the origin is not
        // told, only keys `status` has no use for: it never asks for
        // credentials
        "unknown" => key_is_inert(key) || key.eq_ignore_ascii_case("credential.helper"),
        _ => false,
    }
}

/// A line of the settings, as git has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setting {
    pub scope: Vec<u8>,
    pub key: Vec<u8>,
    /// `None`: the key alone, which is not the same as an empty value.
    pub value: Option<Vec<u8>>,
}

/// [`config_args`] with the values.
pub fn settings_args(dir: &Path) -> Vec<OsString> {
    let mut a = plain_args(dir);
    a.extend(["config", "--show-scope", "-z", "--list"].map(OsString::from));
    a
}

/// Arguments that tell the path in `user.signingKey`, as git understands it.
pub fn signing_key_args(dir: &Path) -> Vec<OsString> {
    let mut a = plain_args(dir);
    a.extend(["config", "--type=path", "--get", "user.signingKey"].map(OsString::from));
    a
}

/// Arguments that tell where git looks for hooks, from `dir`. (Not with
/// [`base_args`], which name another place.)
pub fn hooks_args(dir: &Path) -> Vec<OsString> {
    let mut a = plain_args(dir);
    a.extend(["rev-parse", "--git-path", "hooks"].map(OsString::from));
    a
}

/// The settings in the output of [`settings_args`] that are not known to be
/// inert (see [`config_is_inert`]), in git's order.
pub fn refused_settings(out: &[u8]) -> Vec<Setting> {
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    let mut all = settings(out);
    all.retain(|s| !is_known(&text(&s.scope), &text(&s.key)));
    all
}

/// All of the output of [`settings_args`].
pub fn settings(out: &[u8]) -> Vec<Setting> {
    let whole = out.strip_suffix(b"\0").unwrap_or(out);
    if whole.is_empty() {
        return Vec::new();
    }
    let parts: Vec<&[u8]> = whole.split(|b| *b == 0).collect();
    let pairs = parts.chunks(2).map(|pair| {
        // (one left over is a key without a scope: not known)
        let (scope, line) = match pair {
            [scope, line] => (*scope, *line),
            _ => (&b""[..], pair[0]),
        };
        let end = line.iter().position(|b| *b == b'\n');
        Setting {
            scope: scope.to_vec(),
            key: line[..end.unwrap_or(line.len())].to_vec(),
            value: end.map(|end| line[end + 1..].to_vec()),
        }
    });
    pairs.collect()
}

/// The keys (see [`config_is_inert`]) that are not known to be inert, each
/// once; a line that is not understood stands for itself.
pub fn refused_keys(out: &[u8]) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for l in String::from_utf8_lossy(out)
        .lines()
        .filter(|l| !l.is_empty())
    {
        let known = l
            .split_once('\t')
            .is_some_and(|(scope, key)| is_known(scope, key));
        let key = l.split_once('\t').map_or(l, |(_, key)| key);
        if !known && !found.iter().any(|f| f == key) {
            found.push(key.to_string());
        }
    }
    found
}

/// Arguments that list the filter drivers defined anywhere, with their scope.
pub fn filters_args(dir: &Path) -> Vec<OsString> {
    let mut a = plain_args(dir);
    a.extend(
        [
            "config",
            "--show-scope",
            "--name-only",
            "--get-regexp",
            "^filter\\.",
        ]
        .map(OsString::from),
    );
    a
}

/// The names of the filter drivers in the output of [`filters_args`]:
/// `filter.<name>.<key>` where the name is what lies between the first and
/// the last dot. `None` when a line is not understood or a name could not
/// be passed on the command line.
pub fn parse_filter_names(out: &[u8]) -> Option<Vec<String>> {
    let mut names = Vec::new();
    // (one that is not UTF-8 would be switched off under another name)
    for line in std::str::from_utf8(out).ok()?.lines() {
        if line.is_empty() {
            continue;
        }
        let (_scope, key) = line.split_once('\t')?;
        let rest = key.strip_prefix("filter.")?;
        let (name, _var) = rest.rsplit_once('.')?;
        // `-c name=value` splits at the first `=`
        if name.is_empty() || name.contains(['=', '\n', '\r', '\0']) {
            return None;
        }
        if !names.iter().any(|n| n == name) {
            names.push(name.to_string());
        }
    }
    names.sort();
    Some(names)
}

/// What switches the filter drivers `names` off for one git command: with
/// nothing to run, the clean and smudge steps (and `status`, which looks at
/// the content of a file whose stat data changed) run no program, whatever
/// the repository's attributes say.
pub fn neutralize_args(names: &[String]) -> Vec<OsString> {
    let mut a = Vec::new();
    for n in names {
        for setting in ["clean=", "smudge=", "process=", "required=false"] {
            a.push(OsString::from("-c"));
            a.push(OsString::from(format!("filter.{n}.{setting}")));
        }
    }
    a
}

/// Arguments of the status of `dir` and what is below it, with the filter
/// drivers `filters` (see [`parse_filter_names`]) switched off, without the
/// files `left_out` (paths below `dir`).
pub fn status_args(dir: &Path, filters: &[String], left_out: &[OsString]) -> Vec<OsString> {
    let mut a = base_args(dir);
    a.extend(neutralize_args(filters));
    // rename detection reads old blobs: with a missing one a promisor
    // remote would be asked for it
    a.extend(["-c", "status.renames=false"].map(OsString::from));
    a.extend(
        [
            "status",
            "--porcelain=v1",
            "-z",
            "--branch",
            // whatever `status.showUntrackedFiles` says: with `no` git
            // refuses the next one, with `all` it lists a new folder file
            // by file
            "--untracked-files=normal",
            "--ignored=matching",
            // a submodule has a config of its own, and its status would run
            // the filters in it
            "--ignore-submodules=all",
            "--no-renames",
            "--",
            ".",
        ]
        .map(OsString::from),
    );
    a.extend(left_out.iter().map(|p| gitcloud::left_out_arg(p)));
    a
}

/// Arguments that list the tracked files below `dir`; none of them is read.
pub fn files_args(dir: &Path, filters: &[String]) -> Vec<OsString> {
    let mut a = base_args(dir);
    a.extend(neutralize_args(filters));
    a.extend(["ls-files", "-z", "--", "."].map(OsString::from));
    a
}

/// `-C dir` first. The folder is one argument (no shell reads it). Run with
/// settings that make `git status` (and the probe) start nothing a
/// repository's config could name: no fsmonitor, no protocol allowed (a
/// lazy fetch of a missing object would use one), no hooks folder (git for
/// Windows knows `/dev/null` too), no index writes; and with every object as
/// it is stored (`refs/replace` would put another in its place). Hooks named
/// in the settings (`hook.<name>.command`, git 2.54) are not switched off by this:
/// `hook.*` is no [inert](key_is_inert) key.
pub(crate) fn base_args(dir: &Path) -> Vec<OsString> {
    let mut a: Vec<OsString> = [
        "-c",
        "core.fsmonitor=false",
        "-c",
        "protocol.allow=never",
        "-c",
        "core.hooksPath=/dev/null",
        "--no-replace-objects",
        "--no-optional-locks",
        "-C",
    ]
    .map(OsString::from)
    .into();
    a.push(dir.as_os_str().to_owned());
    a
}

/// `-C dir` only: no `-c` (it would show in the config listing as a
/// setting of scope `command`).
fn plain_args(dir: &Path) -> Vec<OsString> {
    let mut a: Vec<OsString> = ["--no-optional-locks", "-C"].map(OsString::from).into();
    a.push(dir.as_os_str().to_owned());
    a
}

/// Where a folder is in its work tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    /// The folder inside the work tree (`""` at the top, else `sub/dir/`).
    pub prefix: String,
    /// The top of the work tree.
    pub root: PathBuf,
    /// Git's own folder of this work tree.
    pub git_dir: Option<PathBuf>,
}

/// The answer of the probe, or `None` when the folder is not in a work tree.
pub fn parse_probe(out: &[u8]) -> Option<Probe> {
    let mut parts = out.splitn(3, |b| *b == b'\n');
    if parts.next()? != b"true" {
        return None;
    }
    let prefix = String::from_utf8_lossy(parts.next()?).into_owned();
    let mut rest = parts.next()?;
    while let Some(shorter) = rest.strip_suffix(b"\n") {
        rest = shorter;
    }
    let lines: Vec<&[u8]> = rest.split(|b| *b == b'\n').collect();
    let (root, git_dir) = match lines[..] {
        [top, own] => (top, Some(own)),
        _ => (top_of(rest), None),
    };
    let git_dir = git_dir
        .map(|d| PathBuf::from(crate::platform::os_from_bytes(d.to_vec())))
        .filter(|d| d.is_absolute());
    (!root.is_empty()).then(|| Probe {
        prefix,
        root: PathBuf::from(String::from_utf8_lossy(root).into_owned()),
        git_dir,
    })
}

/// The top of the work tree in the last lines of a probe where a path has a
/// line break of its own, so that they cannot be told apart by line: what the
/// folder of git, which follows, begins with. All of it where that is not so.
fn top_of(rest: &[u8]) -> &[u8] {
    (1..rest.len())
        .find(|&i| rest[i] == b'\n' && rest[i + 1..].starts_with(&rest[..i]))
        .map_or(rest, |i| &rest[..i])
}

/// What `git status --porcelain=v1 -z --branch` said.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub branch: Option<String>,
    /// HEAD is on a commit, not on a branch.
    pub detached: bool,
    /// Entry name (in the folder asked about) to its badge.
    pub badges: HashMap<OsString, Badge>,
    pub counts: Counts,
}

/// What the title of a panel counts: files of the folder asked about and
/// below, and commits of the branch.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    pub ahead: u32,
    pub behind: u32,
    pub staged: u32,
    pub changed: u32,
    pub untracked: u32,
    pub conflicts: u32,
}

impl Counts {
    /// Count one entry of status `xy`; a file staged and changed again is
    /// both.
    fn add(&mut self, x: u8, y: u8) {
        match classify(x, y) {
            None | Some(Badge::Ignored) => {}
            Some(Badge::Untracked) => self.untracked += 1,
            Some(Badge::Conflicted) => self.conflicts += 1,
            _ => {
                self.staged += u32::from(x != b' ');
                self.changed += u32::from(y != b' ');
            }
        }
    }
}

/// `[ahead 2, behind 1]` at the end of a `## ` header (`[gone]` counts
/// nothing).
fn read_upstream(head: &[u8], counts: &mut Counts) {
    let head = String::from_utf8_lossy(head);
    // (no branch name holds a space)
    let Some((_, inside)) = head
        .strip_suffix(']')
        .and_then(|head| head.rsplit_once(" ["))
    else {
        return;
    };
    for part in inside.split(", ") {
        match part.split_once(' ') {
            Some(("ahead", n)) => counts.ahead = n.parse().unwrap_or(0),
            Some(("behind", n)) => counts.behind = n.parse().unwrap_or(0),
            _ => {}
        }
    }
}

/// The operation under way in the work tree of `git_dir`, by the files git
/// leaves there.
pub fn operation(git_dir: &Path) -> Option<&'static str> {
    let there = |file: &str| git_dir.join(file).symlink_metadata().is_ok();
    // a rebase that stopped may leave the files of a merge or a pick too
    let stopped = [
        ("rebase-merge", "rebase"),
        ("rebase-apply/applying", "am"),
        ("rebase-apply", "rebase"),
        ("MERGE_HEAD", "merge"),
        ("CHERRY_PICK_HEAD", "cherry-pick"),
        ("REVERT_HEAD", "revert"),
    ]
    .into_iter()
    .find(|(file, _)| there(file));
    if let Some((_, name)) = stopped {
        return Some(name);
    }
    // between two picks of a series (after a commit of the user's own)
    if there("sequencer") {
        let todo = read_start(&git_dir.join("sequencer/todo")).unwrap_or_default();
        return Some(match todo.split_whitespace().next() {
            Some("pick" | "p") => "cherry-pick",
            Some("revert") => "revert",
            _ => "sequencer",
        });
    }
    there("BISECT_LOG").then_some("bisect")
}

/// The first bytes of the regular file at `path`. A pipe in its place is not
/// waited for, and what was opened is what is looked at.
fn read_start(path: &Path) -> Option<String> {
    use std::io::Read;
    let mut open = std::fs::OpenOptions::new();
    open.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut open, libc::O_NONBLOCK);
    let file = open.open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(128).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// The first letters of the commit that `HEAD` in `git_dir` is detached on.
fn detached_sha(git_dir: &Path) -> Option<String> {
    let text = read_start(&git_dir.join("HEAD"))?;
    let sha = text.trim_end();
    (sha.len() >= 40 && sha.bytes().all(|b| b.is_ascii_hexdigit())).then(|| sha[..7].to_string())
}

/// The pieces of the title's git part, the most important first: `head` (the
/// branch), the operation, then the counts that are not zero.
pub fn title_pieces(head: &str, operation: Option<&str>, counts: &Counts) -> Vec<String> {
    let mut pieces = vec![head.to_string()];
    pieces.extend(operation.map(str::to_string));
    let marked = [
        ('⇡', counts.ahead),
        ('⇣', counts.behind),
        ('+', counts.staged),
        ('!', counts.changed),
        ('?', counts.untracked),
        ('~', counts.conflicts),
    ];
    let there = marked.into_iter().filter(|(_, n)| *n > 0);
    pieces.extend(there.map(|(mark, n)| format!("{mark}{n}")));
    pieces
}

/// [`title_pieces`] of what status said, with what the folder of git adds.
fn pieces_of(status: &Status, git_dir: Option<&Path>) -> Vec<String> {
    let Some(branch) = &status.branch else {
        return Vec::new();
    };
    let sha = git_dir.filter(|_| status.detached).and_then(detached_sha);
    let head = sha.map_or_else(|| branch.clone(), |sha| format!("@{sha}"));
    title_pieces(&head, git_dir.and_then(operation), &status.counts)
}

/// Read the `-z` output for a folder at `prefix` (see [`parse_probe`]).
pub fn parse_status(out: &[u8], prefix: &str) -> Status {
    let mut st = Status::default();
    let mut records = out.split(|b| *b == 0);
    while let Some(r) = records.next() {
        if let Some(head) = r.strip_prefix(b"## ") {
            st.branch = parse_branch(head);
            st.detached = head == b"HEAD (no branch)";
            read_upstream(head, &mut st.counts);
            continue;
        }
        if r.len() < 4 || r[2] != b' ' {
            continue;
        }
        let (x, y) = (r[0], r[1]);
        // a rename or copy is followed by the path it came from
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            records.next();
        }
        // (every record: git was asked about this folder and below only)
        st.counts.add(x, y);
        let Some(rest) = r[3..].strip_prefix(prefix.as_bytes()) else {
            continue;
        };
        let (name, deeper) = match rest.iter().position(|b| *b == b'/') {
            Some(i) => (&rest[..i], i + 1 < rest.len()),
            None => (rest, false),
        };
        let Some(badge) = classify(x, y) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let key = crate::platform::os_from_bytes(name.to_vec());
        if deeper {
            if badge != Badge::Ignored {
                st.badges.insert(key, Badge::Contains);
            }
        } else {
            st.badges.insert(key, badge);
        }
    }
    st
}

fn classify(x: u8, y: u8) -> Option<Badge> {
    Some(match (x, y) {
        (b'?', b'?') => Badge::Untracked,
        (b'!', b'!') => Badge::Ignored,
        (b'U', _) | (_, b'U') | (b'A', b'A') | (b'D', b'D') => Badge::Conflicted,
        (_, b' ') if matches!(x, b'R' | b'C') => Badge::Renamed,
        (_, b' ') => Badge::Staged,
        _ => Badge::Modified,
    })
}

/// The branch of a `## ` header: `main...origin/main [ahead 1]`,
/// `HEAD (no branch)`, `No commits yet on main`.
fn parse_branch(head: &[u8]) -> Option<String> {
    let head = String::from_utf8_lossy(head);
    let head = head
        .strip_prefix("No commits yet on ")
        .or_else(|| head.strip_prefix("Initial commit on "))
        .unwrap_or(&head);
    let name = head.split("...").next()?.split(" (").next()?.trim();
    // `[ahead 1]` follows a branch without upstream only after a space
    let name = name.split(" [").next()?.trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// What a finished git process left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ran {
    /// The exit code (`None`: ended by a signal, or cut at the cap).
    pub code: Option<i32>,
    pub out: Vec<u8>,
    /// The output went past the cap and was cut (the process was ended).
    pub truncated: bool,
}

/// What a child reads is never downloaded for it (macOS): reading a file
/// that is away fails instead. Behind [`gitcloud`], which asks before.
#[cfg(target_os = "macos")]
pub(crate) mod no_downloads {
    use std::os::unix::process::CommandExt;

    // sys/resource.h
    const MATERIALIZE_DATALESS_FILES: libc::c_int = 3;
    const SCOPE_PROCESS: libc::c_int = 0;
    const OFF: libc::c_int = 1;
    unsafe extern "C" {
        fn setiopolicy_np(
            iotype: libc::c_int,
            scope: libc::c_int,
            policy: libc::c_int,
        ) -> libc::c_int;
    }

    pub fn in_child(cmd: &mut std::process::Command) {
        // SAFETY: between fork and exec only this thin wrapper of one system
        // call is made; it takes no lock and allocates nothing. A failure
        // changes nothing.
        unsafe {
            cmd.pre_exec(|| {
                setiopolicy_np(MATERIALIZE_DATALESS_FILES, SCOPE_PROCESS, OFF);
                Ok(())
            });
        }
    }
}

/// Run `program` and take its output; `None` when it cannot start or does
/// not finish within `timeout` (then it is ended). Output past `cap` is
/// cut and the process ended. Never waits unbounded: not for the exit
/// after a kill, not for a pipe a stray child still holds.
pub fn run_capture(
    program: &OsStr,
    args: &[OsString],
    timeout: Duration,
    cap: usize,
) -> Option<Ran> {
    run_capture_env(program, args, timeout, cap, &[]).ok()
}

/// [`run_capture`] with more environment variables for the process.
pub fn run_capture_env(
    program: &OsStr,
    args: &[OsString],
    timeout: Duration,
    cap: usize,
    envs: &[(OsString, OsString)],
) -> Result<Ran, RunError> {
    let done = run_until(program, args, (timeout, cap), envs, false, &|| false)?;
    Ok(Ran {
        code: done.code,
        out: done.out,
        truncated: done.truncated,
    })
}

/// What a process that ran to its end, or to the cap, left.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Done {
    /// See [`Ran::code`].
    pub code: Option<i32>,
    pub out: Vec<u8>,
    /// Over the limit (then there is no exit code).
    pub truncated: bool,
    /// The start of what it said on stderr, when that was asked for.
    pub err: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunError {
    /// There is no such program.
    Missing,
    NotStarted(String),
    TimedOut,
    /// It ended, but the end of its output did not come: a process that it
    /// left has the pipe, or the computer is very busy. What did come may
    /// not be all.
    NoEnd,
    /// `stop` said so.
    Stopped,
}

/// The most that is kept of stderr.
const ERR_CAP: usize = 64 * 1024;

/// Read `pipe` on a thread that nobody waits for: a pipe that a hung mount
/// or a stray child holds must not hold the worker.
fn chunks(mut pipe: impl std::io::Read + Send + 'static) -> std::sync::mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = vec![0u8; 64 * 1024];
        while let Ok(n) = pipe.read(&mut buf) {
            if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    rx
}

/// What would make git look at another repository than the one it is told,
/// or change what the paths of a command mean.
pub const LEAD_ELSEWHERE: [&str; 10] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_LITERAL_PATHSPECS",
    "GIT_GLOB_PATHSPECS",
    "GIT_NOGLOB_PATHSPECS",
    "GIT_ICASE_PATHSPECS",
];

/// [`run_capture_env`] with `limits` (the time and the output), given up
/// when `stop` says so, and telling why it did not work. `keep_err`: with
/// what it says on stderr.
pub fn run_until(
    program: &OsStr,
    args: &[OsString],
    (timeout, cap): (Duration, usize),
    envs: &[(OsString, OsString)],
    keep_err: bool,
    stopped: &dyn Fn() -> bool,
) -> Result<Done, RunError> {
    run_with_grace(
        program,
        args,
        (timeout, cap),
        envs,
        keep_err,
        stopped,
        GRACE,
    )
}

/// [`run_until`]; `grace`: how long the end of the output may come after the
/// end of the process.
fn run_with_grace(
    program: &OsStr,
    args: &[OsString],
    (timeout, cap): (Duration, usize),
    envs: &[(OsString, OsString)],
    keep_err: bool,
    stopped: &dyn Fn() -> bool,
    grace: Duration,
) -> Result<Done, RunError> {
    use std::process::{Command, Stdio};
    use std::sync::mpsc::RecvTimeoutError;
    if stopped() {
        return Err(RunError::Stopped);
    }
    let mut cmd = Command::new(program);
    cmd.args(args)
        .envs(envs.iter().map(|(k, v)| (k, v)))
        .env("GIT_OPTIONAL_LOCKS", "0")
        // a missing object is an error, not a fetch from a remote
        .env("GIT_NO_LAZY_FETCH", "1")
        // the same for a git that does not know the line above: no protocol
        // at all, also when the user's settings allow one by its name
        .env("GIT_ALLOW_PROTOCOL", "")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(if keep_err {
            Stdio::piped()
        } else {
            Stdio::null()
        });
    for name in LEAD_ELSEWHERE {
        cmd.env_remove(name);
    }
    // its own process group: ending it ends what it started, and the
    // terminal's signals do not reach it (see `preview_hook::kill_live`)
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    #[cfg(target_os = "macos")]
    no_downloads::in_child(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => RunError::Missing,
        _ => RunError::NotStarted(e.to_string()),
    })?;
    // what it starts goes with it (unix: the group)
    #[cfg(windows)]
    let job = crate::preview_hook::contain_running(&child);
    let pid = child.id();
    crate::preview_hook::register_live(pid);
    let _live = crate::preview_hook::Live(pid);
    let rx = chunks(child.stdout.take().expect("stdout is piped"));
    let errors = child.stderr.take().map(chunks);
    let mut err = Vec::new();
    let end = Instant::now() + timeout;
    let mut out = Vec::new();
    let (mut code, mut exited, mut eof, mut truncated) = (None, None::<Instant>, false, false);
    loop {
        if exited.is_none() {
            match child.try_wait() {
                Ok(Some(st)) => {
                    code = st.code();
                    exited = Some(Instant::now());
                }
                Ok(None) => {}
                Err(e) => {
                    stop(&mut child);
                    return Err(RunError::NotStarted(e.to_string()));
                }
            }
        }
        // (read all the time, though little is kept: a full pipe would hold
        // the process)
        for chunk in errors.iter().flat_map(|e| e.try_iter()) {
            let room = ERR_CAP.saturating_sub(err.len());
            err.extend_from_slice(&chunk[..chunk.len().min(room)]);
        }
        let mut idle = false;
        match rx.recv_timeout(Duration::from_millis(5)) {
            Ok(chunk) => {
                let room = cap.saturating_sub(out.len());
                truncated = chunk.len() > room;
                out.extend_from_slice(&chunk[..chunk.len().min(room)]);
            }
            Err(RecvTimeoutError::Timeout) => idle = true,
            Err(RecvTimeoutError::Disconnected) => eof = true,
        }
        let now = Instant::now();
        if truncated {
            stop(&mut child);
            code = None;
            break;
        }
        if stopped() {
            stop(&mut child);
            return Err(RunError::Stopped);
        }
        match exited {
            Some(_) if eof => break,
            Some(at) if gave_up(now, at, end, idle, grace) => {
                // a stray child still holds the pipe: end it
                crate::preview_hook::kill_pids(&[pid]);
                return Err(RunError::NoEnd);
            }
            None if now >= end => {
                stop(&mut child);
                return Err(RunError::TimedOut);
            }
            _ => {}
        }
    }
    let end = (Instant::now() + SHORT_GRACE).min(end);
    while let Some(errors) = &errors {
        let left = end.saturating_duration_since(Instant::now());
        let Ok(chunk) = errors.recv_timeout(left) else {
            break;
        };
        let room = ERR_CAP.saturating_sub(err.len());
        err.extend_from_slice(&chunk[..chunk.len().min(room)]);
    }
    #[cfg(windows)]
    if let Some(job) = job {
        job.release();
    }
    Ok(Done {
        code,
        out,
        truncated,
        err,
    })
}

/// How long the end of the output is waited for after the process itself is
/// gone, within its time. On a busy computer the thread that reads it comes
/// late, and a child started at the same moment can hold the pipe a while;
/// what git leaves running (a monitor of the files) may hold it for ever.
const GRACE: Duration = Duration::from_secs(5);

/// The same where the answer is there: for what it says of errors, and for
/// one that goes on writing.
const SHORT_GRACE: Duration = Duration::from_secs(1);

/// Is the end of the output waited for no more, of a process gone since
/// `exited`? `end`: when all the time given is over. What has arrived is
/// read first (`idle`: nothing came just now), but a child that goes on
/// writing does not hold the answer for ever.
fn gave_up(now: Instant, exited: Instant, end: Instant, idle: bool, grace: Duration) -> bool {
    let over = (exited + grace).min(end);
    now >= over && (idle || now >= over + SHORT_GRACE)
}

/// End the process (and its group) and wait for it a little: a process stuck
/// in the kernel on a hung mount is given up on, not waited for.
fn stop(child: &mut std::process::Child) {
    crate::preview_hook::kill_pids(&[child.id()]);
    let _ = child.kill();
    let end = Instant::now() + Duration::from_millis(200);
    while Instant::now() < end {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Run git with `args` (see [`system_runner`]).
pub type Runner = Arc<dyn Fn(&[OsString]) -> Result<Ran, RunError> + Send + Sync>;

/// The real thing: the `git` found on the PATH.
pub fn system_runner() -> Runner {
    system_runner_env(TIMEOUT, Vec::new())
}

/// [`system_runner`] with this much time for git, and more environment
/// variables.
fn system_runner_env(timeout: Duration, envs: Vec<(OsString, OsString)>) -> Runner {
    Arc::new(move |args| {
        let git = git_program().ok_or(RunError::Missing)?;
        run_capture_env(git.as_os_str(), args, timeout, OUTPUT_CAP, &envs)
    })
}

/// `name` (plus each of `exts`) in the absolute folders of `path`; a
/// relative folder (the current one) is never searched.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn find_in_path(name: &str, path: &OsStr, exts: &[&str]) -> Option<PathBuf> {
    std::env::split_paths(path)
        .filter(|d| d.is_absolute())
        .find_map(|d| {
            exts.iter()
                .map(|e| d.join(format!("{name}{e}")))
                .find(|p| p.is_file())
        })
}

/// What to start: on Windows the git found by searching the PATH (the
/// current folder is not on it), elsewhere the name for the OS to resolve.
pub(crate) fn git_program() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        find_in_path("git", &std::env::var_os("PATH")?, &[".exe", ".cmd"])
    }
    #[cfg(not(windows))]
    {
        Some(PathBuf::from("git"))
    }
}

/// What is known of the files git would read for a folder.
#[derive(Debug, Clone)]
enum Files {
    /// No provider syncs the folder: nothing is asked.
    Plain,
    /// All there but these.
    Away(Vec<OsString>),
    Halt(Halt),
}

#[derive(Default)]
struct State {
    /// Where each folder is; `None`: in no work tree.
    probes: HashMap<PathBuf, (Instant, Option<Probe>)>,
    files: HashMap<PathBuf, (Instant, Files)>,
    /// A folder or repository root left alone until then.
    backoff: HashMap<PathBuf, Instant>,
    /// The last good answer per folder.
    last: HashMap<PathBuf, Fetched<Badge>>,
}

/// Asks git for the badges of folders, with what it learns kept.
pub struct Git {
    runner: Runner,
    clock: Arc<dyn Fn() -> Instant + Send + Sync>,
    cloud: Option<Ask>,
    state: Mutex<State>,
}

impl State {
    fn rests(&self, place: &Path, now: Instant) -> bool {
        self.backoff.get(place).is_some_and(|until| *until > now)
    }

    /// Leave a repository, or a folder nothing is known of, alone.
    fn rest(&mut self, place: PathBuf, now: Instant, why: &RunError) {
        let time = match why {
            RunError::NoEnd => BACKOFF_NO_END,
            _ => BACKOFF,
        };
        self.backoff.insert(place, now + time);
    }
}

/// An answer to read (it may be cut); git's own failure is an error too.
fn answered(ran: Result<Ran, RunError>) -> Result<Ran, RunError> {
    let r = ran?;
    if r.code == Some(0) || r.truncated {
        return Ok(r);
    }
    Err(RunError::NotStarted(String::new()))
}

/// What the badges leave out: files that are not downloaded, or whatever
/// came after the most that is read.
fn note(left_out: usize, cut: bool) -> Option<String> {
    let cut = cut.then(|| crate::i18n::t("변경이 많아 일부만", "too many changes, some shown"));
    let parts = [gitcloud::left_out_note(left_out), cut.map(Into::into)];
    let parts: Vec<String> = parts.into_iter().flatten().collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

impl Git {
    pub fn new(runner: Runner, clock: Arc<dyn Fn() -> Instant + Send + Sync>) -> Git {
        Git {
            runner,
            clock,
            cloud: None,
            state: Mutex::new(State::default()),
        }
    }

    pub fn system() -> Git {
        Git::new(system_runner(), Arc::new(Instant::now)).with_cloud(Ask::on(crate::cloud::here()))
    }

    /// Ask about files that are not downloaded before git reads them.
    pub fn with_cloud(mut self, cloud: Option<Ask>) -> Git {
        self.cloud = cloud;
        self
    }

    /// The badges of `dir`.
    ///
    /// Browsing must not run a repository's code. `git status` can run
    /// programs the repository names: the clean filter of a file whose stat
    /// data differs (`.gitattributes`, wherever it is, is the repository's),
    /// the ssh command or upload-pack of a promisor remote asked for a
    /// missing object (rename detection reads old blobs), the filters of a
    /// submodule, an fsmonitor. Naming the harmful keys one by one is
    /// whack-a-mole, so the repository's own config (local, worktree, and
    /// what it includes) is checked against an allowlist: it may only hold
    /// keys that are inert for `status` ([`key_is_inert`]: `core.*` basics,
    /// `remote.*.url`, `branch.*.remote`, `user.*`, ...); any other key, or a
    /// config that cannot be read, means no badges.
    ///
    /// The filter drivers of the user (global and system config: git-lfs) are
    /// run by `status` too, for files the repository's attributes route to
    /// them, and attributes can come from many places (untracked files below,
    /// symlinked folders, a common dir). Looking for the files is a hunt
    /// that loses; instead every filter name found is switched off for the
    /// command (`-c filter.<name>.clean=` ...), so no filter runs for this
    /// read-only status, git-lfs repositories included.
    ///
    /// On top of that, status runs with `--ignore-submodules=all`,
    /// `--no-renames` (and `status.renames=false`), `core.fsmonitor=false`,
    /// `protocol.allow=never`, `core.hooksPath=/dev/null`,
    /// `GIT_NO_LAZY_FETCH=1` and an empty `GIT_ALLOW_PROTOCOL`.
    ///
    /// That check and the list of filter names are made anew for every
    /// status, as the settings can change at any time (included files and
    /// `config.worktree` among them). What is written after they are read
    /// and before `git status` reads it for itself is not seen.
    ///
    /// A git that answers late keeps the last good answer on screen and is
    /// left alone for [`BACKOFF`].
    pub fn fetch(&self, dir: &Path) -> Fetched<Badge> {
        self.fetch_until(dir, &|| false)
    }

    /// [`Git::fetch`], given up when `stop` says so.
    ///
    /// In a cloud folder the files git would read are asked about first (see
    /// [`gitcloud`]): a few that are not downloaded are left out, otherwise
    /// status is not run and the panel says why. When too many are to be
    /// asked it is not run either: missing badges are a nuisance, a download
    /// of gigabytes for looking at a folder is worse.
    pub fn fetch_until(&self, dir: &Path, stop: &dyn Fn() -> bool) -> Fetched<Badge> {
        let now = (self.clock)();
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.rests(dir, now) {
            return Self::stale(&st, dir);
        }
        let mut budget = Budget {
            left: gitcloud::MAX_ASKED,
            end: now + gitcloud::MAX_TIME,
            clock: &*self.clock,
            stop,
        };
        let known = st.files.get(dir);
        let known = known.filter(|(at, _)| now.duration_since(*at) < FILES_TTL);
        let mut files = known.map(|(_, f)| f.clone());
        if files.is_none() {
            // before the first question: that reads `.git` as well
            files = match &self.cloud {
                Some(ask) => match gitcloud::in_cloud(dir, ask) {
                    Ok(true) => {
                        // git goes by the real folder, a panel by a link to it
                        let real = crate::cloud::resolved(dir);
                        let halt = gitcloud::check_repository(&real, ask, &mut budget).err();
                        halt.map(Files::Halt)
                    }
                    Ok(false) => Some(Files::Plain),
                    Err(why) => Some(Files::Halt(why)),
                },
                None => Some(Files::Plain),
            };
            if let Some(f) = &files {
                Self::remember(&mut st, dir, now, f);
            }
        }
        if let Some(Files::Halt(why)) = files {
            return Self::halted(why);
        }
        if stop() {
            return Self::halted(Halt::Stopped);
        }
        let probe = match st.probes.get(dir) {
            Some((at, p)) if now.duration_since(*at) < VERDICT_TTL => p.clone(),
            _ => match self.probe(dir) {
                Ok(p) => {
                    st.probes.insert(dir.to_path_buf(), (now, p.clone()));
                    p
                }
                Err(why) => {
                    st.rest(dir.to_path_buf(), now, &why);
                    return Self::stale(&st, dir);
                }
            },
        };
        let Some(probe) = probe else {
            st.last.remove(dir);
            return Fetched::inactive();
        };
        // (another folder of it may have been asked about)
        if let Some(until) = st.backoff.get(&probe.root).copied()
            && until > now
        {
            // the folder rests along with it, or it would be asked where it
            // is again and again
            st.backoff.insert(dir.to_path_buf(), until);
            return Self::stale(&st, dir);
        }
        let mut filters = match self.judge(dir) {
            Ok(Some(names)) => names,
            Ok(None) => {
                st.last.remove(dir);
                return Fetched::inactive();
            }
            Err(why) => {
                st.rest(dir.to_path_buf(), now, &why);
                st.rest(probe.root, now, &why);
                return Self::stale(&st, dir);
            }
        };
        let files = match (files, &self.cloud) {
            (None, Some(_)) if stop() => Files::Halt(Halt::Stopped),
            (None, Some(ask)) => {
                let list = (self.runner)(&files_args(dir, &filters));
                let list = match answered(list) {
                    Ok(list) => list,
                    Err(why) => {
                        st.rest(probe.root, now, &why);
                        return Self::stale(&st, dir);
                    }
                };
                // (git had a limit of its own)
                budget.end = (self.clock)() + gitcloud::MAX_TIME;
                let files = if list.truncated {
                    Files::Halt(Halt::TooMany)
                } else {
                    let args = status_args(dir, &filters, &[]);
                    let taken = args.iter().map(|a| gitcloud::arg_units(a)).sum();
                    gitcloud::tracked_away(dir, &list.out, taken, ask, &mut budget)
                        .map_or_else(Files::Halt, Files::Away)
                };
                Self::remember(&mut st, dir, now, &files);
                if stop() {
                    return Self::halted(Halt::Stopped);
                }
                // that took a while: judge right before the status
                filters = match self.judge(dir) {
                    Ok(Some(names)) => names,
                    Ok(None) => {
                        st.last.remove(dir);
                        return Fetched::inactive();
                    }
                    Err(why) => {
                        st.rest(probe.root, now, &why);
                        return Self::stale(&st, dir);
                    }
                };
                files
            }
            (files, _) => files.unwrap_or(Files::Plain),
        };
        let left_out = match files {
            Files::Plain => Vec::new(),
            Files::Away(names) => names,
            Files::Halt(why) => return Self::halted(why),
        };
        if stop() {
            return Self::halted(Halt::Stopped);
        }
        // (the lock is held while git runs: one worker asks, nobody waits)
        let ran = (self.runner)(&status_args(dir, &filters, &left_out));
        let r = match answered(ran) {
            Ok(r) => r,
            Err(why) => {
                st.rest(probe.root, now, &why);
                return Self::stale(&st, dir);
            }
        };
        let mut out = r.out;
        if r.truncated {
            // only whole records
            out.truncate(out.iter().rposition(|b| *b == 0).map_or(0, |i| i + 1));
        }
        let parsed = parse_status(&out, &probe.prefix);
        let pieces = pieces_of(&parsed, probe.git_dir.as_deref());
        let fetched = Fetched {
            notes: parsed.badges.into_iter().collect(),
            complete: true,
            active: true,
            label: parsed.branch,
            pieces,
            note: note(left_out.len(), r.truncated),
        };
        if st.last.len() >= 64 {
            st.last.clear();
        }
        st.last.insert(dir.to_path_buf(), fetched.clone());
        fetched
    }

    fn remember(st: &mut State, dir: &Path, now: Instant, files: &Files) {
        if matches!(files, Files::Halt(Halt::Stopped)) {
            return;
        }
        if st.files.len() >= 64 {
            st.files.clear();
        }
        st.files.insert(dir.to_path_buf(), (now, files.clone()));
    }

    /// No status was run: no badges, and the panel says why.
    fn halted(why: Halt) -> Fetched<Badge> {
        Fetched {
            active: why != Halt::Stopped,
            note: gitcloud::halt_note(why),
            ..Fetched::inactive()
        }
    }

    /// The last good answer for `dir`, or no badges.
    fn stale(st: &State, dir: &Path) -> Fetched<Badge> {
        st.last.get(dir).cloned().unwrap_or_else(Fetched::inactive)
    }

    /// Where `dir` is, or `None` when it is in no work tree.
    fn probe(&self, dir: &Path) -> Result<Option<Probe>, RunError> {
        let probe = (self.runner)(&probe_args(dir))?;
        Ok(Some(probe)
            .filter(|p| p.code == Some(0))
            .and_then(|p| parse_probe(&p.out)))
    }

    /// Is it safe to ask git about `dir`, as its settings are now? The names
    /// of the user's filter drivers if so; `None` when the repository's own
    /// config has keys that are not known to be inert (or git could not be
    /// read).
    fn judge(&self, dir: &Path) -> Result<Option<Vec<String>>, RunError> {
        let cfg = (self.runner)(&config_args(dir))?;
        if cfg.code != Some(0) || !config_is_inert(&cfg.out) {
            return Ok(None);
        }
        // the user's own filters (global, system) are switched off for the
        // read: the allowlist has made sure there are none in the repository.
        // Listed after the check, so one that appears in between is on it
        let filters = (self.runner)(&filters_args(dir))?;
        Ok(match filters.code {
            // 1: no such key
            Some(1) => Some(Vec::new()),
            Some(0) => parse_filter_names(&filters.out),
            _ => None,
        })
    }
}

/// The badges of `dir`, with nothing remembered between calls.
pub fn fetch(dir: &Path, _names: &[OsString]) -> Fetched<Badge> {
    Git::system().fetch(dir)
}

/// How long it is believed which files are not downloaded: over a burst of
/// listings, not over a user's "free up space" and a reload.
pub const FILES_TTL: Duration = Duration::from_secs(5);

/// The provider for [`crate::fetcher::Fetcher`]: one [`Git`] for the whole
/// run, so the probe, the backoff and the last answers are kept.
pub fn provider() -> Provider<Badge> {
    provider_of(Git::system())
}

fn provider_of(git: Git) -> Provider<Badge> {
    Arc::new(move |dir, _, stop| git.fetch_until(dir, stop))
}

/// The real git for tests, without the settings, attributes and hooks of
/// whoever runs them.
#[cfg(test)]
pub(crate) mod testgit {
    use super::*;

    pub fn git_available() -> bool {
        not_led_elsewhere();
        std::process::Command::new("git")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    }

    /// Stops a test that git would run in another repository than its own, or
    /// with the settings of another git, as in a hook, where git sets
    /// `GIT_DIR`: its commits and resets would land in the repository of
    /// whoever runs the tests.
    fn not_led_elsewhere() {
        // (the last ones: the `-c` settings of a git that runs the tests, as
        // `core.hooksPath`, what a new repository is filled with, and an ssh
        // that is started whatever the settings of the test say)
        let set: Vec<&str> = LEAD_ELSEWHERE
            .into_iter()
            .chain([
                "GIT_CONFIG_PARAMETERS",
                "GIT_CONFIG_COUNT",
                "GIT_TEMPLATE_DIR",
                "GIT_SSH",
                "GIT_SSH_COMMAND",
            ])
            .filter(|n| std::env::var_os(n).is_some())
            .collect();
        assert!(set.is_empty(), "unset {set:?} to run the tests");
    }

    /// Settings and a home that are not there.
    pub fn alone() -> Vec<(OsString, OsString)> {
        not_led_elsewhere();
        let nowhere = std::env::temp_dir().join("hdir-test-no-such-folder");
        [
            "GIT_CONFIG_GLOBAL",
            "GIT_CONFIG_SYSTEM",
            "HOME",
            "XDG_CONFIG_HOME",
        ]
        .map(|n| (n.into(), nowhere.join(n).into_os_string()))
        .into()
    }

    pub fn git(dir: &Path, args: &[&str]) {
        let st = std::process::Command::new("git")
            .envs(alone())
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .status()
            .unwrap();
        assert!(st.success(), "git {args:?}");
    }

    /// [`provider`](super::provider) with no settings but the repository's.
    #[cfg(unix)]
    pub fn provider() -> Provider<Badge> {
        let runner: Runner = Arc::new(|args| {
            let mut envs = alone();
            envs.push(("GIT_CONFIG_NOSYSTEM".into(), "1".into()));
            run_capture_env(OsStr::new("git"), args, TIMEOUT * 10, OUTPUT_CAP, &envs)
        });
        provider_of(Git::new(runner, Arc::new(Instant::now)))
    }

    /// The badges by the real git, with time for a busy computer.
    pub fn badges(dir: &Path) -> Fetched<Badge> {
        let runner: Runner = Arc::new(|args| {
            let git = OsStr::new("git");
            run_capture_env(git, args, TIMEOUT * 10, OUTPUT_CAP, &alone())
        });
        Git::new(runner, Arc::new(Instant::now)).fetch(dir)
    }
}

#[cfg(test)]
mod tests {
    use super::testgit::{badges, git, git_available};
    use super::*;
    use crate::gitcloud::Look;

    fn os(s: &str) -> OsString {
        OsString::from(s)
    }

    fn z(records: &[&str]) -> Vec<u8> {
        let mut v = Vec::new();
        for r in records {
            v.extend_from_slice(r.as_bytes());
            v.push(0);
        }
        v
    }

    fn badge(st: &Status, name: &str) -> Option<Badge> {
        st.badges.get(&os(name)).copied()
    }

    #[test]
    fn markers() {
        assert_eq!(Badge::Modified.marker(), 'M');
        assert_eq!(Badge::Staged.marker(), '+');
        assert_eq!(Badge::Renamed.marker(), 'R');
        assert_eq!(Badge::Untracked.marker(), '?');
        assert_eq!(Badge::Conflicted.marker(), '!');
        assert_eq!(Badge::Ignored.marker(), '·');
        assert_eq!(Badge::Contains.marker(), '●');
    }

    #[test]
    fn the_status_command_is_limited_to_the_folder_and_safe() {
        let args = status_args(Path::new("/tmp/a b"), &[], &[]);
        let s: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            s,
            [
                "-c",
                "core.fsmonitor=false",
                "-c",
                "protocol.allow=never",
                "-c",
                "core.hooksPath=/dev/null",
                "--no-replace-objects",
                "--no-optional-locks",
                "-C",
                "/tmp/a b",
                "-c",
                "status.renames=false",
                "status",
                "--porcelain=v1",
                "-z",
                "--branch",
                "--untracked-files=normal",
                "--ignored=matching",
                "--ignore-submodules=all",
                "--no-renames",
                "--",
                "."
            ]
        );
    }

    /// `no` made git refuse `--ignored`, `all` listed a new folder file by
    /// file; in the repository's own settings the key was not known.
    #[test]
    fn settings_of_the_users_status_change_no_badge_and_no_count() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("r");
        std::fs::create_dir_all(repo.join("sub/new")).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        for f in ["sub/a", "sub/b"] {
            std::fs::write(repo.join(f), "1").unwrap();
        }
        std::fs::write(repo.join(".gitignore"), "*.log\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "1"]);
        std::fs::write(repo.join("sub/a"), "22").unwrap();
        for f in ["sub/x.log", "sub/new/1", "sub/new/2"] {
            std::fs::write(repo.join(f), "1").unwrap();
        }
        let global = tmp.path().join("global");
        let ask = || {
            let mut envs = super::testgit::alone();
            envs.push(("GIT_CONFIG_NOSYSTEM".into(), "1".into()));
            envs.retain(|(name, _)| name != "GIT_CONFIG_GLOBAL");
            envs.push(("GIT_CONFIG_GLOBAL".into(), global.clone().into()));
            let runner: Runner = Arc::new(move |args| {
                run_capture_env(OsStr::new("git"), args, TIMEOUT * 10, OUTPUT_CAP, &envs)
            });
            let mut got = Git::new(runner, Arc::new(Instant::now)).fetch(&repo.join("sub"));
            got.notes.sort_by(|a, b| a.0.cmp(&b.0));
            (got.active, got.notes, got.pieces)
        };
        std::fs::write(&global, "").unwrap();
        let plain = ask();
        assert_eq!(plain.2, ["main", "!1", "?1"]);
        assert_eq!(plain.1.len(), 3, "{:?}", plain.1);
        for key in [
            "showUntrackedFiles=no",
            "showUntrackedFiles=all",
            "showUntrackedFiles=normal",
            "relativePaths=false",
            "relativePaths=true",
            "short=true",
            "branch=false",
            "showStash=true",
            "aheadBehind=false",
        ] {
            let (name, value) = key.split_once('=').unwrap();
            std::fs::write(&global, format!("[status]\n\t{name} = {value}\n")).unwrap();
            assert_eq!(ask(), plain, "the user's own {key}");
            std::fs::write(&global, "").unwrap();
            let full = format!("status.{name}");
            git(&repo, &["config", "--local", &full, value]);
            assert_eq!(ask(), plain, "the repository's {key}");
            git(&repo, &["config", "--local", "--unset", &full]);
        }
    }

    #[test]
    fn odd_folder_names_are_one_argument_not_shell_text() {
        for name in [
            "/t/한글 폴더",
            "/t/it's \"q\"",
            "/t/a\nb",
            "/t/$(rm -rf x);`y`",
        ] {
            let a = probe_args(Path::new(name));
            assert!(a.contains(&os(name)), "{name}: {a:?}");
            let b = status_args(Path::new(name), &[], &[]);
            assert_eq!(b.iter().filter(|x| **x == os(name)).count(), 1);
            let at = b.iter().position(|x| *x == os("-C")).unwrap();
            assert_eq!(b[at + 1], os(name));
        }
    }

    #[test]
    fn the_probe_also_gives_the_folder_of_git() {
        let args = probe_args(Path::new("/d"));
        assert!(args.iter().any(|a| a == "--absolute-git-dir"), "{args:?}");
        let top = if cfg!(windows) {
            "C:/top dir"
        } else {
            "/top dir"
        };
        let out = format!("true\nsub/\n{top}\n{top}/.git\n");
        let p = parse_probe(out.as_bytes()).unwrap();
        assert_eq!(p.root, PathBuf::from(top));
        assert_eq!(p.git_dir, Some(PathBuf::from(format!("{top}/.git"))));
        assert_eq!(parse_probe(b"true\n\n/top\n").unwrap().git_dir, None);
        let odd = parse_probe(b"true\n\n/a\nb\n/a\nb/.git\n").unwrap();
        assert_eq!(odd.git_dir, None, "not below the folder of hdir");
        assert_eq!(odd.root, PathBuf::from("/a\nb"));
        let odd = parse_probe(b"true\n\n/a\n/b\n/a\n/b/.git\n").unwrap();
        assert_eq!(
            (odd.root, odd.git_dir),
            (PathBuf::from("/a\n/b"), None),
            "a line break and a slash"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_of_git_that_is_no_text_is_taken_as_it_is() {
        use std::os::unix::ffi::OsStrExt;
        let p = parse_probe(b"true\n\n/t\xff\n/t\xff/.git\n").unwrap();
        assert_eq!(
            p.git_dir.unwrap().as_os_str(),
            OsStr::from_bytes(b"/t\xff/.git")
        );
    }

    #[test]
    fn the_probe_gives_the_path_inside_the_work_tree() {
        let p = |prefix: &str, root: &str| {
            Some(Probe {
                prefix: prefix.into(),
                root: PathBuf::from(root),
                git_dir: None,
            })
        };
        assert_eq!(
            parse_probe(b"true\nsub/dir/\n/top\n"),
            p("sub/dir/", "/top")
        );
        assert_eq!(parse_probe(b"true\n\n/top dir\n"), p("", "/top dir"));
        assert_eq!(parse_probe(b"true\n"), None, "no top: not understood");
        // inside the .git folder, or nothing at all
        assert_eq!(parse_probe(b"false\n\n"), None);
        assert_eq!(parse_probe(b""), None);
    }

    #[test]
    fn plain_states_are_told_apart() {
        let out = z(&[
            "## main...origin/main [ahead 1]",
            " M changed.txt",
            "M  staged.txt",
            "A  added.txt",
            "MM both.txt",
            " D gone.txt",
            "?? new.txt",
            "!! target/",
            "UU clash.txt",
            "AA clash2.txt",
            "DD clash3.txt",
        ]);
        let st = parse_status(&out, "");
        assert_eq!(st.branch.as_deref(), Some("main"));
        assert_eq!(badge(&st, "changed.txt"), Some(Badge::Modified));
        assert_eq!(badge(&st, "staged.txt"), Some(Badge::Staged));
        assert_eq!(badge(&st, "added.txt"), Some(Badge::Staged));
        assert_eq!(badge(&st, "both.txt"), Some(Badge::Modified));
        assert_eq!(badge(&st, "gone.txt"), Some(Badge::Modified));
        assert_eq!(badge(&st, "new.txt"), Some(Badge::Untracked));
        assert_eq!(badge(&st, "target"), Some(Badge::Ignored));
        for n in ["clash.txt", "clash2.txt", "clash3.txt"] {
            assert_eq!(badge(&st, n), Some(Badge::Conflicted), "{n}");
        }
    }

    #[test]
    fn a_rename_takes_the_new_name_and_skips_the_old_one() {
        let out = z(&["## main", "R  new name.txt", "old name.txt", " M after.txt"]);
        let st = parse_status(&out, "");
        assert_eq!(badge(&st, "new name.txt"), Some(Badge::Renamed));
        assert_eq!(badge(&st, "old name.txt"), None);
        assert_eq!(badge(&st, "after.txt"), Some(Badge::Modified));
        assert_eq!(st.badges.len(), 2);
    }

    #[test]
    fn a_folder_with_changes_inside_is_marked_but_ignored_inside_is_not() {
        let out = z(&[
            "## main",
            " M src/a.rs",
            "?? src/deep/b.rs",
            "!! only/ignored/x.o",
            "?? fresh/",
            "!! build/",
        ]);
        let st = parse_status(&out, "");
        assert_eq!(badge(&st, "src"), Some(Badge::Contains));
        assert_eq!(badge(&st, "only"), None);
        assert_eq!(badge(&st, "fresh"), Some(Badge::Untracked));
        assert_eq!(badge(&st, "build"), Some(Badge::Ignored));
    }

    #[test]
    fn paths_are_read_relative_to_the_folder() {
        let out = z(&[
            "## main",
            " M pkg/lib/a.rs",
            " M pkg/lib/inner/b.rs",
            " M pkg/other.rs",
        ]);
        let st = parse_status(&out, "pkg/lib/");
        assert_eq!(badge(&st, "a.rs"), Some(Badge::Modified));
        assert_eq!(badge(&st, "inner"), Some(Badge::Contains));
        assert_eq!(badge(&st, "other.rs"), None, "outside the folder");
        assert_eq!(st.badges.len(), 2);
    }

    #[test]
    fn spaces_newlines_and_hangul_survive() {
        let out = z(&[
            "## main",
            " M 한글 이름.txt",
            "?? line\nbreak",
            "?? it's \"q\".md",
            "R  새 이름.txt",
            "옛 이름.txt",
        ]);
        let st = parse_status(&out, "");
        assert_eq!(badge(&st, "한글 이름.txt"), Some(Badge::Modified));
        assert_eq!(badge(&st, "line\nbreak"), Some(Badge::Untracked));
        assert_eq!(badge(&st, "it's \"q\".md"), Some(Badge::Untracked));
        assert_eq!(badge(&st, "새 이름.txt"), Some(Badge::Renamed));
        assert_eq!(st.badges.len(), 4);
    }

    #[test]
    fn the_branch_is_read_in_every_header_form() {
        for (head, want) in [
            ("## main", Some("main")),
            ("## feat/x...origin/feat/x [behind 2]", Some("feat/x")),
            ("## HEAD (no branch)", Some("HEAD")),
            ("## No commits yet on trunk", Some("trunk")),
            ("## Initial commit on old", Some("old")),
        ] {
            assert_eq!(
                parse_status(&z(&[head]), "").branch.as_deref(),
                want,
                "{head}"
            );
        }
        assert_eq!(parse_status(&z(&[" M a"]), "").branch, None);
    }

    #[test]
    fn ahead_behind_and_a_gone_upstream_are_read_from_the_header() {
        for (head, ahead, behind) in [
            ("## main", 0, 0),
            ("## main...origin/main", 0, 0),
            ("## main...origin/main [ahead 2]", 2, 0),
            ("## main...origin/main [behind 13]", 0, 13),
            ("## feat/x...origin/feat/x [ahead 2, behind 1]", 2, 1),
            ("## main...origin/main [gone]", 0, 0),
            ("## No commits yet on main...origin/main [gone]", 0, 0),
            ("## HEAD (no branch)", 0, 0),
        ] {
            let c = parse_status(&z(&[head]), "").counts;
            assert_eq!((c.ahead, c.behind), (ahead, behind), "{head}");
        }
    }

    #[test]
    fn a_detached_head_is_told_from_a_branch() {
        assert!(parse_status(&z(&["## HEAD (no branch)"]), "").detached);
        assert!(!parse_status(&z(&["## main"]), "").detached);
        assert!(!parse_status(&z(&["## HEADY...origin/HEADY"]), "").detached);
    }

    #[test]
    fn each_status_code_is_counted() {
        // (staged, changed, untracked, conflicts)
        for (code, want) in [
            ("M ", (1, 0, 0, 0)),
            ("A ", (1, 0, 0, 0)),
            ("D ", (1, 0, 0, 0)),
            ("T ", (1, 0, 0, 0)),
            (" M", (0, 1, 0, 0)),
            (" D", (0, 1, 0, 0)),
            (" A", (0, 1, 0, 0)),
            (" T", (0, 1, 0, 0)),
            ("MM", (1, 1, 0, 0)),
            ("AM", (1, 1, 0, 0)),
            ("??", (0, 0, 1, 0)),
            ("!!", (0, 0, 0, 0)),
            ("UU", (0, 0, 0, 1)),
            ("AA", (0, 0, 0, 1)),
            ("DD", (0, 0, 0, 1)),
            ("AU", (0, 0, 0, 1)),
            ("UD", (0, 0, 0, 1)),
            ("DU", (0, 0, 0, 1)),
            ("UA", (0, 0, 0, 1)),
        ] {
            let c = parse_status(&z(&[&format!("{code} f")]), "").counts;
            assert_eq!(
                (c.staged, c.changed, c.untracked, c.conflicts),
                want,
                "{code:?}"
            );
        }
        for code in ["R ", "C ", "RM"] {
            let st = parse_status(&z(&[&format!("{code} new"), "old"]), "");
            assert_eq!(st.counts.staged, 1, "{code}");
            assert_eq!(st.counts.changed, u32::from(code == "RM"), "{code}");
        }
    }

    #[test]
    fn every_file_below_is_counted_not_one_per_name() {
        let out = z(&[
            "## main",
            " M sub/a",
            " M sub/b c.txt",
            "M  sub/deep/한글 \"q\"",
            "?? sub/new/",
            "!! sub/x.log",
        ]);
        let st = parse_status(&out, "sub/");
        assert_eq!(st.badges.len(), 5, "a, b c.txt, deep, new, x.log");
        let c = st.counts;
        assert_eq!((c.staged, c.changed, c.untracked), (1, 2, 1));
        // the folder itself is new: that is one untracked entry
        let st = parse_status(&z(&["?? sub/"]), "sub/");
        assert_eq!(st.counts.untracked, 1);
    }

    #[test]
    fn the_title_pieces_name_only_what_is_there() {
        let none = Counts::default();
        assert_eq!(title_pieces("main", None, &none), ["main"]);
        assert_eq!(title_pieces("@abc1234", None, &none), ["@abc1234"]);
        let all = Counts {
            ahead: 2,
            behind: 1,
            staged: 3,
            changed: 2,
            untracked: 1,
            conflicts: 4,
        };
        assert_eq!(
            title_pieces("main", Some("merge"), &all).join(" "),
            "main merge ⇡2 ⇣1 +3 !2 ?1 ~4"
        );
        let some = Counts { changed: 5, ..none };
        assert_eq!(title_pieces("main", None, &some), ["main", "!5"]);
    }

    #[test]
    fn the_operation_under_way_is_told_by_the_files_of_git() {
        for (made, folder, want) in [
            ("MERGE_HEAD", false, "merge"),
            ("rebase-merge", true, "rebase"),
            ("rebase-apply", true, "rebase"),
            ("rebase-apply/applying", false, "am"),
            ("sequencer", true, "sequencer"),
            ("CHERRY_PICK_HEAD", false, "cherry-pick"),
            ("REVERT_HEAD", false, "revert"),
            ("BISECT_LOG", false, "bisect"),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            assert_eq!(operation(tmp.path()), None);
            let at = tmp.path().join(made);
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            if folder {
                std::fs::create_dir(at).unwrap();
            } else {
                std::fs::write(at, "x").unwrap();
            }
            assert_eq!(operation(tmp.path()), Some(want), "{made}");
        }
        // a rebase that stopped in a merge or a pick is still a rebase
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join("rebase-merge")).unwrap();
        std::fs::write(tmp.path().join("MERGE_HEAD"), "x").unwrap();
        std::fs::write(tmp.path().join("CHERRY_PICK_HEAD"), "x").unwrap();
        assert_eq!(operation(tmp.path()), Some("rebase"));
    }

    #[test]
    fn a_sequence_of_picks_that_stopped_is_told() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        std::fs::create_dir(d.join("sequencer")).unwrap();
        for (todo, want) in [
            ("pick abc1234 one\npick def5678 two\n", "cherry-pick"),
            ("revert abc1234 one\n", "revert"),
            ("", "sequencer"),
        ] {
            std::fs::write(d.join("sequencer/todo"), todo).unwrap();
            assert_eq!(operation(d), Some(want), "{todo:?}");
        }
        std::fs::write(d.join("sequencer/todo"), "pick a b\n").unwrap();
        std::fs::write(d.join("REVERT_HEAD"), "x").unwrap();
        assert_eq!(operation(d), Some("revert"), "the head tells it first");
    }

    #[cfg(unix)]
    #[test]
    fn a_pipe_in_place_of_head_does_not_block() {
        use std::os::unix::ffi::OsStrExt;
        let tmp = tempfile::tempdir().unwrap();
        let head = tmp.path().join("HEAD");
        let c = std::ffi::CString::new(head.as_os_str().as_bytes()).unwrap();
        // SAFETY: a path of the test's own folder, ended by a zero.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let (tx, rx) = std::sync::mpsc::channel();
        let d = tmp.path().to_path_buf();
        std::thread::spawn(move || tx.send(detached_sha(&d)));
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(None));
    }

    #[test]
    fn the_commit_of_a_detached_head_is_read_from_its_file() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        assert_eq!(detached_sha(d), None);
        let head = d.join("HEAD");
        std::fs::write(&head, format!("abc1234{}\n", "0".repeat(33))).unwrap();
        assert_eq!(detached_sha(d).as_deref(), Some("abc1234"));
        for other in ["ref: refs/heads/main\n", "abc\n", "", "zzzzzzzzzz"] {
            std::fs::write(&head, other).unwrap();
            assert_eq!(detached_sha(d), None, "{other:?}");
        }
        std::fs::remove_file(&head).unwrap();
        std::fs::create_dir(&head).unwrap();
        assert_eq!(detached_sha(d), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_real_repository_tells_counts_upstream_and_operation() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (bare, d) = (tmp.path().join("up.git"), tmp.path().join("work dir 한글"));
        std::fs::create_dir(&bare).unwrap();
        std::fs::create_dir(&d).unwrap();
        git(&bare, &["init", "-q", "--bare"]);
        let commit = |name: &str, text: &str| {
            std::fs::write(d.join(name), text).unwrap();
            git(&d, &["add", "."]);
            git(&d, &["commit", "-q", "-m", text]);
        };
        let pieces = || badges(&d).pieces.join(" ");
        git(&d, &["init", "-q", "-b", "main"]);
        commit("a", "1");
        commit("b", "1");
        git(&d, &["remote", "add", "origin", bare.to_str().unwrap()]);
        git(&d, &["push", "-q", "-u", "origin", "main"]);
        assert_eq!(pieces(), "main");
        git(&d, &["reset", "-q", "--hard", "HEAD~1"]);
        commit("c", "1");
        commit("d", "1");
        std::fs::write(d.join("a"), "2").unwrap();
        git(&d, &["add", "a"]);
        std::fs::write(d.join("c"), "2").unwrap();
        std::fs::write(d.join("it's new"), "x").unwrap();
        assert_eq!(pieces(), "main ⇡2 ⇣1 +1 !1 ?1");
        // a merge that stops at a conflict
        git(&d, &["reset", "-q", "--hard"]);
        std::fs::remove_file(d.join("it's new")).unwrap();
        git(&d, &["checkout", "-q", "-b", "side"]);
        commit("a", "side");
        git(&d, &["checkout", "-q", "main"]);
        commit("a", "main");
        let st = std::process::Command::new("git")
            .envs(super::testgit::alone())
            .arg("-C")
            .arg(&d)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "merge",
                "-q",
                "side",
            ])
            .output()
            .unwrap();
        assert!(!st.status.success(), "a conflict is wanted");
        assert_eq!(pieces(), "main merge ⇡3 ⇣1 ~1");
        git(&d, &["merge", "--abort"]);
        git(&d, &["checkout", "-q", "--detach"]);
        let got = pieces();
        assert!(got.starts_with('@') && got.len() == 8, "{got}");
    }

    #[test]
    fn empty_and_broken_output_is_nothing() {
        assert_eq!(parse_status(b"", ""), Status::default());
        assert_eq!(parse_status(b"\0\0x\0", ""), Status::default());
    }

    #[cfg(unix)]
    #[test]
    fn a_process_that_takes_too_long_is_killed() {
        let start = std::time::Instant::now();
        let out = run_capture(
            OsStr::new("sleep"),
            &[os("5")],
            Duration::from_millis(100),
            1000,
        );
        assert_eq!(out, None);
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    #[cfg(unix)]
    #[test]
    fn output_and_failure_are_told_apart() {
        let t = Duration::from_secs(5);
        let ok = run_capture(OsStr::new("echo"), &[os("hi")], t, 1000).unwrap();
        assert_eq!(
            (ok.code, ok.out, ok.truncated),
            (Some(0), b"hi\n".to_vec(), false)
        );
        let bad = run_capture(OsStr::new("false"), &[], t, 1000).unwrap();
        assert_eq!(bad.code, Some(1), "a failure is told from a timeout");
        assert_eq!(
            run_capture(OsStr::new("/nonexistent/prog"), &[], t, 1000),
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn output_past_the_cap_is_cut_and_the_process_ended() {
        let start = Instant::now();
        // an endless writer
        let r = run_capture(OsStr::new("yes"), &[], Duration::from_secs(5), 100_000).unwrap();
        assert!(r.truncated);
        assert_eq!(r.out.len(), 100_000);
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    #[cfg(unix)]
    #[test]
    fn a_stray_child_holding_the_pipe_does_not_hold_the_answer_up() {
        let start = Instant::now();
        let args = [os("-c"), os("sleep 60 & echo hi")];
        let limits = (Duration::from_secs(50), 1000);
        let r = run_until(OsStr::new("sh"), &args, limits, &[], true, &|| false);
        // nobody knows whether that was all
        assert_eq!(r, Err(RunError::NoEnd));
        let took = start.elapsed();
        assert!((GRACE..Duration::from_secs(45)).contains(&took), "{took:?}");
        // the wait for the end is within the limit too
        let start = Instant::now();
        let limits = (Duration::from_millis(400), 1000);
        let r = run_until(OsStr::new("sh"), &args, limits, &[], true, &|| false);
        assert!(matches!(r, Err(RunError::NoEnd | RunError::TimedOut)));
        assert!(start.elapsed() < Duration::from_millis(900));
        // nor does it hold one up that nobody waits for any more
        let start = Instant::now();
        let limits = (Duration::from_secs(50), 1000);
        let stop = || start.elapsed() > Duration::from_millis(500);
        let r = run_until(OsStr::new("sh"), &args, limits, &[], true, &stop);
        assert_eq!(r, Err(RunError::Stopped));
        assert!(start.elapsed() < Duration::from_secs(40));
    }

    /// A busy computer, or a child that lives a little longer: the answer is
    /// whole all the same.
    #[cfg(unix)]
    #[test]
    fn the_end_of_an_answer_may_come_two_seconds_late() {
        let args = [os("-c"), os("sleep 2 & echo hi")];
        let limits = (Duration::from_secs(50), 1000);
        let grace = Duration::from_secs(45);
        let r = run_with_grace(OsStr::new("sh"), &args, limits, &[], true, &|| false, grace);
        let done = r.unwrap();
        assert_eq!((done.code, &done.out[..]), (Some(0), &b"hi\n"[..]));
        // what it says of an error is not waited for that long: the answer
        // is there
        let start = Instant::now();
        let args = [os("-c"), os("sleep 60 >/dev/null & echo hi")];
        let r = run_until(OsStr::new("sh"), &args, limits, &[], true, &|| false);
        assert_eq!(r.unwrap().out, b"hi\n");
        assert!(start.elapsed() < Duration::from_secs(40));
    }

    #[cfg(unix)]
    #[test]
    fn a_real_repository_is_read() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        git(d, &["init", "-q", "-b", "main"]);
        std::fs::write(d.join(".gitignore"), "*.log\n").unwrap();
        std::fs::write(d.join("tracked.txt"), "1").unwrap();
        std::fs::create_dir(d.join("sub")).unwrap();
        std::fs::write(d.join("sub/in.txt"), "1").unwrap();
        git(d, &["add", "."]);
        git(d, &["commit", "-q", "-m", "init"]);
        std::fs::write(d.join("tracked.txt"), "2").unwrap();
        std::fs::write(d.join("sub/in.txt"), "2").unwrap();
        std::fs::write(d.join("new file.txt"), "x").unwrap();
        std::fs::write(d.join("debug.log"), "x").unwrap();
        let f = fetch(d, &[]);
        assert!(f.active && f.complete);
        assert_eq!(f.label.as_deref(), Some("main"));
        let get = |n: &str| f.notes.iter().find(|(k, _)| *k == os(n)).map(|(_, b)| *b);
        assert_eq!(get("tracked.txt"), Some(Badge::Modified));
        assert_eq!(get("new file.txt"), Some(Badge::Untracked));
        assert_eq!(get("debug.log"), Some(Badge::Ignored));
        assert_eq!(get("sub"), Some(Badge::Contains));
        // from inside the folder the paths are relative to it
        let g = fetch(&d.join("sub"), &[]);
        assert_eq!(
            g.notes,
            vec![(os("in.txt"), Badge::Modified)],
            "only what is below"
        );
    }

    /// A repository whose own config sets a clean filter for every file:
    /// `git status` would run it on a file whose stat data differs.
    #[cfg(unix)]
    fn hostile_repo(tmp: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
        let repo = tmp.join("repo");
        let marker = tmp.join("MARKER");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "1\n").unwrap();
        std::fs::write(repo.join(".gitattributes"), "* filter=x\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        let cmd = format!("touch '{}'; cat", marker.display());
        git(&repo, &["config", "filter.x.clean", &cmd]);
        // same size, other time: git must look at the content (the filter)
        std::fs::write(repo.join("a.txt"), "2\n").unwrap();
        let old = std::time::SystemTime::now() - Duration::from_secs(86_400);
        let f = std::fs::File::options()
            .write(true)
            .open(repo.join("a.txt"))
            .unwrap();
        f.set_modified(old).unwrap();
        (repo, marker)
    }

    #[cfg(unix)]
    #[test]
    fn a_filter_in_the_repository_config_is_never_run() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (repo, marker) = hostile_repo(tmp.path());
        let f = fetch(&repo, &[]);
        assert!(!marker.exists(), "browsing ran the repository's filter");
        assert!(!f.active && f.notes.is_empty(), "{f:?}");
    }

    #[cfg(unix)]
    #[test]
    fn the_hostile_fixture_does_run_the_filter_under_plain_git() {
        // the premise of the test above: plain `git status` runs it
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (repo, marker) = hostile_repo(tmp.path());
        git(&repo, &["status", "--porcelain"]);
        assert!(marker.exists());
    }

    /// The submodule has the hostile filter; the superproject is clean.
    #[cfg(unix)]
    #[test]
    fn a_filter_in_a_submodule_is_never_run() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (sub, sup) = (tmp.path().join("sub"), tmp.path().join("sup"));
        let marker = tmp.path().join("MARKER");
        for d in [&sub, &sup] {
            std::fs::create_dir(d).unwrap();
            git(d, &["init", "-q", "-b", "main"]);
        }
        std::fs::write(sub.join("a.txt"), "1\n").unwrap();
        std::fs::write(sub.join(".gitattributes"), "* filter=x\n").unwrap();
        git(&sub, &["add", "."]);
        git(&sub, &["commit", "-q", "-m", "i"]);
        let url = sub.display().to_string();
        git(
            &sup,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "-q",
                &url,
                "sm",
            ],
        );
        git(&sup, &["commit", "-q", "-m", "s"]);
        let inner = sup.join("sm");
        let cmd = format!("touch '{}'; cat", marker.display());
        git(&inner, &["config", "filter.x.clean", &cmd]);
        std::fs::write(inner.join("a.txt"), "2\n").unwrap();
        let old = std::time::SystemTime::now() - Duration::from_secs(86_400);
        let f = std::fs::File::options()
            .write(true)
            .open(inner.join("a.txt"))
            .unwrap();
        f.set_modified(old).unwrap();
        let r = fetch(&sup, &[]);
        assert!(!marker.exists(), "the submodule's filter ran");
        assert!(r.active, "the superproject itself is fine");
    }

    /// A staged rename with an edit, the old blob gone: rename detection
    /// has to read it, and a promisor remote would be asked for it.
    #[cfg(unix)]
    fn promisor_repo(tmp: &Path) -> std::path::PathBuf {
        let repo = tmp.join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        let body: String = (0..300).map(|i| format!("line {i}\n")).collect();
        std::fs::write(repo.join("big.txt"), &body).unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        let oid = std::process::Command::new("git")
            .envs(testgit::alone())
            .arg("-C")
            .arg(&repo)
            .args(["rev-parse", "HEAD:big.txt"])
            .output()
            .unwrap()
            .stdout;
        let oid = String::from_utf8(oid).unwrap();
        let oid = oid.trim();
        git(&repo, &["mv", "big.txt", "big2.txt"]);
        std::fs::write(repo.join("big2.txt"), format!("{body}one more\n")).unwrap();
        git(&repo, &["add", "big2.txt"]);
        let obj = repo.join(".git/objects").join(&oid[..2]).join(&oid[2..]);
        std::fs::remove_file(obj).unwrap();
        repo
    }

    #[cfg(unix)]
    #[test]
    fn a_promisor_remote_with_a_ssh_command_is_never_asked() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let repo = promisor_repo(tmp.path());
        let marker = tmp.path().join("MARKER");
        git(&repo, &["config", "remote.origin.promisor", "true"]);
        git(
            &repo,
            &["config", "remote.origin.url", "ssh://example.invalid/x"],
        );
        git(
            &repo,
            &[
                "config",
                "core.sshCommand",
                &format!("touch '{}' #", marker.display()),
            ],
        );
        let f = fetch(&repo, &[]);
        assert!(!marker.exists(), "the repository's ssh command ran");
        assert!(!f.active && f.notes.is_empty(), "{f:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_promisor_remote_with_an_upload_pack_is_never_asked() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let repo = promisor_repo(tmp.path());
        let other = tmp.path().join("other");
        std::fs::create_dir(&other).unwrap();
        git(&other, &["init", "-q", "-b", "main"]);
        let marker = tmp.path().join("MARKER");
        git(&repo, &["config", "remote.origin.promisor", "true"]);
        git(
            &repo,
            &["config", "remote.origin.url", &other.display().to_string()],
        );
        git(
            &repo,
            &[
                "config",
                "remote.origin.uploadpack",
                &format!("touch '{}';", marker.display()),
            ],
        );
        let f = fetch(&repo, &[]);
        assert!(!marker.exists(), "the repository's upload-pack ran");
        assert!(!f.active && f.notes.is_empty(), "{f:?}");
    }

    #[cfg(unix)]
    #[test]
    fn the_status_command_alone_does_not_fetch_either() {
        // belt and braces: even with the config check out of the way, the
        // command itself does no rename detection and no lazy fetch
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let repo = promisor_repo(tmp.path());
        let marker = tmp.path().join("MARKER");
        git(&repo, &["config", "remote.origin.promisor", "true"]);
        git(
            &repo,
            &["config", "remote.origin.url", "ssh://example.invalid/x"],
        );
        git(
            &repo,
            &[
                "config",
                "core.sshCommand",
                &format!("touch '{}' #", marker.display()),
            ],
        );
        let r = run_capture(
            OsStr::new("git"),
            &status_args(&repo, &[], &[]),
            TIMEOUT,
            OUTPUT_CAP,
        );
        assert!(r.is_some());
        assert!(!marker.exists(), "status itself fetched");
    }

    #[cfg(unix)]
    #[test]
    fn an_unknown_key_in_the_repository_config_refuses() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("r");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a"), "1").unwrap();
        assert!(fetch(&repo, &[]).active, "the control: plain init is fine");
        git(&repo, &["config", "lfs.extension.x.clean", "cat"]);
        assert!(!fetch(&repo, &[]).active);
    }

    #[cfg(unix)]
    #[test]
    fn a_cloned_repository_with_ordinary_keys_gets_badges() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin");
        std::fs::create_dir(&origin).unwrap();
        git(&origin, &["init", "-q", "-b", "main"]);
        std::fs::write(origin.join("a.txt"), "1").unwrap();
        git(&origin, &["add", "."]);
        git(&origin, &["commit", "-q", "-m", "i"]);
        let copy = tmp.path().join("copy");
        let st = std::process::Command::new("git")
            .envs(testgit::alone())
            .args(["clone", "-q"])
            .arg(&origin)
            .arg(&copy)
            .status()
            .unwrap();
        assert!(st.success());
        std::fs::write(copy.join("a.txt"), "22").unwrap();
        let f = fetch(&copy, &[]);
        assert!(f.active, "{f:?}");
        assert_eq!(f.notes, vec![(os("a.txt"), Badge::Modified)]);
    }

    // ---- the user's own filters (a global git-lfs stand-in) ----

    /// A global config with a clean filter `lfs` that touches a marker, and
    /// a git that reads it.
    #[cfg(unix)]
    fn with_global_filter(tmp: &Path) -> (Git, std::path::PathBuf) {
        let marker = tmp.join("MARKER");
        let cfg = tmp.join("global.cfg");
        std::fs::write(
            &cfg,
            format!(
                "[filter \"lfs\"]\n\tclean = touch '{}'; cat\n",
                marker.display()
            ),
        )
        .unwrap();
        let envs = vec![(os("GIT_CONFIG_GLOBAL"), cfg.into_os_string())];
        (
            Git::new(
                system_runner_env(TIMEOUT * 30, envs),
                Arc::new(Instant::now),
            ),
            marker,
        )
    }

    /// `repo` with a committed `sub/b.txt`, rewritten with the same size and
    /// an old time: git has to look at its content (and so at its filter).
    #[cfg(unix)]
    fn touched_repo(tmp: &Path) -> std::path::PathBuf {
        let repo = tmp.join("repo");
        std::fs::create_dir_all(repo.join("sub/deep")).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("sub/deep/b.txt"), "1\n").unwrap();
        std::fs::write(repo.join("sub/b.txt"), "1\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "i"]);
        for f in ["sub/deep/b.txt", "sub/b.txt"] {
            std::fs::write(repo.join(f), "2\n").unwrap();
            let old = std::time::SystemTime::now() - Duration::from_secs(86_400);
            let h = std::fs::File::options()
                .write(true)
                .open(repo.join(f))
                .unwrap();
            h.set_modified(old).unwrap();
        }
        repo
    }

    #[cfg(unix)]
    #[test]
    fn a_global_filter_does_not_run_for_an_untracked_attributes_file_below() {
        if !git_available() {
            return;
        }
        for place in ["sub", "sub/deep"] {
            let tmp = tempfile::tempdir().unwrap();
            let repo = touched_repo(tmp.path());
            let (g, marker) = with_global_filter(tmp.path());
            std::fs::write(repo.join(place).join(".gitattributes"), "* filter=lfs\n").unwrap();
            let f = g.fetch(&repo);
            assert!(!marker.exists(), "{place}: the global filter ran");
            assert!(f.active, "{place}: {f:?}");
            assert!(f.notes.iter().any(|(n, _)| *n == os("sub")), "{place}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_global_filter_does_not_run_through_a_symlinked_folder() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let repo = touched_repo(tmp.path());
        let (g, marker) = with_global_filter(tmp.path());
        std::fs::write(repo.join(".gitattributes"), "* filter=lfs\n").unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(repo.join("sub"), &link).unwrap();
        let f = g.fetch(&link);
        assert!(!marker.exists(), "the global filter ran");
        assert!(f.active, "{f:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_global_filter_does_not_run_for_attributes_in_a_common_dir() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let repo = touched_repo(tmp.path());
        let (g, marker) = with_global_filter(tmp.path());
        // the repository's git dir becomes a thin one whose `commondir`
        // is where everything else (and `info/attributes`) lives
        let store = tmp.path().join("store");
        std::fs::rename(repo.join(".git"), &store).unwrap();
        std::fs::create_dir_all(store.join("info")).unwrap();
        std::fs::write(store.join("info/attributes"), "* filter=lfs\n").unwrap();
        let thin = repo.join(".git");
        std::fs::create_dir(&thin).unwrap();
        std::fs::copy(store.join("HEAD"), thin.join("HEAD")).unwrap();
        std::fs::copy(store.join("index"), thin.join("index")).unwrap();
        std::fs::write(thin.join("commondir"), format!("{}\n", store.display())).unwrap();
        let plain = std::process::Command::new("git")
            .envs(testgit::alone())
            .arg("-C")
            .arg(&repo)
            .args(["rev-parse", "--git-common-dir"])
            .output()
            .unwrap();
        assert!(plain.status.success(), "the fixture is a repository");
        let f = g.fetch(&repo);
        assert!(!marker.exists(), "the global filter ran");
        assert!(f.active, "{f:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_worktree_and_a_git_lfs_repository_get_badges() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let repo = touched_repo(tmp.path());
        let (g, marker) = with_global_filter(tmp.path());
        let wt = tmp.path().join("wt");
        git(&repo, &["stash", "-q"]);
        git(&repo, &["worktree", "add", "-q", wt.to_str().unwrap()]);
        std::fs::write(wt.join("sub/b.txt"), "22\n").unwrap();
        let f = g.fetch(&wt);
        assert!(f.active, "a linked worktree has a .git file: {f:?}");
        assert!(f.notes.iter().any(|(n, _)| *n == os("sub")));
        // a repository that routes its files to git-lfs
        git(&repo, &["stash", "pop", "-q"]);
        std::fs::write(repo.join(".gitattributes"), "* filter=lfs\n").unwrap();
        let f = g.fetch(&repo);
        assert!(f.active, "{f:?}");
        assert!(!marker.exists(), "the user's filter is switched off");
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_outside_any_repository_has_no_badges() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let f = fetch(tmp.path(), &[]);
        assert!(!f.active);
        assert!(f.notes.is_empty());
    }

    // ---- the repository's own configuration ----

    // ---- the settings change between two looks (HDIR-333) ----

    /// A safe repository (its `.git/config` made ready by `before`) that has
    /// been looked at once, by a git that reads only what is in `tmp`.
    #[cfg(unix)]
    struct Looked {
        tmp: tempfile::TempDir,
        repo: PathBuf,
        marker: PathBuf,
        global: PathBuf,
        git: Git,
    }

    #[cfg(unix)]
    fn looked(before: &[&[&str]]) -> Looked {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("저장소 it's \"q\"");
        let marker = tmp.path().join("MARKER");
        let home = tmp.path().join("home");
        let global = home.join("gitconfig");
        std::fs::create_dir(&repo).unwrap();
        std::fs::create_dir(&home).unwrap();
        std::fs::write(&global, "").unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "1\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "i"]);
        for args in before {
            git(&repo, args);
        }
        let envs = vec![
            (os("HOME"), home.clone().into_os_string()),
            (os("XDG_CONFIG_HOME"), home.join("xdg").into_os_string()),
            (os("GIT_CONFIG_GLOBAL"), global.clone().into_os_string()),
            (os("GIT_CONFIG_NOSYSTEM"), os("1")),
        ];
        let runner: Runner = Arc::new(move |args| {
            let git = OsStr::new("git");
            run_capture_env(git, args, TIMEOUT * 10, OUTPUT_CAP, &envs)
        });
        // (a clock that stands still: no time has passed at the second look)
        let now = Instant::now();
        let git = Git::new(runner, Arc::new(move || now));
        let first = git.fetch(&repo);
        assert!(first.active, "the premise: it is safe at first: {first:?}");
        Looked {
            tmp,
            repo,
            marker,
            global,
            git,
        }
    }

    #[cfg(unix)]
    impl Looked {
        fn filter(&self) -> String {
            format!(
                "[filter \"evil\"]\n\tclean = \"touch '{}'; cat\"\n",
                self.marker.display()
            )
        }

        /// Route every file to the filter and change a tracked one (same
        /// size, other time: git must look at the content), then look again.
        fn look_again(&self) -> Fetched<Badge> {
            std::fs::write(self.repo.join(".gitattributes"), "* filter=evil\n").unwrap();
            std::fs::write(self.repo.join("a.txt"), "2\n").unwrap();
            let old = std::time::SystemTime::now() - Duration::from_secs(86_400);
            std::fs::File::options()
                .write(true)
                .open(self.repo.join("a.txt"))
                .unwrap()
                .set_modified(old)
                .unwrap();
            let f = self.git.fetch(&self.repo);
            assert!(!self.marker.exists(), "the filter ran: {f:?}");
            f
        }
    }

    #[cfg(unix)]
    fn append(file: &Path, text: &str) {
        use std::io::Write;
        let mut f = std::fs::File::options()
            .append(true)
            .create(true)
            .open(file)
            .unwrap();
        f.write_all(text.as_bytes()).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_filter_added_to_a_repository_found_safe_is_not_run() {
        if !git_available() {
            return;
        }
        let l = looked(&[]);
        append(&l.repo.join(".git/config"), &l.filter());
        let f = l.look_again();
        assert!(!f.active && f.notes.is_empty(), "{f:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_filter_added_through_an_included_file_is_not_run() {
        if !git_available() {
            return;
        }
        let l = looked(&[]);
        let extra = l.tmp.path().join("extra 설정");
        std::fs::write(&extra, l.filter()).unwrap();
        let path = extra.to_str().unwrap();
        git(&l.repo, &["config", "include.path", path]);
        let f = l.look_again();
        assert!(!f.active && f.notes.is_empty(), "{f:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_filter_added_to_the_worktree_config_is_not_run() {
        if !git_available() {
            return;
        }
        let l = looked(&[&["config", "extensions.worktreeConfig", "true"]]);
        append(&l.repo.join(".git/config.worktree"), &l.filter());
        let f = l.look_again();
        assert!(!f.active && f.notes.is_empty(), "{f:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_filter_the_user_adds_between_two_looks_is_switched_off() {
        if !git_available() {
            return;
        }
        let l = looked(&[]);
        append(&l.global, &l.filter());
        let f = l.look_again();
        assert!(f.active, "the user's own filter does not refuse: {f:?}");
        assert!(f.notes.iter().any(|(n, _)| *n == os("a.txt")), "{f:?}");
    }

    #[test]
    fn the_settings_are_judged_again_after_the_files_of_a_cloud_folder() {
        // listing and asking about the files takes a while
        let c = cloudy(true, &["a.txt"]);
        let (inner, config) = (c.git.runner.clone(), c.f.config.clone());
        let runner: Runner = Arc::new(move |args| {
            if args.iter().any(|a| a == "ls-files") {
                *config.lock().unwrap() = Ok(ran(0, b"local\tfilter.x.clean\n"));
            }
            inner(args)
        });
        let git = Git::new(runner, c.git.clock.clone()).with_cloud(Some(Ask {
            synced: Arc::new(|_| true),
            away: Arc::new(|_| false),
            listed: None,
        }));
        let got = git.fetch(&c.dir);
        assert_eq!(c.f.count("status"), 0, "judged before the listing only");
        assert!(!got.active && got.notes.is_empty(), "{got:?}");
    }

    #[test]
    fn the_config_command_lists_every_key_with_its_scope_and_sets_none() {
        let a: Vec<String> = config_args(Path::new("/r"))
            .iter()
            .map(|x| x.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            &a[a.len() - 4..],
            ["config", "--show-scope", "--name-only", "--list"]
        );
        assert!(a.windows(2).any(|w| w == ["-C", "/r"]));
        // a `-c` would itself show up in the listing (scope command)
        assert!(!a.iter().any(|x| x == "-c"), "{a:?}");
    }

    #[test]
    fn the_config_allowlist() {
        let ok = [
            "core.repositoryformatversion",
            "core.filemode",
            "core.bare",
            "core.logallrefupdates",
            "core.ignorecase",
            "core.precomposeunicode",
            "core.symlinks",
            "core.autocrlf",
            "core.eol",
            "core.safecrlf",
            "remote.origin.url",
            "remote.origin.fetch",
            "remote.origin.pushurl",
            "remote.my.fork.url",
            "branch.main.remote",
            "branch.feat/x.merge",
            "branch.main.rebase",
            "user.name",
            "user.email",
            "init.defaultbranch",
            "pull.rebase",
            "push.default",
            "submodule.sm.url",
            "submodule.sm.active",
            "gui.encoding",
            "color.ui",
            "color.status.added",
            "extensions.worktreeconfig",
            "extensions.objectformat",
            "branch.feat/x.base",
            "branch.main.description",
            "branch.main.pushremote",
            "branch.main.vscode-merge-base",
            "branch.main.gh-merge-base",
            "push.autosetupremote",
            "remote.origin.gh-resolved",
            "fetch.prune",
            "commit.gpgsign",
            "tag.gpgSign",
            "user.signingKey",
            "gpg.format",
            "gpg.ssh.allowedSignersFile",
            "core.hookspath",
            "core.quotepath",
            "core.abbrev",
            "core.whitespace",
            "status.showUntrackedFiles",
            "status.relativePaths",
            "status.short",
            "status.branch",
            "status.showStash",
            "status.aheadBehind",
        ];
        for k in ok {
            assert!(key_is_inert(k), "{k}");
        }
        let bad = [
            "remote.origin.promisor",
            "remote.origin.uploadpack",
            "remote.origin.receivepack",
            "remote.origin.vcs",
            "core.sshcommand",
            "core.fsmonitor",
            "core.worktree",
            "core.pager",
            "core.attributesfile",
            "core.untrackedcache",
            "extensions.partialclone",
            "lfs.extension.x.clean",
            "lfs.url",
            "filter.x.clean",
            "diff.x.command",
            "include.path",
            "includeif.gitdir:/x.path",
            "protocol.ssh.allow",
            "credential.helper",
            "alias.x",
            "core",
            "core.",
            "remote.url",
            "branch.remote",
            "branch.base",
            "branch.main.mergeoptions",
            "remote.gh-resolved",
            "remote.origin.proxy",
            "push.gpgsign",
            "push.x.autosetupremote",
            "fetch.recursesubmodules",
            "commit.template",
            "gpg.program",
            "gpg.openpgp.program",
            "gpg.x509.program",
            "gpg.ssh.program",
            "gpg.ssh.defaultKeyCommand",
            "gpg.x509.allowedSignersFile",
            "gpg.ssh.format",
            "user.x.signingKey",
            // `%gd` of a stash may be a date then
            "log.date",
            "status.submodulesummary",
            "status.x.short",
            "",
        ];
        for k in bad {
            assert!(!key_is_inert(k), "{k}");
        }
    }

    /// Keys that `gh`, VS Code, husky and hdir's own repository leave: each
    /// alone, and all together.
    #[test]
    fn a_repository_with_the_keys_of_common_tools_gets_badges() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let keys = [
            ("branch.feat/x.base", "main"),
            ("push.autoSetupRemote", "true"),
            ("branch.main.description", "two\nlines"),
            ("branch.main.pushRemote", "fork"),
            ("branch.main.vscode-merge-base", "origin/main"),
            ("branch.main.gh-merge-base", "main"),
            ("remote.origin.gh-resolved", "base"),
            ("fetch.prune", "true"),
            ("commit.gpgSign", "true"),
            ("tag.gpgSign", "true"),
            ("user.signingKey", "~/.ssh/id_ed25519.pub"),
            ("gpg.format", "ssh"),
            ("gpg.ssh.allowedSignersFile", "~/.ssh/allowed_signers"),
            ("core.hooksPath", ".husky/_"),
        ];
        let repo = |name: String, keys: &[(&str, &str)]| {
            let d = tmp.path().join(name);
            std::fs::create_dir(&d).unwrap();
            git(&d, &["init", "-q", "-b", "main"]);
            std::fs::write(d.join("new"), "1").unwrap();
            for (key, value) in keys {
                git(&d, &["config", key, value]);
            }
            badges(&d)
        };
        let badges = vec![(os("new"), Badge::Untracked)];
        assert_eq!(repo("plain".into(), &[]).notes, badges, "the control");
        for (i, key) in keys.iter().enumerate() {
            assert_eq!(repo(i.to_string(), &[*key]).notes, badges, "{key:?}");
        }
        assert_eq!(repo("all".into(), &keys).notes, badges);
    }

    /// `core.hooksPath` is let through because the commands take it away.
    #[test]
    fn a_hook_in_the_folder_the_repository_names_is_never_run() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("r");
        let hooks = tmp.path().join("hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a"), "1").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "i"]);
        let hook = hooks.join("post-checkout");
        // (git runs a hook at the top of the work tree)
        std::fs::write(&hook, "#!/bin/sh\n: > HOOK\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook, PermissionsExt::from_mode(0o755)).unwrap();
        }
        let named = hooks.to_str().unwrap().replace('\\', "/");
        git(&repo, &["config", "core.hooksPath", &named]);
        let marker = repo.join("HOOK");
        // a command that has a hook, as the ones for the badges have none
        git(&repo, &["switch", "-q", "-c", "one"]);
        assert!(marker.exists(), "the control: git runs the hook");
        std::fs::remove_file(&marker).unwrap();
        let mut args = base_args(&repo);
        args.extend(["switch", "-q", "-c", "two"].map(OsString::from));
        let r = run_capture(OsStr::new("git"), &args, TIMEOUT * 10, OUTPUT_CAP).unwrap();
        assert_eq!(r.code, Some(0));
        assert!(!marker.exists(), "the guarded command ran the hook");
        assert!(badges(&repo).active);
        assert!(!marker.exists());
    }

    /// git 2.54 has hooks in its settings, which the empty hooks folder does
    /// not switch off.
    #[test]
    fn a_hook_in_the_settings_of_a_repository_refuses() {
        for key in ["hook.x.command", "hook.x.event", "hook.x.enabled"] {
            assert!(!key_is_inert(key), "{key}");
        }
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        git(tmp.path(), &["init", "-q", "-b", "main"]);
        assert!(badges(tmp.path()).active, "the control");
        git(tmp.path(), &["config", "hook.x.command", "true"]);
        assert!(!badges(tmp.path()).active);
    }

    #[test]
    fn the_keys_that_refuse_are_told_once_each() {
        assert_eq!(
            refused_keys(
                b"global\tcore.pager\nlocal\tcore.bare\nlocal\tlfs.url\nworktree\tlfs.url\nodd line\n"
            ),
            ["lfs.url", "odd line"]
        );
    }

    #[cfg(unix)]
    fn sh(script: &str, time: Duration, stop: &dyn Fn() -> bool) -> Result<Done, RunError> {
        let args = ["-c", script].map(OsString::from);
        run_until(OsStr::new("sh"), &args, (time, 1 << 20), &[], true, stop)
    }

    #[cfg(unix)]
    #[test]
    fn why_a_command_did_not_work_is_told() {
        let long = Duration::from_secs(30);
        let never = || false;
        let done = sh("echo out; echo why >&2; exit 3", long, &never).unwrap();
        assert_eq!(done.code, Some(3));
        assert_eq!(
            (&done.out[..], &done.err[..]),
            (&b"out\n"[..], &b"why\n"[..])
        );
        // more than a pipe holds must not hold the process up
        let done = sh("head -c 300000 /dev/zero >&2; echo end", long, &never).unwrap();
        assert_eq!((&done.out[..], done.err.len()), (&b"end\n"[..], ERR_CAP));
        let short = Duration::from_millis(100);
        assert_eq!(sh("sleep 30", short, &never), Err(RunError::TimedOut));
        let none = OsStr::new("hdir-no-such-program");
        let got = run_until(none, &[], (long, 1), &[], true, &never);
        assert_eq!(got, Err(RunError::Missing));
    }

    #[cfg(windows)]
    #[test]
    fn why_a_command_did_not_work_is_told_on_windows() {
        let long = Duration::from_secs(60);
        let run = |program: &str, args: &[&str], time, stop: &dyn Fn() -> bool| {
            let args: Vec<OsString> = args.iter().map(OsString::from).collect();
            run_until(OsStr::new(program), &args, (time, 1 << 20), &[], true, stop)
        };
        let done = run(
            "cmd",
            &["/C", "echo out& echo why 1>&2& exit 3"],
            long,
            &|| false,
        )
        .unwrap();
        assert_eq!(done.code, Some(3));
        let said = |b: &[u8]| String::from_utf8_lossy(b).trim().to_string();
        assert_eq!(
            (said(&done.out), said(&done.err)),
            ("out".into(), "why".into())
        );
        let slow = ["/C", "ping -n 60 127.0.0.1"];
        let brief = Duration::from_millis(300);
        assert_eq!(run("cmd", &slow, brief, &|| false), Err(RunError::TimedOut));
        let got = run("hdir-no-such-program", &[], long, &|| false);
        assert_eq!(got, Err(RunError::Missing));
    }

    /// The command starts another only when it is told to, which is after it
    /// was put into its job; that one writes to a file, and as long as it
    /// runs the file cannot be removed.
    #[cfg(windows)]
    #[test]
    fn what_a_command_started_is_ended_with_it_on_windows() {
        let tmp = tempfile::tempdir().unwrap();
        let (go, held) = (tmp.path().join("go"), tmp.path().join("held"));
        let command = format!(
            "for /L %i in (0,0,1) do @if exist {} ping -n 60 127.0.0.1>{}",
            go.display(),
            held.display()
        );
        let asked = std::cell::Cell::new(0);
        let stop = || {
            asked.set(asked.get() + 1);
            // (the first time is before the command is started)
            if asked.get() == 2 {
                std::fs::write(&go, "").unwrap();
            }
            let runs = std::fs::read(&held).is_ok_and(|text| !text.is_empty());
            assert!(!runs || std::fs::remove_file(&held).is_err(), "the control");
            runs
        };
        let args = [os("/C"), os(&command)];
        let limits = (Duration::from_secs(50), 1 << 20);
        let got = run_until(OsStr::new("cmd"), &args, limits, &[], true, &stop);
        assert_eq!(got, Err(RunError::Stopped));
        let end = Instant::now() + Duration::from_secs(20);
        while std::fs::remove_file(&held).is_err() {
            assert!(Instant::now() < end, "ping still runs");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_command_nobody_waits_for_any_more_is_ended() {
        let start = Instant::now();
        let stop = || start.elapsed() > Duration::from_millis(100);
        let got = sh("sleep 30", Duration::from_secs(30), &stop);
        assert_eq!(got, Err(RunError::Stopped));
        assert!(start.elapsed() < Duration::from_secs(10));
        let tmp = tempfile::tempdir().unwrap();
        let mark = tmp.path().join("ran");
        let script = format!(": > '{}'", mark.display());
        assert_eq!(
            sh(&script, Duration::from_secs(30), &|| true),
            Err(RunError::Stopped)
        );
        assert!(!mark.exists(), "it is not even started");
    }

    #[test]
    fn only_the_keys_of_the_repository_count() {
        assert!(config_is_inert(b""));
        assert!(config_is_inert(
            b"local\tcore.bare\nglobal\tfilter.lfs.clean\nsystem\tlfs.url\nglobal\tcore.pager\n"
        ));
        assert!(config_is_inert(b"worktree\tcore.filemode\n"));
        assert!(!config_is_inert(
            b"local\tcore.bare\nlocal\tfilter.x.clean\n"
        ));
        assert!(!config_is_inert(b"worktree\tremote.o.promisor\n"));
        assert!(!config_is_inert(b"command\tcore.fsmonitor\n"));
        assert!(!config_is_inert(b"somethingnew\tcore.bare\n"));
        assert!(!config_is_inert(b"core.bare\n"), "no scope: not trusted");
    }

    /// Apple's git gives the settings file it comes with the scope
    /// `unknown` (seen with 2.54.0, Apple Git-157).
    #[test]
    fn the_settings_apples_git_comes_with_do_not_refuse_every_repository() {
        assert!(config_is_inert(
            b"unknown\tcredential.helper\nunknown\tinit.defaultbranch\n\
global\tcredential.https://github.com.helper\nlocal\tcore.bare\n"
        ));
        // where it comes from is not known: only what `status` never uses
        for key in [
            "filter.x.clean",
            "core.fsmonitor",
            "core.sshcommand",
            "remote.o.promisor",
            "include.path",
            "credential.https://x.helper",
            "credential.usehttppath",
        ] {
            let out = format!("unknown\t{key}\nlocal\tcore.bare\n");
            assert!(!config_is_inert(out.as_bytes()), "{key}");
        }
        // and a repository does not get to name a credential helper
        assert!(!config_is_inert(b"local\tcredential.helper\n"));
    }

    #[test]
    fn filter_names_are_what_lies_between_the_first_and_the_last_dot() {
        let out = b"global\tfilter.lfs.clean\nglobal\tfilter.lfs.smudge\nsystem\tfilter.lfs.process\nglobal\tfilter.my.odd name.clean\nglobal\tfilter.a.b.c.required\n";
        assert_eq!(
            parse_filter_names(out),
            Some(vec![
                "a.b.c".to_string(),
                "lfs".to_string(),
                "my.odd name".to_string()
            ])
        );
        assert_eq!(parse_filter_names(b""), Some(vec![]));
        // not understood, or not passable as `-c name=value`
        assert_eq!(parse_filter_names(b"filter.x.clean\n"), None);
        assert_eq!(parse_filter_names(b"global\tother.x.clean\n"), None);
        assert_eq!(parse_filter_names(b"global\tfilter.a=b.clean\n"), None);
        assert_eq!(parse_filter_names(b"global\tfilter.clean\n"), None);
        // a name that is not UTF-8 would be switched off under another one
        assert_eq!(parse_filter_names(b"local\tfilter.\xff.clean\n"), None);
    }

    #[test]
    fn the_filters_query_sets_nothing_itself() {
        let a: Vec<String> = filters_args(Path::new("/r"))
            .iter()
            .map(|x| x.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            &a[a.len() - 5..],
            [
                "config",
                "--show-scope",
                "--name-only",
                "--get-regexp",
                "^filter\\."
            ]
        );
        assert!(!a.iter().any(|x| x == "-c"));
    }

    #[test]
    fn every_filter_is_switched_off_with_four_settings() {
        assert!(neutralize_args(&[]).is_empty());
        let a: Vec<String> = neutralize_args(&["lfs".into(), "my.odd name".into()])
            .iter()
            .map(|x| x.to_string_lossy().into_owned())
            .collect();
        let want: Vec<String> = [
            "lfs.clean=",
            "lfs.smudge=",
            "lfs.process=",
            "lfs.required=false",
            "my.odd name.clean=",
            "my.odd name.smudge=",
            "my.odd name.process=",
            "my.odd name.required=false",
        ]
        .iter()
        .flat_map(|k| ["-c".to_string(), format!("filter.{k}")])
        .collect();
        assert_eq!(a, want);
        // and they are part of the status command, before `status`
        let s: Vec<String> = status_args(Path::new("/r"), &["lfs".into()], &[])
            .iter()
            .map(|x| x.to_string_lossy().into_owned())
            .collect();
        let at = s.iter().position(|x| x == "filter.lfs.clean=").unwrap();
        assert!(at < s.iter().position(|x| x == "status").unwrap());
        assert_eq!(s[at - 1], "-c");
    }

    // ---- the provider with a fake git ----

    #[derive(Clone)]
    struct Fake {
        calls: Arc<Mutex<Vec<String>>>,
        now: Arc<Mutex<Instant>>,
        /// The status answer; `None` = timed out.
        status: Arc<Mutex<Result<Ran, RunError>>>,
        config: Arc<Mutex<Result<Ran, RunError>>>,
        /// The answer for the filter names.
        filters: Arc<Mutex<Ran>>,
        /// The tracked files.
        files: Arc<Mutex<Vec<u8>>>,
        files_args: Arc<Mutex<Vec<Vec<String>>>>,
        /// What the status commands were given.
        status_args: Arc<Mutex<Vec<Vec<String>>>>,
    }

    /// Its end may name a program.
    #[test]
    fn settings_over_the_limit_refuse() {
        for sub in ["config", "filters"] {
            let (git, f) = fake();
            let cut = Ran {
                code: None,
                out: Vec::new(),
                truncated: true,
            };
            if sub == "config" {
                *f.config.lock().unwrap() = Ok(cut);
            } else {
                *f.filters.lock().unwrap() = cut;
            }
            assert!(!git.fetch(Path::new("/repo")).active, "{sub}");
            assert_eq!(f.count("status"), 0);
        }
    }

    fn ran(code: i32, out: &[u8]) -> Ran {
        Ran {
            code: Some(code),
            out: out.to_vec(),
            truncated: false,
        }
    }

    fn fake() -> (Git, Fake) {
        let f = Fake {
            calls: Arc::default(),
            now: Arc::new(Mutex::new(Instant::now())),
            status: Arc::new(Mutex::new(Ok(ran(0, &z(&["## main", " M a.txt"]))))),
            config: Arc::new(Mutex::new(Ok(ran(0, b"local\tcore.bare\n")))),
            filters: Arc::new(Mutex::new(ran(1, b""))),
            files: Arc::default(),
            files_args: Arc::default(),
            status_args: Arc::default(),
        };
        let g = f.clone();
        let runner: Runner = Arc::new(move |args| {
            let mut sub = ["rev-parse", "config", "ls-files", "status"]
                .into_iter()
                .find(|s| args.iter().any(|a| a == s))
                .unwrap()
                .to_string();
            if sub == "config" && args.iter().any(|a| a == "--get-regexp") {
                sub = "filters".into();
            }
            g.calls.lock().unwrap().push(sub.clone());
            if sub == "status" {
                let a = args.iter().map(|a| a.to_string_lossy().into_owned());
                g.status_args.lock().unwrap().push(a.collect());
            }
            match sub.as_str() {
                "rev-parse" => Ok(ran(0, b"true\n\n/repo\n")),
                "config" => g.config.lock().unwrap().clone(),
                "ls-files" => {
                    let a = args.iter().map(|a| a.to_string_lossy().into_owned());
                    g.files_args.lock().unwrap().push(a.collect());
                    Ok(ran(0, &g.files.lock().unwrap()))
                }
                "filters" => Ok(g.filters.lock().unwrap().clone()),
                _ => g.status.lock().unwrap().clone(),
            }
        });
        let n = f.now.clone();
        let git = Git::new(runner, Arc::new(move || *n.lock().unwrap()));
        (git, f)
    }

    impl Fake {
        fn count(&self, sub: &str) -> usize {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .filter(|c| *c == sub)
                .count()
        }
        fn advance(&self, d: Duration) {
            *self.now.lock().unwrap() += d;
        }
    }

    fn has_a(f: &Fetched<Badge>) -> bool {
        f.notes == vec![(os("a.txt"), Badge::Modified)]
    }

    #[test]
    fn the_probe_is_kept_for_a_while_and_the_settings_are_read_every_time() {
        let (git, f) = fake();
        let d = Path::new("/repo");
        assert!(has_a(&git.fetch(d)));
        assert!(has_a(&git.fetch(d)));
        assert_eq!(
            (f.count("rev-parse"), f.count("config"), f.count("filters")),
            (1, 2, 2)
        );
        assert_eq!(f.count("status"), 2);
        git.fetch(Path::new("/repo/sub"));
        assert_eq!(f.count("rev-parse"), 2, "another folder is asked");
        f.advance(VERDICT_TTL + Duration::from_secs(1));
        git.fetch(d);
        assert_eq!((f.count("rev-parse"), f.count("config")), (3, 4));
    }

    #[test]
    fn not_a_repository_is_believed_for_a_while() {
        let asked: Arc<Mutex<usize>> = Arc::default();
        let n = asked.clone();
        let runner: Runner = Arc::new(move |_| {
            *n.lock().unwrap() += 1;
            Ok(ran(128, b""))
        });
        let now = Arc::new(Mutex::new(Instant::now()));
        let t = now.clone();
        let git = Git::new(runner, Arc::new(move || *t.lock().unwrap()));
        let d = Path::new("/plain");
        assert!(!git.fetch(d).active);
        assert!(!git.fetch(d).active);
        assert_eq!(*asked.lock().unwrap(), 1);
        *now.lock().unwrap() += VERDICT_TTL;
        git.fetch(d);
        assert_eq!(*asked.lock().unwrap(), 2);
    }

    #[test]
    fn a_repository_with_its_own_filter_is_never_asked_for_status() {
        let (git, f) = fake();
        *f.config.lock().unwrap() = Ok(ran(0, b"local\tfilter.x.clean\n"));
        let r = git.fetch(Path::new("/repo"));
        assert!(!r.active && r.notes.is_empty());
        assert_eq!(f.count("status"), 0);
    }

    #[test]
    fn the_users_own_filters_do_not_stop_it_and_a_config_error_does() {
        let (git, f) = fake();
        *f.config.lock().unwrap() = Ok(ran(0, b"global\tfilter.lfs.clean\n"));
        assert!(has_a(&git.fetch(Path::new("/repo"))));
        let (git, f) = fake();
        *f.config.lock().unwrap() = Ok(ran(129, b""));
        assert!(!git.fetch(Path::new("/repo")).active);
        assert_eq!(f.count("status"), 0);
    }

    #[test]
    fn the_users_filters_are_switched_off_in_the_status_command() {
        let (git, f) = fake();
        *f.filters.lock().unwrap() = ran(
            0,
            b"global\tfilter.lfs.clean\nsystem\tfilter.lfs.smudge\nglobal\tfilter.x.y.process\n",
        );
        assert!(has_a(&git.fetch(Path::new("/repo"))));
        let a = f.status_args.lock().unwrap()[0].clone();
        for k in [
            "filter.lfs.clean=",
            "filter.x.y.smudge=",
            "filter.lfs.required=false",
        ] {
            assert!(a.iter().any(|x| x == k), "{k} in {a:?}");
        }
    }

    #[test]
    fn filters_that_cannot_be_listed_or_named_refuse() {
        let (git, f) = fake();
        *f.filters.lock().unwrap() = ran(128, b"");
        assert!(!git.fetch(Path::new("/repo")).active);
        let (git, f) = fake();
        *f.filters.lock().unwrap() = ran(0, b"global\tfilter.a=b.clean\n");
        assert!(!git.fetch(Path::new("/repo")).active);
        assert_eq!(f.count("status"), 0);
    }

    #[test]
    fn a_late_answer_keeps_the_last_good_one_and_git_is_left_alone_for_a_while() {
        let (git, f) = fake();
        let d = Path::new("/repo");
        assert!(has_a(&git.fetch(d)));
        *f.status.lock().unwrap() = Err(RunError::TimedOut);
        let r = git.fetch(d);
        assert!(has_a(&r) && r.active, "the badges stay");
        assert_eq!(f.count("status"), 2);
        // backoff: not asked again, still the same answer
        f.advance(Duration::from_secs(10));
        assert!(has_a(&git.fetch(d)));
        assert_eq!(f.count("status"), 2);
        // another folder of the same repository is left alone too
        git.fetch(Path::new("/repo/sub"));
        assert_eq!(f.count("status"), 2);
        // later it is asked again
        f.advance(BACKOFF);
        *f.status.lock().unwrap() = Ok(ran(0, &z(&["## main", "?? n"])));
        let r = git.fetch(d);
        assert_eq!(r.notes, vec![(os("n"), Badge::Untracked)]);
        assert_eq!(f.count("status"), 3);
    }

    #[test]
    fn a_late_answer_with_nothing_before_is_no_badges() {
        let (git, f) = fake();
        *f.status.lock().unwrap() = Err(RunError::TimedOut);
        let r = git.fetch(Path::new("/repo"));
        assert!(!r.active && r.notes.is_empty());
    }

    #[test]
    fn a_cut_output_is_read_up_to_its_last_whole_record() {
        let (git, f) = fake();
        let mut out = z(&["## main", " M a.txt"]);
        out.extend_from_slice(b"?? half-writ");
        *f.status.lock().unwrap() = Ok(Ran {
            code: None,
            out,
            truncated: true,
        });
        let r = git.fetch(Path::new("/repo"));
        assert!(has_a(&r) && r.active, "{r:?}");
        let told = r.note.unwrap();
        assert_eq!(told, note(0, true).unwrap());
        assert!(note(2, true).unwrap().ends_with(&format!(" · {told}")));
        assert_eq!(note(0, false), None);
    }

    #[test]
    fn half_an_answer_is_asked_again_soon() {
        let (git, f) = fake();
        let d = Path::new("/repo");
        assert!(has_a(&git.fetch(d)));
        *f.status.lock().unwrap() = Err(RunError::NoEnd);
        assert!(has_a(&git.fetch(d)));
        *f.status.lock().unwrap() = Ok(ran(0, &z(&["## main"])));
        assert!(has_a(&git.fetch(d)), "not at once");
        f.advance(BACKOFF_NO_END);
        assert!(git.fetch(d).notes.is_empty());
    }

    #[test]
    fn a_repository_whose_settings_do_not_come_is_left_alone_as_a_whole() {
        let (git, f) = fake();
        *f.config.lock().unwrap() = Err(RunError::TimedOut);
        git.fetch(Path::new("/repo/sub"));
        git.fetch(Path::new("/repo"));
        git.fetch(Path::new("/repo/other"));
        assert_eq!(f.count("config"), 1);
        // not even asked where it is, from any folder that was there
        let probes = f.count("rev-parse");
        git.fetch(Path::new("/repo/sub"));
        git.fetch(Path::new("/repo/other"));
        assert_eq!(f.count("rev-parse"), probes);
        f.advance(BACKOFF);
        git.fetch(Path::new("/repo/sub"));
        assert_eq!(f.count("config"), 2);
    }

    #[test]
    fn the_settings_that_refuse_come_with_their_values() {
        let out = b"global\0alias.x\n!y\0local\0core.bare\nfalse\0local\0core.sshcommand\na b\nc\0\
                    worktree\0diff.novalue\0local\0lfs.url\n\0";
        let got = refused_settings(out);
        let of = |scope: &str, key: &str, value: Option<&str>| Setting {
            scope: scope.into(),
            key: key.into(),
            value: value.map(Into::into),
        };
        assert_eq!(
            got,
            [
                of("local", "core.sshcommand", Some("a b\nc")),
                of("worktree", "diff.novalue", None),
                of("local", "lfs.url", Some("")),
            ]
        );
        assert!(refused_settings(b"").is_empty());
        // what is not understood is not known
        assert_eq!(refused_settings(b"local\0core.bare\nx\0odd\0").len(), 1);
    }

    #[test]
    fn what_has_arrived_is_read_before_the_answer_is_given_up() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        // git ended at 900 of 1000: at the limit there is still something
        assert!(!gave_up(at(1000), at(900), at(1000), false, GRACE));
        assert!(gave_up(at(1000), at(900), at(1000), true, GRACE));
        // with time left, five seconds after its end
        assert!(!gave_up(at(5000), at(100), at(9000), true, GRACE));
        assert!(gave_up(at(5100), at(100), at(9000), true, GRACE));
        // a stray child that goes on writing does not hold it for ever
        assert!(!gave_up(at(1999), at(900), at(1000), false, GRACE));
        assert!(gave_up(at(2000), at(900), at(1000), false, GRACE));
    }

    /// (what the tests above call a late answer)
    #[cfg(unix)]
    #[test]
    fn an_answer_without_its_end_is_none_for_the_badges() {
        let args = [os("-c"), os("sleep 8 & echo hi")];
        let long = Duration::from_secs(5);
        assert!(run_capture(OsStr::new("sh"), &args, long, 1000).is_none());
    }

    /// `git replace` puts another commit in the place of HEAD: only reading
    /// by it would make up staged changes.
    #[test]
    fn a_replaced_commit_makes_no_changes_up() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        git(d, &["init", "-q", "-b", "main"]);
        for text in ["1", "2"] {
            std::fs::write(d.join("f"), text).unwrap();
            git(d, &["add", "f"]);
            git(d, &["commit", "-q", "-m", text]);
        }
        git(d, &["replace", "HEAD", "HEAD~1"]);
        let r = badges(d);
        assert!(r.active && r.notes.is_empty(), "{r:?}");
    }

    #[test]
    fn git_is_looked_for_in_absolute_path_folders_only() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        std::fs::write(b.join("git.exe"), "").unwrap();
        let path =
            std::env::join_paths([PathBuf::from("."), PathBuf::from("rel"), a, b.clone()]).unwrap();
        assert_eq!(
            find_in_path("git", &path, &[".exe", ".cmd"]),
            Some(b.join("git.exe"))
        );
        assert_eq!(find_in_path("git", &path, &[".cmd"]), None);
        // a file in the current folder is not found through a relative entry
        let rel = std::env::join_paths([PathBuf::from(".")]).unwrap();
        assert_eq!(find_in_path("Cargo", &rel, &[".toml"]), None);
    }

    // ---- repositories in cloud folders (HDIR-327) ----

    /// `<temp>/repo` with a skeleton of a repository, the fake git, and the
    /// paths (inside it) that are not downloaded.
    struct Cloudy {
        _tmp: tempfile::TempDir,
        dir: PathBuf,
        git: Git,
        f: Fake,
        away: Arc<Mutex<Vec<PathBuf>>>,
        asked: Arc<Mutex<Vec<PathBuf>>>,
    }

    fn cloudy(synced: bool, files: &[&str]) -> Cloudy {
        let tmp = tempfile::tempdir().unwrap();
        // (as git spells it: the temp folder may be behind a link)
        let dir = crate::cloud::resolved(tmp.path()).join("repo");
        for d in ["refs/heads", "objects/pack", "info"] {
            std::fs::create_dir_all(dir.join(".git").join(d)).unwrap();
        }
        std::fs::write(dir.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        for n in ["config", "index", "refs/heads/main", "objects/pack/p.pack"] {
            std::fs::write(dir.join(".git").join(n), "").unwrap();
        }
        let (git, f) = fake();
        *f.files.lock().unwrap() = z(files);
        let away: Arc<Mutex<Vec<PathBuf>>> = Arc::default();
        let asked: Arc<Mutex<Vec<PathBuf>>> = Arc::default();
        let (a, k) = (away.clone(), asked.clone());
        let git = git.with_cloud(Some(Ask {
            synced: Arc::new(move |_| synced),
            away: Arc::new(move |p| {
                k.lock().unwrap().push(p.to_path_buf());
                a.lock().unwrap().iter().any(|x| x == p)
            }),
            listed: None,
        }));
        Cloudy {
            _tmp: tmp,
            dir,
            git,
            f,
            away,
            asked,
        }
    }

    impl Cloudy {
        fn set_away(&self, names: &[&str]) {
            *self.away.lock().unwrap() = names.iter().map(|n| self.dir.join(n)).collect();
        }
        fn fetch(&self) -> Fetched<Badge> {
            crate::i18n::with_lang(crate::i18n::Lang::Ko, || self.git.fetch(&self.dir))
        }
        fn calls(&self) -> Vec<String> {
            std::mem::take(&mut *self.f.calls.lock().unwrap())
        }
        /// No status was run, and the panel says `why`.
        fn assert_skipped(&self, why: &str) {
            let got = self.fetch();
            assert_eq!(self.f.count("status"), 0, "{why}");
            assert_eq!(got.note.as_deref(), Some(why));
            assert!(got.active && got.complete && got.notes.is_empty() && got.label.is_none());
        }
    }

    const PLAIN_CALLS: [&str; 4] = ["rev-parse", "config", "filters", "status"];
    const AWAY: &str = "git: 내려받지 않은 파일";
    const MANY: &str = "git: 확인할 파일이 많음";

    #[test]
    fn on_linux_and_outside_cloud_folders_git_runs_as_it_did() {
        assert!(Ask::on(crate::cloud::Os::Linux).is_none());
        assert!(Ask::on(crate::cloud::Os::Mac).is_some());
        let (git, f) = fake();
        let dir = tempfile::tempdir().unwrap();
        assert!(has_a(&git.fetch(dir.path())));
        assert_eq!(*f.calls.lock().unwrap(), PLAIN_CALLS);
        let plain = f.status_args.lock().unwrap()[0].len();

        let c = cloudy(false, &["a.txt"]);
        c.set_away(&["a.txt", ".git/index"]);
        let got = c.fetch();
        assert!(has_a(&got) && got.note.is_none());
        assert_eq!(c.calls(), PLAIN_CALLS);
        assert_eq!(c.f.status_args.lock().unwrap()[0].len(), plain);
        assert!(c.asked.lock().unwrap().is_empty());
    }

    #[test]
    fn a_downloaded_repository_in_a_cloud_folder_gets_all_its_badges() {
        let c = cloudy(true, &["a.txt", "sub/b.txt"]);
        let got = c.fetch();
        assert!(has_a(&got) && got.note.is_none());
        assert_eq!(got.label.as_deref(), Some("main"));
        assert_eq!(
            c.calls(),
            [
                "rev-parse",
                "config",
                "filters",
                "ls-files",
                "config",
                "filters",
                "status"
            ]
        );
        let asked = c.asked.lock().unwrap().clone();
        for n in [
            ".git/HEAD",
            ".git/config",
            ".git/index",
            ".git/packed-refs",
            ".git/info/exclude",
            ".git/refs/heads/main",
            ".git/objects/pack/p.pack",
            ".gitignore",
            ".gitattributes",
            "a.txt",
            "sub",
            "sub/b.txt",
        ] {
            assert!(asked.contains(&c.dir.join(n)), "{n}: {asked:?}");
        }
        let status = c.f.status_args.lock().unwrap()[0].clone();
        assert_eq!(status[status.len() - 2..], ["--", "."]);
    }

    #[test]
    fn a_few_files_that_are_away_are_left_out_and_counted() {
        let c = cloudy(true, &["a.txt", "big *.bin", "sub/[x].bin"]);
        c.set_away(&["big *.bin", "sub/[x].bin"]);
        let got = c.fetch();
        assert!(has_a(&got));
        assert_eq!(got.label.as_deref(), Some("main"));
        assert_eq!(got.note.as_deref(), Some("2개 제외"));
        let status = c.f.status_args.lock().unwrap()[0].clone();
        assert_eq!(
            status[status.len() - 3..],
            [
                ".",
                ":(exclude,literal)big *.bin",
                ":(exclude,literal)sub/[x].bin"
            ]
        );
    }

    #[test]
    fn too_many_files_away_for_a_command_line_skip_the_status() {
        let names = |n: usize, len: usize| -> Vec<String> {
            (0..n).map(|i| format!("{i:0len$}")).collect()
        };
        for (n, len, runs) in [(100, 5, true), (101, 5, false), (90, 200, false)] {
            let names = names(n, len);
            let names: Vec<&str> = names.iter().map(String::as_str).collect();
            let c = cloudy(true, &names);
            c.set_away(&names);
            if runs {
                assert_eq!(c.fetch().note.as_deref(), Some("100개 제외"));
            } else {
                c.assert_skipped(AWAY);
            }
        }
    }

    #[test]
    fn what_git_reads_in_any_case_skips_the_status() {
        // in `.git`: not even the first question is asked
        for n in [
            ".git",
            ".git/HEAD",
            ".git/config",
            ".git/index",
            ".git/packed-refs",
            ".git/info",
            ".git/info/exclude",
            ".git/refs",
            ".git/refs/heads",
            ".git/refs/heads/main",
            ".git/objects",
            ".git/objects/pack",
            ".git/objects/pack/p.pack",
            // the upstream (ahead and behind), other places of objects, a
            // split index
            ".git/refs/remotes/origin/main",
            ".git/objects/info",
            ".git/objects/info/alternates",
            ".git/objects/info/commit-graph",
            ".git/sharedindex.0a",
            ".gitignore",
            ".gitattributes",
        ] {
            let c = cloudy(true, &["a.txt"]);
            std::fs::write(c.dir.join(".git/sharedindex.0a"), "").unwrap();
            c.set_away(&[n]);
            c.assert_skipped(AWAY);
            assert!(c.calls().is_empty(), "{n}");
        }
        // git opens a folder that is left out all the same
        for n in [
            "sub",
            "sub/deep",
            "sub/deep/.gitignore",
            "sub/.gitattributes",
        ] {
            let c = cloudy(
                true,
                &["a.txt", "sub/.gitattributes", "sub/deep/.gitignore"],
            );
            c.set_away(&[n]);
            c.assert_skipped(AWAY);
            assert_eq!(c.f.count("ls-files"), 1);
            if n == "sub" {
                // nor is anything in it asked about: that would list it
                let asked = c.asked.lock().unwrap();
                assert!(!asked.iter().any(|p| p.starts_with(c.dir.join("sub/deep"))));
            }
        }
    }

    #[test]
    fn a_folder_below_the_top_asks_about_the_ignore_files_above() {
        let mut c = cloudy(true, &["a.txt"]);
        c.set_away(&[".gitignore"]);
        c.dir = c.dir.join("sub");
        std::fs::create_dir(&c.dir).unwrap();
        c.assert_skipped(AWAY);
    }

    /// On Windows only a listing tells of some marks, and looking at such an
    /// entry in another way opens it.
    #[test]
    fn a_git_folder_is_asked_about_before_it_is_looked_at() {
        let c = cloudy(true, &["a.txt"]);
        let below = c.dir.join("sub/deep");
        std::fs::create_dir_all(&below).unwrap();
        c.git.fetch(&below);
        let asked = c.asked.lock().unwrap().clone();
        let want = ["sub/deep/.git", "sub/.git", ".git"].map(|n| c.dir.join(n));
        assert_eq!(asked[..3], want);
    }

    #[test]
    fn a_folder_that_is_only_named_git_is_passed_over_as_git_does() {
        let c = cloudy(true, &["a.txt"]);
        c.set_away(&[".git/index"]);
        let below = c.dir.join("sub");
        std::fs::create_dir_all(below.join(".git")).unwrap();
        assert!(c.git.fetch(&below).note.is_some());
        assert!(c.calls().is_empty());
    }

    /// The panel keeps the name of the link; git goes by the real folder.
    #[cfg(unix)]
    #[test]
    fn a_link_into_a_repository_is_asked_about_where_it_leads() {
        let c = cloudy(true, &["a.txt"]);
        c.set_away(&[".git/index"]);
        std::fs::create_dir(c.dir.join("sub")).unwrap();
        let link = c._tmp.path().join("link");
        std::os::unix::fs::symlink(c.dir.join("sub"), &link).unwrap();
        let got = c.git.fetch(&link);
        assert!(got.note.is_some() && c.calls().is_empty(), "{got:?}");
    }

    /// Nothing in `.git` is waited for: the only worker reads it.
    #[cfg(unix)]
    #[test]
    fn a_pipe_in_place_of_a_file_of_git_does_not_hold_the_worker_up() {
        for name in [".git", ".git/HEAD", ".git/commondir"] {
            let c = cloudy(true, &["a.txt"]);
            let pipe = c.dir.join(name);
            if name == ".git" {
                std::fs::remove_dir_all(&pipe).unwrap();
            } else {
                let _ = std::fs::remove_file(&pipe);
            }
            let made = std::process::Command::new("mkfifo").arg(&pipe).status();
            assert!(made.unwrap().success());
            let (tx, rx) = std::sync::mpsc::channel();
            let dir = c.dir.clone();
            let git = c.git;
            std::thread::spawn(move || tx.send(git.fetch(&dir)));
            rx.recv_timeout(Duration::from_secs(20)).expect(name);
        }
    }

    /// git opens a submodule although it is left out, and reads of a link
    /// only where it leads.
    #[test]
    fn a_submodule_that_is_away_skips_and_a_link_to_such_a_file_does_not() {
        let c = cloudy(true, &["a.txt", "module"]);
        std::fs::create_dir(c.dir.join("module")).unwrap();
        c.set_away(&["module"]);
        c.assert_skipped(AWAY);
        #[cfg(unix)]
        {
            let c = cloudy(true, &["a.txt", "link"]);
            std::os::unix::fs::symlink("/x", c.dir.join("link")).unwrap();
            c.set_away(&["link"]);
            let got = c.fetch();
            assert!(has_a(&got) && got.note.is_none(), "{got:?}");
        }
    }

    #[test]
    fn nothing_is_started_for_a_folder_that_was_left() {
        // (the three questions about the repository are one step)
        // (in a cloud folder they are asked again after the listing: 6)
        for (left_after, ran) in [(0, 0), (1, 3), (3, 3), (4, 4), (5, 6), (7, 7)] {
            let c = cloudy(true, &["a.txt"]);
            let calls = c.f.calls.clone();
            let stop = move || calls.lock().unwrap().len() >= left_after;
            let got = c.git.fetch_until(&c.dir, &stop);
            assert_eq!(c.calls().len(), ran, "{left_after}");
            assert_eq!(got.active, ran == 7);
        }
    }

    /// Looking for a computer that does not answer takes long, and nothing
    /// ends it.
    #[cfg(windows)]
    #[test]
    fn a_git_file_that_names_another_computer_is_not_followed() {
        for to in [
            r"\\hdir-no-such\share\x",
            "//hdir-no-such/share/x",
            r"\\.\UNC\hdir-no-such\share\x",
        ] {
            let c = cloudy(true, &["a.txt"]);
            std::fs::remove_dir_all(c.dir.join(".git")).unwrap();
            std::fs::write(c.dir.join(".git"), format!("gitdir: {to}\n")).unwrap();
            c.assert_skipped(AWAY);
            assert!(c.calls().is_empty());
            let asked = c.asked.lock().unwrap();
            assert!(
                asked
                    .iter()
                    .all(|p| !p.to_string_lossy().contains("no-such"))
            );
        }
    }

    #[test]
    fn the_provider_hands_on_that_the_folder_was_left() {
        let c = cloudy(true, &["a.txt"]);
        let (dir, calls) = (c.dir.clone(), c.f.calls.clone());
        let p = provider_of(c.git);
        assert_eq!(p(&dir, &[], &|| true), Fetched::inactive());
        assert!(calls.lock().unwrap().is_empty());
        assert!(has_a(&p(&dir, &[], &|| false)));
    }

    /// A linked work tree: `.git` is a file that names the folder.
    #[test]
    fn the_folders_a_git_file_names_are_asked_about() {
        for away in [
            "main/.git/worktrees/w/index",
            "main/.git/refs/heads/main",
            // the way there as well
            "main",
            "main/.git/worktrees",
        ] {
            let c = cloudy(true, &["a.txt"]);
            let tmp = c._tmp.path();
            std::fs::create_dir(tmp.join("main")).unwrap();
            std::fs::rename(c.dir.join(".git"), tmp.join("main/.git")).unwrap();
            let own = tmp.join("main/.git/worktrees/w");
            std::fs::create_dir_all(&own).unwrap();
            std::fs::write(own.join("HEAD"), "ref: refs/heads/main\n").unwrap();
            std::fs::write(own.join("commondir"), "../..\n").unwrap();
            std::fs::write(c.dir.join(".git"), "gitdir: ../main/.git/worktrees/w\n").unwrap();
            let got = c.fetch();
            assert!(got.note.is_none(), "{got:?}");
            c.f.calls.lock().unwrap().clear();
            c.f.advance(VERDICT_TTL + Duration::from_secs(1));
            let want = away.rsplit('/').next().unwrap();
            // however the way there is spelled
            let ends = Arc::new(want.to_string());
            let git = Git::new(c.git.runner.clone(), c.git.clock.clone()).with_cloud(Some(Ask {
                synced: Arc::new(|_| true),
                away: Arc::new(move |p| p.ends_with(ends.as_str())),
                listed: None,
            }));
            let got = crate::i18n::with_lang(crate::i18n::Lang::Ko, || git.fetch(&c.dir));
            assert_eq!(got.note.as_deref(), Some(AWAY), "{away}");
            assert!(c.calls().is_empty());
        }
    }

    #[test]
    fn a_repository_too_big_to_ask_about_is_not_asked() {
        let names: Vec<String> = (0..crate::gitcloud::MAX_ASKED + 1)
            .map(|i| i.to_string())
            .collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let c = cloudy(true, &names);
        c.assert_skipped(MANY);
        // told at once from their number
        assert!(c.asked.lock().unwrap().len() < 100);

        // or too slow
        let c = cloudy(true, &["a", "b", "c", "d", "e"]);
        let now = c.f.now.clone();
        let Cloudy { dir, f, .. } = &c;
        let git = Git::new(c.git.runner.clone(), c.git.clock.clone()).with_cloud(Some(Ask {
            synced: Arc::new(|_| true),
            away: Arc::new(move |_| {
                *now.lock().unwrap() += Duration::from_millis(200);
                false
            }),
            listed: None,
        }));
        let got = crate::i18n::with_lang(crate::i18n::Lang::Ko, || git.fetch(dir));
        assert_eq!(got.note.as_deref(), Some(MANY));
        assert_eq!(f.count("status"), 0);
    }

    #[test]
    fn what_was_found_is_kept_for_a_while() {
        let c = cloudy(true, &["a.txt", "b"]);
        c.set_away(&["b"]);
        c.fetch();
        let asked = c.asked.lock().unwrap().len();
        assert!(asked > 0);
        assert_eq!(c.fetch().note.as_deref(), Some("1개 제외"));
        assert_eq!(c.asked.lock().unwrap().len(), asked);
        assert_eq!((c.f.count("ls-files"), c.f.count("status")), (1, 2));
        // downloaded by now, and the user reads the folder again
        c.set_away(&[]);
        c.f.advance(FILES_TTL + Duration::from_secs(1));
        assert!(FILES_TTL <= Duration::from_secs(5));
        assert!(c.fetch().note.is_none());
        assert_eq!(c.f.count("ls-files"), 2);
    }

    #[test]
    fn leaving_the_folder_stops_the_questions_and_nothing_is_kept() {
        let c = cloudy(true, &["a", "b", "c"]);
        let asked = c.asked.clone();
        let got = c
            .git
            .fetch_until(&c.dir, &|| asked.lock().unwrap().len() >= 3);
        assert_eq!(got, Fetched::inactive());
        assert_eq!(c.asked.lock().unwrap().len(), 3);
        assert_eq!(c.f.count("status"), 0);
        assert!(has_a(&c.fetch()));
    }

    #[test]
    fn the_list_of_tracked_files_is_as_guarded_as_the_status() {
        let c = cloudy(true, &["a.txt"]);
        *c.f.filters.lock().unwrap() = ran(0, b"global\tfilter.lfs.clean\n");
        c.fetch();
        let list = c.f.files_args.lock().unwrap()[0].clone();
        let at = list.iter().position(|a| a == "ls-files").unwrap();
        for guard in [
            "core.fsmonitor=false",
            "protocol.allow=never",
            "core.hooksPath=/dev/null",
            "--no-optional-locks",
            "filter.lfs.clean=",
            "filter.lfs.process=",
        ] {
            assert!(list[..at].iter().any(|a| a == guard), "{guard}: {list:?}");
        }
        assert_eq!(list[at..], ["ls-files", "-z", "--", "."]);
        // a repository that names programs is asked nothing
        let c = cloudy(true, &["a.txt"]);
        *c.f.config.lock().unwrap() = Ok(ran(0, b"local\tfilter.x.clean\n"));
        assert!(!c.fetch().active);
        assert_eq!((c.f.count("ls-files"), c.f.count("status")), (0, 0));
    }

    /// Windows takes as long for one file as for a whole folder.
    #[test]
    fn where_a_listing_tells_of_all_files_each_folder_is_listed_once() {
        let names = [
            "a.txt",
            "Big.bin",
            "gone/c",
            "gone/deep/c",
            "sub/b",
            "sub/c",
            "sub/deep/d",
        ];
        let c = cloudy(true, &names);
        let lists: Arc<Mutex<Vec<PathBuf>>> = Arc::default();
        let l = lists.clone();
        let mut ask = c.git.cloud.clone().unwrap();
        // (an index may spell a name in another case than the disk)
        ask.listed = Some(Arc::new(move |d| {
            l.lock().unwrap().push(d.to_path_buf());
            // `gone` is a link now: what the index has below it is not there
            let looks = [
                ("big.bin", Look::AwayFile),
                ("c", Look::AwayFile),
                ("gone", Look::Link),
            ];
            Ok(looks.map(|(n, l)| (n.to_string(), l)).into())
        }));
        let git = Git::new(c.git.runner.clone(), c.git.clock.clone()).with_cloud(Some(ask));
        let got = crate::i18n::with_lang(crate::i18n::Lang::Ko, || git.fetch(&c.dir));
        assert_eq!(got.note.as_deref(), Some("2개 제외"));
        let want = ["", "sub", "sub/deep"].map(|n| c.dir.join(n));
        assert_eq!(*lists.lock().unwrap(), want);
        let asked = c.asked.lock().unwrap();
        assert!(!asked.iter().any(|p| p.starts_with(c.dir.join("sub"))));
        drop(asked);

        // a folder that is away is told by its parent, and not listed
        let l = lists.clone();
        l.lock().unwrap().clear();
        let mut ask = c.git.cloud.clone().unwrap();
        ask.listed = Some(Arc::new(move |d| {
            l.lock().unwrap().push(d.to_path_buf());
            Ok([("sub".to_string(), Look::AwayFolder)].into())
        }));
        let git = Git::new(c.git.runner.clone(), c.git.clock.clone()).with_cloud(Some(ask));
        let got = crate::i18n::with_lang(crate::i18n::Lang::Ko, || git.fetch(&c.dir));
        assert_eq!(got.note.as_deref(), Some(AWAY));
        let lists = lists.lock().unwrap();
        assert!(!lists.iter().any(|p| p.starts_with(c.dir.join("sub"))));
    }

    /// `c`'s repository asked about by another [`Ask`].
    fn ask_with(c: &Cloudy, change: impl FnOnce(&mut Ask)) -> Fetched<Badge> {
        let mut ask = c.git.cloud.clone().unwrap();
        change(&mut ask);
        let git = Git::new(c.git.runner.clone(), c.git.clock.clone()).with_cloud(Some(ask));
        crate::i18n::with_lang(crate::i18n::Lang::Ko, || git.fetch(&c.dir))
    }

    const UNKNOWN: &str = "git: 확인할 수 없음";

    #[test]
    fn a_folder_that_cannot_be_listed_is_not_taken_as_there() {
        use std::io::ErrorKind;
        for (kind, note) in [
            (ErrorKind::PermissionDenied, Some(UNKNOWN)),
            (ErrorKind::Other, Some(UNKNOWN)),
            // deleted, or a file by now: git finds nothing to read there
            (ErrorKind::NotFound, None),
            (ErrorKind::NotADirectory, None),
        ] {
            let c = cloudy(true, &["a.txt", "sub/b"]);
            let got = ask_with(&c, |ask| {
                ask.listed = Some(Arc::new(move |d| {
                    if d.ends_with("sub") {
                        return Err(kind.into());
                    }
                    Ok(HashMap::new())
                }));
            });
            assert_eq!(got.note.as_deref(), note, "{kind:?}");
            assert_eq!(c.f.count("status"), usize::from(note.is_none()));
        }
    }

    #[test]
    fn a_junction_git_would_go_into_stops_it() {
        for (names, note) in [
            (["a.txt", "sub/b"], Some(UNKNOWN)),
            // nothing tracked is in it
            (["a.txt", "b"], None),
        ] {
            let c = cloudy(true, &names);
            let got = ask_with(&c, |ask| {
                ask.listed = Some(Arc::new(|_| Ok([("sub".into(), Look::Junction)].into())));
            });
            assert_eq!(got.note.as_deref(), note, "{names:?}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_real_junction_is_told_from_the_folders_beside_it() {
        let tmp = tempfile::tempdir().unwrap();
        for d in ["dir", "to"] {
            std::fs::create_dir(tmp.path().join(d)).unwrap();
        }
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J", "Jump", "to"])
            .current_dir(tmp.path())
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        let ask = Ask::on(crate::cloud::Os::Windows).unwrap();
        let got = ask.listed.unwrap()(tmp.path()).unwrap();
        assert_eq!(got, [("jump".to_string(), Look::Junction)].into());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_named_git_is_judged_by_where_it_leads() {
        use std::os::unix::fs::symlink;
        // to nothing: git passes over it, as if it were not there
        for synced in [true, false] {
            let c = cloudy(synced, &["a.txt"]);
            let below = c.dir.join("below");
            std::fs::create_dir(&below).unwrap();
            symlink("gone", below.join(".git")).unwrap();
            let got = c.git.fetch(&below);
            assert!(has_a(&got) && got.note.is_none(), "{got:?}");
        }
        // into a cloud folder
        let c = cloudy(true, &["a.txt"]);
        let cloud = c.dir.parent().unwrap().join("cloud");
        std::fs::create_dir(&cloud).unwrap();
        std::fs::rename(c.dir.join(".git"), cloud.join("git")).unwrap();
        symlink("../cloud/git", c.dir.join(".git")).unwrap();
        let got = ask_with(&c, |ask| {
            ask.synced = Arc::new(move |p| p.starts_with(&cloud));
            ask.away = Arc::new(|p| p.ends_with("index"));
        });
        assert_eq!(got.note.as_deref(), Some(AWAY));
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_of_git_that_cannot_be_listed_stops_it() {
        use std::os::unix::fs::PermissionsExt;
        let c = cloudy(true, &["a.txt"]);
        let packs = c.dir.join(".git/objects/pack");
        let mode = |m| std::fs::set_permissions(&packs, std::fs::Permissions::from_mode(m));
        mode(0).unwrap();
        if std::fs::read_dir(&packs).is_err() {
            c.assert_skipped(UNKNOWN);
        }
        mode(0o755).unwrap();
    }

    #[test]
    fn a_git_file_that_cannot_be_read_stops_it() {
        let long = format!("gitdir: {}\n", "x/".repeat(3000));
        let files: [(&str, &[u8]); 4] = [
            (".git", b"gitdir: \xff\xfe\n"),
            (".git", long.as_bytes()),
            (".git/HEAD", b"\xff\n"),
            (".git/commondir", b"\xff\n"),
        ];
        for (name, text) in files {
            let c = cloudy(true, &["a.txt"]);
            if name == ".git" {
                std::fs::remove_dir_all(c.dir.join(name)).unwrap();
            }
            std::fs::write(c.dir.join(name), text).unwrap();
            c.assert_skipped(UNKNOWN);
        }
        // read, and nothing that names a folder: git says what it is
        let c = cloudy(true, &["a.txt"]);
        std::fs::remove_dir_all(c.dir.join(".git")).unwrap();
        std::fs::write(c.dir.join(".git"), "hello").unwrap();
        assert!(has_a(&c.fetch()));
    }

    #[cfg(unix)]
    #[test]
    fn a_git_file_that_is_a_pipe_stops_it() {
        use std::os::unix::ffi::OsStrExt;
        for synced in [true, false] {
            let c = cloudy(synced, &["a.txt"]);
            let dot = c.dir.join(".git");
            std::fs::remove_dir_all(&dot).unwrap();
            let path = std::ffi::CString::new(dot.as_os_str().as_bytes()).unwrap();
            // SAFETY: `path` is NUL-terminated.
            assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
            c.assert_skipped(UNKNOWN);
        }
    }

    /// A work tree outside of cloud folders, and its repository in one.
    #[test]
    fn a_work_tree_that_leads_into_a_cloud_folder_is_asked_about() {
        // where git's own folder of the work tree is, and what it shares
        for (own, common, cloud) in [
            ("cloud/main/.git/worktrees/w", "../..", true),
            ("near/w", "../../cloud/main/.git", true),
            ("near/main/.git/worktrees/w", "../..", false),
        ] {
            let c = cloudy(true, &["a.txt"]);
            let tmp = c.dir.parent().unwrap().to_path_buf();
            let main = tmp.join(if cloud { "cloud/main" } else { "near/main" });
            std::fs::create_dir_all(&main).unwrap();
            std::fs::rename(c.dir.join(".git"), main.join(".git")).unwrap();
            let own = tmp.join(own);
            std::fs::create_dir_all(&own).unwrap();
            std::fs::write(own.join("HEAD"), "ref: refs/heads/main\n").unwrap();
            std::fs::write(own.join("commondir"), format!("{common}\n")).unwrap();
            let line = format!("gitdir: {}\n", own.display());
            std::fs::write(c.dir.join(".git"), line).unwrap();
            let got = ask_with(&c, |ask| {
                let root = tmp.join("cloud");
                ask.synced = Arc::new(move |p| p.starts_with(&root));
                ask.away = Arc::new(|p| p.ends_with("objects/pack/p.pack"));
            });
            assert_eq!(got.note.as_deref(), cloud.then_some(AWAY), "{own:?}");
            let calls: &[&str] = if cloud { &[] } else { &PLAIN_CALLS };
            assert_eq!(c.calls(), calls);
        }
    }

    #[test]
    fn a_repository_outside_of_cloud_folders_is_asked_about_once() {
        let c = cloudy(true, &["a.txt"]);
        let asked: Arc<Mutex<Vec<PathBuf>>> = Arc::default();
        let a = asked.clone();
        let got = ask_with(&c, |ask| {
            ask.synced = Arc::new(move |p| {
                a.lock().unwrap().push(p.to_path_buf());
                false
            });
        });
        assert!(has_a(&got) && got.note.is_none());
        assert_eq!(*asked.lock().unwrap(), std::slice::from_ref(&c.dir));
        assert!(c.asked.lock().unwrap().is_empty());
    }

    #[test]
    fn the_list_of_a_sparse_checkout_is_asked_about() {
        let c = cloudy(true, &["a.txt"]);
        c.set_away(&[".git/info/sparse-checkout"]);
        c.assert_skipped(AWAY);
    }

    #[test]
    fn the_room_on_the_command_line_is_shared_with_the_other_arguments() {
        // (each filter is switched off by four arguments)
        let filters: String = (0..60)
            .map(|i| format!("global\tfilter.{}{i}.clean\n", "f".repeat(100)))
            .collect();
        let c = cloudy(true, &["a.txt", "b"]);
        *c.f.filters.lock().unwrap() = ran(0, filters.as_bytes());
        assert!(has_a(&c.fetch()), "nothing to leave out");
        c.f.calls.lock().unwrap().clear();
        c.f.advance(VERDICT_TTL + Duration::from_secs(1));
        c.set_away(&["b"]);
        c.assert_skipped(AWAY);
    }

    #[cfg(unix)]
    #[test]
    fn the_places_and_paths_of_the_users_environment_do_not_reach_git() {
        let names = [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_COMMON_DIR",
            "GIT_OBJECT_DIRECTORY",
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            "GIT_LITERAL_PATHSPECS",
            "GIT_GLOB_PATHSPECS",
            "GIT_NOGLOB_PATHSPECS",
            "GIT_ICASE_PATHSPECS",
            // (set, to none: the user's `protocol.file.allow` would win over
            // `protocol.allow`)
            "GIT_ALLOW_PROTOCOL",
        ];
        // no folder has this in its name: `env` also prints paths (PWD)
        let marker = "not-for-git-5c1e9a7f42d8b063";
        let mut envs: Vec<_> = names.map(|n| (os(n), os(marker))).into();
        // (as PWD reads for a clone in a folder of such a name: it passes)
        envs.push((os("HDIR_CLONE"), os("/work/hdir-test/hdir")));
        let r = run_capture_env(OsStr::new("env"), &[], TIMEOUT * 10, 1 << 20, &envs).unwrap();
        let out = String::from_utf8_lossy(&r.out).into_owned();
        assert!(out.contains("GIT_OPTIONAL_LOCKS=0"));
        assert!(out.lines().any(|l| l == "GIT_ALLOW_PROTOCOL="), "{out}");
        assert!(
            out.lines().any(|l| l == "HDIR_CLONE=/work/hdir-test/hdir"),
            "{out}"
        );
        assert!(!out.contains(marker), "{out}");
    }

    /// Whatever git reads goes through a filter that writes its name down.
    #[test]
    fn the_real_git_reads_no_content_of_what_is_left_out() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let repo = crate::cloud::resolved(tmp.path()).join("repo");
        std::fs::create_dir_all(repo.join("sub")).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        let names = ["here", "[a]", "sub/b"];
        for n in names {
            std::fs::write(repo.join(n), "1\n").unwrap();
        }
        std::fs::write(repo.join(".gitattributes"), "* filter=spy\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "x"]);
        let spy = "echo %f >> .git/read; cat";
        git(&repo, &["config", "filter.spy.clean", spy]);
        let old = std::time::SystemTime::now() - Duration::from_secs(86_400);
        let read = |left_out: &[OsString]| {
            // the same content at another time: only reading it tells
            for n in names {
                let f = std::fs::File::options().write(true).open(repo.join(n));
                f.unwrap().set_modified(old).unwrap();
            }
            let _ = std::fs::remove_file(repo.join(".git/read"));
            // (each file starts a shell: longer than a panel waits)
            let program = git_program().unwrap();
            let args = status_args(&repo, &[], left_out);
            let wait = Duration::from_secs(60);
            let r = run_capture(program.as_os_str(), &args, wait, OUTPUT_CAP).unwrap();
            assert_eq!(r.code, Some(0));
            let text = std::fs::read_to_string(repo.join(".git/read")).unwrap_or_default();
            let mut all: Vec<String> = text.lines().map(String::from).collect();
            all.sort();
            all.retain(|n| n != ".gitattributes");
            all
        };
        assert_eq!(read(&[]), ["[a]", "here", "sub/b"], "the spy sees them");
        assert_eq!(read(&["[a]", "sub/b"].map(os)), ["here"]);
    }

    /// The attributes of the real file system, with the mark a cloud client
    /// gives, and the real git: what has it is not read.
    #[cfg(windows)]
    #[test]
    fn a_file_with_the_mark_of_windows_is_left_out() {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_OFFLINE, SetFileAttributesW};
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join("sub")).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        let all = ["here", "Away 한글", "sub/away"].map(|n| repo.join(n));
        for p in &all {
            std::fs::write(p, "1\n").unwrap();
        }
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "x"]);
        let old = std::time::SystemTime::now() - Duration::from_secs(86_400);
        for p in &all {
            std::fs::write(p, "2\n").unwrap();
            let f = std::fs::File::options().write(true).open(p).unwrap();
            f.set_modified(old).unwrap();
        }
        for p in &all[1..] {
            let wide: Vec<u16> = p.as_os_str().encode_wide().chain([0]).collect();
            // SAFETY: `wide` is NUL-terminated.
            assert_ne!(
                unsafe { SetFileAttributesW(wide.as_ptr(), FILE_ATTRIBUTE_OFFLINE) },
                0
            );
        }
        let now = Instant::now();
        let mut ask = Ask::on(crate::cloud::Os::Windows).unwrap();
        ask.synced = Arc::new(|_| true);
        let asker = Git::new(system_runner(), Arc::new(move || now)).with_cloud(Some(ask));
        let got = asker.fetch(&repo);
        assert_eq!(got.notes, [(os("here"), Badge::Modified)]);
        assert!(got.note.is_some_and(|n| n.starts_with('2')));
    }

    /// The real git: every file has the size but not the content or the time
    /// of the index, so what git reads is `M`.
    #[test]
    fn the_real_git_does_not_read_what_is_left_out() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        // (the temp folder may be behind a link)
        let repo = crate::cloud::resolved(tmp.path()).join("repo");
        let mut odd = vec!["[a]", "-dash", "in side", "한글", "sub/[a]", "x!y"];
        if cfg!(unix) {
            odd.extend(["*", ":(top)a", " sp ", "new\nline", "q\"\\", "?"]);
        }
        let plain = ["a", "other", "sub/a", "X!Y.txt"];
        std::fs::create_dir_all(repo.join("sub")).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        let all: Vec<&str> = odd.iter().chain(&plain).copied().collect();
        for n in &all {
            std::fs::write(repo.join(n), "1\n").unwrap();
        }
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "x"]);
        let old = std::time::SystemTime::now() - Duration::from_secs(86_400);
        for n in &all {
            std::fs::write(repo.join(n), "2\n").unwrap();
            let f = std::fs::File::options().write(true).open(repo.join(n));
            f.unwrap().set_modified(old).unwrap();
        }
        // the variables of the user must not change what the paths mean
        for var in [
            "GIT_LITERAL_PATHSPECS",
            "GIT_GLOB_PATHSPECS",
            "GIT_NOGLOB_PATHSPECS",
            "GIT_ICASE_PATHSPECS",
        ] {
            let away: Vec<PathBuf> = odd.iter().map(|n| repo.join(n)).collect();
            let runner = system_runner_env(TIMEOUT * 30, vec![(var.into(), "1".into())]);
            // (that, and a clock that stands: a busy computer is not too
            // slow here)
            let now = Instant::now();
            let asker = Git::new(runner, Arc::new(move || now)).with_cloud(Some(Ask {
                synced: Arc::new(|_| true),
                away: Arc::new(move |p| away.iter().any(|a| a == p)),
                listed: None,
            }));
            let look = |dir: &Path| {
                let got = asker.fetch(dir);
                let mut m: Vec<String> = got
                    .notes
                    .iter()
                    .map(|(n, b)| format!("{}{}", b.marker(), n.to_string_lossy()))
                    .collect();
                m.sort();
                (m, got.note.unwrap_or_default())
            };
            let (m, note) = look(&repo);
            assert_eq!(m, ["MX!Y.txt", "Ma", "Mother", "●sub"], "{var}");
            assert!(note.starts_with(&odd.len().to_string()), "{note}");
            let (m, note) = look(&repo.join("sub"));
            assert_eq!(m, ["Ma"], "{var}");
            assert!(note.starts_with('1'), "{note}");
        }
    }

    /// In a process of its own, as the policy is the whole process's: hdir
    /// lets files be downloaded, what it starts here does not, and hdir's own
    /// policy stays.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_child_downloads_nothing_and_hdir_keeps_its_policy() {
        unsafe extern "C" {
            fn getiopolicy_np(iotype: libc::c_int, scope: libc::c_int) -> libc::c_int;
            fn setiopolicy_np(t: libc::c_int, s: libc::c_int, p: libc::c_int) -> libc::c_int;
        }
        const STAGE: &str = "HDIR_TEST_IOPOLICY";
        const NAME: &str = "gitstat::tests::a_child_downloads_nothing_and_hdir_keeps_its_policy";
        // SAFETY: plain calls with constants of sys/resource.h.
        let policy = || unsafe { getiopolicy_np(3, 0) };
        let exe = std::env::current_exe().unwrap();
        let args = ["--exact", NAME, "--nocapture"].map(OsString::from);
        match std::env::var(STAGE).as_deref() {
            Ok("child") => println!("policy={}", policy()),
            Ok(_) => {
                // SAFETY: as above.
                assert_eq!(unsafe { setiopolicy_np(3, 0, 2) }, 0);
                let env = [(STAGE.into(), "child".into())];
                let wait = Duration::from_secs(60);
                let r = run_capture_env(exe.as_os_str(), &args, wait, 1 << 20, &env).unwrap();
                let out = String::from_utf8_lossy(&r.out).into_owned();
                assert!(out.contains("policy=1"), "{out}");
                assert_eq!(policy(), 2, "this process still may");
            }
            Err(_) => {
                let mut c = std::process::Command::new(&exe);
                let out = c.args(&args).env(STAGE, "parent").output().unwrap();
                assert!(out.status.success(), "{out:?}");
            }
        }
    }
}
