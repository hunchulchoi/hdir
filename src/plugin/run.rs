//! One reading of a plugin's list, for a worker thread: the plugin is read
//! from disk again, checked, compared with what the user allowed, and only
//! then started.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::args::{self, Part, Template, Values};
use super::data::No;
use super::find::{self, Plugin};
use super::manifest::{Action, Manifest, QUIET_TIMEOUT, Show};
use super::output::{self, Listing};
use super::trust::{self, Program};
use super::{API, approval, data, drawable, fields, install, report};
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
    /// See [`Options::to_the_end`].
    pub to_the_end: bool,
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
            to_the_end: c.to_the_end,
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

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Job {
    pub config_dir: PathBuf,
    pub plugin_dir: PathBuf,
    pub env: Env,
    /// The place the list is read for (`{at}`).
    pub at: String,
    /// The fingerprint the user has just said yes to.
    pub approve: Option<String>,
    /// One said yes to earlier in this window (kept when it cannot be written).
    pub session: Option<String>,
    /// The `PATH` a bare name is looked up in.
    pub search: Option<OsString>,
    /// Held by every copy of the job: the plugin is not updated or removed
    /// while one is there.
    pub held: Option<install::InUse>,
    /// The journal is on: a run that changes something is recorded.
    pub journal: bool,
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
    /// Why it ran without its data folder.
    pub no_data: Option<String>,
}

pub fn read(job: &Job, runner: &dyn Runner, cancel: &AtomicBool) -> Reply {
    let name = job.plugin_dir.file_name().unwrap_or_default();
    let plugin = find::load(&job.plugin_dir, name);
    let (mut unsaved, mut no_data) = (None, None);
    let answer = answer(job, &plugin, runner, cancel, &mut unsaved, &mut no_data)
        .unwrap_or_else(Answer::Failed);
    Reply {
        plugin,
        answer,
        unsaved,
        no_data,
    }
}

fn answer(
    job: &Job,
    plugin: &Plugin,
    runner: &dyn Runner,
    cancel: &AtomicBool,
    unsaved: &mut Option<String>,
    no_data: &mut Option<String>,
) -> Result<Answer, String> {
    let manifest = match allowed(job, plugin, unsaved)? {
        Gate::Ask { print, commands } => return Ok(Answer::Ask { print, commands }),
        Gate::Allowed(manifest) => manifest,
    };
    let values = Values {
        dir: Some(&job.env.dir),
        at: Some(&job.at),
        ..Values::default()
    };
    let mut command = command(job, manifest, &manifest.list, values)?;
    *no_data = make_data(job, &mut command, cancel)?;
    let out = start(&command, runner, cancel)?
        .map_err(|f| failure(&f, manifest.timeout, list_words()))?;
    output::parse(&out.bytes, out.truncated, manifest.format).map(Answer::Listed)
}

enum Gate<'a> {
    Ask {
        print: String,
        commands: Vec<String>,
    },
    Allowed(&'a Manifest),
}

/// Owner and mode, the fingerprint and the approval: before every run.
fn allowed<'a>(
    job: &Job,
    plugin: &'a Plugin,
    unsaved: &mut Option<String>,
) -> Result<Gate<'a>, String> {
    let manifest = plugin.manifest.as_ref().map_err(Clone::clone)?;
    let dir = &job.plugin_dir;
    let files = trust::folder_files(dir, manifest, cfg!(windows))?;
    trust::check_safety(dir, &files)?;
    let print = trust::fingerprint(dir, &plugin.source, &files)?;
    let print = install::with_record(&job.config_dir, dir, &files, print)?;
    approval::trusted(&job.config_dir)?;
    if job.approve.as_ref() == Some(&print) {
        *unsaved = approval::remember(&job.config_dir, dir, &print).err();
    } else if job.session.as_ref() != Some(&print)
        && !approval::approved(&job.config_dir, dir, &print)
    {
        let commands = commands(manifest);
        return Ok(Gate::Ask { print, commands });
    }
    Ok(Gate::Allowed(manifest))
}

/// What is to be started for `words`: the program that was looked at, with the
/// values put in.
fn command(
    job: &Job,
    manifest: &Manifest,
    words: &[Template],
    values: Values<'_>,
) -> Result<Command, String> {
    let windows = cfg!(windows);
    let mut argv = args::expand(words, values)?;
    let word = words.first().and_then(Template::literal);
    let program = trust::resolve_program(&job.plugin_dir, word.unwrap_or(""), windows)?;
    argv[0] = match program {
        Program::Named(name) => on_path(&name, job.search.as_deref())?.into(),
        other => other.path().into(),
    };
    let mut env = environment(&job.env);
    // `None` takes an inherited one out
    let data = data::dir(&job.config_dir, plugin_name(job));
    env.push((data::VAR.into(), data.map(PathBuf::into_os_string)));
    // (only an action that is recorded is given one: never an inherited one)
    env.push((report::VAR.into(), None));
    Ok(Command {
        argv,
        cwd: job.plugin_dir.clone(),
        env,
        timeout: manifest.timeout,
        to_the_end: false,
    })
}

fn plugin_name(job: &Job) -> &OsStr {
    job.plugin_dir.file_name().unwrap_or_default()
}

/// The data folder `command` is told of: made only when one is to run. Where
/// there can be none it is not told of one, and why is given back.
fn make_data(
    job: &Job,
    command: &mut Command,
    cancel: &AtomicBool,
) -> Result<Option<String>, String> {
    // ([`start`] says that it was cancelled)
    if cancel.load(Ordering::SeqCst) {
        return Ok(None);
    }
    match data::ensure(&job.config_dir, plugin_name(job)) {
        Ok(()) => Ok(None),
        Err(No::Trust(why)) => Err(why),
        Err(No::Room(why)) => {
            let told = command.env.iter_mut().filter(|(name, _)| name == data::VAR);
            told.for_each(|(_, value)| *value = None);
            Ok(Some(why))
        }
    }
}

/// Run it, unless the window has gone since.
fn start(
    command: &Command,
    runner: &dyn Runner,
    cancel: &AtomicBool,
) -> Result<Result<Captured, Failed>, String> {
    if cancel.load(Ordering::SeqCst) {
        return Err(t("취소됨", "Cancelled").into());
    }
    Ok(runner.run(command, cancel))
}

fn list_words() -> &'static str {
    t("목록 명령", "The list command")
}

/// An action the user chose, with the row they saw when they did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Order {
    pub action: Action,
    /// The row's, if there was one.
    pub id: Option<String>,
    /// The cells of that row, for the question: they go into no command.
    pub cells: Vec<String>,
    /// The place one was in.
    pub at: String,
    pub path: Option<PathBuf>,
    /// The files of the panel, for `{files}`.
    pub files: Vec<PathBuf>,
    /// The command the user has just said yes to.
    pub confirmed: Option<Vec<OsString>>,
    /// What was filled in, for the fields of the action.
    pub answers: Vec<String>,
}

/// What became of an [`Order`].
#[derive(Debug, Clone)]
pub enum Acted {
    /// Nothing was started: the plugin has to be allowed first, as for its list.
    Ask {
        print: String,
        commands: Vec<String>,
    },
    /// Nothing was started: the plugin or the command is no longer what the
    /// user saw.
    Changed,
    /// Nothing was started: the command is to be shown and said yes to.
    Confirm(Vec<OsString>),
    /// To be run on the terminal.
    Screen(Command),
    /// It ran and ended well.
    Ran(Captured),
    Failed(String),
}

/// What [`read`] does before a list, then the action. `job.approve` is not
/// used here: an action allows nothing.
pub fn act(job: &Job, order: &Order, runner: &dyn Runner, cancel: &AtomicBool) -> Acted {
    act_noting(job, order, runner, cancel, &mut None)
}

/// [`act`] that says, for the journal, what was started: a `quiet` command
/// that ran, or the `screen` command it gives back.
pub fn act_noting(
    job: &Job,
    order: &Order,
    runner: &dyn Runner,
    cancel: &AtomicBool,
    started: &mut Option<report::Started>,
) -> Acted {
    let name = job.plugin_dir.file_name().unwrap_or_default();
    let plugin = find::load(&job.plugin_dir, name);
    perform(job, &plugin, order, runner, cancel, started).unwrap_or_else(Acted::Failed)
}

/// Make the report's file and tell `command` of it. `None`: this run is not
/// recorded.
fn note(
    job: &Job,
    plugin: &Plugin,
    order: &Order,
    command: &mut Command,
) -> Option<report::Started> {
    if !job.journal || order.action.show == Show::View {
        return None;
    }
    let file = report::Report::new();
    let told = command.env.iter_mut().filter(|(n, _)| n == report::VAR);
    let path = file.as_ref().map(|f| f.path().as_os_str().to_os_string());
    told.for_each(|(_, value)| value.clone_from(&path));
    let title = plugin.manifest.as_ref().ok().map(|m| m.title.clone());
    let asked = order.action.fields.iter().zip(&order.answers);
    let typed = asked.filter(|(field, _)| field.choices.is_empty());
    Some(report::Started {
        run: report::Run {
            name: plugin_name(job).to_string_lossy().into_owned(),
            title: title.unwrap_or_default(),
            action: order.action.title.clone(),
            end: report::End::Ok,
            since: std::time::SystemTime::now(),
            until: std::time::SystemTime::now(),
            hidden: typed.map(|(_, value)| value.clone()).collect(),
        },
        report: file,
        keep: report::Keep {
            folders: report::folders_of_user(),
            config: job.config_dir.clone(),
            plugin: job.plugin_dir.clone(),
        },
    })
}

/// How a run that did not end well ended, for the journal: nothing it said.
fn end_of(failed: &Failed) -> report::End {
    match &failed.error {
        RunError::Exit(Some(code)) => {
            report::End::Failed(crate::tr!("종료 코드 {code}", "exit {code}"))
        }
        RunError::Timeout => report::End::Stopped(t("시간 초과", "timed out").into()),
        RunError::Cancelled => report::End::Stopped(t("취소됨", "cancelled").into()),
        RunError::Exit(None) | RunError::Empty | RunError::Spawn(_) => {
            report::End::Failed(t("실패", "failed").into())
        }
    }
}

fn perform(
    job: &Job,
    plugin: &Plugin,
    order: &Order,
    runner: &dyn Runner,
    cancel: &AtomicBool,
    started: &mut Option<report::Started>,
) -> Result<Acted, String> {
    let job = Job {
        approve: None,
        ..job.clone()
    };
    let manifest = match allowed(&job, plugin, &mut None)? {
        Gate::Ask { print, commands } => return Ok(Acted::Ask { print, commands }),
        Gate::Allowed(manifest) => manifest,
    };
    let action = &order.action;
    // a place means nothing to one that has no places (any more)
    if !manifest.actions.contains(action) || !(manifest.places || order.at.is_empty()) {
        return Ok(Acted::Changed);
    }
    let values = Values {
        id: order.id.as_deref(),
        path: order.path.as_deref(),
        dir: Some(&job.env.dir),
        at: Some(&order.at),
        files: &order.files,
    };
    let mut command = command(&job, manifest, &action.run, values)?;
    fields::check(&action.fields, &order.answers).map_err(|(_, why)| why)?;
    let answers = fields::environment(&action.fields, &order.answers);
    command.env.extend(answers);
    if action.show == Show::Quiet {
        command.timeout = action.timeout.unwrap_or(QUIET_TIMEOUT);
        command.to_the_end = true;
    }
    match &order.confirmed {
        Some(shown) if *shown != command.argv => return Ok(Acted::Changed),
        None if action.asks() => return Ok(Acted::Confirm(command.argv)),
        _ => {}
    }
    // (a screen command is started by the app, right after this)
    // (without a folder: the list, which ran before, has said so)
    make_data(&job, &mut command, cancel)?;
    if action.show == Show::Screen {
        *started = note(&job, plugin, order, &mut command);
        return Ok(Acted::Screen(command));
    }
    let step = t("동작 명령", "The action's command");
    let mut noted = note(&job, plugin, order, &mut command);
    let ran = start(&command, runner, cancel)?;
    // (what could not be started left nothing)
    if !matches!(&ran, Err(f) if matches!(f.error, RunError::Spawn(_))) {
        if let Some(noted) = noted.as_mut() {
            noted.run.until = std::time::SystemTime::now();
        }
        if let (Some(noted), Err(f)) = (noted.as_mut(), &ran) {
            noted.run.end = end_of(f);
        }
        *started = noted;
    }
    ran.map(Acted::Ran).map_err(|f| {
        let why = failure(&f, command.timeout, step);
        if action.show == Show::Quiet && f.error == RunError::Timeout {
            let part = t("중간에 멈췄을 수 있음", "it may have stopped part-way");
            return format!("{why} · {part}");
        }
        why
    })
}

/// A command as it will run, to be read before it is allowed: every word, with
/// quotes where its ends would not be seen.
pub fn command_line(argv: &[OsString]) -> String {
    let words = argv.iter().map(|w| quoted(&w.to_string_lossy()));
    words.collect::<Vec<_>>().join(" ")
}

/// More files than this are drawn as their number.
const DRAWN_FILES: usize = 3;
/// How many of their names are said then.
const NAMED_FILES: usize = 5;

/// [`command_line`] as the question draws it: many files are one word that
/// says how many.
pub fn drawn_command(argv: &[OsString], action: &Action, files: &[PathBuf]) -> String {
    let at = action.run.iter().position(|w| w.0 == [Part::Files]);
    let n = files.len();
    match at.filter(|at| n > DRAWN_FILES && at + n <= argv.len()) {
        None => command_line(argv),
        Some(at) => {
            let many = crate::tr!("<파일 {n}개>", "<{n} files>");
            let words = [
                command_line(&argv[..at]),
                many,
                command_line(&argv[at + n..]),
            ];
            words.join(" ").trim_end().to_string()
        }
    }
}

/// Characters of a row in a question.
const DRAWN_ROW: usize = 160;

/// The row that an action works on, as the question names it: the id in the
/// command may be a mere number.
pub fn drawn_row(order: &Order) -> Option<String> {
    let cells = order.cells.iter().filter(|c| !c.trim().is_empty());
    let cells = cells.map(|c| crate::search_view::escaped(c));
    let row = cells.collect::<Vec<_>>().join(" · ");
    if row.is_empty() || !order.action.needs_row() {
        return None;
    }
    let mut short: String = row.chars().take(DRAWN_ROW).collect();
    if short.len() < row.len() {
        short.push('…');
    }
    Some(short)
}

/// The first names of the files that [`drawn_command`] only counts, and the
/// folder they are in.
pub fn file_names(files: &[PathBuf]) -> Option<[String; 2]> {
    if files.len() <= DRAWN_FILES {
        return None;
    }
    let names = files.iter().take(NAMED_FILES).map(|f| {
        let name = f.file_name().unwrap_or(f.as_os_str());
        crate::search_view::escaped(&name.to_string_lossy())
    });
    let mut names = names.collect::<Vec<_>>().join(", ");
    if files.len() > NAMED_FILES {
        names.push_str(", …");
    }
    // (all are of one panel)
    let dir = files[0].parent().unwrap_or(&files[0]);
    let dir = crate::search_view::escaped(&dir.to_string_lossy());
    Some([
        crate::tr!("파일: {names}", "Files: {names}"),
        crate::tr!("파일의 폴더: {dir}", "Folder of the files: {dir}"),
    ])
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

fn failure(failed: &Failed, timeout: Duration, step: &str) -> String {
    let what = match &failed.error {
        RunError::Exit(Some(c)) => {
            crate::tr!("{step} 실패 (exit {c})", "{step} failed (exit {c})")
        }
        RunError::Timeout => {
            let ms = timeout.as_millis();
            crate::tr!("{step} 시간 초과 ({ms}ms)", "{step} timed out ({ms}ms)")
        }
        RunError::Spawn(e) => {
            let e = drawable(e);
            crate::tr!(
                "{step}을 실행할 수 없음: {e}",
                "{step} could not start: {e}"
            )
        }
        RunError::Cancelled => t("취소됨", "Cancelled").into(),
        RunError::Exit(None) | RunError::Empty => {
            crate::tr!("{step} 실패", "{step} failed")
        }
    };
    match failed.stderr.as_deref().map(drawable) {
        Some(line) if !line.trim().is_empty() => format!("{what}: {}", line.trim()),
        _ => what,
    }
}

/// `list` and every `run`, one line each, as they are written.
pub(super) fn commands(manifest: &Manifest) -> Vec<String> {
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
            Part::At => "{at}".into(),
            Part::Files => "{files}".into(),
        })
        .collect();
    quoted(&text)
}

fn quoted(text: &str) -> String {
    let odd = |c: char| c.is_whitespace() || c == '"' || c == '\'';
    let text = if text.is_empty() || text.contains(odd) {
        format!("\"{}\"", text.replace('"', "\\\""))
    } else {
        text.to_string()
    };
    crate::search_view::escaped(&text)
}

#[cfg(test)]
mod act_tests;
#[cfg(test)]
mod data_tests;
#[cfg(test)]
pub(crate) mod fake;
#[cfg(test)]
mod tests;
