//! A small list menu: pure cursor state plus a centered popup renderer.

use crate::spots::{self, Spot};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::dialog::centered;
use crate::keymap::Action;
use crate::theme::Theme;
use crate::ui::{fit_width, visible_offset};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Menu {
    pub title: String,
    pub items: Vec<String>,
    pub cursor: usize,
    /// Cut long items at the front (`…/end`), for paths.
    pub keep_end: bool,
    /// With `keep_end`: how many leading characters of an item (a number)
    /// stay when the rest is cut.
    pub lead: usize,
    /// Dimmed text after an item (parallel to `items`; may be shorter).
    pub notes: Vec<String>,
    /// Rows drawn as a line that Enter cannot choose (parallel to
    /// `items`; may be shorter). The cursor can still rest on one.
    pub rules: Vec<bool>,
    /// Keys named in the bottom border.
    pub hint: Option<String>,
    /// Why an item does nothing now (parallel to `items`; may be shorter):
    /// it is drawn dim, and under the cursor the bottom border says why.
    /// Enter still chooses it, so what it runs can say the same.
    pub off: Vec<Option<String>>,
    /// Cells the box has at least for the text of its bottom border.
    pub room: usize,
}

/// What a menu key did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuEvent {
    /// Nothing to report (or the cursor moved: see [`MenuEvent::Moved`]).
    None,
    Moved,
    /// Enter on the item at this index.
    Chosen(usize),
    /// Delete on the item at this index (lists that allow removing).
    Delete(usize),
    Cancelled,
}

impl Menu {
    pub fn new(title: &str, items: Vec<String>, cursor: usize) -> Self {
        let cursor = cursor.min(items.len().saturating_sub(1));
        Self {
            title: title.to_string(),
            items,
            cursor,
            keep_end: false,
            lead: 0,
            notes: Vec::new(),
            rules: Vec::new(),
            hint: None,
            off: Vec::new(),
            room: 0,
        }
    }

    /// The columns and rows of the box when there is space for all of it.
    pub fn size(&self) -> (u16, u16) {
        let content_w = self
            .items
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let note = self.notes.get(i).map_or(0, |n| n.width());
                item.width() + if note > 0 { note + 2 } else { 0 }
            })
            .chain([self.title.width(), self.room])
            .chain(self.hint.iter().map(|h| h.width()))
            .max()
            .unwrap_or(0);
        let cells = |n: usize| u16::try_from(n).unwrap_or(u16::MAX);
        (cells((content_w + 6).max(30)), cells(self.items.len() + 2))
    }

    /// Cut long items after their first `lead` characters (see `lead`).
    pub fn keeping_end_after(mut self, lead: usize) -> Self {
        self.keep_end = true;
        self.lead = lead;
        self
    }

    /// Dimmed text after each item, parallel to the items.
    pub fn with_notes(mut self, notes: Vec<String>) -> Self {
        self.notes = notes;
        self
    }

    /// Mark the rows that are separator lines.
    pub fn with_hint(mut self, hint: Option<String>) -> Self {
        self.hint = hint;
        self
    }

    pub fn with_rules(mut self, rules: Vec<bool>) -> Self {
        self.rules = rules;
        self
    }

    fn why_off(&self, i: usize) -> Option<&str> {
        self.off.get(i)?.as_deref()
    }

    fn is_rule(&self, i: usize) -> bool {
        self.rules.get(i).copied().unwrap_or(false)
    }

    /// Long items lose their start rather than their end.
    pub fn keeping_end(mut self) -> Self {
        self.keep_end = true;
        self
    }

    /// Apply a menu-context action.
    pub fn apply(&mut self, action: Action) -> MenuEvent {
        let last = self.items.len().saturating_sub(1);
        let before = self.cursor;
        match action {
            Action::CursorUp => self.cursor = self.cursor.saturating_sub(1),
            Action::CursorDown => self.cursor = (self.cursor + 1).min(last),
            Action::Home => self.cursor = 0,
            Action::End => self.cursor = last,
            Action::Enter if !self.items.is_empty() && !self.is_rule(self.cursor) => {
                return MenuEvent::Chosen(self.cursor);
            }
            Action::Delete if !self.items.is_empty() => return MenuEvent::Delete(self.cursor),
            Action::Cancel => return MenuEvent::Cancelled,
            _ => {}
        }
        if self.cursor != before {
            MenuEvent::Moved
        } else {
            MenuEvent::None
        }
    }
}

pub fn render(frame: &mut Frame, area: Rect, menu: &Menu, theme: &Theme) {
    let base = Style::default().fg(theme.dialog_fg).bg(theme.dialog_bg);
    let sel = Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg);
    // (a reason has the room there is: the box stays as the cursor moves)
    let said = menu.why_off(menu.cursor).or(menu.hint.as_deref());
    let (box_w, box_h) = menu.size();
    let (box_w, box_h) = (box_w.min(area.width), box_h.min(area.height));
    let rect = centered(area, box_w, box_h);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.title).bg(theme.dialog_bg))
        .title(Span::styled(
            format!(" {} ", menu.title),
            Style::default().fg(theme.title).bg(theme.dialog_bg),
        ))
        .style(base);
    let block = match said {
        Some(h) => block.title_bottom(Span::styled(
            format!(
                " {} ",
                fit_width(h, usize::from(box_w).saturating_sub(4)).trim_end()
            ),
            Style::default().fg(theme.title).bg(theme.dialog_bg),
        )),
        None => block,
    };
    let inner = block.inner(rect);
    crate::dialog::clear(frame, rect);
    frame.render_widget(block, rect);
    let rows = inner.height as usize;
    let offset = visible_offset(menu.cursor, 0, rows);
    let of = spots::name_of(&menu.title);
    let shown = (offset..menu.items.len()).take(rows);
    for (y, index) in (inner.y..).zip(shown).filter(|(_, i)| !menu.is_rule(*i)) {
        let row = Rect::new(inner.x, y, inner.width, 1);
        spots::note(row, Spot::Item { index, of });
    }
    let w = inner.width as usize;
    let lines: Vec<Line> = menu
        .items
        .iter()
        .enumerate()
        .skip(offset)
        .take(rows)
        .map(|(i, item)| {
            let cur = i == menu.cursor;
            let style = match menu.why_off(i) {
                _ if cur => sel,
                Some(_) => base.fg(theme.faded(theme.dialog_fg, theme.dialog_bg)),
                None => base,
            };
            let dim = if cur { sel } else { base.fg(theme.hidden) };
            if menu.is_rule(i) {
                return Line::styled("─".repeat(w), dim);
            }
            let note = menu.notes.get(i).map(String::as_str).unwrap_or("");
            if note.is_empty() {
                let text = if menu.keep_end {
                    let at = item
                        .char_indices()
                        .nth(menu.lead)
                        .map_or(item.len(), |(b, _)| b);
                    let (lead, rest) = item.split_at(at);
                    let room = w.saturating_sub(1 + lead.width());
                    format!("{lead}{}", crate::ui::tail_width(rest, room))
                } else {
                    item.clone()
                };
                return Line::styled(fit_width(&format!(" {text}"), w), style);
            }
            // label first; the note takes what is left (its end is kept)
            let avail = w.saturating_sub(1);
            let item_w = item.width().min(avail);
            let room = avail.saturating_sub(item_w + 2);
            let head = fit_width(&format!(" {item}"), item_w + 1);
            let tail = if room == 0 {
                String::new()
            } else {
                format!("  {}", crate::ui::tail_width(note, room))
            };
            let used = head.width() + tail.width();
            Line::from(vec![
                Span::styled(head, style),
                Span::styled(tail, dim),
                Span::styled(" ".repeat(w.saturating_sub(used)), style),
            ])
        })
        .collect();
    frame.render_widget(Paragraph::new(lines).style(base), inner);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn th() -> Theme {
        crate::theme::builtin("mdir").unwrap()
    }

    fn menu(n: usize) -> Menu {
        Menu::new("메뉴", (0..n).map(|i| format!("item{i}")).collect(), 0)
    }

    #[test]
    fn path_lists_keep_the_end_of_long_items() {
        let long = format!("/very/long/{}/target", "x".repeat(80));
        let m = Menu::new("즐겨찾기", vec![long, "/short".into()], 0).keeping_end();
        let mut t = Terminal::new(TestBackend::new(40, 8)).unwrap();
        t.draw(|f| render(f, f.area(), &m, &th())).unwrap();
        let buf = t.backend().buffer().clone();
        let rows: Vec<String> = (0..8)
            .map(|y| (0..40).map(|x| buf[(x, y)].symbol()).collect())
            .collect();
        let all = rows.join("\n");
        assert!(all.contains("…xxx") && all.contains("x/target│"), "{all}");
        assert!(all.contains("/short"), "{all}");
        assert_eq!(
            Menu::new("m", vec![], 0).apply(Action::Delete),
            MenuEvent::None
        );
        let mut m = Menu::new("m", vec!["a".into(), "b".into()], 1);
        assert_eq!(m.apply(Action::Delete), MenuEvent::Delete(1));
    }

    #[test]
    fn cursor_moves_clamps_and_reports() {
        let mut m = menu(3);
        assert_eq!(m.apply(Action::CursorUp), MenuEvent::None);
        assert_eq!(m.apply(Action::CursorDown), MenuEvent::Moved);
        assert_eq!(m.apply(Action::CursorDown), MenuEvent::Moved);
        assert_eq!(m.apply(Action::CursorDown), MenuEvent::None);
        assert_eq!(m.cursor, 2);
        assert_eq!(m.apply(Action::Home), MenuEvent::Moved);
        assert_eq!(m.apply(Action::End), MenuEvent::Moved);
        assert_eq!(m.cursor, 2);
    }

    #[test]
    fn enter_chooses_and_cancel_cancels() {
        let mut m = menu(3);
        m.apply(Action::CursorDown);
        assert_eq!(m.apply(Action::Enter), MenuEvent::Chosen(1));
        assert_eq!(m.apply(Action::Cancel), MenuEvent::Cancelled);
        assert_eq!(m.apply(Action::Copy), MenuEvent::None);
        let mut empty = menu(0);
        assert_eq!(empty.apply(Action::Enter), MenuEvent::None);
        assert_eq!(empty.apply(Action::CursorDown), MenuEvent::None);
    }

    #[test]
    fn initial_cursor_is_clamped() {
        assert_eq!(Menu::new("t", vec!["a".into(), "b".into()], 9).cursor, 1);
    }

    fn draw(m: &Menu, w: u16, h: u16) -> ratatui::buffer::Buffer {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| render(f, f.area(), m, &th())).unwrap();
        t.backend().buffer().clone()
    }

    fn text(buf: &ratatui::buffer::Buffer) -> String {
        let mut out = String::new();
        for y in 0..buf.area.height {
            let mut x = 0;
            while x < buf.area.width {
                let s = buf[(x, y)].symbol();
                out.push_str(s);
                x += if s.width() > 1 { 2 } else { 1 };
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn render_lists_items_and_highlights_the_cursor_row() {
        let mut m = menu(3);
        m.apply(Action::CursorDown);
        let buf = draw(&m, 60, 20);
        let t = text(&buf);
        assert!(
            t.contains("item0") && t.contains("item1") && t.contains("item2"),
            "{t}"
        );
        assert!(t.contains("메뉴"));
        let th = th();
        let find = |needle: &str| {
            (0..20u16)
                .find(|&y| {
                    (0..60u16)
                        .map(|x| buf[(x, y)].symbol())
                        .collect::<String>()
                        .contains(needle)
                })
                .unwrap()
        };
        let y1 = find("item1");
        let y0 = find("item0");
        let x = (0..60u16).find(|&x| buf[(x, y1)].symbol() == "i").unwrap();
        assert_eq!(buf[(x, y1)].bg, th.cursor_bg);
        assert_eq!(buf[(x, y0)].bg, th.dialog_bg);
    }

    #[test]
    fn long_menu_scrolls_to_keep_the_cursor_visible() {
        let mut m = menu(30);
        m.apply(Action::End);
        let t = text(&draw(&m, 40, 10));
        assert!(t.contains("item29") && !t.contains("item0 "), "{t}");
    }

    #[test]
    fn enter_skips_a_rule_row_but_the_cursor_can_rest_on_it() {
        let mut m = Menu::new("m", vec!["a".into(), "─".into(), "b".into()], 0)
            .with_rules(vec![false, true, false]);
        m.apply(Action::CursorDown);
        assert_eq!(m.cursor, 1, "the cursor lands on a rule");
        assert_eq!(m.apply(Action::Enter), MenuEvent::None);
        assert_eq!(m.apply(Action::Delete), MenuEvent::Delete(1));
        m.apply(Action::CursorDown);
        assert_eq!(m.apply(Action::Enter), MenuEvent::Chosen(2));
    }

    #[test]
    fn a_long_label_in_a_narrow_box_keeps_its_number() {
        let m = Menu::new("m", vec![format!("3 {}", "긴이름".repeat(20))], 0)
            .with_notes(vec!["/srv/some/where".into()])
            .keeping_end_after(2);
        let t = text(&draw(&m, 30, 6));
        assert!(t.contains("│ 3 긴이름"), "{t}");
        assert!(t.contains('…'), "{t}");
    }

    #[test]
    fn a_cut_keeps_the_number_in_front() {
        let m = Menu::new("m", vec![format!("3 /{}/end", "x".repeat(60))], 0).keeping_end_after(2);
        let t = text(&draw(&m, 40, 6));
        assert!(t.contains("│ 3 …xx") && t.contains("x/end│"), "{t}");
    }

    #[test]
    fn notes_are_dimmed_and_a_rule_is_a_line() {
        let th = th();
        let m = Menu::new(
            "Hotlist",
            vec!["+ Add".into(), "1 집".into(), "─".into(), "2 ~/b".into()],
            3,
        )
        .with_notes(vec![
            String::new(),
            "~/문서/집".into(),
            String::new(),
            String::new(),
        ])
        .with_rules(vec![false, false, true, false]);
        let buf = draw(&m, 40, 10);
        let rows: Vec<String> = text(&buf).lines().map(String::from).collect();
        let top = rows.iter().position(|r| r.contains('┌')).unwrap();
        assert!(rows[top + 1].contains("│ + Add"), "{rows:?}");
        assert!(rows[top + 2].contains("│ 1 집  ~/문서/집"), "{rows:?}");
        let rule = &rows[top + 3];
        assert!(rule.contains("│────") && rule.contains("────│"), "{rule}");
        assert!(rows[top + 4].contains("│ 2 ~/b"), "{rows:?}");
        // the note is dim, the label is not; the cursor row is one block
        let row = |needle: &str| {
            (0..10u16)
                .find(|&y| {
                    (0..40u16)
                        .map(|x| buf[(x, y)].symbol())
                        .collect::<String>()
                        .contains(needle)
                })
                .unwrap()
        };
        let y = row("1 집");
        let nx = (0..40u16).find(|&x| buf[(x, y)].symbol() == "~").unwrap();
        assert_eq!(buf[(nx, y)].fg, th.hidden);
        let lx = (0..40u16).find(|&x| buf[(x, y)].symbol() == "1").unwrap();
        assert_eq!(buf[(lx, y)].fg, th.dialog_fg);
        let yc = row("2 ~/b");
        assert_eq!(buf[(lx, yc)].bg, th.cursor_bg);
        assert_eq!(buf[(nx, row("│───"))].fg, th.hidden, "a rule is dim");
    }

    #[test]
    fn a_long_note_gives_way_before_the_label() {
        let m = Menu::new("m", vec!["1 짧은 이름".into()], 0)
            .with_notes(vec![format!("/{}/끝", "x".repeat(60))]);
        let t = text(&draw(&m, 40, 6));
        assert!(t.contains("1 짧은 이름  …"), "{t}");
        assert!(t.contains("/끝"), "{t}");
    }

    #[test]
    fn tiny_area_does_not_panic() {
        draw(&menu(5), 4, 2);
        draw(&menu(0), 40, 10);
    }
}

#[cfg(test)]
mod en_tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    #[test]
    fn english_menu_box_is_sized_and_aligned() {
        let th = crate::theme::builtin("mdir").unwrap();
        let m = Menu::new(
            "Menu",
            vec!["Reload config".into(), "Key settings".into()],
            0,
        );
        let mut t = Terminal::new(TestBackend::new(60, 10)).unwrap();
        t.draw(|f| render(f, f.area(), &m, &th)).unwrap();
        let buf = t.backend().buffer().clone();
        let row = |y: u16| (0..60u16).map(|x| buf[(x, y)].symbol()).collect::<String>();
        let rows: Vec<String> = (0..10).map(row).collect();
        let top = rows.iter().position(|r| r.contains("┌")).unwrap();
        assert!(rows[top].contains(" Menu "), "{:?}", rows[top]);
        assert!(
            rows[top + 1].contains("│ Reload config"),
            "{:?}",
            rows[top + 1]
        );
        assert!(
            rows[top + 2].contains("│ Key settings"),
            "{:?}",
            rows[top + 2]
        );
        assert!(rows[top + 3].contains("└"));
        let c = |r: &str, ch: char| r.chars().position(|x| x == ch).unwrap();
        assert_eq!(c(&rows[top], '┌'), c(&rows[top + 3], '└'));
    }
}
