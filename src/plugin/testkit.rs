//! Bundles for tests: an index of one's own, with a signature that is only
//! its serial. The real signature is tried with the registry's own index.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::bundle::{self, Bundle, Limits};
use super::online::Fetch;
use crate::checksum::Sha256;
use crate::update::Ended;

pub(crate) fn fake_verify(_: &[u8], signature: &str) -> Result<u64, String> {
    signature.trim().parse().map_err(|_| "bad signature".into())
}

fn sha(bytes: &[u8]) -> String {
    let mut s = Sha256::new();
    s.update(bytes);
    s.finalize_hex()
}

/// A plugin of a fake bundle: its name and files.
pub(crate) struct Fake {
    pub name: &'static str,
    pub files: Vec<(&'static str, String)>,
    /// Keys to set on the entry.
    pub extra: Value,
}

/// A plugin that can be used: `plugin.toml` and a script with `text` in it.
pub(crate) fn plugin(name: &'static str, text: &str) -> Fake {
    // (its own program: a Windows without Git's tools has no sh to be found)
    let toml = "api = 1\ntitle = \"t\"\nlist = [\"./list.sh\"]\n";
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
pub(crate) fn members(serial: u64, plugins: &[Fake]) -> Vec<(String, Vec<u8>)> {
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

pub(crate) fn write_folder(dir: &Path, members: &[(String, Vec<u8>)]) {
    for (name, bytes) in members {
        let path = dir.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }
}

/// A registry in memory: it counts what was asked and reaches nothing.
#[derive(Debug, Default)]
pub(crate) struct FakeWeb {
    files: Mutex<BTreeMap<String, Vec<u8>>>,
    asked: Mutex<Vec<String>>,
    fail: Mutex<Option<Ended>>,
    gate: Mutex<Gate>,
    moved: Condvar,
    hook: Hook,
    /// What each request takes of the clock, and what all took.
    pace: Mutex<(Duration, Duration)>,
}

#[derive(Debug, Default)]
struct Gate {
    /// A request for a path that starts so does not end by itself.
    hold: Option<String>,
    stopped: bool,
    waiting: usize,
}

type OnGet = Box<dyn Fn(&str) + Send>;

#[derive(Default)]
struct Hook(Mutex<Option<OnGet>>);

impl std::fmt::Debug for Hook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("hook")
    }
}

impl FakeWeb {
    /// The files of a bundle, in the place of what was there.
    pub fn serve(&self, members: Vec<(String, Vec<u8>)>) {
        *self.files.lock().unwrap() = members.into_iter().collect();
    }

    pub fn put(&self, name: &str, bytes: &[u8]) {
        let mut files = self.files.lock().unwrap();
        files.insert(name.into(), bytes.to_vec());
    }

    pub fn remove(&self, name: &str) {
        self.files.lock().unwrap().remove(name);
    }

    /// Every request ends so from now on.
    pub fn fail(&self, ended: Option<Ended>) {
        *self.fail.lock().unwrap() = ended;
    }

    /// Requests for `path` (its start) wait until `release` or `stop`.
    pub fn hold_at(&self, path: &str) {
        self.gate.lock().unwrap().hold = Some(path.into());
    }

    pub fn release(&self) {
        self.gate.lock().unwrap().hold = None;
        self.moved.notify_all();
    }

    /// Requests that wait now.
    pub fn waiting(&self) -> usize {
        self.gate.lock().unwrap().waiting
    }

    pub fn stopped(&self) -> bool {
        self.gate.lock().unwrap().stopped
    }

    /// Called at each request, before it is answered.
    pub fn on_get(&self, hook: impl Fn(&str) + Send + 'static) {
        *self.hook.0.lock().unwrap() = Some(Box::new(hook));
    }

    /// Every request takes so long from now on, by the clock of [`Fetch::now`].
    pub fn each_takes(&self, long: Duration) {
        self.pace.lock().unwrap().0 = long;
    }

    pub fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }
}

impl Fetch for FakeWeb {
    fn get(&self, path: &str, cap: u64) -> Result<Vec<u8>, Ended> {
        // (as the real one: once stopped, nothing is started)
        if self.stopped() {
            return Err(Ended::Stopped);
        }
        self.asked.lock().unwrap().push(path.into());
        let mut pace = self.pace.lock().unwrap();
        let long = pace.0;
        pace.1 += long;
        drop(pace);
        if let Some(hook) = self.hook.0.lock().unwrap().as_ref() {
            hook(path);
        }
        let held =
            |g: &mut Gate| !g.stopped && g.hold.as_deref().is_some_and(|h| path.starts_with(h));
        let mut gate = self.gate.lock().unwrap();
        if held(&mut gate) {
            gate.waiting += 1;
            // (a test that forgets to release does not hang the run)
            let limit = Duration::from_secs(60);
            let (back, out) = self.moved.wait_timeout_while(gate, limit, held).unwrap();
            gate = back;
            gate.waiting -= 1;
            if out.timed_out() {
                return Err(Ended::Late);
            }
        }
        if gate.stopped {
            return Err(Ended::Stopped);
        }
        drop(gate);
        if let Some(ended) = *self.fail.lock().unwrap() {
            return Err(ended);
        }
        match self.files.lock().unwrap().get(path) {
            None => Err(Ended::Code(Some(22))),
            Some(bytes) if bytes.len() as u64 > cap => Err(Ended::TooLong),
            Some(bytes) => Ok(bytes.clone()),
        }
    }

    fn now(&self) -> Instant {
        Instant::now() + self.pace.lock().unwrap().1
    }

    fn stop(&self) {
        self.gate.lock().unwrap().stopped = true;
        self.moved.notify_all();
    }

    fn resume(&self) {
        self.gate.lock().unwrap().stopped = false;
    }
}

pub(crate) fn open(path: &Path) -> Result<Bundle, String> {
    bundle::open_with(path, fake_verify, Limits::default())
}

/// A folder bundle under `root`, opened.
pub(crate) fn folder(root: &Path, serial: u64, plugins: &[Fake]) -> Bundle {
    let dir = root.join(format!("묶음 {serial}'s"));
    write_folder(&dir, &members(serial, plugins));
    open(&dir).unwrap()
}

/// The registry of a test: `web`, signed as the tests sign, on Linux.
pub(crate) fn source(web: &std::sync::Arc<FakeWeb>) -> super::catalog::Source {
    super::catalog::Source {
        web: web.clone(),
        verify: fake_verify,
        os: "linux",
        hdir: crate::update::Version(0, 1, 48),
        by_itself: true,
    }
}
