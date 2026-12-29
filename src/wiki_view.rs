//! HDIR-497: pure read-only wiki tool window (`\ x W`).
//!
//! Two tabs (`[` / `]` or mouse click):
//! - **Body (본문)**: full sanitized Markdown of the active or pinned page
//!   (`m` raw toggle, `/` in-text search + `n`/`N`, vertical/horizontal scroll),
//!   or clear diagnostics when wiki is disabled, SFTP-only, scanning (including
//!   a slow/unresponsive drive), denied, failed to read, or missing for the
//!   current folder.
//! - **TOC (목차)**: `WikiIndex::entries()` list with `/` live filter, `Enter`
//!   to open and pin a page in Body, and `o` to jump the paired file panel to
//!   that folder.
//!
//! No I/O happens here; the app glue feeds snapshots from `WikiState` and
//! executes the returned [`WikiOutcome`].

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Constraint, Direction, Layout, Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::dialog::clean;
use crate::i18n::t;
use crate::markdown::{self, MdLine};
use crate::theme::Theme;
use crate::toolwin::{HintKey, hint_line};
use crate::wiki::{MatchKind, WikiDoc, WikiEntry, md_style};

/// Threshold after which a running TOC scan notes that the drive/server is not
/// answering (open point from #504).
pub const SCAN_SLOW_AFTER_SECS: u64 = 5;
/// Resize drag debounce for full-document Markdown re-layout (Remark 3).
const RESIZE_DEBOUNCE: Duration = Duration::from_millis(80);
/// Threshold above which a resize drag keeps the previous width's cached layout
/// briefly before re-rendering at the new width.
const DEBOUNCE_MIN_BYTES: usize = 32 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WikiTab {
    Body,
    Toc,
}

/// What the Body tab currently displays (fed by app glue from `WikiState`).
#[derive(Debug, Clone)]
pub enum WikiBodyState {
    Page {
        doc: Arc<WikiDoc>,
        folder: PathBuf,
        kind: MatchKind,
        pinned: bool,
        status_note: Option<String>,
    },
    LoadingPage {
        folder: PathBuf,
    },
    Scanning {
        wiki_dir: PathBuf,
        elapsed_secs: u64,
    },
    Disabled {
        reason: String,
    },
    SftpOnly,
    Denied {
        wiki_dir: PathBuf,
        reason: String,
    },
    ReadError {
        folder: PathBuf,
        reason: String,
    },
    NoPage {
        cwd: PathBuf,
        wiki_dir: PathBuf,
        toc_count: usize,
    },
}

/// One TOC row passed from `WikiIndex::entries()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TocItem {
    pub entry: WikiEntry,
    /// Set when this entry is the active panel's current match.
    pub match_kind: Option<MatchKind>,
}

/// Action requested by [`WikiPane::handle_key`] or [`WikiPane::handle_click`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WikiOutcome {
    None,
    Close,
    ShrinkFullscreen,
    ToggleFullscreen,
    Refresh,
    OpenPage(WikiEntry),
    Unpin,
    JumpFolder(PathBuf),
}

/// Clickable areas recorded on the last draw for mouse interaction.
#[derive(Debug, Default, Clone)]
struct Spots {
    tab_body: Option<Rect>,
    tab_toc: Option<Rect>,
    /// `(row_rect, filtered_index)`
    toc_rows: Vec<(Rect, usize)>,
    body_area: Option<Rect>,
}

/// Read-only wiki tool window state.
pub struct WikiPane {
    pub scope_label: String,
    pub tab: WikiTab,
    pub full: bool,
    pub raw: bool,
    pub scroll_y: usize,
    pub scroll_x: usize,
    pub page_height: usize,
    /// Explicit TOC page opened by the user; stays pinned while the file panel
    /// moves until unpinned (`Esc`) or another TOC entry is opened.
    pub pinned: Option<WikiEntry>,
    /// Body `/` search input (when actively typing).
    pub search_open: bool,
    pub search_input: String,
    /// Active Body search query (highlighted and navigated with `n`/`N`).
    pub search_query: String,
    /// Line indices in the current rendered body matching `search_query`.
    search_hits: Vec<usize>,
    search_cursor: Option<usize>,
    /// TOC `/` filter state.
    pub toc_filter_open: bool,
    pub toc_filter: String,
    pub toc_cursor: usize,
    pub toc_scroll: usize,
    /// Snapshot of TOC items from `WikiIndex`.
    pub toc: Vec<TocItem>,
    /// Last scan elapsed seconds drawn (for 1-second redraw throttling).
    pub last_scan_secs: Option<u64>,
    /// Last rendered width for resize-drag debouncing on large documents.
    last_width: usize,
    pending_width: Option<(usize, Instant)>,
    /// Cached plain lines of the last rendered Body (for `/` search).
    last_plain_lines: Vec<String>,
    /// Transient status note shown in the pane footer (e.g. "not found").
    pub note: Option<String>,
    /// Last drawn outer rectangle (for mouse hit-testing).
    area: Rect,
    spots: Spots,
}

impl WikiPane {
    pub fn new(scope_label: String) -> Self {
        Self {
            scope_label: clean(&scope_label),
            tab: WikiTab::Body,
            full: false,
            raw: false,
            scroll_y: 0,
            scroll_x: 0,
            page_height: 20,
            pinned: None,
            search_open: false,
            search_input: String::new(),
            search_query: String::new(),
            search_hits: Vec::new(),
            search_cursor: None,
            toc_filter_open: false,
            toc_filter: String::new(),
            toc_cursor: 0,
            toc_scroll: 0,
            toc: Vec::new(),
            last_scan_secs: None,
            last_width: 0,
            pending_width: None,
            last_plain_lines: Vec::new(),
            note: None,
            area: Rect::default(),
            spots: Spots::default(),
        }
    }

    /// True if `(col, row)` lies inside this window's last drawn area.
    pub fn contains(&self, col: u16, row: u16) -> bool {
        self.area.contains(Position::new(col, row))
    }

    /// Bottom-bar hint for `toolwin_glue.rs`.
    pub fn hint(&self, width: usize, _menu: bool) -> String {
        let items: Vec<HintKey<'_>> = match self.tab {
            WikiTab::Body => vec![
                (1, "[/]".into(), t("목차", "Index")),
                (2, "/".into(), t("찾기", "Find")),
                (3, "n".into(), t("다음", "Next")),
                (4, "m".into(), t("원문", "Raw")),
                (5, "r".into(), t("새로고침", "Refresh")),
                (6, "f".into(), t("전체", "Full")),
                (0, "Esc".into(), t("닫기", "close")),
            ],
            WikiTab::Toc => vec![
                (1, "Enter".into(), t("열기", "Open")),
                (2, "o".into(), t("폴더로", "Go dir")),
                (3, "/".into(), t("필터", "Filter")),
                (4, "r".into(), t("새로고침", "Refresh")),
                (5, "f".into(), t("전체", "Full")),
                (0, "Esc".into(), t("닫기", "close")),
            ],
        };
        hint_line(&items, width, false)
    }

    /// True when the user is currently typing in `/` search or TOC filter
    /// (so global single-letter keys / leader do not hijack input).
    pub fn typing(&self) -> bool {
        self.search_open || self.toc_filter_open
    }

    /// True if a debounced resize width is waiting to settle.
    pub fn resize_pending(&self, now: Instant) -> bool {
        self.pending_width
            .is_some_and(|(_, at)| now.saturating_duration_since(at) >= RESIZE_DEBOUNCE)
    }

    /// Update the TOC list while keeping cursor/scroll clamped.
    pub fn set_toc(&mut self, items: Vec<TocItem>) {
        self.toc = items;
        let len = self.filtered_toc_indices().len();
        if len == 0 {
            self.toc_cursor = 0;
            self.toc_scroll = 0;
        } else if self.toc_cursor >= len {
            self.toc_cursor = len - 1;
        }
    }

    /// Pin a TOC entry and switch to the Body tab, resetting scroll and search.
    pub fn pin_page(&mut self, entry: WikiEntry) {
        self.pinned = Some(entry);
        self.tab = WikiTab::Body;
        self.scroll_y = 0;
        self.scroll_x = 0;
        self.note = None;
    }

    /// Unpin and follow the active panel again.
    pub fn unpin(&mut self) {
        self.pinned = None;
        self.scroll_y = 0;
        self.scroll_x = 0;
        self.note = None;
    }

    /// Indices into `self.toc` matching `self.toc_filter` (case-insensitive).
    pub fn filtered_toc_indices(&self) -> Vec<usize> {
        let q = self.toc_filter.trim().to_lowercase();
        if q.is_empty() {
            return (0..self.toc.len()).collect();
        }
        self.toc
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                let folder = item.entry.folder.to_string_lossy().to_lowercase();
                let rel = item.entry.rel_file.to_string_lossy().to_lowercase();
                folder.contains(&q) || rel.contains(&q)
            })
            .map(|(i, _)| i)
            .collect()
    }

    fn selected_toc_item(&self) -> Option<&TocItem> {
        let indices = self.filtered_toc_indices();
        let idx = *indices.get(self.toc_cursor)?;
        self.toc.get(idx)
    }

    fn recompute_search_hits(&mut self) {
        self.search_hits.clear();
        self.search_cursor = None;
        let q = self.search_query.trim().to_lowercase();
        if q.is_empty() {
            return;
        }
        for (i, line) in self.last_plain_lines.iter().enumerate() {
            if line.to_lowercase().contains(&q) {
                self.search_hits.push(i);
            }
        }
        if !self.search_hits.is_empty() {
            // Pick the first hit at or after the current scroll position.
            let pos = self
                .search_hits
                .iter()
                .position(|&line| line >= self.scroll_y)
                .unwrap_or(0);
            self.search_cursor = Some(pos);
            self.scroll_y = self.search_hits[pos];
        }
    }

    fn jump_search(&mut self, forward: bool) {
        if self.search_hits.is_empty() {
            if !self.search_query.is_empty() {
                self.note = Some(t("찾는 글자 없음", "Pattern not found").to_string());
            }
            return;
        }
        self.note = None;
        let len = self.search_hits.len();
        let next = match self.search_cursor {
            Some(cur) if forward => (cur + 1) % len,
            Some(cur) => (cur + len - 1) % len,
            None => 0,
        };
        self.search_cursor = Some(next);
        self.scroll_y = self.search_hits[next];
    }

    /// Handle a key event while the wiki window has focus.
    /// `is_full` and `can_shrink` drive the 4-step `Esc` order (Remark 2).
    pub fn handle_key(&mut self, key: KeyEvent, is_full: bool, can_shrink: bool) -> WikiOutcome {
        if self.search_open {
            return self.handle_search_key(key);
        }
        if self.toc_filter_open {
            return self.handle_toc_filter_key(key);
        }
        self.note = None;

        match key.code {
            // 4-step Esc (Remark 2):
            // 1. clear active filter/search -> 2. unpin -> 3. shrink fullscreen -> 4. close
            KeyCode::Esc => {
                if self.tab == WikiTab::Body && !self.search_query.is_empty() {
                    self.search_query.clear();
                    self.search_hits.clear();
                    self.search_cursor = None;
                    return WikiOutcome::None;
                }
                if self.tab == WikiTab::Toc && !self.toc_filter.is_empty() {
                    self.toc_filter.clear();
                    self.toc_cursor = 0;
                    self.toc_scroll = 0;
                    return WikiOutcome::None;
                }
                if self.tab == WikiTab::Body && self.pinned.is_some() {
                    self.unpin();
                    return WikiOutcome::Unpin;
                }
                if is_full && can_shrink {
                    return WikiOutcome::ShrinkFullscreen;
                }
                WikiOutcome::Close
            }
            KeyCode::Char('q') if key.modifiers.is_empty() => WikiOutcome::Close,
            KeyCode::Char('f') if key.modifiers.is_empty() => WikiOutcome::ToggleFullscreen,
            KeyCode::Char('r') if key.modifiers.is_empty() => WikiOutcome::Refresh,
            KeyCode::F(5) => WikiOutcome::Refresh,
            KeyCode::Char('[') | KeyCode::Char(']') => {
                self.tab = match self.tab {
                    WikiTab::Body => WikiTab::Toc,
                    WikiTab::Toc => WikiTab::Body,
                };
                WikiOutcome::None
            }
            KeyCode::Char('/') => {
                match self.tab {
                    WikiTab::Body => {
                        self.search_open = true;
                        self.search_input = self.search_query.clone();
                    }
                    WikiTab::Toc => {
                        self.toc_filter_open = true;
                    }
                }
                WikiOutcome::None
            }
            _ => match self.tab {
                WikiTab::Body => self.handle_body_key(key),
                WikiTab::Toc => self.handle_toc_key(key),
            },
        }
    }

    fn handle_search_key(&mut self, key: KeyEvent) -> WikiOutcome {
        match key.code {
            KeyCode::Esc => {
                self.search_open = false;
                self.search_input.clear();
                self.search_query.clear();
                self.search_hits.clear();
                self.search_cursor = None;
            }
            KeyCode::Enter => {
                self.search_open = false;
                self.search_query = self.search_input.clone();
                self.recompute_search_hits();
                if !self.search_query.is_empty() && self.search_hits.is_empty() {
                    self.note = Some(t("찾는 글자 없음", "Pattern not found").to_string());
                }
            }
            KeyCode::Backspace => {
                self.search_input.pop();
            }
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::CONTROL) && !c.is_control() =>
            {
                self.search_input.push(c);
            }
            _ => {}
        }
        WikiOutcome::None
    }

    fn handle_toc_filter_key(&mut self, key: KeyEvent) -> WikiOutcome {
        match key.code {
            KeyCode::Esc => {
                self.toc_filter_open = false;
                self.toc_filter.clear();
                self.toc_cursor = 0;
                self.toc_scroll = 0;
            }
            KeyCode::Enter => {
                self.toc_filter_open = false;
            }
            KeyCode::Backspace => {
                self.toc_filter.pop();
                self.toc_cursor = 0;
                self.toc_scroll = 0;
            }
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::CONTROL) && !c.is_control() =>
            {
                self.toc_filter.push(c);
                self.toc_cursor = 0;
                self.toc_scroll = 0;
            }
            _ => {}
        }
        WikiOutcome::None
    }

    fn handle_body_key(&mut self, key: KeyEvent) -> WikiOutcome {
        let max_y = self
            .last_plain_lines
            .len()
            .saturating_sub(self.page_height.max(1));
        match key.code {
            KeyCode::Down | KeyCode::Char('j') => {
                self.scroll_y = (self.scroll_y + 1).min(max_y);
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.scroll_y = self.scroll_y.saturating_sub(1);
            }
            KeyCode::PageDown | KeyCode::Char(' ') => {
                let step = self.page_height.saturating_sub(1).max(1);
                self.scroll_y = (self.scroll_y + step).min(max_y);
            }
            KeyCode::PageUp => {
                let step = self.page_height.saturating_sub(1).max(1);
                self.scroll_y = self.scroll_y.saturating_sub(step);
            }
            KeyCode::Home | KeyCode::Char('g') => {
                self.scroll_y = 0;
            }
            KeyCode::End | KeyCode::Char('G') => {
                self.scroll_y = max_y;
            }
            KeyCode::Right | KeyCode::Char('l') => {
                self.scroll_x = self.scroll_x.saturating_add(4);
            }
            KeyCode::Left | KeyCode::Char('h') => {
                self.scroll_x = self.scroll_x.saturating_sub(4);
            }
            KeyCode::Char('0') => {
                self.scroll_x = 0;
            }
            KeyCode::Char('m') if key.modifiers.is_empty() => {
                self.raw = !self.raw;
                self.scroll_y = 0;
                self.scroll_x = 0;
            }
            KeyCode::Char('n') if key.modifiers.is_empty() => {
                self.jump_search(true);
            }
            KeyCode::Char('N') => {
                self.jump_search(false);
            }
            _ => {}
        }
        WikiOutcome::None
    }

    fn handle_toc_key(&mut self, key: KeyEvent) -> WikiOutcome {
        let len = self.filtered_toc_indices().len();
        match key.code {
            KeyCode::Down | KeyCode::Char('j') if len > 0 => {
                self.toc_cursor = (self.toc_cursor + 1).min(len - 1);
            }
            KeyCode::Up | KeyCode::Char('k') if len > 0 => {
                self.toc_cursor = self.toc_cursor.saturating_sub(1);
            }
            KeyCode::PageDown if len > 0 => {
                let step = self.page_height.saturating_sub(1).max(1);
                self.toc_cursor = (self.toc_cursor + step).min(len - 1);
            }
            KeyCode::PageUp if len > 0 => {
                let step = self.page_height.saturating_sub(1).max(1);
                self.toc_cursor = self.toc_cursor.saturating_sub(step);
            }
            KeyCode::Home | KeyCode::Char('g') => {
                self.toc_cursor = 0;
            }
            KeyCode::End | KeyCode::Char('G') if len > 0 => {
                self.toc_cursor = len - 1;
            }
            KeyCode::Enter => {
                if let Some(item) = self.selected_toc_item().cloned() {
                    self.pin_page(item.entry.clone());
                    return WikiOutcome::OpenPage(item.entry);
                }
            }
            KeyCode::Char('o') if key.modifiers.is_empty() => {
                if let Some(item) = self.selected_toc_item() {
                    return WikiOutcome::JumpFolder(item.entry.folder.clone());
                }
            }
            _ => {}
        }
        WikiOutcome::None
    }

    /// Handle a left mouse click at `(col, row)` inside the wiki window.
    pub fn handle_click(&mut self, col: u16, row: u16) -> WikiOutcome {
        let pos = Position::new(col, row);
        if self.spots.tab_body.is_some_and(|r| r.contains(pos)) {
            self.tab = WikiTab::Body;
            return WikiOutcome::None;
        }
        if self.spots.tab_toc.is_some_and(|r| r.contains(pos)) {
            self.tab = WikiTab::Toc;
            return WikiOutcome::None;
        }
        if self.tab == WikiTab::Toc {
            for &(rect, filtered_idx) in &self.spots.toc_rows {
                if rect.contains(pos) {
                    if self.toc_cursor == filtered_idx {
                        if let Some(item) = self.selected_toc_item().cloned() {
                            self.pin_page(item.entry.clone());
                            return WikiOutcome::OpenPage(item.entry);
                        }
                    } else {
                        self.toc_cursor = filtered_idx;
                    }
                    return WikiOutcome::None;
                }
            }
        }
        WikiOutcome::None
    }

    /// Handle mouse wheel scroll (`delta > 0` = down, `delta < 0` = up).
    pub fn handle_scroll(&mut self, delta: isize) {
        match self.tab {
            WikiTab::Body => {
                let max_y = self
                    .last_plain_lines
                    .len()
                    .saturating_sub(self.page_height.max(1));
                if delta > 0 {
                    self.scroll_y = (self.scroll_y + delta as usize).min(max_y);
                } else {
                    self.scroll_y = self.scroll_y.saturating_sub(delta.unsigned_abs());
                }
            }
            WikiTab::Toc => {
                let len = self.filtered_toc_indices().len();
                if len == 0 {
                    return;
                }
                if delta > 0 {
                    self.toc_cursor = (self.toc_cursor + delta as usize).min(len - 1);
                } else {
                    self.toc_cursor = self.toc_cursor.saturating_sub(delta.unsigned_abs());
                }
            }
        }
    }

    /// Render the wiki window into `area`.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        body: &WikiBodyState,
        theme: &Theme,
        now: Instant,
        focused: bool,
        footer_hint: &str,
    ) {
        self.area = area;
        self.spots = Spots::default();
        if area.width < 4 || area.height < 4 {
            return;
        }
        frame.render_widget(Clear, area);

        let title = self.window_title(body);
        let border_style = if focused {
            Style::default()
                .fg(theme.border_active)
                .bg(theme.bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.border).bg(theme.bg)
        };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(border_style)
            .style(Style::default().fg(theme.fg).bg(theme.bg))
            .title(Span::styled(
                title,
                Style::default()
                    .fg(theme.title)
                    .bg(theme.bg)
                    .add_modifier(Modifier::BOLD),
            ));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if inner.width == 0 || inner.height < 2 {
            return;
        }

        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1), // Tab bar
                Constraint::Min(1),    // Content
                Constraint::Length(1), // Footer / search / filter bar
            ])
            .split(inner);

        self.draw_tab_bar(frame, chunks[0], body, theme);
        self.page_height = chunks[1].height as usize;
        self.spots.body_area = Some(chunks[1]);

        match self.tab {
            WikiTab::Body => self.draw_body(frame, chunks[1], body, theme, now),
            WikiTab::Toc => self.draw_toc(frame, chunks[1], theme),
        }
        self.draw_footer(frame, chunks[2], footer_hint, theme);
    }

    fn window_title(&self, body: &WikiBodyState) -> String {
        let scope = &self.scope_label;
        match body {
            WikiBodyState::Page {
                folder,
                kind,
                pinned,
                ..
            } => {
                let path = clean(&folder.to_string_lossy());
                if *pinned {
                    crate::tr!(
                        " 위키 [{scope}] (고정) · {path} ",
                        " Wiki [{scope}] (pinned) · {path} "
                    )
                } else if *kind == MatchKind::Inherited {
                    crate::tr!(
                        " 위키 [{scope}] · 상위: {path} ",
                        " Wiki [{scope}] · from: {path} "
                    )
                } else {
                    crate::tr!(" 위키 [{scope}] · {path} ", " Wiki [{scope}] · {path} ")
                }
            }
            _ => crate::tr!(" 위키 [{scope}] ", " Wiki [{scope}] "),
        }
    }

    fn draw_tab_bar(&mut self, frame: &mut Frame, area: Rect, body: &WikiBodyState, theme: &Theme) {
        let body_label = if self.raw && self.tab == WikiTab::Body {
            t(" 본문(원문) ", " Body(raw) ")
        } else {
            t(" 본문 ", " Body ")
        };
        let toc_label = crate::tr!(" 목차({}) ", " Index({}) ", self.toc.len());

        let active_style = Style::default()
            .fg(theme.cursor_fg)
            .bg(theme.cursor_bg)
            .add_modifier(Modifier::BOLD);
        let idle_style = Style::default().fg(theme.fg).bg(theme.bg);

        let bw = body_label.width() as u16;
        let tw = toc_label.width() as u16;
        if area.width >= bw {
            self.spots.tab_body = Some(Rect::new(area.x, area.y, bw, 1));
        }
        if area.width >= bw + 1 + tw {
            self.spots.tab_toc = Some(Rect::new(area.x + bw + 1, area.y, tw, 1));
        }

        let mut spans = vec![
            Span::styled(
                body_label,
                if self.tab == WikiTab::Body {
                    active_style
                } else {
                    idle_style
                },
            ),
            Span::styled(" ", idle_style),
            Span::styled(
                toc_label,
                if self.tab == WikiTab::Toc {
                    active_style
                } else {
                    idle_style
                },
            ),
        ];

        if let WikiBodyState::Page {
            status_note: Some(note),
            ..
        } = body
        {
            spans.push(Span::styled("  ", idle_style));
            spans.push(Span::styled(
                clean(note),
                Style::default().fg(theme.error).bg(theme.bg),
            ));
        } else if self.tab == WikiTab::Body && !self.search_query.is_empty() {
            let info = match self.search_cursor {
                Some(idx) => format!("  [{}/{}]", idx + 1, self.search_hits.len()),
                None => format!("  [0/{}]", self.search_hits.len()),
            };
            spans.push(Span::styled(
                info,
                Style::default().fg(theme.title).bg(theme.bg),
            ));
        }

        frame.render_widget(
            Paragraph::new(Line::from(spans)).style(Style::default().bg(theme.bg)),
            area,
        );
    }

    fn effective_render_width(&mut self, width: usize, doc_len: usize, now: Instant) -> usize {
        let width = width.max(1);
        if self.last_width == 0 || doc_len < DEBOUNCE_MIN_BYTES {
            self.last_width = width;
            self.pending_width = None;
            return width;
        }
        if width == self.last_width {
            self.pending_width = None;
            return width;
        }
        match self.pending_width {
            Some((w, at)) if w == width => {
                if now.saturating_duration_since(at) >= RESIZE_DEBOUNCE {
                    self.last_width = width;
                    self.pending_width = None;
                    width
                } else {
                    self.last_width
                }
            }
            _ => {
                self.pending_width = Some((width, now));
                self.last_width
            }
        }
    }

    fn draw_body(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        body: &WikiBodyState,
        theme: &Theme,
        now: Instant,
    ) {
        let width = area.width as usize;
        let height = area.height as usize;
        let base = Style::default().fg(theme.fg).bg(theme.bg);
        let dim = Style::default().fg(theme.hidden).bg(theme.bg);
        let err = Style::default().fg(theme.error).bg(theme.bg);

        match body {
            WikiBodyState::Page { doc, .. } => {
                if self.raw {
                    let raw_lines: Vec<String> =
                        doc.clean_source.lines().map(str::to_string).collect();
                    let changed = self.last_plain_lines != raw_lines;
                    self.last_plain_lines = raw_lines;
                    if changed && !self.search_query.is_empty() {
                        self.recompute_search_hits();
                    }
                    let max_y = self.last_plain_lines.len().saturating_sub(height);
                    self.scroll_y = self.scroll_y.min(max_y);
                    let query_lower = self.search_query.trim().to_lowercase();
                    let visible: Vec<Line<'static>> = self
                        .last_plain_lines
                        .iter()
                        .skip(self.scroll_y)
                        .take(height)
                        .map(|line| {
                            let sliced = slice_columns(line, self.scroll_x, width);
                            highlight_query_line(&sliced, &query_lower, base, theme)
                        })
                        .collect();
                    frame.render_widget(Paragraph::new(visible).style(base), area);
                } else {
                    let eff_w = self.effective_render_width(width, doc.clean_source.len(), now);
                    let md: Arc<Vec<MdLine>> = doc.full_md_lines(eff_w);
                    let plain: Vec<String> = md.iter().map(markdown::plain).collect();
                    let changed = self.last_plain_lines != plain;
                    self.last_plain_lines = plain;
                    if changed && !self.search_query.is_empty() {
                        self.recompute_search_hits();
                    }
                    let max_y = md.len().saturating_sub(height);
                    self.scroll_y = self.scroll_y.min(max_y);
                    let query_lower = self.search_query.trim().to_lowercase();
                    let visible: Vec<Line<'static>> = md
                        .iter()
                        .skip(self.scroll_y)
                        .take(height)
                        .map(|md_line| {
                            render_md_line_scrolled(
                                md_line,
                                self.scroll_x,
                                width,
                                &query_lower,
                                theme,
                            )
                        })
                        .collect();
                    frame.render_widget(Paragraph::new(visible).style(base), area);
                }
            }
            WikiBodyState::LoadingPage { folder } => {
                self.last_plain_lines.clear();
                let p = clean(&folder.to_string_lossy());
                let lines = vec![
                    Line::styled(t("문서 읽는 중…", "Reading wiki page…"), dim),
                    Line::styled(p, dim),
                ];
                frame.render_widget(Paragraph::new(lines).style(base), area);
            }
            WikiBodyState::Scanning {
                wiki_dir,
                elapsed_secs,
            } => {
                self.last_plain_lines.clear();
                let dir = clean(&wiki_dir.to_string_lossy());
                let mut lines = vec![
                    Line::styled(
                        crate::tr!(
                            "위키 목차 읽는 중… ({elapsed_secs}초)",
                            "Reading wiki index… ({elapsed_secs}s)"
                        ),
                        Style::default().fg(theme.title).bg(theme.bg),
                    ),
                    Line::styled(dir, dim),
                ];
                if *elapsed_secs >= SCAN_SLOW_AFTER_SECS {
                    lines.push(Line::default());
                    lines.push(Line::styled(
                        t(
                            "드라이브나 서버가 응답하지 않고 있습니다. 계속 기다리거나 Esc로 닫을 수 있습니다.",
                            "The drive or server is not answering. Keep waiting or press Esc to close.",
                        ),
                        err,
                    ));
                }
                frame.render_widget(Paragraph::new(lines).style(base), area);
            }
            WikiBodyState::Disabled { reason } => {
                self.last_plain_lines.clear();
                let lines = vec![
                    Line::styled(t("위키가 꺼져 있습니다.", "Wiki is disabled."), dim),
                    Line::styled(clean(reason), dim),
                ];
                frame.render_widget(Paragraph::new(lines).style(base), area);
            }
            WikiBodyState::SftpOnly => {
                self.last_plain_lines.clear();
                let lines = vec![Line::styled(
                    t(
                        "SFTP 전용 서버(sh 없음)에서는 공용 위키를 사용할 수 없습니다.",
                        "Shared wiki is not available on SFTP-only servers (requires sh).",
                    ),
                    dim,
                )];
                frame.render_widget(Paragraph::new(lines).style(base), area);
            }
            WikiBodyState::Denied { wiki_dir, reason } => {
                self.last_plain_lines.clear();
                let dir = clean(&wiki_dir.to_string_lossy());
                let lines = vec![
                    Line::styled(
                        t(
                            "위키 폴더를 읽을 수 없습니다.",
                            "Could not read wiki folder.",
                        ),
                        err,
                    ),
                    Line::styled(dir, dim),
                    Line::styled(clean(reason), err),
                    Line::default(),
                    Line::styled(
                        t("r 키로 다시 시도할 수 있습니다.", "Press r to retry."),
                        dim,
                    ),
                ];
                frame.render_widget(Paragraph::new(lines).style(base), area);
            }
            WikiBodyState::ReadError { folder, reason } => {
                self.last_plain_lines.clear();
                let p = clean(&folder.to_string_lossy());
                let lines = vec![
                    Line::styled(
                        t("위키 문서를 읽지 못했습니다.", "Could not read wiki page."),
                        err,
                    ),
                    Line::styled(p, dim),
                    Line::styled(clean(reason), err),
                    Line::default(),
                    Line::styled(
                        t("r 키로 다시 시도할 수 있습니다.", "Press r to retry."),
                        dim,
                    ),
                ];
                frame.render_widget(Paragraph::new(lines).style(base), area);
            }
            WikiBodyState::NoPage {
                cwd,
                wiki_dir,
                toc_count,
            } => {
                self.last_plain_lines.clear();
                let p = clean(&cwd.to_string_lossy());
                let dir = clean(&wiki_dir.to_string_lossy());
                let mut lines = vec![
                    Line::styled(
                        t(
                            "이 폴더에 해당하는 위키 문서가 없습니다.",
                            "No wiki page for this folder.",
                        ),
                        dim,
                    ),
                    Line::styled(p, dim),
                    Line::styled(format!("wiki_dir: {dir}"), dim),
                ];
                if *toc_count > 0 {
                    lines.push(Line::default());
                    lines.push(Line::styled(
                        crate::tr!(
                            "] 키로 목차({toc_count}개)를 볼 수 있습니다.",
                            "Press ] to browse the index ({toc_count} pages)."
                        ),
                        Style::default().fg(theme.title).bg(theme.bg),
                    ));
                }
                frame.render_widget(Paragraph::new(lines).style(base), area);
            }
        }
    }

    fn draw_toc(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let base = Style::default().fg(theme.fg).bg(theme.bg);
        let dim = Style::default().fg(theme.hidden).bg(theme.bg);
        let indices = self.filtered_toc_indices();
        if indices.is_empty() {
            let msg = if self.toc.is_empty() {
                t("등록된 위키 문서가 없습니다.", "No wiki pages indexed.")
            } else {
                t("일치하는 목차가 없습니다.", "No matching index entries.")
            };
            frame.render_widget(Paragraph::new(Line::styled(msg, dim)).style(base), area);
            return;
        }
        let height = area.height as usize;
        if self.toc_cursor >= indices.len() {
            self.toc_cursor = indices.len() - 1;
        }
        if self.toc_cursor < self.toc_scroll {
            self.toc_scroll = self.toc_cursor;
        } else if height > 0 && self.toc_cursor >= self.toc_scroll + height {
            self.toc_scroll = self.toc_cursor + 1 - height;
        }

        let width = area.width as usize;
        let mut lines = Vec::with_capacity(height);
        for (row_offset, (filtered_idx, &orig_idx)) in indices
            .iter()
            .enumerate()
            .skip(self.toc_scroll)
            .take(height)
            .enumerate()
        {
            let item = &self.toc[orig_idx];
            let selected = filtered_idx == self.toc_cursor;
            let mark = match item.match_kind {
                Some(MatchKind::Exact) => "[W] ",
                Some(MatchKind::Inherited) => "[w] ",
                None => "    ",
            };
            let folder = clean(&item.entry.folder.to_string_lossy());
            let text = crate::ui::fit_width(&format!("{mark}{folder}"), width);
            let style = if selected {
                Style::default()
                    .fg(theme.cursor_fg)
                    .bg(theme.cursor_bg)
                    .add_modifier(Modifier::BOLD)
            } else if item.match_kind == Some(MatchKind::Exact) {
                Style::default().fg(theme.title).bg(theme.bg)
            } else {
                base
            };
            lines.push(Line::styled(text, style));
            self.spots.toc_rows.push((
                Rect::new(area.x, area.y + row_offset as u16, area.width, 1),
                filtered_idx,
            ));
        }
        frame.render_widget(Paragraph::new(lines).style(base), area);
    }

    fn draw_footer(&self, frame: &mut Frame, area: Rect, footer_hint: &str, theme: &Theme) {
        let base = Style::default().fg(theme.status_fg).bg(theme.status_bg);
        if self.search_open {
            let text = format!("/{}▌", clean(&self.search_input));
            frame.render_widget(Paragraph::new(Line::styled(text, base)).style(base), area);
            return;
        }
        if self.toc_filter_open {
            let text = crate::tr!("필터: {}▌", "Filter: {}▌", clean(&self.toc_filter));
            frame.render_widget(Paragraph::new(Line::styled(text, base)).style(base), area);
            return;
        }
        if let Some(note) = &self.note {
            frame.render_widget(
                Paragraph::new(Line::styled(clean(note), base)).style(base),
                area,
            );
            return;
        }

        let hint = if footer_hint.is_empty() {
            self.hint(area.width as usize, false)
        } else {
            footer_hint.to_string()
        };
        frame.render_widget(Paragraph::new(Line::styled(hint, base)).style(base), area);
    }
}

/// Slice a string horizontally starting at display column `skip_cols` for at
/// most `max_cols` display columns without splitting grapheme clusters.
fn slice_columns(s: &str, skip_cols: usize, max_cols: usize) -> String {
    let mut out = String::new();
    let mut col = 0usize;
    let mut used = 0usize;
    for g in s.graphemes(true) {
        let w = g.width();
        if col + w <= skip_cols {
            col += w;
            continue;
        }
        if col < skip_cols {
            // Skipped inside a wide grapheme: pad with one space.
            if used < max_cols {
                out.push(' ');
                used += 1;
            }
            col += w;
            continue;
        }
        if used + w > max_cols {
            break;
        }
        out.push_str(g);
        used += w;
        col += w;
    }
    out
}

fn highlight_query_line(
    text: &str,
    query_lower: &str,
    base: Style,
    theme: &Theme,
) -> Line<'static> {
    if query_lower.is_empty() {
        return Line::styled(text.to_string(), base);
    }
    let lower = text.to_lowercase();
    if !lower.contains(query_lower) {
        return Line::styled(text.to_string(), base);
    }
    // Highlight whole line match safely (avoids byte-offset mismatch across
    // Unicode case folding like Turkish İ).
    let hi = Style::default()
        .fg(theme.cursor_fg)
        .bg(theme.cursor_bg)
        .add_modifier(Modifier::BOLD);
    Line::styled(text.to_string(), hi)
}

fn render_md_line_scrolled(
    md_line: &MdLine,
    skip_cols: usize,
    max_cols: usize,
    query_lower: &str,
    theme: &Theme,
) -> Line<'static> {
    if md_line.is_empty() {
        return Line::default();
    }
    let line_hit = !query_lower.is_empty()
        && markdown::plain(md_line)
            .to_lowercase()
            .contains(query_lower);
    let mut spans = Vec::new();
    let mut col = 0usize;
    let mut used = 0usize;
    for (seg, st) in md_line {
        let mut piece = String::new();
        for g in seg.graphemes(true) {
            let w = g.width();
            if col + w <= skip_cols {
                col += w;
                continue;
            }
            if col < skip_cols {
                if used < max_cols {
                    piece.push(' ');
                    used += 1;
                }
                col += w;
                continue;
            }
            if used + w > max_cols {
                break;
            }
            piece.push_str(g);
            used += w;
            col += w;
        }
        if !piece.is_empty() {
            let mut style = md_style(st, theme);
            if line_hit {
                style = style.bg(theme.cursor_bg).fg(theme.cursor_fg);
            }
            spans.push(Span::styled(piece, style));
        }
        if used >= max_cols {
            break;
        }
    }
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn render_pane(pane: &mut WikiPane, body: &WikiBodyState, w: u16, h: u16) -> String {
        let backend = TestBackend::new(w, h);
        let mut term = Terminal::new(backend).unwrap();
        let theme = crate::theme::builtin("mdir").unwrap();
        let now = Instant::now();
        term.draw(|f| pane.draw(f, Rect::new(0, 0, w, h), body, &theme, now, true, ""))
            .unwrap();
        let buf = term.backend().buffer();
        (0..h)
            .map(|y| {
                let mut row = String::new();
                let mut x = 0u16;
                while x < w {
                    let sym = buf[(x, y)].symbol();
                    row.push_str(sym);
                    x += sym.width().max(1) as u16;
                }
                row
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn body_search_n_and_four_step_esc_order() {
        let doc = Arc::new(WikiDoc::parse(
            "# Runbook\n\nline one\n\nalpha match\n\nline two\n\nalpha second\n",
            false,
        ));
        let entry = WikiEntry {
            folder: PathBuf::from("/etc/nginx"),
            rel_file: PathBuf::from("pages/etc/nginx.md"),
        };
        let mut pane = WikiPane::new("prod".into());
        pane.pin_page(entry.clone());
        let body = WikiBodyState::Page {
            doc,
            folder: entry.folder,
            kind: MatchKind::Exact,
            pinned: true,
            status_note: None,
        };
        let screen = render_pane(&mut pane, &body, 60, 12);
        assert!(
            screen.contains("고정") || screen.contains("pinned"),
            "pinned title must show pinned marker:\n{screen}"
        );

        // `/` search for "alpha"
        assert_eq!(
            pane.handle_key(key(KeyCode::Char('/')), true, true),
            WikiOutcome::None
        );
        assert!(pane.typing());
        for c in "alpha".chars() {
            pane.handle_key(key(KeyCode::Char(c)), true, true);
        }
        pane.handle_key(key(KeyCode::Enter), true, true);
        assert!(!pane.typing());
        assert_eq!(pane.search_hits.len(), 2);
        let first_y = pane.scroll_y;
        pane.handle_key(key(KeyCode::Char('n')), true, true);
        assert_ne!(pane.scroll_y, first_y, "n must jump to next match");

        // 4-step Esc: 1) clears search -> 2) unpins -> 3) shrinks fullscreen -> 4) closes
        assert_eq!(
            pane.handle_key(key(KeyCode::Esc), true, true),
            WikiOutcome::None
        );
        assert!(pane.search_query.is_empty());
        assert_eq!(
            pane.handle_key(key(KeyCode::Esc), true, true),
            WikiOutcome::Unpin
        );
        assert!(pane.pinned.is_none());
        assert_eq!(
            pane.handle_key(key(KeyCode::Esc), true, true),
            WikiOutcome::ShrinkFullscreen
        );
        assert_eq!(
            pane.handle_key(key(KeyCode::Esc), false, false),
            WikiOutcome::Close
        );
    }

    #[test]
    fn toc_filter_open_jump_and_mouse_clicks() {
        let mut pane = WikiPane::new("local".into());
        let e1 = WikiEntry {
            folder: PathBuf::from("/etc/nginx"),
            rel_file: PathBuf::from("pages/etc/nginx.md"),
        };
        let e2 = WikiEntry {
            folder: PathBuf::from("/srv/app\u{202e}spoof"),
            rel_file: PathBuf::from("pages/srv/app.md"),
        };
        pane.set_toc(vec![
            TocItem {
                entry: e1.clone(),
                match_kind: Some(MatchKind::Exact),
            },
            TocItem {
                entry: e2.clone(),
                match_kind: None,
            },
        ]);
        // Switch to TOC tab via `]`
        pane.handle_key(key(KeyCode::Char(']')), false, false);
        assert_eq!(pane.tab, WikiTab::Toc);

        let empty_body = WikiBodyState::NoPage {
            cwd: PathBuf::from("/"),
            wiki_dir: PathBuf::from("/tmp/wiki"),
            toc_count: 2,
        };
        let screen = render_pane(&mut pane, &empty_body, 60, 12);
        assert!(
            !screen.contains('\u{202e}'),
            "BiDi char must be sanitized in TOC"
        );

        // Filter to "srv"
        pane.handle_key(key(KeyCode::Char('/')), false, false);
        for c in "srv".chars() {
            pane.handle_key(key(KeyCode::Char(c)), false, false);
        }
        pane.handle_key(key(KeyCode::Enter), false, false);
        assert_eq!(pane.filtered_toc_indices().len(), 1);
        assert_eq!(
            pane.handle_key(key(KeyCode::Char('o')), false, false),
            WikiOutcome::JumpFolder(e2.folder.clone())
        );
        assert_eq!(
            pane.handle_key(key(KeyCode::Enter), false, false),
            WikiOutcome::OpenPage(e2.clone())
        );
        assert_eq!(pane.tab, WikiTab::Body);
        assert_eq!(pane.pinned, Some(e2));
    }

    #[test]
    fn diagnostic_states_including_slow_scan_and_sanitized_errors() {
        let mut pane = WikiPane::new("local".into());
        let slow_scan = WikiBodyState::Scanning {
            wiki_dir: PathBuf::from("/mnt/dead/wiki"),
            elapsed_secs: SCAN_SLOW_AFTER_SECS,
        };
        let out = render_pane(&mut pane, &slow_scan, 70, 12);
        assert!(
            out.contains("5초") || out.contains("5s"),
            "elapsed secs shown:\n{out}"
        );
        assert!(
            out.contains("응답하지") || out.contains("not answering"),
            "slow drive notice shown:\n{out}"
        );

        let denied = WikiBodyState::Denied {
            wiki_dir: PathBuf::from("/var/lib/hdir/wiki"),
            reason: "Permission denied\x1b[31m\u{202e}".into(),
        };
        let out_d = render_pane(&mut pane, &denied, 70, 12);
        assert!(!out_d.contains('\x1b') && !out_d.contains('\u{202e}'));
        assert!(out_d.contains("Permission denied"));
    }

    #[test]
    fn full_256kib_tables_and_code_renders_cleanly_at_100_cols() {
        let mut raw = String::from("# Ops\n\n");
        let block = "| ColA | ColB | ColC |\n| --- | --- | --- |\n| alpha | beta | gamma |\n\n```sh\nsystemctl status nginx --no-pager\n```\n\n";
        while raw.len() < crate::wiki::MAX_WIKI_BYTES {
            raw.push_str(block);
        }
        raw.truncate(crate::wiki::MAX_WIKI_BYTES);
        let doc = Arc::new(WikiDoc::parse(&raw, false));
        let t0 = Instant::now();
        let lines = doc.full_md_lines(100);
        let dt = t0.elapsed();
        assert!(!lines.is_empty());
        // Cache hit on second call
        let lines2 = doc.full_md_lines(100);
        assert!(Arc::ptr_eq(&lines, &lines2));
        eprintln!(
            "256 KiB tables+code @100 cols: {} lines in {:?}",
            lines.len(),
            dt
        );
    }
}
