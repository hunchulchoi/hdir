//! The results page of a file search (Alt+F7): hits stream in from a worker
//! while it runs; the cursor, the status text and the drawing live here.
//! The walk itself is in [`crate::search`].

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use crate::search::{self, Hit, Query, Summary};

enum Msg {
    Hit(Hit),
    Done(Summary),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Running,
    /// Stopped by the user; the hits so far stay.
    Cancelled,
    Done(Summary),
}

pub struct SearchView {
    pub root: PathBuf,
    /// The name pattern and the text as typed, for the title.
    pub pattern: String,
    pub text: Option<String>,
    pub hits: Vec<Hit>,
    pub cursor: usize,
    pub scroll: usize,
    pub state: State,
    cancel: Arc<AtomicBool>,
    rx: Receiver<Msg>,
}

impl Drop for SearchView {
    /// Closing the page stops the walk.
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl SearchView {
    /// Start the walk on a worker thread.
    pub fn spawn(root: PathBuf, pattern: String, text: Option<String>, hidden: bool) -> SearchView {
        let query = Query {
            name: crate::pattern::Matcher::new(&pattern),
            text: text.clone(),
            show_hidden: hidden,
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let (flag, walk_root) = (Arc::clone(&cancel), root.clone());
        let started = std::thread::Builder::new()
            .name("hdir-search".into())
            .spawn(move || {
                let hit_tx = tx.clone();
                let sum = search::run(&walk_root, &query, &flag, &mut |h| {
                    let _ = hit_tx.send(Msg::Hit(h));
                });
                let _ = tx.send(Msg::Done(sum));
            });
        let state = match started {
            Ok(_) => State::Running,
            Err(_) => State::Done(Summary {
                skipped: 1,
                ..Summary::default()
            }),
        };
        SearchView {
            root,
            pattern,
            text,
            hits: Vec::new(),
            cursor: 0,
            scroll: 0,
            state,
            cancel,
            rx,
        }
    }

    pub fn running(&self) -> bool {
        self.state == State::Running
    }

    /// Take what the worker sent; true when something changed.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        loop {
            match self.rx.try_recv() {
                Ok(Msg::Hit(h)) => {
                    // after a cancel nothing more is added
                    if self.running() {
                        self.hits.push(h);
                        changed = true;
                    }
                }
                Ok(Msg::Done(s)) => {
                    if self.running() {
                        self.state = State::Done(s);
                        changed = true;
                    }
                }
                Err(TryRecvError::Empty) => return changed,
                Err(TryRecvError::Disconnected) => {
                    if self.running() {
                        self.state = State::Done(Summary {
                            found: self.hits.len(),
                            skipped: 1,
                            ..Summary::default()
                        });
                        changed = true;
                    }
                    return changed;
                }
            }
        }
    }

    /// Stop the worker; the results so far stay.
    pub fn cancel(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if self.running() {
            self.state = State::Cancelled;
        }
    }

    pub fn current(&self) -> Option<&Hit> {
        self.hits.get(self.cursor)
    }

    pub fn move_by(&mut self, delta: isize) {
        let last = self.hits.len().saturating_sub(1);
        self.cursor = self.cursor.saturating_add_signed(delta).min(last);
    }

    pub fn home(&mut self) {
        self.cursor = 0;
    }

    pub fn end(&mut self) {
        self.cursor = self.hits.len().saturating_sub(1);
    }

    /// "Searching… 3 found" / "12 found (stopped at 5000)" ...
    pub fn status(&self) -> String {
        let n = self.hits.len();
        match self.state {
            State::Running => crate::tr!("검색 중… {n}개", "Searching… {n} found"),
            State::Cancelled => crate::tr!("{n}개 찾음 (중단됨)", "{n} found (stopped)"),
            State::Done(s) => {
                let mut out = crate::tr!("{n}개 찾음", "{n} found");
                if s.capped {
                    out.push_str(&crate::tr!(
                        " · {}개에서 멈춤",
                        " · stopped at {}",
                        search::MAX_RESULTS
                    ));
                }
                if s.skipped > 0 {
                    out.push_str(&crate::tr!(" · 읽지 못함 {}", " · {} not read", s.skipped));
                }
                out
            }
        }
    }

    /// The hit's full path.
    pub fn path_of(&self, hit: &Hit) -> PathBuf {
        self.root.join(&hit.rel)
    }
}

/// A character that must not reach the screen as itself: a control character
/// (a newline in a name) or an invisible format character that hides or
/// reorders text (zero-width, bidi marks and overrides, the BOM).
pub(crate) fn is_unsafe(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}' | '\u{2028}' | '\u{2029}' | '\u{2060}'..='\u{2064}' | '\u{061C}' | '\u{00AD}')
}

/// Unsafe characters (see [`is_unsafe`]) become `?`.
pub(crate) fn clean(s: &str) -> String {
    s.chars()
        .map(|c| if is_unsafe(c) { '?' } else { c })
        .collect()
}

fn row_text(h: &Hit) -> String {
    let rel = clean(&h.rel.to_string_lossy());
    match &h.line {
        Some((n, snippet)) => format!("{rel}:{n}  {}", clean(snippet)),
        None if h.is_dir => format!("{rel}{}", std::path::MAIN_SEPARATOR),
        None => rel,
    }
}

pub fn render(
    frame: &mut ratatui::Frame,
    view: &mut SearchView,
    theme: &crate::theme::Theme,
    hint: &str,
) {
    use ratatui::style::Style;
    use ratatui::text::Line;
    use ratatui::widgets::{Block, Borders, Paragraph};
    let area = frame.area();
    let base = Style::default().fg(theme.fg).bg(theme.bg);
    let mut title = format!(
        "{}: {}",
        crate::i18n::t("파일 찾기", "Find files"),
        view.pattern
    );
    if let Some(t) = &view.text {
        title.push_str(&format!(" · \"{}\"", clean(t)));
    }
    title.push_str(&format!(" @ {}", crate::ui::tilde_path(&view.root)));
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border_active).bg(theme.bg))
        .title(format!(" {} · {} ", view.status(), clean(&title)))
        .title_bottom(format!(" {hint} "))
        .style(base);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let h = inner.height as usize;
    view.scroll = crate::ui::visible_offset(view.cursor, view.scroll, h);
    let w = inner.width as usize;
    let lines: Vec<Line> = view
        .hits
        .iter()
        .enumerate()
        .skip(view.scroll)
        .take(h)
        .map(|(i, hit)| {
            let style = if i == view.cursor {
                Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg)
            } else if hit.is_dir {
                base.fg(theme.dir)
            } else {
                base
            };
            Line::styled(crate::ui::fit_width(&row_text(hit), w), style)
        })
        .collect();
    frame.render_widget(Paragraph::new(lines).style(base), inner);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::time::{Duration, Instant};

    fn wait(v: &mut SearchView) {
        let t = Instant::now();
        while v.running() {
            v.poll();
            assert!(t.elapsed() < Duration::from_secs(5), "search timed out");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn hit(rel: &str, line: Option<(usize, &str)>) -> Hit {
        Hit {
            rel: PathBuf::from(rel),
            is_dir: false,
            line: line.map(|(n, s)| (n, s.to_string())),
        }
    }

    fn view_with(hits: Vec<Hit>, state: State) -> SearchView {
        let (_tx, rx) = mpsc::channel();
        SearchView {
            root: PathBuf::from("/r"),
            pattern: "*.rs".into(),
            text: Some("needle".into()),
            hits,
            cursor: 0,
            scroll: 0,
            state,
            cancel: Arc::new(AtomicBool::new(false)),
            rx,
        }
    }

    fn drawn(v: &mut SearchView, w: u16, h: u16) -> Vec<String> {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        let theme = crate::theme::resolve("mdir", &[]).0;
        t.draw(|f| render(f, v, &theme, "Esc")).unwrap();
        let buf = t.backend().buffer().clone();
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
    fn the_worker_streams_hits_then_reports_done() {
        let t = tempfile::tempdir().unwrap();
        std::fs::write(t.path().join("a.rs"), "x").unwrap();
        std::fs::write(t.path().join("b.txt"), "x").unwrap();
        let mut v = SearchView::spawn(t.path().to_path_buf(), "*.rs".into(), None, false);
        wait(&mut v);
        assert_eq!(v.hits.len(), 1);
        assert!(matches!(v.state, State::Done(s) if s.found == 1));
    }

    #[test]
    fn cancel_keeps_the_hits_and_ignores_later_ones() {
        let mut v = view_with(vec![hit("a", None)], State::Running);
        v.cancel();
        assert_eq!(v.state, State::Cancelled);
        assert!(!v.running());
        assert_eq!(v.hits.len(), 1);
        assert!(v.status().contains('1'));
    }

    #[test]
    fn cursor_moves_clamp_to_the_hits() {
        let mut v = view_with(
            vec![hit("a", None), hit("b", None), hit("c", None)],
            State::Running,
        );
        v.move_by(1);
        v.move_by(5);
        assert_eq!(v.cursor, 2);
        v.move_by(-9);
        assert_eq!(v.cursor, 0);
        v.end();
        assert_eq!(v.cursor, 2);
        v.home();
        assert_eq!(v.cursor, 0);
        let mut empty = view_with(vec![], State::Running);
        empty.move_by(3);
        empty.end();
        assert_eq!(empty.cursor, 0);
        assert!(empty.current().is_none());
    }

    #[test]
    fn status_text_for_each_state() {
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let mut v = view_with(vec![hit("a", None)], State::Running);
        assert_eq!(v.status(), "Searching… 1 found");
        v.state = State::Done(Summary {
            found: 1,
            capped: true,
            skipped: 2,
            cancelled: false,
        });
        assert_eq!(v.status(), "1 found · stopped at 5000 · 2 not read");
        v.state = State::Done(Summary::default());
        assert_eq!(v.status(), "1 found");
    }

    #[test]
    fn rows_show_name_hits_and_content_hits_with_line_and_snippet() {
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let mut v = view_with(
            vec![
                hit("src/한글 파일.rs", None),
                hit("src/b.rs", Some((12, "let needle = 1;"))),
                hit("odd\nname", None),
            ],
            State::Done(Summary::default()),
        );
        let rows = drawn(&mut v, 60, 8);
        assert!(rows[0].contains("Find files: *.rs"), "{rows:?}");
        assert!(rows[0].contains("\"needle\""), "{rows:?}");
        assert!(rows[0].contains("3 found"), "{rows:?}");
        assert!(rows[0].contains("/r"), "the folder searched: {rows:?}");
        assert_eq!(
            rows[1].trim_end_matches('│').trim_start_matches('│').trim(),
            "src/한글 파일.rs"
        );
        assert!(rows[2].contains("src/b.rs:12  let needle = 1;"), "{rows:?}");
        assert!(
            rows[3].contains("odd?name"),
            "newline is not drawn raw: {rows:?}"
        );
    }

    #[test]
    fn the_cursor_row_stays_in_view() {
        let hits: Vec<Hit> = (0..30).map(|i| hit(&format!("f{i:02}"), None)).collect();
        let mut v = view_with(hits, State::Running);
        v.end();
        let rows = drawn(&mut v, 30, 8);
        assert!(rows.iter().any(|r| r.contains("f29")), "{rows:?}");
        assert!(!rows.iter().any(|r| r.contains("f00")));
    }
}
