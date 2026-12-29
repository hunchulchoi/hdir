//! Drawing the window of the plugins.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Paragraph};
use unicode_width::UnicodeWidthStr;

use super::PluginPane;
use super::table::Table;
use crate::compare_view::sanitize;
use crate::dialog::{wrap_exact, wrap_line};
use crate::i18n::{Lang, lang, t};
use crate::plugin::catalog::{Mark, Row};
use crate::plugin::drawable;
use crate::plugin::output::State;
use crate::plugin::registry::Status;
use crate::spots;
use crate::theme::Theme;
use crate::ui::{fit_width, tail_width};

/// A column is not made narrower than this to fit the others.
const NARROWEST: usize = 4;
/// Lines of warnings and errors above or below the rows.
const NOTE_LINES: usize = 6;

pub fn render(frame: &mut Frame, area: Rect, pane: &mut PluginPane, theme: &Theme, hint: &str) {
    let area = area.intersection(frame.area());
    if area.width == 0 || area.height == 0 {
        return;
    }
    let base = Style::default().fg(theme.fg).bg(theme.preview_bg);
    let border = Style::default()
        .fg(theme.border_active)
        .bg(theme.preview_bg)
        .add_modifier(Modifier::BOLD);
    let room = usize::from(area.width).saturating_sub(2);
    // (a space on each side)
    let title = fit_width(
        &format!(" {} ", title_text(pane, room.saturating_sub(2))),
        room,
    );
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(border)
        .title(title.trim_end().to_string())
        .style(base);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let w = usize::from(inner.width);
    // the hint is below
    let height = usize::from(inner.height) - 1;
    let running = pane.running.as_ref().map(|r| r.0.clone());
    let mut lines = match pane.open.as_mut() {
        Some(table) if table.menu.is_some() => menu_lines(table, inner, height, theme),
        Some(table) => table_lines(table, inner, height, running, theme),
        None => list_lines(pane, inner, height, theme),
    };
    lines.truncate(height);
    while lines.len() < height {
        lines.push(Line::styled(" ".repeat(w), base));
    }
    let bar = Style::default().fg(theme.status_fg).bg(theme.status_bg);
    let typed = match &pane.open {
        Some(table) => table.typing.then_some(&table.filter),
        None => pane.list_typing.then_some(&pane.list_filter),
    };
    let foot = match typed {
        Some(filter) => crate::ui::typing_foot(
            " /",
            &sanitize(filter),
            t(" · Enter 확인 · Esc 지우기", " · Enter ok · Esc clear"),
            w,
        ),
        None => format!(" {hint}"),
    };
    lines.push(Line::styled(fit_width(&foot, w), bar));
    frame.render_widget(Paragraph::new(lines), inner);
}

/// What of a place is kept at least, however long the rest of the title.
const PLACE_LEAST: usize = 8;

fn title_text(pane: &PluginPane, room: usize) -> String {
    let Some(table) = &pane.open else {
        let name = t("플러그인", "Plugins");
        let (shown, all) = (pane.visible().len(), pane.listing.rows.len());
        return match all {
            0 => name.into(),
            n if pane.list_filter.is_empty() => format!("{name} · {n}"),
            n => format!("{name} · {shown}/{n} · /{}", sanitize(&pane.list_filter)),
        };
    };
    let mut tail = String::new();
    if table.listing.is_some() {
        let (shown, all) = (table.order.len(), table.rows().len());
        if table.filter.is_empty() {
            tail += &format!(" · {all}");
        } else {
            tail += &format!(" · {shown}/{all} · /{}", sanitize(&table.filter));
        }
    }
    if table.reading() {
        tail += &format!(" · {}", t("읽는 중", "loading"));
    }
    let mut title = table.title.clone();
    if !table.at.is_empty() {
        let used = title.width() + " · ".width() + tail.width();
        let least = room.saturating_sub(used).max(PLACE_LEAST);
        title += " · ";
        title += &tail_width(&drawable(&table.at), least);
    }
    title + &tail
}

fn list_lines(
    pane: &mut PluginPane,
    inner: Rect,
    height: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let w = usize::from(inner.width);
    let base = Style::default().fg(theme.fg).bg(theme.preview_bg);
    let warn = Style::default().fg(theme.error).bg(theme.preview_bg);
    let line = |text: &str, style| Line::styled(fit_width(&format!(" {text}"), w), style);
    let wrapped = |text: &str| wrap_line(text, w.saturating_sub(1));
    let mut lines: Vec<Line> = pane
        .found
        .warnings
        .iter()
        .flat_map(|m| wrapped(m))
        .map(|m| line(&m, warn))
        .collect();
    for (note, is_warning) in pane.registry_notes() {
        let style = if is_warning { warn } else { base };
        lines.extend(wrapped(&note).iter().map(|m| line(m, style)));
    }
    let visible = pane.visible();
    if visible.is_empty() {
        let (why, folder) = pane.nothing();
        lines.push(line(&why, base));
        if let Some(folder) = folder {
            let shown = crate::search_view::escaped(&folder.to_string_lossy());
            lines.extend(
                wrap_exact(&shown, w.saturating_sub(1))
                    .iter()
                    .map(|m| line(m, base)),
            );
            let readme = t(
                "만드는 법은 README의 플러그인 설명에 있음",
                "README describes how to make one",
            );
            lines.extend(wrapped(readme).iter().map(|m| line(m, base)));
        }
        return lines;
    }
    let of = |row: &Row| {
        let dir = row.dir.as_ref()?;
        pane.found.plugins.iter().find(|p| p.dir == *dir)
    };
    // what is said about the plugin under the cursor, below the list
    let detail: Vec<Line> = pane.current().map_or_else(Vec::new, |row| {
        let mut said: Vec<(String, Style)> = Vec::new();
        if let Some(p) = of(row) {
            let errors = p.manifest.as_ref().err().into_iter();
            said.extend(errors.chain(&p.warnings).map(|m| (m.clone(), warn)));
        }
        if let Some(why) = &row.withdrawn {
            said.push((crate::tr!("철회: {why}", "withdrawn: {why}"), warn));
        }
        let about = match lang() {
            Lang::Ko => &row.about.0,
            Lang::En => &row.about.1,
        };
        if !about.is_empty() {
            said.push((about.clone(), base));
        }
        if !row.needs.is_empty() {
            let needs = row.needs.join(", ");
            said.push((
                crate::tr!("필요한 프로그램: {needs}", "needs: {needs}"),
                base,
            ));
        }
        said.iter()
            .flat_map(|(m, style)| wrapped(m).into_iter().map(|m| (m, *style)))
            .take(NOTE_LINES.min(height / 2))
            .map(|(m, style)| line(&m, style))
            .collect()
    });
    let count = visible.len();
    let all = &pane.listing.rows;
    let widest = |of: &dyn Fn(&Row) -> usize| all.iter().map(of).max().unwrap_or(0);
    let name_width = widest(&|r| r.name.width()).min(w / 3).max(NARROWEST);
    let status_width = widest(&|r| r.mark.map_or(0, |m| mark_label(m).width()));
    let version_width = widest(&|r| version_text(r).width());
    let texts: Vec<(String, Style)> = visible
        .iter()
        .map(|&i| {
            let row = &all[i];
            let plugin = of(row);
            let what = match plugin.map(|p| (&p.manifest, &p.warnings)) {
                Some((Err(why), _)) => format!("x {why}"),
                Some((Ok(m), warnings)) if warnings.is_empty() => format!("  {}", m.title),
                Some((Ok(m), _)) => format!("! {}", m.title),
                None => format!("  {}", row.title),
            };
            let bad = plugin.is_some_and(|p| p.manifest.is_err())
                || row.mark == Some(Mark::Is(Status::Withdrawn));
            let mut text = fit_width(&row.name, name_width);
            // (without a registry the list is as it always was)
            if status_width > 0 {
                let status = row.mark.map_or("", mark_label);
                text += &format!(" {}", fit_width(status, status_width));
                text += &format!(" {}", fit_width(&version_text(row), version_width));
            }
            let style = if bad { warn } else { base };
            (format!("{text} {what}"), style)
        })
        .collect();
    let rows = height.saturating_sub(lines.len() + detail.len()).max(1);
    pane.page = rows;
    pane.top = crate::ui::visible_offset(pane.cursor, pane.top, rows);
    let list = spots::rows(inner, lines.len(), rows.min(height));
    spots::note_lines(list, pane.top, pane.cursor, count);
    for (i, (text, style)) in texts.iter().enumerate().skip(pane.top).take(rows) {
        let style = if i == pane.cursor {
            Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg)
        } else {
            *style
        };
        lines.push(line(text, style));
    }
    lines.extend(detail);
    lines
}

fn mark_label(mark: Mark) -> &'static str {
    match mark {
        Mark::Is(status) => crate::plugin::command::label(status),
        Mark::NotForOs => t("이 OS용 아님", "not for this OS"),
    }
}

/// Installed, and after an arrow what the registry has instead.
fn version_text(row: &Row) -> String {
    match (&row.installed, &row.available) {
        (Some(have), Some(there)) if have != there => format!("{have}→{there}"),
        (Some(version), _) | (None, Some(version)) => version.clone(),
        (None, None) => String::new(),
    }
}

/// What stands above the rows.
fn notes(
    table: &Table,
    running: Option<String>,
    width: usize,
    theme: &Theme,
) -> Vec<(String, Color)> {
    let mut notes: Vec<(String, Color)> = Vec::new();
    if let Some(title) = running {
        let said = crate::tr!("실행 중: {title}", "Running: {title}");
        notes.push((said, theme.fg));
    }
    if table.stale {
        let old = t("오래된 목록", "old list");
        notes.push((format!("! {old}"), theme.error));
    }
    if let Some(why) = &table.error {
        notes.push((why.clone(), theme.error));
    } else if table.declined {
        let no = t(
            "허락하지 않아 실행하지 않음 (r: 다시 묻기)",
            "Not allowed, not run (r: ask again)",
        );
        notes.push((no.into(), theme.error));
    }
    if let Some(listing) = &table.listing {
        notes.extend(listing.note.iter().map(|n| (n.clone(), theme.fg)));
        notes.extend(listing.notices().into_iter().map(|n| (n, theme.error)));
    }
    notes.extend(table.warnings.iter().map(|n| (n.clone(), theme.error)));
    notes
        .into_iter()
        .flat_map(|(text, color)| {
            wrap_line(&text, width.saturating_sub(1))
                .into_iter()
                .map(move |line| (line, color))
        })
        .collect()
}

/// `widths` cut down, the widest first, until the columns and their gaps fit
/// in `room`.
fn fitted(widths: &[usize], room: usize) -> Vec<usize> {
    let room = room.saturating_sub(2 * widths.len().saturating_sub(1));
    let total = |most: usize| widths.iter().map(|&w| w.min(most)).sum::<usize>();
    let (mut low, mut high) = (NARROWEST, widths.iter().copied().max().unwrap_or(0));
    if total(high) <= room {
        return widths.to_vec();
    }
    while low < high {
        let middle = (low + high).div_ceil(2);
        if total(middle) <= room {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    widths.iter().map(|&w| w.min(low)).collect()
}

fn joined<'a>(mark: char, cells: impl Iterator<Item = &'a str>, widths: &[usize]) -> String {
    let cells: Vec<String> = cells
        .chain(std::iter::repeat(""))
        .zip(widths)
        .map(|(cell, &w)| fit_width(cell, w))
        .collect();
    format!("{mark} {}", cells.join("  "))
}

/// The actions of the row, with their keys.
fn menu_lines(table: &mut Table, inner: Rect, height: usize, theme: &Theme) -> Vec<Line<'static>> {
    let w = usize::from(inner.width);
    let base = Style::default().fg(theme.fg).bg(theme.preview_bg);
    let Some(menu) = table.menu.as_mut() else {
        return Vec::new();
    };
    let head = match &menu.row {
        Some(row) => crate::tr!("동작: {}", "Actions: {}", drawable(&row.id)),
        None => t("동작", "Actions").to_string(),
    };
    let bold = base.add_modifier(Modifier::BOLD);
    let mut lines = vec![Line::styled(fit_width(&format!(" {head}"), w), bold)];
    let rows = height.saturating_sub(1).max(1);
    menu.top = crate::ui::visible_offset(menu.cursor, menu.top, rows);
    let list = spots::rows(inner, 1, height.saturating_sub(1));
    spots::note_lines(list, menu.top, menu.cursor, menu.actions.len());
    let shown = menu.actions.iter().enumerate().skip(menu.top).take(rows);
    lines.extend(shown.map(|(i, a)| {
        let style = if i == menu.cursor {
            Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg)
        } else {
            base
        };
        let key = fit_width(&a.key.map(String::from).unwrap_or_default(), 2);
        Line::styled(fit_width(&format!(" {key} {}", a.title), w), style)
    }));
    lines
}

fn table_lines(
    table: &mut Table,
    inner: Rect,
    height: usize,
    running: Option<String>,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let w = usize::from(inner.width);
    let base = Style::default().fg(theme.fg).bg(theme.preview_bg);
    let mut notes = notes(table, running, w, theme);
    if !table.order.is_empty() {
        notes.truncate(NOTE_LINES.min(height / 2));
    }
    let mut lines: Vec<Line> = notes
        .into_iter()
        .map(|(text, color)| Line::styled(fit_width(&format!(" {text}"), w), base.fg(color)))
        .collect();
    let widths = fitted(&table.widths, w.saturating_sub(2));
    if !table.columns.is_empty() {
        let header = joined(' ', table.columns.iter().map(String::as_str), &widths);
        let bold = base.add_modifier(Modifier::BOLD);
        lines.push(Line::styled(fit_width(&header, w), bold));
    }
    if table.order.is_empty() {
        let why = if table.reading() {
            t("읽는 중…", "Loading…")
        } else if table.listing.is_none() {
            ""
        } else if !table.filter.is_empty() {
            t("일치하는 항목 없음", "Nothing matches")
        } else {
            t("항목이 없음", "No rows")
        };
        lines.push(Line::styled(fit_width(&format!(" {why}"), w), base));
        return lines;
    }
    let rows = height.saturating_sub(lines.len()).max(1);
    table.page = rows;
    table.top = crate::ui::visible_offset(table.cursor, table.top, rows);
    let list = spots::rows(inner, lines.len(), height.saturating_sub(lines.len()));
    spots::note_lines(list, table.top, table.cursor, table.order.len());
    for pos in table.top..(table.top + rows).min(table.order.len()) {
        let row = &table.rows()[table.order[pos]];
        let (mark, color) = match row.state {
            Some(State::Ok) => ('+', theme.exec),
            Some(State::Warn) => ('!', theme.symlink),
            Some(State::Error) => ('x', theme.error),
            Some(State::Off) => ('-', theme.hidden),
            None => (' ', theme.fg),
        };
        let style = if pos == table.cursor {
            Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg)
        } else {
            base.fg(color)
        };
        let text = joined(mark, row.cells.iter().map(String::as_str), &widths);
        lines.push(Line::styled(fit_width(&text, w), style));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_widest_columns_give_way_first() {
        assert_eq!(fitted(&[3, 5], 40), [3, 5]);
        assert_eq!(fitted(&[30, 5, 40], 29), [10, 5, 10]);
        assert_eq!(fitted(&[30, 30], 3), [4, 4]);
        assert!(fitted(&[], 10).is_empty());
    }
}
