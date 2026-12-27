//! The multi-rename form (Ctrl+R): a full screen with the rule fields on top
//! and the `old → new` preview under them. The state and the keys live here
//! (no terminal), the rules and the plan are in [`crate::rename`].

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_width::UnicodeWidthStr;

use crate::dialog::input_key;
use crate::rename::{self, Item, Plan, Rules};

pub const TEMPLATE: usize = 0;
pub const FIND: usize = 1;
pub const REPLACE: usize = 2;
pub const START: usize = 3;
pub const STEP: usize = 4;
pub const DIGITS: usize = 5;
const FIELDS: usize = 6;
/// Tab stops after the text fields: the two boxes, toggled with Space (the
/// plain way to F5 and F6).
pub const REGEX_BOX: usize = FIELDS;
pub const CASE_BOX: usize = FIELDS + 1;
const STOPS: usize = FIELDS + 2;

/// One line of text being edited; `cursor` counts characters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Field {
    pub value: String,
    pub cursor: usize,
}

impl Field {
    fn new(s: &str) -> Field {
        Field {
            value: s.to_string(),
            cursor: s.chars().count(),
        }
    }
}

/// What a key asks the app to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormEvent {
    None,
    Cancel,
    /// Enter on a plan that may be applied.
    Apply,
}

pub struct RenameForm {
    /// The panel the items came from, and its folder then.
    pub panel: usize,
    pub dir: PathBuf,
    /// The name the panel's cursor was on, to put it back after the rename.
    pub cursor_name: Option<OsString>,
    items: Vec<Item>,
    /// The items of a list of found files, by folder.
    list: Option<ListItems>,
    /// Every name in the folder, as listed (a list: in each folder, as read).
    /// Made ready to compare ([`rename::name_set`]).
    existing: Vec<NameSet>,
    pub fields: [Field; FIELDS],
    pub focus: usize,
    pub regex: bool,
    pub ignore_case: bool,
    pub plan: Plan,
    /// First preview row shown.
    pub scroll: usize,
    /// Rows the preview showed at the last draw (page size for PageUp/Down).
    page: usize,
}

/// Where the items of a list of found files are.
struct ListItems {
    /// The folder of each item: a place in `dirs`.
    folder: Vec<usize>,
    dirs: Vec<PathBuf>,
    /// The path of each item below the folder that was searched.
    rels: Vec<PathBuf>,
    /// The names in the folders, while they are being read.
    names: Option<mpsc::Receiver<FolderNames>>,
}

type NameSet = std::collections::HashSet<String>;

/// The names in the folder with this number.
pub type FolderNames = (usize, NameSet);

fn name_set(names: &[OsString]) -> NameSet {
    rename::name_set(names, Rules::default().fold_case)
}

/// Read the names in `dirs` on a worker. A folder that cannot be read has
/// none: a rename never replaces anything, it only fails later then. Ends
/// when nobody listens any more.
pub fn read_names(dirs: Vec<PathBuf>) -> mpsc::Receiver<FolderNames> {
    let (tx, rx) = mpsc::channel();
    let read = move || {
        for (i, dir) in dirs.iter().enumerate() {
            let names: Vec<OsString> = std::fs::read_dir(dir)
                .map(|d| d.flatten().map(|e| e.file_name()).collect())
                .unwrap_or_default();
            if tx.send((i, name_set(&names))).is_err() {
                return;
            }
        }
    };
    // (no thread to be had: as if no folder could be read)
    let _ = std::thread::Builder::new()
        .name("hdir-rename-names".into())
        .spawn(read);
    rx
}

fn default_fields() -> [Field; FIELDS] {
    let d = Rules::default();
    [
        Field::new(&d.template),
        Field::default(),
        Field::default(),
        Field::new(&d.start.to_string()),
        Field::new(&d.step.to_string()),
        Field::new(&d.digits.to_string()),
    ]
}

impl RenameForm {
    pub fn new(
        panel: usize,
        dir: PathBuf,
        items: Vec<Item>,
        existing: Vec<OsString>,
        cursor_name: Option<OsString>,
    ) -> RenameForm {
        let mut f = RenameForm {
            panel,
            dir,
            cursor_name,
            items,
            list: None,
            existing: vec![name_set(&existing)],
            fields: default_fields(),
            focus: TEMPLATE,
            regex: false,
            ignore_case: false,
            plan: Plan::default(),
            scroll: 0,
            page: 10,
        };
        f.refresh();
        f
    }

    /// The form for a list of found files: `items` are the paths below `root`
    /// (and whether each is a folder), `dir_of` gives the path of a folder of
    /// theirs, `read` starts reading the names in the folders.
    pub fn for_list(
        panel: usize,
        root: PathBuf,
        items: Vec<(PathBuf, bool)>,
        dir_of: impl Fn(&Path) -> PathBuf,
        read: impl FnOnce(Vec<PathBuf>) -> mpsc::Receiver<FolderNames>,
    ) -> RenameForm {
        let mut numbers: std::collections::HashMap<PathBuf, usize> = Default::default();
        let (mut folder, mut dirs) = (Vec::new(), Vec::new());
        let (mut names, mut rels) = (Vec::new(), Vec::new());
        for (rel, is_dir) in items {
            let Some(name) = rel.file_name().map(OsString::from) else {
                continue;
            };
            let parent = rel.parent().unwrap_or(Path::new(""));
            let n = *numbers.entry(parent.to_path_buf()).or_insert_with(|| {
                dirs.push(dir_of(parent));
                dirs.len() - 1
            });
            folder.push(n);
            names.push(Item { name, is_dir });
            rels.push(rel);
        }
        let mut f = RenameForm::new(panel, root, names, Vec::new(), None);
        f.existing = vec![NameSet::new(); dirs.len()];
        f.list = Some(ListItems {
            names: Some(read(dirs.clone())),
            folder,
            dirs,
            rels,
        });
        f.refresh();
        f
    }

    /// Whether the names in the folders of a list are still being read.
    pub fn is_waiting(&self) -> bool {
        self.list.as_ref().is_some_and(|l| l.names.is_some())
    }

    /// Take in the names read so far; true when something changed.
    pub fn poll(&mut self) -> bool {
        let Some(l) = self.list.as_mut() else {
            return false;
        };
        let Some(rx) = &l.names else {
            return false;
        };
        let mut changed = false;
        loop {
            match rx.try_recv() {
                Ok((i, names)) => {
                    self.existing[i] = names;
                    changed = true;
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    l.names = None;
                    changed = true;
                    break;
                }
            }
        }
        if changed {
            self.refresh();
        }
        changed
    }

    /// The preview for `rules`.
    fn plan_with(&self, rules: &Rules) -> Plan {
        let Some(l) = &self.list else {
            let folder = vec![0; self.items.len()];
            return rename::plan_in(&self.items, &folder, rules, &self.existing);
        };
        let mut plan = rename::plan_in(&self.items, &l.folder, rules, &self.existing);
        // renaming a folder and something in it: the second path is gone
        // after the first rename
        let moved: std::collections::HashSet<&Path> = plan
            .rows
            .iter()
            .zip(&l.rels)
            .filter(|(r, _)| r.changed())
            .map(|(_, p)| p.as_path())
            .collect();
        for (r, p) in plan.rows.iter_mut().zip(&l.rels) {
            if r.changed()
                && r.problem.is_none()
                && p.ancestors().skip(1).any(|a| moved.contains(a))
            {
                r.problem = Some(rename::Problem::Nested);
            }
        }
        plan
    }

    /// The renames in each folder of a list; `None` for a folder's own form.
    pub fn groups(&self) -> Option<Vec<rename::Group>> {
        let l = self.list.as_ref()?;
        let mut groups: Vec<rename::Group> = l
            .dirs
            .iter()
            .map(|d| rename::Group {
                dir: d.clone(),
                pairs: Vec::new(),
            })
            .collect();
        for (r, &n) in self.plan.rows.iter().zip(&l.folder) {
            if r.changed() {
                groups[n].pairs.push((r.old.clone(), r.new.clone()));
            }
        }
        groups.retain(|g| !g.pairs.is_empty());
        Some(groups)
    }

    /// The folder of row `i` for the preview of a list.
    fn place(&self, i: usize) -> Option<String> {
        let parent = self.list.as_ref()?.rels.get(i)?.parent()?;
        (!parent.as_os_str().is_empty()).then(|| parent.to_string_lossy().into_owned())
    }

    /// The rules the fields describe; the error names the field that is not a
    /// number.
    pub fn rules(&self) -> Result<Rules, String> {
        let num = |i: usize, label: &str| -> Result<Option<i64>, String> {
            let s = self.fields[i].value.trim();
            if s.is_empty() {
                return Ok(None);
            }
            s.parse::<i64>()
                .map(Some)
                .map_err(|_| crate::tr!("{label}: 숫자가 아님", "{label}: not a number"))
        };
        let d = Rules::default();
        let start = num(START, crate::i18n::t("시작", "Start"))?;
        let step = num(STEP, crate::i18n::t("증가", "Step"))?;
        let digits = num(DIGITS, crate::i18n::t("자릿수", "Digits"))?;
        Ok(Rules {
            template: self.fields[TEMPLATE].value.clone(),
            find: self.fields[FIND].value.clone(),
            replace: self.fields[REPLACE].value.clone(),
            regex: self.regex,
            ignore_case: self.ignore_case,
            start: start.unwrap_or(d.start),
            step: step.unwrap_or(d.step),
            digits: digits.map_or(d.digits, |n| n.clamp(0, rename::MAX_DIGITS as i64) as usize),
            ..d
        })
    }

    /// Work the preview out again (after any change of a field).
    pub fn refresh(&mut self) {
        self.plan = match self.rules() {
            Ok(rules) => self.plan_with(&rules),
            Err(e) => {
                // show the names as they are, and why nothing can happen
                let mut p = self.plan_with(&Rules::default());
                p.error = Some(e);
                p
            }
        };
        self.scroll = self.scroll.min(self.plan.rows.len().saturating_sub(1));
    }

    /// Why Enter does nothing, if it does not.
    pub fn blocker(&self) -> Option<String> {
        if let Some(e) = &self.plan.error {
            return Some(e.clone());
        }
        let bad = self
            .plan
            .rows
            .iter()
            .filter(|r| r.problem.is_some())
            .count();
        if bad > 0 {
            let first = self.plan.rows.iter().find_map(|r| r.problem)?;
            return Some(crate::tr!(
                "{bad}개에 문제 있음: {}",
                "{bad} with problems: {}",
                first.label()
            ));
        }
        if self.plan.changes() == 0 {
            return Some(crate::tr!("바뀌는 이름 없음", "No name changes"));
        }
        self.is_waiting().then(|| {
            crate::tr!(
                "폴더에 있는 이름을 읽는 중…",
                "Reading the names in the folders…"
            )
        })
    }

    fn scroll_by(&mut self, delta: isize) {
        let last = self.plan.rows.len().saturating_sub(1);
        self.scroll = self.scroll.saturating_add_signed(delta).min(last);
    }

    pub fn key(&mut self, key: KeyEvent) -> FormEvent {
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::Esc => return FormEvent::Cancel,
            KeyCode::Enter => {
                return if self.plan.ready() && !self.is_waiting() {
                    FormEvent::Apply
                } else {
                    FormEvent::None
                };
            }
            KeyCode::Tab if !shift => self.focus = (self.focus + 1) % STOPS,
            KeyCode::Tab | KeyCode::BackTab => self.focus = (self.focus + STOPS - 1) % STOPS,
            KeyCode::F(5) => {
                self.regex = !self.regex;
                self.refresh();
            }
            KeyCode::F(6) => {
                self.ignore_case = !self.ignore_case;
                self.refresh();
            }
            KeyCode::Char(c) if alt && c.eq_ignore_ascii_case(&'x') => {
                self.regex = !self.regex;
                self.refresh();
            }
            KeyCode::Char(c) if alt && c.eq_ignore_ascii_case(&'i') => {
                self.ignore_case = !self.ignore_case;
                self.refresh();
            }
            KeyCode::Up => self.scroll_by(-1),
            KeyCode::Down => self.scroll_by(1),
            KeyCode::PageUp => self.scroll_by(-(self.page.max(1) as isize)),
            KeyCode::PageDown => self.scroll_by(self.page.max(1) as isize),
            KeyCode::Char(' ') if self.focus == REGEX_BOX => {
                self.regex = !self.regex;
                self.refresh();
            }
            KeyCode::Char(' ') if self.focus == CASE_BOX => {
                self.ignore_case = !self.ignore_case;
                self.refresh();
            }
            _ if self.focus >= FIELDS => {}
            _ => {
                let f = &mut self.fields[self.focus];
                let before = f.value.clone();
                input_key(&mut f.value, &mut f.cursor, key);
                if f.value != before {
                    self.refresh();
                }
            }
        }
        FormEvent::None
    }

    /// `(old, new)` names to rename, and the folder name the cursor item gets.
    pub fn changes(&self) -> Vec<(String, String)> {
        self.plan.pairs()
    }

    /// The new name of the item the panel's cursor was on.
    pub fn cursor_target(&self) -> Option<String> {
        let name = self.cursor_name.as_ref()?.to_string_lossy();
        self.plan
            .rows
            .iter()
            .find(|r| r.old == name)
            .map(|r| r.new.clone())
    }
}

/// The part of `value` to show in `width` columns with the cursor in it, and
/// the cursor's column there.
fn window(f: &Field, width: usize) -> (String, usize) {
    let chars: Vec<char> = f.value.chars().collect();
    let cw = |c: &char| unicode_width::UnicodeWidthChar::width(*c).unwrap_or(0);
    let mut start = 0;
    let mut before: usize = chars[..f.cursor.min(chars.len())].iter().map(cw).sum();
    // leave one column for the cursor itself
    while before + 1 > width && start < f.cursor {
        before -= cw(&chars[start]);
        start += 1;
    }
    let mut shown = String::new();
    let mut used = 0;
    for c in &chars[start..] {
        if used + cw(c) > width {
            break;
        }
        shown.push(*c);
        used += cw(c);
    }
    (shown, before)
}

pub fn render(frame: &mut ratatui::Frame, form: &mut RenameForm, theme: &crate::theme::Theme) {
    use ratatui::layout::Rect;
    use ratatui::style::{Modifier, Style};
    use ratatui::text::{Line, Span};
    use ratatui::widgets::{Block, Borders, Paragraph};

    use crate::search_view::clean;
    use crate::ui::fit_width;

    let area = frame.area();
    let base = Style::default().fg(theme.fg).bg(theme.bg);
    let label_style = Style::default().fg(theme.title).bg(theme.bg);
    let input = Style::default()
        .fg(theme.fg)
        .bg(theme.bg)
        .add_modifier(Modifier::UNDERLINED);
    let focused = Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg);
    let (total, changes) = (form.plan.rows.len(), form.plan.changes());
    let dir = crate::ui::tilde_path(&form.dir);
    let title = crate::tr!(
        " 이름 일괄 변경 · {total}개 중 {changes}개 변경 · {dir} ",
        " Rename many · {changes} of {total} change · {dir} "
    );
    let hint = crate::keymap::with_key_names(crate::i18n::t(
        " Tab·Space 켜기 · Enter 적용 · Esc 취소 · F5/Alt+X 정규식 · F6/Alt+I 대소문자 ",
        " Tab·Space toggle · Enter apply · Esc cancel · F5/Alt+X regex · F6/Alt+I case ",
    ));
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border_active).bg(theme.bg))
        .title(clean(&title))
        .title_bottom(hint)
        .style(base);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width < 12 || inner.height < 6 {
        return;
    }
    let w = inner.width as usize;
    let mut cursor_at: Option<(u16, u16)> = None;

    // the three text fields, one per row
    const LABEL: usize = 12;
    let labels = [
        crate::i18n::t("이름 양식", "Name"),
        crate::i18n::t("찾기", "Find"),
        crate::i18n::t("바꾸기", "Replace"),
    ];
    for (i, label) in labels.iter().enumerate() {
        let row = Rect::new(inner.x, inner.y + i as u16, inner.width, 1);
        let avail = w.saturating_sub(LABEL + 1);
        let (shown, col) = window(&form.fields[i], avail);
        let style = if form.focus == i { focused } else { input };
        let line = Line::from(vec![
            Span::styled(fit_width(&format!("{label}:"), LABEL), label_style),
            Span::styled(fit_width(&shown, avail), style),
        ]);
        frame.render_widget(Paragraph::new(line).style(base), row);
        if form.focus == i {
            cursor_at = Some((row.x + (LABEL + col) as u16, row.y));
        }
    }

    // counter fields and the toggles
    let row = Rect::new(inner.x, inner.y + 3, inner.width, 1);
    let mut spans: Vec<Span> = Vec::new();
    let mut x = 0usize;
    let counter = [
        (START, crate::i18n::t("시작", "Start"), 6),
        (STEP, crate::i18n::t("증가", "Step"), 4),
        (DIGITS, crate::i18n::t("자릿수", "Digits"), 4),
    ];
    for (i, label, cells) in counter {
        let lab = format!("{label}: ");
        x += lab.width();
        spans.push(Span::styled(lab, label_style));
        let f = &form.fields[i];
        let cell = fit_width(&f.value, cells);
        let style = if form.focus == i { focused } else { input };
        if form.focus == i {
            let col: usize = f.value.chars().take(f.cursor).collect::<String>().width();
            cursor_at = Some((row.x + (x + col.min(cells - 1)) as u16, row.y));
        }
        x += cells;
        spans.push(Span::styled(cell, style));
        spans.push(Span::styled("  ", base));
        x += 2;
    }
    let check = |on: bool| if on { "[x]" } else { "[ ]" };
    let boxes = [
        (
            REGEX_BOX,
            format!(
                "{} {} (F5)",
                check(form.regex),
                crate::i18n::t("정규식", "Regex")
            ),
        ),
        (
            CASE_BOX,
            format!(
                "{} {} (F6)",
                check(form.ignore_case),
                crate::i18n::t("대소문자", "Ignore case")
            ),
        ),
    ];
    for (stop, text) in boxes {
        let style = if form.focus == stop { focused } else { base };
        spans.push(Span::styled(text, style));
        spans.push(Span::styled("  ", base));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)).style(base), row);

    // why Enter does nothing / what the template tags are
    let row = Rect::new(inner.x, inner.y + 4, inner.width, 1);
    let (text, style) = match form.blocker() {
        Some(b) => (
            format!("✗ {b}"),
            Style::default().fg(theme.error).bg(theme.bg),
        ),
        None => (
            crate::tr!(
                "Enter: {}개 이름 변경",
                "Enter: rename {}",
                form.plan.changes()
            ),
            label_style,
        ),
    };
    frame.render_widget(
        Paragraph::new(Line::styled(fit_width(&clean(&text), w), style)).style(base),
        row,
    );
    let help = Rect::new(inner.x, inner.y + 5, inner.width, 1);
    let tags = crate::i18n::t(
        "[N] 이름  [E] 확장자  [C] 번호  [N1-3] 일부",
        "[N] name  [E] ext  [C] counter  [N1-3] part",
    );
    frame.render_widget(
        Paragraph::new(Line::styled(
            fit_width(tags, w),
            Style::default().fg(theme.hidden).bg(theme.bg),
        ))
        .style(base),
        help,
    );

    // the preview
    let top = inner.y + 6;
    let rows_h = (inner.y + inner.height).saturating_sub(top) as usize;
    form.page = rows_h.max(1);
    form.scroll = form
        .scroll
        .min(form.plan.rows.len().saturating_sub(rows_h.max(1)));
    let lines: Vec<Line> = form
        .plan
        .rows
        .iter()
        .enumerate()
        .skip(form.scroll)
        .take(rows_h)
        .map(|(i, r)| {
            let (mark, style) = match (r.problem, r.changed()) {
                (Some(_), _) => ("✗", Style::default().fg(theme.error).bg(theme.bg)),
                (None, true) => (" ", base),
                (None, false) => (" ", Style::default().fg(theme.hidden).bg(theme.bg)),
            };
            let mut text = format!("{mark} {} → {}", clean(&r.old), clean(&r.new));
            if let Some(p) = r.problem {
                text.push_str(&format!("   ({})", p.label()));
            }
            if let Some(place) = form.place(i) {
                text.push_str(&format!("   · {}", clean(&place)));
            }
            Line::styled(fit_width(&text, w), style)
        })
        .collect();
    frame.render_widget(
        Paragraph::new(lines).style(base),
        Rect::new(inner.x, top, inner.width, rows_h as u16),
    );
    if let Some(pos) = cursor_at {
        frame.set_cursor_position(pos);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rename::Problem;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn item(n: &str) -> Item {
        Item {
            name: n.into(),
            is_dir: false,
        }
    }

    fn form(names: &[&str]) -> RenameForm {
        let items: Vec<Item> = names.iter().map(|n| item(n)).collect();
        let existing = names.iter().map(OsString::from).collect();
        RenameForm::new(0, PathBuf::from("/w"), items, existing, None)
    }

    fn press(f: &mut RenameForm, code: KeyCode) -> FormEvent {
        f.key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn alt(f: &mut RenameForm, c: char) {
        f.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT));
    }

    fn type_str(f: &mut RenameForm, s: &str) {
        for c in s.chars() {
            press(f, KeyCode::Char(c));
        }
    }

    /// Replace the focused field's text.
    fn set(f: &mut RenameForm, s: &str) {
        f.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        type_str(f, s);
    }

    fn news(f: &RenameForm) -> Vec<String> {
        f.plan.rows.iter().map(|r| r.new.clone()).collect()
    }

    #[test]
    fn it_opens_on_the_template_with_nothing_to_change() {
        let f = form(&["a.txt", "b.txt"]);
        assert_eq!(f.focus, TEMPLATE);
        assert_eq!(f.fields[TEMPLATE].value, "[N].[E]");
        assert_eq!(f.plan.changes(), 0);
        assert!(f.blocker().is_some());
    }

    #[test]
    fn typing_updates_the_preview_on_each_key() {
        let mut f = form(&["a.txt", "b.txt"]);
        set(&mut f, "x[C].[E]");
        assert_eq!(news(&f), ["x1.txt", "x2.txt"]);
        press(&mut f, KeyCode::Backspace);
        press(&mut f, KeyCode::Backspace);
        press(&mut f, KeyCode::Backspace);
        press(&mut f, KeyCode::Backspace);
        assert_eq!(news(&f), ["x1", "x2"]);
    }

    #[test]
    fn tab_and_shift_tab_walk_the_fields_round() {
        let mut f = form(&["a"]);
        for want in [
            FIND, REPLACE, START, STEP, DIGITS, REGEX_BOX, CASE_BOX, TEMPLATE,
        ] {
            press(&mut f, KeyCode::Tab);
            assert_eq!(f.focus, want);
        }
        press(&mut f, KeyCode::BackTab);
        assert_eq!(f.focus, CASE_BOX);
        f.key(KeyEvent::new(KeyCode::Tab, KeyModifiers::SHIFT));
        assert_eq!(f.focus, REGEX_BOX);
    }

    #[test]
    fn find_replace_and_counter_fields_feed_the_plan() {
        let mut f = form(&["a b.txt", "c d.txt"]);
        press(&mut f, KeyCode::Tab);
        type_str(&mut f, " ");
        press(&mut f, KeyCode::Tab);
        type_str(&mut f, "_");
        assert_eq!(news(&f), ["a_b.txt", "c_d.txt"]);
        // counter
        press(&mut f, KeyCode::BackTab);
        press(&mut f, KeyCode::BackTab);
        set(&mut f, "[C]-[N]");
        assert_eq!(news(&f), ["1-a_b", "2-c_d"]);
        for _ in 0..3 {
            press(&mut f, KeyCode::Tab);
        }
        assert_eq!(f.focus, START);
        set(&mut f, "10");
        press(&mut f, KeyCode::Tab);
        set(&mut f, "5");
        press(&mut f, KeyCode::Tab);
        set(&mut f, "3");
        assert_eq!(news(&f), ["010-a_b", "015-c_d"]);
    }

    #[test]
    fn alt_x_turns_regex_on_and_a_bad_pattern_blocks() {
        let mut f = form(&["a1.txt"]);
        press(&mut f, KeyCode::Tab);
        type_str(&mut f, "(\\d)");
        press(&mut f, KeyCode::Tab);
        type_str(&mut f, "<$1>");
        // plain text: no match
        assert_eq!(f.plan.changes(), 0);
        alt(&mut f, 'x');
        assert!(f.regex);
        assert_eq!(news(&f), ["a<1>.txt"]);
        press(&mut f, KeyCode::BackTab);
        type_str(&mut f, "(");
        assert!(f.plan.error.is_some());
        assert_eq!(press(&mut f, KeyCode::Enter), FormEvent::None);
        alt(&mut f, 'X');
        assert!(!f.regex);
    }

    #[test]
    fn f5_and_f6_toggle_too_for_terminals_where_alt_is_a_compose_key() {
        let mut f = form(&["a.txt"]);
        press(&mut f, KeyCode::F(5));
        assert!(f.regex && !f.ignore_case);
        press(&mut f, KeyCode::F(6));
        assert!(f.ignore_case);
        press(&mut f, KeyCode::F(5));
        press(&mut f, KeyCode::F(6));
        assert!(!f.regex && !f.ignore_case);
        // and they type nothing into the field
        assert_eq!(f.fields[TEMPLATE].value, "[N].[E]");
    }

    #[test]
    fn alt_i_toggles_ignore_case() {
        let mut f = form(&["ABC.txt"]);
        press(&mut f, KeyCode::Tab);
        type_str(&mut f, "b");
        press(&mut f, KeyCode::Tab);
        type_str(&mut f, "x");
        assert_eq!(f.plan.changes(), 0);
        alt(&mut f, 'i');
        assert_eq!(news(&f), ["AxC.txt"]);
    }

    #[test]
    fn a_field_that_is_not_a_number_blocks_with_its_name() {
        let mut f = form(&["a.txt"]);
        set(&mut f, "[C]");
        for _ in 0..3 {
            press(&mut f, KeyCode::Tab);
        }
        set(&mut f, "x");
        let b = f.blocker().unwrap();
        assert!(b.contains("시작") || b.contains("Start"), "{b}");
        assert_eq!(press(&mut f, KeyCode::Enter), FormEvent::None);
        set(&mut f, "");
        assert!(f.plan.ready(), "an empty number is the default");
    }

    #[test]
    fn digits_are_clamped() {
        let mut f = form(&["a"]);
        set(&mut f, "[C]");
        for _ in 0..5 {
            press(&mut f, KeyCode::Tab);
        }
        assert_eq!(f.focus, DIGITS);
        set(&mut f, "999999999");
        assert!(f.plan.rows[0].new.len() <= rename::MAX_DIGITS);
        assert_eq!(f.rules().unwrap().digits, rename::MAX_DIGITS);
    }

    #[test]
    fn enter_applies_only_a_clean_plan_with_changes() {
        let mut f = form(&["a.txt", "b.txt"]);
        assert_eq!(press(&mut f, KeyCode::Enter), FormEvent::None, "no change");
        set(&mut f, "same.[E]");
        assert_eq!(f.plan.rows[0].problem, Some(Problem::Duplicate));
        assert_eq!(press(&mut f, KeyCode::Enter), FormEvent::None, "conflict");
        assert!(f.blocker().unwrap().contains('2'));
        set(&mut f, "n[C].[E]");
        assert_eq!(press(&mut f, KeyCode::Enter), FormEvent::Apply);
        assert_eq!(
            f.changes(),
            [
                ("a.txt".into(), "n1.txt".into()),
                ("b.txt".into(), "n2.txt".into())
            ]
        );
    }

    #[test]
    fn esc_cancels() {
        let mut f = form(&["a"]);
        assert_eq!(press(&mut f, KeyCode::Esc), FormEvent::Cancel);
    }

    #[test]
    fn up_and_down_scroll_the_preview_within_the_rows() {
        let names: Vec<String> = (0..30).map(|i| format!("f{i:02}")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let mut f = form(&refs);
        press(&mut f, KeyCode::Down);
        press(&mut f, KeyCode::Down);
        assert_eq!(f.scroll, 2);
        press(&mut f, KeyCode::Up);
        assert_eq!(f.scroll, 1);
        for _ in 0..5 {
            press(&mut f, KeyCode::PageDown);
        }
        assert_eq!(f.scroll, 29);
        for _ in 0..9 {
            press(&mut f, KeyCode::PageUp);
        }
        assert_eq!(f.scroll, 0);
    }

    #[test]
    fn the_cursor_item_is_followed_to_its_new_name() {
        let mut f = form(&["a.txt", "b.txt"]);
        f.cursor_name = Some("b.txt".into());
        set(&mut f, "n[C].[E]");
        assert_eq!(f.cursor_target().as_deref(), Some("n2.txt"));
        f.cursor_name = None;
        assert_eq!(f.cursor_target(), None);
    }

    fn drawn(f: &mut RenameForm, w: u16, h: u16) -> Vec<String> {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        let theme = crate::theme::resolve("mdir", &[]).0;
        t.draw(|fr| render(fr, f, &theme)).unwrap();
        let buf = t.backend().buffer().clone();
        (0..h)
            .map(|y| {
                let mut row = String::new();
                let mut x = 0;
                while x < w {
                    let sym = buf[(x, y)].symbol();
                    row.push_str(sym);
                    x += UnicodeWidthStr::width(sym).max(1) as u16;
                }
                row.trim_end().to_string()
            })
            .collect()
    }

    #[test]
    fn the_form_and_the_preview_are_drawn() {
        let mut f = form(&["a.txt", "b c.txt", "여행.jpg"]);
        set(&mut f, "img_[C].[E]");
        let rows = crate::i18n::with_lang(crate::i18n::Lang::En, || drawn(&mut f, 80, 14));
        let all = rows.join("\n");
        assert!(
            rows[0].contains("Rename many") && rows[0].contains("3 of 3"),
            "{all}"
        );
        assert!(
            rows[1].starts_with("│Name:") && rows[1].contains("img_[C].[E]"),
            "{all}"
        );
        assert!(rows[2].starts_with("│Find:"), "{all}");
        assert!(rows[3].starts_with("│Replace:"), "{all}");
        assert!(
            rows[4].contains("Start: 1")
                && rows[4].contains("[ ] Regex (F5)")
                && rows[4].contains("[ ] Ignore case (F6)"),
            "{all}"
        );
        assert!(rows[5].contains("Enter: rename 3"), "{all}");
        assert!(rows[7].contains("a.txt → img_1.txt"), "{all}");
        assert!(rows[8].contains("b c.txt → img_2.txt"), "{all}");
        assert!(rows[9].contains("여행.jpg → img_3.jpg"), "{all}");
        assert!(rows[13].contains("Tab·Space toggle"), "{all}");
    }

    #[test]
    fn the_title_counts_the_changes_out_of_the_items() {
        let mut f = form(&["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"]);
        press(&mut f, KeyCode::Tab);
        type_str(&mut f, "a");
        press(&mut f, KeyCode::Tab);
        type_str(&mut f, "z");
        let rows = crate::i18n::with_lang(crate::i18n::Lang::En, || drawn(&mut f, 70, 14));
        assert!(rows[0].contains("1 of 5 change"), "{}", rows[0]);
        let rows = drawn(&mut f, 70, 14);
        assert!(rows[0].contains("5개 중 1개 변경"), "{}", rows[0]);
    }

    #[test]
    fn unchanged_rows_are_dimmed() {
        let mut f = form(&["a.txt", "b.txt"]);
        press(&mut f, KeyCode::Tab);
        type_str(&mut f, "a");
        press(&mut f, KeyCode::Tab);
        type_str(&mut f, "z");
        let mut t = Terminal::new(TestBackend::new(60, 12)).unwrap();
        let theme = crate::theme::resolve("mdir", &[]).0;
        t.draw(|fr| render(fr, &mut f, &theme)).unwrap();
        let buf = t.backend().buffer();
        assert_ne!(theme.hidden, theme.fg);
        assert_eq!(buf[(3, 7)].fg, theme.fg, "a changed row");
        assert_eq!(buf[(3, 8)].fg, theme.hidden, "an unchanged row");
    }

    #[test]
    fn problems_show_per_row_and_dimmed_rows_stay_unchanged() {
        let mut f = form(&["a.txt", "b.txt"]);
        set(&mut f, "x");
        let rows = crate::i18n::with_lang(crate::i18n::Lang::En, || drawn(&mut f, 70, 12));
        let all = rows.join("\n");
        assert!(
            rows[5].contains("✗") && rows[5].contains("2 with problems"),
            "{all}"
        );
        assert!(
            rows[7].contains("✗ a.txt → x") && rows[7].contains("duplicate"),
            "{all}"
        );
    }

    #[test]
    fn a_long_value_scrolls_so_the_cursor_stays_in_view() {
        let f = Field::new("가나다라마바사아자차카타파하");
        let (shown, col) = window(&f, 10);
        assert!(shown.width() <= 10 && col < 10, "{shown:?} {col}");
        assert!(shown.ends_with('하') || shown.is_empty());
        let short = Field::new("abc");
        assert_eq!(window(&short, 10), ("abc".to_string(), 3));
    }

    #[test]
    fn a_newline_in_a_name_does_not_reach_the_screen() {
        let mut f = form(&["a\nb.txt"]);
        set(&mut f, "x[C]");
        let rows = drawn(&mut f, 60, 12);
        assert!(rows[7].contains("a?b.txt → x1"), "{rows:?}");
        assert!(
            f.plan.rows[0].old.contains('\n'),
            "the plan keeps the real name"
        );
    }

    /// A form for the paths `rels` (a folder ends in `/`); the names in the
    /// folders come through the sender.
    fn list_form(rels: &[&str]) -> (RenameForm, mpsc::Sender<FolderNames>) {
        let (tx, rx) = mpsc::channel();
        let items = rels
            .iter()
            .map(|r| (PathBuf::from(r.trim_end_matches('/')), r.ends_with('/')))
            .collect();
        let root = PathBuf::from("/w");
        let f = RenameForm::for_list(0, root, items, |d| Path::new("/w").join(d), |_| rx);
        (f, tx)
    }

    #[test]
    fn a_list_waits_for_the_names_in_its_folders() {
        let (mut f, tx) = list_form(&["a.txt", "d/a.txt"]);
        set(&mut f, "n.[E]");
        assert!(f.plan.ready(), "{:?}", f.plan);
        assert_eq!(press(&mut f, KeyCode::Enter), FormEvent::None);
        assert!(f.blocker().is_some_and(|b| b.contains("읽는 중")));
        tx.send((0, name_set(&["a.txt".into()]))).unwrap();
        assert!(f.poll() && !f.poll() && f.is_waiting());
        tx.send((1, name_set(&["n.txt".into()]))).unwrap();
        drop(tx);
        assert!(f.poll() && !f.is_waiting());
        assert_eq!(f.plan.rows[0].problem, None);
        assert_eq!(f.plan.rows[1].problem, Some(Problem::Exists));
    }

    #[test]
    fn a_list_groups_the_renames_by_folder_and_counts_through() {
        let (mut f, tx) = list_form(&["d/x.txt", "e/y.txt", "d/z.txt", "k.md"]);
        drop(tx);
        f.poll();
        set(&mut f, "[C].txt");
        let groups = f.groups().unwrap();
        let of = |d: &str| {
            let dir = Path::new("/w").join(d);
            let g = groups.iter().find(|g| g.dir == dir).unwrap();
            g.pairs.iter().map(|p| p.1.clone()).collect::<Vec<_>>()
        };
        assert_eq!(of("d"), ["1.txt", "3.txt"]);
        assert_eq!(of("e"), ["2.txt"]);
        assert_eq!(press(&mut f, KeyCode::Enter), FormEvent::Apply);
        assert_eq!(form(&["a"]).groups(), None);
    }

    #[test]
    fn a_folder_and_something_in_it_do_not_both_get_new_names() {
        let (mut f, tx) = list_form(&["d/", "d/sub/x.txt", "e/d.txt"]);
        drop(tx);
        f.poll();
        set(&mut f, "[N]-[E]");
        let nested: Vec<bool> = f
            .plan
            .rows
            .iter()
            .map(|r| r.problem == Some(Problem::Nested))
            .collect();
        assert_eq!(nested, [false, true, false]);
        assert_eq!(press(&mut f, KeyCode::Enter), FormEvent::None);
        // the folder keeps its name: what is in it may have a new one
        set(&mut f, "[N].[E]");
        press(&mut f, KeyCode::Tab);
        type_str(&mut f, "x");
        press(&mut f, KeyCode::Tab);
        type_str(&mut f, "y");
        assert!(!f.plan.rows[0].changed() && f.plan.rows[1].changed());
        assert!(f.plan.ready(), "{:?}", f.plan);
    }

    #[test]
    fn the_preview_of_a_list_shows_the_folder_of_each_item() {
        let (mut f, _tx) = list_form(&["a.txt", "d/a.txt"]);
        let text = drawn(&mut f, 70, 12).join(
            "
",
        );
        assert_eq!(text.matches("a.txt → a.txt").count(), 2, "{text}");
        assert_eq!(text.matches("a.txt → a.txt   · d").count(), 1, "{text}");
    }
}
