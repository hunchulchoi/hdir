//! One reading of a plugin's list, for a worker thread: the plugin is read
//! from disk again, checked, compared with what the user allowed, and only
//! then started.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::args::{self, Part, Template, Values};
use super::find::{self, Plugin};
use super::manifest::Manifest;
use super::output::{self, Listing};
use super::trust::{self, Program};
use super::{API, approval, drawable};
use crate::companion::check_windows_path;
use crate::i18n::t;
use crate::packages_run::{LocalRunner, Runner as _};
use crate::preview_hook::{Captured, Failed, Options, RunError, is_batch, run_in};

/// A program to start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    /// The program's path first.
    pub argv: Vec<OsString>,
    pub cwd: PathBuf,
    /// `None`: not to be in the program's environment.
    pub env: Vec<(OsString, Option<OsString>)>,
    pub timeout: Duration,
}

/// What starts commands; tests give one that starts nothing.
pub trait Runner: Send + Sync {
    fn run(&self, command: &Command, cancel: &AtomicBool) -> Result<Captured, Failed>;
}

/// Runs them.
pub struct System;

impl Runner for System {
    fn run(&self, c: &Command, cancel: &AtomicBool) -> Result<Captured, Failed> {
        let options = Options {
            cwd: Some(c.cwd.clone()),
            env: c.env.clone(),
        };
        match run_in(&c.argv, c.timeout, output::CAPS, cancel, &options) {
            // a list of nothing
            Err(Failed {
                error: RunError::Empty,
                ..
            }) => Ok(Captured {
                bytes: Vec::new(),
                truncated: false,
            }),
            other => other,
        }
    }
}

/// What the plugin is told about hdir (docs/plugins.md 3).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Env {
    /// The active panel's folder.
    pub dir: PathBuf,
    /// The entry under its cursor.
    pub file: Option<PathBuf>,
    pub offline: bool,
    pub lang: &'static str,
}

#[derive(Debug, Clone, Default)]
pub struct Job {
    pub config_dir: PathBuf,
    pub plugin_dir: PathBuf,
    pub env: Env,
    /// The fingerprint the user has just said yes to.
    pub approve: Option<String>,
    /// One said yes to earlier in this window (kept when it cannot be written).
    pub session: Option<String>,
    /// The `PATH` a bare name is looked up in.
    pub search: Option<OsString>,
}

#[derive(Debug, Clone)]
pub enum Answer {
    /// Nothing was started: the user has to allow it first. `commands`: every
    /// command of the plugin, as it may be drawn.
    Ask {
        print: String,
        commands: Vec<String>,
    },
    Listed(Listing),
    Failed(String),
}

#[derive(Debug, Clone)]
pub struct Reply {
    /// As it is on disk now.
    pub plugin: Plugin,
    pub answer: Answer,
    /// Why the yes could not be written.
    pub unsaved: Option<String>,
}

pub fn read(job: &Job, runner: &dyn Runner, cancel: &AtomicBool) -> Reply {
    let name = job.plugin_dir.file_name().unwrap_or_default();
    let plugin = find::load(&job.plugin_dir, name);
    let mut unsaved = None;
    let answer = answer(job, &plugin, runner, cancel, &mut unsaved).unwrap_or_else(Answer::Failed);
    Reply {
        plugin,
        answer,
        unsaved,
    }
}

fn answer(
    job: &Job,
    plugin: &Plugin,
    runner: &dyn Runner,
    cancel: &AtomicBool,
    unsaved: &mut Option<String>,
) -> Result<Answer, String> {
    let manifest = plugin.manifest.as_ref().map_err(Clone::clone)?;
    let dir = &job.plugin_dir;
    let windows = cfg!(windows);
    let files = trust::folder_files(dir, manifest, windows)?;
    trust::check_safety(dir, &files)?;
    let print = trust::fingerprint(dir, &plugin.source, &files)?;
    if job.approve.as_ref() == Some(&print) {
        *unsaved = approval::remember(&job.config_dir, dir, &print).err();
    } else if job.session.as_ref() != Some(&print)
        && !approval::approved(&job.config_dir, dir, &print)
    {
        let commands = commands(manifest);
        return Ok(Answer::Ask { print, commands });
    }

    let values = Values {
        dir: Some(&job.env.dir),
        ..Values::default()
    };
    let mut argv = args::expand(&manifest.list, values)?;
    let word = manifest.list.first().and_then(Template::literal);
    let program = trust::resolve_program(dir, word.unwrap_or(""), windows)?;
    argv[0] = match program {
        Program::Named(name) => on_path(&name, job.search.as_deref())?.into(),
        other => other.path().into(),
    };
    if cancel.load(Ordering::SeqCst) {
        return Err(t("취소됨", "Cancelled").into());
    }
    let command = Command {
        argv,
        cwd: dir.clone(),
        env: environment(&job.env),
        timeout: manifest.timeout,
    };
    let out = runner
        .run(&command, cancel)
        .map_err(|f| failure(&f, manifest.timeout))?;
    output::parse(&out.bytes, out.truncated, manifest.format).map(Answer::Listed)
}

/// The program a bare name stands for, found here so that what is started is
/// what was looked at.
fn on_path(name: &Path, search: Option<&OsStr>) -> Result<PathBuf, String> {
    let dirs = search.map(|p| std::env::split_paths(p).collect());
    let found = LocalRunner::with_dirs(dirs.unwrap_or_default()).find_program_path(name);
    let shown = || drawable(&name.to_string_lossy());
    let found = found.ok_or_else(|| {
        crate::tr!(
            "PATH에 프로그램이 없음: {}",
            "no such program on the PATH: {}",
            shown()
        )
    })?;
    check_windows_path(&found)?;
    if cfg!(windows) && is_batch(&found.to_string_lossy()) {
        return Err(crate::tr!(
            "배치 파일은 실행하지 않음: {}",
            "batch files are not run: {}",
            shown()
        ));
    }
    Ok(found)
}

fn environment(env: &Env) -> Vec<(OsString, Option<OsString>)> {
    [
        ("HDIR_PLUGIN_API", Some(API.to_string().into())),
        ("HDIR_DIR", Some(env.dir.clone().into_os_string())),
        ("HDIR_FILE", env.file.clone().map(PathBuf::into_os_string)),
        ("HDIR_LANG", Some(env.lang.into())),
        ("HDIR_OFFLINE", env.offline.then(|| "1".into())),
    ]
    .map(|(name, value)| (name.into(), value))
    .into()
}

fn failure(failed: &Failed, timeout: Duration) -> String {
    let what = match &failed.error {
        RunError::Exit(Some(c)) => {
            crate::tr!(
                "목록 명령 실패 (exit {c})",
                "The list command failed (exit {c})"
            )
        }
        RunError::Timeout => {
            let ms = timeout.as_millis();
            crate::tr!(
                "목록 명령 시간 초과 ({ms}ms)",
                "The list command timed out ({ms}ms)"
            )
        }
        RunError::Spawn(e) => {
            let e = drawable(e);
            crate::tr!(
                "목록 명령을 실행할 수 없음: {e}",
                "The list command could not start: {e}"
            )
        }
        RunError::Cancelled => t("취소됨", "Cancelled").into(),
        RunError::Exit(None) | RunError::Empty => {
            t("목록 명령 실패", "The list command failed").into()
        }
    };
    match failed.stderr.as_deref().map(drawable) {
        Some(line) if !line.trim().is_empty() => format!("{what}: {}", line.trim()),
        _ => what,
    }
}

/// `list` and every `run`, one line each, as they are written.
fn commands(manifest: &Manifest) -> Vec<String> {
    let line = |name: &str, words: &[Template]| {
        let words: Vec<String> = words.iter().map(shown_word).collect();
        format!("{name}: {}", words.join(" "))
    };
    let actions = manifest.actions.iter();
    std::iter::once(line("list", &manifest.list))
        .chain(actions.map(|a| line(&a.title, &a.run)))
        .collect()
}

/// A word of a command, in quotes where its ends would not be seen, with
/// whatever does not show written out.
fn shown_word(word: &Template) -> String {
    let text: String = word
        .0
        .iter()
        .map(|p| match p {
            Part::Literal(s) => s.replace('{', "{{").replace('}', "}}"),
            Part::Id => "{id}".into(),
            Part::Path => "{path}".into(),
            Part::Dir => "{dir}".into(),
        })
        .collect();
    let odd = |c: char| c.is_whitespace() || c == '"' || c == '\'';
    let text = if text.is_empty() || text.contains(odd) {
        format!("\"{}\"", text.replace('"', "\\\""))
    } else {
        text
    };
    crate::search_view::escaped(&text)
}

#[cfg(test)]
pub(crate) mod fake;
#[cfg(test)]
mod tests;
