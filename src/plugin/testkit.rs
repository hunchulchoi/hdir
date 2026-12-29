//! Bundles for tests: an index of one's own, with a signature that is only
//! its serial. The real signature is tried with the registry's own index.

use std::fs;
use std::path::Path;

use serde_json::{Value, json};

use super::bundle::{self, Bundle, Limits};
use crate::checksum::Sha256;

pub(super) fn fake_verify(_: &[u8], signature: &str) -> Result<u64, String> {
    signature.trim().parse().map_err(|_| "bad signature".into())
}

fn sha(bytes: &[u8]) -> String {
    let mut s = Sha256::new();
    s.update(bytes);
    s.finalize_hex()
}

/// A plugin of a fake bundle: its name and files.
pub(super) struct Fake {
    pub name: &'static str,
    pub files: Vec<(&'static str, String)>,
    /// Keys to set on the entry.
    pub extra: Value,
}

/// A plugin that can be used: `plugin.toml` and a script with `text` in it.
pub(super) fn plugin(name: &'static str, text: &str) -> Fake {
    let toml = "api = 1\ntitle = \"t\"\nlist = [\"sh\", \"list.sh\"]\n";
    Fake {
        name,
        files: vec![
            ("plugin.toml", toml.into()),
            ("list.sh", format!("#!/bin/sh\necho {text}\n")),
        ],
        extra: json!({}),
    }
}

fn index_of(serial: u64, plugins: &[Fake]) -> Vec<u8> {
    let entries: Vec<Value> = plugins
        .iter()
        .map(|p| {
            let files: Vec<Value> = p
                .files
                .iter()
                .map(|(path, text)| {
                    json!({"path": path, "size": text.len(), "sha256": sha(text.as_bytes()),
                           "exec": text.starts_with("#!")})
                })
                .collect();
            let mut e = json!({
                "name": p.name, "os": ["linux", "macos", "windows"], "version": "1.0.0",
                "plugin_api": 1, "title": format!("Title {}", p.name),
                "about": {"ko": "설명", "en": "about"}, "dir": format!("plugins/{}", p.name),
                "files": files, "withdrawn": null,
            });
            for (k, v) in p.extra.as_object().unwrap() {
                e[k] = v.clone();
            }
            e
        })
        .collect();
    let index = json!({"format": 1, "serial": serial, "plugins": entries});
    serde_json::to_vec(&index).unwrap()
}

/// The files of a bundle, by their names in it.
pub(super) fn members(serial: u64, plugins: &[Fake]) -> Vec<(String, Vec<u8>)> {
    let mut out = vec![
        ("index.json".to_string(), index_of(serial, plugins)),
        ("index.json.minisig".to_string(), serial.to_string().into()),
    ];
    for p in plugins {
        for (path, text) in &p.files {
            let name = format!("plugins/{}/{path}", p.name);
            out.push((name, text.clone().into_bytes()));
        }
    }
    out
}

pub(super) fn write_folder(dir: &Path, members: &[(String, Vec<u8>)]) {
    for (name, bytes) in members {
        let path = dir.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }
}

pub(super) fn open(path: &Path) -> Result<Bundle, String> {
    bundle::open_with(path, fake_verify, Limits::default())
}

/// A folder bundle under `root`, opened.
pub(super) fn folder(root: &Path, serial: u64, plugins: &[Fake]) -> Bundle {
    let dir = root.join(format!("묶음 {serial}'s"));
    write_folder(&dir, &members(serial, plugins));
    open(&dir).unwrap()
}
