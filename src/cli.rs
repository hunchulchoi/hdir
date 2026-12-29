//! Command-line arguments and the `--cwd-file` writer.

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::{fs_ops, platform};

pub fn usage() -> &'static str {
    crate::i18n::t(
        "사용법: hdir [--cwd-file PATH] [START_DIR]\n\
       hdir plugin check <폴더>\n\
       hdir plugin add [이름]\n\
       hdir plugin search [--from <묶음>] [낱말]\n\
       hdir plugin install [--from <묶음>] <이름>\n\
       hdir plugin update [이름] [--from <묶음>] [--overwrite-edited]\n\
       hdir plugin remove <이름> [--with-data]\n\n\
옵션:\n  --cwd-file PATH  종료 시 활성 패널의 디렉터리를 PATH에 기록 (셸 통합용)\n  -h, --help       도움말\n  -V, --version    버전\n\n\
plugin check: 플러그인의 오류와 경고, 파일, 명령을 보임 (아무것도 실행하지 않음)\n\
plugin add: hdir에 든 예제 플러그인을 설정 폴더에 넣음, 이름이 없으면 목록\n\
plugin search, install, update: 플러그인 저장소에서 찾기, 설치, 업데이트 (--from: 내려받은 묶음인 폴더, zip, tar.gz에서)\n\
plugin remove: 플러그인 제거. 직접 고치거나 넣은 것은 지우지 않고 옮겨 둠. --with-data: 자료 폴더도 지움\n",
        "Usage: hdir [--cwd-file PATH] [START_DIR]\n\
       hdir plugin check <folder>\n\
       hdir plugin add [name]\n\
       hdir plugin search [--from <bundle>] [word]\n\
       hdir plugin install [--from <bundle>] <name>\n\
       hdir plugin update [name] [--from <bundle>] [--overwrite-edited]\n\
       hdir plugin remove <name> [--with-data]\n\n\
Options:\n  --cwd-file PATH  on exit, write the active panel's folder to PATH (shell integration)\n  -h, --help       help\n  -V, --version    version\n\n\
plugin check: the errors, warnings, files and commands of a plugin (nothing is run)\n\
plugin add: put an example plugin of hdir into the config folder; without a name, list them\n\
plugin search, install, update: from the plugin registry (--from: from a downloaded folder, zip or tar.gz of it)\n\
plugin remove: remove a plugin; one you edited or made is moved aside, not deleted. --with-data: its data folder too\n",
    )
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Options {
    pub cwd_file: Option<PathBuf>,
    pub start_dir: Option<PathBuf>,
}

/// The commands of the plugin registry. `from`: a bundle on this computer;
/// without one the registry is asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Repo {
    Search {
        from: Option<PathBuf>,
        word: Option<OsString>,
    },
    Install {
        from: Option<PathBuf>,
        name: OsString,
    },
    Update {
        from: Option<PathBuf>,
        name: Option<OsString>,
        overwrite: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cli {
    Run(Options),
    Help,
    Version,
    /// `plugin check <folder>`.
    PluginCheck(PathBuf),
    /// `plugin add [name]`.
    PluginAdd(Option<OsString>),
    /// `plugin search`, `install` and `update`.
    PluginRepo(Repo),
    /// `plugin remove <name> [--with-data]`.
    PluginRemove {
        name: OsString,
        with_data: bool,
    },
}

/// What `--version` of `hdir` and `hdir-gui` prints; an update reads it back
/// ([`crate::update::printed_version`]).
pub fn version_line() -> String {
    format!("{} {}", crate::APP_NAME, crate::VERSION)
}

/// Why the screen cannot open, if stdin or stdout is not a terminal
/// (a pipe, a file, or a tool's command runner).
pub fn no_terminal(stdin_tty: bool, stdout_tty: bool) -> Option<String> {
    (!stdin_tty || !stdout_tty).then(|| {
        crate::tr!(
            "터미널에서 실행해야 함 (입력이나 출력이 터미널이 아님)",
            "must be run in a terminal (input or output is not a terminal)"
        )
    })
}

/// Parse the arguments after the program name.
pub fn parse_args<I: IntoIterator<Item = OsString>>(args: I) -> Result<Cli, String> {
    let args: Vec<OsString> = args.into_iter().collect();
    // (two start folders are refused, so these two words are free)
    if let [first, second, rest @ ..] = args.as_slice()
        && first == "plugin"
    {
        if second == "check" {
            return plugin_check(rest);
        }
        if second == "add" {
            return plugin_add(rest);
        }
        if second == "remove" {
            return plugin_remove(rest);
        }
        if let Some(what @ ("search" | "install" | "update")) = second.to_str() {
            return plugin_repo(what, rest);
        }
    }
    let mut opts = Options::default();
    let mut only_positional = false;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let text = arg.to_string_lossy();
        if only_positional || !text.starts_with('-') || text == "-" {
            set_start(&mut opts, arg)?;
        } else if text == "--" {
            only_positional = true;
        } else if text == "-h" || text == "--help" {
            return Ok(Cli::Help);
        } else if text == "-V" || text == "--version" {
            return Ok(Cli::Version);
        } else if text == "--cwd-file" {
            let v = args.next().ok_or_else(cwd_file_needs_path)?;
            set_cwd_file(&mut opts, v)?;
        } else if text.starts_with("--cwd-file=") {
            set_cwd_file(&mut opts, value_after_eq(&arg, "--cwd-file=".len()))?;
        } else {
            return Err(crate::tr!(
                "알 수 없는 옵션: {text}",
                "Unknown option: {text}"
            ));
        }
    }
    Ok(Cli::Run(opts))
}

fn plugin_check(rest: &[OsString]) -> Result<Cli, String> {
    match rest {
        [help] if help == "-h" || help == "--help" => Ok(Cli::Help),
        [folder] => Ok(Cli::PluginCheck(folder.into())),
        _ => Err(crate::tr!(
            "plugin check: 플러그인 폴더 하나가 필요함",
            "plugin check: one plugin folder is required"
        )),
    }
}

fn plugin_add(rest: &[OsString]) -> Result<Cli, String> {
    match rest {
        [help] if help == "-h" || help == "--help" => Ok(Cli::Help),
        [] => Ok(Cli::PluginAdd(None)),
        [name] => Ok(Cli::PluginAdd(Some(name.clone()))),
        _ => Err(crate::tr!(
            "plugin add: 이름은 하나만 받음",
            "plugin add: one name at a time"
        )),
    }
}

fn plugin_remove(rest: &[OsString]) -> Result<Cli, String> {
    let mut with_data = false;
    let mut names = Vec::new();
    for arg in rest {
        let text = arg.to_string_lossy();
        if text == "-h" || text == "--help" {
            return Ok(Cli::Help);
        } else if text == "--with-data" {
            with_data = true;
        } else if text.starts_with('-') {
            return Err(crate::tr!(
                "알 수 없는 옵션: {text}",
                "Unknown option: {text}"
            ));
        } else {
            names.push(arg);
        }
    }
    match names.as_slice() {
        [name] => Ok(Cli::PluginRemove {
            name: (*name).clone(),
            with_data,
        }),
        _ => Err(crate::tr!(
            "plugin remove: 플러그인 이름 하나가 필요함",
            "plugin remove: one plugin name is required"
        )),
    }
}

/// `plugin search`, `install` and `update`.
fn plugin_repo(what: &str, rest: &[OsString]) -> Result<Cli, String> {
    let mut from = None;
    let mut overwrite = false;
    let mut words = Vec::new();
    let mut args = rest.iter();
    let needs_bundle = || {
        crate::tr!(
            "--from: 폴더, zip, tar.gz 하나가 필요함",
            "--from: one folder, zip or tar.gz is required"
        )
    };
    while let Some(arg) = args.next() {
        let text = arg.to_string_lossy();
        let value = if text == "-h" || text == "--help" {
            return Ok(Cli::Help);
        } else if text == "--from" {
            args.next().cloned().ok_or_else(needs_bundle)?
        } else if text.starts_with("--from=") {
            value_after_eq(arg, "--from=".len())
        } else if text == "--overwrite-edited" && what == "update" {
            overwrite = true;
            continue;
        } else if text.starts_with('-') {
            return Err(crate::tr!(
                "알 수 없는 옵션: {text}",
                "Unknown option: {text}"
            ));
        } else {
            words.push(arg.clone());
            continue;
        };
        if value.is_empty() || from.replace(PathBuf::from(value)).is_some() {
            return Err(needs_bundle());
        }
    }
    let mut words = words.into_iter();
    let (first, more) = (words.next(), words.next());
    if more.is_some() {
        return Err(crate::tr!(
            "plugin {what}: 이름이나 낱말은 하나만",
            "plugin {what}: one name or word at a time"
        ));
    }
    Ok(Cli::PluginRepo(match what {
        "search" => Repo::Search { from, word: first },
        "install" => Repo::Install {
            from,
            name: first.ok_or_else(|| {
                crate::tr!(
                    "plugin install: 플러그인 이름이 필요함",
                    "plugin install: a plugin name is required"
                )
            })?,
        },
        _ => Repo::Update {
            from,
            name: first,
            overwrite,
        },
    }))
}

/// `arg` without its first `skip` bytes, keeping non-UTF-8 bytes on unix
/// (lossy on Windows, where the prefix is ASCII anyway).
fn value_after_eq(arg: &OsString, skip: usize) -> OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        OsString::from_vec(arg.as_bytes()[skip..].to_vec())
    }
    #[cfg(not(unix))]
    {
        OsString::from(arg.to_string_lossy()[skip..].to_string())
    }
}

fn cwd_file_needs_path() -> String {
    crate::tr!("--cwd-file: 경로가 필요함", "--cwd-file: path required")
}

fn set_start(opts: &mut Options, v: OsString) -> Result<(), String> {
    if opts.start_dir.replace(PathBuf::from(v)).is_some() {
        return Err(crate::tr!(
            "시작 디렉터리는 하나만 지정할 수 있음",
            "Only one start directory allowed"
        ));
    }
    Ok(())
}

fn set_cwd_file(opts: &mut Options, v: OsString) -> Result<(), String> {
    if v.is_empty() {
        return Err(cwd_file_needs_path());
    }
    if opts.cwd_file.replace(PathBuf::from(v)).is_some() {
        return Err(crate::tr!(
            "--cwd-file은 한 번만 지정할 수 있음",
            "--cwd-file can only be given once"
        ));
    }
    Ok(())
}

/// Write the cwd file atomically (temp file in the same directory, then
/// rename). `Some(dir)`: the raw bytes of `dir`, no newline. `None` (quit
/// without cd): an empty file.
///
/// The temp is created exclusively under a unique name (retrying on a
/// collision), and only a temp this call created is ever removed.
pub fn write_cwd_file(path: &Path, cwd: Option<&Path>) -> io::Result<()> {
    write_cwd_file_with(path, cwd, &mut || fs_ops::temp_sibling(path))
}

fn write_cwd_file_with(
    path: &Path,
    cwd: Option<&Path>,
    next_temp: &mut dyn FnMut() -> PathBuf,
) -> io::Result<()> {
    let (tmp, mut f) = create_temp(next_temp)?;
    let result = (|| {
        if let Some(dir) = cwd {
            // a shell reads a plain path: no `\\?\` it does not know
            let dir = platform::exact(dir);
            f.write_all(&platform::os_bytes(dir.as_os_str()))?;
        }
        drop(f);
        platform::rename_replace(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn create_temp(next: &mut dyn FnMut() -> PathBuf) -> io::Result<(PathBuf, std::fs::File)> {
    for _ in 0..TEMP_ATTEMPTS {
        let tmp = next();
        match platform::create_private_file(&tmp) {
            Ok(f) => return Ok((tmp, f)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        crate::i18n::t(
            "임시 파일 이름을 정하지 못함",
            "Could not pick a temporary file name",
        ),
    ))
}

const TEMP_ATTEMPTS: usize = 100;

/// Directory hdir starts in: `arg` resolved to its final physical path first
/// (symlinks before any `..`), then that exact path is validated.
pub fn start_dir(arg: Option<&Path>) -> Result<PathBuf, String> {
    let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    start_dir_in(arg, &base)
}

/// [`start_dir`] with the folder hdir was started in given (a relative
/// `foo.` is read from there, as it is).
pub fn start_dir_in(arg: Option<&Path>, base: &Path) -> Result<PathBuf, String> {
    let Some(arg) = arg else {
        return Ok(base.to_path_buf());
    };
    crate::cmdline::canonical_dir_in(arg, base).map_err(|e| format!("{}: {e}", arg.display()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_screen_needs_a_terminal_on_both_ends() {
        assert_eq!(super::no_terminal(true, true), None);
        assert!(super::no_terminal(false, true).is_some());
        assert!(super::no_terminal(true, false).is_some());
        let msg =
            crate::i18n::with_lang(crate::i18n::Lang::En, || super::no_terminal(false, false));
        assert!(msg.unwrap().contains("terminal"));
    }

    use super::*;
    use std::fs;

    fn args(a: &[&str]) -> Vec<OsString> {
        a.iter().map(OsString::from).collect()
    }

    fn run(a: &[&str]) -> Result<Cli, String> {
        parse_args(args(a))
    }

    fn opts(cwd_file: Option<&str>, start: Option<&str>) -> Result<Cli, String> {
        Ok(Cli::Run(Options {
            cwd_file: cwd_file.map(PathBuf::from),
            start_dir: start.map(PathBuf::from),
        }))
    }

    #[test]
    fn no_args_and_plain_start_dir() {
        assert_eq!(run(&[]), opts(None, None));
        assert_eq!(run(&["/tmp"]), opts(None, Some("/tmp")));
    }

    #[test]
    fn cwd_file_forms() {
        assert_eq!(run(&["--cwd-file", "/t/x"]), opts(Some("/t/x"), None));
        assert_eq!(run(&["--cwd-file=/t/x"]), opts(Some("/t/x"), None));
        assert_eq!(
            run(&["--cwd-file", "/t/x", "/d"]),
            opts(Some("/t/x"), Some("/d"))
        );
        assert_eq!(
            run(&["/d", "--cwd-file", "/t/x"]),
            opts(Some("/t/x"), Some("/d"))
        );
    }

    #[test]
    fn plugin_check_is_a_command_and_plugin_alone_a_folder() {
        let folder = "a b/한글 'q'";
        assert_eq!(
            run(&["plugin", "check", folder]),
            Ok(Cli::PluginCheck(folder.into()))
        );
        assert_eq!(run(&["plugin"]), opts(None, Some("plugin")));
        assert_eq!(run(&["./plugin"]), opts(None, Some("./plugin")));
        assert_eq!(run(&["plugin", "check", "--help"]), Ok(Cli::Help));
        assert!(run(&["plugin", "check"]).is_err());
        assert!(run(&["plugin", "check", "a", "b"]).is_err());
        assert!(usage().contains("plugin check"));
    }

    #[test]
    fn plugin_search_install_and_update_read_a_bundle() {
        let from = "a b/한글's.zip";
        let some = || Some(PathBuf::from(from));
        let repo = |r| Ok(Cli::PluginRepo(r));
        assert_eq!(
            run(&["plugin", "search", "--from", from, "s 3"]),
            repo(Repo::Search {
                from: some(),
                word: Some("s 3".into())
            })
        );
        assert_eq!(
            run(&["plugin", "search"]),
            repo(Repo::Search {
                from: None,
                word: None
            })
        );
        let install = || {
            repo(Repo::Install {
                from: some(),
                name: "s3".into(),
            })
        };
        assert_eq!(run(&["plugin", "install", "--from", from, "s3"]), install());
        let joined = format!("--from={from}");
        assert_eq!(run(&["plugin", "install", "s3", &joined]), install());
        assert_eq!(
            run(&["plugin", "update", "--from", from, "--overwrite-edited"]),
            repo(Repo::Update {
                from: some(),
                name: None,
                overwrite: true
            })
        );
        assert_eq!(
            run(&["plugin", "update", "s3"]),
            repo(Repo::Update {
                from: None,
                name: Some("s3".into()),
                overwrite: false
            })
        );
        for bad in [
            &["plugin", "install"][..],
            &["plugin", "install", "a", "b"],
            &["plugin", "search", "a", "b"],
            &["plugin", "search", "--from"],
            &["plugin", "search", "--from="],
            &["plugin", "search", "--from", "x", "--from", "y"],
            &["plugin", "install", "a", "--overwrite-edited"],
            &["plugin", "update", "--force"],
        ] {
            assert!(run(bad).is_err(), "{bad:?}");
        }
        assert_eq!(run(&["plugin", "update", "--help"]), Ok(Cli::Help));
        for word in ["plugin search", "plugin install", "plugin update"] {
            assert!(usage().contains(word), "{word}");
        }
    }

    #[test]
    fn plugin_remove_takes_one_name_and_maybe_the_data() {
        let remove = |name: &str, with_data| {
            Ok(Cli::PluginRemove {
                name: name.into(),
                with_data,
            })
        };
        assert_eq!(run(&["plugin", "remove", "s3"]), remove("s3", false));
        for words in [["--with-data", "a b's"], ["a b's", "--with-data"]] {
            let got = run(&["plugin", "remove", words[0], words[1]]);
            assert_eq!(got, remove("a b's", true));
        }
        for bad in [
            &["plugin", "remove"][..],
            &["plugin", "remove", "--with-data"],
            &["plugin", "remove", "a", "b"],
            &["plugin", "remove", "a", "--force"],
        ] {
            assert!(run(bad).is_err(), "{bad:?}");
        }
        assert_eq!(run(&["plugin", "remove", "--help"]), Ok(Cli::Help));
        assert!(usage().contains("plugin remove"));
    }

    #[test]
    fn plugin_add_takes_one_name_or_none() {
        assert_eq!(run(&["plugin", "add"]), Ok(Cli::PluginAdd(None)));
        let s3 = Some("s3".into());
        assert_eq!(run(&["plugin", "add", "s3"]), Ok(Cli::PluginAdd(s3)));
        assert_eq!(run(&["plugin", "add", "--help"]), Ok(Cli::Help));
        assert!(run(&["plugin", "add", "a", "b"]).is_err());
        assert!(usage().contains("plugin add"));
    }

    #[test]
    fn help_version_and_double_dash() {
        assert_eq!(run(&["--help"]), Ok(Cli::Help));
        assert_eq!(run(&["-h"]), Ok(Cli::Help));
        assert_eq!(run(&["--version"]), Ok(Cli::Version));
        assert_eq!(run(&["-V"]), Ok(Cli::Version));
        assert_eq!(run(&["--", "--weird"]), opts(None, Some("--weird")));
    }

    #[test]
    fn errors() {
        assert!(run(&["--cwd-file"]).unwrap_err().contains("--cwd-file"));
        assert!(run(&["--cwd-file="]).is_err());
        assert!(run(&["--bogus"]).unwrap_err().contains("--bogus"));
        assert!(run(&["/a", "/b"]).is_err(), "one start dir only");
        assert!(run(&["--cwd-file", "a", "--cwd-file", "b"]).is_err());
    }

    #[test]
    fn writes_exact_bytes_without_newline_and_leaves_no_temp() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("cwd");
        std::fs::write(&f, "old contents that are longer").unwrap();
        write_cwd_file(&f, Some(Path::new("/tmp/한글 dir"))).unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), "/tmp/한글 dir".as_bytes());
        let names: Vec<_> = std::fs::read_dir(t.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, [OsString::from("cwd")]);
    }

    #[test]
    fn no_cd_truncates_to_empty() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("cwd");
        std::fs::write(&f, "/stale").unwrap();
        write_cwd_file(&f, None).unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"");
        let fresh = t.path().join("new");
        write_cwd_file(&fresh, None).unwrap();
        assert!(fresh.exists());
    }

    #[test]
    fn missing_directory_is_an_error() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("nope/cwd");
        assert!(write_cwd_file(&f, Some(Path::new("/x"))).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_path_bytes_are_preserved() {
        use std::os::unix::ffi::OsStrExt;
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("cwd");
        let dir = Path::new(std::ffi::OsStr::from_bytes(b"/tmp/\xff\xfe"));
        write_cwd_file(&f, Some(dir)).unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"/tmp/\xff\xfe");
    }

    #[test]
    fn temp_is_a_hidden_sibling_and_no_temp_is_left_behind() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("cwd");
        write_cwd_file(&f, None).unwrap();
        let names: Vec<_> = fs::read_dir(t.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, [std::ffi::OsString::from("cwd")]);
    }

    #[test]
    #[cfg(unix)]
    fn cwd_file_equals_form_keeps_non_utf8_bytes() {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        let raw = OsString::from_vec(b"--cwd-file=/t/\xff\xfe".to_vec());
        match parse_args([raw]) {
            Ok(Cli::Run(o)) => {
                assert_eq!(o.cwd_file.unwrap().as_os_str().as_bytes(), b"/t/\xff\xfe")
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn cwd_file_write_never_deletes_a_file_it_did_not_create() {
        let d = tempfile::tempdir().unwrap();
        let target = d.path().join("cwd");
        let foreign = fs_ops::temp_sibling(&target);
        fs::write(&foreign, "foreign").unwrap();
        let mut names = vec![d.path().join("fresh"), foreign.clone()];
        let mut next = || names.pop().unwrap();
        write_cwd_file_with(&target, Some(Path::new("/x/y")), &mut next).unwrap();
        assert!(!d.path().join("fresh").exists());
        assert_eq!(fs::read(&target).unwrap(), b"/x/y");
        assert_eq!(fs::read(&foreign).unwrap(), b"foreign");
    }

    #[test]
    fn start_dir_resolves_symlink_before_dotdot_and_validates_the_result() {
        let d = tempfile::tempdir().unwrap();
        let base = crate::platform::canonicalize(d.path()).unwrap();
        // Path::join folds `..` textually on Windows verbatim paths: append raw.
        let raw = |b: &Path, rel: &str| PathBuf::from(format!("{}/{rel}", b.display()));
        fs::create_dir_all(base.join("real/inner")).unwrap();
        fs::create_dir(base.join("other")).unwrap();
        fs::write(base.join("real/file"), "").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(base.join("real/inner"), base.join("link")).unwrap();
            // physical: link -> real/inner, so link/.. is real
            assert_eq!(
                start_dir(Some(&raw(&base, "link/.."))),
                Ok(base.join("real"))
            );
        }
        assert_eq!(
            start_dir(Some(&raw(&base, "real/../other"))),
            Ok(base.join("other"))
        );
        assert!(start_dir(Some(&raw(&base, "missing/.."))).is_err());
        assert!(start_dir(Some(&base.join("real/file"))).is_err());
    }

    #[test]
    fn parse_errors_in_english() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let e = super::parse_args(["--bogus".into()]).unwrap_err();
            assert_eq!(e, "Unknown option: --bogus");
            let e = super::parse_args(["a".into(), "b".into()]).unwrap_err();
            assert_eq!(e, "Only one start directory allowed");
        });
    }

    #[cfg(windows)]
    #[test]
    fn alias202_the_cwd_file_holds_a_plain_path() {
        let t = tempfile::tempdir().unwrap();
        let file = t.path().join("cwd");
        write_cwd_file(&file, Some(std::path::Path::new(r"\\?\C:\Users\a b\한글"))).unwrap();
        assert_eq!(
            std::fs::read(&file).unwrap(),
            r"C:\Users\a b\한글".as_bytes()
        );
    }

    #[test]
    fn alias202_a_relative_start_folder_is_read_as_it_is_written() {
        let d = crate::testutil::AliasDir::look_alikes();
        for (arg, inner) in [("foo.", "in_dot"), ("foo ", "in_space"), ("foo", "in_foo")] {
            let got = start_dir_in(Some(Path::new(arg)), d.root()).unwrap();
            assert_eq!(
                fs::read_to_string(got.join(inner)).unwrap(),
                inner,
                "{arg:?} -> {got:?}"
            );
        }
        assert_eq!(start_dir_in(None, d.root()), Ok(d.root().to_path_buf()));
        assert!(start_dir_in(Some(Path::new("missing.")), d.root()).is_err());
    }
}
