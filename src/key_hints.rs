//! Showing what a held modifier can do (HDIR-244).
//!
//! Two ways in: holding Alt or Ctrl alone for a moment (terminals that report
//! modifier-only key events, and the window), or pressing Alt/Ctrl with a key
//! that has no binding (every other terminal). The lists here are pure; the
//! app decides when a popup may show.

use std::time::{Duration, Instant};

use ratatui::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, ModifierKeyCode, MouseEventKind,
};

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::i18n::t;
use crate::keymap::{Action, Context, Keymap};
use crate::theme::Theme;
use crate::ui::fit_width;

/// How long a modifier is held alone before its list shows.
pub const HOLD_DELAY: Duration = Duration::from_millis(500);

/// A modifier that has a list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mod {
    Alt,
    Ctrl,
}

impl Mod {
    pub fn flag(self) -> KeyModifiers {
        match self {
            Mod::Alt => KeyModifiers::ALT,
            Mod::Ctrl => KeyModifiers::CONTROL,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Mod::Alt => crate::keymap::alt_name(),
            Mod::Ctrl => "Ctrl",
        }
    }

    /// The modifier a modifier-only key stands for (Shift, Super... have no list).
    pub fn of_code(code: KeyCode) -> Option<Mod> {
        match code {
            KeyCode::Modifier(ModifierKeyCode::LeftAlt | ModifierKeyCode::RightAlt) => {
                Some(Mod::Alt)
            }
            KeyCode::Modifier(ModifierKeyCode::LeftControl | ModifierKeyCode::RightControl) => {
                Some(Mod::Ctrl)
            }
            _ => None,
        }
    }

    /// The list for the modifiers of a key event (Ctrl wins over Alt).
    pub fn of_mods(mods: KeyModifiers) -> Option<Mod> {
        if mods.contains(KeyModifiers::CONTROL) {
            Some(Mod::Ctrl)
        } else if mods.contains(KeyModifiers::ALT) {
            Some(Mod::Alt)
        } else {
            None
        }
    }
}

/// Where a key sorts: letters, then F-keys by number, then digits and
/// symbols (mostly the numbered twins of the F-keys), then the rest.
fn sort_rank(code: KeyCode) -> (u8, u32) {
    match code {
        KeyCode::Char(c) if c.is_alphabetic() => (0, u32::from(c)),
        KeyCode::F(n) => (1, u32::from(n)),
        KeyCode::Char(c) => (2, u32::from(c)),
        _ => (3, 0),
    }
}

/// `(key, label)` of every binding of `ctx` that uses `m`; see [`sort_rank`]
/// for the order.
pub fn modifier_actions(km: &Keymap, ctx: Context, m: Mod) -> Vec<(String, Action)> {
    let mut rows: Vec<_> = km
        .bindings(ctx)
        .iter()
        .filter(|(k, _)| k.mods.contains(m.flag()))
        .collect();
    rows.sort_by_key(|(k, _)| sort_rank(k.code));
    rows.into_iter().map(|(k, a)| (k.to_string(), *a)).collect()
}

/// The rows with the actions' names, for the list.
pub fn labelled(rows: &[(String, Action)]) -> Vec<(String, String)> {
    rows.iter()
        .map(|(k, a)| (k.clone(), crate::screen::action_label(*a).to_string()))
        .collect()
}

/// The modifier a modifier-only key stands for, Shift included (the
/// function-key bar follows Shift; it has no popup list).
pub fn flag_of_code(code: KeyCode) -> Option<KeyModifiers> {
    match code {
        KeyCode::Modifier(m) => flag_of_modifier(m),
        _ => None,
    }
}

/// Alt, Ctrl or Shift (either side) as a flag.
pub fn flag_of_modifier(m: ModifierKeyCode) -> Option<KeyModifiers> {
    match m {
        ModifierKeyCode::LeftShift | ModifierKeyCode::RightShift => Some(KeyModifiers::SHIFT),
        ModifierKeyCode::LeftAlt | ModifierKeyCode::RightAlt => Some(KeyModifiers::ALT),
        ModifierKeyCode::LeftControl | ModifierKeyCode::RightControl => Some(KeyModifiers::CONTROL),
        _ => None,
    }
}

/// What the 10 function keys do with exactly `mods` held: `mods`+F1..F10
/// where bound.
pub fn fkey_actions(km: &Keymap, ctx: Context, mods: KeyModifiers) -> Vec<Option<Action>> {
    (1..=10u8)
        .map(|n| {
            km.bindings(ctx)
                .iter()
                .find(|(k, _)| k.code == KeyCode::F(n) && k.mods == mods)
                .map(|(_, a)| *a)
        })
        .collect()
}

/// The slots of the bar for them, blank where nothing is bound.
pub fn fkey_slots(actions: &[Option<Action>]) -> Vec<(String, String)> {
    let label = |a: &Option<Action>| a.map(crate::screen::action_label).unwrap_or_default();
    (1..)
        .zip(actions)
        .map(|(n, a): (usize, _)| (n.to_string(), label(a).to_string()))
        .collect()
}

/// Events that are not a key to act on: releases, keys that only change
/// state (a modifier, a lock, a media key), and a pointer that only moves
/// (the console of Windows tells of it).
pub fn is_noise(ev: &Event) -> bool {
    match ev {
        Event::Mouse(m) => m.kind == MouseEventKind::Moved,
        Event::Key(k) => k.kind == KeyEventKind::Release || is_state_key(k.code),
        _ => false,
    }
}

/// A key that only changes state: it acts on nothing and types nothing.
pub fn is_state_key(code: KeyCode) -> bool {
    matches!(
        code,
        KeyCode::Modifier(_)
            | KeyCode::Media(_)
            | KeyCode::CapsLock
            | KeyCode::ScrollLock
            | KeyCode::NumLock
    )
}

/// A letter typed with Shift only, as the capital it types. The keyboard
/// protocol may report the key itself (`a` with Shift) where the old way
/// reported the capital; text fields insert what the char says. Only ASCII
/// letters are layout-safe this way; symbols come from the terminal's
/// alternate key (crossterm applies it) and are not guessed.
pub fn shifted(key: KeyEvent) -> KeyEvent {
    let KeyCode::Char(c) = key.code else {
        return key;
    };
    let m = key.modifiers;
    if !m.contains(KeyModifiers::SHIFT) || m.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
        return key;
    }
    if !c.is_lowercase() {
        return key;
    }
    let mut up = c.to_uppercase();
    match (up.next(), up.next()) {
        (Some(u), None) => KeyEvent {
            code: KeyCode::Char(u),
            ..key
        },
        _ => key,
    }
}

/// Ctrl+M, Ctrl+I and Ctrl+[ as the Enter, Tab and Esc the old way of
/// reporting keys gave for them (the keyboard protocol tells them apart).
/// Ctrl+H stays as it is: the old way reported it as Ctrl+H too.
pub fn legacy_ctrl(key: KeyEvent) -> KeyEvent {
    if key.modifiers != KeyModifiers::CONTROL {
        return key;
    }
    let code = match key.code {
        KeyCode::Char('m') => KeyCode::Enter,
        KeyCode::Char('i') => KeyCode::Tab,
        KeyCode::Char('[') => KeyCode::Esc,
        _ => return key,
    };
    KeyEvent::new_with_kind(code, KeyModifiers::NONE, key.kind)
}

/// AltGr on some systems arrives as a character with Alt and Shift: in a
/// text field that is the text it makes. ASCII letters and digits keep their
/// modifiers (Alt+Shift+A is a command, not text).
pub fn altgr_text(key: KeyEvent) -> KeyEvent {
    match key.code {
        KeyCode::Char(c)
            if key.modifiers == KeyModifiers::ALT | KeyModifiers::SHIFT
                && !c.is_ascii_alphanumeric() =>
        {
            KeyEvent::new_with_kind(key.code, KeyModifiers::NONE, key.kind)
        }
        _ => key,
    }
}

/// What is shown and why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shown {
    /// Held: goes when the modifier is let go.
    Hold(Mod),
    /// After an unbound Alt/Ctrl key: stays until the next key.
    Sticky(Mod),
}

/// The popup's state, driven by modifier events, keys and the clock.
#[derive(Debug, Default)]
pub struct Hints {
    held: Option<(Mod, Instant)>,
    /// A key was pressed while held: no popup until it is let go.
    suppressed: bool,
    shown: Option<Shown>,
    /// The Alt/Ctrl/Shift keys (each side on its own) the terminal reported
    /// down, for the function-key bar: no delay, no popup.
    bar: Vec<ModifierKeyCode>,
}

impl Hints {
    /// The modifiers the function-key bar shows: the held ones and the one
    /// of a list left open by an unbound key.
    pub fn bar_mods(&self) -> KeyModifiers {
        let held = self
            .bar
            .iter()
            .filter_map(|m| flag_of_modifier(*m))
            .fold(KeyModifiers::NONE, |a, f| a | f);
        match self.shown {
            Some(Shown::Sticky(m)) => held | m.flag(),
            _ => held,
        }
    }

    /// A modifier key (one side) went down.
    pub fn bar_down(&mut self, key: ModifierKeyCode) {
        if !self.bar.contains(&key) {
            self.bar.push(key);
        }
    }

    /// A modifier key (one side) was let go.
    pub fn bar_up(&mut self, key: ModifierKeyCode) {
        self.bar.retain(|k| *k != key);
    }

    /// Focus is gone (or the terminal was handed to a program): the releases
    /// will never come. Nothing is held any more.
    pub fn release_all(&mut self) {
        self.bar.clear();
        self.held = None;
        self.suppressed = false;
        self.shown.take_if(|s| matches!(s, Shown::Hold(_)));
    }

    /// The modifier whose list is on screen.
    pub fn visible(&self) -> Option<Mod> {
        match self.shown? {
            Shown::Hold(m) | Shown::Sticky(m) => Some(m),
        }
    }

    /// The list stays until the next key (not tied to a held modifier).
    pub fn is_sticky(&self) -> bool {
        matches!(self.shown, Some(Shown::Sticky(_)))
    }

    /// A modifier went down. Returns whether the screen changed.
    pub fn down(&mut self, m: Mod, now: Instant) -> bool {
        if self.held.is_some_and(|(h, _)| h == m) {
            return false;
        }
        self.held = Some((m, now));
        self.suppressed = false;
        let was = self.shown.take_if(|s| matches!(s, Shown::Hold(_)));
        was.is_some()
    }

    /// A modifier was let go.
    pub fn up(&mut self, m: Mod) -> bool {
        if self.held.is_some_and(|(h, _)| h == m) {
            self.held = None;
            self.suppressed = false;
        }
        self.shown.take_if(|s| *s == Shown::Hold(m)).is_some()
    }

    /// A real key arrived with `mods`: if the held modifier is not among
    /// them it was let go (its release got lost). Returns whether the list
    /// closed.
    pub fn key_mods(&mut self, mods: KeyModifiers) -> bool {
        self.bar
            .retain(|k| flag_of_modifier(*k).is_none_or(|f| mods.contains(f)));
        match self.held {
            Some((m, _)) if !mods.contains(m.flag()) => self.up(m),
            _ => false,
        }
    }

    /// Any real key: closes the list. Returns whether it was open.
    pub fn other_key(&mut self) -> bool {
        if self.held.is_some() {
            self.suppressed = true;
        }
        self.shown.take().is_some()
    }

    /// The clock moved: shows the list once the delay has passed.
    pub fn tick(&mut self, now: Instant) -> bool {
        let Some((m, since)) = self.held else {
            return false;
        };
        if self.suppressed
            || self.shown.is_some()
            || now.saturating_duration_since(since) < HOLD_DELAY
        {
            return false;
        }
        self.shown = Some(Shown::Hold(m));
        true
    }

    /// An unbound Alt/Ctrl key: open the list until the next key.
    pub fn show_sticky(&mut self, m: Mod) -> bool {
        if self.held.is_some() {
            self.suppressed = true;
        }
        let changed = self.shown != Some(Shown::Sticky(m));
        self.shown = Some(Shown::Sticky(m));
        changed
    }

    /// Close whatever is shown.
    pub fn close(&mut self) -> bool {
        self.shown.take().is_some()
    }
}

/// One column of the popup: rows are filled top to bottom, then the next column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    pub items: Vec<(String, String)>,
    /// Width of the key part (the widest key).
    pub key_w: usize,
    /// Key, a space and the widest label.
    pub width: usize,
}

/// The items set out in columns that fit.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Arranged {
    pub columns: Vec<Column>,
    pub rows: usize,
    /// Items that did not fit.
    pub hidden: usize,
}

/// Gap between two columns.
const GAP: usize = 2;

/// Widest a label is drawn; longer ones end in `…`.
pub const LABEL_MAX: usize = 20;

impl Arranged {
    /// Display width of all columns and the gaps.
    pub fn width(&self) -> usize {
        let cols: usize = self.columns.iter().map(|c| c.width).sum();
        cols + GAP * self.columns.len().saturating_sub(1)
    }
}

/// `items` cut into columns of `rows` items.
fn columns_of(items: &[(String, String)], rows: usize) -> Vec<Column> {
    items
        .chunks(rows.max(1))
        .map(|chunk| {
            let key_w = chunk.iter().map(|(k, _)| k.width()).max().unwrap_or(0);
            let label_w = chunk
                .iter()
                .map(|(_, l)| l.width().min(LABEL_MAX))
                .max()
                .unwrap_or(0);
            Column {
                items: chunk.to_vec(),
                key_w,
                width: key_w + 1 + label_w,
            }
        })
        .collect()
}

fn total_width(columns: &[Column]) -> usize {
    let cols: usize = columns.iter().map(|c| c.width).sum();
    cols + GAP * columns.len().saturating_sub(1)
}

/// Set `items` out in as few rows as `inner_w` columns of text allow (at most
/// `max_rows`); what still does not fit is counted in `hidden`.
pub fn arrange(items: &[(String, String)], inner_w: usize, max_rows: usize) -> Arranged {
    let n = items.len();
    if n == 0 {
        return Arranged::default();
    }
    if inner_w == 0 || max_rows == 0 {
        return Arranged {
            hidden: n,
            ..Arranged::default()
        };
    }
    let most = max_rows.min(n);
    for rows in 1..=most {
        let columns = columns_of(items, rows);
        if total_width(&columns) <= inner_w {
            return Arranged {
                columns,
                rows,
                hidden: 0,
            };
        }
    }
    // too many for the room: as many columns as fit, at least one
    let mut columns = columns_of(items, most);
    while columns.len() > 1 && total_width(&columns) > inner_w {
        columns.pop();
    }
    let shown: usize = columns.iter().map(|c| c.items.len()).sum();
    Arranged {
        columns,
        rows: most,
        hidden: n - shown,
    }
}

/// Where the box goes: bottom-anchored, centred, one row above the bottom row
/// (the function-key bar stays visible). `None` when there is no room.
pub fn popup_rect(area: Rect, content_w: usize, rows: usize, min_inner_w: usize) -> Option<Rect> {
    if rows == 0 {
        return None;
    }
    let height = u16::try_from(rows.saturating_add(2)).ok()?;
    if area.height == 0 || height > area.height - 1 {
        return None;
    }
    let want = content_w.max(min_inner_w).saturating_add(2);
    let width = u16::try_from(want).unwrap_or(u16::MAX).min(area.width);
    if width < 3 {
        return None;
    }
    Some(Rect::new(
        area.x + (area.width - width) / 2,
        area.y + area.height - 1 - height,
        width,
        height,
    ))
}

/// Most rows the box takes.
const MAX_ROWS: usize = 16;

/// Draw the list of `m` over the bottom of the screen. `leader` is the key
/// of the leader menu (HDIR-247), named in the hint of a sticky list.
/// `off`, parallel to `items`: it does nothing now and is drawn dim.
pub fn render(
    frame: &mut Frame,
    m: Mod,
    items: &[(String, String)],
    off: &[bool],
    sticky: bool,
    leader: Option<char>,
    theme: &Theme,
) {
    let mut hint = if sticky {
        t(
            "Esc 닫기 · 다른 키도 닫음",
            "Esc closes · any other key closes",
        )
        .to_string()
    } else {
        t("키를 떼면 닫힘", "closes when released").to_string()
    };
    if let (true, Some(c)) = (sticky, leader) {
        hint = format!("{c} {} · {hint}", t("로 메뉴", "for the menu"));
    }
    let empty_note = t("이 키에 묶인 동작 없음", "No keys use this");
    render_box(frame, m.name(), &hint, items, empty_note, theme);
    let dim = Style::default().fg(theme.faded(theme.dialog_fg, theme.dialog_bg));
    for (i, place) in box_cells(frame.area(), m.name(), &hint, ("", &[]), items) {
        if off.get(i) == Some(&true) {
            frame.buffer_mut().set_style(place, dim);
        }
    }
}

/// Draw `items` as a titled box over the bottom of the screen: the shared
/// look of the key lists and the leader menu. `empty_note` shows when there
/// are no items.
pub fn render_box(
    frame: &mut Frame,
    title: &str,
    hint: &str,
    items: &[(String, String)],
    empty_note: &str,
    theme: &Theme,
) {
    render_box_with_head(
        frame,
        title,
        hint,
        None,
        ("", &[]),
        items,
        empty_note,
        theme,
    );
}

/// `items` run one after another under the tag `tag`, wrapped to `width`:
/// each line holds the `(key, label)` pairs that fit after the tag's column.
fn flow<'a>(
    tag: &str,
    items: &'a [(String, String)],
    width: usize,
) -> Vec<Vec<&'a (String, String)>> {
    let mut lines: Vec<Vec<&(String, String)>> = Vec::new();
    let mut used = 0;
    for item in items {
        let w = item.0.width() + 1 + item.1.width();
        match lines.last_mut() {
            Some(line) if used + GAP + w <= width => {
                line.push(item);
                used += GAP + w;
            }
            _ => {
                lines.push(vec![item]);
                used = tag.width() + GAP + w;
            }
        }
    }
    lines
}

/// Where the parts of a box of [`render_box_with_head`] go.
struct Plan<'a> {
    rect: Rect,
    head_lines: Vec<Vec<&'a (String, String)>>,
    arranged: Arranged,
    /// The hint, with the count of what did not fit.
    hint: String,
}

fn plan<'a>(
    area: Rect,
    title: &str,
    hint: &str,
    (tag, head): (&str, &'a [(String, String)]),
    items: &[(String, String)],
    empty_note: &str,
) -> Option<Plan<'a>> {
    let inner_w = usize::from(area.width.saturating_sub(2));
    let mut max_rows = usize::from(area.height.saturating_sub(3)).min(MAX_ROWS);
    let mut head_lines = flow(tag, head, inner_w);
    head_lines.truncate(max_rows);
    max_rows -= head_lines.len();
    let head_w = head_lines
        .iter()
        .map(|l| {
            tag.width()
                + l.iter()
                    .map(|(k, v)| GAP + k.width() + 1 + v.width())
                    .sum::<usize>()
        })
        .max()
        .unwrap_or(0);
    let arranged = arrange(items, inner_w, max_rows);
    let (content_w, rows) = if items.is_empty() && head.is_empty() {
        (empty_note.width(), 1)
    } else {
        (
            arranged.width().max(head_w),
            arranged.rows + head_lines.len(),
        )
    };
    let mut hint = hint.to_string();
    if arranged.hidden > 0 {
        hint = format!("+{} · {hint}", arranged.hidden);
    }
    let hint = format!(" {hint} ");
    // the title and hint are written between the corners
    let min_inner = (title.width() + 2).max(hint.width());
    let rect = popup_rect(area, content_w, rows, min_inner)?;
    Some(Plan {
        rect,
        head_lines,
        arranged,
        hint,
    })
}

/// The place of each `(key, label)` [`render_box_with_head`] draws: the
/// index counts through `head.1`, then `items`. What is not drawn has none.
pub fn box_cells(
    area: Rect,
    title: &str,
    hint: &str,
    head: (&str, &[(String, String)]),
    items: &[(String, String)],
) -> Vec<(usize, Rect)> {
    let Some(plan) = plan(area, title, hint, head, items, "") else {
        return Vec::new();
    };
    let inner = Block::default().borders(Borders::ALL).inner(plan.rect);
    let mut out = Vec::new();
    let mut put = |i: usize, x: usize, row: usize, w: usize| {
        let at = |v: usize| u16::try_from(v).unwrap_or(u16::MAX);
        let place = Rect::new(
            inner.x.saturating_add(at(x)),
            inner.y.saturating_add(at(row)),
            at(w),
            1,
        )
        .intersection(inner);
        if !place.is_empty() {
            out.push((i, place));
        }
    };
    let mut i = 0;
    for (row, line) in plan.head_lines.iter().enumerate() {
        let mut x = head.0.width();
        for (k, v) in line {
            let w = k.width() + 1 + v.width();
            put(i, x + GAP, row, w);
            x += GAP + w;
            i += 1;
        }
    }
    let (mut i, mut x) = (head.1.len(), 0);
    for column in &plan.arranged.columns {
        for row in 0..column.items.len() {
            put(i, x, plan.head_lines.len() + row, column.width);
            i += 1;
        }
        x += column.width + GAP;
    }
    out
}

/// [`render_box`] with a compact block above the columns: `head` is its tag
/// and its `(key, label)` pairs, set side by side.
#[allow(clippy::too_many_arguments)]
pub fn render_box_with_head(
    frame: &mut Frame,
    title: &str,
    hint: &str,
    said: Option<&str>,
    head: (&str, &[(String, String)]),
    items: &[(String, String)],
    empty_note: &str,
    theme: &Theme,
) {
    let title = format!(" {title} ");
    let Some(Plan {
        rect,
        head_lines,
        arranged,
        hint,
    }) = plan(
        frame.area(),
        &title[1..title.len() - 1],
        hint,
        head,
        items,
        empty_note,
    )
    else {
        return;
    };
    // (a line of its own in the hint's place, cut to the box)
    let hint = said.map_or(hint, |s| {
        let room = usize::from(rect.width.saturating_sub(4));
        format!(" {} ", fit_width(s, room).trim_end())
    });
    let (tag, head) = head;
    let empty = items.is_empty() && head.is_empty();
    let base = Style::default().fg(theme.dialog_fg).bg(theme.dialog_bg);
    let accent = Style::default().fg(theme.title).bg(theme.dialog_bg);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(accent)
        .title(Span::styled(title, accent))
        .title_bottom(hint)
        .style(base);
    let inner = block.inner(rect);
    crate::dialog::clear_place(frame, rect);
    frame.render_widget(block, rect);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let mut lines: Vec<Line> = head_lines
        .iter()
        .enumerate()
        .map(|(i, l)| {
            let lead = if i == 0 { tag } else { "" };
            let mut spans = vec![Span::styled(fit_width(lead, tag.width()), accent)];
            for (k, v) in l {
                spans.push(Span::styled(" ".repeat(GAP), base));
                spans.push(Span::styled(k.clone(), accent));
                spans.push(Span::styled(format!(" {v}"), base));
            }
            Line::from(spans)
        })
        .collect();
    let body: Vec<Line> = if empty {
        vec![Line::styled(
            fit_width(empty_note, inner.width.into()),
            base,
        )]
    } else {
        (0..arranged.rows)
            .map(|r| {
                let mut spans: Vec<Span> = Vec::new();
                for (i, col) in arranged.columns.iter().enumerate() {
                    if i > 0 {
                        spans.push(Span::styled(" ".repeat(GAP), base));
                    }
                    match col.items.get(r) {
                        Some((k, l)) => {
                            spans.push(Span::styled(fit_width(k, col.key_w), accent));
                            spans.push(Span::styled(" ", base));
                            let room = col.width.saturating_sub(col.key_w + 1);
                            spans.push(Span::styled(fit_width(l, room), base));
                        }
                        None => spans.push(Span::styled(" ".repeat(col.width), base)),
                    }
                }
                Line::from(spans)
            })
            .collect()
    };
    lines.extend(body);
    frame.render_widget(Paragraph::new(lines).style(base), inner);
}

/// The key that a slot of the key bar shows as `text`, with the modifiers
/// `held`: a bare number is an F key.
pub(crate) fn bar_key(text: &str, held: KeyModifiers) -> Option<KeyEvent> {
    if let Ok(n @ 1..=12) = text.parse() {
        return Some(KeyEvent::new(KeyCode::F(n), held));
    }
    let key: crate::keymap::KeySpec = text.parse().ok()?;
    Some(KeyEvent::new(key.code, key.mods | held))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn modifier_bindings(km: &Keymap, ctx: Context, m: Mod) -> Vec<(String, String)> {
        labelled(&modifier_actions(km, ctx, m))
    }

    fn fkey_bar(km: &Keymap, ctx: Context, mods: KeyModifiers) -> Vec<(String, String)> {
        fkey_slots(&fkey_actions(km, ctx, mods))
    }

    #[test]
    fn a_slot_is_its_key_with_what_is_held() {
        let shift = KeyModifiers::SHIFT;
        let key = |text, held| bar_key(text, held).map(|k| (k.code, k.modifiers));
        assert_eq!(key("8", shift), Some((KeyCode::F(8), shift)));
        assert_eq!(
            key("F10", KeyModifiers::NONE),
            Some((KeyCode::F(10), KeyModifiers::NONE))
        );
        assert_eq!(key("Delete", shift), Some((KeyCode::Delete, shift)));
        let both = KeyModifiers::CONTROL | shift;
        assert_eq!(key("Ctrl+Delete", shift), Some((KeyCode::Delete, both)));
        assert_eq!(key("", shift), None);
    }
    use ratatui::crossterm::event::KeyEvent;

    fn mdir() -> Keymap {
        Keymap::preset("mdir").unwrap()
    }

    fn vim() -> Keymap {
        Keymap::preset("vim").unwrap()
    }

    fn has(list: &[(String, String)], key: &str) -> bool {
        list.iter().any(|(k, _)| k == key)
    }

    fn label<'a>(list: &'a [(String, String)], key: &str) -> Option<&'a str> {
        list.iter().find(|(k, _)| k == key).map(|(_, l)| l.as_str())
    }

    #[test]
    fn mod_helpers() {
        assert_eq!(Mod::Alt.name(), "Alt");
        crate::keymap::with_mac_names(|| assert_eq!(Mod::Alt.name(), "Opt"));
        assert_eq!(Mod::Ctrl.name(), "Ctrl");
        assert_eq!(Mod::Alt.flag(), KeyModifiers::ALT);
        assert_eq!(
            Mod::of_code(KeyCode::Modifier(ModifierKeyCode::RightAlt)),
            Some(Mod::Alt)
        );
        assert_eq!(
            Mod::of_code(KeyCode::Modifier(ModifierKeyCode::LeftControl)),
            Some(Mod::Ctrl)
        );
        assert_eq!(
            Mod::of_code(KeyCode::Modifier(ModifierKeyCode::LeftShift)),
            None
        );
        assert_eq!(Mod::of_code(KeyCode::Char('a')), None);
        assert_eq!(Mod::of_mods(KeyModifiers::ALT), Some(Mod::Alt));
        assert_eq!(Mod::of_mods(KeyModifiers::CONTROL), Some(Mod::Ctrl));
        assert_eq!(
            Mod::of_mods(KeyModifiers::CONTROL | KeyModifiers::ALT),
            Some(Mod::Ctrl)
        );
        assert_eq!(Mod::of_mods(KeyModifiers::SHIFT), None);
        assert_eq!(Mod::of_mods(KeyModifiers::NONE), None);
    }

    #[test]
    fn alt_list_has_the_alt_keys_of_the_mdir_preset() {
        let l = modifier_bindings(&mdir(), Context::Panel, Mod::Alt);
        assert!(has(&l, "Alt+M"), "{l:?}");
        assert!(has(&l, "Alt+F8"));
        assert!(has(&l, "Alt+5"));
        assert!(l.iter().all(|(k, _)| k.contains("Alt+")), "{l:?}");
        assert!(!has(&l, "Ctrl+Z"));
        assert!(!has(&l, "F5"));
        assert_eq!(
            label(&l, "Alt+M"),
            Some(crate::screen::action_label(crate::keymap::Action::Monitor))
        );
    }

    #[test]
    fn ctrl_list_has_the_ctrl_keys() {
        let l = modifier_bindings(&mdir(), Context::Panel, Mod::Ctrl);
        assert!(has(&l, "Ctrl+Z"), "{l:?}");
        assert!(has(&l, "Ctrl+A"));
        assert!(l.iter().all(|(k, _)| k.contains("Ctrl+")), "{l:?}");
        assert!(!has(&l, "Alt+M"));
    }

    #[test]
    fn vim_preset_lists_its_own_keys() {
        let m = modifier_bindings(&mdir(), Context::Panel, Mod::Ctrl);
        let v = modifier_bindings(&vim(), Context::Panel, Mod::Ctrl);
        assert!(!v.is_empty());
        assert!(has(&v, "Ctrl+Z"));
        assert_ne!(m, v, "vim binds more Ctrl keys");
    }

    #[test]
    fn letters_come_first_then_f_keys_then_digits_and_symbols() {
        let l = modifier_bindings(&mdir(), Context::Panel, Mod::Alt);
        let at = |key: &str| {
            l.iter()
                .position(|(k, _)| k == key)
                .unwrap_or_else(|| panic!("{key} in {l:?}"))
        };
        assert!(at("Alt+B") < at("Alt+M"), "letters in order");
        assert!(at("Alt+M") < at("Alt+Z"));
        assert!(at("Alt+Z") < at("Alt+F1"), "then the F-keys");
        assert!(at("Alt+F1") < at("Alt+F8") && at("Alt+F8") < at("Alt+F10"));
        assert!(at("Alt+F10") < at("Alt+0"), "then digits and symbols");
        assert!(at("Alt+0") < at("Alt+5"));
        assert!(at("Alt+5") < at("Alt+="));
    }

    #[test]
    fn a_user_bound_key_shows_up() {
        let cfg: crate::config::Config =
            toml::from_str("[keys.bind]\nmonitor = [\"Ctrl+W\"]\n").unwrap();
        let (km, warns) = crate::keymap::build(&cfg.keys);
        assert!(warns.is_empty(), "{warns:?}");
        let l = modifier_bindings(&km, Context::Panel, Mod::Ctrl);
        assert!(has(&l, "Ctrl+W"), "{l:?}");
    }

    #[test]
    fn the_context_picks_the_list() {
        let km = mdir();
        let panel = modifier_bindings(&km, Context::Panel, Mod::Alt);
        let viewer = modifier_bindings(&km, Context::Viewer, Mod::Alt);
        let trash = modifier_bindings(&km, Context::Trash, Mod::Alt);
        assert_ne!(panel, viewer);
        assert!(has(&panel, "Alt+M"));
        assert!(!has(&viewer, "Alt+M"));
        assert_ne!(panel, trash);
        assert!(trash.iter().all(|(k, _)| k.contains("Alt+")));
    }

    #[test]
    fn a_context_without_bindings_gives_an_empty_list() {
        assert!(modifier_bindings(&Keymap::default(), Context::Panel, Mod::Alt).is_empty());
    }

    #[test]
    fn fkey_bar_with_alt_shows_the_alt_f_labels() {
        let km = mdir();
        let bar = fkey_bar(&km, Context::Panel, KeyModifiers::ALT);
        assert_eq!(bar.len(), 10);
        assert_eq!(bar[0].0, "1");
        assert_eq!(
            bar[7].1,
            crate::screen::action_label(crate::keymap::Action::TrashView)
        );
        // Alt+F3 is not bound: the slot is empty
        assert_eq!(bar[2], ("3".to_string(), String::new()));
        let ctrl = fkey_bar(&km, Context::Panel, KeyModifiers::CONTROL);
        assert_eq!(ctrl.len(), 10);
        // Ctrl+F5 reloads the panel, the only Ctrl+F key
        assert_eq!(ctrl[4].1, name_of(crate::keymap::Action::Reload));
        assert_eq!(ctrl.iter().filter(|(_, l)| !l.is_empty()).count(), 1);
    }

    fn with_binds(src: &str) -> Keymap {
        let cfg: crate::keymap::KeysConfig = toml::from_str(src).unwrap();
        crate::keymap::build(&cfg).0
    }

    fn name_of(a: crate::keymap::Action) -> String {
        crate::screen::action_label(a).to_string()
    }

    #[test]
    fn fkey_bar_with_shift_shows_the_shift_f_labels() {
        use crate::keymap::Action;
        let bar = fkey_bar(&mdir(), Context::Panel, KeyModifiers::SHIFT);
        assert_eq!(bar.len(), 10);
        assert_eq!(bar[6], ("7".to_string(), name_of(Action::NewFile)));
        assert_eq!(bar[5].1, name_of(Action::Rename));
        assert_eq!(bar[7].1, name_of(Action::DeletePermanent));
        // Shift+F1 is bound to nothing: blank, not the plain F1 label
        assert_eq!(bar[0], ("1".to_string(), String::new()));
    }

    #[test]
    fn fkey_bar_follows_user_overrides_of_the_modifier() {
        use crate::keymap::Action;
        let km = with_binds("[bind]\nnew_file = [\"Ctrl+F7\"]\n");
        let ctrl = fkey_bar(&km, Context::Panel, KeyModifiers::CONTROL);
        assert_eq!(ctrl[6].1, name_of(Action::NewFile));
        let shift = fkey_bar(&km, Context::Panel, KeyModifiers::SHIFT);
        assert_eq!(shift[6].1, "", "the override replaced Shift+F7");
    }

    #[test]
    fn fkey_bar_for_a_combination_shows_only_that_combination() {
        use crate::keymap::Action;
        let km = with_binds("[bind]\ncopy = [\"Ctrl+Shift+F5\"]\n");
        let both = KeyModifiers::CONTROL | KeyModifiers::SHIFT;
        let bar = fkey_bar(&km, Context::Panel, both);
        assert_eq!(bar[4].1, name_of(Action::Copy));
        assert_eq!(bar.iter().filter(|(_, l)| !l.is_empty()).count(), 1);
        let ctrl = fkey_bar(&km, Context::Panel, KeyModifiers::CONTROL);
        assert_eq!(ctrl[4].1, name_of(Action::Reload), "Ctrl alone: its own");
        assert_eq!(ctrl.iter().filter(|(_, l)| !l.is_empty()).count(), 1);
        // the plain bar is not a modifier bar
        assert!(
            fkey_bar(&mdir(), Context::Panel, both)
                .iter()
                .all(|(_, l)| l.is_empty())
        );
    }

    #[test]
    fn flag_of_code_knows_alt_ctrl_and_shift() {
        let c = |m| flag_of_code(KeyCode::Modifier(m));
        assert_eq!(c(ModifierKeyCode::LeftShift), Some(KeyModifiers::SHIFT));
        assert_eq!(c(ModifierKeyCode::RightAlt), Some(KeyModifiers::ALT));
        assert_eq!(c(ModifierKeyCode::LeftControl), Some(KeyModifiers::CONTROL));
        assert_eq!(c(ModifierKeyCode::LeftSuper), None);
        assert_eq!(flag_of_code(KeyCode::Char('a')), None);
    }

    #[test]
    fn the_bar_modifiers_follow_press_and_release_without_a_delay() {
        let mut h = Hints::default();
        assert!(h.bar_mods().is_empty());
        h.bar_down(ModifierKeyCode::LeftShift);
        assert_eq!(h.bar_mods(), KeyModifiers::SHIFT);
        h.bar_down(ModifierKeyCode::LeftControl);
        assert_eq!(h.bar_mods(), KeyModifiers::SHIFT | KeyModifiers::CONTROL);
        h.bar_up(ModifierKeyCode::LeftShift);
        assert_eq!(h.bar_mods(), KeyModifiers::CONTROL);
    }

    #[test]
    fn a_modifier_stays_held_while_either_side_is_down() {
        let mut h = Hints::default();
        h.bar_down(ModifierKeyCode::LeftShift);
        h.bar_down(ModifierKeyCode::RightShift);
        h.bar_up(ModifierKeyCode::LeftShift);
        assert_eq!(h.bar_mods(), KeyModifiers::SHIFT);
        h.bar_up(ModifierKeyCode::RightShift);
        assert!(h.bar_mods().is_empty());
        // a repeat of one side is still one side
        h.bar_down(ModifierKeyCode::RightAlt);
        h.bar_down(ModifierKeyCode::RightAlt);
        h.bar_up(ModifierKeyCode::RightAlt);
        assert!(h.bar_mods().is_empty());
    }

    #[test]
    fn a_key_without_the_bar_modifier_clears_it() {
        let mut h = Hints::default();
        h.bar_down(ModifierKeyCode::LeftShift);
        h.bar_down(ModifierKeyCode::RightShift);
        h.bar_down(ModifierKeyCode::LeftAlt);
        h.key_mods(KeyModifiers::SHIFT);
        assert_eq!(
            h.bar_mods(),
            KeyModifiers::SHIFT,
            "both sides of Shift stay"
        );
        h.key_mods(KeyModifiers::NONE);
        assert!(h.bar_mods().is_empty());
    }

    #[test]
    fn a_sticky_list_puts_its_modifier_on_the_bar_and_joins_the_held_ones() {
        let mut h = Hints::default();
        h.show_sticky(Mod::Alt);
        assert_eq!(h.bar_mods(), KeyModifiers::ALT);
        h.bar_down(ModifierKeyCode::LeftShift);
        assert_eq!(h.bar_mods(), KeyModifiers::ALT | KeyModifiers::SHIFT);
        h.close();
        assert_eq!(h.bar_mods(), KeyModifiers::SHIFT);
    }

    #[test]
    fn release_all_forgets_every_held_modifier_and_the_held_list() {
        let mut h = Hints::default();
        h.bar_down(ModifierKeyCode::LeftShift);
        h.down(Mod::Alt, Instant::now());
        h.bar_down(ModifierKeyCode::LeftAlt);
        h.tick(Instant::now() + HOLD_DELAY);
        assert!(h.visible().is_some());
        h.release_all();
        assert!(h.bar_mods().is_empty());
        assert_eq!(h.visible(), None);
        h.tick(Instant::now() + 10 * HOLD_DELAY);
        assert_eq!(h.visible(), None, "no hold is left to show");
    }

    #[test]
    fn noise_is_releases_and_modifier_only_keys() {
        let k = |code, kind| Event::Key(KeyEvent::new_with_kind(code, KeyModifiers::NONE, kind));
        assert!(is_noise(&k(KeyCode::Char('a'), KeyEventKind::Release)));
        assert!(is_noise(&k(
            KeyCode::Modifier(ModifierKeyCode::LeftAlt),
            KeyEventKind::Press
        )));
        assert!(is_noise(&k(KeyCode::CapsLock, KeyEventKind::Press)));
        assert!(!is_noise(&k(KeyCode::Char('a'), KeyEventKind::Press)));
        assert!(!is_noise(&k(KeyCode::Enter, KeyEventKind::Repeat)));
        assert!(!is_noise(&Event::Resize(1, 1)));
    }

    // ---- the state machine ----

    fn t0() -> Instant {
        Instant::now()
    }

    fn ms(base: Instant, n: u64) -> Instant {
        base + Duration::from_millis(n)
    }

    #[test]
    fn shown_after_the_delay() {
        let (mut h, t) = (Hints::default(), t0());
        assert!(!h.down(Mod::Alt, t));
        assert_eq!(h.visible(), None);
        assert!(!h.tick(ms(t, 499)));
        assert_eq!(h.visible(), None);
        assert!(h.tick(ms(t, 500)));
        assert_eq!(h.visible(), Some(Mod::Alt));
        assert!(!h.is_sticky());
        assert!(!h.tick(ms(t, 900)), "nothing changes again");
    }

    #[test]
    fn released_early_never_shows() {
        let (mut h, t) = (Hints::default(), t0());
        h.down(Mod::Ctrl, t);
        assert!(!h.up(Mod::Ctrl));
        assert!(!h.tick(ms(t, 2000)));
        assert_eq!(h.visible(), None);
    }

    #[test]
    fn release_hides() {
        let (mut h, t) = (Hints::default(), t0());
        h.down(Mod::Alt, t);
        h.tick(ms(t, 600));
        assert!(h.up(Mod::Alt));
        assert_eq!(h.visible(), None);
    }

    #[test]
    fn another_modifier_released_changes_nothing() {
        let (mut h, t) = (Hints::default(), t0());
        h.down(Mod::Alt, t);
        h.tick(ms(t, 600));
        assert!(!h.up(Mod::Ctrl));
        assert_eq!(h.visible(), Some(Mod::Alt));
    }

    #[test]
    fn another_key_hides_and_it_stays_hidden_while_held() {
        let (mut h, t) = (Hints::default(), t0());
        h.down(Mod::Alt, t);
        h.tick(ms(t, 600));
        assert!(h.other_key());
        assert_eq!(h.visible(), None);
        assert!(!h.tick(ms(t, 5000)), "still held, but a key was pressed");
        assert_eq!(h.visible(), None);
        // let go and hold again: it works again
        h.up(Mod::Alt);
        h.down(Mod::Alt, ms(t, 6000));
        assert!(h.tick(ms(t, 6500)));
    }

    #[test]
    fn a_key_before_the_delay_cancels_the_show() {
        let (mut h, t) = (Hints::default(), t0());
        h.down(Mod::Alt, t);
        assert!(!h.other_key());
        assert!(!h.tick(ms(t, 1000)));
    }

    #[test]
    fn a_repeated_down_does_not_restart_the_timer() {
        let (mut h, t) = (Hints::default(), t0());
        h.down(Mod::Alt, t);
        h.down(Mod::Alt, ms(t, 400));
        assert!(h.tick(ms(t, 500)));
    }

    #[test]
    fn a_second_modifier_takes_over() {
        let (mut h, t) = (Hints::default(), t0());
        h.down(Mod::Alt, t);
        h.tick(ms(t, 600));
        assert!(h.down(Mod::Ctrl, ms(t, 700)));
        assert_eq!(h.visible(), None, "the new one waits its own delay");
        assert!(h.tick(ms(t, 1200)));
        assert_eq!(h.visible(), Some(Mod::Ctrl));
    }

    #[test]
    fn sticky_stays_until_the_next_key_and_a_release_does_not_close_it() {
        let (mut h, t) = (Hints::default(), t0());
        assert!(h.show_sticky(Mod::Ctrl));
        assert_eq!(h.visible(), Some(Mod::Ctrl));
        assert!(h.is_sticky());
        h.down(Mod::Ctrl, t);
        assert!(!h.up(Mod::Ctrl));
        assert_eq!(h.visible(), Some(Mod::Ctrl));
        assert!(!h.tick(ms(t, 9000)));
        assert_eq!(h.visible(), Some(Mod::Ctrl));
        assert!(h.other_key());
        assert_eq!(h.visible(), None);
    }

    #[test]
    fn close_hides_either_kind() {
        let mut h = Hints::default();
        assert!(!h.close());
        h.show_sticky(Mod::Alt);
        assert!(h.close());
        assert_eq!(h.visible(), None);
    }

    // ---- layout and drawing ----

    fn items(n: usize) -> Vec<(String, String)> {
        (0..n)
            .map(|i| (format!("Alt+{i}"), format!("label {i}")))
            .collect()
    }

    #[test]
    fn arrange_uses_one_row_when_everything_fits() {
        let a = arrange(&items(3), 80, 5);
        assert_eq!(a.rows, 1);
        assert_eq!(a.columns.len(), 3);
        assert_eq!(a.hidden, 0);
        assert!(a.width() <= 80);
    }

    #[test]
    fn arrange_fills_columns_top_to_bottom() {
        // each cell is "Alt+N label N" = 13 wide: two columns need 28
        let a = arrange(&items(5), 28, 5);
        assert_eq!(a.hidden, 0);
        assert_eq!(a.columns.len(), 2);
        assert_eq!(a.rows, 3);
        assert_eq!(a.columns[0].items.len(), 3);
        assert_eq!(a.columns[1].items.len(), 2);
        assert_eq!(a.columns[0].items[0].0, "Alt+0");
        assert_eq!(a.columns[1].items[0].0, "Alt+3");
        assert!(a.width() <= 28);
    }

    #[test]
    fn arrange_counts_what_does_not_fit() {
        let a = arrange(&items(40), 30, 4);
        assert!(a.rows <= 4);
        assert!(a.width() <= 30);
        let shown: usize = a.columns.iter().map(|c| c.items.len()).sum();
        assert_eq!(shown + a.hidden, 40);
        assert!(a.hidden > 0);
    }

    #[test]
    fn arrange_measures_wide_characters_in_columns() {
        let list = vec![
            ("Alt+M".to_string(), "모니터".to_string()),
            ("Alt+B".to_string(), "디스크 사용량".to_string()),
        ];
        let a = arrange(&list, 80, 1);
        assert_eq!(a.columns[0].key_w, 5);
        assert_eq!(a.columns[0].width, 5 + 1 + 6);
        assert_eq!(a.columns[1].width, 5 + 1 + 13);
        assert_eq!(a.width(), 12 + GAP + 19);
    }

    #[test]
    fn arrange_with_no_room_or_no_items_is_empty() {
        assert_eq!(arrange(&[], 80, 5), Arranged::default());
        let none = arrange(&items(3), 0, 5);
        assert!(none.columns.is_empty());
        assert_eq!(none.hidden, 3);
        let none = arrange(&items(3), 80, 0);
        assert!(none.columns.is_empty());
        assert_eq!(none.hidden, 3);
    }

    #[test]
    fn arrange_cuts_long_labels_so_more_columns_fit() {
        let long = "x".repeat(60);
        let list: Vec<_> = (0..6).map(|i| (format!("Alt+{i}"), long.clone())).collect();
        let a = arrange(&list, 100, 6);
        assert!(a.columns.iter().all(|c| c.width <= 5 + 1 + LABEL_MAX));
        assert!(a.columns.len() > 1, "{a:?}");
        assert_eq!(a.hidden, 0);
    }

    #[test]
    fn arrange_keeps_one_column_even_if_it_is_too_wide() {
        let list = vec![("Alt+X".to_string(), "x".repeat(100))];
        let a = arrange(&list, 20, 3);
        assert_eq!(a.columns.len(), 1);
        assert_eq!(a.hidden, 0);
    }

    #[test]
    fn popup_rect_sits_above_the_last_row_and_is_centred() {
        let area = Rect::new(0, 0, 80, 24);
        let r = popup_rect(area, 30, 2, 0).unwrap();
        assert_eq!(r.height, 4);
        assert_eq!(r.width, 32);
        assert_eq!(r.x, 24);
        assert_eq!(r.y + r.height, 23, "the bottom row stays free");
    }

    #[test]
    fn popup_rect_grows_to_fit_the_title_and_never_past_the_screen() {
        let area = Rect::new(0, 0, 40, 24);
        assert_eq!(popup_rect(area, 5, 1, 20).unwrap().width, 22);
        assert_eq!(popup_rect(area, 500, 1, 0).unwrap().width, 40);
    }

    #[test]
    fn popup_rect_needs_room() {
        assert!(popup_rect(Rect::new(0, 0, 80, 3), 10, 1, 0).is_none());
        assert!(popup_rect(Rect::new(0, 0, 2, 24), 10, 1, 0).is_none());
        assert!(popup_rect(Rect::new(0, 0, 0, 0), 10, 1, 0).is_none());
        assert!(popup_rect(Rect::new(0, 0, 80, 24), 10, 0, 0).is_none());
    }

    fn draw(w: u16, h: u16, m: Mod, sticky: bool, list: &[(String, String)]) -> Vec<String> {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let theme = crate::theme::builtin("mdir").unwrap();
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| render(f, m, list, &[], sticky, Some('\\'), &theme))
            .unwrap();
        let buf = t.backend().buffer().clone();
        (0..h)
            .map(|y| {
                let mut row = String::new();
                let mut x = 0;
                while x < w {
                    let sym = buf[(x, y)].symbol();
                    row.push_str(sym);
                    x += u16::try_from(sym.width().max(1)).unwrap();
                }
                row
            })
            .collect()
    }

    #[test]
    fn a_sticky_list_names_the_leader_menu_and_a_held_one_does_not() {
        let list = vec![("Alt+M".to_string(), "모니터".to_string())];
        let sticky = draw(70, 12, Mod::Alt, true, &list).join("\n");
        assert!(sticky.contains("\\ 로 메뉴"), "{sticky}");
        let held = draw(70, 12, Mod::Alt, false, &list).join("\n");
        assert!(!held.contains("로 메뉴"), "{held}");
    }

    #[test]
    fn the_popup_is_drawn_at_the_bottom_with_its_title() {
        let list = vec![
            ("Alt+M".to_string(), "모니터".to_string()),
            ("Alt+B".to_string(), "디스크 사용량".to_string()),
        ];
        let rows = draw(60, 12, Mod::Alt, false, &list);
        let text = rows.join("\n");
        assert!(text.contains("Alt+M"), "{text}");
        assert!(text.contains("모니터"), "{text}");
        let top = rows.iter().position(|r| r.contains("Alt")).unwrap();
        assert!(top >= 6, "bottom-anchored: {text}");
        assert!(rows[11].trim().is_empty(), "the last row stays free");
        // the item row sits between two border rows
        assert!(rows[top].contains('┌') || rows[top].contains('╭') || rows[top].contains('─'));
        assert!(
            rows.iter()
                .any(|r| r.contains("Alt") && r.contains("Alt+M")),
            "{text}"
        );
    }

    #[test]
    fn a_sticky_popup_says_how_to_close_it() {
        let rows = draw(60, 12, Mod::Ctrl, true, &items(2));
        assert!(rows.join("\n").contains("Esc"), "{rows:?}");
        let held = draw(60, 12, Mod::Ctrl, false, &items(2));
        assert!(!held.join("\n").contains("Esc"), "{held:?}");
    }

    #[test]
    fn an_empty_list_says_so() {
        let rows = draw(60, 12, Mod::Alt, false, &[]);
        assert!(rows.join("\n").contains("Alt"), "{rows:?}");
    }

    #[test]
    fn a_tiny_terminal_does_not_panic() {
        for (w, h) in [(0, 0), (1, 1), (3, 3), (10, 4), (5, 24), (80, 2)] {
            draw(w, h, Mod::Alt, true, &items(30));
            draw(w, h, Mod::Ctrl, false, &[]);
        }
    }

    #[test]
    fn shifted_letters_become_capitals_and_nothing_else_changes() {
        let k = |c, m| KeyEvent::new(KeyCode::Char(c), m);
        let s = KeyModifiers::SHIFT;
        assert_eq!(shifted(k('a', s)), k('A', s));
        assert_eq!(shifted(k('é', s)), k('É', s));
        assert_eq!(shifted(k('A', s)), k('A', s));
        assert_eq!(
            shifted(k('a', KeyModifiers::NONE)),
            k('a', KeyModifiers::NONE)
        );
        assert_eq!(shifted(k('한', s)), k('한', s));
        assert_eq!(shifted(k('ß', s)), k('ß', s), "no single capital");
        let cs = KeyModifiers::CONTROL | s;
        assert_eq!(shifted(k('a', cs)), k('a', cs));
        assert_eq!(
            shifted(k('a', s | KeyModifiers::ALT)),
            k('a', s | KeyModifiers::ALT)
        );
        let enter = KeyEvent::new(KeyCode::Enter, s);
        assert_eq!(shifted(enter), enter);
    }

    #[test]
    fn legacy_ctrl_keys_become_enter_tab_and_esc() {
        let c = KeyModifiers::CONTROL;
        let k = |ch, m| KeyEvent::new(KeyCode::Char(ch), m);
        assert_eq!(
            legacy_ctrl(k('m', c)),
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)
        );
        assert_eq!(
            legacy_ctrl(k('i', c)),
            KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)
        );
        assert_eq!(
            legacy_ctrl(k('[', c)),
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)
        );
        // the old way gave Ctrl+H as Ctrl+H (crossterm reads 0x08 so)
        assert_eq!(legacy_ctrl(k('h', c)), k('h', c));
        assert_eq!(
            legacy_ctrl(k('m', KeyModifiers::NONE)),
            k('m', KeyModifiers::NONE)
        );
        let more = c | KeyModifiers::ALT;
        assert_eq!(legacy_ctrl(k('m', more)), k('m', more));
        let shift = c | KeyModifiers::SHIFT;
        assert_eq!(legacy_ctrl(k('i', shift)), k('i', shift));
        let rel = KeyEvent::new_with_kind(KeyCode::Char('m'), c, KeyEventKind::Repeat);
        assert_eq!(legacy_ctrl(rel).kind, KeyEventKind::Repeat);
        assert_eq!(legacy_ctrl(rel).code, KeyCode::Enter);
    }

    /// Which symbol Shift makes depends on the layout (German: Shift+2 is
    /// `"`): with no alternate from the terminal it is not guessed.
    #[test]
    fn shift_with_a_digit_or_symbol_is_left_as_sent() {
        let k = |ch, m| KeyEvent::new(KeyCode::Char(ch), m);
        let s = KeyModifiers::SHIFT;
        for ch in ['1', '2', '0', '`', '-', '=', '[', ';', '\'', ',', '.', '/'] {
            assert_eq!(shifted(k(ch, s)), k(ch, s), "{ch}");
            assert_eq!(
                shifted(k(ch, KeyModifiers::NONE)),
                k(ch, KeyModifiers::NONE)
            );
        }
        // the terminal sent the alternate: crossterm already made it `!`
        assert_eq!(
            shifted(k('!', KeyModifiers::NONE)),
            k('!', KeyModifiers::NONE)
        );
    }

    #[test]
    fn altgr_text_is_text_but_alt_shift_letters_are_commands() {
        let k = |ch, m| KeyEvent::new(KeyCode::Char(ch), m);
        let both = KeyModifiers::ALT | KeyModifiers::SHIFT;
        assert_eq!(altgr_text(k('€', both)), k('€', KeyModifiers::NONE));
        assert_eq!(altgr_text(k('@', both)), k('@', KeyModifiers::NONE));
        assert_eq!(altgr_text(k('é', both)), k('é', KeyModifiers::NONE));
        assert_eq!(altgr_text(k('A', both)), k('A', both));
        assert_eq!(altgr_text(k('5', both)), k('5', both));
        assert_eq!(
            altgr_text(k('€', KeyModifiers::ALT)),
            k('€', KeyModifiers::ALT)
        );
        let all = both | KeyModifiers::CONTROL;
        assert_eq!(altgr_text(k('€', all)), k('€', all));
        let enter = KeyEvent::new(KeyCode::Enter, both);
        assert_eq!(altgr_text(enter), enter);
    }

    #[test]
    fn a_held_list_never_times_out() {
        let (mut h, t) = (Hints::default(), t0());
        h.down(Mod::Alt, t);
        h.tick(ms(t, 600));
        assert!(!h.tick(ms(t, 120_000)), "still being read");
        assert_eq!(h.visible(), Some(Mod::Alt));
        assert!(h.up(Mod::Alt));
    }

    #[test]
    fn a_key_without_the_modifier_proves_it_was_let_go() {
        let (mut h, t) = (Hints::default(), t0());
        h.down(Mod::Alt, t);
        h.tick(ms(t, 600));
        assert!(!h.key_mods(KeyModifiers::ALT), "Alt still in the mods");
        assert!(!h.key_mods(KeyModifiers::ALT | KeyModifiers::SHIFT));
        assert_eq!(h.visible(), Some(Mod::Alt));
        assert!(h.key_mods(KeyModifiers::NONE), "the list closes");
        assert_eq!(h.visible(), None);
        assert!(!h.tick(ms(t, 5000)), "no longer held");
        // Ctrl held, a key with Alt only: Ctrl was let go
        let mut h = Hints::default();
        h.down(Mod::Ctrl, t);
        h.tick(ms(t, 600));
        assert!(h.key_mods(KeyModifiers::ALT));
    }

    #[test]
    fn a_key_without_the_modifier_leaves_a_sticky_list_and_nothing_held_alone() {
        let mut h = Hints::default();
        h.show_sticky(Mod::Ctrl);
        assert!(!h.key_mods(KeyModifiers::NONE));
        assert_eq!(h.visible(), Some(Mod::Ctrl));
        assert!(!Hints::default().key_mods(KeyModifiers::NONE));
    }

    #[test]
    fn a_sticky_list_is_not_given_up_with_the_modifier() {
        let (mut h, t) = (Hints::default(), t0());
        h.show_sticky(Mod::Ctrl);
        assert!(!h.tick(ms(t, 60_000)));
        assert_eq!(h.visible(), Some(Mod::Ctrl));
    }
}
