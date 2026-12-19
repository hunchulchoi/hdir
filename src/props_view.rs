//! Drawing the properties popup.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::compare_view::sanitize_fit;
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

/// Draw `popup` centered over the screen; stores how many rows fit.
pub fn render(frame: &mut Frame, popup: &mut Popup, theme: &Theme) {
    let area = frame.area();
    let rows = popup.display_rows();
    let label_w = rows
        .iter()
        .map(|(l, _)| l.width())
        .max()
        .unwrap_or(0)
        .min(MAX_LABEL_W);
    let value_w = rows.iter().map(|(_, v)| v.width()).max().unwrap_or(0);
    let want = (label_w + 3 + value_w + 4).clamp(MIN_BOX_W, MAX_BOX_W);
    let box_w = want.min(area.width as usize) as u16;
    let box_h = (rows.len() + 2).min(area.height as usize) as u16;
    let rect = centered(area, box_w, box_h);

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
    frame.render_widget(Clear, rect);
    frame.render_widget(block, rect);

    let visible = inner.height as usize;
    popup.height = visible;
    popup.scroll = popup.scroll.min(rows.len().saturating_sub(visible));
    // one column of padding inside the border
    let text = Rect::new(
        inner.x.saturating_add(1),
        inner.y,
        inner.width.saturating_sub(2),
        inner.height,
    );
    let text_w = text.width as usize;
    let label_w = label_w.min(text_w.saturating_sub(3) / 2);
    let value_w = text_w.saturating_sub(label_w + 3);
    let lines: Vec<Line> = rows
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

    #[test]
    fn a_long_korean_value_is_cut_with_an_ellipsis_inside_the_box() {
        crate::i18n::with_lang(crate::i18n::Lang::Ko, || {
            let long = "아주긴한글폴더이름/".repeat(20);
            let mut p = popup(&[("이름", "짧음"), ("경로", long.as_str())]);
            let rows = draw(&mut p, 60, 12);
            assert!(rows.iter().all(|r| r.width() <= 60));
            let line = rows.iter().find(|r| r.contains("경로")).unwrap();
            assert!(line.contains('…'), "{line}");
            assert!(line.trim_end().ends_with('│'), "{line}");
            assert!(rows.iter().any(|r| r.contains("속성")));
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
