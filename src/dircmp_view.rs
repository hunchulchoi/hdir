//! The results page of a folder compare (Ctrl+Y): the rows stream in when the
//! worker is done; the cursor, the filters, the plan edits and the drawing
//! live here. The comparison is [`crate::dircmp`], the walk
//! [`crate::dircmp_fs`].

use crate::spots;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use crate::dircmp::{self, Category, Plan, Row};
use crate::dircmp_fs::{self, Options, Outcome, Progress};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Running,
    /// Stopped by the user; there are no rows.
    Cancelled,
    /// Finished; the number of entries that could not be read.
    Done {
        skipped: usize,
    },
    /// Nothing could be compared; why.
    Failed(String),
}

pub struct DirCmpView {
    pub left: PathBuf,
    pub right: PathBuf,
    pub opts: Options,
    pub rows: Vec<Row>,
    /// Which [`Category`] shows (see [`Category::index`]).
    pub show: [bool; 5],
    /// Index into the shown rows.
    pub cursor: usize,
    pub scroll: usize,
    pub state: State,
    /// Rows drawn last time (for the page keys).
    pub body_h: usize,
    cancel: Arc<AtomicBool>,
    progress: Arc<Progress>,
    rx: Receiver<Option<Outcome>>,
    /// Pairs not compared by content: a side is not downloaded.
    not_downloaded: usize,
}

impl Drop for DirCmpView {
    /// Closing the page stops the walk.
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl DirCmpView {
    /// Start the compare on a worker thread.
    pub fn spawn(left: PathBuf, right: PathBuf, opts: Options) -> DirCmpView {
        let cancel = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(Progress::default());
        let (tx, rx) = mpsc::channel();
        let (flag, count) = (Arc::clone(&cancel), Arc::clone(&progress));
        let (l, r) = (left.clone(), right.clone());
        let started = std::thread::Builder::new()
            .name("hdir-dircmp".into())
            .spawn(move || {
                let out = dircmp_fs::run(&l, &r, opts, dircmp::NameRule::platform(), &flag, &count);
                let _ = tx.send(out);
            });
        let state = match started {
            Ok(_) => State::Running,
            Err(_) => State::Done { skipped: 1 },
        };
        DirCmpView {
            left,
            right,
            opts,
            rows: Vec::new(),
            show: [true; 5],
            cursor: 0,
            scroll: 0,
            state,
            body_h: 0,
            cancel,
            progress,
            rx,
            not_downloaded: 0,
        }
    }

    /// A finished view of ready rows (no worker).
    pub fn with_rows(left: PathBuf, right: PathBuf, rows: Vec<Row>) -> DirCmpView {
        let (_tx, rx) = mpsc::channel();
        DirCmpView {
            left,
            right,
            opts: Options::default(),
            rows,
            show: [true; 5],
            cursor: 0,
            scroll: 0,
            state: State::Done { skipped: 0 },
            body_h: 0,
            cancel: Arc::new(AtomicBool::new(false)),
            progress: Arc::new(Progress::default()),
            rx,
            not_downloaded: 0,
        }
    }

    /// The flag that stops the worker (tests look at it).
    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancel)
    }

    pub fn running(&self) -> bool {
        matches!(self.state, State::Running)
    }

    /// Compare again with the (changed) options: the old worker stops and the
    /// plan edits are dropped.
    pub fn restart(&mut self) {
        let mut fresh = DirCmpView::spawn(self.left.clone(), self.right.clone(), self.opts);
        fresh.show = self.show;
        // the old view is dropped here: its worker is told to stop
        *self = fresh;
    }

    /// Take what the worker sent; true when something changed.
    pub fn poll(&mut self) -> bool {
        if !self.running() {
            return false;
        }
        match self.rx.try_recv() {
            Ok(Some(out)) => {
                self.rows = out.rows;
                self.not_downloaded = out.not_downloaded;
                self.state = match out.error {
                    Some(msg) => State::Failed(msg),
                    None => State::Done {
                        skipped: out.skipped,
                    },
                };
                true
            }
            Ok(None) => {
                self.state = State::Cancelled;
                true
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                self.state = State::Done { skipped: 1 };
                true
            }
        }
    }

    /// Stop the worker; there is nothing to show then.
    pub fn cancel(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if self.running() {
            self.state = State::Cancelled;
        }
    }

    /// Indexes into `rows` of the rows the filters show.
    pub fn visible(&self) -> Vec<usize> {
        self.rows
            .iter()
            .enumerate()
            .filter(|(_, r)| self.show[r.state.category().index()])
            .map(|(i, _)| i)
            .collect()
    }

    /// Index into `rows` of the row under the cursor.
    fn current_index(&self) -> Option<usize> {
        self.visible().get(self.cursor).copied()
    }

    pub fn current(&self) -> Option<&Row> {
        self.current_index().map(|i| &self.rows[i])
    }

    pub fn move_by(&mut self, delta: isize) {
        let last = self.visible().len().saturating_sub(1);
        self.cursor = self.cursor.saturating_add_signed(delta).min(last);
    }

    pub fn home(&mut self) {
        self.cursor = 0;
    }

    pub fn end(&mut self) {
        self.cursor = self.visible().len().saturating_sub(1);
    }

    pub fn page(&self) -> isize {
        self.body_h.saturating_sub(1).max(1) as isize
    }

    /// Show / hide a group of rows; the cursor stays on its row when that
    /// still shows.
    pub fn toggle_category(&mut self, c: Category) {
        let before = self.current_index();
        self.show[c.index()] = !self.show[c.index()];
        let visible = self.visible();
        self.cursor = before
            .and_then(|b| visible.iter().position(|&i| i == b))
            .unwrap_or_else(|| self.cursor.min(visible.len().saturating_sub(1)));
    }

    /// Plan a direction for the row under the cursor; false when it cannot.
    pub fn set_plan(&mut self, plan: Plan) -> bool {
        match self.current_index() {
            Some(i) => self.rows[i].set_plan(plan),
            None => false,
        }
    }

    pub fn toggle_skip(&mut self) {
        if let Some(i) = self.current_index() {
            self.rows[i].toggle_skip();
        }
    }

    pub fn clear_plan(&mut self) {
        if let Some(i) = self.current_index() {
            self.rows[i].clear();
        }
    }

    /// Counts of every row; the copy totals are of the rows shown.
    pub fn summary(&self) -> dircmp::Summary {
        dircmp::summarize_where(&self.rows, |r| self.show[r.state.category().index()])
    }

    /// The copies the plan asks for: the rows that show only, so a hidden
    /// group is never copied behind the user's back.
    pub fn batches(&self) -> Vec<dircmp::Batch> {
        dircmp::plan_copies(
            self.rows
                .iter()
                .filter(|r| self.show[r.state.category().index()]),
        )
    }

    /// Rows with a copy planned that a filter hides (and Apply leaves out).
    pub fn hidden_planned(&self) -> usize {
        self.rows
            .iter()
            .filter(|r| r.plan != Plan::Skip && !self.show[r.state.category().index()])
            .count()
    }

    /// "Comparing… 12 entries" / "5 rows · 2 not read" ...
    pub fn status(&self) -> String {
        match self.state {
            State::Running => {
                let total = self.progress.content_total.load(Ordering::Relaxed);
                if total > 0 {
                    let done = self
                        .progress
                        .content_done
                        .load(Ordering::Relaxed)
                        .min(total);
                    return crate::tr!(
                        "내용 비교 {done}/{total}",
                        "Comparing content {done}/{total}"
                    );
                }
                let n = self.progress.seen.load(Ordering::Relaxed);
                crate::tr!("비교 중… {n}개 훑음", "Comparing… {n} entries seen")
            }
            State::Failed(ref msg) => crate::search_view::clean(msg),
            State::Cancelled => crate::tr!("비교 중단됨", "Compare stopped"),
            State::Done { skipped } => {
                let n = self.rows.len();
                let mut out = crate::tr!("{n}개 항목", "{n} rows");
                // first: the title is cut at the edge, the counts can be
                let current = self.current();
                if current.and_then(|r| r.why) == Some(dircmp::Why::NotDownloaded) {
                    let sides = current.into_iter().flat_map(|r| [&r.left, &r.right]);
                    let dir = sides.flatten().any(|e| e.kind == dircmp::Kind::Dir);
                    out.push_str(if dir {
                        crate::i18n::t(
                            " · 커서: 내려받지 않은 폴더가 있음, 패널에서 열면 받음",
                            " · cursor: a folder not downloaded, opening it in the panel gets it",
                        )
                    } else {
                        crate::i18n::t(
                            " · 커서: 내려받지 않음, 패널에서 F3로 열면 받음",
                            " · cursor: not downloaded, F3 in the panel gets it",
                        )
                    });
                }
                if matches!(
                    current.and_then(|r| r.why),
                    Some(dircmp::Why::Hidden | dircmp::Why::HiddenUnchecked)
                ) {
                    out.push_str(crate::i18n::t(
                        " · 커서: 숨김 폴더를 다 확인하지 못함",
                        " · cursor: hidden folder not fully checked",
                    ));
                }
                if skipped > 0 {
                    out.push_str(&crate::tr!(" · 읽지 못함 {}", " · {} not read", skipped));
                }
                if self.not_downloaded > 0 {
                    out.push_str(&crate::tr!(
                        " · 내려받지 않아 비교 안 함 {}",
                        " · {} not downloaded, not compared",
                        self.not_downloaded
                    ));
                }
                out
            }
        }
    }
}

/// How a time is shown; a parameter so a snapshot does not depend on the
/// time zone of the machine.
pub type TimeFmt<'a> = &'a dyn Fn(std::time::SystemTime) -> String;

/// `YYYY-MM-DD HH:MM` in local time.
pub fn local_time(t: std::time::SystemTime) -> String {
    crate::clock::local(crate::clock::unix_secs(t)).map_or_else(String::new, |l| l.long())
}

pub fn render(
    frame: &mut ratatui::Frame,
    view: &mut DirCmpView,
    theme: &crate::theme::Theme,
    hint: &str,
) {
    render_with(frame, view, theme, hint, &local_time);
}

/// The text of a name column: unsafe characters cleaned, a folder with a
/// trailing separator, a link with its target.
fn shown_name(e: &dircmp::Entry) -> String {
    use crate::search_view::clean;
    let mut name = clean(&e.rel.to_string_lossy());
    match &e.kind {
        dircmp::Kind::Dir => name.push(std::path::MAIN_SEPARATOR),
        dircmp::Kind::Link(target) => {
            name.push_str(" -> ");
            name.push_str(&clean(&target.to_string_lossy()));
        }
        dircmp::Kind::File => {}
    }
    name
}

/// The middle symbol: the planned direction, else what the state says.
fn symbol(row: &Row) -> &'static str {
    match (row.plan, row.state) {
        (Plan::ToRight, _) => "→",
        (Plan::ToLeft, _) => "←",
        (Plan::Skip, dircmp::State::Same) => "=",
        (Plan::Skip, dircmp::State::Differs) => "≠",
        (Plan::Skip, dircmp::State::TypeMismatch | dircmp::State::Ambiguous) => "!",
        (Plan::Skip, dircmp::State::Unknown) => "?",
        // a copy the user skipped
        (Plan::Skip, _) => "·",
    }
}

pub fn render_with(
    frame: &mut ratatui::Frame,
    view: &mut DirCmpView,
    theme: &crate::theme::Theme,
    hint: &str,
    fmt_time: TimeFmt,
) {
    use ratatui::style::Style;
    use ratatui::text::{Line, Span};
    use ratatui::widgets::{Block, Borders, Paragraph};

    use crate::search_view::clean;
    use crate::ui::{fit_width, human_size};

    const SYM: usize = 3;
    const HEAD: usize = 4;
    let area = frame.area();
    let base = Style::default().fg(theme.fg).bg(theme.bg);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border_active).bg(theme.bg))
        .title(format!(
            " {} · {} ",
            crate::i18n::t("폴더 비교", "Compare folders"),
            view.status()
        ))
        .title_bottom(format!(" {hint} "))
        .style(base);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    view.body_h = (inner.height as usize).saturating_sub(HEAD);
    if inner.width < 12 || (inner.height as usize) <= HEAD {
        return;
    }
    let w = inner.width as usize;
    let half = (w.saturating_sub(SYM)) / 2;
    let head_style = Style::default().fg(theme.title).bg(theme.bg);

    // the header: both folders, the groups, the plan, the options
    let sum = view.summary();
    let groups = [
        (crate::i18n::t("왼쪽만", "Left only"), Category::OnlyLeft),
        (
            crate::i18n::t("오른쪽만", "Right only"),
            Category::OnlyRight,
        ),
        (crate::i18n::t("같음", "Same"), Category::Same),
        (crate::i18n::t("새것", "Newer"), Category::Newer),
        (crate::i18n::t("다름", "Different"), Category::Different),
    ]
    .iter()
    .enumerate()
    .map(|(n, (label, cat))| {
        let text = format!("{} {label} {}", n + 1, sum.counts[cat.index()]);
        if view.show[cat.index()] {
            text
        } else {
            format!("({text})")
        }
    })
    .collect::<Vec<_>>()
    .join("  ");
    let plan = format!(
        "→ {} ({})  ← {} ({}) · {}",
        sum.to_right.items,
        human_size(sum.to_right.bytes),
        sum.to_left.items,
        human_size(sum.to_left.bytes),
        crate::i18n::t("복사만 함, 삭제 안 함", "Copies only, never deletes"),
    );
    let on = |b: bool| if b { "[x]" } else { "[ ]" };
    let options = format!(
        "{} {} (s)  {} {} (c)  {} {} (.)",
        on(view.opts.subdirs),
        crate::i18n::t("하위 폴더", "Subfolders"),
        on(view.opts.content),
        crate::i18n::t("내용 비교", "Content"),
        on(view.opts.hidden),
        crate::i18n::t("숨김", "Hidden"),
    );
    let folders = format!(
        "{}{}{}",
        fit_width(&clean(&crate::ui::tilde_path(&view.left)), half),
        " | ",
        fit_width(&clean(&crate::ui::tilde_path(&view.right)), half),
    );
    let head: Vec<Line> = [folders, groups, plan, options]
        .into_iter()
        .map(|t| Line::styled(fit_width(&t, w), head_style))
        .collect();

    // the rows
    let h = inner.height as usize - HEAD;
    let visible = view.visible();
    view.cursor = view.cursor.min(visible.len().saturating_sub(1));
    view.scroll = crate::ui::visible_offset(view.cursor, view.scroll, h);
    let list = spots::rows(inner, HEAD, h);
    spots::note_lines(list, view.scroll, view.cursor, visible.len());
    let show_size = half >= 24;
    let show_time = half >= 44;
    let side = |e: Option<&dircmp::Entry>| -> (String, Style) {
        let Some(e) = e else {
            return (" ".repeat(half), base);
        };
        let name_w = half
            .saturating_sub(if show_size { 9 } else { 0 })
            .saturating_sub(if show_time { 17 } else { 0 });
        let mut text = fit_width(&shown_name(e), name_w);
        if show_size {
            text.push_str(&format!(" {:>8}", human_size(e.size)));
        }
        if show_time {
            let t = e.mtime.map(fmt_time).unwrap_or_default();
            text.push_str(&format!(" {}", fit_width(&clean(&t), 16)));
        }
        let style = match e.kind {
            dircmp::Kind::Dir => base.fg(theme.dir),
            dircmp::Kind::Link(_) => base.fg(theme.symlink),
            dircmp::Kind::File => base,
        };
        (fit_width(&text, half), style)
    };
    let mut lines: Vec<Line> = head;
    if visible.is_empty() && !view.running() {
        lines.push(Line::styled(
            fit_width(
                crate::i18n::t("(보여 줄 항목 없음)", "(nothing to show)"),
                w,
            ),
            base,
        ));
    }
    for (pos, &i) in visible.iter().enumerate().skip(view.scroll).take(h) {
        let row = &view.rows[i];
        let ((l, ls), (r, rs)) = (side(row.left.as_ref()), side(row.right.as_ref()));
        let sym = format!(" {} ", symbol(row));
        let line = if pos == view.cursor {
            let style = Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg);
            Line::styled(fit_width(&format!("{l}{sym}{r}"), w), style)
        } else {
            let sym_style = match (row.plan, row.state) {
                (
                    Plan::Skip,
                    dircmp::State::Differs
                    | dircmp::State::TypeMismatch
                    | dircmp::State::Unknown
                    | dircmp::State::Ambiguous,
                ) => base.fg(theme.error),
                (Plan::Skip, _) => base.fg(theme.hidden),
                _ => base.fg(theme.exec),
            };
            let pad = w.saturating_sub(half * 2 + SYM);
            Line::from(vec![
                Span::styled(l, ls),
                Span::styled(sym, sym_style),
                Span::styled(r, rs),
                Span::styled(" ".repeat(pad), base),
            ])
        };
        lines.push(line);
    }
    frame.render_widget(Paragraph::new(lines).style(base), inner);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dircmp::{Entry, Kind, NameRule, Opts, State as St, TOLERANCE};
    use std::path::Path;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    fn t(secs: u64) -> Option<SystemTime> {
        Some(UNIX_EPOCH + Duration::from_secs(1_000_000 + secs))
    }

    fn file(rel: &str, size: u64, secs: u64) -> Entry {
        Entry {
            rel: PathBuf::from(rel),
            kind: Kind::File,
            size,
            mtime: t(secs),
        }
    }

    fn rows(l: &[Entry], r: &[Entry]) -> Vec<Row> {
        let o = Opts {
            rule: NameRule::EXACT,
            subdirs: true,
            content: false,
            tolerance: TOLERANCE,
        };
        dircmp::compare(l, r, &o, &mut |_, _| None)
    }

    /// `a` left only, `d` differs, `n` left newer, `o` right only, `s` same.
    fn sample() -> DirCmpView {
        let l = [
            file("a", 10, 0),
            file("d", 1, 0),
            file("n", 5, 100),
            file("s", 2, 0),
        ];
        let r = [
            file("d", 2, 0),
            file("n", 5, 0),
            file("o", 7, 0),
            file("s", 2, 0),
        ];
        DirCmpView::with_rows("/left".into(), "/right".into(), rows(&l, &r))
    }

    fn names(v: &DirCmpView) -> Vec<String> {
        v.visible()
            .iter()
            .map(|&i| v.rows[i].rel().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn every_category_shows_at_first_and_the_filters_hide_and_show_rows() {
        let mut v = sample();
        assert_eq!(names(&v), ["a", "d", "n", "o", "s"]);
        v.toggle_category(Category::Same);
        assert_eq!(names(&v), ["a", "d", "n", "o"]);
        v.toggle_category(Category::OnlyLeft);
        v.toggle_category(Category::OnlyRight);
        assert_eq!(names(&v), ["d", "n"]);
        v.toggle_category(Category::Newer);
        v.toggle_category(Category::Different);
        assert!(names(&v).is_empty());
        assert!(v.current().is_none());
        v.toggle_category(Category::Same);
        assert_eq!(names(&v), ["s"]);
    }

    #[test]
    fn the_cursor_moves_within_the_shown_rows_and_survives_a_filter() {
        let mut v = sample();
        v.move_by(1);
        v.move_by(1);
        assert_eq!(v.current().unwrap().rel(), Path::new("n"));
        v.move_by(99);
        assert_eq!(v.current().unwrap().rel(), Path::new("s"));
        v.move_by(-99);
        assert_eq!(v.current().unwrap().rel(), Path::new("a"));
        v.end();
        assert_eq!(v.current().unwrap().rel(), Path::new("s"));
        v.home();
        assert_eq!(v.cursor, 0);
        // hiding a row above keeps the cursor on its row
        v.end();
        v.toggle_category(Category::OnlyLeft);
        assert_eq!(v.current().unwrap().rel(), Path::new("s"));
        // hiding the row under the cursor clamps it
        v.toggle_category(Category::Same);
        assert_eq!(v.current().unwrap().rel(), Path::new("o"));
        // nothing shown: moving does nothing
        for c in dircmp::CATEGORIES {
            if c != Category::Same {
                v.toggle_category(c);
            }
        }
        v.move_by(1);
        v.end();
        assert_eq!(v.cursor, 0);
    }

    #[test]
    fn plan_edits_apply_to_the_row_under_the_cursor() {
        let mut v = sample();
        // a: left only -> right by default
        assert_eq!(v.current().unwrap().plan, Plan::ToRight);
        assert!(!v.set_plan(Plan::ToLeft), "no right side to copy from");
        v.toggle_skip();
        assert_eq!(v.current().unwrap().plan, Plan::Skip);
        v.toggle_skip();
        assert_eq!(v.current().unwrap().plan, Plan::ToRight);
        v.clear_plan();
        assert_eq!(v.current().unwrap().plan, Plan::Skip);
        v.move_by(1); // d: differs
        assert_eq!(v.current().unwrap().plan, Plan::Skip);
        assert!(v.set_plan(Plan::ToLeft));
        assert_eq!(v.current().unwrap().plan, Plan::ToLeft);
        let s = v.summary();
        assert_eq!(s.to_left.items, 2, "d and o");
        assert_eq!(s.to_right.items, 1, "n");
        // the plan, as the copy job takes it
        let b = v.batches();
        assert_eq!(b.len(), 2);
        assert!(b[0].to_right && !b[1].to_right);
    }

    #[test]
    fn a_worker_delivers_the_rows_and_esc_style_cancel_stops_it() {
        let (l, r) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(l.path().join("only 한글.txt"), "x").unwrap();
        let mut v = DirCmpView::spawn(l.path().into(), r.path().into(), Options::default());
        let start = std::time::Instant::now();
        while v.running() {
            assert!(start.elapsed() < Duration::from_secs(30), "timed out");
            v.poll();
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(matches!(v.state, State::Done { skipped: 0 }));
        assert_eq!(v.rows.len(), 1);
        assert_eq!(v.rows[0].state, St::OnlyLeft);
        // a restart with other options computes again
        v.opts.subdirs = false;
        v.toggle_category(Category::Same);
        v.restart();
        assert!(v.running());
        assert!(!v.show[Category::Same.index()], "the filters stay");
        let flag = v.cancel_flag();
        v.cancel();
        assert_eq!(v.state, State::Cancelled);
        assert!(flag.load(Ordering::Relaxed));
        assert!(!v.poll(), "a cancelled view takes nothing more");
        drop(v);
    }

    #[test]
    fn the_status_counts_the_files_not_compared_by_content() {
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let mut v = sample();
        assert!(!v.status().contains("not downloaded"), "{}", v.status());
        v.not_downloaded = 3;
        assert!(v.status().contains("3 not downloaded"), "{}", v.status());
    }

    #[test]
    fn the_status_says_why_a_row_with_a_hidden_folder_is_unknown() {
        use crate::i18n::{Lang, with_lang};
        for (lang, want) in [
            (Lang::En, "hidden folder not fully checked"),
            (Lang::Ko, "숨김 폴더를 다 확인하지 못함"),
        ] {
            with_lang(lang, || {
                for why in [dircmp::Why::HiddenUnchecked, dircmp::Why::Hidden] {
                    let mut v = sample();
                    assert!(!v.status().contains(want), "{}", v.status());
                    for row in &mut v.rows {
                        row.why = Some(why);
                    }
                    assert!(v.status().contains(want), "{}", v.status());
                }
            });
        }
    }

    #[test]
    fn the_status_says_why_the_cursor_row_was_not_compared_by_content() {
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let mut v = sample();
        let why = "not downloaded, F3 in the panel gets it";
        assert!(!v.status().contains(why), "{}", v.status());
        let first = v.current().unwrap().rel().to_path_buf();
        for row in &mut v.rows {
            if row.rel() == first {
                row.why = Some(dircmp::Why::NotDownloaded);
            }
        }
        assert!(v.status().contains(why), "{}", v.status());
        v.move_by(1);
        assert!(!v.status().contains(why), "{}", v.status());
    }

    #[test]
    fn the_cursor_rows_reason_is_on_an_80_column_screen() {
        use crate::i18n::{Lang, set_lang};
        for (lang, why) in [
            (Lang::En, "cursor: not downloaded, F3 in the panel gets it"),
            (Lang::Ko, "커서: 내려받지 않음, 패널에서 F3로 열면 받음"),
        ] {
            set_lang(lang);
            let mut v = sample();
            for row in &mut v.rows {
                row.why = Some(dircmp::Why::NotDownloaded);
            }
            v.not_downloaded = v.rows.len();
            v.state = State::Done { skipped: 12 };
            let theme = crate::theme::builtin("mdir").unwrap();
            let mut term =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 12)).unwrap();
            term.draw(|f| render(f, &mut v, &theme, "hint")).unwrap();
            let buf = term.backend().buffer();
            // wide characters take two cells: compare without the blanks
            let title: String = (0..80).map(|x| buf[(x, 0)].symbol()).collect();
            let seen: String = title.split_whitespace().collect();
            let want: String = why.split_whitespace().collect();
            assert!(seen.contains(&want), "{title}");
        }
    }

    #[test]
    fn the_status_names_the_state() {
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let mut v = sample();
        assert!(v.status().contains("5 rows"), "{}", v.status());
        v.state = State::Done { skipped: 2 };
        assert!(v.status().contains("2 not read"), "{}", v.status());
        v.state = State::Running;
        assert!(v.status().contains("Comparing"), "{}", v.status());
        v.state = State::Cancelled;
        assert!(v.status().contains("stopped"), "{}", v.status());
    }

    fn draw(v: &mut DirCmpView, w: u16, h: u16) -> Vec<String> {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let theme = crate::theme::builtin("mdir").unwrap();
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        let fixed = |t: SystemTime| {
            let s = t.duration_since(UNIX_EPOCH).unwrap().as_secs() - 1_000_000;
            format!("t+{s:<13}")
        };
        term.draw(|f| render_with(f, v, &theme, "HINT", &fixed))
            .unwrap();
        let buf = term.backend().buffer().clone();
        (0..h)
            .map(|y| {
                let mut row = String::new();
                let mut x = 0;
                while x < w {
                    let sym = buf[(x, y)].symbol();
                    row.push_str(sym);
                    x += unicode_width::UnicodeWidthStr::width(sym).max(1) as u16;
                }
                row.trim_end().to_string()
            })
            .collect()
    }

    #[test]
    fn the_result_screen_shows_both_sides_the_symbol_and_the_summary() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let mut v = sample();
            let lines = draw(&mut v, 110, 14);
            let text = lines.join("\n");
            // the rows: left | symbol | right
            let row = |name: &str| {
                lines
                    .iter()
                    .find(|l| l.starts_with(&format!("│{name}")))
                    .unwrap_or_else(|| panic!("{name}\n{text}"))
                    .clone()
            };
            let a = row("a ");
            assert!(a.contains("10B") && a.contains('→'), "{a}");
            let d = row("d ");
            assert!(
                d.contains('≠') && d.contains("1B") && d.contains("2B"),
                "{d}"
            );
            let n = row("n ");
            assert!(n.contains('→') && n.contains("t+100"), "{n}");
            let o = lines
                .iter()
                .find(|l| l.contains("← o"))
                .expect("right-only row")
                .clone();
            assert!(o.contains('←') && o.contains("7B"), "{o}");
            let s = row("s ");
            assert!(s.contains('='), "{s}");
            // the header: both folders, counts, the bytes each way, no deleting
            assert!(text.contains("/left") && text.contains("/right"), "{text}");
            assert!(text.contains("→ 2 (15B)"), "{text}");
            assert!(text.contains("← 1 (7B)"), "{text}");
            assert!(
                text.contains("never deletes") || text.contains("No deleting"),
                "{text}"
            );
            assert!(text.contains("HINT"), "{text}");
            assert!(text.contains("5 rows"), "{text}");
        });
    }

    #[test]
    fn the_cursor_row_is_drawn_in_the_cursor_colours_and_hidden_rows_are_gone() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let mut v = sample();
            v.toggle_category(Category::Same);
            let theme = crate::theme::builtin("mdir").unwrap();
            let mut term = Terminal::new(TestBackend::new(100, 12)).unwrap();
            term.draw(|f| render_with(f, &mut v, &theme, "H", &|_| String::new()))
                .unwrap();
            let buf = term.backend().buffer().clone();
            let text: String = (0..12)
                .map(|y| {
                    (0..100)
                        .map(|x| buf[(x, y)].symbol().to_string())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n");
            assert!(!text.contains(" = "), "the same row is hidden:\n{text}");
            // the first body row has the cursor background
            let y = (0..12)
                .find(|&y| {
                    (0..100)
                        .map(|x| buf[(x, y)].symbol().to_string())
                        .collect::<String>()
                        .starts_with("│a")
                })
                .unwrap_or_else(|| panic!("row a\n{text}"));
            assert_eq!(buf[(2, y)].bg, theme.cursor_bg);
        });
    }

    #[test]
    fn long_and_odd_names_are_cut_to_the_column_and_cleaned() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let long = "긴 이름".repeat(30);
            let l = [file(&long, 1, 0), file("new\nline\u{202e}x", 1, 0)];
            let mut v = DirCmpView::with_rows("/l".into(), "/r".into(), rows(&l, &[]));
            let lines = draw(&mut v, 70, 12);
            let text = lines.join("\n");
            assert!(text.contains('…'), "{text}");
            assert!(text.contains("new?line?x"), "{text}");
            assert!(!text.contains('\u{202e}'));
            // no row is wider than the screen
            for l in &lines {
                assert!(
                    unicode_width::UnicodeWidthStr::width(l.as_str()) <= 70,
                    "{l}"
                );
            }
        });
    }

    #[test]
    fn a_tiny_terminal_does_not_panic() {
        let mut v = sample();
        for (w, h) in [(0, 0), (1, 1), (10, 3), (30, 6), (200, 3)] {
            let _ = draw(&mut v, w, h);
        }
    }

    #[test]
    fn only_the_rows_that_show_are_planned_and_totalled() {
        let mut v = sample();
        assert_eq!(v.batches().iter().map(|b| b.names.len()).sum::<usize>(), 3);
        assert_eq!(v.hidden_planned(), 0);
        v.toggle_category(Category::OnlyRight); // o goes to the left: hidden
        let names: Vec<_> = v.batches().iter().flat_map(|b| b.names.clone()).collect();
        assert_eq!(names, [std::ffi::OsString::from("a"), "n".into()]);
        assert_eq!(v.hidden_planned(), 1);
        assert_eq!(v.summary().to_left.items, 0, "the totals are of what shows");
        assert_eq!(v.summary().counts[Category::OnlyRight.index()], 1);
    }

    #[test]
    fn a_root_that_cannot_be_compared_is_a_failed_state_with_its_message() {
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let t = tempfile::tempdir().unwrap();
        let mut v = DirCmpView::spawn(t.path().into(), t.path().into(), Options::default());
        let start = std::time::Instant::now();
        while v.running() {
            assert!(start.elapsed() < Duration::from_secs(30), "timed out");
            v.poll();
            std::thread::sleep(Duration::from_millis(2));
        }
        let State::Failed(msg) = &v.state else {
            panic!("{:?}", v.state)
        };
        assert!(!msg.is_empty());
        assert!(v.rows.is_empty());
        // the worker words it in its own language: just see it is shown
        assert_eq!(&v.status(), msg);
        let msg = msg.clone();
        let lines = draw(&mut v, 120, 12);
        assert!(lines.join("\n").contains(&msg), "{lines:?}");
    }

    #[test]
    fn the_content_pass_shows_how_far_it_is() {
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let mut v = sample();
        v.state = State::Running;
        v.progress.content_total.store(8, Ordering::Relaxed);
        v.progress.content_done.store(3, Ordering::Relaxed);
        assert!(v.status().contains("3/8"), "{}", v.status());
    }

    #[test]
    fn unknown_and_ambiguous_rows_show_a_question_mark_and_a_bang() {
        let (l, r) = ([file("u", 1, 0), file("z", 1, 0)], [file("z", 1, 0)]);
        let mut rs = rows(&l, &r);
        rs[0].state = St::Unknown;
        rs[0].plan = Plan::Skip;
        rs[1].state = St::Ambiguous;
        let mut v = DirCmpView::with_rows("/l".into(), "/r".into(), rs);
        let text = draw(&mut v, 100, 12).join("\n");
        assert!(text.contains('?') && text.contains('!'), "{text}");
    }
}
