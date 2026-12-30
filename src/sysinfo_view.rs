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
use crate::sysinfo_tab::{DiskStatus, Section, Source, SysInfo, SysInfoMsg, clean_value};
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

    /// The collection that runs is not waited for any more; the next
    /// [`refresh`](Self::refresh) starts another.
    pub fn forget(&mut self) {
        self.active_rx = None;
        self.loading = false;
    }

    /// The clock of the machine at `now` (unix seconds here); `true` if what
    /// is shown changed.
    pub fn run_clock(&mut self, now: i64) -> bool {
        let Some(info) = &mut self.info else {
            return false;
        };
        let text = info.clock.and_then(|c| c.text(now));
        let row = info.rows.iter_mut().find(|r| r.is_clock());
        let (Some(text), Some(row)) = (text, row) else {
            return false;
        };
        if row.value == text {
            return false;
        }
        row.value.clone_from(&text);
        let name = row.label();
        for shown in &mut self.rows {
            if let DisplayRow::Item { label, value } = shown
                && label == name
            {
                *value = text;
                return true;
            }
        }
        false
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
                            self.error = Some(clean_value(&why));
                            self.base_received = true;
                            if let Some(disks) = self.pending_disks.take()
                                && let Some(info) = self.info.as_mut()
                            {
                                info.disks = disks;
                                self.rebuild_rows();
                            }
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
                    DiskStatus::Failed(why) => {
                        if q.is_empty() {
                            section_items.push(DisplayRow::Note(crate::tr!(
                                "디스크 읽기 실패: {why}",
                                "Disk read failed: {why}"
                            )));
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
                            let val = if d.fs_type.is_empty() {
                                format!(
                                    "{} / {} ({pct}%)  {}",
                                    human_size(d.used),
                                    human_size(d.total),
                                    d.source
                                )
                            } else {
                                format!(
                                    "{} / {} ({pct}%)  {}  {}",
                                    human_size(d.used),
                                    human_size(d.total),
                                    d.fs_type,
                                    d.source
                                )
                            };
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
                    if self.loading {
                        return Outcome::Notice(t("이미 불러오는 중…", "Already loading…").into());
                    }
                    self.refresh();
                    return Outcome::None;
                }
                KeyCode::Char('y') => {
                    return match self.selected_value() {
                        Some(val) => Outcome::CopyQuiet(val.to_string()),
                        None => Outcome::Notice(t("복사할 값이 없음", "Nothing to copy").into()),
                    };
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
        let mut stale_prefix: Vec<Line> = Vec::new();
        if let Some(err) = &pane.error {
            stale_prefix.push(Line::styled(
                fit_width(
                    &format!(" ! {} · {err}", t("앞에 읽은 값", "Previous data")),
                    w,
                ),
                base.fg(theme.error),
            ));
        }
        let list_h = body_h.saturating_sub(stale_prefix.len());
        let selected_row = pane.selectable.get(pane.cursor).copied();
        if let Some(sel) = selected_row
            && list_h > 0
        {
            if sel < pane.top {
                pane.top = sel;
            } else if sel >= pane.top + list_h {
                pane.top = sel + 1 - list_h;
            }
        }
        let label_w = (w / 3).clamp(8, 18).min(w.saturating_sub(2));
        let header_style = base.fg(theme.dir).add_modifier(Modifier::BOLD);
        let key_style = base.fg(theme.hidden);
        let cursor_style = Style::default()
            .fg(theme.cursor_fg)
            .bg(theme.cursor_bg)
            .add_modifier(Modifier::BOLD);

        stale_prefix.extend(
            pane.rows
                .iter()
                .enumerate()
                .skip(pane.top)
                .take(list_h)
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
                }),
        );
        stale_prefix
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
    use crate::sysinfo_tab::{DiskEntry, MachineClock, SysInfoRow};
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
                fs_type: "ext4".into(),
                used: 10 * 1024 * 1024 * 1024,
                total: 50 * 1024 * 1024 * 1024,
            }]),
            clock: None,
            notes: Vec::new(),
        }
    }

    /// HDIR-551: the time goes on without the rest being read again.
    #[test]
    fn the_clock_runs_while_the_tab_is_looked_at() {
        let mut info = sample_info();
        info.rows.insert(
            2,
            SysInfoRow::new(Section::HostOs, "시스템 시간", "System time", "old"),
        );
        let now = 1_700_000_000;
        info.clock = MachineClock::of_server("2026-12-30T23:59:58", now);
        let mut pane = SysInfoPane::new(Box::new(move || {
            let (s, r) = mpsc::channel();
            s.send(SysInfoMsg::Base(Ok(info.clone()))).unwrap();
            r
        }));
        assert!(!pane.run_clock(now), "nothing was read yet");
        pane.refresh();
        assert!(pane.tick());
        assert!(pane.run_clock(now + 1));
        assert!(!pane.run_clock(now + 1), "the same second is drawn once");
        assert!(render_text(&mut pane, 60, 20).contains("2026-12-30 23:59:59"));
        assert!(pane.run_clock(now + 2));
        // `y` copies what is shown
        let km = Keymap::preset("mdir").unwrap();
        let mut press = |code| pane.key(KeyEvent::new(code, KeyModifiers::NONE), &km);
        press(KeyCode::Down);
        press(KeyCode::Down);
        let Outcome::CopyQuiet(text) = press(KeyCode::Char('y')) else {
            panic!("nothing copied");
        };
        assert!(text.starts_with("2026-12-31 00:00:00"), "{text}");
        // filtered away, it wakes nobody
        for c in ['/', 'E', 'x', 'a', 'm'] {
            pane.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE), &km);
        }
        assert!(!pane.run_clock(now + 3));
        pane.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &km);
        assert!(render_text(&mut pane, 60, 20).contains("2026-12-31 00:00:01"));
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
            fs_type: "xfs".into(),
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
            DiskStatus::Ready(d) => {
                assert_eq!(d[0].mount, "/data");
                assert_eq!(d[0].fs_type, "xfs");
            }
            other => panic!("expected Ready disks, got {other:?}"),
        }
    }

    fn render_text(pane: &mut SysInfoPane, w: u16, h: u16) -> String {
        let theme = crate::theme::builtin("mdir").unwrap();
        let backend = TestBackend::new(w, h);
        let mut term = Terminal::new(backend).unwrap();
        term.draw(|f| pane.draw(f, Rect::new(0, 0, w, h), &theme))
            .unwrap();
        let buf = term.backend().buffer();
        (0..h)
            .map(|y| {
                let mut line = String::new();
                let mut skip = 0usize;
                for x in 0..w {
                    if skip > 0 {
                        skip -= 1;
                        continue;
                    }
                    let s = buf[(x, y)].symbol();
                    skip = s.width().saturating_sub(1);
                    line.push_str(s);
                }
                line
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn error_is_sanitized_and_stale_banner_shows_on_failed_refresh() {
        let step = Arc::new(AtomicUsize::new(0));
        let step2 = Arc::clone(&step);
        let mut pane = SysInfoPane::new(Box::new(move || {
            let (tx, rx) = mpsc::channel();
            if step2.fetch_add(1, Ordering::SeqCst) == 0 {
                let _ = tx.send(SysInfoMsg::Base(Ok(sample_info())));
            } else {
                let _ = tx.send(SysInfoMsg::Base(Err("ssh \x1b[31m\u{202e}failed".into())));
            }
            rx
        }));
        pane.refresh();
        pane.tick();
        pane.refresh();
        pane.tick();

        let sum = pane.summary();
        assert!(!sum.contains('\x1b') && !sum.contains('\u{202e}'), "{sum}");
        let drawn = render_text(&mut pane, 80, 14);
        assert!(
            drawn.contains("앞에 읽은 값") || drawn.contains("Previous data"),
            "{drawn}"
        );
        assert!(drawn.contains("srv-demo"), "old rows stay visible: {drawn}");
    }

    #[test]
    fn timed_out_disks_notes_and_notices_for_busy_r_and_empty_y() {
        let km = Keymap::default();
        let mut empty = SysInfoPane::empty();
        // y on empty pane returns Notice
        assert!(matches!(
            empty.key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE), &km),
            Outcome::Notice(_)
        ));
        // r while loading returns Notice
        empty.refresh();
        assert!(matches!(
            empty.key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE), &km),
            Outcome::Notice(_)
        ));

        let mut pane = SysInfoPane::new(Box::new(|| {
            let (tx, rx) = mpsc::channel();
            let mut info = sample_info();
            info.disks = DiskStatus::TimedOut;
            info.notes.push("출력 일부가 잘림".into());
            let _ = tx.send(SysInfoMsg::Base(Ok(info)));
            rx
        }));
        pane.refresh();
        pane.tick();
        let drawn = render_text(&mut pane, 80, 18);
        assert!(
            drawn.contains("디스크 응답 없음") || drawn.contains("No answer from disks"),
            "{drawn}"
        );
        assert!(drawn.contains("출력 일부가 잘림"), "{drawn}");
    }

    #[test]
    fn disk_failed_shows_reason_and_arrived_disks_are_kept_when_base_fails() {
        let step = Arc::new(AtomicUsize::new(0));
        let step2 = Arc::clone(&step);
        let mut pane = SysInfoPane::new(Box::new(move || {
            let (tx, rx) = mpsc::channel();
            if step2.fetch_add(1, Ordering::SeqCst) == 0 {
                let _ = tx.send(SysInfoMsg::Base(Ok(sample_info())));
            } else {
                // Disks arrive first (with an SSH error), then Base fails.
                let _ = tx.send(SysInfoMsg::Disks(DiskStatus::Failed(
                    "ssh connection refused".into(),
                )));
                let _ = tx.send(SysInfoMsg::Base(Err("ssh base failed".into())));
            }
            rx
        }));
        pane.refresh();
        pane.tick();
        pane.refresh();
        pane.tick();

        let drawn = render_text(&mut pane, 80, 18);
        assert!(drawn.contains("ssh connection refused"), "{drawn}");
        assert!(
            !drawn.contains("네트워크 드라이브 지연") && !drawn.contains("slow/dead drive"),
            "SSH error must not be labeled as slow/dead drive: {drawn}"
        );
    }
}
