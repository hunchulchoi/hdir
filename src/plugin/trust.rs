//! What may be run: where a program's word leads, who may have changed the
//! files, and the fingerprint the user's approval is bound to.

use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use super::args::Template;
use super::drawable;
use super::manifest::Manifest;
use crate::checksum::Sha256;
use crate::companion::check_windows_path;
use crate::i18n::t;
use crate::platform::os_bytes;
use crate::preview_hook::is_batch;

/// A file of the folder that is longer is not run.
pub const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Program {
    /// Found on the `PATH` when it is started.
    Named(PathBuf),
    Absolute(PathBuf),
    /// `./x`: in the plugin's folder.
    Inside(PathBuf),
}

impl Program {
    pub fn path(&self) -> &Path {
        match self {
            Program::Named(p) | Program::Absolute(p) | Program::Inside(p) => p,
        }
    }
}

/// The program `word` names for the plugin in `dir` (`windows`: no batch files).
pub fn resolve_program(dir: &Path, word: &str, windows: bool) -> Result<Program, String> {
    let shown = drawable(word);
    let refused = |ko: &'static str, en: &'static str| Err(format!("{}: {shown}", t(ko, en)));
    // cmd.exe reads its arguments again: see the preview hooks
    if windows && is_batch(word) {
        return refused("배치 파일은 실행하지 않음", "batch files are not run");
    }
    let inside = word
        .strip_prefix("./")
        .or_else(|| word.strip_prefix(".\\").filter(|_| cfg!(windows)));
    let program = if let Some(rest) = inside {
        let Some(relative) = plain_relative(Path::new(rest)) else {
            return refused(
                "플러그인 폴더 안의 파일이 아님",
                "not a file in the plugin's folder",
            );
        };
        let path = dir.join(relative);
        let (Ok(root), Ok(real)) = (fs::canonicalize(dir), fs::canonicalize(&path)) else {
            return refused("파일이 없음", "there is no such file");
        };
        if !real.starts_with(&root) || !real.is_file() {
            return refused(
                "플러그인 폴더 안의 파일이 아님",
                "not a file in the plugin's folder",
            );
        }
        Program::Inside(path)
    } else {
        let path = crate::places::expand_tilde(word);
        if path.is_absolute() {
            Program::Absolute(path)
        } else if path.components().count() == 1 && path.file_name() == Some(path.as_os_str()) {
            // `c:tool` is another drive's folder, `a:b` a stream of a file
            if windows && word.contains(':') {
                return refused("이름에 ':'을 쓸 수 없음", "a name may not have ':'");
            }
            Program::Named(path)
        } else {
            return refused(
                "프로그램은 ./ 경로, 이름 하나, 절대 경로 중 하나여야 함",
                "a program is a ./ path, a bare name or an absolute path",
            );
        }
    };
    check_windows_path(program.path())?;
    Ok(program)
}

/// `path` without `.` parts, when it only goes down.
fn plain_relative(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::Normal(n) => out.push(n),
            Component::CurDir => {}
            _ => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

/// The files of the folder that `list` and the `run`s name, by their names
/// relative to it. Also checks every program's word.
pub fn folder_files(
    dir: &Path,
    manifest: &Manifest,
    windows: bool,
) -> Result<Vec<PathBuf>, String> {
    let root = fs::canonicalize(dir).map_err(|e| unreadable(dir, &e))?;
    let mut files = BTreeSet::new();
    let commands = std::iter::once(&manifest.list).chain(manifest.actions.iter().map(|a| &a.run));
    for words in commands {
        let first = words.first().and_then(Template::literal).unwrap_or("");
        let program = resolve_program(dir, first, windows)?;
        // an interpreter's script is an argument: `sh list.sh`
        let named = words
            .iter()
            .skip(1)
            .filter_map(Template::literal)
            .map(Path::new)
            .chain(match &program {
                Program::Named(_) => None,
                p => Some(p.path()),
            });
        for word in named {
            if let Some(file) = in_folder(dir, &root, word)? {
                files.insert(file);
            }
        }
    }
    Ok(files.into_iter().collect())
}

/// The absolute paths `list` and the `run`s name that are outside the folder:
/// accepted, and a change of them is not noticed.
pub fn outside_files(dir: &Path, manifest: &Manifest) -> Vec<String> {
    let Ok(root) = fs::canonicalize(dir) else {
        return Vec::new();
    };
    let commands = std::iter::once(&manifest.list).chain(manifest.actions.iter().map(|a| &a.run));
    let outside: BTreeSet<String> = commands
        .flat_map(|words| words.iter().skip(1).filter_map(Template::literal))
        .filter(|word| {
            let path = Path::new(word);
            path.is_absolute()
                && path.is_file()
                && fs::canonicalize(path).is_ok_and(|real| !real.starts_with(&root))
        })
        .map(drawable)
        .collect();
    outside.into_iter().collect()
}

/// The name in the folder of the file `word` names from there, if it is one.
fn in_folder(dir: &Path, root: &Path, word: &Path) -> Result<Option<PathBuf>, String> {
    let path = dir.join(word);
    if word.as_os_str().is_empty() || !path.is_file() {
        return Ok(None);
    }
    let real = fs::canonicalize(&path).map_err(|e| unreadable(&path, &e))?;
    let written = path.strip_prefix(dir).ok().and_then(plain_relative);
    match (written, real.strip_prefix(root)) {
        (Some(written), Ok(_)) => Ok(Some(written)),
        (None, Ok(real)) => Ok(Some(real.to_path_buf())),
        (Some(_), Err(_)) => Err(crate::tr!(
            "플러그인 폴더 밖으로 나가는 링크: {}",
            "a link that leaves the plugin's folder: {}",
            drawable(&word.to_string_lossy())
        )),
        // a full path is taken as it is; `..` may not lead out
        (None, Err(_)) if word.has_root() => Ok(None),
        (None, Err(_)) => Err(crate::tr!(
            "플러그인 폴더 밖의 파일: {}",
            "a file outside the plugin's folder: {}",
            drawable(&word.to_string_lossy())
        )),
    }
}

fn unreadable(path: &Path, e: &std::io::Error) -> String {
    let path = drawable(&path.to_string_lossy());
    let why = drawable(&e.to_string());
    crate::tr!(
        "{path}을(를) 읽을 수 없음: {why}",
        "cannot read {path}: {why}"
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exposed {
    Owner,
    Writable,
}

/// Why a file with this owner, group and mode may hold another's words.
pub fn exposed((uid, gid): (u32, u32), mode: u32, own_uid: u32) -> Option<Exposed> {
    // Linux gives each user a group of their own, with the same number, and
    // with it often makes new files writable for the group (umask 002)
    let own_group = own_uid != 0 && gid == own_uid;
    let others = if own_group { 0o002 } else { 0o022 };
    if uid != own_uid && uid != 0 {
        Some(Exposed::Owner)
    } else if mode & others != 0 {
        Some(Exposed::Writable)
    } else {
        None
    }
}

/// [`exposed`] over the folder, the one it is in (who can write that can put
/// another in its place), `plugin.toml`, `files` and the folders between.
/// Windows has no such mode, and everything passes.
pub fn check_safety(dir: &Path, files: &[PathBuf]) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: a plain syscall
        let own = unsafe { libc::geteuid() };
        let root = fs::canonicalize(dir).map_err(|e| unreadable(dir, &e))?;
        let mut paths = BTreeSet::from([dir.to_path_buf(), dir.join(super::find::FILE)]);
        paths.extend(dir.parent().map(Path::to_path_buf));
        for file in files {
            let path = dir.join(file);
            // the way as written and, past links, the way taken: whoever can
            // write a folder on either can put another file there
            let real = fs::canonicalize(&path).map_err(|e| unreadable(&path, &e))?;
            for (path, top) in [(&path, dir), (&real, root.as_path())] {
                paths.extend(
                    path.ancestors()
                        .take_while(|p| *p != top && p.starts_with(top))
                        .map(Path::to_path_buf),
                );
            }
        }
        for path in paths {
            let meta = fs::metadata(&path).map_err(|e| unreadable(&path, &e))?;
            let shown = drawable(&path.to_string_lossy());
            match exposed((meta.uid(), meta.gid()), meta.mode(), own) {
                None => {}
                Some(Exposed::Owner) => {
                    return Err(crate::tr!(
                        "주인이 다른 사용자라 실행하지 않음: {shown}",
                        "owned by another user, not run: {shown}"
                    ));
                }
                Some(Exposed::Writable) => {
                    return Err(crate::tr!(
                        "남이 쓸 수 있어 실행하지 않음 (chmod go-w): {shown}",
                        "others can write it, not run (chmod go-w): {shown}"
                    ));
                }
            }
        }
    }
    #[cfg(not(unix))]
    let _ = (dir, files);
    Ok(())
}

/// SHA-256 over `source` (the bytes of `plugin.toml` as read) and `files`,
/// each with its name and both with their lengths.
pub fn fingerprint(dir: &Path, source: &[u8], files: &[PathBuf]) -> Result<String, String> {
    let mut sha = Sha256::new();
    // every part goes in after its length, so none can lend bytes to the next
    let part = |sha: &mut Sha256, bytes: &[u8]| {
        sha.update(&(bytes.len() as u64).to_le_bytes());
        sha.update(bytes);
    };
    part(&mut sha, source);
    let mut files: Vec<&PathBuf> = files.iter().collect();
    files.sort();
    for file in files {
        // `/` on every system
        let names: Vec<_> = file.iter().map(os_bytes).collect();
        part(&mut sha, &names.join(&b'/'));
        let path = dir.join(file);
        let changed = || {
            let path = drawable(&path.to_string_lossy());
            crate::tr!(
                "{path}: 너무 크거나 읽는 동안 바뀜",
                "{path}: too long, or changed while read"
            )
        };
        let meta = fs::metadata(&path).map_err(|e| unreadable(&path, &e))?;
        // opening a FIFO would wait for a writer
        if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
            return Err(changed());
        }
        sha.update(&meta.len().to_le_bytes());
        let mut reader = fs::File::open(&path)
            .map_err(|e| unreadable(&path, &e))?
            .take(meta.len() + 1);
        let mut buf = [0u8; 64 * 1024];
        let mut read = 0;
        loop {
            match reader.read(&mut buf).map_err(|e| unreadable(&path, &e))? {
                0 => break,
                n => {
                    read += n as u64;
                    sha.update(&buf[..n]);
                }
            }
        }
        if read != meta.len() {
            return Err(changed());
        }
    }
    Ok(sha.finalize_hex())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(files: &[(&str, &str)]) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        for (name, text) in files {
            let p = tmp.path().join(name);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        }
        tmp
    }

    fn manifest(rest: &str) -> Manifest {
        let text = format!("api = 1\ntitle = \"t\"\n{rest}");
        super::super::manifest::parse(&text).unwrap().0
    }

    #[test]
    fn a_program_in_the_folder_a_name_or_an_absolute_path() {
        let tmp = folder(&[("list 한글's.sh", ""), ("bin/x", "")]);
        let d = tmp.path();
        assert_eq!(
            resolve_program(d, "./list 한글's.sh", false).unwrap(),
            Program::Inside(d.join("list 한글's.sh"))
        );
        assert_eq!(
            resolve_program(d, "./bin/x", false).unwrap(),
            Program::Inside(d.join("bin").join("x"))
        );
        assert_eq!(
            resolve_program(d, "kubectl", false).unwrap(),
            Program::Named("kubectl".into())
        );
        let abs = d.join("bin").join("x");
        assert_eq!(
            resolve_program(d, abs.to_str().unwrap(), false).unwrap(),
            Program::Absolute(abs.clone())
        );
    }

    #[test]
    fn other_relative_paths_and_ways_out_are_refused() {
        let tmp = folder(&[("p/sub/x", ""), ("outside", "")]);
        let d = tmp.path().join("p");
        for bad in [
            "sub/x",
            "../outside",
            "./../outside",
            "./sub/../../outside",
            "./sub/../sub/x",
            ".",
            "./",
            "..",
            "./sub",
            "./missing",
            "",
        ] {
            assert!(resolve_program(&d, bad, false).is_err(), "{bad:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_does_not_lead_out_of_the_folder() {
        let tmp = folder(&[("p/real", ""), ("away/x", "")]);
        let d = tmp.path().join("p");
        std::os::unix::fs::symlink(tmp.path().join("away/x"), d.join("out")).unwrap();
        std::os::unix::fs::symlink(tmp.path().join("away"), d.join("dir")).unwrap();
        std::os::unix::fs::symlink("real", d.join("in")).unwrap();
        assert!(resolve_program(&d, "./out", false).is_err());
        assert!(resolve_program(&d, "./dir/x", false).is_err());
        assert!(resolve_program(&d, "./in", false).is_ok());
        let m = manifest("list = [\"sh\", \"out\"]");
        assert!(folder_files(&d, &m, false).is_err());
    }

    #[test]
    fn batch_files_are_refused_on_windows_only() {
        let tmp = folder(&[("a.BAT", ""), ("b.cmd", "")]);
        for word in ["./a.BAT", "./b.cmd", "tool.Cmd"] {
            assert!(resolve_program(tmp.path(), word, true).is_err(), "{word}");
            assert!(resolve_program(tmp.path(), word, false).is_ok(), "{word}");
        }
    }

    #[test]
    fn the_files_named_by_list_and_run_that_are_in_the_folder() {
        let tmp = folder(&[
            ("list.sh", ""),
            ("lib/한 글.ps1", ""),
            ("act", ""),
            ("no", ""),
        ]);
        let m = manifest(
            "list = [\"sh\", \"list.sh\", \"-x\", \"{dir}\", \"lib\"]\n\
             [[actions]]\ntitle = \"t\"\nrun = [\"./act\", \"lib/한 글.ps1\", \"./list.sh\", \"gone\"]",
        );
        let mut want = vec![
            PathBuf::from("act"),
            PathBuf::from("lib").join("한 글.ps1"),
            PathBuf::from("list.sh"),
        ];
        want.sort();
        assert_eq!(folder_files(tmp.path(), &m, false).unwrap(), want);
        let m = manifest("list = [\"./gone\"]");
        assert!(folder_files(tmp.path(), &m, false).is_err());
    }

    #[test]
    fn owner_and_mode_decide() {
        let staff = 20;
        assert_eq!(exposed((501, staff), 0o100755, 501), None);
        assert_eq!(exposed((0, 0), 0o040755, 501), None);
        assert_eq!(exposed((502, 501), 0o100600, 501), Some(Exposed::Owner));
        assert_eq!(exposed((501, staff), 0o100600, 0), Some(Exposed::Owner));
        for mode in [0o100775, 0o100757, 0o040777, 0o041777] {
            let got = exposed((501, staff), mode, 501);
            assert_eq!(got, Some(Exposed::Writable), "{mode:o}");
        }
        // the user's own group may write, everybody not
        assert_eq!(exposed((1000, 1000), 0o100775, 1000), None);
        let got = exposed((1000, 1000), 0o100757, 1000);
        assert_eq!(got, Some(Exposed::Writable));
        // (root's is no such group: `wheel` on macOS)
        let got = exposed((0, 0), 0o100775, 0);
        assert_eq!(got, Some(Exposed::Writable));
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_or_file_others_can_write_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let mode =
            |p: &Path, m: u32| fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();
        let tmp = folder(&[("plugins/p/plugin.toml", ""), ("plugins/p/bin/x", "")]);
        let d = tmp.path().join("plugins/p");
        let paths = [
            tmp.path().join("plugins"),
            d.clone(),
            d.join("plugin.toml"),
            d.join("bin"),
            d.join("bin/x"),
        ];
        for p in &paths {
            mode(p, 0o755);
        }
        let files = [PathBuf::from("bin/x")];
        check_safety(&d, &files).unwrap();
        for p in &paths {
            mode(p, 0o757);
            assert!(check_safety(&d, &files).is_err(), "{p:?}");
            mode(p, 0o755);
        }
    }

    #[test]
    fn the_fingerprint_follows_names_and_contents() {
        let print = |files: &[(&str, &str)], source: &str| {
            let tmp = folder(files);
            let names: Vec<PathBuf> = files.iter().map(|f| PathBuf::from(f.0)).collect();
            fingerprint(tmp.path(), source.as_bytes(), &names).unwrap()
        };
        let base = print(&[("a", "12"), ("b", "3")], "s");
        assert_eq!(base.len(), 64);
        assert_eq!(base, print(&[("a", "12"), ("b", "3")], "s"));
        for other in [
            print(&[("a", "12"), ("b", "4")], "s"),
            print(&[("a", "1"), ("b", "23")], "s"),
            print(&[("a", "12"), ("c", "3")], "s"),
            print(&[("a", "12")], "s"),
            print(&[("a", "12"), ("b", "3")], "t"),
        ] {
            assert_ne!(base, other);
        }
        // contents do not move between the manifest and a file
        assert_ne!(print(&[("a", "b")], "s"), print(&[("a", "")], "sb"));
    }

    #[test]
    fn a_missing_file_has_no_fingerprint() {
        let tmp = folder(&[]);
        assert!(fingerprint(tmp.path(), b"s", &[PathBuf::from("gone")]).is_err());
    }

    #[test]
    fn a_file_outside_the_folder_by_dots_is_refused_and_by_a_full_path_taken() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("plugins/p 'q'");
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::create_dir_all(tmp.path().join("plugins/shared")).unwrap();
        let shared = tmp.path().join("plugins/shared/x.sh");
        std::fs::write(&shared, "x").unwrap();
        std::fs::write(dir.join("in.sh"), "x").unwrap();
        let manifest = |word: &str| {
            let toml = format!(
                "api = 1\ntitle = \"p\"\nlist = [\"sh\", {}]\n",
                toml::Value::String(word.into())
            );
            super::super::manifest::parse(&toml).unwrap().0
        };
        for word in ["../shared/x.sh", "sub/../../shared/x.sh"] {
            let why = folder_files(&dir, &manifest(word), false).unwrap_err();
            assert!(why.contains("x.sh"), "{word}: {why}");
        }
        // back in, and a word that names no file
        for word in ["sub/../in.sh", "../shared/no.sh", "a/.."] {
            folder_files(&dir, &manifest(word), false).unwrap();
        }
        let full = manifest(shared.to_str().unwrap());
        assert_eq!(
            folder_files(&dir, &full, false).unwrap(),
            Vec::<PathBuf>::new()
        );
        let outside = outside_files(&dir, &full);
        assert_eq!(outside.len(), 1, "{outside:?}");
        assert!(outside[0].contains("x.sh"));
        let inside = dir.join("in.sh");
        let inside = manifest(inside.to_str().unwrap());
        assert_eq!(outside_files(&dir, &inside), Vec::<String>::new());
    }

    #[test]
    fn on_windows_a_name_with_a_colon_is_not_looked_up() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(resolve_program(tmp.path(), "a:b", true).is_err());
        assert!(resolve_program(tmp.path(), "c:tool.exe", true).is_err());
        if cfg!(unix) {
            assert!(resolve_program(tmp.path(), "a:b", false).is_ok());
        }
    }
}
