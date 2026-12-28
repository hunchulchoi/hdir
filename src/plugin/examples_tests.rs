//! The plugins of `examples/plugins`. The shell one runs with a `kubectl` of
//! the test's own and a `PATH` that holds nothing else: no real one can be
//! reached.

use std::fs;
use std::path::{Path, PathBuf};

use super::{manifest, trust};

fn example(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("examples/plugins")
        .join(name)
}

fn read(name: &str) -> (manifest::Manifest, Vec<PathBuf>) {
    let dir = example(name);
    let text = fs::read_to_string(dir.join("plugin.toml")).unwrap();
    let (m, warnings) = manifest::parse(&text).unwrap();
    assert_eq!(warnings, Vec::<String>::new(), "{name}");
    let files = trust::folder_files(&dir, &m, false).unwrap();
    (m, files)
}

#[test]
fn the_pod_example_reads_without_a_warning() {
    let (m, files) = read("k8s-pods");
    assert_eq!(files, [PathBuf::from("list.sh"), PathBuf::from("pod.sh")]);
    let keys: Vec<_> = m.actions.iter().map(|a| (a.key, a.show)).collect();
    use manifest::Show::{Quiet, Screen, View};
    assert_eq!(
        keys,
        [
            (Some('l'), View),
            (Some('i'), View),
            (Some('e'), Screen),
            (Some('d'), Quiet),
        ]
    );
}

#[test]
fn the_services_example_reads_without_a_warning_and_only_looks() {
    let (m, files) = read("windows-services");
    assert_eq!(files, [PathBuf::from("list.ps1")]);
    assert!(m.actions.is_empty());
    let script = fs::read_to_string(example("windows-services").join("list.ps1")).unwrap();
    for verb in ["Start-", "Stop-", "Restart-", "Set-", "Remove-"] {
        assert!(!script.contains(verb), "{verb}");
    }
    // Windows PowerShell reads a script with no mark as the system's code page
    assert!(script.is_ascii());
}

/// Both read buckets the same way, one by `sh` and one by PowerShell.
#[test]
fn the_bucket_examples_have_the_same_places_and_actions() {
    let (sh, files) = read("s3");
    assert_eq!(files, [PathBuf::from("s3.sh")]);
    let (ps, files) = read("windows-s3");
    assert_eq!(files, [PathBuf::from("s3.ps1")]);
    assert!(sh.places && ps.places);
    let what = |m: &manifest::Manifest| {
        let actions = m.actions.iter();
        let actions = actions.map(|a| (a.key, a.title.clone(), a.show, a.asks(), a.timeout));
        (m.columns.clone(), actions.collect::<Vec<_>>())
    };
    assert_eq!(what(&sh), what(&ps));
    // what writes is shown and asked about first
    let asked: Vec<_> = sh.actions.iter().filter(|a| a.asks()).collect();
    let asked: Vec<_> = asked.iter().filter_map(|a| a.key).collect();
    assert_eq!(asked, ['c', 'u', 'd']);
    // Windows PowerShell reads a script with no mark as the system's code page
    let script = fs::read_to_string(example("windows-s3").join("s3.ps1")).unwrap();
    assert!(script.is_ascii());
}

#[cfg(unix)]
mod buckets;

#[cfg(unix)]
mod shell {
    use std::process::{Command, Output};

    use super::*;
    use crate::plugin::output;
    use crate::testutil::write_script;

    const KUBECTL: &str = "#!/bin/sh\n\
        printf '%s\\n' \"$*\" >> \"$FAKE_LOG\"\n\
        if [ \"$1\" = get ]; then\n\
        printf '%s\\n' 'default      web-1   Running   node-a' \\\n\
        'kube-system  dns-0   Pending   <none>'\n\
        fi\n";

    struct Box_ {
        tmp: tempfile::TempDir,
        plugin: PathBuf,
    }

    fn sandbox() -> Box_ {
        let tmp = tempfile::tempdir().unwrap();
        let plugin = tmp.path().join("k8s 한글");
        fs::create_dir_all(&plugin).unwrap();
        for file in ["list.sh", "pod.sh"] {
            let text = fs::read_to_string(example("k8s-pods").join(file)).unwrap();
            assert!(!text.contains("/kubectl"), "{file}: by PATH only");
            write_script(&plugin.join(file), &text);
        }
        let bin = tmp.path().join("bin");
        fs::create_dir(&bin).unwrap();
        write_script(&bin.join("kubectl"), KUBECTL);
        write_script(&bin.join("awk"), "#!/bin/sh\nexec /usr/bin/awk \"$@\"\n");
        fs::write(tmp.path().join("kubeconfig"), "").unwrap();
        Box_ { tmp, plugin }
    }

    impl Box_ {
        fn run(&self, script: &str, args: &[&str]) -> Output {
            let bin = self.tmp.path().join("bin");
            assert!(bin.join("kubectl").is_file(), "no stand-in, nothing runs");
            Command::new(self.plugin.join(script))
                .args(args)
                .current_dir(&self.plugin)
                .env_clear()
                .env("PATH", &bin)
                .env("HOME", self.tmp.path())
                .env("KUBECONFIG", self.tmp.path().join("kubeconfig"))
                .env("FAKE_LOG", self.tmp.path().join("log"))
                .output()
                .unwrap()
        }

        fn calls(&self) -> Vec<String> {
            let log = fs::read_to_string(self.tmp.path().join("log")).unwrap_or_default();
            log.lines().map(String::from).collect()
        }
    }

    #[test]
    fn its_list_is_read_as_rows() {
        let b = sandbox();
        let out = b.run("list.sh", &[]);
        assert!(out.status.success(), "{out:?}");
        let listing = output::parse(&out.stdout, false, manifest::Format::Tsv).unwrap();
        let rows: Vec<_> = listing.rows.iter().map(|r| r.cells.clone()).collect();
        assert_eq!(
            rows,
            [
                ["default/web-1", "Running", "node-a"],
                ["kube-system/dns-0", "Pending", "<none>"],
            ]
        );
        assert_eq!(listing.rows[0].id, "default/web-1");
        assert_eq!(b.calls().len(), 1, "the stand-in was what ran");
    }

    #[test]
    fn each_action_names_the_namespace_and_the_pod() {
        let b = sandbox();
        for verb in ["logs", "describe", "shell", "delete"] {
            let out = b.run("pod.sh", &[verb, "--", "my-ns/web.1-x"]);
            assert!(out.status.success(), "{verb}: {out:?}");
        }
        assert_eq!(
            b.calls(),
            [
                "logs --tail=500 -n my-ns -- web.1-x",
                "describe pod -n my-ns -- web.1-x",
                "exec -it -n my-ns web.1-x -- sh",
                "delete pod -n my-ns -- web.1-x",
            ]
        );
    }

    #[test]
    fn an_id_that_is_not_a_pod_reaches_no_kubectl() {
        let b = sandbox();
        let odd = [
            "noslash",
            "-n/web",
            "ns/-rf",
            "ns/--all",
            "ns/",
            "/web",
            "ns/a b",
            "ns/a;b",
            "ns/$(x)",
            "ns/a/b",
            "ns/*",
            "ns/web'\"",
            "ns/한글",
            "ns/Web",
        ];
        for id in odd {
            let out = b.run("pod.sh", &["delete", "--", id]);
            assert!(!out.status.success(), "{id}");
        }
        let out = b.run("pod.sh", &["apply", "--", "ns/web"]);
        assert!(!out.status.success(), "an unknown verb");
        assert_eq!(b.calls(), Vec::<String>::new());
    }
}
