//! HDIR-539: System Info tab view (`SysInfoPane`) inside `MonitorPane`.
//!
//! Displays sectioned key-value rows + disks, supports `/` live filtering,
//! `y` quiet value copy, `r` refresh (one read at a time, dropping late answers
//! for older request ids), scrolling, and narrow terminals.

use std::sync::mpsc::{self, Receiver, TryRecvError};

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use crate::compare_view::sanitize;
use crate::i18n::t;
use crate::keymap::{Action, Context, Keymap};
use crate::ports_view::{Outcome, filter_input, no_use_for};
use crate::sysinfo_tab::{DiskStatus, Section, Source, SysInfo, SysInfoMsg};
use crate::theme::Theme;
use crate::ui::{fit_width, human_size};

/// One flattened display line in the System Info tab.
#[derive(Debug, Clone)]
enum DisplayRow {
    Header(Section),
    Item { label: String, value: String },
    Note(String),
}

pub struct SysInfoPane {
    source: Source,
    info: Option<SysInfo>,
    rows: Vec<DisplayRow>,
    /// Indices into `self.rows` that are selectable items matching `self.filter`.
    selectable: Vec<usize>,
    cursor: usize,
    top: usize,
    page: usize,
    filter: String,
    typing: bool,
    loading: bool,
    request_id: u64,
    active_rx: Option<(u64, Receiver<SysInfoMsg>)>,
    /// Disks arrived before Base in the current request.
    pending_disks: Option<DiskStatus>,
    /// Whether `Base` has arrived for the current request.
    base_received: bool,
    error: Option<String>,
    pub full: bool,
}

impl SysInfoPane {
    /// Deferred: nothing is collected until [`refresh`](Self::refresh) is called.
    pub fn new(source: Source) -> Self {
        Self {
            source,
            info: None,
            rows: Vec::new(),
            selectable: Vec::new(),
            cursor: 0,
            top: 0,
            page: 10,
            filter: String::new(),
            typing: false,
            loading: false,
            request_id: 0,
            active_rx: None,
            pending_disks: None,
            base_received: false,
            error: None,
            full: false,
        }
    }

    pub fn empty() -> Self {
        Self::new(Box::new(|| mpsc::channel().1))
    }

    /// Start a collection if one is not already running.
    pub fn refresh(&mut self) {
        if self.loading {
            return;
        }
        self.request_id = self.request_id.wrapping_add(1);
        let id = self.request_id;
        self.active_rx = Some((id, (self.source)()));
        self.pending_disks = None;
        self.base_received = false;
        self.loading = true;
    }

    /// Poll the active worker channel; returns `true` if visible state changed.
    pub fn tick(&mut self) -> bool {
        let Some((id, rx)) = self.active_rx.take() else {
            return false;
        };
        let mut changed = false;
        let mut finished = false;
        loop {
            match rx.try_recv() {
                Ok(msg) => {
                    if id != self.request_id {
                        continue;
                    }
                    changed = true;
                    match msg {
                        SysInfoMsg::Base(Ok(mut info)) => {
                            if let Some(disks) = self.pending_disks.take() {
                                info.disks = disks;
                            }
                            let done_now = !matches!(info.disks, DiskStatus::Loading);
                            self.info = Some(info);
                            self.error = None;
                            self.base_received = true;
                            self.rebuild_rows();
                            if done_now {
                                finished = true;
                            }
                        }
                        SysInfoMsg::Base(Err(why)) => {
                            self.error = Some(why);
                            self.base_received = true;
                            finished = true;
                        }
                        SysInfoMsg::Disks(status) => {
                            if self.base_received {
                                if let Some(info) = self.info.as_mut() {
                                    info.disks = status;
                                    self.rebuild_rows();
                                }
                                finished = true;
                            } else {
                                self.pending_disks = Some(status);
                            }
                        }
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    if self.info.is_none() && self.error.is_none() {
                        self.error =
                            Some(t("수집이 중단됨", "collection was interrupted").to_string());
                        changed = true;
                    }
                    finished = true;
                    break;
                }
            }
        }
        if finished {
            self.loading = false;
        } else {
            self.active_rx = Some((id, rx));
        }
        changed
    }

    pub fn typing(&self) -> bool {
        self.typing
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    pub fn loading(&self) -> bool {
        self.loading
    }

    pub fn summary(&self) -> String {
        if self.loading && self.info.is_none() {
            return t("불러오는 중…", "Loading…").to_string();
        }
        if let Some(err) = &self.error {
            return err.clone();
        }
        let n = self.selectable.len();
        if self.filter.is_empty() {
            crate::tr!("{n}개 항목", "{n} items")
        } else {
            crate::tr!("{n}개 일치", "{n} matching")
        }
    }

    fn selected_value(&self) -> Option<&str> {
        let row_idx = *self.selectable.get(self.cursor)?;
        match self.rows.get(row_idx)? {
            DisplayRow::Item { value, .. } => Some(value.as_str()),
            _ => None,
        }
    }

    fn rebuild_rows(&mut self) {
        self.rows.clear();
        self.selectable.clear();
        let Some(info) = &self.info else {
            self.cursor = 0;
            self.top = 0;
            return;
        };
        let q = self.filter.to_lowercase();
        let matches = |label: &str, value: &str| {
            q.is_empty() || label.to_lowercase().contains(&q) || value.to_lowercase().contains(&q)
        };

        for section in [
            Section::HostOs,
            Section::Cpu,
            Section::Memory,
            Section::Disks,
            Section::Runtime,
        ] {
            let mut section_items: Vec<DisplayRow> = Vec::new();
            if section == Section::Disks {
                match &info.disks {
                    DiskStatus::Loading => {
                        if q.is_empty() {
                            section_items.push(DisplayRow::Note(
                                t("디스크 읽는 중…", "Reading disks…").to_string(),
                            ));
                        }
                    }
                    DiskStatus::TimedOut => {
                        if q.is_empty() {
                            section_items.push(DisplayRow::Note(
                                t(
                                    "디스크 응답 없음 (네트워크 드라이브 지연)",
                                    "No answer from disks (slow/dead drive)",
                                )
                                .to_string(),
                            ));
                        }
                    }
                    DiskStatus::Ready(disks) if disks.is_empty() => {
                        if q.is_empty() {
                            section_items
                                .push(DisplayRow::Note(t("알 수 없음", "not known").to_string()));
                        }
                    }
                    DiskStatus::Ready(disks) => {
                        for d in disks {
                            let pct = (d.used as u128 * 100)
                                .checked_div(d.total as u128)
                                .unwrap_or(0);
                            let val = format!(
                                "{} / {} ({pct}%)  {}",
                                human_size(d.used),
                                human_size(d.total),
                                d.source
                            );
                            if matches(&d.mount, &val) {
                                section_items.push(DisplayRow::Item {
                                    label: d.mount.clone(),
                                    value: val,
                                });
                            }
                        }
                    }
                }
            } else {
                for r in info.rows.iter().filter(|r| r.section == section) {
                    let label = r.label().to_string();
                    if matches(&label, &r.value) {
                        section_items.push(DisplayRow::Item {
                            label,
                            value: r.value.clone(),
                        });
                    }
                }
            }
            if !section_items.is_empty() {
                self.rows.push(DisplayRow::Header(section));
                for item in section_items {
                    let idx = self.rows.len();
                    if matches!(item, DisplayRow::Item { .. }) {
                        self.selectable.push(idx);
                    }
                    self.rows.push(item);
                }
            }
        }
        for note in &info.notes {
            self.rows.push(DisplayRow::Note(note.clone()));
        }
        if self.selectable.is_empty() {
            self.cursor = 0;
        } else {
            self.cursor = self.cursor.min(self.selectable.len() - 1);
        }
        self.top = self.top.min(self.rows.len().saturating_sub(1));
    }

    pub fn key(&mut self, key: KeyEvent, km: &Keymap) -> Outcome {
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if self.typing {
            if let Some(changed) = filter_input(&mut self.typing, &self.filter, &key, plain) {
                if let Some(next) = changed {
                    self.filter = next;
                    self.cursor = 0;
                    self.top = 0;
                    self.rebuild_rows();
                }
                return Outcome::None;
            }
        } else if plain {
            match key.code {
                KeyCode::Char('/') => {
                    self.typing = true;
                    return Outcome::None;
                }
                KeyCode::Char('r') => {
                    self.refresh();
                    return Outcome::None;
                }
                KeyCode::Char('y') => {
                    if let Some(val) = self.selected_value() {
                        return Outcome::CopyQuiet(val.to_string());
                    }
                    return Outcome::None;
                }
                KeyCode::Esc if key.modifiers.is_empty() => return self.back(),
                _ => {}
            }
        }
        let action = km.lookup(Context::Panel, &key);
        if let Some(no) = no_use_for(&key, action) {
            return no;
        }
        match action {
            Some(Action::CursorDown) => self.move_cursor(1),
            Some(Action::CursorUp) => self.move_cursor(-1),
            Some(Action::PageDown) => self.move_cursor(self.page.max(1) as isize),
            Some(Action::PageUp) => self.move_cursor(-(self.page.max(1) as isize)),
            Some(Action::Home) => {
                self.cursor = 0;
                self.top = 0;
            }
            Some(Action::End) => {
                if !self.selectable.is_empty() {
                    self.cursor = self.selectable.len() - 1;
                }
            }
            Some(Action::Quit | Action::Monitor) => return Outcome::Close,
            Some(Action::Cancel) => return self.back(),
            _ => {}
        }
        Outcome::None
    }

    /// Esc: clear the active filter first, then close the monitor.
    fn back(&mut self) -> Outcome {
        if self.filter.is_empty() {
            return Outcome::Close;
        }
        self.filter.clear();
        self.cursor = 0;
        self.top = 0;
        self.rebuild_rows();
        Outcome::None
    }

    pub fn scroll(&mut self, delta: isize) {
        self.move_cursor(delta);
    }

    fn move_cursor(&mut self, delta: isize) {
        let len = self.selectable.len();
        if len == 0 {
            return;
        }
        let next = (self.cursor as isize + delta).clamp(0, (len - 1) as isize) as usize;
        self.cursor = next;
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) {
        render_inner(frame, area, self, theme, "");
    }
}

/// Summary text for the monitor title bar.
pub fn summary(pane: &SysInfoPane) -> String {
    pane.summary()
}

/// Render the System Info tab inside `MonitorPane`'s bordered inner area,
/// matching `netinfo_view::render_inner` (body + footer hint/filter bar).
pub fn render_inner(
    frame: &mut Frame,
    inner: Rect,
    pane: &mut SysInfoPane,
    theme: &Theme,
    hint: &str,
) {
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let w = usize::from(inner.width);
    let base = Style::default().fg(theme.fg).bg(theme.preview_bg);
    let bar = Style::default().fg(theme.status_fg).bg(theme.status_bg);
    let body_h = usize::from(inner.height).saturating_sub(1);
    pane.page = body_h.max(1);

    let mut lines: Vec<Line> = if let Some(err) = &pane.error
        && pane.info.is_none()
    {
        vec![Line::styled(
            fit_width(&format!(" {}", sanitize(err)), w),
            base.fg(theme.error),
        )]
    } else if pane.rows.is_empty() {
        let msg = if pane.loading {
            t("시스템 정보를 불러오는 중…", "Loading system information…")
        } else if !pane.filter.is_empty() {
            t("일치하는 항목 없음", "No matching items")
        } else {
            t("표시할 정보 없음", "No information available")
        };
        vec![Line::styled(
            fit_width(&format!(" {msg}"), w),
            base.fg(theme.hidden),
        )]
    } else {
        let selected_row = pane.selectable.get(pane.cursor).copied();
        if let Some(sel) = selected_row
            && body_h > 0
        {
            if sel < pane.top {
                pane.top = sel;
            } else if sel >= pane.top + body_h {
                pane.top = sel + 1 - body_h;
            }
        }
        let label_w = (w / 3).clamp(8, 18).min(w.saturating_sub(2));
        let header_style = base.fg(theme.dir).add_modifier(Modifier::BOLD);
        let key_style = base.fg(theme.hidden);
        let cursor_style = Style::default()
            .fg(theme.cursor_fg)
            .bg(theme.cursor_bg)
            .add_modifier(Modifier::BOLD);

        pane.rows
            .iter()
            .enumerate()
            .skip(pane.top)
            .take(body_h)
            .map(|(idx, row)| match row {
                DisplayRow::Header(sec) => {
                    let title = format!(" {} ", sec.title());
                    Line::styled(fit_width(&title, w), header_style)
                }
                DisplayRow::Note(text) => {
                    Line::styled(fit_width(&format!("  {text}"), w), base.fg(theme.hidden))
                }
                DisplayRow::Item { label, value } => {
                    let is_cur = selected_row == Some(idx);
                    if w <= label_w + 3 {
                        let text = format!(" {label}: {value}");
                        return Line::styled(
                            fit_width(&text, w),
                            if is_cur { cursor_style } else { base },
                        );
                    }
                    let l_cell = fit_width(&format!("  {label}"), label_w);
                    let rem = w.saturating_sub(l_cell.width() + 1);
                    let v_cell = fit_width(value, rem);
                    if is_cur {
                        let full = format!("{l_cell} {v_cell}");
                        Line::styled(fit_width(&full, w), cursor_style)
                    } else {
                        Line::from(vec![
                            Span::styled(l_cell, key_style),
                            Span::styled(" ", base),
                            Span::styled(v_cell, base),
                        ])
                    }
                }
            })
            .collect()
    };

    lines.truncate(body_h);
    while lines.len() < body_h {
        lines.push(Line::styled(" ".repeat(w), base));
    }
    let foot = if pane.typing {
        crate::ui::typing_foot(
            " /",
            &sanitize(&pane.filter),
            t(" · Enter 확인 · Esc 지우기", " · Enter ok · Esc clear"),
            w,
        )
    } else if !pane.filter.is_empty() {
        format!(" /{} · {hint}", sanitize(&pane.filter))
    } else {
        format!(" {hint}")
    };
    lines.push(Line::styled(fit_width(&foot, w), bar));
    lines.truncate(usize::from(inner.height));
    frame.render_widget(Paragraph::new(lines), inner);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sysinfo_tab::{DiskEntry, SysInfoRow};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn sample_info() -> SysInfo {
        SysInfo {
            rows: vec![
                SysInfoRow::new(Section::HostOs, "호스트명", "Hostname", "srv-demo"),
                SysInfoRow::new(Section::HostOs, "운영체제", "OS", "ExampleOS 24"),
                SysInfoRow::new(Section::Cpu, "모델", "Model", "TestCPU 8-Core"),
                SysInfoRow::new(Section::Runtime, "사용자", "User", "tester"),
            ],
            disks: DiskStatus::Ready(vec![DiskEntry {
                mount: "/".into(),
                source: "/dev/vda1".into(),
                used: 10 * 1024 * 1024 * 1024,
                total: 50 * 1024 * 1024 * 1024,
            }]),
            notes: Vec::new(),
        }
    }

    #[test]
    fn refresh_is_single_flight_and_y_returns_copy_quiet() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls2 = Arc::clone(&calls);
        let tx = Arc::new(std::sync::Mutex::new(Vec::new()));
        let txs = Arc::clone(&tx);
        let mut pane = SysInfoPane::new(Box::new(move || {
            calls2.fetch_add(1, Ordering::SeqCst);
            let (s, r) = mpsc::channel();
            txs.lock().unwrap().push(s);
            r
        }));

        pane.refresh();
        pane.refresh(); // second refresh while loading must be ignored
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        tx.lock().unwrap()[0]
            .send(SysInfoMsg::Base(Ok(sample_info())))
            .unwrap();
        assert!(pane.tick());
        assert!(!pane.loading());

        let km = Keymap::default();
        let out = pane.key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE), &km);
        assert_eq!(out, Outcome::CopyQuiet("srv-demo".into()));
    }

    #[test]
    fn filter_narrows_rows_and_esc_clears_filter() {
        let mut pane = SysInfoPane::new(Box::new(|| {
            let (tx, rx) = mpsc::channel();
            let _ = tx.send(SysInfoMsg::Base(Ok(sample_info())));
            rx
        }));
        pane.refresh();
        pane.tick();

        let km = Keymap::default();
        pane.key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE), &km);
        for c in "testcpu".chars() {
            pane.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE), &km);
        }
        pane.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &km);
        assert_eq!(pane.selectable.len(), 1);
        assert_eq!(pane.selected_value(), Some("TestCPU 8-Core"));

        pane.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &km);
        assert!(pane.filter().is_empty());
        assert!(pane.selectable.len() >= 4);
    }

    #[test]
    fn draw_handles_very_narrow_and_zero_areas_without_panic() {
        let mut pane = SysInfoPane::new(Box::new(|| {
            let (tx, rx) = mpsc::channel();
            let _ = tx.send(SysInfoMsg::Base(Ok(sample_info())));
            rx
        }));
        pane.refresh();
        pane.tick();
        let theme = crate::theme::builtin("mdir").unwrap();
        for (w, h) in [(1, 1), (8, 5), (20, 10), (80, 24)] {
            let backend = TestBackend::new(w, h);
            let mut term = Terminal::new(backend).unwrap();
            term.draw(|f| pane.draw(f, Rect::new(0, 0, w, h), &theme))
                .unwrap();
        }
    }

    #[test]
    fn disks_arriving_before_base_are_preserved_when_base_arrives() {
        let (tx, rx) = mpsc::channel();
        let mut rx_opt = Some(rx);
        let mut pane = SysInfoPane::new(Box::new(move || {
            rx_opt.take().unwrap_or_else(|| mpsc::channel().1)
        }));
        pane.refresh();
        tx.send(SysInfoMsg::Disks(DiskStatus::Ready(vec![DiskEntry {
            mount: "/data".into(),
            source: "/dev/vdb1".into(),
            used: 1 << 30,
            total: 10 << 30,
        }])))
        .unwrap();
        assert!(pane.tick());
        assert!(pane.loading(), "still waiting for Base");

        let mut base = sample_info();
        base.disks = DiskStatus::Loading;
        tx.send(SysInfoMsg::Base(Ok(base))).unwrap();
        assert!(pane.tick());
        assert!(!pane.loading());
        let info = pane.info.as_ref().unwrap();
        match &info.disks {
            DiskStatus::Ready(d) => assert_eq!(d[0].mount, "/data"),
            other => panic!("expected Ready disks, got {other:?}"),
        }
    }
}
