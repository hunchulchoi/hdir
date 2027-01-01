//! The order of a recipe's run (HDIR-571, docs/recipes.md §3 and §4): what is
//! known before it, which step is next, what follows from how one ended. No
//! screen and, but for looking for files in [`preview`], no IO: the app does
//! what [`Run::advance`] names and hands back how it went.

use std::ffi::OsString;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crate::recipe_plan::{Found, Look, No, Pattern, Values, look};
use crate::recipe_secret::Secrets;
use crate::recipe_sync::{self as sync, Counts, Sync};
use crate::recipes::{Check, Confirm, Log, Place, Recipe, Step, Var};
use crate::services::{Op, Scope};

/// One step with the values in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Do {
    Copy {
        pattern: Pattern,
        /// The folder on the server.
        to: OsString,
        many: bool,
        /// What was shown before the run and has to be the same now; `None`: a
        /// step before this one may make it.
        shown: Option<Vec<Found>>,
    },
    Sync {
        sync: Sync,
        /// What the person agreed to have deleted on the server.
        known: Vec<Vec<u8>>,
    },
    Run {
        command: String,
        place: Place,
        timeout: Duration,
        env: Vec<(String, OsString)>,
        secrets: Secrets,
    },
    Service {
        unit: String,
        op: Op,
        scope: Scope,
    },
    Docker {
        name: String,
        op: crate::docker::Op,
    },
    /// The text of the question.
    Confirm(String),
    CheckUrl {
        url: String,
        timeout: Duration,
        every: Duration,
    },
    CheckPort {
        port: u16,
        timeout: Duration,
        every: Duration,
    },
    CheckCommand {
        command: String,
        timeout: Duration,
        every: Duration,
        env: Vec<(String, OsString)>,
    },
    LogUnit {
        unit: String,
        scope: Scope,
    },
    LogPath(OsString),
}

impl Do {
    /// It needs nothing of the server.
    pub fn is_here(&self) -> bool {
        matches!(self, Do::Run { place, .. } if *place == Place::Local)
    }
}

/// What is known of the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Server {
    pub linux: bool,
    /// It has a shell; else only files can be sent.
    pub sh: bool,
    /// `prod = true` in `[[servers]]`.
    pub prod: bool,
}

/// One step as it is shown before the run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Planned {
    /// `No::Later`: a value is known only when it runs.
    pub what: Result<Do, No>,
    /// What a `copy` finds now.
    pub found: Option<Look>,
    /// What a `sync` would do now, or why that cannot be told yet.
    pub counted: Option<Result<Counts, String>>,
    /// Why the recipe cannot be run.
    pub stop: Option<String>,
}

/// Whether `command` reads the variable of the file.
fn reads_file(command: &str) -> bool {
    let name = Var::File.env();
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    (command.match_indices(&name)).any(|(at, _)| {
        !command[..at].ends_with(word) && !command[at + name.len()..].starts_with(word)
    })
}

/// `step` with `values` in it.
fn resolve(step: &Step, values: &Values, shown: Option<&Vec<Found>>) -> Result<Do, No> {
    let env = |command: &str| {
        // (it would be empty, and `rm -rf "/opt/$HDIR_FILE"` all of /opt)
        if values.file.is_none() && reads_file(command) {
            Err(No::Later)
        } else {
            Ok(values.env())
        }
    };
    Ok(match step {
        Step::Copy { from, to, many } => Do::Copy {
            pattern: values.pattern(from)?,
            to: values.path(to)?,
            many: *many,
            shown: shown.cloned(),
        },
        Step::Sync { from, to, delete } => Do::Sync {
            sync: Sync {
                from: values.path(from)?,
                to: values.path(to)?,
                delete: *delete,
            },
            known: Vec::new(),
        },
        Step::Run {
            command,
            place,
            timeout,
            ..
        } => Do::Run {
            command: command.clone(),
            place: *place,
            timeout: *timeout,
            env: env(command)?,
            secrets: values.secrets.of(step),
        },
        Step::Service { unit, op, scope } => Do::Service {
            unit: values.unit(unit)?,
            op: *op,
            scope: *scope,
        },
        Step::Docker { name, op } => Do::Docker {
            name: values.container(name)?,
            op: *op,
        },
        Step::Confirm(text) => Do::Confirm(values.said(text)?),
        Step::Check {
            check,
            timeout,
            every,
        } => {
            let (timeout, every) = (*timeout, *every);
            match check {
                Check::Url(url) => Do::CheckUrl {
                    url: values.url(url)?,
                    timeout,
                    every,
                },
                Check::Port(port) => Do::CheckPort {
                    port: *port,
                    timeout,
                    every,
                },
                Check::Command(command) => Do::CheckCommand {
                    command: command.clone(),
                    timeout,
                    every,
                    env: env(command)?,
                },
            }
        }
        Step::Log(Log::Unit { unit, scope }) => Do::LogUnit {
            unit: values.unit(unit)?,
            scope: *scope,
        },
        Step::Log(Log::Path(path)) => Do::LogPath(values.path(path)?),
    })
}

/// Why `step` cannot be done on `server`.
fn cannot(step: &Step, server: Server) -> Option<String> {
    let systemd = matches!(step, Step::Service { .. } | Step::Log(Log::Unit { .. }));
    let here = Step::is_local(step) || matches!(step, Step::Copy { .. } | Step::Confirm(_));
    if !server.sh && !here {
        Some(crate::session::no_sh_msg().into())
    } else if systemd && !server.linux {
        let why = crate::i18n::t(
            "systemd가 있는 Linux 서버에서만 됨",
            "only on a Linux server with systemd",
        );
        Some(why.into())
    } else {
        None
    }
}

/// How a `sync` is counted.
pub type Count<'a> = dyn Fn(&Sync, &AtomicBool) -> Result<Counts, sync::No> + 'a;

/// How much of the server the plan deletes.
pub fn deletes(plan: &[Planned]) -> usize {
    let counted = plan
        .iter()
        .filter_map(|p| p.counted.as_ref()?.as_ref().ok());
    counted.map(|c| c.lost().count()).sum()
}

/// Every step as it would be done now. Looks for files on this computer, and
/// with `count` (there is a connection) at the server: a worker only.
pub fn preview(
    recipe: &Recipe,
    values: &Values,
    server: Server,
    count: Option<&Count>,
    cancel: &AtomicBool,
) -> Vec<Planned> {
    let mut values = values.clone();
    // a command on this computer may make the files that are sent after it,
    let mut may_change = false;
    // and any work before it what a step needs on the server
    let mut may_change_there = false;
    let mut out = Vec::new();
    for step in &recipe.steps {
        let mut p = Planned {
            what: resolve(step, &values, None),
            found: None,
            counted: None,
            stop: cannot(step, server).or_else(|| values.secrets.problem(step)),
        };
        if let Err(No::Never(why)) = &p.what {
            p.stop.get_or_insert(why.clone());
        }
        if let Ok(Do::Copy {
            pattern,
            many,
            shown,
            ..
        }) = &mut p.what
        {
            values.file = None;
            let looked = look(&recipe.base, recipe.of_folder, pattern, cancel);
            if may_change {
                p.found = looked.ok();
            } else {
                let chosen = looked.as_ref().map_err(String::clone);
                match chosen.and_then(|l| l.chosen(*many)) {
                    Ok(files) => {
                        *shown = Some(files.to_vec());
                        values.file = the_one(files, *many);
                    }
                    Err(why) => {
                        p.stop.get_or_insert(why);
                    }
                }
                p.found = looked.ok();
            }
        }
        if let (Ok(Do::Sync { sync, known }), None, Some(count)) = (&mut p.what, &p.stop, count) {
            p.counted = match count(sync, cancel) {
                Ok(counts) => {
                    *known = counts.lost().cloned().collect();
                    Some(Ok(counts))
                }
                Err(sync::No::Here(why)) if may_change => Some(Err(why)),
                Err(sync::No::There(why)) if may_change_there => Some(Err(why)),
                Err(no) => {
                    p.stop = Some(no.why());
                    None
                }
            };
        }
        may_change |= step.is_local();
        may_change_there |= !matches!(step, Step::Confirm(_) | Step::Check { .. } | Step::Log(_));
        out.push(p);
    }
    out
}

/// What `{file}` is after a `copy` that sends `files`.
pub fn the_one(files: &[Found], many: bool) -> Option<OsString> {
    match files {
        [f] if !many => f.path.file_name().map(OsString::from),
        _ => None,
    }
}

/// Whether the run begins only after a yes.
pub fn asks(recipe: &Recipe, server: Server) -> bool {
    server.prod || recipe.confirm == Confirm::Always
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Waiting,
    Running,
    Done,
    Failed(String),
    Skipped,
}

/// How a step ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Came {
    /// `file`: what a `copy` sent, if it was one file.
    Done {
        file: Option<OsString>,
    },
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Next {
    /// Do this, then [`Run::came`] with the number.
    Do(usize, Do),
    /// A step is under way.
    Busy,
    /// A step failed: [`Run::retry`], [`Run::skip`] or [`Run::give_up`].
    Asks,
    Over(End),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// Through to the last step (some may have been skipped).
    Done,
    /// Before the step of this number.
    Stopped(usize),
}

/// A recipe under way.
#[derive(Debug)]
pub struct Run {
    recipe: Arc<Recipe>,
    values: Values,
    /// What the preview found for each step.
    shown: Vec<Option<Vec<Found>>>,
    /// What each step may delete on the server: the person was told of it.
    known: Vec<Vec<Vec<u8>>>,
    states: Vec<State>,
    at: usize,
    stopping: bool,
    end: Option<End>,
}

impl Run {
    /// `plan` is what the person saw.
    pub fn new(recipe: Arc<Recipe>, values: Values, plan: &[Planned]) -> Run {
        let shown = |i: usize| match plan.get(i).map(|p| &p.what) {
            Some(Ok(Do::Copy { shown, .. })) => shown.clone(),
            _ => None,
        };
        let known = |i: usize| match plan.get(i).map(|p| &p.what) {
            Some(Ok(Do::Sync { known, .. })) => known.clone(),
            _ => Vec::new(),
        };
        Run {
            states: vec![State::Waiting; recipe.steps.len()],
            shown: (0..recipe.steps.len()).map(shown).collect(),
            known: (0..recipe.steps.len()).map(known).collect(),
            recipe,
            values,
            at: 0,
            stopping: false,
            end: None,
        }
    }

    pub fn secrets(&self) -> &Secrets {
        &self.values.secrets
    }

    pub fn recipe(&self) -> &Recipe {
        &self.recipe
    }

    pub fn is_over(&self) -> bool {
        self.end.is_some()
    }

    pub fn states(&self) -> &[State] {
        &self.states
    }

    /// The person agrees that the step under way deletes this on the server.
    pub fn agree(&mut self, gone: Vec<Vec<u8>>) {
        self.known[self.at] = gone;
    }

    /// The number of the step that is next, under way or failed.
    pub fn at(&self) -> usize {
        self.at
    }

    pub fn advance(&mut self) -> Next {
        if let Some(end) = self.end {
            return Next::Over(end);
        }
        match self.states.get(self.at) {
            None => self.over(End::Done),
            Some(State::Running) => Next::Busy,
            _ if self.stopping => self.over(End::Stopped(self.at)),
            Some(State::Failed(_)) => Next::Asks,
            Some(_) => {
                let shown = self.shown.get(self.at).and_then(Option::as_ref);
                match resolve(&self.recipe.steps[self.at], &self.values, shown) {
                    Ok(mut what) => {
                        if let Do::Sync { known, .. } = &mut what {
                            known.clone_from(&self.known[self.at]);
                        }
                        self.states[self.at] = State::Running;
                        Next::Do(self.at, what)
                    }
                    Err(no) => {
                        self.states[self.at] = State::Failed(match no {
                            No::Never(why) => why,
                            No::Later => crate::tr!(
                                "파일 이름이 없음: copy 단계를 건너뜀",
                                "there is no file name: the copy step was passed over"
                            ),
                        });
                        Next::Asks
                    }
                }
            }
        }
    }

    fn over(&mut self, end: End) -> Next {
        self.end = Some(end);
        Next::Over(end)
    }

    /// Step `step` ended. An answer to anything but the step under way is
    /// late, and nothing follows from it.
    pub fn came(&mut self, step: usize, how: Came) {
        if step != self.at || self.states.get(step) != Some(&State::Running) {
            return;
        }
        match how {
            Came::Done { file } => {
                if matches!(self.recipe.steps[step], Step::Copy { .. }) {
                    self.values.file = file;
                }
                self.states[step] = State::Done;
                self.at += 1;
            }
            Came::Failed(why) => self.states[step] = State::Failed(why),
        }
    }

    /// Whether it waits for what the person says of a failed step.
    fn failed(&self) -> bool {
        self.end.is_none() && matches!(self.states.get(self.at), Some(State::Failed(_)))
    }

    /// The failed step once more.
    pub fn retry(&mut self) {
        if self.failed() {
            self.states[self.at] = State::Waiting;
        }
    }

    /// On without the failed step.
    pub fn skip(&mut self) {
        if self.failed() {
            if matches!(self.recipe.steps[self.at], Step::Copy { .. }) {
                self.values.file = None;
            }
            self.states[self.at] = State::Skipped;
            self.at += 1;
        }
    }

    /// The failed step was the last.
    pub fn give_up(&mut self) {
        if self.failed() {
            self.end = Some(End::Stopped(self.at));
        }
    }

    /// The person does not want the step under way, a question, to go on: the
    /// run is over before it.
    pub fn refuse(&mut self) {
        if self.states.get(self.at) == Some(&State::Running) {
            self.states[self.at] = State::Waiting;
            self.stopping = true;
        }
    }

    /// Stop when the step under way has ended.
    pub fn stop_after(&mut self) {
        self.stopping = true;
    }

    pub fn is_stopping(&self) -> bool {
        self.stopping
    }

    /// How it stands, in one line: `2단계까지 끝남, 3단계 실패: …`.
    pub fn summary(&self) -> String {
        let (at, all) = (self.at, self.states.len());
        if let Some(State::Failed(why)) = self.states.get(at) {
            let n = at + 1;
            return if at == 0 {
                crate::tr!("{n}단계 실패: {why}", "step {n} failed: {why}")
            } else {
                crate::tr!(
                    "{at}단계까지 끝남, {n}단계 실패: {why}",
                    "done up to step {at}, step {n} failed: {why}"
                )
            };
        }
        let skipped = self.states.iter().filter(|s| **s == State::Skipped).count();
        match self.end {
            Some(End::Done) if skipped > 0 => crate::tr!(
                "{all}단계 끝남 (건너뜀 {skipped})",
                "all {all} steps ended ({skipped} passed over)"
            ),
            Some(End::Done) => crate::tr!("{all}단계 모두 완료", "all {all} steps done"),
            Some(End::Stopped(0)) => {
                crate::i18n::t("시작하기 전에 멈춤", "stopped before the first step").into()
            }
            Some(End::Stopped(_)) => {
                crate::tr!("{at}단계까지 끝내고 멈춤", "stopped after step {at}")
            }
            None => crate::tr!("{}/{all}단계 진행 중", "step {} of {all}", at + 1),
        }
    }
}

#[cfg(test)]
#[path = "recipe_run_tests.rs"]
mod tests;
