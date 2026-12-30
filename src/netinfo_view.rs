//! The network tab of the monitor (HDIR-394): the interfaces
//! [`crate::netinfo`] collected on a worker, the filter, the cursor, the box
//! that copies a value, and their drawing.
//!
//! The names (and a zone) come from the machine asked: they are sanitized
//! before drawing. The values that can be copied are written by hdir from
//! parsed addresses.

use crate::spots;
use std::sync::mpsc::{self, Receiver, TryRecvError};

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::compare_view::sanitize;
use crate::i18n::t;
use crate::keymap::{Action, Context, Keymap};
use crate::monitor::NetSnap;
use crate::netinfo::{Addr, Collected, Iface, Info, Kind, Source};
use crate::ports_view::{Outcome, filter_input};
use crate::theme::Theme;
use crate::ui::{fit_width, human_size};

/// The most rows the details under the list take.
const DETAIL_ROWS: usize = 6;
/// The address column is at least this wide before others are hidden.
const ADDR_MIN: usize = 18;
const KIND_W: usize = 8;
const RATE_W: usize = 11;

/// The values of one interface, one of which Enter copies. They stay as they
/// were when it opened, whatever is collected meanwhile.
struct Values {
    name: String,
    items: Vec<(&'static str, String)>,
    cursor: usize,
    top: usize,
}

pub struct NetPane {
    source: Source,
    info: Info,
    /// What the filter looks through, one for each interface: made once, as a
    /// server may have thousands of addresses and each key asks again.
    texts: Vec<String>,
    /// Indexes into `info.ifaces` that pass the filter.
    order: Vec<usize>,
    cursor: usize,
    top: usize,
    /// Rows the last drawing showed (what PageUp / PageDown move by).
    page: usize,
    filter: String,
    typing: bool,
    loading: bool,
    rx: Option<Receiver<Collected>>,
    /// Why the newest collection failed; the list is the one before it.
    error: Option<String>,
    values: Option<Values>,
    /// Full screen asked for (kept by the monitor).
    pub full: bool,
}

impl NetPane {
    /// Nothing is collected until [`refresh`](Self::refresh) asks.
    pub fn new(source: Source) -> Self {
        Self {
            source,
            info: Info::default(),
            texts: Vec::new(),
            order: Vec::new(),
            cursor: 0,
            top: 0,
            page: 10,
            filter: String::new(),
            typing: false,
            loading: false,
            rx: None,
            error: None,
            values: None,
            full: false,
        }
    }

    /// A pane with nothing behind it.
    pub fn empty() -> Self {
        Self::new(Box::new(|| mpsc::channel().1))
    }

    /// Collect again; the list stays on screen until the new one arrives.
    pub fn refresh(&mut self) {
        // one collection at a time: a hung one must not be followed by more
        if self.loading {
            return;
        }
        self.rx = Some((self.source)());
        self.loading = true;
    }

    /// The collection that runs is not waited for any more; the next
    /// [`refresh`](Self::refresh) starts another.
    pub fn forget(&mut self) {
        self.rx = None;
        self.loading = false;
    }

    /// Take what the worker sent; true when something visible changed.
    pub fn tick(&mut self) -> bool {
        let Some(rx) = &self.rx else { return false };
        let got = match rx.try_recv() {
            Ok(got) => got,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => {
                Err(t("수집이 중단됨", "collection was interrupted").into())
            }
        };
        self.rx = None;
        self.loading = false;
        match got {
            Ok(info) => {
                let keep = self.selected().map(|i| i.name.clone());
                self.info = info;
                self.texts = self.info.ifaces.iter().map(search_text).collect();
                self.error = None;
                self.apply_filter(keep);
            }
            Err(why) => self.error = Some(why),
        }
        true
    }

    pub fn typing(&self) -> bool {
        self.typing
    }

    pub fn box_open(&self) -> bool {
        self.values.is_some()
    }

    pub fn close_box(&mut self) {
        self.values = None;
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    pub fn loading(&self) -> bool {
        self.loading
    }

    pub fn selected(&self) -> Option<&Iface> {
        self.order.get(self.cursor).map(|&i| &self.info.ifaces[i])
    }

    /// The interfaces that pass the filter, in order.
    pub fn shown(&self) -> Vec<&Iface> {
        self.order.iter().map(|&i| &self.info.ifaces[i]).collect()
    }

    /// Rebuild `order`; the cursor stays on `keep` when that still shows.
    fn apply_filter(&mut self, keep: Option<String>) {
        let needle = self.filter.to_lowercase();
        self.order = (0..self.info.ifaces.len())
            .filter(|&i| self.texts[i].contains(&needle))
            .collect();
        self.cursor = keep
            .and_then(|k| {
                self.order
                    .iter()
                    .position(|&i| self.info.ifaces[i].name == k)
            })
            .unwrap_or(self.cursor)
            .min(self.order.len().saturating_sub(1));
    }

    fn set_filter(&mut self, f: String) {
        let keep = self.selected().map(|i| i.name.clone());
        self.filter = f;
        self.apply_filter(keep);
    }

    fn move_by(&mut self, d: isize) {
        let last = self.order.len().saturating_sub(1);
        self.cursor = self.cursor.saturating_add_signed(d).min(last);
    }

    /// The values of the selected interface.
    fn open_box(&mut self) {
        let Some(iface) = self.selected() else { return };
        let mut items: Vec<(&'static str, String)> = Vec::new();
        items.extend(iface.v4.iter().map(|a| ("IPv4", a.ip.to_string())));
        items.extend(iface.v6.iter().map(|a| ("IPv6", a.ip.to_string())));
        items.extend(iface.mac.iter().map(|m| ("MAC", m.clone())));
        items.extend(
            gateways_of(&self.info, &iface.name).map(|a| (t("게이트웨이", "gateway"), a.zoned())),
        );
        items.extend(self.info.dns.iter().map(|a| ("DNS", a.zoned())));
        if !items.is_empty() {
            self.values = Some(Values {
                name: iface.name.clone(),
                items,
                cursor: 0,
                top: 0,
            });
        }
    }

    pub fn key(&mut self, key: KeyEvent, km: &Keymap) -> Outcome {
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if self.values.is_some() {
            return self.box_key(&key, km);
        }
        if self.typing
            && let Some(next) = filter_input(&mut self.typing, &self.filter, &key, plain)
        {
            if let Some(f) = next {
                self.set_filter(f);
            }
            return Outcome::None;
        }
        if !self.typing && plain && key.modifiers.is_empty() {
            match key.code {
                KeyCode::Char('/') => {
                    self.typing = true;
                    return Outcome::None;
                }
                KeyCode::Char('r') => {
                    self.refresh();
                    return Outcome::None;
                }
                KeyCode::Esc => return self.back(),
                _ => {}
            }
        }
        let action = km.lookup(Context::Panel, &key);
        if !self.typing
            && let Some(no) = crate::ports_view::no_use_for(&key, action)
        {
            return no;
        }
        match action {
            Some(Action::CursorUp) => self.move_by(-1),
            Some(Action::CursorDown) => self.move_by(1),
            Some(Action::PageUp) => self.move_by(-(self.page.max(1) as isize)),
            Some(Action::PageDown) => self.move_by(self.page.max(1) as isize),
            Some(Action::Home) => self.cursor = 0,
            Some(Action::End) => self.cursor = self.order.len().saturating_sub(1),
            Some(Action::Enter) => self.open_box(),
            Some(Action::Quit | Action::Monitor) => return Outcome::Close,
            Some(Action::Cancel) => return self.back(),
            _ => {}
        }
        Outcome::None
    }

    /// Esc: the filter first, then the window.
    fn back(&mut self) -> Outcome {
        if self.filter.is_empty() {
            return Outcome::Close;
        }
        self.set_filter(String::new());
        Outcome::None
    }

    fn box_key(&mut self, key: &KeyEvent, km: &Keymap) -> Outcome {
        let Some(values) = self.values.as_mut() else {
            return Outcome::None;
        };
        let last = values.items.len().saturating_sub(1);
        let page = self.page.max(1);
        if key.code == KeyCode::Esc && key.modifiers.is_empty() {
            self.values = None;
            return Outcome::None;
        }
        match km.lookup(Context::Panel, key) {
            Some(Action::CursorUp) => values.cursor = values.cursor.saturating_sub(1),
            Some(Action::CursorDown) => values.cursor = (values.cursor + 1).min(last),
            Some(Action::PageUp) => values.cursor = values.cursor.saturating_sub(page),
            Some(Action::PageDown) => values.cursor = (values.cursor + page).min(last),
            Some(Action::Home) => values.cursor = 0,
            Some(Action::End) => values.cursor = last,
            Some(Action::Enter) => {
                let value = values.items.get(values.cursor).map(|i| i.1.clone());
                self.values = None;
                return value.map_or(Outcome::None, Outcome::Copy);
            }
            Some(Action::Cancel) => self.values = None,
            Some(Action::Quit | Action::Monitor) => return Outcome::Close,
            _ => {}
        }
        Outcome::None
    }
}

fn gateways_of<'a>(info: &'a Info, name: &'a str) -> impl Iterator<Item = &'a Addr> {
    info.gateways
        .iter()
        .filter(move |g| g.iface == name)
        .filter_map(|g| g.addr.as_ref())
}

fn kind_text(kind: Kind) -> &'static str {
    match kind {
        Kind::Ethernet => t("이더넷", "Ethernet"),
        Kind::Wifi => "Wi-Fi",
        Kind::Loopback => t("루프백", "Loopback"),
        Kind::Tunnel => t("터널", "Tunnel"),
        Kind::Bridge => t("브리지", "Bridge"),
        Kind::Virtual => t("가상", "Virtual"),
        Kind::Other => t("기타", "Other"),
    }
}

/// What an interface is found by: its name, its type and its addresses, in
/// lowercase and a line each, so that nothing is found across two of them.
fn search_text(iface: &Iface) -> String {
    let mut s = format!("{}\n{}", iface.name, kind_text(iface.kind)).to_lowercase();
    for a in iface.addrs() {
        s.push('\n');
        s += &a.cidr();
    }
    s
}

/// The count, the filter and the state, for a title.
pub fn summary(p: &NetPane) -> String {
    let mut s = if p.filter.is_empty() {
        p.info.ifaces.len().to_string()
    } else {
        format!(
            "{}/{} · /{}",
            p.order.len(),
            p.info.ifaces.len(),
            sanitize(&p.filter)
        )
    };
    if p.loading {
        s += &format!(" · {}", t("수집 중", "collecting"));
    }
    s
}

/// Which columns a row has, and how wide.
struct Cols {
    name: usize,
    kind: bool,
    addr: usize,
    rx: bool,
    tx: bool,
}

/// In a narrow window the type goes first, then send, then receive.
fn columns(p: &NetPane, width: usize) -> Cols {
    let ifaces = p.order.iter().map(|&i| &p.info.ifaces[i]);
    let name = ifaces
        .clone()
        .map(|i| sanitize(&i.name).width())
        .max()
        .unwrap_or(0)
        .clamp(6, 20);
    let longest = ifaces
        .filter_map(|i| i.main_addr())
        .map(|a| a.cidr().width())
        .max()
        .unwrap_or(0)
        .max(ADDR_MIN);
    let (mut kind, mut rx, mut tx) = (true, true, true);
    let fixed = |kind: bool, rx: bool, tx: bool| {
        // marker, state, the blank after them and the one before the address
        4 + name
            + usize::from(kind) * (KIND_W + 1)
            + usize::from(rx) * (RATE_W + 1)
            + usize::from(tx) * (RATE_W + 1)
    };
    if fixed(kind, rx, tx) + ADDR_MIN > width {
        kind = false;
    }
    if fixed(kind, rx, tx) + ADDR_MIN > width {
        tx = false;
    }
    if fixed(kind, rx, tx) + ADDR_MIN > width {
        rx = false;
    }
    Cols {
        name,
        kind,
        addr: width.saturating_sub(fixed(kind, rx, tx)).min(longest),
        rx,
        tx,
    }
}

/// One row of the list: the cells are name, type, address, receive, send.
fn line_of(lead: &str, cells: [&str; 5], c: &Cols, width: usize) -> String {
    let [name, kind, addr, rx, tx] = cells;
    let mut s = format!("{lead} {}", fit_width(name, c.name));
    if c.kind {
        s += &format!(" {}", fit_width(kind, KIND_W));
    }
    s += &format!(" {}", fit_width(addr, c.addr));
    if c.rx {
        s += &format!(" {}", fit_width(rx, RATE_W));
    }
    if c.tx {
        s += &format!(" {}", fit_width(tx, RATE_W));
    }
    fit_width(&s, width)
}

fn row_text(
    iface: &Iface,
    selected: bool,
    rates: Option<&[NetSnap]>,
    c: &Cols,
    width: usize,
) -> String {
    // the sample of the same name (netstat marks one that is off with `*`)
    let rate = rates.and_then(|r| {
        r.iter()
            .find(|n| n.name.trim_end_matches('*') == iface.name)
    });
    let text = |v: Option<u64>| v.map_or("-".to_string(), |v| format!("{}/s", human_size(v)));
    let lead = format!(
        "{}{}",
        if selected { "▸" } else { " " },
        if iface.up { "●" } else { "○" }
    );
    line_of(
        &lead,
        [
            &sanitize(&iface.name),
            kind_text(iface.kind),
            &iface.main_addr().map_or("-".to_string(), Addr::cidr),
            &text(rate.map(|r| r.rx)),
            &text(rate.map(|r| r.tx)),
        ],
        c,
        width,
    )
}

fn head_text(info: &Info) -> String {
    let gateway = info
        .gateways
        .first()
        .map_or("-".to_string(), |g| match &g.addr {
            Some(a) => format!("{} ({})", a.zoned(), sanitize(&g.iface)),
            None => sanitize(&g.iface),
        });
    let dns = if info.dns.is_empty() {
        "-".to_string()
    } else {
        info.dns
            .iter()
            .map(Addr::zoned)
            .collect::<Vec<_>>()
            .join(", ")
    };
    format!(" {} {gateway} · DNS {dns}", t("게이트웨이", "Gateway"))
}

/// `text` broken at its blanks into lines of at most `width` columns.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        match lines.last_mut() {
            Some(l) if l.width() + 1 + word.width() <= width => {
                l.push(' ');
                l.push_str(word);
            }
            _ => lines.push(word.to_string()),
        }
    }
    lines
}

fn detail_lines(info: &Info, iface: &Iface, width: usize) -> Vec<String> {
    let mut first = format!(
        "{} · {} · {}",
        sanitize(&iface.name),
        kind_text(iface.kind),
        if iface.up {
            t("켜짐", "up")
        } else {
            t("꺼짐", "down")
        }
    );
    if let Some(m) = iface.mtu {
        first += &format!(" · MTU {m}");
    }
    if let Some(m) = &iface.mac {
        first += &format!(" · MAC {m}");
    }
    let list = |label: &str, addrs: &[Addr]| {
        (!addrs.is_empty()).then(|| {
            let all: Vec<String> = addrs.iter().map(Addr::cidr).collect();
            format!("{label} {}", all.join(", "))
        })
    };
    let addresses: Vec<String> = [list("IPv4", &iface.v4), list("IPv6", &iface.v6)]
        .into_iter()
        .flatten()
        .collect();
    let gateways: Vec<String> = gateways_of(info, &iface.name).map(Addr::zoned).collect();
    let mut last = Vec::new();
    if !gateways.is_empty() {
        last.push(format!(
            "{} {}",
            t("게이트웨이", "Gateway"),
            gateways.join(", ")
        ));
    }
    if let Some(n) = iface.rx_total {
        last.push(format!("{} {}", t("받은 양", "received"), human_size(n)));
    }
    if let Some(n) = iface.tx_total {
        last.push(format!("{} {}", t("보낸 양", "sent"), human_size(n)));
    }
    let width = width.saturating_sub(1).max(1);
    let mut lines: Vec<String> = [first, addresses.join(" · "), last.join(" · ")]
        .iter()
        .flat_map(|l| wrap(l, width))
        .collect();
    if lines.len() > DETAIL_ROWS {
        // (Enter shows every value)
        lines.truncate(DETAIL_ROWS);
        lines[DETAIL_ROWS - 1] = "…".to_string();
    }
    lines.iter().map(|l| format!(" {l}")).collect()
}

/// The inside of the monitor's frame for the network tab. `rates`: those of
/// the newest sample, when it measured any.
pub fn render_inner(
    frame: &mut Frame,
    inner: Rect,
    pane: &mut NetPane,
    theme: &Theme,
    hint: &str,
    rates: Option<&[NetSnap]>,
) {
    let base = Style::default().fg(theme.fg).bg(theme.preview_bg);
    let w = usize::from(inner.width);
    let h = usize::from(inner.height);
    let mut details = pane
        .selected()
        .map(|i| detail_lines(&pane.info, i, w))
        .unwrap_or_default();
    // the header, the names of the columns and the hint; the details go
    // first when they would leave hardly a row
    let rows_min = pane.order.len().clamp(1, 3);
    if details.is_empty() || h < 3 + rows_min + 1 + details.len() {
        details.clear();
    }
    let below = if details.is_empty() {
        0
    } else {
        details.len() + 1
    };
    let body = h.saturating_sub(3 + below);
    pane.page = body.max(1);
    if pane.cursor < pane.top {
        pane.top = pane.cursor;
    } else if body > 0 && pane.cursor >= pane.top + body {
        pane.top = pane.cursor + 1 - body;
    }
    let cols = columns(pane, w);
    let bold = base.add_modifier(Modifier::BOLD);
    let dim = base.add_modifier(Modifier::DIM);
    let mut lines: Vec<Line> = vec![
        Line::styled(fit_width(&head_text(&pane.info), w), base),
        Line::styled(
            line_of(
                "  ",
                [
                    t("이름", "name"),
                    t("종류", "type"),
                    t("주소", "address"),
                    t("받기", "receive"),
                    t("보내기", "send"),
                ],
                &cols,
                w,
            ),
            bold,
        ),
    ];
    let list = spots::rows(inner, lines.len(), body);
    spots::note_lines(list, pane.top, pane.cursor, pane.order.len());
    for pos in pane.top..(pane.top + body).min(pane.order.len()) {
        let iface = &pane.info.ifaces[pane.order[pos]];
        let style = if pos == pane.cursor {
            Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg)
        } else if iface.main_addr().is_none() {
            dim
        } else {
            base
        };
        lines.push(Line::styled(
            row_text(iface, pos == pane.cursor, rates, &cols, w),
            style,
        ));
    }
    if pane.order.is_empty() {
        let msg = match &pane.error {
            _ if pane.loading => t("수집 중…", "Collecting…").to_string(),
            Some(why) => sanitize(why),
            None if !pane.filter.is_empty() => t("일치하는 항목 없음", "Nothing matches").into(),
            None => pane.info.notes.first().map_or_else(
                || t("네트워크 인터페이스 없음", "No network interfaces").to_string(),
                |n| sanitize(n),
            ),
        };
        lines.push(Line::styled(fit_width(&format!(" {msg}"), w), base));
    }
    while lines.len() < 2 + body {
        lines.push(Line::styled(" ".repeat(w), base));
    }
    lines.truncate(2 + body);
    if !details.is_empty() {
        let border = Style::default().fg(theme.border).bg(theme.preview_bg);
        lines.push(Line::styled("─".repeat(w), border));
        lines.extend(details.iter().map(|l| Line::styled(fit_width(l, w), base)));
    }
    let bar = Style::default().fg(theme.status_fg).bg(theme.status_bg);
    let foot = if pane.values.is_some() {
        format!(" Enter {} · Esc {}", t("복사", "copy"), t("닫기", "close"))
    } else if pane.typing {
        crate::ui::typing_foot(
            " /",
            &sanitize(&pane.filter),
            t(" · Enter 확인 · Esc 지우기", " · Enter ok · Esc clear"),
            w,
        )
    } else if let (Some(why), false) = (&pane.error, pane.order.is_empty()) {
        format!(" ! {} · {hint}", sanitize(why))
    } else if let Some(note) = pane.info.notes.first() {
        format!(" ! {} · {hint}", sanitize(note))
    } else {
        format!(" {hint}")
    };
    // the hint stays the last row
    lines.truncate(h.saturating_sub(1));
    lines.push(Line::styled(fit_width(&foot, w), bar));
    lines.truncate(h);
    frame.render_widget(Paragraph::new(lines), inner);
    // the box lies over the list, above the hint
    let over = Rect {
        height: inner.height.saturating_sub(1).max(1).min(inner.height),
        ..inner
    };
    if let Some(values) = pane.values.as_mut() {
        spots::note(inner, spots::Spot::Wall);
        pane.page = draw_box(frame, over, values, theme);
    }
}

/// The box of values in the middle of `area`; gives the rows it showed.
/// Where a frame would leave no room there is none.
fn draw_box(frame: &mut Frame, area: Rect, values: &mut Values, theme: &Theme) -> usize {
    if area.width == 0 || area.height == 0 {
        return 1;
    }
    let base = Style::default().fg(theme.fg).bg(theme.preview_bg);
    let labels = values.items.iter().map(|i| i.0.width()).max().unwrap_or(0);
    let texts: Vec<String> = values
        .items
        .iter()
        .map(|(label, value)| format!(" {} {value} ", fit_width(label, labels)))
        .collect();
    let title = format!(" {} ", sanitize(&values.name));
    let longest = texts.iter().map(|t| t.width()).max().unwrap_or(0);
    let framed = area.height >= 3 && area.width >= 4;
    let pad = if framed { 2 } else { 0 };
    let width = (longest.max(title.width()) + pad).min(area.width.into()) as u16;
    let height = (texts.len() + pad).min(area.height.into()) as u16;
    let at = Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 2,
        width,
        height,
    };
    frame.render_widget(Clear, at);
    let mut inner = at;
    if framed {
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(
                Style::default()
                    .fg(theme.border_active)
                    .bg(theme.preview_bg),
            )
            .title(
                fit_width(&title, usize::from(width - 2))
                    .trim_end()
                    .to_string(),
            )
            .style(base);
        inner = block.inner(at);
        frame.render_widget(block, at);
    }
    let rows = usize::from(inner.height).max(1);
    if values.cursor < values.top {
        values.top = values.cursor;
    } else if values.cursor >= values.top + rows {
        values.top = values.cursor + 1 - rows;
    }
    spots::note_lines(inner, values.top, values.cursor, texts.len());
    let lines: Vec<Line> = texts
        .iter()
        .enumerate()
        .skip(values.top)
        .take(rows)
        .map(|(n, text)| {
            let style = if n == values.cursor {
                Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg)
            } else {
                base
            };
            Line::styled(fit_width(text, inner.width.into()), style)
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);
    rows
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::i18n::{Lang, with_lang};
    use crate::netinfo::{Addr, Gateway, Kind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{KeyCode, KeyModifiers};
    use std::sync::{Arc, Mutex};
    use unicode_width::UnicodeWidthStr;

    fn km() -> Keymap {
        Keymap::preset("mdir").unwrap()
    }

    fn th() -> Theme {
        crate::theme::builtin("mdir").unwrap()
    }

    fn a(ip: &str, prefix: u8) -> Addr {
        Addr {
            ip: ip.parse().unwrap(),
            prefix: Some(prefix),
            zone: None,
        }
    }

    fn zoned(ip: &str, zone: &str) -> Addr {
        Addr {
            ip: ip.parse().unwrap(),
            prefix: None,
            zone: Some(zone.into()),
        }
    }

    fn iface(name: &str, kind: Kind, up: bool) -> Iface {
        Iface {
            name: name.into(),
            kind,
            up,
            ..Iface::default()
        }
    }

    pub(crate) fn sample() -> Info {
        let mut en0 = iface("en0", Kind::Wifi, true);
        en0.mtu = Some(1500);
        en0.mac = Some("02:00:00:00:00:01".into());
        en0.v4 = vec![a("192.0.2.23", 24)];
        en0.v6 = vec![a("fe80::1", 64), a("2001:db8::23", 64)];
        en0.rx_total = Some(12 << 30);
        en0.tx_total = Some(1 << 30);
        let mut tun = iface("utun4", Kind::Tunnel, true);
        tun.v4 = vec![a("198.51.100.7", 32)];
        let off = iface("en5", Kind::Ethernet, false);
        Info {
            ifaces: vec![en0, tun, off],
            gateways: vec![Gateway {
                addr: Some(a("192.0.2.1", 32)).map(|mut g| {
                    g.prefix = None;
                    g
                }),
                iface: "en0".into(),
            }],
            dns: vec![
                Addr::new("192.0.2.1".parse().unwrap()),
                zoned("fe80::53", "en0"),
            ],
            notes: Vec::new(),
            v4_unknown: false,
        }
    }

    fn rates() -> Vec<NetSnap> {
        vec![NetSnap {
            name: "en0".into(),
            rx: 1_258_291,
            tx: 81_920,
        }]
    }

    /// What the next collections answer, and how many were asked.
    #[derive(Default)]
    struct Feed {
        asked: usize,
        next: Vec<Collected>,
        /// Kept so a collection with no answer stays running.
        held: Vec<mpsc::Sender<Collected>>,
    }

    fn fed(next: Vec<Collected>) -> (NetPane, Arc<Mutex<Feed>>) {
        let feed = Arc::new(Mutex::new(Feed {
            next,
            ..Feed::default()
        }));
        let f = Arc::clone(&feed);
        let pane = NetPane::new(Box::new(move || {
            let (tx, rx) = mpsc::channel();
            let mut feed = f.lock().unwrap();
            feed.asked += 1;
            if feed.next.is_empty() {
                feed.held.push(tx);
            } else {
                tx.send(feed.next.remove(0)).unwrap();
            }
            rx
        }));
        (pane, feed)
    }

    fn pane_of(info: Info) -> NetPane {
        let (mut p, _) = fed(vec![Ok(info)]);
        p.refresh();
        assert!(p.tick());
        p
    }

    fn pane() -> NetPane {
        pane_of(sample())
    }

    fn press(p: &mut NetPane, code: KeyCode) -> Outcome {
        p.key(KeyEvent::new(code, KeyModifiers::NONE), &km())
    }

    fn type_str(p: &mut NetPane, s: &str) {
        for c in s.chars() {
            press(p, KeyCode::Char(c));
        }
    }

    fn shown(p: &NetPane) -> Vec<String> {
        p.shown().iter().map(|i| i.name.clone()).collect()
    }

    fn picked(p: &NetPane) -> String {
        p.selected().map(|i| i.name.clone()).unwrap_or_default()
    }

    pub(crate) fn draw_rates(p: &mut NetPane, w: u16, h: u16, rates: Option<&[NetSnap]>) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| {
            let area = f.area();
            render_inner(f, area, p, &th(), "Esc close", rates);
        })
        .unwrap();
        let buf = t.backend().buffer().clone();
        (0..h)
            .map(|y| {
                let mut row = String::new();
                let mut x = 0;
                while x < w {
                    let sym = buf[(x, y)].symbol();
                    row.push_str(sym);
                    x += sym.width().max(1) as u16;
                }
                row.trim_end().to_string()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn draw(p: &mut NetPane, w: u16, h: u16) -> String {
        draw_rates(p, w, h, Some(&rates()))
    }

    fn line<'a>(screen: &'a str, needle: &str) -> &'a str {
        screen
            .lines()
            .find(|l| l.contains(needle))
            .unwrap_or_else(|| panic!("no {needle}\n{screen}"))
    }

    #[test]
    fn a_wide_window_shows_the_gateway_the_list_and_the_details() {
        with_lang(Lang::Ko, || {
            let s = draw(&mut pane(), 90, 16);
            let head = s.lines().next().unwrap();
            assert!(head.contains("게이트웨이 192.0.2.1 (en0)"), "{s}");
            assert!(head.contains("DNS 192.0.2.1, fe80::53%en0"), "{s}");
            for h in ["이름", "종류", "주소", "받기", "보내기"] {
                assert!(s.lines().nth(1).unwrap().contains(h), "{h}\n{s}");
            }
            let row = line(&s, "▸● en0");
            for part in ["Wi-Fi", "192.0.2.23/24", "1.2 MB/s", "80.0 KB/s"] {
                let want = part.replace("1.2 MB/s", &format!("{}/s", size(1_258_291)));
                let want = want.replace("80.0 KB/s", &format!("{}/s", size(81_920)));
                assert!(row.contains(&want), "{want}\n{s}");
            }
            assert!(line(&s, "● utun4").contains("터널"), "{s}");
            assert!(line(&s, "○ en5").contains(" -"), "{s}");
            assert!(s.contains("en0 · Wi-Fi · 켜짐 · MTU 1500 · MAC 02:00:00:00:00:01"));
            assert!(s.contains("IPv4 192.0.2.23/24 · IPv6 fe80::1/64, 2001:db8::23/64"));
            assert!(s.contains(&format!(
                "게이트웨이 192.0.2.1 · 받은 양 {} · 보낸 양 {}",
                size(12 << 30),
                size(1 << 30)
            )));
            assert!(s.lines().last().unwrap().contains("Esc close"), "{s}");
        });
        with_lang(Lang::En, || {
            let s = draw(&mut pane(), 90, 16);
            assert!(s.contains("Gateway 192.0.2.1 (en0)"), "{s}");
            for part in ["name", "type", "address", "receive", "send", "Tunnel"] {
                assert!(s.contains(part), "{part}\n{s}");
            }
            assert!(s.contains("en0 · Wi-Fi · up · MTU 1500"), "{s}");
            assert!(s.contains("received") && s.contains("sent"), "{s}");
        });
    }

    fn size(b: u64) -> String {
        crate::ui::human_size(b)
    }

    #[test]
    fn the_rates_join_by_name_and_are_a_dash_before_the_second_sample() {
        let mut p = pane();
        let s = draw_rates(&mut p, 90, 16, None);
        assert!(!line(&s, "▸● en0").contains("/s"), "{s}");
        // no sample of that name
        let s = draw(&mut p, 90, 16);
        assert!(!line(&s, "● utun4").contains("/s"), "{s}");
        // netstat marks an interface that is off
        let starred = [NetSnap {
            name: "en5*".into(),
            rx: 0,
            tx: 0,
        }];
        let s = draw_rates(&mut p, 90, 16, Some(&starred));
        assert!(line(&s, "○ en5").contains("/s"), "{s}");
    }

    #[test]
    fn a_narrow_window_hides_the_type_then_send_then_receive() {
        with_lang(Lang::En, || {
            let header = |w: u16| draw(&mut pane(), w, 16).lines().nth(1).unwrap().to_string();
            let has = |w: u16| {
                let h = header(w);
                (
                    h.contains("type"),
                    h.contains("send"),
                    h.contains("receive"),
                )
            };
            assert_eq!(has(79), (true, true, true));
            assert_eq!(has(52), (false, true, true));
            assert_eq!(has(40), (false, false, true));
            assert_eq!(has(28), (false, false, false));
            let s = draw(&mut pane(), 28, 16);
            assert!(line(&s, "● en0").contains("192.0.2.23/24"), "{s}");
        });
    }

    #[test]
    fn a_low_window_hides_the_details_first_and_no_size_panics() {
        let s = draw(&mut pane(), 90, 7);
        assert!(s.contains("▸● en0") && s.contains("○ en5"), "{s}");
        assert!(!s.contains("MTU"), "{s}");
        for w in [0, 1, 2, 5, 12, 30, 90] {
            for h in [1, 2, 3, 4, 6, 9] {
                let mut p = pane();
                draw(&mut p, w.max(1), h);
                press(&mut p, KeyCode::Enter);
                draw(&mut p, w.max(1), h);
            }
        }
    }

    #[test]
    fn addresses_of_one_interface_that_do_not_fit_a_line_wrap() {
        let mut info = sample();
        info.ifaces[0].v4 = (1..=10).map(|n| a(&format!("192.0.2.{n}"), 24)).collect();
        let s = draw(&mut pane_of(info), 70, 30);
        for n in 1..=10 {
            assert!(s.contains(&format!("192.0.2.{n}/24")), "{n}\n{s}");
        }
    }

    #[test]
    fn many_interfaces_scroll_with_the_cursor() {
        let info = Info {
            ifaces: (0..40)
                .map(|n| iface(&format!("veth{n:02}"), Kind::Virtual, true))
                .collect(),
            ..Info::default()
        };
        let mut p = pane_of(info);
        draw(&mut p, 80, 12);
        press(&mut p, KeyCode::End);
        assert!(draw(&mut p, 80, 12).contains("▸● veth39"));
        press(&mut p, KeyCode::PageUp);
        assert!(picked(&p).as_str() < "veth39");
        press(&mut p, KeyCode::Home);
        assert!(draw(&mut p, 80, 12).contains("▸● veth00"));
        press(&mut p, KeyCode::Down);
        assert_eq!(picked(&p), "veth01");
        press(&mut p, KeyCode::Up);
        press(&mut p, KeyCode::Up);
        assert_eq!(picked(&p), "veth00");
    }

    #[test]
    fn the_filter_takes_name_type_and_address() {
        with_lang(Lang::En, || {
            let mut p = pane();
            type_str(&mut p, "/tun");
            assert!(p.typing());
            assert_eq!((p.filter(), shown(&p)), ("tun", vec!["utun4".to_string()]));
            press(&mut p, KeyCode::Esc);
            type_str(&mut p, "/ethernet");
            assert_eq!(shown(&p), ["en5"]);
            press(&mut p, KeyCode::Esc);
            type_str(&mut p, "/2001:db8");
            assert_eq!(shown(&p), ["en0"]);
            press(&mut p, KeyCode::Backspace);
            press(&mut p, KeyCode::Enter);
            assert!(!p.typing());
            assert_eq!(p.filter(), "2001:db");
            press(&mut p, KeyCode::Char('/'));
            press(&mut p, KeyCode::Esc);
            type_str(&mut p, "/nothing");
            assert!(draw(&mut p, 80, 12).contains("Nothing matches"));
        });
    }

    #[test]
    fn enter_opens_the_values_and_enter_there_copies_the_plain_one() {
        let mut p = pane();
        assert_eq!(press(&mut p, KeyCode::Enter), Outcome::None);
        assert!(p.box_open());
        let s = draw(&mut p, 80, 20);
        for v in [
            "192.0.2.23",
            "fe80::1",
            "2001:db8::23",
            "02:00:00:00:00:01",
            "192.0.2.1",
            "fe80::53%en0",
        ] {
            assert!(s.contains(v), "{v}\n{s}");
        }
        assert_eq!(
            press(&mut p, KeyCode::Enter),
            Outcome::Copy("192.0.2.23".into()),
            "without the prefix length"
        );
        assert!(!p.box_open(), "copying closes it");
        // every value in turn
        let want = [
            "192.0.2.23",
            "fe80::1",
            "2001:db8::23",
            "02:00:00:00:00:01",
            "192.0.2.1",
            "192.0.2.1",
            "fe80::53%en0",
        ];
        for (n, v) in want.iter().enumerate() {
            press(&mut p, KeyCode::Enter);
            for _ in 0..n {
                press(&mut p, KeyCode::Down);
            }
            assert_eq!(
                press(&mut p, KeyCode::Enter),
                Outcome::Copy((*v).into()),
                "{n}"
            );
        }
    }

    #[test]
    fn a_low_window_shows_every_value_by_scrolling_the_box() {
        let mut p = pane();
        press(&mut p, KeyCode::Enter);
        assert!(!draw(&mut p, 60, 6).contains("fe80::53%en0"));
        press(&mut p, KeyCode::End);
        assert!(draw(&mut p, 60, 6).contains("fe80::53%en0"));
        press(&mut p, KeyCode::Home);
        assert!(draw(&mut p, 60, 6).contains("192.0.2.23"));
    }

    #[test]
    fn esc_closes_the_box_then_the_filter_then_the_window() {
        let mut p = pane();
        type_str(&mut p, "/en0");
        press(&mut p, KeyCode::Enter); // the filter is kept
        press(&mut p, KeyCode::Enter); // the values
        assert!(p.box_open());
        assert_eq!(press(&mut p, KeyCode::Esc), Outcome::None);
        assert!(!p.box_open() && p.filter() == "en0");
        assert_eq!(press(&mut p, KeyCode::Esc), Outcome::None);
        assert_eq!(p.filter(), "");
        assert_eq!(press(&mut p, KeyCode::Esc), Outcome::Close);
    }

    #[test]
    fn enter_with_nothing_listed_does_nothing() {
        let mut p = pane_of(Info::default());
        assert_eq!(press(&mut p, KeyCode::Enter), Outcome::None);
        assert!(!p.box_open());
    }

    #[test]
    fn it_collects_when_asked_one_at_a_time_and_keeps_the_old_list_meanwhile() {
        with_lang(Lang::Ko, || {
            let (mut p, feed) = fed(vec![Ok(sample())]);
            assert_eq!(feed.lock().unwrap().asked, 0, "not before it is asked");
            p.refresh();
            assert!(p.tick());
            press(&mut p, KeyCode::Down);
            press(&mut p, KeyCode::Char('r'));
            press(&mut p, KeyCode::Char('r'));
            assert_eq!(feed.lock().unwrap().asked, 2, "one at a time");
            assert!(!p.tick() && p.loading());
            assert!(summary(&p).contains("수집 중"), "{}", summary(&p));
            assert_eq!(shown(&p).len(), 3, "the old list stays");
            // the answer: the cursor stays on its interface
            let tx = feed.lock().unwrap().held.pop().unwrap();
            let mut next = sample();
            next.ifaces.insert(0, iface("aaa", Kind::Other, true));
            tx.send(Ok(next)).unwrap();
            assert!(p.tick() && !p.loading());
            assert_eq!(picked(&p), "utun4");
        });
    }

    #[test]
    fn a_failed_collection_keeps_the_list_and_says_why() {
        let (mut p, _) = fed(vec![
            Ok(sample()),
            Err("boom \u{1b}[2J".into()),
            Ok(sample()),
        ]);
        p.refresh();
        p.tick();
        press(&mut p, KeyCode::Char('r'));
        assert!(p.tick());
        let s = draw(&mut p, 80, 16);
        assert!(s.contains("boom") && !s.contains('\u{1b}'), "{s}");
        assert!(s.contains("▸● en0"), "{s}");
        press(&mut p, KeyCode::Char('r'));
        p.tick();
        assert!(!draw(&mut p, 80, 16).contains("boom"));
        // the first one failing: the reason is the body
        let (mut p, _) = fed(vec![Err("no route".into())]);
        p.refresh();
        p.tick();
        assert!(draw(&mut p, 80, 16).contains("no route"));
    }

    #[test]
    fn notes_show_and_a_collection_that_dies_says_so() {
        let mut info = sample();
        info.notes = vec!["cut at 4 MiB".into()];
        assert!(draw(&mut pane_of(info), 90, 16).contains("cut at 4 MiB"));
        with_lang(Lang::En, || {
            let mut p = NetPane::empty();
            p.refresh();
            assert!(p.tick());
            assert!(draw(&mut p, 80, 10).contains("interrupted"));
        });
    }

    #[test]
    fn names_of_a_server_are_made_safe_before_they_are_drawn() {
        let mut info = sample();
        info.ifaces[0].name = "en\u{1b}]0;x\u{7}0".into();
        info.gateways[0].iface = info.ifaces[0].name.clone();
        let mut p = pane_of(info);
        for _ in 0..2 {
            let s = draw(&mut p, 80, 20);
            assert!(!s.contains('\u{1b}') && !s.contains('\u{7}'), "{s:?}");
            press(&mut p, KeyCode::Enter);
        }
    }

    #[test]
    fn a_windows_name_with_hangul_and_spaces_keeps_the_columns() {
        let mut info = sample();
        info.ifaces[1].name = "이더넷 2 (Hyper-V 가상 어댑터)".into();
        let mut p = pane_of(info);
        let s = draw(&mut p, 90, 16);
        assert!(line(&s, "이더넷 2").contains("198.51.100.7/32"), "{s}");
    }
}
