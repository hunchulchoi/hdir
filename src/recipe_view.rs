//! The window of the deploy recipes (HDIR-571, docs/recipes.md §6): the list,
//! what a recipe would do, and one under way. Reading the file and looking for
//! files is done on a worker; `app/recipe_glue.rs` puts it in the app and has
//! the running [`Job`], which goes on without the window.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, sync_channel};

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Paragraph};

use crate::compare_view::sanitize;
use crate::i18n::t;
use crate::keymap::{Action, Context, Keymap};
use crate::recipe_job::Job;
use crate::recipe_plan::Values;
use crate::recipe_run::{Planned, Server, State, preview};
use crate::recipe_text::{Row, Target, Tone, preview_rows, step_line};
use crate::recipes::{Entry, FILE, Problem, Recipe};
use crate::remote::SshTarget;
use crate::spots;
use crate::theme::Theme;
use crate::toolwin::{HintKey, no_such_key};
use crate::ui::fit_width;

/// What a key asks of the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    None,
    Close,
    Notice(String),
    /// `recipes.toml` in the editor, at this line (0: none).
    Edit(usize),
    /// There is no file yet: ask, then write the example.
    Create,
    /// This recipe was chosen: its server, its values, then
    /// [`RecipePane::show`].
    Choose(String, Arc<Recipe>),
    /// The server of the recipe shown is not connected.
    Connect(String),
    /// Look again at what is shown: files, server.
    Again,
    /// Run what is shown (after a question, if one is due).
    Start,
    /// The question of the step under way, once more.
    Ask,
    Retry,
    Skip,
    GiveUp,
    /// Stop after the step under way; if that was asked for: end it.
    Stop,
}

/// What the file says.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Listed {
    Reading,
    /// There is no file.
    Missing,
    Broken(Problem),
    Entries(Vec<Entry>),
}

/// What a worker found out for a preview.
struct Ready {
    target: Option<Target>,
    plan: Vec<Planned>,
}

/// A recipe as it would run now.
pub struct Preview {
    pub name: String,
    pub recipe: Arc<Recipe>,
    pub values: Values,
    /// `None`: no panel is on its server.
    pub server: Option<Server>,
    /// What ssh is told of the server.
    pub leads_to: Option<SshTarget>,
    ready: Option<Ready>,
    rx: Option<Receiver<Ready>>,
    cancel: Arc<AtomicBool>,
    scroll: usize,
}

impl Preview {
    /// `address`: where the server is, asked on the worker.
    pub fn new(
        name: String,
        recipe: Arc<Recipe>,
        values: Values,
        server: Option<Server>,
        address: impl FnOnce() -> String + Send + 'static,
    ) -> Preview {
        let cancel: Arc<AtomicBool> = Arc::default();
        let (tx, rx) = sync_channel(1);
        let work = {
            let (recipe, values) = (Arc::clone(&recipe), values.clone());
            let cancel = Arc::clone(&cancel);
            move || {
                // (what a server can do is told when it is connected)
                let to = server.unwrap_or(Server {
                    linux: true,
                    sh: true,
                    prod: false,
                });
                let plan = preview(&recipe, &values, to, &cancel);
                let target = server.map(|s| Target {
                    address: address(),
                    prod: s.prod,
                });
                let _ = tx.send(Ready { target, plan });
            }
        };
        let thread = std::thread::Builder::new().name("hdir-recipe-look".into());
        Preview {
            // (without a thread the window says that it could not look)
            rx: thread.spawn(work).ok().map(|_| rx),
            name,
            recipe,
            values,
            server,
            leads_to: None,
            ready: None,
            cancel,
            scroll: 0,
        }
    }

    /// Where the server is, once that is known.
    pub fn address(&self) -> Option<&str> {
        let target = self.ready.as_ref()?.target.as_ref()?;
        Some(&target.address)
    }

    /// The first step that cannot be done, and why.
    fn stop(&self) -> Option<(usize, &str)> {
        let all = self.plan()?.iter().enumerate();
        all.filter_map(|(i, p)| Some((i, p.stop.as_deref()?)))
            .next()
    }

    fn enter(&self) -> Outcome {
        if self.ready.is_none() {
            let why = match self.rx {
                Some(_) => t("아직 확인하는 중", "Still looking"),
                None => t("확인하지 못함 (r: 다시)", "Could not look (r: again)"),
            };
            Outcome::Notice(why.into())
        } else if self.server.is_none() {
            Outcome::Connect(self.recipe.server.clone())
        } else if self.address().is_none_or(str::is_empty) {
            let why = crate::recipe_text::no_address();
            Outcome::Notice(crate::tr!("{why} (r: 다시)", "{why} (r: again)"))
        } else if let Some((at, why)) = self.stop() {
            let (n, why) = (at + 1, sanitize(why));
            Outcome::Notice(crate::tr!(
                "실행할 수 없음: {n}단계: {why}",
                "Cannot run: step {n}: {why}"
            ))
        } else {
            Outcome::Start
        }
    }

    fn tick(&mut self) -> bool {
        let Some(rx) = &self.rx else {
            return false;
        };
        match rx.try_recv() {
            Ok(ready) => self.ready = Some(ready),
            Err(TryRecvError::Disconnected) => {}
            Err(TryRecvError::Empty) => return false,
        }
        self.rx = None;
        true
    }

    pub fn plan(&self) -> Option<&[Planned]> {
        self.ready.as_ref().map(|r| &*r.plan)
    }

    pub fn target(&self) -> Option<&Target> {
        self.ready.as_ref()?.target.as_ref()
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

enum Stage {
    List,
    Preview(Box<Preview>),
    /// The run of the app, under way or just over.
    Run,
}

pub struct RecipePane {
    dir: Option<PathBuf>,
    /// What `~` means.
    home: Option<PathBuf>,
    listed: Listed,
    rx: Option<Receiver<Listed>>,
    cursor: usize,
    top: usize,
    page: usize,
    stage: Stage,
    /// The first row of the run to show; `None`: the step under way.
    run_top: Option<usize>,
    /// The first row of the run on the screen.
    run_shown: usize,
    pub full: bool,
}

/// What the file of `dir` says.
fn read(dir: &Path, home: Option<&Path>) -> Listed {
    let broken = |why: String| Listed::Broken(Problem { line: 0, why });
    match std::fs::read_to_string(dir.join(FILE)) {
        Ok(text) => match crate::recipes::parse(&text, dir, home) {
            Ok(entries) => Listed::Entries(entries),
            Err(problem) => Listed::Broken(problem),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Listed::Missing,
        Err(e) => broken(crate::tr!("읽을 수 없음: {e}", "Cannot be read: {e}")),
    }
}

impl RecipePane {
    /// The recipes of `dir`, the config folder; `home` is what `~` means.
    pub fn open(dir: Option<PathBuf>, home: Option<PathBuf>, running: bool) -> RecipePane {
        let mut pane = RecipePane {
            dir,
            home,
            listed: Listed::Reading,
            rx: None,
            cursor: 0,
            top: 0,
            page: 10,
            stage: if running { Stage::Run } else { Stage::List },
            run_top: None,
            run_shown: 0,
            full: false,
        };
        pane.reload();
        pane
    }

    /// Read the file again.
    pub fn reload(&mut self) {
        let Some(dir) = self.dir.clone() else {
            let why = t("설정 폴더를 알 수 없음", "No config folder");
            let why = why.into();
            self.listed = Listed::Broken(Problem { line: 0, why });
            return;
        };
        let home = self.home.clone();
        let (tx, rx) = sync_channel(1);
        let work = move || {
            let _ = tx.send(read(&dir, home.as_deref()));
        };
        let thread = std::thread::Builder::new().name("hdir-recipes".into());
        match thread.spawn(work) {
            Ok(_) => self.rx = Some(rx),
            Err(e) => {
                let why = e.to_string();
                self.listed = Listed::Broken(Problem { line: 0, why });
            }
        }
    }

    pub fn loading(&self) -> bool {
        self.rx.is_some()
    }

    fn entries(&self) -> &[Entry] {
        match &self.listed {
            Listed::Entries(all) => all,
            _ => &[],
        }
    }

    fn current(&self) -> Option<&Entry> {
        self.entries().get(self.cursor)
    }

    /// Take what the workers sent; whether the screen changes.
    pub fn tick(&mut self) -> bool {
        let mut changed = match &mut self.stage {
            Stage::Preview(p) => p.tick(),
            _ => false,
        };
        if let Some(rx) = &self.rx {
            let listed = match rx.try_recv() {
                Ok(listed) => Some(listed),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => {
                    let why = t("읽기 중단", "Reading stopped").into();
                    Some(Listed::Broken(Problem { line: 0, why }))
                }
            };
            if let Some(listed) = listed {
                let on = self.current().map(|e| e.name.clone());
                (self.rx, self.listed) = (None, listed);
                // the cursor stays on its recipe
                let at = on.and_then(|on| self.entries().iter().position(|e| e.name == on));
                let last = self.entries().len().saturating_sub(1);
                self.cursor = at.unwrap_or(self.cursor).min(last);
                changed = true;
            }
        }
        changed
    }

    pub fn key(&mut self, key: KeyEvent, km: &Keymap, job: Option<&Job>) -> Outcome {
        let chord = (key.modifiers).intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let action = km.lookup(Context::Panel, &key);
        let step = |n: usize, page: usize| match (key.code, action) {
            (KeyCode::Up, _) | (_, Some(Action::CursorUp)) => Some(n.saturating_sub(1)),
            (KeyCode::Down, _) | (_, Some(Action::CursorDown)) => Some(n.saturating_add(1)),
            (KeyCode::PageUp, _) => Some(n.saturating_sub(page)),
            (KeyCode::PageDown, _) => Some(n.saturating_add(page)),
            (KeyCode::Home, _) => Some(0),
            (KeyCode::End, _) => Some(usize::MAX),
            _ => None,
        };
        if key.code == KeyCode::Char('f') && !chord {
            self.full = !self.full;
            return Outcome::None;
        }
        let closes = matches!(action, Some(Action::Quit | Action::Recipes))
            || (key.code == KeyCode::Char('q') && !chord);
        if closes {
            return Outcome::Close;
        }
        let page = self.page;
        match &mut self.stage {
            Stage::Run if job.is_some() => {
                // (the line at the top stays)
                if let Some(to) = step(self.run_shown, page.saturating_sub(1).max(1)) {
                    // (the drawing keeps it within what there is)
                    self.run_top = Some(to);
                    return Outcome::None;
                }
                self.run_key(key, chord, job)
            }
            Stage::Preview(p) => {
                if let Some(to) = step(p.scroll, page) {
                    // (the drawing keeps it within what there is)
                    p.scroll = to;
                    return Outcome::None;
                }
                match key.code {
                    KeyCode::Enter => p.enter(),
                    KeyCode::Char('r') | KeyCode::F(5) if !chord => Outcome::Again,
                    KeyCode::Esc => {
                        self.stage = Stage::List;
                        Outcome::None
                    }
                    KeyCode::Char(c) if !chord => Outcome::Notice(no_such_key(c)),
                    _ => Outcome::None,
                }
            }
            _ => {
                if let Some(to) = step(self.cursor, page) {
                    self.cursor = to.min(self.entries().len().saturating_sub(1));
                    return Outcome::None;
                }
                self.list_key(key, chord)
            }
        }
    }

    fn list_key(&mut self, key: KeyEvent, chord: bool) -> Outcome {
        match key.code {
            KeyCode::Esc => Outcome::Close,
            KeyCode::Char('r') | KeyCode::F(5) if !chord => {
                self.reload();
                Outcome::None
            }
            KeyCode::Char('e') | KeyCode::F(4) if !chord => self.edit(),
            KeyCode::Enter => match self.current() {
                None => self.edit(),
                Some(e) => match &e.recipe {
                    Ok(r) => Outcome::Choose(e.name.clone(), Arc::new(r.clone())),
                    Err(p) => Outcome::Notice(problem_text(p)),
                },
            },
            KeyCode::Char(c) if !chord => Outcome::Notice(no_such_key(c)),
            _ => Outcome::None,
        }
    }

    /// The file in the editor, at what the cursor is on.
    fn edit(&self) -> Outcome {
        match &self.listed {
            Listed::Reading => Outcome::Notice(t("읽는 중…", "Loading…").into()),
            Listed::Missing => Outcome::Create,
            Listed::Broken(p) => Outcome::Edit(p.line),
            Listed::Entries(_) => Outcome::Edit(self.current().map_or(0, |e| match &e.recipe {
                Err(p) if p.line > 0 => p.line,
                _ => e.line,
            })),
        }
    }

    fn run_key(&mut self, key: KeyEvent, chord: bool, job: Option<&Job>) -> Outcome {
        let state = job.map_or(Shown::Over, shown_as);
        match (key.code, state) {
            (KeyCode::Esc | KeyCode::Enter, Shown::Over) => {
                self.stage = Stage::List;
                Outcome::None
            }
            (KeyCode::Esc, _) => Outcome::Close,
            (KeyCode::Enter, Shown::Question) if !chord => Outcome::Ask,
            (KeyCode::Char('x'), Shown::Question) if !chord => Outcome::GiveUp,
            (KeyCode::Char('r'), Shown::Asks) if !chord => Outcome::Retry,
            (KeyCode::Char('n'), Shown::Asks) if !chord => Outcome::Skip,
            (KeyCode::Char('x'), Shown::Asks) if !chord => Outcome::GiveUp,
            (KeyCode::Char('s'), Shown::Busy) if !chord => Outcome::Stop,
            (KeyCode::Char(c), _) if !chord => Outcome::Notice(no_such_key(c)),
            _ => Outcome::None,
        }
    }

    pub fn show(&mut self, preview: Preview) {
        self.stage = Stage::Preview(Box::new(preview));
    }

    pub fn show_run(&mut self) {
        self.stage = Stage::Run;
        self.run_top = None;
    }

    pub fn preview(&self) -> Option<&Preview> {
        match &self.stage {
            Stage::Preview(p) => Some(p),
            _ => None,
        }
    }

    #[cfg(test)]
    fn follows_run(&self) -> bool {
        self.run_top.is_none()
    }

    pub fn shows_run(&self) -> bool {
        matches!(self.stage, Stage::Run)
    }
}

/// What can be done about a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shown {
    Busy,
    /// The step is a question.
    Question,
    /// A step failed.
    Asks,
    Over,
}

fn shown_as(job: &Job) -> Shown {
    if job.run().is_over() {
        Shown::Over
    } else if job.is_asking() {
        Shown::Question
    } else if matches!(
        job.run().states().get(job.run().at()),
        Some(State::Failed(_))
    ) {
        Shown::Asks
    } else {
        Shown::Busy
    }
}

fn problem_text(p: &Problem) -> String {
    let (line, why) = (p.line, sanitize(&p.why));
    match line {
        0 => why,
        _ => crate::tr!("{line}번 줄: {why}", "line {line}: {why}"),
    }
}

/// The rows of the list, one a recipe.
fn list_rows(pane: &RecipePane) -> Vec<Row> {
    let row = |e: &Entry| {
        let name = match e.name.is_empty() {
            true => t("(이름 없음)", "(no name)").to_string(),
            false => sanitize(&e.name),
        };
        match &e.recipe {
            Ok(r) => {
                let (server, n) = (sanitize(&r.server), r.steps.len());
                let text = crate::tr!(
                    " {name} → {server} · {n}단계",
                    " {name} → {server} · {n} steps"
                );
                (Tone::Plain, text)
            }
            Err(p) => (Tone::Red, format!(" {name} · {}", problem_text(p))),
        }
    };
    pane.entries().iter().map(row).collect()
}

/// What the list says when there is no recipe in it.
fn empty_rows(pane: &RecipePane) -> Vec<Row> {
    let plain = |text: String| (Tone::Plain, format!(" {text}"));
    match &pane.listed {
        Listed::Reading => vec![plain(t("읽는 중…", "Loading…").into())],
        Listed::Missing => vec![
            plain(crate::tr!("{FILE}이 아직 없음", "There is no {FILE} yet")),
            plain(
                t(
                    "Enter를 누르면 설명과 예가 든 파일을 만들어 엽니다.",
                    "Enter makes one with an example and opens it.",
                )
                .into(),
            ),
        ],
        Listed::Broken(p) => vec![
            (Tone::Red, format!(" {FILE}: {}", problem_text(p))),
            plain(t("e: 고치기 · r: 다시 읽기", "e: edit · r: read again").into()),
        ],
        Listed::Entries(_) => vec![plain(crate::tr!(
            "레시피가 없음 (e: {FILE}에 적기)",
            "No recipes (e: write them into {FILE})"
        ))],
    }
}

/// How a run stands: a line for all of it, the rows of each step, and what the
/// last one wrote.
fn run_rows(job: &Job) -> (Row, Vec<Vec<Row>>, Vec<Row>) {
    let run = job.run();
    let stands = if job.is_asking() {
        let (n, all) = (run.at() + 1, run.states().len());
        crate::tr!(
            "{n}/{all}단계: 답을 기다림",
            "step {n} of {all}: waits for an answer"
        )
    } else {
        run.summary()
    };
    let head = (Tone::Head, format!(" {}", sanitize(&stands)));
    let mut steps = Vec::new();
    for (i, (step, state)) in run.recipe().steps.iter().zip(run.states()).enumerate() {
        let (tone, word) = match state {
            State::Waiting => (Tone::Dim, t("대기", "waiting")),
            State::Running if job.is_asking() => (Tone::Head, t("답 대기", "asks")),
            State::Running => (Tone::Head, t("진행 중", "running")),
            State::Done => (Tone::Plain, t("완료", "done")),
            State::Failed(_) => (Tone::Red, t("실패", "failed")),
            State::Skipped => (Tone::Dim, t("건너뜀", "skipped")),
        };
        let line = step_line(step, None);
        let word = fit_width(word, 8);
        let mut rows = vec![(tone, format!(" {word} {}. {line}", i + 1))];
        if let State::Failed(why) = state {
            rows.push((Tone::Red, format!("            {}", sanitize(why))));
        }
        steps.push(rows);
    }
    let line = |l: String| (Tone::Plain, format!("  {}", sanitize(&l)));
    let mut said: Vec<Row> = job.output().lines().into_iter().map(line).collect();
    if !said.is_empty() {
        said.insert(0, (Tone::Head, t(" 출력", " Output").into()));
    }
    (head, steps, said)
}

/// Of a run that is longer than `room`: which rows of its steps are shown, and
/// how many of the output. There are `all` rows of steps; the one under way
/// begins at `at`, has `tall` rows, and is there as a whole if it can be.
fn run_window(
    room: usize,
    all: usize,
    at: usize,
    tall: usize,
    said: usize,
) -> (std::ops::Range<usize>, usize) {
    let output = said
        .min((room / 3).max(room.saturating_sub(all)))
        .min(room - tall.min(room));
    let size = all.min(room - output);
    let from = (at + tall).saturating_sub(size).min(at).min(all - size);
    (from..from + size, room - size)
}

pub fn render(
    frame: &mut Frame,
    area: Rect,
    pane: &mut RecipePane,
    job: Option<&Job>,
    theme: &Theme,
    hint: &str,
) {
    let area = area.intersection(frame.area());
    if area.width == 0 || area.height == 0 {
        return;
    }
    let base = Style::default().fg(theme.fg).bg(theme.preview_bg);
    let bold = |color| {
        Style::default()
            .fg(color)
            .bg(theme.preview_bg)
            .add_modifier(Modifier::BOLD)
    };
    let name = t("배포 레시피", "Deploy recipes");
    let title = match (&pane.stage, job) {
        (Stage::Preview(p), _) => format!(" {name}: {}", sanitize(&p.name)),
        (Stage::Run, Some(job)) => {
            format!(
                " {name}: {} → {}",
                sanitize(&job.name),
                sanitize(&job.server)
            )
        }
        _ => format!(" {name}"),
    };
    let title = fit_width(&title, usize::from(area.width).saturating_sub(2));
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_style(bold(theme.border_active))
        .title(format!("{} ", title.trim_end()))
        .style(base);
    let inner = block.inner(area);
    frame.render_widget(&block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let w = usize::from(inner.width);
    let body = usize::from(inner.height).saturating_sub(1);
    pane.page = body.max(1);
    let style = |tone: Tone| match tone {
        Tone::Plain => base,
        Tone::Head => bold(theme.title),
        Tone::Dim => base.fg(theme.hidden),
        Tone::Red => bold(theme.error),
    };
    // a row that is too long goes on below, a little further in
    let wrapped = |rows: Vec<Row>| -> Vec<Line<'static>> {
        let wide = w.saturating_sub(1).max(2);
        let line = |(tone, text): Row| {
            let indent = text.len() - text.trim_start().len();
            let pad = " ".repeat((indent + 3).min(wide / 2));
            let lead = " ".repeat(indent.min(wide / 2));
            // (as wide as the rows below the first have it)
            crate::dialog::wrap(text.trim_start(), wide - pad.len())
                .into_iter()
                .enumerate()
                .map(move |(i, l)| {
                    let l = if i == 0 {
                        format!("{lead}{l}")
                    } else {
                        format!("{pad}{l}")
                    };
                    Line::styled(fit_width(&l, w), style(tone))
                })
                .collect::<Vec<_>>()
        };
        rows.into_iter().flat_map(line).collect()
    };
    let list = pane.entries().len();
    let mut lines: Vec<Line> = match (&mut pane.stage, job) {
        (Stage::Run, Some(job)) => {
            let ((tone, head), steps, said) = run_rows(job);
            let mut steps: Vec<Vec<Line>> = steps.into_iter().map(&wrapped).collect();
            let mut said = wrapped(said);
            let now = job.run().at().min(steps.len().saturating_sub(1));
            let at = steps.iter().take(now).map(Vec::len).sum();
            let tall = steps.get(now).map_or(0, Vec::len);
            let mut steps = steps.drain(..).flatten().collect::<Vec<_>>();
            let room = body.saturating_sub(1);
            let n = steps.len() + said.len();
            let most = n.saturating_sub(room);
            // down to the end is back to the step under way
            pane.run_top = pane.run_top.filter(|top| *top < most);
            pane.run_shown = pane.run_top.unwrap_or(most);
            if most > 0 {
                let part = match pane.run_top {
                    Some(top) => format!(" ↑↓ {}-{}/{n} ", top + 1, top + room),
                    None => " ↑↓ ".into(),
                };
                block = block.title_bottom(part);
                frame.render_widget(&block, area);
            }
            if let Some(top) = pane.run_top {
                steps.append(&mut said);
                steps = steps.into_iter().skip(top).take(room).collect();
            } else if most > 0 {
                let (shown, output) = run_window(room, steps.len(), at, tall, said.len());
                pane.run_shown = shown.start;
                steps.truncate(shown.end);
                steps.drain(..shown.start);
                // its heading, and the end
                if output < said.len() {
                    said.drain(1..said.len() + 1 - output.max(1));
                    said.truncate(output);
                }
            }
            steps.append(&mut said);
            steps.insert(0, Line::styled(fit_width(&head, w), style(tone)));
            steps.truncate(body);
            steps
        }
        (Stage::Preview(p), _) => {
            let rows = match &p.ready {
                Some(ready) => {
                    let mut rows =
                        preview_rows(&p.recipe, ready.target.as_ref(), &p.values, &ready.plan);
                    if p.server.is_none() {
                        let text = t(
                            " Enter: 반대쪽 패널을 이 서버에 연결",
                            " Enter: connect the other panel to this server",
                        );
                        rows.insert(1, (Tone::Red, text.into()));
                    }
                    rows
                }
                None => vec![(Tone::Plain, t(" 확인하는 중…", " Looking…").into())],
            };
            let all = wrapped(rows);
            p.scroll = p.scroll.min(all.len().saturating_sub(body));
            if all.len() > body {
                // what is about to be run is not all of it on the screen
                let (from, n) = (p.scroll, all.len());
                let to = n.min(from + body);
                block = block.title_bottom(format!(" ↑↓ {}-{to}/{n} ", from + 1));
                frame.render_widget(&block, area);
            }
            spots::note(inner, spots::Spot::Turns);
            all.into_iter().skip(p.scroll).take(body).collect()
        }
        _ if list == 0 => wrapped(empty_rows(pane)).into_iter().take(body).collect(),
        _ => {
            if pane.cursor < pane.top {
                pane.top = pane.cursor;
            } else if body > 0 && pane.cursor >= pane.top + body {
                pane.top = pane.cursor + 1 - body;
            }
            spots::note_lines(spots::rows(inner, 0, body), pane.top, pane.cursor, list);
            let cursor = Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg);
            let rows = list_rows(pane).into_iter().enumerate();
            rows.skip(pane.top)
                .take(body)
                .map(|(at, (tone, text))| {
                    let style = if at == pane.cursor {
                        cursor
                    } else {
                        style(tone)
                    };
                    Line::styled(fit_width(&text, w), style)
                })
                .collect()
        }
    };
    while lines.len() < body {
        lines.push(Line::styled(" ".repeat(w), base));
    }
    let bar = Style::default().fg(theme.status_fg).bg(theme.status_bg);
    lines.push(Line::styled(fit_width(&format!(" {hint}"), w), bar));
    frame.render_widget(Paragraph::new(lines), inner);
}

/// The keys of the bottom line.
pub fn hint(width: usize, pane: &RecipePane, job: Option<&Job>) -> String {
    let key = |rank: u8, key: &str, what: &'static str| -> HintKey<'static> {
        (rank, key.to_string(), what)
    };
    let close = t("닫기", "close");
    let full = t("전체", "full");
    let items: Vec<HintKey> = match (&pane.stage, job.map(shown_as)) {
        (Stage::Run, Some(Shown::Busy)) => vec![
            match job.is_some_and(|j| j.run().is_stopping()) {
                false => key(0, "s", t("이 단계 뒤에 멈춤", "stop after this step")),
                true => key(0, "s", t("지금 끝내기", "end it now")),
            },
            key(1, "Esc", t("닫기(실행은 계속)", "close (it goes on)")),
            key(2, "f", full),
        ],
        (Stage::Run, Some(Shown::Question)) => vec![
            key(0, "Enter", t("답하기", "answer")),
            key(1, "x", t("여기서 멈춤", "stop here")),
            key(2, "Esc", close),
            key(3, "f", full),
        ],
        (Stage::Run, Some(Shown::Asks)) => vec![
            key(0, "r", t("다시 시도", "try again")),
            key(1, "n", t("건너뛰고 다음", "skip it")),
            key(2, "x", t("여기서 중단", "stop here")),
            key(3, "Esc", close),
            key(4, "f", full),
        ],
        (Stage::Run, Some(Shown::Over)) => {
            vec![key(0, "Esc", t("위로", "up")), key(1, "q", close)]
        }
        (Stage::Preview(p), _) => vec![
            match p.server {
                Some(_) => key(0, "Enter", t("실행", "run")),
                None => key(0, "Enter", t("연결", "connect")),
            },
            key(1, "Esc", t("위로", "up")),
            key(2, "r", t("다시 확인", "look again")),
            key(3, "f", full),
        ],
        _ => vec![
            key(0, "Enter", t("미리보기", "preview")),
            key(1, "Esc", close),
            key(2, "e", t("편집", "edit")),
            key(3, "r", t("다시 읽기", "read again")),
            key(4, "f", full),
        ],
    };
    crate::toolwin::hint_line(&items, width, width < 55)
}

#[cfg(test)]
#[path = "recipe_view_tests.rs"]
mod tests;
