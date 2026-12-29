//! `hdir plugin add`: the examples hdir comes with, written into the config
//! folder. Nothing is started and nothing is allowed: hdir asks before the
//! first run, as for any plugin.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::i18n::t;
use crate::search_view::escaped;

pub struct Example {
    pub name: &'static str,
    /// What it shows and what it needs, in Korean and English.
    about: [&'static str; 2],
    /// `plugin.toml` first.
    files: &'static [(&'static str, &'static str)],
}

macro_rules! files {
    ($folder:literal: $($file:literal),+) => {
        &[$(($file, include_str!(concat!("../../examples/plugins/", $folder, "/", $file)))),+]
    };
}

const UNIX: &[Example] = &[
    Example {
        name: "s3",
        about: [
            "S3 버킷: 보기, 내려받기, 올리기 (aws 명령이 필요함)",
            "S3 buckets: view, download, upload (needs the aws program)",
        ],
        files: files!("s3": "plugin.toml", "s3.sh"),
    },
    Example {
        name: "k8s-pods",
        about: [
            "Kubernetes 파드: 로그, 셸, 삭제 (kubectl이 필요함)",
            "Kubernetes pods: logs, shell, delete (needs kubectl)",
        ],
        files: files!("k8s-pods": "plugin.toml", "list.sh", "pod.sh"),
    },
];

const WINDOWS: &[Example] = &[
    Example {
        name: "s3",
        about: [
            "S3 버킷: 보기, 내려받기, 올리기 (aws.exe가 필요함)",
            "S3 buckets: view, download, upload (needs aws.exe)",
        ],
        files: files!("windows-s3": "plugin.toml", "s3.ps1"),
    },
    Example {
        name: "windows-services",
        about: [
            "Windows 서비스: 보기만",
            "The services of Windows, to look at only",
        ],
        files: files!("windows-services": "plugin.toml", "list.ps1"),
    },
];

/// Those for this system.
pub fn examples(windows: bool) -> &'static [Example] {
    if windows { WINDOWS } else { UNIX }
}

/// What `hdir plugin add` without a name prints.
pub fn list(windows: bool) -> String {
    let mut out = String::from(t(
        "hdir plugin add <이름> 으로 설정 폴더에 넣음:\n",
        "hdir plugin add <name> puts one into the config folder:\n",
    ));
    for e in examples(windows) {
        let about = t(e.about[0], e.about[1]);
        out.push_str(&format!("  {:<18}{about}\n", e.name));
    }
    out
}

/// Writes the example `name` into `<config_dir>/plugins/`. What is there under
/// that name already is not touched.
pub fn add(config_dir: &Path, name: &str, windows: bool) -> Result<PathBuf, String> {
    let example = examples(windows).iter().find(|e| e.name == name);
    let example = example.ok_or_else(|| {
        let name = escaped(name);
        let list = list(windows);
        crate::tr!(
            "그런 예제가 없음: {name}\n{list}",
            "no such example: {name}\n{list}"
        )
    })?;
    super::root::refusal(config_dir)?;
    let dir = config_dir.join("plugins").join(name);
    let shown = || escaped(&dir.to_string_lossy());
    make(&dir, example.files).map_err(|e| match e.kind() {
        io::ErrorKind::AlreadyExists => crate::tr!(
            "이미 있어 그대로 둠: {} (새로 넣으려면 그 폴더의 이름을 바꾸거나 지울 것)",
            "it is there already and was left alone: {} (rename or remove that folder to add it anew)",
            shown()
        ),
        _ => crate::tr!("만들 수 없음: {} ({e})", "cannot make {} ({e})", shown()),
    })?;
    Ok(dir)
}

/// Nobody else may write what hdir is to run (`trust`), whatever the umask.
fn folder() -> fs::DirBuilder {
    #[allow(unused_mut)]
    let mut b = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o755);
    b
}

fn make(dir: &Path, files: &[(&str, &str)]) -> io::Result<()> {
    if let Some(parent) = dir.parent() {
        folder().recursive(true).create(parent)?;
    }
    // (made here or refused, a link that leads nowhere too)
    folder().create(dir)?;
    let mut made = Vec::new();
    let done = files.iter().try_for_each(|(name, text)| {
        let path = dir.join(name);
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            let mode = if text.starts_with("#!") { 0o755 } else { 0o644 };
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, mode);
        }
        let mut file = options.open(&path)?;
        made.push(path);
        file.write_all(text.as_bytes())
    });
    if done.is_err() {
        // half a plugin: only what was made here, and the folder when empty
        for path in made {
            let _ = fs::remove_file(path);
        }
        let _ = fs::remove_dir(dir);
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin::{check, find};

    #[test]
    fn an_added_example_is_a_plugin_that_can_be_used() {
        for e in examples(cfg!(windows)) {
            let cfg = tempfile::tempdir().unwrap();
            let dir = add(cfg.path(), e.name, cfg!(windows)).unwrap();
            assert_eq!(dir, cfg.path().join("plugins").join(e.name));
            let found = find::find(cfg.path());
            assert_eq!(found.plugins.len(), 1);
            assert_eq!(found.plugins[0].warnings, Vec::<String>::new());
            let report = check::check(&dir);
            assert!(report.ok, "{}", report.text);
            assert!(!report.text.contains("Warning"), "{}", report.text);
            for (name, text) in e.files {
                assert_eq!(fs::read_to_string(dir.join(name)).unwrap(), *text);
            }
            // only the plugin: no yes to it was written
            assert_eq!(fs::read_dir(cfg.path()).unwrap().count(), 1);
        }
    }

    #[test]
    fn root_adds_none_to_a_users_folder() {
        let cfg = tempfile::tempdir().unwrap();
        let _root = crate::plugin::root::pretend(cfg.path());
        let name = examples(cfg!(windows))[0].name;
        assert!(add(cfg.path(), name, cfg!(windows)).is_err());
        assert_eq!(fs::read_dir(cfg.path()).unwrap().count(), 0);
    }

    #[test]
    fn those_of_both_systems_are_whole() {
        for windows in [false, true] {
            for e in examples(windows) {
                assert_eq!(e.files[0].0, "plugin.toml");
                let (m, warnings) = crate::plugin::manifest::parse(e.files[0].1).unwrap();
                assert!(warnings.is_empty(), "{}: {warnings:?}", e.name);
                let words = m.list.iter().chain(m.actions.iter().flat_map(|a| &a.run));
                for file in words.filter_map(|w| w.literal()?.strip_prefix("./")) {
                    assert!(e.files.iter().any(|f| f.0 == file), "{}: {file}", e.name);
                }
                assert!(list(windows).contains(e.name));
            }
        }
    }

    #[test]
    fn what_is_there_is_left_alone() {
        let cfg = tempfile::tempdir().unwrap();
        let mine = cfg.path().join("plugins").join("s3");
        fs::create_dir_all(&mine).unwrap();
        fs::write(mine.join("plugin.toml"), "mine").unwrap();
        for windows in [false, true] {
            let why = add(cfg.path(), "s3", windows).unwrap_err();
            assert!(why.contains("s3"), "{why}");
        }
        assert_eq!(
            fs::read_to_string(mine.join("plugin.toml")).unwrap(),
            "mine"
        );
        assert_eq!(fs::read_dir(&mine).unwrap().count(), 1);
    }

    #[test]
    fn a_name_that_is_no_example_makes_nothing() {
        let cfg = tempfile::tempdir().unwrap();
        for name in ["", "nope", "..", "../s3", "s3/", "/s3"] {
            let why = add(cfg.path(), name, false).unwrap_err();
            assert!(why.contains("k8s-pods"), "it says which there are: {why}");
        }
        assert_eq!(fs::read_dir(cfg.path()).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn half_a_plugin_is_taken_back() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("p");
        assert!(make(&dir, &[("a", "x"), ("no/such", "y")]).is_err());
        assert!(!dir.exists());
    }
}
