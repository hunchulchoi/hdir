//! The zip of a new version for Windows (HDIR-506): fetched into the
//! Downloads folder, compared with the sha256 the release gives, and unpacked
//! there. The app glue is `app/new_copy_glue.rs`. All of it blocks: worker
//! threads only.
//!
//! The sha256 comes from the same release as the zip: it tells of a damaged
//! download, not of who made it. The word "signature" is not for it.

use crate::archive::{Index, Kind, NodeKind};
use crate::checksum::Sha256;
use crate::fs_ops::{ConflictAction, OpControl, OpOutcome};
use crate::update::{Ended, RELEASES_URL, System, Version, printed_version};
// (none of the two may be missing in the zip)
use crate::unpacked::{self, PROGRAMS, Sums, read_sum};
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

/// The build that a release has a zip of.
const TARGET: &str = "x86_64-pc-windows-msvc";
/// All that `scripts/build-zip.ps1` puts into it. A file with another name is
/// left out: it came with a later release.
const FILES: [&str; 7] = [
    "hdir.exe",
    "hdir-gui.exe",
    "shell/hdir.ps1",
    "LICENSE",
    "THIRD_PARTY_LICENSES.md",
    "README.md",
    "D2Coding-OFL.txt",
];

/// The zip is near 30 MB.
const MAX_ZIP: u64 = 200 << 20;
const MAX_UNPACKED: u64 = 500 << 20;
const MAX_ENTRIES: usize = 200;
/// The file with the sha256 is one line.
const MAX_SUM: u64 = 1024;
/// So long may a download take.
const FETCH_SECS: u64 = 60 * 60;
/// A scanner that looks at new files is waited for this long.
const IN_USE: Duration = Duration::from_secs(5);
const TIDY: Duration = Duration::from_secs(2);

/// What is told of the bytes once all of them are there.
pub const UNPACKING: u64 = u64::MAX;

/// A new version to be had.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewCopy {
    pub version: Version,
    pub downloads: PathBuf,
    /// See [`crate::unpacked`].
    pub record: Option<PathBuf>,
}

fn folder_name(version: Version) -> String {
    format!("hdir-{version}-{TARGET}")
}

impl NewCopy {
    /// Where it is unpacked: the name that Windows itself gives the folder
    /// of the zip.
    pub fn folder(&self) -> PathBuf {
        self.downloads.join(folder_name(self.version))
    }

    fn zip_name(&self) -> String {
        format!("{}.zip", folder_name(self.version))
    }

    fn url(&self, name: &str) -> String {
        format!("{RELEASES_URL}/download/v{}/{name}", self.version)
    }
}

/// The program of `folder` to go on with: the one like `running`.
pub fn program_in(folder: &Path, running: Option<&Path>) -> PathBuf {
    let gui = (running.and_then(Path::file_stem))
        .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("hdir-gui"));
    folder.join(PROGRAMS[usize::from(gui)])
}

/// The request. It writes to its stdout, so that no name of a folder goes to
/// curl; the rest is as in [`crate::update::curl_argv`].
fn curl_argv(url: &str, limit: u64) -> Vec<OsString> {
    let (size, secs) = (limit.to_string(), FETCH_SECS.to_string());
    [
        "curl",
        "-q",
        "--silent",
        "--fail",
        "--location",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--max-redirs",
        "5",
        "--connect-timeout",
        "15",
        // a connection that gives next to nothing has ended
        "--speed-limit",
        "200",
        "--speed-time",
        "60",
        "--max-time",
        &secs,
        "--max-filesize",
        &size,
        "--user-agent",
        "hdir",
        "--",
        url,
    ]
    .map(OsString::from)
    .to_vec()
}

/// The sha256 in what `sha256sum` wrote about the file `name`.
fn parse_sum(body: &[u8], name: &str) -> Option<String> {
    let text = std::str::from_utf8(body).ok()?;
    let line = text.strip_suffix('\n').unwrap_or(text);
    let (sum, rest) = line.strip_suffix('\r').unwrap_or(line).split_once(' ')?;
    let named = rest.strip_prefix(' ').or_else(|| rest.strip_prefix('*'))?;
    (named == name).then(|| read_sum(sum)).flatten()
}

/// Why there is no new version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Why {
    /// The release has no such file, or the server refused.
    NotThere,
    /// Nothing, or only a part, came.
    NotReached,
    /// There is no curl.
    NoCurl,
    TooBig,
    /// The file with the sha256 is not one.
    BadSum,
    Mismatch,
    BadZip(String),
    /// What `hdir.exe --version` said.
    OtherVersion(Option<Version>),
    /// Something else has the name of the folder.
    InTheWay(PathBuf),
    Disk(String),
}

impl Why {
    pub fn text(&self) -> String {
        match self {
            Why::NotThere => crate::tr!(
                "릴리스에 아직 파일이 없거나 서버가 거절함. 나중에 다시 시도하세요",
                "the release does not have the file yet, or the server refused: try again later"
            ),
            Why::NotReached => crate::tr!(
                "끝까지 받지 못함. 인터넷 연결을 확인하세요",
                "it did not come whole: check the internet connection"
            ),
            Why::NoCurl => crate::tr!("curl을 실행할 수 없음", "curl cannot be run"),
            Why::TooBig => crate::tr!("파일이 너무 큼", "the file is too big"),
            Why::BadSum => crate::tr!(
                "릴리스의 sha256 파일을 읽을 수 없음",
                "the sha256 file of the release cannot be read"
            ),
            Why::Mismatch => crate::tr!(
                "sha256이 릴리스와 달라 지움. 다시 받아 보세요",
                "its sha256 is not that of the release, so it was deleted: try again"
            ),
            Why::BadZip(why) => {
                let why = crate::compare_view::sanitize(why);
                crate::tr!(
                    "zip을 풀 수 없음: {why}",
                    "the zip cannot be unpacked: {why}"
                )
            }
            Why::OtherVersion(Some(v)) => crate::tr!(
                "받은 프로그램의 버전이 다름 ({v})",
                "the program in it is another version ({v})"
            ),
            Why::OtherVersion(None) => crate::tr!(
                "받은 프로그램을 실행할 수 없음",
                "the program in it cannot be run"
            ),
            Why::InTheWay(folder) => {
                let folder = crate::platform::shown(folder);
                crate::tr!(
                    "같은 이름의 폴더가 있고 내용이 달라 건드리지 않음. 옮기거나 지운 뒤 다시 하세요: {folder}",
                    "a folder of that name with other contents is in the way, and was not touched. Move or delete it and try again: {folder}"
                )
            }
            Why::Disk(why) => crate::compare_view::sanitize(why),
        }
    }
}

/// How it ended without a new version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stop {
    Cancelled,
    Failed(Why),
}

impl From<Why> for Stop {
    fn from(why: Why) -> Stop {
        Stop::Failed(why)
    }
}

/// The new version is there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ready {
    pub folder: PathBuf,
    /// It was there before.
    pub found: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub result: Result<Ready, Stop>,
    /// The temporary folder, if it could not be deleted.
    pub left: Option<PathBuf>,
}

/// What a download is told and tells while it runs.
#[derive(Debug, Default)]
pub struct Reins {
    pub cancel: Arc<AtomicBool>,
    /// The bytes so far, or [`UNPACKING`].
    pub done: AtomicU64,
}

impl Reins {
    fn check(&self) -> Result<(), Stop> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(Stop::Cancelled);
        }
        Ok(())
    }
}

/// Get `copy` into its folder. One that is there already is taken when its
/// programs are those of the release, and is never written to.
pub fn get(copy: &NewCopy, system: &dyn System, reins: &Reins) -> Report {
    let mut left = None;
    let result = get_or(copy, system, reins, &mut left);
    Report { result, left }
}

fn get_or(
    copy: &NewCopy,
    system: &dyn System,
    reins: &Reins,
    left: &mut Option<PathBuf>,
) -> Result<Ready, Stop> {
    let there = is_there(copy)?;
    if there
        && let Some(sums) = copy
            .record
            .as_deref()
            .and_then(|p| unpacked::sums(p, copy.version, &copy.folder()))
        && has_programs(&copy.folder(), &sums, reins)?
    {
        let folder = copy.folder();
        runs(&folder, copy.version, system)?;
        reins.check()?;
        return Ok(Ready {
            folder,
            found: true,
        });
    }
    let temp = tempfile::Builder::new()
        .prefix(".hdir-new-")
        .tempdir_in(&copy.downloads)
        .map_err(|e| disk(&copy.downloads, &e))?;
    let result = get_through(copy, system, reins, temp.path());
    // (a scanner may still hold what is in it)
    let path = temp.keep();
    let tidy = crate::platform::try_again(TIDY, |_| cfg!(windows), || remove(&path));
    if tidy.is_err() {
        *left = Some(path);
    }
    result
}

fn remove(path: &Path) -> io::Result<()> {
    match std::fs::remove_dir_all(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

fn disk(path: &Path, e: &io::Error) -> Why {
    Why::Disk(format!("{}: {e}", crate::platform::shown(path)))
}

/// Whether the folder is there. Anything else of the name is in the way, and
/// so is a folder without the programs.
fn is_there(copy: &NewCopy) -> Result<bool, Why> {
    let folder = copy.folder();
    // (neither a link nor a junction)
    let plain = |path: &Path, is: fn(&std::fs::Metadata) -> bool| {
        std::fs::symlink_metadata(path).is_ok_and(|m| is(&m))
    };
    match std::fs::symlink_metadata(&folder) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(disk(&folder, &e)),
        Ok(_) => {
            let whole = plain(&folder, std::fs::Metadata::is_dir)
                && (PROGRAMS.iter()).all(|p| plain(&folder.join(p), std::fs::Metadata::is_file));
            if whole {
                Ok(true)
            } else {
                Err(Why::InTheWay(folder))
            }
        }
    }
}

/// The sha256 of the programs in `folder`.
fn sums_of(folder: &Path, reins: &Reins) -> Result<io::Result<Sums>, Stop> {
    let mut sums = Sums::default();
    for (sum, name) in sums.iter_mut().zip(PROGRAMS) {
        match crate::checksum::hash_file(&folder.join(name), &reins.cancel, |_| {}) {
            Ok(Some(digests)) => *sum = digests.sha256,
            Ok(None) => return Err(Stop::Cancelled),
            Err(e) => return Ok(Err(e)),
        }
    }
    Ok(Ok(sums))
}

/// One that cannot be read is not the same.
fn has_programs(folder: &Path, sums: &Sums, reins: &Reins) -> Result<bool, Stop> {
    Ok(sums_of(folder, reins)?.is_ok_and(|found| found == *sums))
}

/// `hdir.exe` of `folder` runs and is `version`. (`hdir-gui.exe` is from the
/// same zip; a start of it that fails is `crate::hand_over`'s.)
fn runs(folder: &Path, version: Version, system: &dyn System) -> Result<(), Stop> {
    let ask = [
        folder.join(PROGRAMS[0]).into_os_string(),
        "--version".into(),
    ];
    match system.run(&ask, 200) {
        Ok(out) => match printed_version(&out) {
            Some(v) if v == version => Ok(()),
            other => Err(Why::OtherVersion(other).into()),
        },
        Err(Ended::Stopped) => Err(Stop::Cancelled),
        Err(_) => Err(Why::OtherVersion(None).into()),
    }
}

/// `temp`: a new folder on the disk of the Downloads folder, for the zip and
/// what is unpacked from it.
fn get_through(
    copy: &NewCopy,
    system: &dyn System,
    reins: &Reins,
    temp: &Path,
) -> Result<Ready, Stop> {
    let zip_name = copy.zip_name();
    let mut said = Vec::new();
    let sum_url = copy.url(&format!("{zip_name}.sha256"));
    fetch(&sum_url, MAX_SUM, system, reins, &mut |piece| {
        said.extend_from_slice(piece);
        Ok(())
    })?;
    let wanted = parse_sum(&said, &zip_name).ok_or(Why::BadSum)?;

    let zip = temp.join(&zip_name);
    let mut file = std::fs::File::create_new(&zip).map_err(|e| disk(&zip, &e))?;
    let (mut hash, mut bytes) = (Sha256::new(), 0u64);
    fetch(&copy.url(&zip_name), MAX_ZIP, system, reins, &mut |piece| {
        hash.update(piece);
        bytes += piece.len() as u64;
        reins.done.store(bytes, Ordering::Relaxed);
        file.write_all(piece)
    })?;
    drop(file);
    if hash.finalize_hex() != wanted {
        return Err(Why::Mismatch.into());
    }
    reins.done.store(UNPACKING, Ordering::Relaxed);

    let new = temp.join(folder_name(copy.version));
    std::fs::create_dir(&new).map_err(|e| disk(&new, &e))?;
    unpack(&zip, &new, reins)?;
    runs(&new, copy.version, system)?;
    let sums = sums_of(&new, reins)?.map_err(|e| disk(&new, &e))?;
    reins.check()?;
    let folder = copy.folder();
    let found = if is_there(copy)? {
        true
    } else {
        match put(&new, &folder) {
            Ok(()) => false,
            // it came meanwhile
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => is_there(copy)?,
            Err(e) => return Err(disk(&folder, &e).into()),
        }
    };
    if found && !has_programs(&folder, &sums, reins)? {
        return Err(Why::InTheWay(folder).into());
    }
    if let Some(record) = &copy.record {
        // (without it the next time is another download)
        let _ = unpacked::keep(record, copy.version, &folder, &sums);
    }
    Ok(Ready { folder, found })
}

/// Give what `url` has to `take`, piece by piece.
fn fetch(
    url: &str,
    limit: u64,
    system: &dyn System,
    reins: &Reins,
    take: &mut dyn FnMut(&[u8]) -> io::Result<()>,
) -> Result<(), Stop> {
    reins.check()?;
    let (mut bytes, mut broke) = (0u64, None);
    let ended = system.stream(
        &curl_argv(url, limit),
        // curl's own limit comes first
        Duration::from_secs(FETCH_SECS + 60),
        &mut |piece| {
            if reins.check().is_err() {
                return false;
            }
            bytes += piece.len() as u64;
            if bytes > limit {
                broke = Some(Why::TooBig);
            } else if let Err(e) = take(piece) {
                broke = Some(Why::Disk(e.to_string()));
            }
            broke.is_none()
        },
    );
    if let Some(why) = broke {
        return Err(why.into());
    }
    reins.check()?;
    ended.map_err(|ended| match ended {
        Ended::Stopped => Stop::Cancelled,
        Ended::NotStarted => Why::NoCurl.into(),
        Ended::Code(Some(22)) => Why::NotThere.into(),
        Ended::Code(Some(63)) | Ended::TooLong => Why::TooBig.into(),
        _ => Why::NotReached.into(),
    })
}

/// Rename the folder, never over another. Windows refuses while a scanner
/// reads what is in it.
fn put(new: &Path, folder: &Path) -> io::Result<()> {
    crate::platform::try_again(
        IN_USE,
        |e| {
            // (access denied, and a file in use)
            cfg!(windows)
                && matches!(e.raw_os_error(), Some(5 | 32))
                && std::fs::symlink_metadata(folder).is_err()
        },
        || crate::fs_ops::rename_noreplace(new, folder),
    )
}

/// Follows the extraction, which may not write more than expected, whatever
/// the zip said.
struct Watch<'a> {
    reins: &'a Reins,
    written: u64,
}

impl Watch<'_> {
    fn over(&self) -> bool {
        self.written > MAX_UNPACKED
    }
}

impl OpControl for Watch<'_> {
    fn on_progress(&mut self, bytes: u64, _: &Path) {
        self.written = self.written.saturating_add(bytes);
    }

    fn is_cancelled(&self) -> bool {
        self.over() || self.reins.cancel.load(Ordering::Relaxed)
    }

    fn on_conflict(&mut self, _: &Path) -> ConflictAction {
        ConflictAction::Cancel
    }
}

/// The files of the zip into the new folder `dest`. A zip that is not plain
/// is refused whole.
fn unpack(zip: &Path, dest: &Path, reins: &Reins) -> Result<(), Stop> {
    let stop = || reins.cancel.load(Ordering::Relaxed);
    let read = crate::archive_io::read_index_until(zip, Kind::Zip, true, MAX_ENTRIES, &stop);
    reins.check()?;
    let plan = plan(&read.map_err(Why::BadZip)?)?;
    let mut watch = Watch { reins, written: 0 };
    let limits = crate::archive_io::Limits {
        free_bytes: crate::platform::disk_space(dest).map(|(free, _)| free),
        ..crate::archive_io::Limits::default()
    };
    let report = crate::archive_io::extract(zip, Kind::Zip, &plan, dest, true, &mut watch, &limits);
    if watch.over() {
        return Err(Why::TooBig.into());
    }
    reins.check()?;
    let undone = (report.warnings.iter().chain(&report.unfinished)).next();
    match (report.outcome, undone) {
        (OpOutcome::Done, None) if report.skipped == 0 => Ok(()),
        (OpOutcome::Failed(why), _) => Err(Why::BadZip(why).into()),
        (_, why) => Err(Why::BadZip(why.cloned().unwrap_or_default()).into()),
    }
}

/// What of the zip is written.
fn plan(index: &Index) -> Result<crate::archive::Plan, Why> {
    let bad = |ko: &'static str, en: &'static str| Why::BadZip(crate::i18n::t(ko, en).to_string());
    if index.truncated {
        return Err(bad("항목이 너무 많음", "too many entries"));
    }
    if index.unsafe_skipped > 0 {
        return Err(bad("위험한 경로가 있음", "it has an unsafe path"));
    }
    if index.lost {
        return Err(bad("같은 이름이 두 번 있음", "it has a name twice"));
    }
    let top = index.children(&[]).into_iter().flatten();
    let names: Vec<String> = top.map(|(name, _)| name.clone()).collect();
    let mut plan = crate::archive::plan_extract(index, &[], &names, true);
    if !plan.refused.is_empty()
        || (plan.items.iter()).any(|i| i.kind == NodeKind::Link || i.encrypted)
    {
        return Err(bad(
            "링크나 암호, Windows에서 쓸 수 없는 이름이 있음",
            "it has a link, a password, or a name Windows cannot make",
        ));
    }
    let named = |rel: &Path| {
        let parts: Vec<_> = rel.iter().map(|p| p.to_string_lossy()).collect();
        parts.join("/")
    };
    // the folders of what is wanted, and no others
    let wanted = |rel: &Path, kind: NodeKind| {
        let name = named(rel);
        match kind {
            NodeKind::Dir => FILES.iter().any(|f| {
                f.strip_prefix(name.as_str())
                    .is_some_and(|rest| rest.starts_with('/'))
            }),
            _ => FILES.contains(&name.as_str()),
        }
    };
    plan.items.retain(|i| wanted(&i.rel, i.kind));
    let files = || plan.items.iter().filter(|i| i.kind == NodeKind::File);
    if let Some(missing) = PROGRAMS
        .iter()
        .find(|p| !files().any(|i| named(&i.rel) == **p))
    {
        return Err(Why::BadZip(crate::tr!(
            "{missing}가 없음",
            "it has no {missing}"
        )));
    }
    let bytes = files().fold(0u64, |sum, i| sum.saturating_add(i.size));
    let count = files().count() as u64;
    if bytes > MAX_UNPACKED {
        return Err(Why::TooBig);
    }
    (plan.files, plan.bytes, plan.overflow) = (count, bytes, false);
    Ok(plan)
}

/// `state` is the file of the last check: the record is beside it.
pub fn record_beside(state: &Path) -> PathBuf {
    state.with_file_name("update-programs")
}

#[cfg(test)]
#[path = "portable_tests.rs"]
pub mod tests;
