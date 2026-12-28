//! Companion tools tool window (`HDIR-456`): lists `lazygit`, `lazydocker`,
//! `ripgrep`, `fd`, and `zoxide` beside the files, probes installation status
//! on a worker thread, launches installed TUI tools in the active local folder,
//! and installs missing tools via the packages window's exact confirmation and
//! terminal pipeline.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::assoc::RunMode;
use crate::companion::{self, CompanionItem, ItemKind, RepoCheck, ToolSpec, UserProgram};
use crate::compare_view::sanitize;
use crate::git_run;
use crate::i18n::t;
use crate::keymap::{Action, Context, Keymap};
use crate::packages::Manager;
use crate::packages_ask::Ask;
use crate::packages_run::Runner;
use crate::spots;
use crate::theme::Theme;
use crate::toolwin::{self, HintKey};
use crate::ui::fit_width;

struct Loaded {
    items: Vec<CompanionItem>,
    manager: Option<Manager>,
}

struct CheckDone {
    spec: &'static ToolSpec,
    result: RepoCheck,
}

struct GitCheckDone {
    spec: &'static ToolSpec,
    program: PathBuf,
    dir: PathBuf,
    result: Result<(), String>,
}

/// Active panel context passed when launching a companion tool or user program.
#[derive(Debug, Clone, Default)]
pub struct LaunchContext {
    pub cwd: Option<PathBuf>,
    pub cursor_path: Option<PathBuf>,
    pub refusal: Option<String>,
}

/// A validated program launch waiting until the companion pane has the keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingLaunch {
    pub label: String,
    pub argv: Vec<OsString>,
    pub cwd: PathBuf,
    pub mode: RunMode,
    /// When `{file}` or `{name}` was expanded, re-verify the cursor still points
    /// to this exact path right before launching.
    pub expected_cursor: Option<PathBuf>,
}

/// What the app must do after a key press or worker completion in [`CompanionPane`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    None,
    Close,
    Notice(String),
    Launch(PendingLaunch),
}

/// State of the companion tools window.
pub struct CompanionPane {
    pub full: bool,
    pub serial: u64,
    pub cursor: usize,
    pub scroll: usize,
    rows: usize,
    items: Vec<CompanionItem>,
    user_programs: Vec<UserProgram>,
    preserve_key: Option<(String, usize)>,
    manager: Option<Manager>,
    offline: bool,
    load_cancel: Arc<AtomicBool>,
    check_cancel: Arc<AtomicBool>,
    load_rx: Option<Receiver<Loaded>>,
    check_rx: Option<Receiver<CheckDone>>,
    git_rx: Option<Receiver<GitCheckDone>>,
    pending_ask: Option<Box<Ask>>,
    pending_launch: Option<PendingLaunch>,
    checking_name: Option<&'static str>,
    runner: Arc<dyn Runner>,
    git_reader: Arc<git_run::Reader>,
    config_dir: Option<PathBuf>,
}

impl CompanionPane {
    pub fn open(
        serial: u64,
        runner: Arc<dyn Runner>,
        git_reader: Arc<git_run::Reader>,
        config_dir: Option<PathBuf>,
        offline: bool,
        user_programs: Vec<UserProgram>,
    ) -> Self {
        let mut pane = Self {
            full: false,
            serial,
            cursor: 0,
            scroll: 0,
            rows: 10,
            items: Vec::new(),
            user_programs,
            preserve_key: None,
            manager: None,
            offline,
            load_cancel: Arc::new(AtomicBool::new(false)),
            check_cancel: Arc::new(AtomicBool::new(false)),
            load_rx: None,
            check_rx: None,
            git_rx: None,
            pending_ask: None,
            pending_launch: None,
            checking_name: None,
            runner,
            git_reader,
            config_dir,
        };
        pane.reload();
        pane
    }

    pub fn set_offline(&mut self, offline: bool) {
        self.offline = offline;
    }

    /// Update user-registered `[[programs]]` after a config reload, preserving
    /// the cursor on the item with the same name when possible.
    pub fn set_user_programs(&mut self, programs: Vec<UserProgram>) {
        if let Some(cur) = self.items.get(self.cursor) {
            self.preserve_key = Some(cur.key());
        }
        self.user_programs = programs;
        self.reload();
    }

    pub fn runner(&self) -> Arc<dyn Runner> {
        Arc::clone(&self.runner)
    }

    pub fn loading(&self) -> bool {
        self.load_rx.is_some()
    }

    pub fn busy(&self) -> bool {
        self.check_rx.is_some() || self.git_rx.is_some()
    }

    pub fn has_pending(&self) -> bool {
        self.pending_ask.is_some() || self.pending_launch.is_some()
    }

    pub fn take_pending_ask(&mut self) -> Option<Box<Ask>> {
        self.pending_ask.take()
    }

    pub fn take_pending_launch(&mut self) -> Option<PendingLaunch> {
        self.pending_launch.take()
    }

    pub fn items(&self) -> &[CompanionItem] {
        &self.items
    }

    pub fn manager(&self) -> Option<Manager> {
        self.manager
    }

    /// Re-probe installed companion tools and system package manager on a worker.
    /// Does not cancel an in-flight repository check, but discards any already
    /// finished pending install prompt or launch.
    pub fn reload(&mut self) {
        if self.preserve_key.is_none()
            && let Some(cur) = self.items.get(self.cursor)
        {
            self.preserve_key = Some(cur.key());
        }
        self.pending_ask = None;
        self.pending_launch = None;
        self.load_cancel.store(true, Ordering::SeqCst);
        self.load_cancel = Arc::new(AtomicBool::new(false));
        let cancel = Arc::clone(&self.load_cancel);
        let runner = Arc::clone(&self.runner);
        let user_programs = self.user_programs.clone();
        let (tx, rx) = mpsc::channel();
        let _ = std::thread::Builder::new()
            .name("hdir-companion-probe".into())
            .spawn(move || {
                let (items, manager) =
                    companion::probe_all_with_user(&*runner, &user_programs, &cancel);
                let _ = tx.send(Loaded { items, manager });
            });
        self.load_rx = Some(rx);
    }

    /// Poll background probe, repo check, and git repo check workers.
    pub fn tick(&mut self) -> (bool, Outcome) {
        let mut changed = false;
        let mut out = Outcome::None;

        if let Some(rx) = &self.load_rx {
            match rx.try_recv() {
                Ok(loaded) => {
                    self.load_rx = None;
                    let keep = self
                        .preserve_key
                        .take()
                        .or_else(|| self.items.get(self.cursor).map(CompanionItem::key));
                    self.items = loaded.items;
                    self.manager = loaded.manager;
                    if let Some(key) = keep
                        && let Some(pos) = self.items.iter().position(|i| i.key() == key)
                    {
                        self.cursor = pos;
                    } else if !self.items.is_empty() {
                        self.cursor = self.cursor.min(self.items.len() - 1);
                    } else {
                        self.cursor = 0;
                    }
                    changed = true;
                }
                Err(TryRecvError::Disconnected) => {
                    self.load_rx = None;
                    changed = true;
                }
                Err(TryRecvError::Empty) => {}
            }
        }

        if let Some(rx) = &self.check_rx {
            match rx.try_recv() {
                Ok(done) => {
                    self.check_rx = None;
                    self.checking_name = None;
                    changed = true;
                    out = match done.result {
                        RepoCheck::Ready(ask) => {
                            self.pending_ask = Some(ask);
                            Outcome::None
                        }
                        RepoCheck::NotInRepo {
                            manager, epel_hint, ..
                        } => Outcome::Notice(companion::not_in_repo_notice(
                            done.spec, manager, epel_hint,
                        )),
                        RepoCheck::QueryFailed(why) => Outcome::Notice(crate::tr!(
                            "{}: 저장소에 물어보지 못함 ({why})",
                            "{}: could not query repository ({why})",
                            done.spec.display_name
                        )),
                    };
                }
                Err(TryRecvError::Disconnected) => {
                    self.check_rx = None;
                    self.checking_name = None;
                    changed = true;
                    out = Outcome::Notice(
                        t("저장소 확인이 중단됨", "Repository check aborted").into(),
                    );
                }
                Err(TryRecvError::Empty) => {}
            }
        }

        if matches!(out, Outcome::None)
            && let Some(rx) = &self.git_rx
        {
            match rx.try_recv() {
                Ok(done) => {
                    self.git_rx = None;
                    self.checking_name = None;
                    changed = true;
                    out = match done.result {
                        Ok(()) => {
                            self.pending_launch = Some(PendingLaunch {
                                label: done.spec.display_name.to_string(),
                                argv: vec![done.program.into_os_string()],
                                cwd: done.dir,
                                mode: RunMode::Foreground,
                                expected_cursor: None,
                            });
                            Outcome::None
                        }
                        Err(why) => Outcome::Notice(why),
                    };
                }
                Err(TryRecvError::Disconnected) => {
                    self.git_rx = None;
                    self.checking_name = None;
                    changed = true;
                    out = Outcome::Notice(t("Git 확인이 중단됨", "Git check aborted").into());
                }
                Err(TryRecvError::Empty) => {}
            }
        }

        (changed, out)
    }

    pub fn key(&mut self, key: KeyEvent, km: &Keymap, ctx: LaunchContext) -> Outcome {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let plain = !ctrl && !alt;

        if plain {
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => return Outcome::Close,
                KeyCode::Char('f') => {
                    self.full = !self.full;
                    return Outcome::None;
                }
                KeyCode::Char('r') | KeyCode::F(5) => {
                    self.reload();
                    return Outcome::None;
                }
                KeyCode::Char('i') => return self.start_install_current(),
                KeyCode::Enter => return self.activate_current(ctx),
                _ => {}
            }
        }

        if let Some(action) = km.lookup(Context::Panel, &key)
            && let Some(out) = self.act_if_handled(action, ctx)
        {
            return out;
        }

        if let KeyCode::Char(c) = key.code
            && plain
            && !c.is_control()
        {
            return Outcome::Notice(toolwin::no_such_key(c));
        }
        Outcome::None
    }

    pub fn act(&mut self, action: Action, ctx: LaunchContext) -> Outcome {
        self.act_if_handled(action, ctx).unwrap_or(Outcome::None)
    }

    fn act_if_handled(&mut self, action: Action, ctx: LaunchContext) -> Option<Outcome> {
        let len = self.items.len();
        let last = len.saturating_sub(1);
        let page = self.rows.max(1);
        match action {
            Action::CursorUp => self.cursor = self.cursor.saturating_sub(1),
            Action::CursorDown => self.cursor = (self.cursor + 1).min(last),
            Action::PageUp => self.cursor = self.cursor.saturating_sub(page),
            Action::PageDown => self.cursor = (self.cursor + page).min(last),
            Action::Home => self.cursor = 0,
            Action::End => self.cursor = last,
            Action::Enter => return Some(self.activate_current(ctx)),
            Action::Quit | Action::Cancel | Action::CompanionTools => return Some(Outcome::Close),
            _ => return None,
        }
        Some(Outcome::None)
    }

    fn current(&self) -> Option<&CompanionItem> {
        self.items.get(self.cursor)
    }

    fn activate_current(&mut self, ctx: LaunchContext) -> Outcome {
        if self.loading() {
            return Outcome::Notice(t("도구 확인 중…", "Checking tools…").into());
        }
        if self.busy() {
            return Outcome::Notice(t("확인 중…", "Checking…").into());
        }
        let Some(item) = self.current().cloned() else {
            return Outcome::None;
        };
        match item.kind {
            ItemKind::User(prog) => {
                let Some(program) = item.found else {
                    let name = sanitize(&prog.name);
                    let raw = sanitize(&prog.program.display().to_string());
                    return Outcome::Notice(crate::tr!(
                        "{name}: 찾을 수 없음 ({raw})",
                        "{name}: not found ({raw})"
                    ));
                };
                if let Some(why) = ctx.refusal {
                    return Outcome::Notice(why);
                }
                let Some(cwd) = ctx.cwd else {
                    return Outcome::Notice(
                        t(
                            "로컬 폴더에서만 실행할 수 있음",
                            "Can only run in a local folder",
                        )
                        .into(),
                    );
                };
                if let Err(why) = companion::check_windows_path(&program) {
                    return Outcome::Notice(why);
                }
                if let Err(why) = companion::check_windows_path(&cwd) {
                    return Outcome::Notice(why);
                }
                let expanded =
                    match companion::expand_args(&prog.args, &cwd, ctx.cursor_path.as_deref()) {
                        Ok(a) => a,
                        Err(why) => return Outcome::Notice(why),
                    };
                let mut argv = Vec::with_capacity(1 + expanded.len());
                argv.push(program.into_os_string());
                argv.extend(expanded);
                let expected_cursor = if prog.needs_cursor {
                    ctx.cursor_path
                } else {
                    None
                };
                Outcome::Launch(PendingLaunch {
                    label: prog.name,
                    argv,
                    cwd,
                    mode: prog.mode,
                    expected_cursor,
                })
            }
            ItemKind::Builtin(spec) => {
                let Some(program) = item.found else {
                    return self.start_install(spec);
                };
                if !spec.launchable {
                    let path = sanitize(&program.display().to_string());
                    let name = item.found_name.as_deref().unwrap_or(spec.display_name);
                    return Outcome::Notice(crate::tr!(
                        "{name}: 설치됨 ({path})",
                        "{name}: installed ({path})"
                    ));
                }
                if let Some(why) = ctx.refusal {
                    return Outcome::Notice(why);
                }
                let Some(cwd) = ctx.cwd else {
                    return Outcome::Notice(
                        t(
                            "로컬 폴더에서만 실행할 수 있음",
                            "Can only run in a local folder",
                        )
                        .into(),
                    );
                };
                if spec.requires_git_repo {
                    let git_reader = Arc::clone(&self.git_reader);
                    let config_dir = self.config_dir.clone();
                    let (tx, rx) = mpsc::channel();
                    let _ = std::thread::Builder::new()
                        .name("hdir-companion-git".into())
                        .spawn(move || {
                            let result =
                                companion::check_git_repo(&git_reader, &cwd, config_dir.as_deref());
                            let _ = tx.send(GitCheckDone {
                                spec,
                                program,
                                dir: cwd,
                                result,
                            });
                        });
                    self.git_rx = Some(rx);
                    self.checking_name = Some(spec.display_name);
                    return Outcome::None;
                }
                Outcome::Launch(PendingLaunch {
                    label: spec.display_name.to_string(),
                    argv: vec![program.into_os_string()],
                    cwd,
                    mode: RunMode::Foreground,
                    expected_cursor: None,
                })
            }
        }
    }

    fn start_install_current(&mut self) -> Outcome {
        if self.loading() {
            return Outcome::Notice(t("도구 확인 중…", "Checking tools…").into());
        }
        if self.busy() {
            return Outcome::Notice(t("확인 중…", "Checking…").into());
        }
        let Some(item) = self.current().cloned() else {
            return Outcome::None;
        };
        match item.kind {
            ItemKind::User(prog) => {
                let name = sanitize(&prog.name);
                Outcome::Notice(crate::tr!(
                    "{name}: 사용자 등록 프로그램은 직접 설치하세요",
                    "{name}: install user-registered programs manually"
                ))
            }
            ItemKind::Builtin(spec) => {
                if let Some(program) = item.found {
                    let path = sanitize(&program.display().to_string());
                    let name = item.found_name.as_deref().unwrap_or(spec.display_name);
                    return Outcome::Notice(crate::tr!(
                        "{name}: 이미 설치됨 ({path})",
                        "{name}: already installed ({path})"
                    ));
                }
                self.start_install(spec)
            }
        }
    }

    fn start_install(&mut self, spec: &'static ToolSpec) -> Outcome {
        if self.offline {
            return Outcome::Notice(crate::config::offline_msg(t(
                "오프라인 모드에서는 도구를 설치할 수 없음",
                "Cannot install tools in offline mode",
            )));
        }
        let runner = Arc::clone(&self.runner);
        let manager = self.manager;
        let offline = self.offline;
        self.check_cancel.store(true, Ordering::SeqCst);
        self.check_cancel = Arc::new(AtomicBool::new(false));
        let cancel = Arc::clone(&self.check_cancel);
        let (tx, rx) = mpsc::channel();
        let _ = std::thread::Builder::new()
            .name("hdir-companion-check".into())
            .spawn(move || {
                let result = companion::check_install(&*runner, manager, spec, offline, &cancel);
                let _ = tx.send(CheckDone { spec, result });
            });
        self.check_rx = Some(rx);
        self.checking_name = Some(spec.display_name);
        Outcome::None
    }
}

impl Drop for CompanionPane {
    fn drop(&mut self) {
        self.load_cancel.store(true, Ordering::SeqCst);
        self.check_cancel.store(true, Ordering::SeqCst);
    }
}

/// Bottom-bar hint for the companion tools window.
pub fn hint(width: usize, menu: Option<char>) -> String {
    let mut items: Vec<HintKey> = vec![
        (0, "Esc".into(), t("닫기", "close")),
        (1, "Enter".into(), t("실행/설치", "run/inst")),
        (2, "i".into(), t("설치", "install")),
        (3, "r".into(), t("새로고침", "reload")),
        (4, "f".into(), t("전체", "full")),
    ];
    if let Some(m) = menu {
        items.push((5, m.to_string(), t("메뉴", "menu")));
    }
    toolwin::hint_line(&items, width, width < 55)
}

/// Render [`CompanionPane`] into `area` (readable even at 38 inner columns).
pub fn render(frame: &mut Frame, area: Rect, pane: &mut CompanionPane, theme: &Theme, hint: &str) {
    if area.width < 3 || area.height < 3 {
        return;
    }
    let base = Style::default().fg(theme.fg).bg(theme.bg);
    let accent = Style::default().fg(theme.title).bg(theme.bg);
    let sel = Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg);
    let dim = Style::default().fg(theme.hidden).bg(theme.bg);
    let ok_st = Style::default().fg(theme.exec).bg(theme.bg);

    let title = if pane.loading() {
        t(" 동반 도구 (확인 중…) ", " Companion tools (checking…) ").to_string()
    } else if let Some(name) = pane.checking_name {
        crate::tr!(
            " 동반 도구 ({name} 확인 중…) ",
            " Companion tools (checking {name}…) "
        )
    } else if let Some(m) = pane.manager {
        let mn = m.name();
        crate::tr!(" 동반 도구 · {mn} ", " Companion tools · {mn} ")
    } else {
        t(" 동반 도구 ", " Companion tools ").to_string()
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border_active).bg(theme.bg))
        .title(Span::styled(title, accent))
        .title_bottom(Span::styled(format!(" {hint} "), accent))
        .style(base);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let w = inner.width as usize;
    pane.rows = usize::from(inner.height).max(1);

    if pane.items.is_empty() {
        let msg = if pane.loading() {
            t("도구 설치 여부를 확인하는 중…", "Checking installed tools…")
        } else {
            t("표시할 도구 없음", "No tools to show")
        };
        frame.render_widget(
            Paragraph::new(Line::styled(fit_width(msg, w), dim)).style(base),
            inner,
        );
        return;
    }

    pane.cursor = pane.cursor.min(pane.items.len() - 1);
    pane.scroll = crate::ui::visible_offset(pane.cursor, pane.scroll, pane.rows);
    spots::note_lines(inner, pane.scroll, pane.cursor, pane.items.len());

    let name_w = 13usize.min(w.saturating_sub(4));
    let mut lines = Vec::with_capacity(pane.rows);
    for (idx, item) in pane
        .items
        .iter()
        .enumerate()
        .skip(pane.scroll)
        .take(pane.rows)
    {
        let is_cur = idx == pane.cursor;
        let installed = item.found.is_some();
        let mark = if installed { "✓ " } else { "· " };
        let status_label = match &item.kind {
            ItemKind::User(prog) => {
                if installed {
                    match prog.mode {
                        RunMode::Background => t("실행 (배경) · Enter", "run (bg) · Enter").into(),
                        RunMode::Wait => t("실행 (대기) · Enter", "run (wait) · Enter").into(),
                        RunMode::Foreground => t("실행 · Enter", "run · Enter").into(),
                    }
                } else {
                    t("찾을 수 없음", "not found").into()
                }
            }
            ItemKind::Builtin(spec) => {
                if let Some(alias) = item.found_name.as_deref() {
                    if alias != spec.id && alias != spec.display_name {
                        crate::tr!("설치됨 ({alias})", "installed ({alias})")
                    } else if spec.launchable {
                        t("설치됨 · Enter 실행", "installed · Enter").to_string()
                    } else {
                        t("설치됨", "installed").to_string()
                    }
                } else if let Some(m) = pane.manager {
                    if spec.package_for(m).is_some() {
                        crate::tr!("미설치 ({})", "missing ({})", m.name())
                    } else {
                        t("미설치 (공식 안내)", "missing (guide)").to_string()
                    }
                } else {
                    t("미설치", "missing").to_string()
                }
            }
        };

        let mark_st = if is_cur {
            sel
        } else if installed {
            ok_st
        } else {
            dim
        };
        let name_st = if is_cur {
            sel.add_modifier(Modifier::BOLD)
        } else {
            base
        };
        let detail_st = if is_cur {
            sel
        } else if installed {
            ok_st
        } else {
            dim
        };

        let safe_name = companion::strip_controls(item.display_name());
        let safe_desc = companion::strip_controls(item.description());
        let mut spans = vec![
            Span::styled(mark, mark_st),
            Span::styled(fit_width(&safe_name, name_w), name_st),
        ];
        let used = mark.width() + name_w;
        let rem = w.saturating_sub(used + 1);
        if rem > 0 {
            spans.push(Span::styled(" ", if is_cur { sel } else { base }));
            let tail = if rem >= 36 && !safe_desc.is_empty() {
                format!("{status_label} — {safe_desc}")
            } else {
                status_label
            };
            spans.push(Span::styled(fit_width(&tail, rem), detail_st));
        }
        lines.push(Line::from(spans));
    }

    frame.render_widget(Paragraph::new(lines).style(base), inner);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packages_run::fake::{Fake, out};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::time::{Duration, Instant};

    fn missing_git() -> Arc<git_run::Reader> {
        let none: git_run::Run = Arc::new(|_, _, _| Err(crate::gitstat::RunError::Missing));
        Arc::new(git_run::Reader::new(none, None))
    }

    fn wait_ready(p: &mut CompanionPane) -> Outcome {
        let end = Instant::now() + Duration::from_secs(3);
        while Instant::now() < end {
            let (_, out) = p.tick();
            if !matches!(out, Outcome::None) {
                return out;
            }
            if !p.loading() && !p.busy() {
                return Outcome::None;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("companion pane did not settle");
    }

    fn render_text(p: &mut CompanionPane, w: u16, h: u16) -> String {
        let th = crate::theme::builtin("mdir").unwrap();
        let h_line = hint(w.saturating_sub(3) as usize, Some('\\'));
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| render(f, f.area(), p, &th, &h_line)).unwrap();
        let buf = term.backend().buffer();
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn renders_readably_at_38_inner_cols_and_shows_fdfind_alias() {
        let fake = Fake::brew(&[], &[]);
        *fake.managers.lock().unwrap() = Ok(vec![Manager::Apt]);
        fake.set_program("fdfind", "/usr/bin/fdfind");
        fake.set_program("lazydocker", "/usr/local/bin/lazydocker");

        let mut p = CompanionPane::open(1, fake, missing_git(), None, false, Vec::new());
        wait_ready(&mut p);

        // 40 outer cols = 38 inner cols (half of 80-col screen)
        let narrow = render_text(&mut p, 40, 12);
        assert!(narrow.contains("lazygit"), "{narrow}");
        assert!(narrow.contains("lazydocker"), "{narrow}");
        assert!(narrow.contains("fdfind"), "{narrow}");
    }

    #[test]
    fn enter_on_missing_tool_queries_repo_and_produces_ask_or_guide() {
        let fake = Fake::brew(&[], &[]);
        *fake.found.lock().unwrap() = out(0, "lazygit\n", "");
        let km = Keymap::preset("mdir").unwrap();
        let mut p = CompanionPane::open(1, fake, missing_git(), None, false, Vec::new());
        wait_ready(&mut p);

        // Cursor 0 is lazygit (not installed) -> Enter queries brew -> pending_ask
        assert_eq!(
            p.key(
                KeyEvent::from(KeyCode::Enter),
                &km,
                LaunchContext::default()
            ),
            Outcome::None
        );
        let out = wait_ready(&mut p);
        assert_eq!(out, Outcome::None);
        assert!(p.take_pending_ask().is_some());
    }
}
