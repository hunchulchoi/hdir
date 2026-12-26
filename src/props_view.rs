//! Drawing the properties popup.

use crate::spots::{self, Spot};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::compare_view::{sanitize, sanitize_fit};
use crate::dialog::centered;
use crate::i18n::t;
use crate::props::Popup;
use crate::theme::Theme;

/// Widest the box gets.
const MAX_BOX_W: usize = 76;
/// Narrowest it gets when the screen allows.
const MIN_BOX_W: usize = 40;
/// Widest the label column gets.
const MAX_LABEL_W: usize = 16;

/// `s` cut into lines of at most `width` columns (a wide character that does
/// not fit starts the next line). An empty value is one empty line.
pub fn wrap_value(s: &str, width: usize) -> Vec<String> {
    if width == 0 || s.is_empty() {
        return vec![s.to_string()];
    }
    let mut lines = Vec::new();
    let mut cur = String::new();
    let mut cols = 0;
    for c in s.chars() {
        let w = c.width().unwrap_or(0);
        if cols + w > width && !cur.is_empty() {
            lines.push(std::mem::take(&mut cur));
            cols = 0;
        }
        cur.push(c);
        cols += w;
    }
    lines.push(cur);
    lines
}

/// Draw `popup` centered over the screen; stores how many rows fit.
pub fn render(frame: &mut Frame, popup: &mut Popup, theme: &Theme) {
    let area = frame.area();
    let rows = popup.table();
    let label_w = rows
        .iter()
        .map(|((l, _), _)| l.width())
        .max()
        .unwrap_or(0)
        .min(MAX_LABEL_W);
    // a count row is as wide as it may become: the box does not grow with
    // the numbers
    let value_w = rows
        .iter()
        .map(|((_, v), room)| {
            let widest = room.as_ref().map_or(0, |r| r.widest.width());
            v.width().max(widest)
        })
        .max()
        .unwrap_or(0);
    let want = (label_w + 3 + value_w + 4).clamp(MIN_BOX_W, MAX_BOX_W);
    let box_w = want.min(area.width as usize);
    // the text columns: the box minus its border and one column of padding
    let text_w = box_w.saturating_sub(4);
    let label_w = label_w.min(text_w.saturating_sub(3) / 2);
    let value_w = text_w.saturating_sub(label_w + 3);

    // one screen line per piece of a value; a continuation has no label
    let mut table: Vec<(String, String)> = Vec::new();
    let mut counted_to = None;
    for ((label, value), room) in &rows {
        let mut pieces = wrap_value(&sanitize(value), value_w);
        // and, while it counts, as high
        if let Some(room) = room
            && room.hold
        {
            let high = wrap_value(&room.widest, value_w).len();
            pieces.resize(pieces.len().max(high), String::new());
        }
        for (n, piece) in pieces.into_iter().enumerate() {
            let label = if n == 0 { label.clone() } else { String::new() };
            table.push((label, piece));
        }
        if room.is_some() {
            counted_to = Some(table.len());
        }
    }
    // the notes come above what was scrolled to: it stays on screen
    if let (Some(was), Some(now)) = (popup.counted_to, counted_to)
        && popup.scroll >= was
    {
        popup.scroll = popup.scroll - was + now;
    }
    popup.counted_to = counted_to;
    let box_h = (table.len() + 2).min(area.height as usize) as u16;
    let rect = centered(area, box_w as u16, box_h);

    let base = Style::default().fg(theme.dialog_fg).bg(theme.dialog_bg);
    let accent = Style::default().fg(theme.title).bg(theme.dialog_bg);
    let hint = t(" ↑↓ 스크롤 · Esc 닫기 ", " ↑↓ scroll · Esc close ");
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(accent)
        .title(Span::styled(
            format!(" {} ", t("속성", "Properties")),
            accent,
        ))
        .title_bottom(Span::styled(hint, accent))
        .style(base);
    let inner = block.inner(rect);
    crate::dialog::clear(frame, rect);
    frame.render_widget(block, rect);

    spots::note(inner, Spot::Turns);
    let visible = inner.height as usize;
    popup.height = visible;
    popup.lines = table.len();
    popup.scroll = popup.scroll.min(table.len().saturating_sub(visible));
    let text = Rect::new(
        inner.x.saturating_add(1),
        inner.y,
        inner.width.saturating_sub(2),
        inner.height,
    );
    let lines: Vec<Line> = table
        .iter()
        .skip(popup.scroll)
        .take(visible)
        .map(|(l, v)| {
            Line::from(vec![
                Span::styled(sanitize_fit(l, label_w), accent),
                Span::styled(" │ ", accent),
                Span::styled(sanitize_fit(v, value_w), base),
            ])
        })
        .collect();
    frame.render_widget(Paragraph::new(lines).style(base), text);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::props::{Popup, Row};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use unicode_width::UnicodeWidthStr;

    fn popup(rows: &[(&str, &str)]) -> Popup {
        Popup {
            rows: rows
                .iter()
                .map(|(l, v)| (l.to_string(), v.to_string()))
                .collect::<Vec<Row>>(),
            ..Popup::default()
        }
    }

    fn draw(p: &mut Popup, w: u16, h: u16) -> Vec<String> {
        let theme = crate::theme::builtin("mdir").unwrap();
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| render(f, p, &theme)).unwrap();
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
                row
            })
            .collect()
    }

    fn sample() -> Popup {
        popup(&[
            ("Name", "a.txt"),
            ("Path", "/home/u/a.txt"),
            ("Type", "File"),
            ("Size", "1.5K (1536 bytes)"),
            ("Permissions", "0644 (-rw-r--r--)"),
        ])
    }

    #[test]
    fn a_normal_terminal_shows_a_centered_bordered_two_column_table() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let mut p = sample();
            let rows = draw(&mut p, 80, 24);
            let top = rows.iter().position(|r| r.contains("┌")).expect("border");
            assert!(rows[top].contains("Properties"), "{}", rows[top]);
            let line = |s: &str| rows.iter().find(|r| r.contains(s)).expect(s).clone();
            assert!(line("Name").contains("│ a.txt"), "{}", line("Name"));
            assert!(line("Permissions").contains("0644 (-rw-r--r--)"));
            // centered: equal space left and right of the box
            let l = rows[top].chars().take_while(|c| *c == ' ').count();
            let r = rows[top].chars().rev().take_while(|c| *c == ' ').count();
            assert!(l.abs_diff(r) <= 1, "{l} {r}");
            assert!(top > 3 && top < 12, "vertically centered: {top}");
            assert_eq!(p.height, 5);
        });
    }

    #[test]
    fn a_narrow_terminal_fits_and_scrolls() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let mut p = popup(
                &(0..30)
                    .map(|i| (format!("Label{i}"), format!("value {i}")))
                    .collect::<Vec<_>>()
                    .iter()
                    .map(|(a, b)| (a.as_str(), b.as_str()))
                    .collect::<Vec<_>>(),
            );
            let rows = draw(&mut p, 40, 12);
            assert!(rows.iter().all(|r| r.width() <= 40));
            assert!(rows.iter().any(|r| r.contains("Label0")));
            assert!(!rows.iter().any(|r| r.contains("Label29")));
            assert_eq!(p.height, 10, "12 rows minus the border");
            p.scroll = 1000;
            let rows = draw(&mut p, 40, 12);
            assert_eq!(p.scroll, 20, "clamped to the end");
            assert!(rows.iter().any(|r| r.contains("Label29")), "{rows:?}");
            assert!(!rows.iter().any(|r| r.contains("Label0 ")));
        });
    }

    /// The (label, value) cells of the box lines on screen, top to bottom.
    fn cells(rows: &[String]) -> Vec<(String, String)> {
        rows.iter()
            .filter(|r| r.trim_start().starts_with('│'))
            .filter_map(|r| {
                let first = r.find('│')?;
                let last = r.rfind('│')?;
                let inner = r.get(first + '│'.len_utf8()..last)?;
                let (l, v) = inner.split_once(" │ ")?;
                Some((l.trim().to_string(), v.trim_end().trim_start().to_string()))
            })
            .collect()
    }

    /// The value of the row labeled `label`, its wrapped lines joined.
    fn joined(cells: &[(String, String)], label: &str) -> String {
        let start = cells.iter().position(|(l, _)| l == label).expect(label);
        let mut out = cells[start].1.clone();
        for (l, v) in &cells[start + 1..] {
            if !l.is_empty() {
                break;
            }
            out.push_str(v);
        }
        out
    }

    #[test]
    fn wrap_value_cuts_by_columns_and_keeps_every_character() {
        assert_eq!(wrap_value("abcdefg", 3), ["abc", "def", "g"]);
        assert_eq!(wrap_value("abc", 3), ["abc"]);
        assert_eq!(wrap_value("", 5), [""]);
        // two columns per Hangul syllable: a syllable never straddles a line
        assert_eq!(wrap_value("가나다라마", 5), ["가나", "다라", "마"]);
        assert_eq!(wrap_value("a가나", 4), ["a가", "나"]);
        assert_eq!(
            wrap_value("가나", 1),
            ["가", "나"],
            "wider than the line: alone"
        );
        let long = "/가/b/".repeat(40);
        for w in [1, 2, 7, 33] {
            let lines = wrap_value(&long, w);
            assert_eq!(lines.concat(), long, "{w}");
            assert!(lines.iter().all(|l| l.width() <= w.max(2)), "{w}");
        }
        assert_eq!(wrap_value("abc", 0), ["abc"], "no width: not cut");
    }

    #[test]
    fn a_long_path_wraps_so_the_file_name_stays_visible() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let path =
                "/home/user/projects/very/deep/directory/tree/with/many/parts/final-file-name.txt";
            let mut p = popup(&[("Name", "final-file-name.txt"), ("Path", path)]);
            let rows = draw(&mut p, 50, 14);
            assert!(rows.iter().all(|r| r.width() <= 50));
            let c = cells(&rows);
            assert_eq!(joined(&c, "Path"), path, "{rows:#?}");
            assert!(
                c.iter().any(|(l, v)| l.is_empty() && !v.is_empty()),
                "continuation lines have a blank label: {c:?}"
            );
            assert_eq!(p.lines, 1 + c.len() - 1, "name row + wrapped path rows");
        });
    }

    #[test]
    fn a_long_korean_value_wraps_by_display_width_inside_the_box() {
        crate::i18n::with_lang(crate::i18n::Lang::Ko, || {
            let long = "아주긴한글폴더이름/".repeat(8) + "끝파일.txt";
            let mut p = popup(&[("이름", "짧음"), ("경로", long.as_str())]);
            let rows = draw(&mut p, 60, 16);
            assert!(rows.iter().all(|r| r.width() <= 60), "{rows:#?}");
            let c = cells(&rows);
            assert_eq!(joined(&c, "경로"), long, "{rows:#?}");
            assert!(!rows.iter().any(|r| r.contains('…')));
            assert!(rows.iter().any(|r| r.contains("속성")));
            // every box line is closed by the border, however wide the glyphs
            assert!(
                rows.iter()
                    .filter(|r| r.contains("│ "))
                    .all(|r| r.trim_end().ends_with('│')),
                "{rows:#?}"
            );
        });
    }

    #[test]
    fn wrapped_lines_scroll_with_the_table_in_a_narrow_terminal() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let one = "x".repeat(150) + "FIRST-END";
            let two = "y".repeat(150) + "SECOND-END";
            let mut p = popup(&[("Path", one.as_str()), ("Real path", two.as_str())]);
            let rows = draw(&mut p, 40, 12);
            assert!(p.lines > p.height, "{} lines, {} fit", p.lines, p.height);
            assert_eq!(p.height, 10);
            assert!(rows.iter().any(|r| r.contains("FIRST-END")), "{rows:#?}");
            assert!(!rows.iter().any(|r| r.contains("SECOND-END")));
            p.scroll = 1000;
            let rows = draw(&mut p, 40, 12);
            assert_eq!(p.scroll, p.lines - p.height);
            assert!(rows.iter().any(|r| r.contains("SECOND-END")), "{rows:#?}");
            // scrolling one line moves the text up by one line
            p.scroll = 0;
            let first = cells(&draw(&mut p, 40, 12));
            p.scroll = 1;
            let second = cells(&draw(&mut p, 40, 12));
            assert_eq!(first[1].1, second[0].1);
        });
    }

    #[test]
    fn a_tiny_terminal_does_not_panic() {
        let mut p = sample();
        for (w, h) in [(1, 1), (5, 3), (12, 4), (30, 2)] {
            draw(&mut p, w, h);
        }
    }

    #[test]
    fn the_reading_row_shows_while_loading() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let mut p = sample();
            p.loading = true;
            let rows = draw(&mut p, 80, 24);
            assert!(rows.iter().any(|r| r.contains("Reading…")), "{rows:?}");
        });
    }
}
