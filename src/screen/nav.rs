//! The ways around the help box (HDIR-494): Tab goes from the plain keys to
//! those of the leader key, the list on the left picks a topic, and a cursor
//! goes over the entries of the table.

use std::ops::Range;

use super::*;

/// Columns inside the box from which on there is a list beside the table.
const LISTED: u16 = 60;
/// The list takes at most this many columns, and no more than a third of the
/// box.
const LIST_MOST: usize = 36;

/// One of the sets of keys that Tab goes through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Set {
    pub name: String,
    pub sections: Vec<Section>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Nav {
    /// Never empty.
    sets: Vec<Set>,
    set: usize,
    /// How many entries of each set the search finds; empty without one.
    found: Vec<usize>,
    /// The section shown, counted in the set without the search; `None` is
    /// all of them.
    topic: Option<usize>,
    /// The arrows are in the list, not in the table.
    on_list: bool,
    /// There was room for the list in the last picture.
    listed: bool,
    /// The first line of the list in the last picture.
    list_top: usize,
    /// The entry with the cursor, as [`Drawn::rows`] counts.
    cursor: Option<usize>,
    /// The column the cursor came from: going up or down leads back to it
    /// after a line that has nothing there.
    column: usize,
}

impl Nav {
    pub(super) fn new(sets: Vec<Set>) -> Self {
        Self {
            sets,
            set: 0,
            found: Vec::new(),
            topic: None,
            on_list: true,
            listed: true,
            list_top: 0,
            cursor: None,
            column: 0,
        }
    }

    pub(super) fn sections(&self) -> &[Section] {
        self.sets.get(self.set).map_or(&[], |s| &s.sections)
    }

    pub(super) fn topic(&self) -> Option<usize> {
        self.topic
    }

    /// Count what `query` finds in each set.
    pub(super) fn count(&mut self, query: &str) {
        self.found.clear();
        if !query.is_empty() {
            let found = |s: &Set| help_table::filter(&s.sections, query).1;
            self.found = self.sets.iter().map(found).collect();
        }
    }

    /// Back to all topics. The arrows go over what `query` finds, and without
    /// a search through the list.
    pub(super) fn start(&mut self, query: &str) {
        self.topic = None;
        self.on_list = query.is_empty();
        self.leave_entry();
    }

    fn leave_entry(&mut self) {
        self.cursor = None;
        self.column = 0;
    }

    /// Where Tab goes.
    fn other(&self) -> Option<(usize, &Set)> {
        let next = (self.set + 1) % self.sets.len().max(1);
        let set = self.sets.get(next).filter(|_| next != self.set)?;
        Some((next, set))
    }

    fn list_has_keys(&self) -> bool {
        self.on_list && self.listed
    }
}

impl TextScreen {
    /// The help box: `sets` of keys to go through with Tab.
    pub fn help(title: &str, sets: Vec<Set>) -> Self {
        let nav = Nav::new(sets);
        Self {
            modal: true,
            lines: help_table::to_lines(nav.sections()),
            nav: Some(nav),
            ..Self::new(title, Vec::new(), String::new())
        }
    }

    /// The topics to choose from, as (section, name); the first is all.
    fn topics(&self) -> Vec<(Option<usize>, String)> {
        let sections = self.offered();
        let named = sections.iter().enumerate().filter_map(|(i, s)| {
            let of = self.filtered.as_ref().map_or(i, |f| f.from[i]);
            (!s.title.is_empty()).then(|| (Some(of), help_table::clean(&s.title)))
        });
        std::iter::once((None, t("전체", "All").to_string()))
            .chain(named)
            .collect()
    }

    /// Tab: the other keys, with the same search.
    pub(super) fn next_set(&mut self) {
        let Some(nav) = self.nav.as_mut() else {
            return;
        };
        let Some((next, _)) = nav.other() else {
            return;
        };
        nav.set = next;
        self.lines = help_table::to_lines(nav.sections());
        self.refilter();
    }

    /// Enter goes from the list into the table.
    pub(super) fn enter_goes_in(&self) -> bool {
        self.nav.as_ref().is_some_and(Nav::list_has_keys)
    }

    /// Other sets come in: the place stays, by the names in it.
    pub(super) fn renew_sets(&mut self, sets: Vec<Set>) {
        let topic = self.topic_name();
        let Some(nav) = self.nav.as_mut() else {
            return;
        };
        nav.set = if nav.set < sets.len() { nav.set } else { 0 };
        nav.sets = sets;
        self.lines = help_table::to_lines(nav.sections());
        self.filter();
        let same = self.topics().into_iter().find(|(_, name)| *name == topic);
        if let Some(nav) = self.nav.as_mut() {
            nav.topic = same.and_then(|(of, _)| of);
        }
    }

    /// The name of the topic shown.
    pub(super) fn topic_name(&self) -> String {
        let topic = self.nav.as_ref().and_then(|n| n.topic);
        let mut topics = self.topics().into_iter();
        topics
            .find(|(of, _)| *of == topic)
            .map_or_else(String::new, |(_, name)| name)
    }

    /// The entry with the cursor.
    pub(super) fn cursor(&self) -> Option<usize> {
        self.nav.as_ref().and_then(|n| n.cursor)
    }

    /// The cursor onto what is now entry `row`.
    pub(super) fn set_cursor(&mut self, row: Option<usize>) {
        let column = row.and_then(|r| self.place(r)).map(|(_, c)| c.start);
        if let Some(nav) = self.nav.as_mut() {
            nav.cursor = row;
            nav.column = column.unwrap_or(0);
        }
    }

    /// The table that has the arrows gets a cursor, and it is in view.
    pub(super) fn settle_cursor(&mut self) {
        if self.nav.as_ref().is_none_or(Nav::list_has_keys) {
            return;
        }
        match self.cursor() {
            Some(_) => self.show_cursor(),
            None => self.cursor_near(self.scroll),
        }
    }

    /// The lines of an entry and its columns there.
    fn place(&self, row: usize) -> Option<(Range<usize>, Range<usize>)> {
        let of = |l: &Drawn| l.pairs.iter().find(|p| p.0 == row).map(|p| p.1.clone());
        let first = self.page.iter().position(|l| of(l).is_some())?;
        let lines = self.page[first..].iter().take_while(|l| of(l).is_some());
        Some((first..first + lines.count(), of(&self.page[first])?))
    }

    /// The entry of line `y` in the column the cursor came from, or in the
    /// next one before it.
    fn entry_on(&self, y: usize) -> Option<usize> {
        let column = self.nav.as_ref()?.column;
        let pairs = &self.page.get(y)?.pairs;
        let here = pairs.iter().rev().find(|p| p.1.start <= column);
        here.or(pairs.first()).map(|p| p.0)
    }

    /// The first entry from line `y` down.
    fn entry_from(&self, y: usize) -> Option<usize> {
        (y..self.page.len()).find_map(|y| self.entry_on(y))
    }

    /// The last entry above line `y`.
    fn entry_above(&self, y: usize) -> Option<usize> {
        (0..y.min(self.page.len()))
            .rev()
            .find_map(|y| self.entry_on(y))
    }

    /// Turn the page so far that the cursor is in view, and what stands over
    /// its entry when that is a name or a note.
    fn show_cursor(&mut self) {
        let Some((lines, _)) = self.cursor().and_then(|row| self.place(row)) else {
            return;
        };
        let mut top = lines.start;
        while top > 0 && self.page[top - 1].pairs.is_empty() && lines.end + 1 - top < self.rows {
            top -= 1;
        }
        let low = lines.end.saturating_sub(self.rows);
        self.scroll = self.scroll.max(low).min(top).min(self.max_scroll());
    }

    /// An arrow, a page key, Home or End in the help box.
    pub(super) fn go(&mut self, action: Action) {
        let on_list = self.nav.as_ref().is_some_and(Nav::list_has_keys);
        if let Some(nav) = self.nav.as_mut().filter(|n| !n.listed) {
            // (they are in the table, also when a wider box brings the list)
            nav.on_list = false;
        }
        match action {
            Action::PageUp => self.turn_page(false, on_list),
            Action::PageDown => self.turn_page(true, on_list),
            Action::ScrollRight if on_list => {
                if let Some(nav) = self.nav.as_mut() {
                    nav.on_list = false;
                }
                self.settle_cursor();
            }
            Action::ScrollLeft if on_list => {}
            Action::ScrollLeft => self.go_aside(false),
            Action::ScrollRight => self.go_aside(true),
            _ if on_list => self.go_topic(action),
            Action::CursorUp => self.go_entry(false),
            Action::CursorDown => self.go_entry(true),
            Action::Home => {
                self.scroll = 0;
                let first = self.page.iter().find_map(|l| l.pairs.first());
                self.cursor_at_end(first.map(|p| p.0));
            }
            Action::End => {
                self.scroll = self.max_scroll();
                // (in the last line, that of its last column)
                let last = self.page.iter().rev().find_map(|l| l.pairs.last());
                self.cursor_at_end(last.map(|p| p.0));
            }
            _ => {}
        }
    }

    /// The cursor onto the first or last entry, unless notes keep it out of
    /// view.
    fn cursor_at_end(&mut self, row: Option<usize>) {
        let view = self.view();
        let place = row.and_then(|r| self.place(r));
        let seen = place.is_some_and(|(l, _)| l.start < view.end && l.end > view.start);
        self.set_cursor(row.filter(|_| seen));
    }

    fn go_topic(&mut self, action: Action) {
        let topics = self.topics();
        let now = self.nav.as_ref().and_then(|n| n.topic);
        let at = topics.iter().position(|(of, _)| *of == now).unwrap_or(0);
        let last = topics.len() - 1;
        let to = match action {
            Action::CursorUp => at.saturating_sub(1),
            Action::CursorDown => (at + 1).min(last),
            Action::Home => 0,
            Action::End => last,
            _ => at,
        };
        self.pick_topic(to);
    }

    /// The wheel over the list.
    pub fn next_topic(&mut self, down: bool) -> bool {
        if let Some(nav) = self.nav.as_mut() {
            nav.on_list = true;
        }
        self.go_topic(match down {
            true => Action::CursorDown,
            false => Action::CursorUp,
        });
        true
    }

    /// Line `index` of the list, by an arrow or a press of the mouse.
    pub fn pick_topic(&mut self, index: usize) -> bool {
        let Some((of, _)) = self.topics().into_iter().nth(index) else {
            return false;
        };
        let Some(nav) = self.nav.as_mut() else {
            return false;
        };
        nav.on_list = true;
        if nav.topic != of {
            nav.topic = of;
            nav.leave_entry();
            self.scroll = 0;
            if let Some(width) = self.width {
                self.page = self.laid_out(width);
            }
        }
        true
    }

    /// One entry up or down; past the last one the page turns to its end.
    fn go_entry(&mut self, down: bool) {
        let at = self.cursor().and_then(|row| self.place(row));
        let next = match at {
            Some((lines, _)) if down => self.entry_from(lines.end),
            Some((lines, _)) => self.entry_above(lines.start),
            // (only notes in view)
            None if down => self.entry_from(self.scroll),
            None => self.entry_above(self.scroll),
        };
        match next {
            Some(row) => {
                // (the column stays the one it came from)
                if let Some(nav) = self.nav.as_mut() {
                    nav.cursor = Some(row);
                }
                self.show_cursor();
            }
            None if down => self.scroll = (self.scroll + 1).min(self.max_scroll()),
            None => self.scroll = self.scroll.saturating_sub(1),
        }
    }

    /// The entry beside, in the same table; from the first column into the
    /// list.
    fn go_aside(&mut self, right: bool) {
        let next = self
            .cursor()
            .and_then(|row| self.place(row))
            .and_then(|(lines, columns)| {
                let beside = |l: &Drawn| {
                    let mut pairs = l.pairs.iter();
                    let next = match right {
                        true => pairs.find(|p| p.1.start > columns.start),
                        false => pairs.rfind(|p| p.1.start < columns.start),
                    };
                    next.map(|p| p.0)
                };
                // (from a last line without one, to the end of the shorter
                // column beside)
                self.page[..=lines.start]
                    .iter()
                    .rev()
                    .take_while(|l| !l.pairs.is_empty())
                    .find_map(beside)
            });
        match next {
            Some(row) => {
                self.set_cursor(Some(row));
                self.show_cursor();
            }
            None if !right => {
                if let Some(nav) = self.nav.as_mut().filter(|n| n.listed) {
                    nav.on_list = true;
                }
            }
            None => {}
        }
    }

    /// A page up or down. A cursor in the table goes along: to the entry in
    /// view that is nearest to where it would be, and where the page does not
    /// turn any more, to the first or last of them.
    fn turn_page(&mut self, down: bool, on_list: bool) {
        let was = self.scroll;
        let page = self.rows.max(1);
        self.scroll = match down {
            true => (was + page).min(self.max_scroll()),
            false => was.saturating_sub(page),
        };
        if on_list {
            return;
        }
        let at = self.cursor().and_then(|row| self.place(row));
        let at = at.map_or(was, |(lines, _)| lines.start);
        let to = match (down, self.scroll.abs_diff(was)) {
            (true, 0) => self.page.len(),
            (false, 0) => 0,
            (true, turned) => at + turned,
            (false, turned) => at.saturating_sub(turned),
        };
        self.cursor_near(to);
    }

    /// The wheel over the table: it turns, whoever has the arrows. A cursor
    /// that would leave the view goes to the entry nearest to it.
    pub fn roll(&mut self, down: bool) -> bool {
        if self.nav.is_none() {
            return false;
        }
        self.scroll = match down {
            true => (self.scroll + 1).min(self.max_scroll()),
            false => self.scroll.saturating_sub(1),
        };
        let at = self.cursor().and_then(|row| self.place(row));
        let view = self.view();
        let whole = at
            .as_ref()
            .is_some_and(|(l, _)| l.start >= view.start && l.end <= view.end);
        if !whole && self.nav.as_ref().is_some_and(|n| !n.list_has_keys()) {
            self.cursor_near(at.map_or(view.start, |(lines, _)| lines.start));
        }
        true
    }

    /// The lines of the page that are on the screen.
    fn view(&self) -> Range<usize> {
        self.scroll..(self.scroll + self.rows).min(self.page.len())
    }

    /// The cursor onto the entry in view nearest to line `y`: one that is
    /// seen whole, or else one that is seen in part. Among nothing but notes
    /// there is no cursor.
    fn cursor_near(&mut self, y: usize) {
        let view = self.view();
        let seen: Vec<(usize, Range<usize>)> = view
            .clone()
            .filter_map(|y| self.entry_on(y))
            .filter_map(|row| Some((row, self.place(row)?.0)))
            .collect();
        let near = |of: &&(usize, Range<usize>)| of.1.start.abs_diff(y);
        let whole = |of: &&(usize, Range<usize>)| of.1.start >= view.start && of.1.end <= view.end;
        let next = seen.iter().filter(whole).min_by_key(near);
        let next = next.or(seen.iter().min_by_key(near)).map(|of| of.0);
        // (the column stays the one the cursor came from)
        if let Some(nav) = self.nav.as_mut() {
            nav.cursor = next;
        }
    }

    /// Draw the tabs and the list where there is room, and say what is left
    /// of `inner` for the table (its search line included).
    pub(super) fn draw_around(
        &mut self,
        frame: &mut Frame,
        mut inner: Rect,
        base: Style,
        accent: Style,
        theme: &Theme,
    ) -> Rect {
        let id = self.id();
        let topics = self.topics();
        let Some(nav) = self.nav.as_mut() else {
            return inner;
        };
        if nav.other().is_some() && inner.height > 4 {
            let row = Rect { height: 1, ..inner };
            tabs(frame, row, nav, id, base, accent);
            inner.y += 1;
            inner.height -= 1;
        }
        // (of all topics, so that a search does not move the table)
        let names = nav.sections().iter().map(|s| s.title.width());
        let several = names.clone().count() > 1;
        let all = t("전체", "All").width();
        let widest = names.fold(all, usize::max) + 3;
        nav.listed = inner.width >= LISTED && several;
        if !nav.listed {
            return inner;
        }
        let most = LIST_MOST.min(usize::from(inner.width) / 3);
        let width = widest.min(most) as u16;
        let list = Rect {
            width,
            height: inner.height - 1,
            ..inner
        };
        let rows = usize::from(list.height);
        let at = topics.iter().position(|(of, _)| *of == nav.topic);
        let at = at.unwrap_or(0);
        nav.list_top = nav
            .list_top
            .max((at + 1).saturating_sub(rows))
            .min(at)
            .min(topics.len().saturating_sub(rows));
        spots::note(list, Spot::Turns);
        let shown = topics.iter().enumerate().skip(nav.list_top).take(rows);
        for (y, (i, (_, name))) in (list.y..).zip(shown) {
            let row = Rect {
                y,
                height: 1,
                ..list
            };
            let (mark, style) = match i == at {
                true if nav.on_list => ("▸", base.fg(theme.cursor_fg).bg(theme.cursor_bg)),
                true => ("▸", accent.add_modifier(Modifier::BOLD)),
                false => (" ", base),
            };
            let text = fit_width(&format!("{mark} {name}"), usize::from(width));
            frame.buffer_mut().set_string(row.x, y, text, style);
            spots::note(row, Spot::Pick(i));
        }
        inner.x += width + 1;
        inner.width -= width + 1;
        inner
    }

    /// Colour the entry with the cursor; the matches in it stay to be seen.
    pub(super) fn draw_cursor(&self, frame: &mut Frame, table: Rect, theme: &Theme) {
        if self.nav.as_ref().is_none_or(Nav::list_has_keys) {
            return;
        }
        let Some((lines, columns)) = self.cursor().and_then(|row| self.place(row)) else {
            return;
        };
        let on = Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg);
        let hit = Style::default().fg(theme.cursor_bg).bg(theme.cursor_fg);
        let shown = self.scroll..self.scroll + usize::from(table.height);
        for y in lines.filter(|y| shown.contains(y)) {
            let y = table.y + (y - self.scroll) as u16;
            for x in columns.clone().take_while(|&x| x < table.width.into()) {
                let Some(cell) = frame.buffer_mut().cell_mut((table.x + x as u16, y)) else {
                    continue;
                };
                let matched = cell.bg == theme.cursor_bg && cell.fg == theme.cursor_fg;
                cell.set_style(if matched { hit } else { on });
            }
        }
    }

    /// The keys, for the lower border, the least needed left out where there
    /// is no room for all in `width`.
    pub(super) fn keys_line(&self, width: usize) -> String {
        let nav = self.nav.as_ref();
        let on_list = nav.is_some_and(Nav::list_has_keys);
        let listed = nav.is_some_and(|n| n.listed);
        let close = match self.query.is_empty() {
            true => t("Esc 닫기", "Esc close"),
            false => t("Esc 검색 지움", "Esc clear search"),
        };
        let mut keys = vec![close.to_string()];
        if on_list {
            keys.push(t("↑↓ 주제", "↑↓ topic").into());
            keys.push(t("→ 항목으로", "→ entries").into());
        } else {
            keys.push(t("↑↓ 이동", "↑↓ move").into());
            if listed {
                keys.push(t("← 주제로", "← topics").into());
            }
        }
        if let Some((_, other)) = nav.and_then(Nav::other) {
            keys.push(format!("Tab {}", other.name));
        }
        if self.query.is_empty() {
            keys.push(t("글자 검색", "type to search").into());
        }
        while keys.len() > 1 && keys.join(" · ").width() + 2 > width {
            keys.pop();
        }
        // (how to close it comes last)
        keys.rotate_left(1);
        format!(" {} ", keys.join(" · "))
    }

    /// What stands in the table when nothing in it matches.
    pub(super) fn no_match_text(&self) -> String {
        let none = t("일치하는 항목 없음", "No matches");
        let others = self.nav.as_ref().and_then(|nav| {
            let (at, set) = nav.other()?;
            let n = nav.found.get(at).filter(|&&n| n > 0)?;
            Some(crate::tr!("Tab: {}에 {n}개", "Tab: {n} in {}", set.name))
        });
        match others {
            Some(others) => format!("{none} · {others}"),
            None => none.to_string(),
        }
    }

    /// The counts of a search stand in the tabs.
    pub(super) fn has_tabs(&self) -> bool {
        self.nav.as_ref().is_some_and(|n| n.other().is_some())
    }
}

/// The names of the sets, the one shown in brackets; with a search, how many
/// match in each.
fn tabs(frame: &mut Frame, row: Rect, nav: &Nav, id: u64, base: Style, accent: Style) {
    let mut x = row.x + 1;
    for (i, set) in nav.sets.iter().enumerate() {
        let mut name = set.name.clone();
        if let Some(n) = nav.found.get(i) {
            name += &format!(" {n}");
        }
        let (text, style) = match i == nav.set {
            true => (format!("[{name}]"), accent.add_modifier(Modifier::BOLD)),
            false => (format!(" {name} "), base),
        };
        let width = text.width() as u16;
        if x + width > row.right() {
            break;
        }
        frame.buffer_mut().set_string(x, row.y, &text, style);
        if i != nav.set {
            let place = Rect { x, width, ..row };
            let code = KeyCode::Tab;
            spots::note(place, Spot::Key { code, of: id });
        }
        x += width + 1;
    }
}

#[cfg(test)]
impl TextScreen {
    /// The lines of the page, for the help box those of every tab.
    pub(crate) fn every_line(&self) -> Vec<String> {
        match &self.nav {
            Some(nav) => {
                let sets = nav.sets.iter();
                sets.flat_map(|s| help_table::to_lines(&s.sections))
                    .collect()
            }
            None => self.lines.clone(),
        }
    }

    pub(crate) fn topic_names(&self) -> Vec<String> {
        self.topics().into_iter().map(|(_, name)| name).collect()
    }

    pub(crate) fn topic_shown(&self) -> String {
        self.topic_name()
    }

    fn pair_at(&self, row: usize) -> Option<(String, String)> {
        match self.source_rows().get(row)? {
            Row::Pair { key, text, .. } => Some((key.clone(), text.clone())),
            Row::Note(_) => None,
        }
    }

    /// Key and meaning of the entry the arrows are on.
    pub(crate) fn entry(&self) -> Option<(String, String)> {
        let on_list = self.nav.as_ref()?.list_has_keys();
        self.pair_at(self.cursor().filter(|_| !on_list)?)
    }

    /// The numbers of the entries on the page, and the cursor onto one.
    pub(crate) fn entries(&self) -> Vec<usize> {
        let rows = 0..self.source_rows().len();
        rows.filter(|&r| self.pair_at(r).is_some()).collect()
    }

    /// The entries of each line that has some.
    pub(crate) fn entry_places(&self) -> Vec<Vec<usize>> {
        let lines = self.page.iter().filter(|l| !l.pairs.is_empty());
        lines
            .map(|l| l.pairs.iter().map(|p| p.0).collect())
            .collect()
    }

    pub(crate) fn cursor_at(&self) -> Option<usize> {
        let on_list = self.nav.as_ref()?.list_has_keys();
        self.cursor().filter(|_| !on_list)
    }

    pub(crate) fn put_cursor(&mut self, row: usize) {
        if let Some(nav) = self.nav.as_mut() {
            nav.on_list = false;
        }
        self.set_cursor(Some(row));
        self.show_cursor();
    }

    pub(crate) fn cursor_touches_view(&self) -> bool {
        let place = self.cursor().and_then(|row| self.place(row));
        place.is_some_and(|(lines, _)| {
            lines.start < self.scroll + self.rows && lines.end > self.scroll
        })
    }

    pub(crate) fn cursor_in_view(&self) -> bool {
        let place = self.cursor().and_then(|row| self.place(row));
        place.is_some_and(|(lines, _)| {
            lines.start >= self.scroll && lines.end <= self.scroll + self.rows
        })
    }
}
