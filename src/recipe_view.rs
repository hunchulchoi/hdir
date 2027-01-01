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
use crate::recipe_exec::Hands;
use crate::recipe_folder::{FOLDER_FILE, Found, Here, Text, look};
use crate::recipe_job::Job;
use crate::recipe_plan::Values;
use crate::recipe_run::{Count, Planned, Server, State, preview};
use crate::recipe_sync::Sync;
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
    /// The file of the folder in the editor, at this line (0: none).
    EditHere(PathBuf, usize),
    /// There is no file yet: ask, then write the example.
    Create,
    /// All of the folder's file was read: may its recipes run? (Then
    /// [`RecipePane::allow`].)
    Allow,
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
    /// Only the file of a folder names its server: it is not connected for it.
    pub stranger: bool,
    ready: Option<Ready>,
    rx: Option<Receiver<Ready>>,
    cancel: Arc<AtomicBool>,
    scroll: usize,
}

fn stranger() -> &'static str {
    t(
        "서버 목록에 없는 이름이라 폴더의 레시피로는 연결하지 않음. 믿을 수 있는 서버면 패널에서 직접 연결한 뒤에 실행",
        "Not one of your servers: the recipe of a folder does not connect it. If you trust it, connect a panel yourself first",
    )
}

impl Preview {
    /// `address`: where the server is, asked on the worker. `hands`: what a
    /// `sync` is counted with, when a panel is on the server.
    pub fn new(
        name: String,
        recipe: Arc<Recipe>,
        values: Values,
        server: Option<Server>,
        address: impl FnOnce() -> String + Send + 'static,
        hands: Option<Hands>,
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
                let count = hands.map(|h| {
                    move |s: &Sync, cancel: &AtomicBool| crate::recipe_sync::count(s, &h, cancel)
                });
                let count = count.as_ref().map(|c| c as &Count);
                let plan = preview(&recipe, &values, to, count, &cancel);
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
            stranger: false,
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
        } else if self.server.is_none() && self.stranger {
            Outcome::Notice(stranger().into())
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
    /// The file of the folder, before it is allowed or after.
    Read(Box<ReadPage>),
}

/// All of the folder's file, for the person to say yes to.
struct ReadPage {
    text: Arc<Text>,
    lines: Vec<(String, bool)>,
    allowed: bool,
    distrust: Option<String>,
    /// The names of the secrets that its commands get.
    secrets: Vec<String>,
    scroll: usize,
    /// Its end was on the screen.
    seen: bool,
}

impl ReadPage {
    fn new(found: &Found) -> ReadPage {
        let steps = (found.entries.iter().flatten())
            .filter_map(|e| e.recipe.as_ref().ok())
            .flat_map(|r| &r.steps);
        let mut secrets: Vec<String> = Vec::new();
        for name in steps.flat_map(crate::recipe_secret::names) {
            if !secrets.contains(name) {
                secrets.push(name.clone());
            }
        }
        ReadPage {
            secrets,
            lines: found.text.lines(),
            text: Arc::clone(&found.text),
            allowed: found.allowed,
            distrust: found.distrust.clone(),
            scroll: 0,
            seen: false,
        }
    }

    /// What is said above it.
    fn head(&self) -> Vec<Row> {
        let mut rows = vec![(
            Tone::Head,
            format!(" {}", sanitize(&self.text.file().to_string_lossy())),
        )];
        if self.lines.iter().any(|(_, odd)| *odd) {
            let text = t(
                " 보이지 않는 글자가 있음: 빨간 줄에 \\u{…}로 풀어 적음",
                " It has letters that are not seen: written as \\u{…} in the red lines",
            );
            rows.push((Tone::Red, text.into()));
        }
        if !self.secrets.is_empty() {
            let names = self.secrets.join(", ");
            let text = crate::tr!(
                " 명령이 받는 비밀 값 (이 컴퓨터의 환경 변수): {names}",
                " Its commands get these secrets (from the environment here): {names}"
            );
            rows.push((Tone::Red, text));
        }
        if let Some(why) = &self.distrust {
            rows.push((Tone::Red, format!(" {}", sanitize(why))));
        }
        let text = match self.allowed {
            true => t(" 허락한 파일", " Allowed"),
            false => t(
                " 이 폴더에 들어 있던 파일입니다. 허락하면 여기 적힌 명령을 이 컴퓨터와 서버에서 실행할 수 있습니다. 부르는 스크립트(./build.sh)의 내용은 여기 나오지 않습니다.",
                " This file came with the folder. Once allowed, the commands in it can be run on this computer and on the server. What a script that it calls (./build.sh) does is not shown here.",
            ),
        };
        rows.extend([(Tone::Plain, text.into()), (Tone::Plain, String::new())]);
        rows
    }
}

pub struct RecipePane {
    dir: Option<PathBuf>,
    /// What `~` means.
    home: Option<PathBuf>,
    /// The folder beside the window, and what its own file has.
    folder: Option<PathBuf>,
    here: Here,
    listed: Listed,
    rx: Option<Receiver<Listed>>,
    here_rx: Option<Receiver<Here>>,
    /// A yes on its way into the file of them, or out of it.
    yes_rx: Option<Receiver<Result<(), String>>>,
    said: Option<String>,
    /// Which of the rows that can be chosen (see [`Pick`]).
    cursor: usize,
    /// A key was pressed: the cursor is where the person put it.
    touched: bool,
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
    /// `folder`: the one beside it whose own file is shown too.
    pub fn open(
        dir: Option<PathBuf>,
        home: Option<PathBuf>,
        folder: Option<PathBuf>,
        running: bool,
    ) -> RecipePane {
        let mut pane = RecipePane {
            dir,
            home,
            folder,
            here: Here::Nothing,
            listed: Listed::Reading,
            rx: None,
            here_rx: None,
            yes_rx: None,
            said: None,
            cursor: 0,
            touched: false,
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

    /// Read the files again.
    pub fn reload(&mut self) {
        if let (Some(folder), Some(dir)) = (self.folder.clone(), self.dir.clone()) {
            // (on a worker of its own: a folder on a network may not answer)
            self.here_rx = on_worker(move || look(&folder, &dir)).ok();
        }
        let Some(dir) = self.dir.clone() else {
            let why = t("설정 폴더를 알 수 없음", "No config folder");
            let why = why.into();
            self.listed = Listed::Broken(Problem { line: 0, why });
            return;
        };
        let home = self.home.clone();
        match on_worker(move || read(&dir, home.as_deref())) {
            Ok(rx) => self.rx = Some(rx),
            Err(e) => {
                let why = e.to_string();
                self.listed = Listed::Broken(Problem { line: 0, why });
            }
        }
    }

    pub fn loading(&self) -> bool {
        self.rx.is_some() || self.here_rx.is_some() || self.yes_rx.is_some()
    }

    fn entries(&self) -> &[Entry] {
        match &self.listed {
            Listed::Entries(all) => all,
            _ => &[],
        }
    }

    fn found(&self) -> Option<&Found> {
        match &self.here {
            Here::File(found) => Some(found),
            _ => None,
        }
    }

    fn picks(&self) -> Vec<Pick> {
        let rows = list_rows(self).into_iter();
        rows.filter_map(|(pick, _)| pick).collect()
    }

    /// What the cursor is on.
    fn pick(&self) -> Option<Pick> {
        self.picks().get(self.cursor).copied()
    }

    fn entry(&self, pick: Pick) -> Option<&Entry> {
        match pick {
            Pick::Here(i) => self.found()?.entries.as_ref().ok()?.get(i),
            Pick::Own(i) => self.entries().get(i),
            Pick::HereFile | Pick::OwnFile => None,
        }
    }

    /// `pick`, whatever its number is: the group, and the recipe in it.
    fn known_as(&self, pick: Pick) -> (bool, Option<String>) {
        let here = matches!(pick, Pick::Here(_) | Pick::HereFile);
        (here, self.entry(pick).map(|e| e.name.clone()))
    }

    /// Put in what was read. The cursor stays on its recipe; where nobody has
    /// moved it, it is on the first.
    fn take(&mut self, put: impl FnOnce(&mut Self)) {
        let on = self.pick().map(|p| self.known_as(p));
        put(self);
        let picks = self.picks();
        let same =
            |on: &(bool, Option<String>)| picks.iter().position(|p| self.known_as(*p) == *on);
        let at = on.as_ref().and_then(same).unwrap_or(self.cursor);
        self.cursor = match self.touched {
            true => at.min(picks.len().saturating_sub(1)),
            false => 0,
        };
    }

    /// The person said yes to the file that is shown: just that text, whatever
    /// the file has by now.
    pub fn allow(&mut self) {
        if let Stage::Read(page) = &self.stage {
            let text = Arc::clone(&page.text);
            self.write_yes(move |dir| text.allow(dir));
        }
    }

    fn forbid(&mut self) {
        if let Here::File(found) = &mut self.here {
            // (whether it could be written is seen when it is read again)
            found.allowed = false;
            // (a look on its way does not know of it)
            self.here_rx = None;
            let text = Arc::clone(&found.text);
            self.write_yes(move |dir| text.forbid(dir));
        }
    }

    fn write_yes(&mut self, write: impl FnOnce(&Path) -> Result<(), String> + Send + 'static) {
        if self.yes_rx.is_some() {
            let why = t(
                "앞의 것을 아직 적는 중: 다시 누르세요",
                "Still writing the last one: press it again",
            );
            self.said = Some(why.into());
            return;
        }
        if let Some(dir) = self.dir.clone() {
            match on_worker(move || write(&dir)) {
                Ok(rx) => self.yes_rx = Some(rx),
                Err(e) => self.said = Some(e.to_string()),
            }
        }
    }

    /// What there is to say of something that did not work.
    pub fn take_said(&mut self) -> Option<String> {
        self.said.take()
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
                self.rx = None;
                self.take(|pane| pane.listed = listed);
                changed = true;
            }
        }
        let stopped = || t("읽기 중단", "Reading stopped").to_string();
        if let Some(here) = answer(&mut self.here_rx) {
            let here = here.unwrap_or_else(|| Here::Unread(stopped()));
            self.take(|pane| pane.here = here);
            changed = true;
        }
        if let Some(wrote) = answer(&mut self.yes_rx) {
            match wrote.unwrap_or_else(|| Err(stopped())) {
                Ok(()) if matches!(self.stage, Stage::Read(_)) => self.stage = Stage::List,
                Ok(()) => {}
                Err(why) => self.said = Some(why),
            }
            // (what counts now, and what the file has by now)
            self.reload();
            changed = true;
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
        self.touched = true;
        let page = self.page;
        match &mut self.stage {
            Stage::Read(shown) => {
                if let Some(to) = step(shown.scroll, page) {
                    // (the drawing keeps it within what there is)
                    shown.scroll = to;
                    return Outcome::None;
                }
                self.read_key(key, chord)
            }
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
                    self.cursor = to.min(self.picks().len().saturating_sub(1));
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
            KeyCode::Enter => self.enter(),
            KeyCode::Char(c @ ('v' | 'X')) if !chord => {
                let here = matches!(self.pick(), Some(Pick::Here(_) | Pick::HereFile));
                let Some(found) = self.found().filter(|_| here) else {
                    let why = crate::tr!(
                        "{c}: 이 폴더의 레시피에서만 씀",
                        "{c}: only for the recipes of the folder"
                    );
                    return Outcome::Notice(why);
                };
                if c == 'v' {
                    self.stage = Stage::Read(Box::new(ReadPage::new(found)));
                } else if found.allowed {
                    self.forbid();
                } else {
                    return Outcome::Notice(t("허락한 적이 없음", "It was not allowed").into());
                }
                Outcome::None
            }
            KeyCode::Char(c) if !chord => Outcome::Notice(no_such_key(c)),
            _ => Outcome::None,
        }
    }

    fn enter(&mut self) -> Outcome {
        let pick = self.pick();
        let Some((pick, entry)) = pick.and_then(|p| Some((p, self.entry(p)?))) else {
            return match (pick, &self.here) {
                (Some(Pick::HereFile), Here::Unread(why)) => Outcome::Notice(sanitize(why)),
                (Some(Pick::HereFile), Here::File(f)) => match &f.entries {
                    Err(p) => Outcome::Notice(problem_text(p)),
                    Ok(_) => self.edit(),
                },
                _ => self.edit(),
            };
        };
        let here = matches!(pick, Pick::Here(_));
        // what somebody may have sent along is read first
        if let Some(found) = self.found().filter(|f| here && !f.allowed) {
            self.stage = Stage::Read(Box::new(ReadPage::new(found)));
            return Outcome::None;
        }
        match &entry.recipe {
            Ok(r) => {
                // (in front: the end of a long name is cut off)
                let mut name = entry.name.clone();
                if here {
                    name = format!("{} {name}", t("(이 폴더)", "(this folder)"));
                }
                Outcome::Choose(name, Arc::new(r.clone()))
            }
            Err(p) => Outcome::Notice(problem_text(p)),
        }
    }

    /// The file in the editor, at what the cursor is on.
    fn edit(&self) -> Outcome {
        let pick = self.pick();
        let at = pick.and_then(|p| self.entry(p)).map(|e| match &e.recipe {
            Err(p) if p.line > 0 => p.line,
            _ => e.line,
        });
        if matches!(pick, Some(Pick::Here(_) | Pick::HereFile)) {
            return match &self.here {
                Here::File(f) => {
                    let broken = f.entries.as_ref().err().map(|p| p.line);
                    Outcome::EditHere(f.text.file(), at.or(broken).unwrap_or(0))
                }
                Here::Unread(why) => Outcome::Notice(sanitize(why)),
                Here::Nothing => Outcome::None,
            };
        }
        match &self.listed {
            Listed::Reading => Outcome::Notice(t("읽는 중…", "Loading…").into()),
            Listed::Missing => Outcome::Create,
            Listed::Broken(p) => Outcome::Edit(p.line),
            Listed::Entries(_) => Outcome::Edit(at.unwrap_or(0)),
        }
    }

    /// While the folder's file is shown.
    fn read_key(&mut self, key: KeyEvent, chord: bool) -> Outcome {
        let Stage::Read(page) = &self.stage else {
            return Outcome::None;
        };
        let (allowed, seen) = (page.allowed, page.seen);
        match key.code {
            KeyCode::Esc => {
                self.stage = Stage::List;
                Outcome::None
            }
            KeyCode::Char('a') if !chord && allowed => Outcome::Notice(
                t(
                    "이미 허락함 (X: 거두기)",
                    "Allowed already (X: take it back)",
                )
                .into(),
            ),
            KeyCode::Char('a') if !chord && !seen => Outcome::Notice(
                t(
                    "끝까지 본 뒤에 허락할 수 있음 (End, PgDn)",
                    "Read it to the end first (End, PgDn)",
                )
                .into(),
            ),
            KeyCode::Char('a') if !chord => Outcome::Allow,
            KeyCode::Char('X') if !chord && allowed => {
                self.stage = Stage::List;
                self.forbid();
                Outcome::None
            }
            KeyCode::Char(c) if !chord => Outcome::Notice(no_such_key(c)),
            _ => Outcome::None,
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

/// `work` on a thread of its own.
fn on_worker<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> std::io::Result<Receiver<T>> {
    let (tx, rx) = sync_channel(1);
    let thread = std::thread::Builder::new().name("hdir-recipes".into());
    thread.spawn(move || drop(tx.send(work())))?;
    Ok(rx)
}

/// What the worker behind `rx` came to, once; `Some(None)`: it broke.
fn answer<T>(rx: &mut Option<Receiver<T>>) -> Option<Option<T>> {
    let got = match rx.as_ref()?.try_recv() {
        Err(TryRecvError::Empty) => return None,
        got => got.ok(),
    };
    *rx = None;
    Some(got)
}

/// A row of the list that the cursor can be on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pick {
    /// A recipe of the folder.
    Here(usize),
    /// Its file, which has none to show.
    HereFile,
    Own(usize),
    OwnFile,
}

/// The rows of the list: one a recipe, in two groups with their headings
/// where the folder has a file.
fn list_rows(pane: &RecipePane) -> Vec<(Option<Pick>, Row)> {
    let own = pane.entries().iter().enumerate();
    let own = own.map(|(i, e)| (Some(Pick::Own(i)), entry_row(e)));
    if pane.here == Here::Nothing {
        return own.collect();
    }
    let head = |text: String| (None, (Tone::Head, format!(" {text}")));
    let file = |pick, tone, text: String| (Some(pick), (tone, format!("   {text}")));
    let below = |(pick, (tone, text)): (_, Row)| (pick, (tone, format!("  {text}")));
    let of_folder = t("이 폴더", "This folder");
    let mut rows = Vec::new();
    match &pane.here {
        Here::Nothing => {}
        Here::Unread(why) => {
            rows.push(head(format!("{of_folder} ({FOLDER_FILE})")));
            let why = sanitize(why);
            let text = crate::tr!("읽을 수 없음: {why}", "Cannot be read: {why}");
            rows.push(file(Pick::HereFile, Tone::Red, text));
        }
        Here::File(found) => {
            let mut text = format!("{of_folder} ({FOLDER_FILE})");
            if !found.allowed {
                text = format!("{text} · {}", t("허락 안 함", "not allowed"));
            }
            rows.push(head(text));
            if found.distrust.is_some() {
                let text = t(
                    "   recipe-approvals.toml을 쓸 수 없어 허락을 세지 않음 (v: 이유)",
                    "   recipe-approvals.toml cannot be used: no yes counts (v: why)",
                );
                rows.push((None, (Tone::Red, text.into())));
            }
            match &found.entries {
                Err(p) => rows.push(file(Pick::HereFile, Tone::Red, problem_text(p))),
                Ok(all) if all.is_empty() => {
                    let text = t("레시피가 없음 (e: 적기)", "No recipes (e: write them)");
                    rows.push(file(Pick::HereFile, Tone::Plain, text.into()));
                }
                Ok(all) => {
                    let all = all.iter().enumerate();
                    rows.extend(all.map(|(i, e)| below((Some(Pick::Here(i)), entry_row(e)))));
                }
            }
        }
    }
    rows.push(head(FILE.into()));
    let plain = |text: &str| file(Pick::OwnFile, Tone::Plain, text.into());
    match &pane.listed {
        Listed::Reading => rows.push((None, (Tone::Dim, t("   읽는 중…", "   Loading…").into()))),
        Listed::Missing => rows.push(plain(t(
            "아직 없음 (Enter: 예가 든 파일을 만들어 열기)",
            "None yet (Enter: make one with an example and open it)",
        ))),
        Listed::Broken(p) => rows.push(file(Pick::OwnFile, Tone::Red, problem_text(p))),
        Listed::Entries(all) if all.is_empty() => {
            rows.push(plain(t(
                "레시피가 없음 (e: 적기)",
                "No recipes (e: write them)",
            )));
        }
        Listed::Entries(_) => rows.extend(own.map(below)),
    }
    rows
}

fn entry_row(e: &Entry) -> Row {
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
    row(e)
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
        if let left @ [_, ..] = job.left(i) {
            let n = left.len();
            let some = left[..n.min(3)].join(", ");
            let more = if n > 3 { ", …" } else { "" };
            let text = crate::tr!(
                "서버에 남김 {n}개 (그 사이에 생겼거나 비어 있지 않음): {some}{more}",
                "stays on the server: {n} (came since, or is not empty): {some}{more}"
            );
            rows.push((Tone::Head, format!("            {}", sanitize(&text))));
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
    let list = match pane.stage {
        Stage::List | Stage::Run => list_rows(pane),
        _ => Vec::new(),
    };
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
                        let text = match p.stranger {
                            true => stranger(),
                            false => t(
                                "Enter: 반대쪽 패널을 이 서버에 연결",
                                "Enter: connect the other panel to this server",
                            ),
                        };
                        rows.insert(1, (Tone::Red, format!(" {text}")));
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
        (Stage::Read(page), _) => {
            let mut all = wrapped(page.head());
            all.extend(page.lines.iter().enumerate().flat_map(|(i, (text, odd))| {
                let style = style(if *odd { Tone::Red } else { Tone::Plain });
                let rows = crate::dialog::wrap_seen(text, w.saturating_sub(6).max(1));
                rows.into_iter().enumerate().map(move |(nth, row)| {
                    let row = match nth {
                        0 => format!("{:>4} {row}", i + 1),
                        _ => format!("     {row}"),
                    };
                    Line::styled(fit_width(&row, w), style)
                })
            }));
            let n = all.len();
            page.scroll = page.scroll.min(n.saturating_sub(body));
            let (from, to) = (page.scroll, n.min(page.scroll + body));
            page.seen |= to == n && body > 0;
            if n > body {
                block = block.title_bottom(format!(" ↑↓ {}-{to}/{n} ", from + 1));
                frame.render_widget(&block, area);
            }
            spots::note(inner, spots::Spot::Turns);
            all.into_iter().skip(from).take(body).collect()
        }
        _ if list.is_empty() => wrapped(empty_rows(pane)).into_iter().take(body).collect(),
        _ => {
            let is_pick = |i: usize| list.get(i).is_some_and(|(pick, _)| pick.is_some());
            let mut picks = (0..list.len()).filter(|i| is_pick(*i));
            let on = picks.nth(pane.cursor);
            // (the headings above the first one are seen too)
            let at = on.filter(|_| pane.cursor > 0).unwrap_or(0);
            if at < pane.top {
                pane.top = at;
            } else if body > 0 && on.unwrap_or(0) >= pane.top + body {
                pane.top = on.unwrap_or(0) + 1 - body;
            }
            let rows = spots::rows(inner, 0, body);
            spots::note_stops(rows, pane.top, on.unwrap_or(0), list.len(), is_pick);
            let cursor = Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg);
            let rows = list.into_iter().map(|(_, row)| row).enumerate();
            rows.skip(pane.top)
                .take(body)
                .map(|(at, (tone, text))| {
                    let style = if Some(at) == on { cursor } else { style(tone) };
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
        (Stage::Read(page), _) => vec![
            match page.allowed {
                false => key(0, "a", t("허락", "allow")),
                true => key(0, "X", t("허락 거두기", "take the yes back")),
            },
            key(1, "Esc", t("위로", "up")),
            key(2, "PgDn", t("아래로", "down")),
            key(3, "f", full),
        ],
        _ if matches!(pane.pick(), Some(Pick::Here(_))) => {
            let allowed = pane.found().is_some_and(|f| f.allowed);
            let mut keys = vec![
                match allowed {
                    false => key(0, "Enter", t("읽고 허락", "read and allow")),
                    true => key(0, "Enter", t("미리보기", "preview")),
                },
                key(1, "Esc", close),
                key(2, "e", t("편집", "edit")),
            ];
            if allowed {
                keys.push(key(3, "v", t("파일 보기", "the file")));
                keys.push(key(4, "X", t("허락 거두기", "take the yes back")));
            }
            keys.push(key(5, "r", t("다시 읽기", "read again")));
            keys.push(key(6, "f", full));
            keys
        }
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
