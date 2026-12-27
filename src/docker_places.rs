//! Where a container comes from on the disk (HDIR-444): the folder and the
//! files of its compose project and the folders that are mounted in it. Pure.
//!
//! Only these are asked for: all that `docker inspect` knows has the values
//! of the environment, passwords among them.

use std::collections::HashSet;

use serde_json::Value;

use crate::docker::valid_id;

/// What compose (and podman-compose) write on a container.
const FORMAT: &str = concat!(
    "{{json (index .Config.Labels \"com.docker.compose.project.working_dir\")}} ",
    "{{json (index .Config.Labels \"com.docker.compose.project.config_files\")}} ",
    "{{json (index .Config.Labels \"com.docker.compose.project.environment_file\")}} ",
    "{{json .Mounts}}"
);
/// More places than these are not listed.
const MOST: usize = 200;
/// A longer path is no path. (A cut one would be another.)
const MAX_PATH: usize = 4096;

/// In the order they are listed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum What {
    /// The folder `docker compose` worked in.
    Folder,
    Config,
    Env,
    /// Of the host, seen in the container.
    Mount,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Place {
    pub what: What,
    /// On the computer whose docker it is, or on the one that ran compose.
    pub path: String,
}

/// The question about these containers, one line each in the answer.
pub fn inspect_args(ids: &[String]) -> Result<Vec<String>, String> {
    if let Some(bad) = ids.iter().find(|id| !valid_id(id)) {
        return Err(crate::tr!(
            "컨테이너 ID가 아님: {}",
            "Not a container id: {}",
            crate::docker::clip(bad, 80)
        ));
    }
    let head = ["inspect", "--type", "container", "--format", FORMAT, "--"];
    let head = head.iter().map(|s| s.to_string());
    Ok(head.chain(ids.iter().cloned()).collect())
}

/// The places in the answer, each once: the project's first, then what is
/// mounted, by name (docker gives those in any order). How many lines were
/// not understood.
pub fn parse_places(out: &[u8]) -> (Vec<Place>, usize) {
    let text = String::from_utf8_lossy(out);
    let mut places: Vec<Place> = Vec::new();
    let mut seen = HashSet::new();
    let mut unread = 0;
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let values: Result<Vec<Value>, _> = serde_json::Deserializer::from_str(line)
            .into_iter()
            .collect();
        match values.as_deref() {
            Ok([folder, config, env, mounts]) => {
                let label = |v: &Value| v.as_str().unwrap_or("").to_string();
                let folder = label(folder);
                let mut add = |what, path: String| {
                    let odd = path.is_empty() || path.len() > MAX_PATH || path.contains('\0');
                    // (one folder may be the project's and mounted as well)
                    if !odd && places.len() < MOST && seen.insert(path.clone()) {
                        places.push(Place { what, path });
                    }
                };
                add(What::Folder, folder.clone());
                for (what, files) in [(What::Config, config), (What::Env, env)] {
                    for file in files_of(&label(files)) {
                        add(what, beneath(&folder, &file));
                    }
                }
                for m in mounts.as_array().into_iter().flatten() {
                    // a volume is docker's own folder: root's alone
                    if m["Type"] == "bind" {
                        add(What::Mount, label(&m["Source"]));
                    }
                }
            }
            _ => unread += 1,
        }
    }
    // the files of a project stay in the order compose reads them in
    places.sort_by(|a, b| {
        let by_name = || match a.what {
            What::Mount => a.path.cmp(&b.path),
            _ => std::cmp::Ordering::Equal,
        };
        a.what.cmp(&b.what).then_with(by_name)
    });
    (places, unread)
}

/// The files that one label names, joined by commas. A name may hold a comma
/// too: compose writes whole paths, so where the first is one the next begins
/// only at a comma with a whole path after it. `-` was read from a pipe.
fn files_of(label: &str) -> Vec<String> {
    let whole = is_whole(label);
    let mut files: Vec<String> = Vec::new();
    for piece in label.split(',') {
        match files.last_mut() {
            Some(last) if whole && !is_whole(piece) => {
                last.push(',');
                last.push_str(piece);
            }
            _ => files.push(piece.to_string()),
        }
    }
    files.retain(|f| f != "-" && !f.is_empty());
    files
}

/// Old versions of compose name the files as they were given.
fn beneath(folder: &str, file: &str) -> String {
    if is_whole(file) || folder.is_empty() {
        return file.to_string();
    }
    let sign = if posix(folder) { '/' } else { '\\' };
    let file = file.strip_prefix("./").unwrap_or(file);
    format!("{}{sign}{file}", folder.trim_end_matches(['/', '\\']))
}

fn posix(path: &str) -> bool {
    path.starts_with('/')
}

/// `C:\x`, `C:/x`, `\\server\share`.
fn windows(path: &str) -> bool {
    match path.as_bytes() {
        [b'\\', b'\\', ..] => true,
        [drive, b':', b'\\' | b'/', ..] => drive.is_ascii_alphabetic(),
        _ => false,
    }
}

fn is_whole(path: &str) -> bool {
    posix(path) || windows(path)
}

/// Can a computer of this kind have such a path? `/home/x` on Windows would
/// be looked for on the drive the panel is on: compose ran somewhere else
/// (in WSL, or on another computer).
pub fn can_be_on(path: &str, on_windows: bool) -> bool {
    if on_windows {
        windows(path)
    } else {
        posix(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// docker 28.0.4 with compose 2.38.2 (a runner of GitHub, 2026-12-27):
    /// a project of two files, one in the folder `a, b`; then a container
    /// that compose does not know.
    const TWO: &str = concat!(
        r#""/home/runner/shop" "/home/runner/shop/compose.yml,/home/runner/a, b/over.yml" "/home/runner/shop/my.env" "#,
        r#"[{"Type":"bind","Source":"/home/runner/shop/one.conf","Destination":"/etc/one.conf","Mode":"ro","RW":false,"Propagation":"rprivate"},"#,
        r#"{"Type":"volume","Name":"shop_vol","Source":"/var/lib/docker/volumes/shop_vol/_data","Destination":"/vol","Driver":"local","Mode":"rw","RW":true,"Propagation":""},"#,
        r#"{"Type":"bind","Source":"/home/runner/shop/data dir","Destination":"/data","Mode":"rw","RW":true,"Propagation":"rprivate"}]"#,
        "\n\"\" \"\" \"\" []\n"
    );
    /// podman 4.9.3.
    const PODMAN: &str = r#""" "" "" [{"Type":"bind","Source":"/home/runner/shop","Destination":"/s","Driver":"","Mode":"","Options":["rbind"],"RW":true,"Propagation":"rprivate"}]"#;

    fn found(out: &str) -> Vec<(What, String)> {
        let (places, unread) = parse_places(out.as_bytes());
        assert_eq!(unread, 0, "{out}");
        places.into_iter().map(|p| (p.what, p.path)).collect()
    }

    fn project(folder: &str, config: &str, env: &str) -> Vec<(What, String)> {
        let [folder, config, env] = [folder, config, env].map(|s| Value::from(s).to_string());
        found(&format!("{folder} {config} {env} []"))
    }

    fn configs(folder: &str, config: &str) -> Vec<String> {
        project(folder, config, "")
            .into_iter()
            .filter(|(what, _)| *what == What::Config)
            .map(|(_, path)| path)
            .collect()
    }

    #[test]
    fn the_folder_the_files_and_the_mounts() {
        let want = [
            (What::Folder, "/home/runner/shop"),
            (What::Config, "/home/runner/shop/compose.yml"),
            (What::Config, "/home/runner/a, b/over.yml"),
            (What::Env, "/home/runner/shop/my.env"),
            (What::Mount, "/home/runner/shop/data dir"),
            (What::Mount, "/home/runner/shop/one.conf"),
        ];
        assert_eq!(found(TWO), want.map(|(w, p)| (w, p.to_string())));
        assert_eq!(
            found(PODMAN),
            [(What::Mount, "/home/runner/shop".to_string())]
        );
        assert_eq!(found("\"\" \"\" \"\" []\n"), []);
        // two of one stack: each place once
        assert_eq!(found(&format!("{TWO}{TWO}")), found(TWO));
        // no labels at all, no mounts at all
        assert_eq!(found("null null null null"), []);
    }

    #[test]
    fn the_files_of_a_project() {
        assert_eq!(configs("/s", "/s/a.yml,/s/b.yml"), ["/s/a.yml", "/s/b.yml"]);
        assert_eq!(configs("/s", "/s/a,b.yml"), ["/s/a,b.yml"]);
        assert_eq!(
            configs(r"C:\s", r"C:\s\a.yml,D:\b.yml"),
            [r"C:\s\a.yml", r"D:\b.yml"]
        );
        // an old compose: as they were given
        assert_eq!(
            configs("/s/", "docker-compose.yml,./x.yml"),
            ["/s/docker-compose.yml", "/s/x.yml"]
        );
        assert_eq!(configs(r"C:\s", "a.yml"), [r"C:\s\a.yml"]);
        // from a pipe
        assert_eq!(project("/tmp", "-", ""), [(What::Folder, "/tmp".into())]);
        // a new line in a name
        assert_eq!(configs("/s", "/s/a\nb.yml"), ["/s/a\nb.yml"]);
    }

    #[test]
    fn what_is_no_path_is_left_out_and_what_is_no_answer_counted() {
        let long = format!("/{}", "x".repeat(MAX_PATH));
        assert_eq!(project(&long, "/a\0b", ""), []);
        let (places, unread) = parse_places(b"WARNING: x\n\"/s\" \"\" \"\" []\n\"/t\" \"\"\n");
        assert_eq!((places.len(), unread), (1, 2));
    }

    #[test]
    fn a_label_cannot_fill_the_list() {
        let many: Vec<_> = (0..2000).map(|i| format!("/s/{i}")).collect();
        assert_eq!(configs("", &many.join(",")).len(), MOST);
    }

    #[test]
    fn the_question_leaves_the_environment_out() {
        let id = "0123456789ab".to_string();
        let args = inspect_args(&[id.clone(), id.clone()]).unwrap();
        assert_eq!(args[..4], ["inspect", "--type", "container", "--format"]);
        assert_eq!(args[5..], ["--".to_string(), id.clone(), id.clone()]);
        let format = &args[4];
        for whole in [".Env", "json .}", "json .Config}", "json .Config.Labels}"] {
            assert!(!format.contains(whole), "{format}");
        }
        assert!(inspect_args(&[id, "--help".into()]).is_err());
    }

    #[test]
    fn a_path_is_of_one_kind_of_computer() {
        for (path, windows, other) in [
            ("/home/x", false, true),
            (r"C:\x", true, false),
            ("c:/x", true, false),
            (r"\\srv\x", true, false),
            ("x", false, false),
            ("C:x", false, false),
        ] {
            assert_eq!(can_be_on(path, true), windows, "{path}");
            assert_eq!(can_be_on(path, false), other, "{path}");
        }
    }
}
