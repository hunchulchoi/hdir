//! F3 full-screen text viewer: state, scrolling, search and rendering.
//! Loading happens elsewhere (a background task); a big Markdown document is
//! laid out on a worker thread ([`Viewer::tick_md`] picks the result up).

use crate::spots::{self, Spot};
use std::collections::HashMap;
use std::path::PathBuf;

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::fold_view::{self, FoldView};
use crate::i18n::t;
use crate::keymap::Action;
use crate::preview::Preview;
use crate::theme::Theme;
use crate::ui::{fit_width, human_size};

/// Columns moved by one Left/Right press.
const HSTEP: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    /// A picture file: its line and the picture under it.
    Picture(std::sync::Arc<crate::picture::Picture>),
    Loading,
    Text {
        lines: Vec<String>,
        truncated: bool,
    },
    /// Binary summary, an error or "empty file": a single message.
    Message(String),
}

/// Display-column index of one line: where each grapheme starts (byte offset)
/// and ends (column), so rendering can start at a column without rescanning.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LineIndex {
    byte_starts: Vec<usize>,
    /// Column where grapheme `i` starts; `col_starts[i] + width(i)` is its end.
    col_starts: Vec<usize>,
    col_ends: Vec<usize>,
}

impl LineIndex {
    fn build(s: &str) -> Self {
        let mut idx = Self {
            byte_starts: Vec::new(),
            col_starts: Vec::new(),
            col_ends: Vec::new(),
        };
        let mut col = 0;
        for (b, g) in s.grapheme_indices(true) {
            idx.byte_starts.push(b);
            idx.col_starts.push(col);
            col += g.width();
            idx.col_ends.push(col);
        }
        idx
    }
}

/// Markdown at least this big is laid out on a worker, off the UI thread.
pub const MD_ASYNC: usize = 64 * 1024;

/// Formatted lines for one width.
#[derive(Debug)]
struct Layout {
    width: usize,
    lines: Vec<crate::markdown::MdLine>,
    plain: Vec<String>,
    /// Width of each piece of each line.
    widths: Vec<Vec<usize>>,
    max_width: usize,
}

fn layout(source: &str, width: usize) -> Layout {
    let lines = crate::markdown::render(source, width);
    let plain: Vec<String> = lines.iter().map(crate::markdown::plain).collect();
    let widths = lines
        .iter()
        .map(|l| l.iter().map(|(text, _)| text.width()).collect())
        .collect();
    let max_width = plain.iter().map(|l| l.width()).max().unwrap_or(0);
    Layout {
        width,
        lines,
        plain,
        widths,
        max_width,
    }
}

/// A layout being made on a worker, for `.0` columns.
#[derive(Clone, Default)]
struct Pending(
    Option<(
        usize,
        std::sync::Arc<std::sync::Mutex<std::sync::mpsc::Receiver<Layout>>>,
    )>,
);

impl std::fmt::Debug for Pending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Pending({:?})", self.0.as_ref().map(|p| p.0))
    }
}

/// A worker is not part of what a viewer shows.
impl PartialEq for Pending {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Pending {}

/// A Markdown document: its source and the formatted lines for one width.
#[derive(Debug, Clone, PartialEq, Eq)]
struct MdView {
    source: std::sync::Arc<str>,
    /// The width wanted (the screen's); `width` catches up with it.
    want: usize,
    pending: Pending,
    /// Showing the source instead of the formatted text.
    raw: bool,
    /// Width `lines` were laid out for (0: not yet).
    width: usize,
    lines: Vec<crate::markdown::MdLine>,
    plain: Vec<String>,
    widths: Vec<Vec<usize>>,
    /// Column indexes of the visible pieces that start left of the screen,
    /// by line and piece.
    index: HashMap<(usize, usize), LineIndex>,
    max_width: usize,
}

/// One pre-rendered row of an NDJSON document in the F3 viewer.
#[derive(Debug, Clone, PartialEq)]
enum JsonRow {
    Summary(crate::ndjson::JsonLine),
    Plain(String),
}

/// NDJSON view state for the F3 viewer (parallel to `MdView`).
#[derive(Debug, Clone, PartialEq)]
struct NdjsonView {
    mode: crate::ndjson::RenderMode,
    /// Active filter string (empty = none).
    filter: Option<String>,
    /// Pre-built display rows for the current `mode` and `filter`.
    rows: Vec<JsonRow>,
    /// Plain text copy of each row (for search, hscroll, and `lines()`).
    plain: Vec<String>,
    max_width: usize,
    /// The "field filters are for JSON lines" notice was given already.
    plain_notice_done: bool,
}

impl NdjsonView {
    fn new(raw_lines: &[String]) -> Self {
        let mut v = Self {
            mode: crate::ndjson::RenderMode::Summary,
            filter: None,
            rows: Vec::new(),
            plain: Vec::new(),
            max_width: 0,
            plain_notice_done: false,
        };
        v.rebuild(raw_lines);
        v
    }

    fn rebuild(&mut self, raw_lines: &[String]) {
        use crate::ndjson::{self, RenderMode};
        self.rows.clear();
        self.plain.clear();
        let parsed_filter = self.filter.as_deref().and_then(ndjson::parse_filter);
        let fallback_re = parsed_filter
            .as_ref()
            .and(self.filter.as_deref())
            .and_then(ndjson::compile_plain_fallback);
        let substr_filter = match (&self.filter, &parsed_filter) {
            (Some(q), None) if !q.is_empty() => Some(q.to_lowercase()),
            _ => None,
        };
        let need_parse = parsed_filter.is_some() || self.mode != RenderMode::Raw;
        for raw in raw_lines {
            // Parse at most once per line, and skip parsing entirely in Raw mode with no field filter.
            let parsed_json = if need_parse {
                ndjson::parse_line(raw)
            } else {
                None
            };
            let keep = if let Some(ff) = &parsed_filter {
                ff.matches_or_fallback(raw, parsed_json.as_ref(), fallback_re.as_ref())
            } else if let Some(sub) = &substr_filter {
                raw.to_lowercase().contains(sub)
            } else {
                true
            };
            if !keep {
                continue;
            }
            match self.mode {
                RenderMode::Summary => {
                    if let Some(j) = parsed_json {
                        self.plain.push(ndjson::summary_plain(&j));
                        self.rows.push(JsonRow::Summary(j));
                    } else {
                        self.plain.push(raw.clone());
                        self.rows.push(JsonRow::Plain(raw.clone()));
                    }
                }
                RenderMode::Pretty => {
                    if let Some(j) = parsed_json {
                        for pl in ndjson::format_pretty(&j) {
                            self.plain.push(pl.clone());
                            self.rows.push(JsonRow::Plain(pl));
                        }
                    } else {
                        self.plain.push(raw.clone());
                        self.rows.push(JsonRow::Plain(raw.clone()));
                    }
                }
                RenderMode::Raw => {
                    self.plain.push(raw.clone());
                    self.rows.push(JsonRow::Plain(raw.clone()));
                }
            }
        }
        self.max_width = self.plain.iter().map(|l| l.width()).max().unwrap_or(0);
    }
}

/// Whether the viewer's input bar is editing search (`/`) or JSON filter (`f`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ViewerInputKind {
    Search,
    Filter,
}

/// Precomputed masked lines for a secret `.env` file, built on the viewer
/// loading worker thread so large files never stall the UI thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaskedEnv {
    pub lines: Vec<String>,
    pub max_width: usize,
}

impl MaskedEnv {
    pub fn from_lines(lines: &[String], from_middle: bool) -> Self {
        let masked = crate::envfile::mask_lines_from(lines, from_middle);
        let max_width = masked.iter().map(|l| l.width()).max().unwrap_or(0);
        Self {
            lines: masked,
            max_width,
        }
    }

    pub fn from_preview(preview: &Preview, skipped: usize) -> Option<Self> {
        let from_middle = skipped > 0;
        match preview {
            Preview::Text { lines, .. } => Some(Self::from_lines(lines, from_middle)),
            Preview::Styled { lines, .. } => {
                let plain: Vec<String> = lines.iter().map(crate::ansi::plain).collect();
                Some(Self::from_lines(&plain, from_middle))
            }
            _ => None,
        }
    }
}

/// Masked view state for a secret `.env` file in the F3 viewer.
#[derive(Debug, Clone, PartialEq, Eq)]
struct EnvView {
    masked: bool,
    lines: Vec<String>,
    max_width: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Viewer {
    pub path: PathBuf,
    pub content: Content,
    pub scroll: usize,
    pub hscroll: usize,
    /// Text being typed after `/` or `f`; `Some` while the input bar is open.
    pub input: Option<String>,
    input_kind: ViewerInputKind,
    pub query: Option<String>,
    /// Line of the current match (highlighted).
    pub match_line: Option<usize>,
    /// Transient footer message (e.g. "찾을 수 없음").
    pub notice: Option<String>,
    /// Test seam: how many times the whole document was lowercased.
    pub lower_builds: usize,
    /// Lowercase copy of every line, built on the first search of a document.
    lower: Option<Vec<String>>,
    /// Column indexes of the visible long lines (by line number).
    line_index: HashMap<usize, LineIndex>,
    /// Test seam: how many per-line column indexes were built.
    pub index_builds: usize,
    rows: usize,
    cols: usize,
    max_width: usize,
    md: Option<MdView>,
    ndjson: Option<NdjsonView>,
    env: Option<EnvView>,
    fold: Option<Fold>,
    /// Nerd Font marks in the tree of a JSON or YAML file.
    pub icons: bool,
    /// A message of the program that was seen here: for after the viewer.
    pub seen: Option<String>,
    /// The line (1-based) to open at, taken by the first content that comes.
    goto: Option<usize>,
    /// Text the line at `goto` held when it was found (a snippet, maybe
    /// cut): a line without it means the file changed since.
    expect: Option<String>,
    /// Lines of the file before the first one shown (a window read around a
    /// far line).
    skipped: usize,
    /// The parts of a log's lines in their own colours (the `log_colors`
    /// setting); only a file that is a log by its name has them.
    pub log_colours: bool,
    /// Hide values of secret `.env` files by default (the `mask_env` setting).
    pub mask_env: bool,
    /// Whether this file (or its resolved local symlink target) is a secret `.env` file.
    pub env_secret: bool,
    /// The terminal shows 24-bit colour: what a picture is drawn with.
    pub truecolor: bool,
}

/// A JSON or YAML file as a tree (HDIR-516).
#[derive(Debug, Clone, PartialEq)]
struct Fold {
    view: FoldView,
    /// The source is shown instead.
    raw: bool,
}

/// Whether `line` still holds `snippet` (a search snippet: tabs as spaces,
/// trimmed, maybe cut with `…` at the front), both composed.
///
/// Both sides are made alike first: the viewer shows a tab as four spaces
/// and a control character as `·`, the snippet a tab as one space; so a
/// tab is a space, a control character `·`, and a run of spaces one.
fn still_holds(line: &str, snippet: &str) -> bool {
    use unicode_normalization::UnicodeNormalization;
    fn alike(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        for c in s.nfc() {
            let c = match c {
                '\t' => ' ',
                c if c.is_control() => '·',
                c => c,
            };
            if c == ' ' && out.ends_with(' ') {
                continue;
            }
            out.push(c);
        }
        out
    }
    alike(line).contains(alike(snippet.trim_start_matches('…').trim()).as_str())
}

impl Viewer {
    /// [`loading`](Self::loading) opening at `line` (1-based): it is marked
    /// and shown, the source shown as it is (Markdown, JSON lines) so that
    /// the line is the file's. `query` is what `n` finds next.
    pub fn loading_at(path: PathBuf, line: usize, query: Option<String>) -> Self {
        Self {
            goto: Some(line),
            query,
            ..Self::loading(path)
        }
    }

    /// The text the line held when it was found (see `expect`).
    pub fn expecting(mut self, text: Option<String>) -> Self {
        self.expect = text;
        self
    }

    /// [`set_preview`](Self::set_preview) of a part of the file that starts
    /// after `skipped` lines.
    pub fn set_preview_at(&mut self, p: Preview, skipped: usize) {
        let env_secret = self.env_secret || crate::env_guard::is_secret_env_path(&self.path);
        self.set_preview_at_with_env(p, skipped, env_secret, None);
    }

    /// Like [`set_preview_at`](Self::set_preview_at), using the secret
    /// classification and precomputed [`MaskedEnv`] produced on the worker
    /// thread (off the UI thread).
    pub fn set_preview_at_with_env(
        &mut self,
        p: Preview,
        skipped: usize,
        env_secret: bool,
        precomputed: Option<MaskedEnv>,
    ) {
        self.env_secret = env_secret;
        self.load_content(p, skipped, precomputed);
        if let Some(n) = self.goto.take() {
            self.go_to_line(n);
        }
    }

    /// The file as a tree, or why it cannot be one ([`crate::fold_doc`]);
    /// `raw`: the source is shown first. Told after the content.
    pub fn set_fold(&mut self, tree: Result<FoldView, String>, raw: bool) {
        if self.env_masked() || !matches!(self.content, Content::Text { .. }) {
            return;
        }
        match tree {
            Ok(view) => {
                self.ndjson = None;
                self.fold = Some(Fold { view, raw });
            }
            // (JSON lines have a view of their own)
            Err(_) if self.ndjson.is_some() || raw => {}
            Err(why) => {
                let why = crate::compare_view::sanitize(&why);
                self.notice = Some(crate::tr!(
                    "접어 보기 안 됨: {why}",
                    "No folding view: {why}"
                ));
            }
        }
    }

    /// The tree, while it is what is shown.
    pub fn fold_view(&self) -> Option<&FoldView> {
        self.fold.as_ref().filter(|f| !f.raw).map(|f| &f.view)
    }

    fn fold_view_mut(&mut self) -> Option<&mut FoldView> {
        self.fold.as_mut().filter(|f| !f.raw).map(|f| &mut f.view)
    }

    /// Letters are typed into the line at the bottom.
    pub fn typing(&self) -> bool {
        self.input.is_some() || self.fold_view().is_some_and(FoldView::typing)
    }

    /// A key only a tree has; `None`: nothing for it.
    pub fn fold_key(&mut self, key: &KeyEvent) -> Option<fold_view::Outcome> {
        self.fold_view_mut()?.own_key(key)
    }

    /// Opened at a line, which is still to be shown.
    pub(crate) fn waits_for_line(&self) -> bool {
        self.goto.is_some()
    }

    /// Apply a live `mask_env` config change to an already-open viewer.
    pub fn set_mask_env(&mut self, mask_env: bool) {
        self.mask_env = mask_env;
        if !self.env_secret {
            return;
        }
        if mask_env {
            if let Some(env) = self.env.as_mut() {
                env.masked = true;
            } else if let Content::Text { lines, .. } = &self.content {
                let m = MaskedEnv::from_lines(lines, self.skipped > 0);
                self.env = Some(EnvView {
                    masked: true,
                    lines: m.lines,
                    max_width: m.max_width,
                });
            }
            self.md = None;
            self.ndjson = None;
            self.fold = None;
            self.hscroll = 0;
            self.lower = None;
            self.line_index.clear();
            self.match_line = None;
            self.notice = None;
        } else if self.env.take().is_some() {
            self.hscroll = 0;
            self.lower = None;
            self.line_index.clear();
            self.match_line = None;
            self.notice = None;
        }
    }

    /// Only a part of the file is here: what is searched is that part.
    fn part_read(&self) -> bool {
        self.skipped > 0
            || matches!(
                self.content,
                Content::Text {
                    truncated: true,
                    ..
                }
            )
    }

    /// The text of the marked line (tests, and what is shown at a hit).
    pub fn marked_line(&self) -> Option<&str> {
        self.match_line
            .and_then(|i| self.lines().get(i))
            .map(String::as_str)
    }

    pub fn loading(path: PathBuf) -> Self {
        let env_secret = crate::env_guard::is_secret_env_path(&path);
        Self {
            path,
            content: Content::Loading,
            scroll: 0,
            hscroll: 0,
            input: None,
            input_kind: ViewerInputKind::Search,
            query: None,
            match_line: None,
            notice: None,
            lower_builds: 0,
            lower: None,
            line_index: HashMap::new(),
            index_builds: 0,
            rows: 10,
            cols: 80,
            max_width: 0,
            md: None,
            ndjson: None,
            env: None,
            fold: None,
            icons: false,
            seen: None,
            goto: None,
            expect: None,
            skipped: 0,
            log_colours: true,
            mask_env: true,
            env_secret,
            truecolor: true,
        }
    }

    /// Whether this viewer is currently masking secret `.env` values.
    pub fn env_masked(&self) -> bool {
        self.env.as_ref().is_some_and(|e| e.masked)
    }

    /// A viewer loaded directly from an in-memory Markdown string (such as the
    /// bundled README). Large documents still lay out asynchronously on a worker.
    pub fn from_markdown(path: PathBuf, text: &str) -> Self {
        let mut v = Self::loading(path);
        let lines: Vec<String> = text.lines().map(String::from).collect();
        v.set_preview_at(
            Preview::Text {
                lines,
                truncated: false,
            },
            0,
        );
        v
    }

    /// Showing formatted Markdown (not the source).
    fn formatted(&self) -> bool {
        self.md.as_ref().is_some_and(|m| !m.raw)
    }

    /// Lay the Markdown out for `width` columns (when that changed): right
    /// away for a small document, on a worker for a big one ([`MD_ASYNC`]),
    /// one at a time.
    fn layout_md(&mut self, width: usize) {
        let Some(m) = self.md.as_mut().filter(|m| !m.raw) else {
            return;
        };
        m.want = width;
        if m.width == width {
            return;
        }
        if m.source.len() < MD_ASYNC {
            let l = layout(&m.source, width);
            self.adopt(l);
        } else if m.pending.0.is_none() {
            Self::spawn_layout(m, width);
        }
    }

    fn spawn_layout(m: &mut MdView, width: usize) {
        let (tx, rx) = std::sync::mpsc::channel();
        let src = std::sync::Arc::clone(&m.source);
        std::thread::spawn(move || {
            let _ = tx.send(layout(&src, width));
        });
        m.pending = Pending(Some((
            width,
            std::sync::Arc::new(std::sync::Mutex::new(rx)),
        )));
    }

    /// Take a finished layout; another starts when the width changed
    /// meanwhile. True when there is something new to draw.
    pub fn tick_md(&mut self) -> bool {
        let Some(m) = self.md.as_mut() else {
            return false;
        };
        let Some((_, rx)) = m.pending.0.as_ref() else {
            return false;
        };
        let got = match rx.lock() {
            Ok(r) => r.try_recv(),
            Err(_) => Err(std::sync::mpsc::TryRecvError::Disconnected),
        };
        let l = match got {
            Ok(l) => l,
            Err(std::sync::mpsc::TryRecvError::Empty) => return false,
            // the worker died: nothing to wait for
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                m.pending = Pending(None);
                return false;
            }
        };
        m.pending = Pending(None);
        if !m.raw && m.want != l.width {
            let want = m.want;
            Self::spawn_layout(m, want);
        }
        self.adopt(l);
        true
    }

    /// Whether a layout is still being made.
    pub fn md_pending(&self) -> bool {
        self.md.as_ref().is_some_and(|m| m.pending.0.is_some())
    }

    fn adopt(&mut self, l: Layout) {
        let Some(m) = self.md.as_mut() else {
            return;
        };
        m.lines = l.lines;
        m.plain = l.plain;
        m.widths = l.widths;
        m.index.clear();
        m.max_width = l.max_width;
        m.width = l.width;
        // line numbers changed: searches and indexes start over
        self.lower = None;
        self.line_index.clear();
        self.match_line = None;
    }

    /// Adopt the loaded preview.
    fn load_content(&mut self, p: Preview, skipped: usize, precomputed: Option<MaskedEnv>) {
        self.scroll = 0;
        self.hscroll = 0;
        self.match_line = None;
        self.notice = None;
        self.lower = None;
        self.line_index.clear();
        self.md = None;
        self.ndjson = None;
        self.env = None;
        self.fold = None;
        self.skipped = skipped;
        // kept for set_preview_at, which knows the part it is
        let goto = self.goto;
        if let Preview::Picture(picture) = p {
            self.content = Content::Picture(picture);
            return;
        }
        self.content = match p.into_plain() {
            Preview::Text { lines, truncated } => {
                self.max_width = lines.iter().map(|l| l.width()).max().unwrap_or(0);
                if self.mask_env && self.env_secret {
                    let m =
                        precomputed.unwrap_or_else(|| MaskedEnv::from_lines(&lines, skipped > 0));
                    self.env = Some(EnvView {
                        masked: true,
                        lines: m.lines,
                        max_width: m.max_width,
                    });
                } else if crate::markdown::is_markdown(&self.path) {
                    self.md = Some(MdView {
                        source: lines.join("\n").into(),
                        want: 0,
                        pending: Pending::default(),
                        raw: false,
                        width: 0,
                        lines: Vec::new(),
                        plain: Vec::new(),
                        widths: Vec::new(),
                        index: HashMap::new(),
                        max_width: 0,
                    });
                    if goto.is_some() {
                        // the source, so that line N is the file's line N
                        self.md.as_mut().expect("just set").raw = true;
                    }
                } else if goto.is_none()
                    && (crate::ndjson::is_jsonl_path(&self.path)
                        || crate::ndjson::looks_like_ndjson(&lines))
                {
                    self.ndjson = Some(NdjsonView::new(&lines));
                }
                Content::Text { lines, truncated }
            }
            Preview::Binary { size, kind } => Content::Message(crate::tr!(
                "바이너리 파일 ({kind}, {})",
                "Binary file ({kind}, {})",
                human_size(size)
            )),
            Preview::Empty => Content::Message(t("빈 파일", "Empty file").to_string()),
            Preview::Dir { .. } => {
                Content::Message(t("디렉터리는 볼 수 없음", "Cannot view a directory").to_string())
            }
            Preview::Error(e) => Content::Message(crate::tr!("오류: {e}", "Error: {e}")),
            Preview::Info(m) => Content::Message(m),
            Preview::Styled { .. } | Preview::Picture(_) => unreachable!("into_plain removes it"),
        };
    }

    /// Show a whole file (see [`set_preview_at`](Self::set_preview_at)).
    pub fn set_preview(&mut self, p: Preview) {
        self.set_preview_at(p, 0);
    }

    /// Mark line `n` (1-based) and scroll it into view, a little below the
    /// top; past what was read: say so.
    fn go_to_line(&mut self, n: usize) {
        let Content::Text { truncated, .. } = &self.content else {
            return;
        };
        let truncated = *truncated;
        let skipped = self.skipped;
        let len = self.lines().len();
        let at = n.saturating_sub(1).saturating_sub(skipped);
        if n > skipped && at < len {
            self.match_line = Some(at);
            self.scroll = at.saturating_sub(self.rows / 3).min(self.max_scroll());
            let held = match self.expect.take() {
                // (found or shown masked: the two are not alike)
                Some(e) if self.env_masked() || e.contains(crate::envfile::MASK) => true,
                Some(e) => still_holds(&self.lines()[at], &e),
                None => true,
            };
            if !held {
                self.notice = Some(
                    t(
                        "검색 뒤 파일이 바뀜: 이 줄에 찾은 글자가 없음",
                        "File changed since the search: the text is not on this line",
                    )
                    .to_string(),
                );
            } else if skipped > 0 {
                self.notice = Some(crate::tr!(
                    "큰 파일: {}번째 줄부터 일부만 읽음",
                    "Big file: a part from line {} read",
                    skipped + 1
                ));
            }
        } else if truncated {
            self.notice = Some(crate::tr!(
                "{n}번째 줄은 읽은 앞부분({len}줄) 밖에 있음",
                "Line {n} is past the {len} lines read"
            ));
        } else {
            self.notice = Some(crate::tr!(
                "{n}번째 줄이 없음 (파일이 바뀐 듯)",
                "No line {n} (the file changed?)"
            ));
        }
    }

    fn lines(&self) -> &[String] {
        if let Some(env) = &self.env
            && env.masked
        {
            return &env.lines;
        }
        if let Some(nj) = &self.ndjson {
            return &nj.plain;
        }
        match (&self.content, &self.md) {
            (Content::Text { .. }, Some(m)) if !m.raw => &m.plain,
            (Content::Text { lines, .. }, _) => lines,
            _ => &[],
        }
    }

    pub fn max_scroll(&self) -> usize {
        self.lines().len().saturating_sub(self.rows)
    }

    fn max_hscroll(&self) -> usize {
        let widest = if let Some(env) = &self.env
            && env.masked
        {
            env.max_width
        } else if let Some(nj) = &self.ndjson {
            nj.max_width
        } else {
            match &self.md {
                Some(m) if !m.raw => m.max_width,
                _ => self.max_width,
            }
        };
        widest.saturating_sub(self.cols)
    }

    fn rebuild_ndjson(&mut self) {
        if let (Content::Text { lines, .. }, Some(nj)) = (&self.content, self.ndjson.as_mut()) {
            nj.rebuild(lines);
        }
        self.scroll = 0;
        self.hscroll = 0;
        self.lower = None;
        self.line_index.clear();
        self.match_line = None;
    }

    /// Set or clear the NDJSON field filter (empty string clears it).
    /// Ignored on Markdown files so the Markdown view is never shadowed.
    pub fn set_json_filter(&mut self, expr: &str) {
        if self.md.is_some() || self.env_masked() {
            return;
        }
        if self.ndjson.is_none()
            && let Content::Text { lines, .. } = &self.content
        {
            self.ndjson = Some(NdjsonView::new(lines));
        }
        if let Some(nj) = self.ndjson.as_mut() {
            let trimmed = expr.trim();
            nj.filter = (!trimmed.is_empty()).then(|| trimmed.to_string());
        }
        self.rebuild_ndjson();
        self.notice = self.field_filter_notice();
    }

    /// What to tell about a field filter (`key=value`): its pattern is no
    /// valid regex (plain lines never match), or, once per viewer, that plain
    /// lines are matched as text.
    fn field_filter_notice(&mut self) -> Option<String> {
        let (Some(nj), Content::Text { lines, .. }) = (self.ndjson.as_mut(), &self.content) else {
            return None;
        };
        let pat = nj.filter.as_deref()?;
        crate::ndjson::parse_filter(pat)?;
        if crate::ndjson::compile_plain_fallback(pat).is_none() {
            return Some(crate::tr!(
                "'{pat}'는 올바른 정규식이 아님: 일반 줄은 걸러지지 않음",
                "'{pat}' is not a valid regex: plain lines never match"
            ));
        }
        if nj.plain_notice_done
            || !crate::ndjson::mostly_plain(lines.iter().take(200).map(|l| l.as_str()))
        {
            return None;
        }
        nj.plain_notice_done = true;
        Some(
            crate::i18n::t(
                "필드 필터는 JSON 줄에만 적용됨: 일반 줄은 글자 그대로 찾음 (예: level!=debug도 글자로)",
                "Field filters apply to JSON lines: plain lines are matched as text (even level!=debug)",
            )
            .to_string(),
        )
    }

    /// Active NDJSON render mode, if this viewer is showing NDJSON.
    pub fn json_mode(&self) -> Option<crate::ndjson::RenderMode> {
        self.ndjson.as_ref().map(|nj| nj.mode)
    }

    /// Why `action` does nothing with what is shown.
    pub fn why_not(&self, action: Action) -> Option<&'static str> {
        use crate::i18n::t;
        let text = matches!(self.content, Content::Text { .. });
        let source = t(
            "글자로 된 파일에서만 됨 (Markdown 파일은 안 됨)",
            "Only for a text file (not a Markdown one)",
        );
        let masked_block = t(
            "값이 가려진 상태에서는 안 됨 (v로 보기)",
            "Not available while values are hidden (v to show)",
        );
        if let Some(tree) = self.fold_view() {
            return match action {
                Action::SearchNext if !tree.searched() => Some(t(
                    "먼저 찾을 말을 넣으세요 (/)",
                    "Search for something first (/)",
                )),
                Action::FollowFilter => Some(t(
                    "접어 보기에서는 안 됨 (J로 원문 보기)",
                    "Not in the folding view (J shows the source)",
                )),
                Action::ToggleMarkdown => Some(t("Markdown 파일이 아님", "Not a Markdown file")),
                Action::ToggleEnvMask => Some(t("가릴 .env 파일이 아님", "Not a masked .env file")),
                _ => None,
            };
        }
        match action {
            Action::Search
            | Action::SearchNext
            | Action::FollowFilter
            | Action::ToggleJson
            | Action::ToggleMarkdown
            | Action::ToggleEnvMask
                if self.content == Content::Loading =>
            {
                Some(t("아직 읽는 중", "Still being read"))
            }
            Action::Search if self.lines().is_empty() => {
                Some(t("찾을 글자가 없음", "There is no text to search"))
            }
            Action::SearchNext if self.query.is_none() => Some(t(
                "먼저 찾을 말을 넣으세요 (/)",
                "Search for something first (/)",
            )),
            Action::FollowFilter if self.env_masked() => Some(masked_block),
            Action::FollowFilter if self.md.is_some() || !text => Some(source),
            Action::ToggleJson if self.env_masked() => Some(masked_block),
            Action::ToggleJson if self.md.is_some() || (self.ndjson.is_none() && !text) => {
                Some(source)
            }
            Action::ToggleMarkdown if self.md.is_none() => {
                Some(t("Markdown 파일이 아님", "Not a Markdown file"))
            }
            Action::ToggleEnvMask if self.env.is_none() => {
                Some(t("가릴 .env 파일이 아님", "Not a masked .env file"))
            }
            _ => None,
        }
    }

    /// Apply a viewer-context action; returns true when the viewer should close.
    pub fn apply(&mut self, action: Action) -> bool {
        if let Some(fold) = self.fold.as_mut() {
            match action {
                Action::Quit | Action::Cancel => return true,
                Action::ToggleJson => {
                    fold.raw = !fold.raw;
                    self.notice = None;
                    return false;
                }
                _ if !fold.raw => {
                    fold.view.action(action);
                    return false;
                }
                _ => {}
            }
        }
        let max = self.max_scroll();
        let page = self.rows.max(1);
        match action {
            Action::Quit | Action::Cancel => return true,
            Action::CursorUp => self.scroll = self.scroll.saturating_sub(1),
            Action::CursorDown => self.scroll = (self.scroll + 1).min(max),
            Action::PageUp => self.scroll = self.scroll.saturating_sub(page),
            Action::PageDown => self.scroll = (self.scroll + page).min(max),
            Action::Home => self.scroll = 0,
            Action::End => self.scroll = max,
            Action::ScrollLeft => self.hscroll = self.hscroll.saturating_sub(HSTEP),
            Action::ScrollRight => self.hscroll = (self.hscroll + HSTEP).min(self.max_hscroll()),
            Action::Search if !self.lines().is_empty() => {
                self.notice = None;
                self.input_kind = ViewerInputKind::Search;
                self.input = Some(String::new());
            }
            Action::FollowFilter
                if self.md.is_none()
                    && !self.env_masked()
                    && matches!(self.content, Content::Text { .. }) =>
            {
                self.notice = None;
                self.input_kind = ViewerInputKind::Filter;
                let cur = self
                    .ndjson
                    .as_ref()
                    .and_then(|nj| nj.filter.clone())
                    .unwrap_or_default();
                self.input = Some(cur);
            }
            Action::ToggleJson if self.md.is_none() && !self.env_masked() => {
                if let Some(nj) = self.ndjson.as_mut() {
                    nj.mode = nj.mode.next();
                    self.rebuild_ndjson();
                } else if let Content::Text { lines, .. } = &self.content {
                    self.ndjson = Some(NdjsonView::new(lines));
                    self.scroll = 0;
                    self.hscroll = 0;
                    self.lower = None;
                    self.line_index.clear();
                    self.match_line = None;
                }
            }
            Action::ToggleEnvMask => {
                if let Some(env) = self.env.as_mut() {
                    env.masked = !env.masked;
                    if env.masked {
                        self.ndjson = None;
                    }
                    self.hscroll = 0;
                    self.lower = None;
                    self.line_index.clear();
                    self.match_line = None;
                    self.notice = None;
                }
            }
            Action::SearchNext if self.query.is_some() => {
                self.find(self.match_line.map_or(self.scroll, |m| m + 1));
            }
            Action::ToggleMarkdown => {
                if let Some(m) = self.md.as_mut() {
                    m.raw = !m.raw;
                    m.width = 0;
                    self.scroll = 0;
                    self.hscroll = 0;
                    self.lower = None;
                    self.line_index.clear();
                    self.match_line = None;
                }
            }
            _ => {}
        }
        false
    }

    /// Search `query` from line `from` (wrapping); scrolls to the match.
    fn find(&mut self, from: usize) {
        let Some(q) = self.query.clone() else {
            return;
        };
        let needle = q.to_lowercase();
        if self.lower.is_none() {
            self.lower_builds += 1;
            self.lower = Some(self.lines().iter().map(|l| l.to_lowercase()).collect());
        }
        let lower = self.lower.as_deref().unwrap_or_default();
        let n = lower.len();
        let hit = (0..n)
            .map(|i| (from + i) % n)
            .find(|&idx| lower[idx].contains(&needle));
        match hit {
            Some(idx) => {
                self.match_line = Some(idx);
                self.scroll = idx.min(self.max_scroll());
                self.notice = None;
            }
            None if self.part_read() => {
                self.notice = Some(crate::tr!(
                    "찾을 수 없음: {q} (읽은 부분만 찾음)",
                    "Not found: {q} (in the part read)"
                ))
            }
            None => self.notice = Some(crate::tr!("찾을 수 없음: {q}", "Not found: {q}")),
        }
    }

    /// Raw key while the search input is open; false: it ended the input and
    /// has still to do what it does elsewhere.
    pub fn input_key(&mut self, key: KeyEvent) -> bool {
        if let Some(tree) = self.fold_view_mut() {
            return tree.type_key(&key);
        }
        let Some(input) = self.input.as_mut() else {
            return false;
        };
        match key.code {
            KeyCode::Esc => self.input = None,
            KeyCode::Backspace => {
                input.pop();
            }
            KeyCode::Enter => {
                let q = self.input.take().unwrap_or_default();
                match self.input_kind {
                    ViewerInputKind::Search => {
                        if !q.is_empty() {
                            self.query = Some(q);
                            self.find(self.scroll);
                        }
                    }
                    ViewerInputKind::Filter => {
                        self.set_json_filter(&q);
                    }
                }
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => input.push(c),
            _ => {}
        }
        true
    }

    /// `N/M` plus the truncation marker; empty while loading or for messages.
    fn counter(&self) -> String {
        let Content::Text { truncated, .. } = &self.content else {
            return String::new();
        };
        if let Some(tree) = self.fold_view() {
            let (at, all) = tree.place();
            return format!("{at}/{all} · [{}]", t("접어 보기", "folding view"));
        }
        // a part of the file counts in the file's lines
        let total = self.lines().len();
        let n = (self.scroll + 1).min(total) + self.skipped;
        let total = total + self.skipped;
        let mut s = format!("{n}/{total}");
        if let Some(env) = &self.env {
            s.push_str(if env.masked {
                t(" · [가려짐 · v 보기]", " · [hidden · v show]")
            } else {
                t(" · [원문 · v 가리기]", " · [plain · v hide]")
            });
        }
        if let Some(nj) = &self.ndjson {
            s.push_str(&format!(" · [{}]", nj.mode.badge()));
            if let Some(f) = &nj.filter {
                let f = crate::compare_view::sanitize(f);
                s.push_str(&crate::tr!(" · 필터: {f}", " · filter: {f}"));
            }
        }
        if *truncated {
            s.push_str(t(" · 잘림", " · truncated"));
        }
        s
    }

    /// Header text: path, line N/M and the truncation marker.
    pub fn header(&self) -> String {
        let c = self.counter();
        if c.is_empty() {
            format!(" {}", crate::platform::shown(&self.path))
        } else {
            format!(" {} · {c}", crate::platform::shown(&self.path))
        }
    }
}

/// `s` from display column `start`, exactly `width` columns wide (cut or
/// padded); clusters straddling the edges are replaced by spaces.
pub fn window(s: &str, start: usize, width: usize) -> String {
    let mut out = String::new();
    let mut col = 0;
    let mut used = 0;
    for g in s.graphemes(true) {
        let w = g.width();
        if col < start {
            let end = col + w;
            col = end;
            if end > start {
                let pad = (end - start).min(width);
                out.push_str(&" ".repeat(pad));
                used += pad;
            }
            continue;
        }
        if used + w > width {
            break;
        }
        out.push_str(g);
        used += w;
        col += w;
    }
    out.push_str(&" ".repeat(width.saturating_sub(used)));
    out
}

/// Same result as [`window`], but starts at the grapheme found through the
/// prebuilt `idx` instead of scanning from the line start.
fn window_indexed(s: &str, idx: &LineIndex, start: usize, width: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    // First grapheme that begins at or after `start`.
    let first = idx.col_starts.partition_point(|&c| c < start);
    if first > 0 && idx.col_ends[first - 1] > start {
        // A wide cluster straddles the left edge: blank its visible part.
        let pad = (idx.col_ends[first - 1] - start).min(width);
        out.push_str(&" ".repeat(pad));
        used += pad;
    }
    if let Some(&b) = idx.byte_starts.get(first) {
        for g in s[b..].graphemes(true) {
            let w = g.width();
            if used + w > width {
                break;
            }
            out.push_str(g);
            used += w;
        }
    }
    out.push_str(&" ".repeat(width.saturating_sub(used)));
    out
}

/// Terminal style of a Markdown piece.
fn md_style(st: &crate::markdown::Style, theme: &Theme) -> Style {
    use crate::markdown::Kind;
    use ratatui::style::Modifier;
    let fg = match st.kind {
        Kind::Text => theme.fg,
        Kind::Heading(_) => theme.title,
        Kind::Code | Kind::CodeBlock => theme.exec,
        Kind::Marker | Kind::Rule | Kind::Table => theme.border,
        Kind::Link => theme.symlink,
        Kind::Url | Kind::Html => theme.hidden,
    };
    let mut s = Style::default().fg(fg).bg(theme.bg);
    if st.bold {
        s = s.add_modifier(Modifier::BOLD);
    }
    if st.italic {
        s = s.add_modifier(Modifier::ITALIC);
    }
    if st.strike {
        s = s.add_modifier(Modifier::CROSSED_OUT);
    }
    if st.kind == Kind::Link {
        s = s.add_modifier(Modifier::UNDERLINED);
    }
    s
}

/// A formatted line from column `start`, exactly `width` columns wide.
/// `widths`: of its pieces; `cut(piece, text, from, width)` is [`window`].
fn md_window(
    line: &crate::markdown::MdLine,
    widths: &[usize],
    mut cut: impl FnMut(usize, &str, usize, usize) -> String,
    start: usize,
    width: usize,
    theme: &Theme,
) -> Vec<ratatui::text::Span<'static>> {
    use ratatui::text::Span;
    let mut out = Vec::new();
    let (mut col, mut used) = (0, 0);
    for (i, ((text, st), w)) in line.iter().zip(widths).enumerate() {
        if used >= width {
            break;
        }
        let end = col + w;
        if end > start {
            let from = col.max(start);
            let piece = (end - from).min(width - used);
            out.push(Span::styled(
                cut(i, text, from - col, piece),
                md_style(st, theme),
            ));
            used += piece;
        }
        col = end;
    }
    out.push(Span::styled(
        " ".repeat(width - used),
        Style::default().fg(theme.fg).bg(theme.bg),
    ));
    out
}

/// The part of a log's line that shows, its pieces in their colours; `None`
/// for a line without any (a very long one, too).
fn log_line(
    text: &str,
    colours: &crate::logcolor::Colours,
    start: usize,
    width: usize,
    base: Style,
) -> Option<Line<'static>> {
    let painted = crate::logcolor::Painted::new(text, colours);
    if painted.is_empty() {
        return None;
    }
    let line = painted.line(text, base);
    Some(Line::from(crate::ui::window_spans(
        &line, start, width, base,
    )))
}

pub fn render(frame: &mut Frame, v: &mut Viewer, theme: &Theme, close_hint: &str) {
    let area = frame.area();
    let (w, h) = (area.width as usize, area.height as usize);
    if w == 0 || h == 0 {
        return;
    }
    let base = Style::default().fg(theme.fg).bg(theme.bg);
    let bar = Style::default().fg(theme.status_fg).bg(theme.status_bg);
    v.rows = h.saturating_sub(2);
    v.cols = w;
    v.layout_md(w);
    v.scroll = v.scroll.min(v.max_scroll());
    v.hscroll = v.hscroll.min(v.max_hscroll());
    spots::note(area, Spot::Turns);

    let counter = v.counter();
    let header = if counter.is_empty() {
        format!(" {}", crate::platform::shown(&v.path))
    } else {
        let room = w.saturating_sub(counter.width() + 4);
        format!(
            " {} · {counter}",
            crate::ui::tail_width(&crate::platform::shown(&v.path), room)
        )
    };
    let mut lines: Vec<Line> = vec![Line::styled(fit_width(&header, w), bar)];
    let icons = v.icons;
    if let Some(tree) = v.fold_view_mut() {
        tree.icons = icons;
        frame.render_widget(Paragraph::new(lines), Rect { height: 1, ..area });
        let rest = Rect {
            y: area.y + 1,
            height: area.height - 1,
            ..area
        };
        let hint = crate::tr!(
            "{close_hint} · J: 원문 · Enter: 접기/펴기 · + -: 모두 · y: JSON 복사",
            "{close_hint} · J: source · Enter: fold · + -: all · y: copy JSON"
        );
        fold_view::render_body(frame, rest, tree, theme, theme.bg, &hint);
        return;
    }
    let log = v.log_colours && !v.env_masked() && crate::logcolor::is_log_path(&v.path);
    let colours = log.then(|| crate::logcolor::Colours::new(theme, theme.bg));

    match &v.content {
        Content::Text { .. } if v.ndjson.is_some() => {
            let nj = v.ndjson.as_ref().expect("ndjson");
            let hl = Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg);
            for (i, row) in nj.rows.iter().enumerate().skip(v.scroll).take(v.rows) {
                let is_match = v.match_line == Some(i);
                match row {
                    JsonRow::Summary(j) if !is_match => {
                        let styled = crate::ndjson::summary_spans(j, base);
                        let spans = crate::ui::window_spans(&styled, v.hscroll, w, base);
                        lines.push(Line::from(spans));
                    }
                    JsonRow::Summary(_) | JsonRow::Plain(_) => {
                        let text = &nj.plain[i];
                        if let Some(line) = (colours.as_ref())
                            .filter(|_| !is_match)
                            .and_then(|c| log_line(text, c, v.hscroll, w, base))
                        {
                            lines.push(line);
                            continue;
                        }
                        let style = if is_match { hl } else { base };
                        lines.push(Line::styled(window(text, v.hscroll, w), style));
                    }
                }
            }
        }
        Content::Text { .. } if v.formatted() => {
            let m = v.md.as_mut().expect("formatted");
            if m.lines.is_empty() && m.pending.0.is_some() {
                lines.push(Line::styled(
                    fit_width(t(" 서식 적용 중…", " Formatting…"), w),
                    base,
                ));
            }
            let visible = v.scroll..v.scroll + v.rows;
            m.index.retain(|(i, _), _| visible.contains(i));
            for (i, l) in m.lines.iter().enumerate().skip(v.scroll).take(v.rows) {
                let cut = |piece: usize, text: &str, from: usize, width: usize| {
                    if from == 0 {
                        return window(text, 0, width);
                    }
                    let idx = m.index.entry((i, piece)).or_insert_with(|| {
                        v.index_builds += 1;
                        LineIndex::build(text)
                    });
                    window_indexed(text, idx, from, width)
                };
                let mut spans = md_window(l, &m.widths[i], cut, v.hscroll, w, theme);
                if v.match_line == Some(i) {
                    let hl = Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg);
                    for s in &mut spans {
                        s.style = hl;
                    }
                }
                lines.push(Line::from(spans));
            }
        }
        Content::Text { lines: text, .. } => {
            let text = match &v.env {
                Some(env) if env.masked => &env.lines,
                _ => text,
            };
            let visible = v.scroll..(v.scroll + v.rows).min(text.len());
            v.line_index.retain(|i, _| visible.contains(i));
            for (i, l) in text.iter().enumerate().skip(v.scroll).take(v.rows) {
                if let Some(line) = (colours.as_ref())
                    .filter(|_| v.match_line != Some(i))
                    .and_then(|c| log_line(l, c, v.hscroll, w, base))
                {
                    lines.push(line);
                    continue;
                }
                let style = if v.match_line == Some(i) {
                    Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg)
                } else {
                    base
                };
                let row = if v.hscroll == 0 {
                    window(l, 0, w)
                } else if l.len() <= v.hscroll {
                    // Every cluster is at least one column and one byte wide
                    // or zero columns: nothing can reach the visible area.
                    " ".repeat(w)
                } else {
                    let idx = v.line_index.entry(i).or_insert_with(|| {
                        v.index_builds += 1;
                        LineIndex::build(l)
                    });
                    window_indexed(l, idx, v.hscroll, w)
                };
                lines.push(Line::styled(row, style));
            }
        }
        Content::Loading => lines.push(Line::styled(
            fit_width(t(" 읽는 중…", " Loading…"), w),
            base,
        )),
        Content::Message(m) => lines.push(Line::styled(fit_width(&format!(" {m}"), w), base)),
        // drawn over the blank rows, below
        Content::Picture(_) => {}
    }
    if h >= 2 {
        while lines.len() < h - 1 {
            lines.push(Line::styled(" ".repeat(w), base));
        }
        lines.truncate(h - 1);
        let footer = match (&v.input, &v.notice) {
            (Some(q), _) => {
                let q = crate::compare_view::sanitize(q);
                let head = match v.input_kind {
                    ViewerInputKind::Search => " /",
                    ViewerInputKind::Filter => t(" 필터: ", " Filter: "),
                };
                crate::ui::typing_foot(head, &q, "", w)
            }
            (None, Some(n)) => format!(" {n}"),
            (None, None) if v.fold.is_some() => crate::tr!(
                " {close_hint} · J: 접어 보기",
                " {close_hint} · J: folding view"
            ),
            (None, None) if v.ndjson.is_some() => {
                let next_badge = v.ndjson.as_ref().unwrap().mode.next().badge();
                crate::tr!(
                    " {close_hint} · J: {next_badge} · f: 필터",
                    " {close_hint} · J: {next_badge} · f: filter"
                )
            }
            (None, None) if v.md.is_some() => {
                let to = if v.formatted() {
                    t("원문", "source")
                } else {
                    t("서식", "formatted")
                };
                format!(" {close_hint} · m: {to}")
            }
            (None, None) => format!(" {close_hint}"),
        };
        lines.push(Line::styled(fit_width(&footer, w), bar));
    } else {
        lines.truncate(h);
    }
    frame.render_widget(Paragraph::new(lines), area);
    if let Content::Picture(p) = &v.content {
        let inner = Rect {
            y: area.y + 1,
            height: area.height.saturating_sub(2),
            ..area
        };
        // (a picture opened before `mask_env` was turned on is not shown on)
        if v.mask_env && v.env_secret {
            let line = Line::styled(fit_width(&p.line(), w), base);
            frame.render_widget(Paragraph::new(line), inner);
        } else {
            crate::ui::draw_picture(frame, inner, p, v.truecolor, base);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn th() -> Theme {
        crate::theme::builtin("mdir").unwrap()
    }

    fn text(n: usize) -> Viewer {
        let mut v = Viewer::loading(PathBuf::from("/tmp/a.txt"));
        v.set_preview(Preview::Text {
            lines: (0..n).map(|i| format!("line{i}")).collect(),
            truncated: false,
        });
        v
    }

    fn draw(v: &mut Viewer, w: u16, h: u16) -> Vec<String> {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| render(f, v, &th(), "q: 닫기")).unwrap();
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

    fn typed(v: &mut Viewer, s: &str) {
        for c in s.chars() {
            v.input_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
    }

    fn enter(v: &mut Viewer) {
        v.input_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    }

    fn log_file(name: &str, lines: &[&str]) -> Viewer {
        let mut v = Viewer::loading(PathBuf::from("/tmp").join(name));
        v.set_preview(Preview::Text {
            lines: lines.iter().map(|s| s.to_string()).collect(),
            truncated: false,
        });
        v
    }

    /// The colours `piece` has where it first stands under the title.
    fn colour_of(
        v: &mut Viewer,
        piece: &str,
    ) -> Vec<(ratatui::style::Color, ratatui::style::Color)> {
        let mut t = Terminal::new(TestBackend::new(60, 6)).unwrap();
        t.draw(|f| render(f, v, &th(), "q: 닫기")).unwrap();
        let buf = t.backend().buffer().clone();
        let rows = draw(v, 60, 6);
        let y = (1..5).find(|&y| rows[y].contains(piece)).unwrap();
        let x = rows[y][..rows[y].find(piece).unwrap()].width();
        let mut all: Vec<_> = (x..x + piece.width())
            .map(|x| &buf[(x as u16, y as u16)])
            .map(|c| (c.fg, c.bg))
            .collect();
        all.dedup();
        all
    }

    #[test]
    fn a_log_has_its_parts_coloured_and_other_text_has_not() {
        use crate::logcolor::{Colours, Part};
        let lines = ["16:05:09 ERROR no answer", "16:05:10 INFO ok"];
        let own = Colours::new(&th(), th().bg);
        let error = [(own.style(Part::Error).fg.unwrap(), th().bg)];
        let plain = [(th().fg, th().bg)];
        let mut v = log_file("app.log", &lines);
        assert_eq!(colour_of(&mut v, "ERROR"), error);
        assert_eq!(colour_of(&mut v, "no answer"), plain);
        v.hscroll = 4;
        assert_eq!(colour_of(&mut v, "ERROR"), error, "moved sideways");
        assert_eq!(draw(&mut v, 60, 6), {
            v.log_colours = false;
            draw(&mut v, 60, 6)
        });
        assert_eq!(colour_of(&mut v, "ERROR"), plain, "switched off");
        let mut v = log_file("app.txt", &lines);
        assert_eq!(colour_of(&mut v, "ERROR"), plain);
    }

    #[test]
    fn the_line_a_search_found_in_a_log_is_marked_whole() {
        let mut v = log_file("app.log", &["16:05:09 ERROR no answer", "16:05:10 INFO ok"]);
        typed(&mut v, "/no");
        v.match_line = Some(0);
        assert_eq!(
            colour_of(&mut v, "16:05:09 ERROR no"),
            [(th().cursor_fg, th().cursor_bg)]
        );
    }

    #[test]
    fn a_log_shows_the_same_text_with_and_without_colours() {
        let long = format!("ERROR {}끝", "한 12 ".repeat(3000));
        let odd = "e\u{301} 한글 WARN 👩\u{200d}💻 192.0.2.7 끝 ERROR\u{301} ".repeat(3);
        let mut v = log_file("app.log", &[&odd, &long, "", "  \"x\"=1 "]);
        for from in 0..30 {
            v.hscroll = from;
            v.log_colours = true;
            let with = draw(&mut v, 41, 6);
            v.log_colours = false;
            assert_eq!(with, draw(&mut v, 41, 6), "{from}");
        }
    }

    #[test]
    fn loading_shows_message_and_ignores_scroll() {
        let mut v = Viewer::loading(PathBuf::from("/x"));
        assert_eq!(v.content, Content::Loading);
        let rows = draw(&mut v, 40, 6);
        assert!(rows.join("").contains("읽는 중"), "{rows:?}");
        assert!(!v.apply(Action::PageDown));
        assert_eq!(v.scroll, 0);
        assert!(v.apply(Action::Quit));
    }

    #[test]
    fn scroll_math_clamps_at_both_ends() {
        let mut v = text(20);
        draw(&mut v, 40, 8); // 6 body rows
        assert_eq!(v.max_scroll(), 14);
        v.apply(Action::CursorUp);
        assert_eq!(v.scroll, 0);
        v.apply(Action::PageDown);
        assert_eq!(v.scroll, 6);
        v.apply(Action::End);
        assert_eq!(v.scroll, 14);
        v.apply(Action::CursorDown);
        assert_eq!(v.scroll, 14);
        v.apply(Action::PageUp);
        assert_eq!(v.scroll, 8);
        v.apply(Action::Home);
        assert_eq!(v.scroll, 0);
    }

    #[test]
    fn close_actions() {
        let mut v = text(3);
        assert!(v.apply(Action::Quit));
        assert!(v.apply(Action::Cancel));
        assert!(!v.apply(Action::Enter));
        assert!(!v.apply(Action::Help));
    }

    #[test]
    fn horizontal_scroll_clamps_to_widest_line() {
        let mut v = Viewer::loading(PathBuf::from("/x"));
        v.set_preview(Preview::Text {
            lines: vec!["a".repeat(30), "b".into()],
            truncated: false,
        });
        draw(&mut v, 22, 6); // 22 columns visible
        v.apply(Action::ScrollRight);
        assert_eq!(v.hscroll, 8);
        v.apply(Action::ScrollRight);
        assert_eq!(v.hscroll, 8, "30 - 22 columns");
        v.apply(Action::ScrollLeft);
        assert_eq!(v.hscroll, 0);
        v.apply(Action::ScrollLeft);
        assert_eq!(v.hscroll, 0);
    }

    #[test]
    fn window_cuts_pads_and_keeps_clusters_whole() {
        assert_eq!(window("abcdef", 2, 3), "cde");
        assert_eq!(window("ab", 0, 4), "ab  ");
        assert_eq!(window("ab", 5, 3), "   ");
        // wide char straddling the left edge becomes a space
        assert_eq!(window("한글", 1, 4), " 글 ");
        assert_eq!(window("한글", 0, 3), "한 ");
        let zwj = "👩\u{200d}💻";
        assert_eq!(window(&format!("{zwj}x"), 0, 2), zwj);
        assert_eq!(window(&format!("{zwj}x"), 1, 2), " x");
    }

    #[test]
    fn window_indexed_matches_window_for_every_start_and_width() {
        let zwj = "👩\u{200d}💻";
        for s in [
            "",
            "abcdef",
            "한글 mixed 텍스트 abc",
            &format!("a{zwj}b한c"),
            "e\u{301}x가",
        ] {
            let idx = LineIndex::build(s);
            for start in 0..(s.width() + 3) {
                for width in 0..8 {
                    assert_eq!(
                        window_indexed(s, &idx, start, width),
                        window(s, start, width),
                        "{s:?} start={start} width={width}"
                    );
                }
            }
        }
    }

    #[test]
    fn hscrolled_render_shows_the_shifted_text() {
        let mut v = Viewer::loading(PathBuf::from("/x"));
        v.set_preview(Preview::Text {
            lines: vec!["0123456789가나다".into()],
            truncated: false,
        });
        draw(&mut v, 8, 5);
        v.apply(Action::ScrollRight);
        let rows = draw(&mut v, 8, 5);
        assert!(rows[1].starts_with("89가나다"), "{:?}", rows[1]);
    }

    #[test]
    fn search_finds_forward_wraps_and_reports_missing() {
        let mut v = Viewer::loading(PathBuf::from("/x"));
        v.set_preview(Preview::Text {
            lines: ["alpha", "beta", "Gamma", "beta2", "delta"]
                .map(String::from)
                .to_vec(),
            truncated: false,
        });
        draw(&mut v, 30, 4); // 2 body rows, max_scroll 3
        v.apply(Action::Search);
        assert_eq!(v.input.as_deref(), Some(""));
        typed(&mut v, "BETA");
        enter(&mut v);
        assert!(v.input.is_none());
        assert_eq!((v.match_line, v.scroll), (Some(1), 1));
        v.apply(Action::SearchNext);
        assert_eq!((v.match_line, v.scroll), (Some(3), 3));
        v.apply(Action::SearchNext);
        assert_eq!(v.match_line, Some(1), "wraps to the first match");
        assert_eq!(v.scroll, 1);
        v.apply(Action::Search);
        typed(&mut v, "zzz");
        enter(&mut v);
        assert!(v.notice.as_deref().unwrap().contains("zzz"));
        assert_eq!(v.match_line, Some(1), "failed search keeps the old match");
    }

    #[test]
    fn search_finds_korean_and_esc_cancels_input() {
        let mut v = Viewer::loading(PathBuf::from("/x"));
        v.set_preview(Preview::Text {
            lines: vec!["하나".into(), "둘 셋".into()],
            truncated: false,
        });
        v.apply(Action::Search);
        typed(&mut v, "셋");
        enter(&mut v);
        assert_eq!(v.match_line, Some(1));
        v.apply(Action::Search);
        typed(&mut v, "x");
        v.input_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        assert_eq!(v.input.as_deref(), Some(""));
        v.input_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(v.input.is_none());
    }

    #[test]
    fn repeated_next_does_not_relowercase_the_document() {
        let mut v = Viewer::loading(PathBuf::from("/x"));
        v.set_preview(Preview::Text {
            lines: ["Alpha", "beta", "BETA2", "gamma", "beta3"]
                .map(String::from)
                .to_vec(),
            truncated: false,
        });
        draw(&mut v, 30, 4);
        v.apply(Action::Search);
        typed(&mut v, "Beta");
        enter(&mut v);
        assert_eq!(v.match_line, Some(1));
        for want in [2, 4, 1, 2] {
            v.apply(Action::SearchNext);
            assert_eq!(v.match_line, Some(want));
        }
        assert_eq!(v.lower_builds, 1, "lowercased once per loaded document");
        // A new document gets its own copy.
        v.set_preview(Preview::Text {
            lines: vec!["Zeta".into()],
            truncated: false,
        });
        v.apply(Action::Search);
        typed(&mut v, "zeta");
        enter(&mut v);
        assert_eq!(v.match_line, Some(0));
        assert_eq!(v.lower_builds, 2);
    }

    #[test]
    fn hscroll_renders_a_long_korean_line_from_a_cached_index() {
        let long: String = "가나다abc라마".repeat(2000); // 14 columns per unit
        let mut v = Viewer::loading(PathBuf::from("/x"));
        v.set_preview(Preview::Text {
            lines: vec!["short".into(), long.clone()],
            truncated: false,
        });
        draw(&mut v, 20, 5);
        v.hscroll = 1001; // lands in the middle of a wide char
        let first = draw(&mut v, 20, 5);
        let again = draw(&mut v, 20, 5);
        assert_eq!(first, again);
        assert_eq!(first[2].trim_end(), window(&long, 1001, 20).trim_end());
        assert_eq!(first[1].trim_end(), "", "short line is scrolled out");
        assert_eq!(
            v.index_builds, 1,
            "only the long visible line is indexed, once across frames"
        );
        v.hscroll += 8;
        draw(&mut v, 20, 5);
        assert_eq!(v.index_builds, 1, "scrolling reuses the index");
    }

    #[test]
    fn a_long_code_line_is_indexed_once_while_scrolling() {
        let long: String = "가나다abc라마".repeat(300);
        let mut v = Viewer::loading(PathBuf::from("/x.md"));
        v.set_preview(Preview::Text {
            lines: vec!["# t".into(), "```".into(), long.clone(), "```".into()],
            truncated: false,
        });
        draw(&mut v, 20, 8);
        assert!(v.formatted());
        assert_eq!(v.index_builds, 0, "nothing to skip yet");
        let shown = v.md.as_ref().unwrap().plain.clone();
        let at = shown.iter().position(|l| l.contains(&long)).unwrap();
        for h in [8, 9, 1001, 1002] {
            v.hscroll = h;
            let got = draw(&mut v, 20, 8);
            assert_eq!(
                got[1 + at].trim_end(),
                window(&shown[at], h, 20).trim_end(),
                "{h}"
            );
        }
        assert_eq!(v.index_builds, 1);
    }

    #[test]
    fn search_next_without_query_does_nothing() {
        let mut v = text(5);
        v.apply(Action::SearchNext);
        assert_eq!((v.match_line, v.scroll), (None, 0));
    }

    #[test]
    fn header_has_path_line_counter_and_truncation_marker() {
        let mut v = text(20);
        draw(&mut v, 60, 8);
        let h = v.header();
        assert!(h.contains("/tmp/a.txt") && h.contains("1/20"), "{h}");
        assert!(!h.contains("잘림"));
        v.apply(Action::PageDown);
        assert!(v.header().contains("7/20"), "{}", v.header());
        v.set_preview(Preview::Text {
            lines: vec!["x".into(); 3],
            truncated: true,
        });
        assert!(v.header().contains("잘림"), "{}", v.header());
    }

    #[test]
    fn binary_empty_and_error_become_messages() {
        let mut v = Viewer::loading(PathBuf::from("/x"));
        v.set_preview(Preview::Binary {
            size: 2048,
            kind: "PNG 이미지",
        });
        assert_eq!(
            v.content,
            Content::Message("바이너리 파일 (PNG 이미지, 2.0K)".into())
        );
        let rows = draw(&mut v, 50, 6);
        assert!(rows.join("").contains("바이너리 파일 (PNG 이미지, 2.0K)"));
        v.set_preview(Preview::Info("원격 디렉터리 · 항목 2개".into()));
        assert_eq!(
            v.content,
            Content::Message("원격 디렉터리 · 항목 2개".into())
        );
        v.set_preview(Preview::Empty);
        assert!(matches!(&v.content, Content::Message(m) if m.contains("빈 파일")));
        v.set_preview(Preview::Error("권한 없음".into()));
        assert!(matches!(&v.content, Content::Message(m) if m.contains("권한 없음")));
        v.apply(Action::Search);
        assert!(v.input.is_none(), "no search on messages");
    }

    #[test]
    fn snapshot_header_body_footer_and_korean_width() {
        let mut v = Viewer::loading(PathBuf::from("/tmp/한글.txt"));
        v.set_preview(Preview::Text {
            lines: vec!["첫째 줄".into(), "second".into(), "셋째".into()],
            truncated: true,
        });
        let rows = draw(&mut v, 40, 6);
        assert!(
            rows[0].contains("/tmp/한글.txt") && rows[0].contains("1/3"),
            "{rows:?}"
        );
        assert!(rows[0].contains("잘림"));
        assert!(rows[1].starts_with("첫째 줄"));
        assert!(rows[2].starts_with("second"));
        assert!(rows[3].starts_with("셋째"));
        assert!(rows[5].contains("q: 닫기"), "{:?}", rows[5]);
    }

    #[test]
    fn footer_shows_search_input() {
        let mut v = text(5);
        v.apply(Action::Search);
        typed(&mut v, "한");
        let rows = draw(&mut v, 40, 6);
        assert!(rows[5].contains("/한"), "{:?}", rows[5]);
    }

    #[test]
    fn a_view_opened_at_a_line_marks_it_and_shows_it() {
        let mut v = Viewer::loading_at(PathBuf::from("/tmp/a.txt"), 40, Some("line39".into()));
        v.set_preview(Preview::Text {
            lines: (0..100).map(|i| format!("line{i}")).collect(),
            truncated: false,
        });
        assert_eq!(v.match_line, Some(39));
        let rows = draw(&mut v, 20, 8);
        assert!(rows.iter().any(|r| r.contains("line39")), "{rows:?}");
        // n goes on to the next match of the text
        assert_eq!(v.query.as_deref(), Some("line39"));
    }

    #[test]
    fn a_line_past_what_was_read_says_so() {
        let mut v = Viewer::loading_at(PathBuf::from("/tmp/a.txt"), 500, None);
        v.set_preview(Preview::Text {
            lines: (0..100).map(|i| format!("line{i}")).collect(),
            truncated: true,
        });
        assert_eq!(v.match_line, None);
        assert!(
            v.notice.as_deref().is_some_and(|n| n.contains("500")),
            "{:?}",
            v.notice
        );
    }

    #[test]
    fn a_line_with_a_tab_still_holds_its_snippet() {
        let mut v =
            Viewer::loading_at(PathBuf::from("/tmp/a.txt"), 1, None).expecting(Some("a b".into()));
        v.set_preview(Preview::Text {
            lines: vec!["a    b".into()],
            truncated: false,
        });
        assert_eq!(v.notice, None);
        let mut v = Viewer::loading_at(PathBuf::from("/tmp/a.txt"), 1, None)
            .expecting(Some("x\u{7}y".into()));
        v.set_preview(Preview::Text {
            lines: vec!["x·y".into()],
            truncated: false,
        });
        assert_eq!(v.notice, None, "a control char as the viewer shows it");
        // found masked, and masking was switched off before the file was read
        let found = format!("KEY={}", crate::envfile::MASK);
        let mut v = Viewer::loading_at(PathBuf::from("/tmp/a.txt"), 1, None).expecting(Some(found));
        v.set_preview(Preview::Text {
            lines: vec!["KEY=fake".into()],
            truncated: false,
        });
        assert_eq!(v.notice, None, "nobody changed the file");
    }

    #[test]
    fn a_part_of_a_file_counts_and_searches_as_the_file() {
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let mut v = Viewer::loading_at(PathBuf::from("/tmp/a.txt"), 105, None);
        v.set_preview_at(
            Preview::Text {
                lines: (101..=110).map(|i| format!("line{i}")).collect(),
                truncated: true,
            },
            100,
        );
        assert_eq!(v.marked_line(), Some("line105"));
        let rows = draw(&mut v, 60, 8);
        assert!(rows.iter().any(|r| r.contains("/110")), "{rows:?}");
        v.apply(Action::Search);
        typed(&mut v, "nowhere");
        enter(&mut v);
        assert!(
            v.notice.as_deref().is_some_and(|n| n.contains("part read")),
            "{:?}",
            v.notice
        );
        // a whole file read again counts from 1
        v.set_preview(Preview::Text {
            lines: vec!["x".into()],
            truncated: false,
        });
        let rows = draw(&mut v, 60, 8);
        assert!(rows.iter().any(|r| r.contains("1/1")), "{rows:?}");
    }

    #[test]
    fn match_line_is_highlighted() {
        let mut v = text(5);
        draw(&mut v, 20, 8);
        v.apply(Action::Search);
        typed(&mut v, "line2");
        enter(&mut v);
        let mut t = Terminal::new(TestBackend::new(20, 8)).unwrap();
        t.draw(|f| render(f, &mut v, &th(), "")).unwrap();
        let buf = t.backend().buffer();
        // everything fits, so line2 stays on body row 3 (screen row 3)
        assert_eq!(buf[(0, 3)].bg, th().cursor_bg);
        assert_ne!(buf[(0, 2)].bg, th().cursor_bg);
    }

    #[test]
    fn tiny_area_does_not_panic() {
        let mut v = text(5);
        draw(&mut v, 3, 2);
        draw(&mut v, 1, 1);
        draw(&mut v, 0, 0);
    }
}

#[cfg(test)]
mod md_tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn th() -> Theme {
        crate::theme::builtin("mdir").unwrap()
    }

    fn md(src: &str) -> Viewer {
        let mut v = Viewer::loading(PathBuf::from("/docs/읽어 보기.md"));
        v.set_preview(Preview::Text {
            lines: src.lines().map(String::from).collect(),
            truncated: false,
        });
        v
    }

    #[test]
    fn markdown_opened_at_a_line_shows_its_source_so_the_line_is_the_file_s() {
        let mut v = Viewer::loading_at(PathBuf::from("/docs/a.md"), 3, None);
        v.set_preview(Preview::Text {
            lines: vec!["# Title".into(), "".into(), "**the** line".into()],
            truncated: false,
        });
        assert_eq!(v.match_line, Some(2));
        let (rows, _) = draw(&mut v, 30, 6);
        assert!(rows.iter().any(|r| r.contains("**the** line")), "{rows:?}");
    }

    fn draw(v: &mut Viewer, w: u16, h: u16) -> (Vec<String>, ratatui::buffer::Buffer) {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| render(f, v, &th(), "q: 닫기")).unwrap();
        let buf = t.backend().buffer().clone();
        let rows = (0..h)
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
            .collect();
        (rows, buf)
    }

    /// Wait for the worker's layout (a big document).
    fn settle(v: &mut Viewer) -> bool {
        let start = std::time::Instant::now();
        let mut got = false;
        while v.md_pending() {
            got |= v.tick_md();
            assert!(start.elapsed() < std::time::Duration::from_secs(30));
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        got
    }

    #[test]
    fn a_big_markdown_file_is_laid_out_off_the_ui_thread() {
        let body = "단어 ".repeat(40);
        let mut src = String::from("# 큰 문서\n\n");
        while src.len() < MD_ASYNC + 1 {
            src.push_str(&body);
            src.push_str("\n\n");
        }
        let mut v = md(&src);
        let (rows, _) = draw(&mut v, 40, 8);
        assert!(rows[1].contains("서식 적용 중"), "{rows:?}");
        assert!(v.md_pending());
        assert!(settle(&mut v), "the layout arrived");
        let (rows, _) = draw(&mut v, 40, 8);
        assert_eq!(rows[1].trim_end(), "큰 문서");
        // resized while the next one is being made: ends at the last width
        let _ = draw(&mut v, 60, 8);
        let _ = draw(&mut v, 30, 8);
        settle(&mut v);
        assert_eq!(v.md.as_ref().unwrap().width, 30, "the newest width wins");
        let (rows, _) = draw(&mut v, 30, 8);
        assert!(rows[4].trim_end().len() <= 30 * 3, "{rows:?}");
        assert!(!v.tick_md(), "nothing more to do");
    }

    #[test]
    fn a_markdown_file_opens_formatted_and_m_shows_the_source() {
        let mut v = md("# 제목\n\n본문 **굵게**\n\n- 항목");
        let (rows, buf) = draw(&mut v, 40, 10);
        assert_eq!(rows[1].trim_end(), "제목");
        assert!(rows[2].starts_with("════"), "{rows:?}");
        assert!(rows[4].starts_with("본문 굵게"), "{rows:?}");
        assert!(rows[6].starts_with("• 항목"), "{rows:?}");
        assert_eq!(buf[(0, 1)].fg, th().title, "heading color");
        assert!(
            buf[(5, 4)]
                .modifier
                .contains(ratatui::style::Modifier::BOLD)
        );
        assert!(rows[9].contains("m:"), "the toggle is shown: {}", rows[9]);
        assert!(!v.apply(Action::ToggleMarkdown));
        let (rows, _) = draw(&mut v, 40, 10);
        assert_eq!(rows[1].trim_end(), "# 제목", "source view");
        assert!(rows[0].contains("1/5"), "{}", rows[0]);
        v.apply(Action::ToggleMarkdown);
        let (rows, _) = draw(&mut v, 40, 10);
        assert_eq!(rows[1].trim_end(), "제목");
    }

    #[test]
    fn a_resize_rewraps_and_long_lines_scroll_sideways() {
        let src = format!(
            "{}\n\n```\n{}ZZEND\n```\n\n| a | b |\n|---|---|\n| {} | x |",
            "단어 ".repeat(30),
            "c".repeat(100),
            "긴셀".repeat(20)
        );
        let mut v = md(&src);
        let (wide, _) = draw(&mut v, 80, 30);
        let (narrow, _) = draw(&mut v, 30, 30);
        let count = |rows: &[String]| rows.iter().filter(|r| r.contains("단어")).count();
        assert!(count(&narrow) > count(&wide), "paragraphs rewrap");
        // the code line is never wrapped: the right part is reached by scrolling
        assert_eq!(narrow.iter().filter(|r| r.contains("ccc")).count(), 1);
        assert!(
            !narrow.iter().any(|r| r.contains("ZZEND")),
            "not yet visible"
        );
        for _ in 0..10 {
            v.apply(Action::ScrollRight);
        }
        let (rows, _) = draw(&mut v, 30, 30);
        assert!(
            rows.iter().any(|r| r.contains("ZZEND")),
            "the end of the code line: {rows:?}"
        );
        for _ in 0..20 {
            v.apply(Action::ScrollRight);
        }
        assert!(v.hscroll > 0);
        let (rows, _) = draw(&mut v, 30, 30);
        assert!(
            rows.iter().any(|r| r.contains("긴셀")),
            "the wide table scrolls"
        );
        for r in &rows {
            assert_eq!(r.width(), 30, "{r:?}");
        }
    }

    #[test]
    fn search_finds_the_formatted_text() {
        let mut v = md("# Title\n\nfirst\n\n**찾는 말** here");
        draw(&mut v, 40, 10);
        v.apply(Action::Search);
        for c in "찾는".chars() {
            v.input_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        v.input_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(v.match_line, Some(5));
    }

    #[test]
    fn plain_text_files_and_empty_markdown_are_unchanged() {
        let mut t = Viewer::loading(PathBuf::from("/a.txt"));
        t.set_preview(Preview::Text {
            lines: vec!["# not a heading".into()],
            truncated: false,
        });
        let (rows, _) = draw(&mut t, 30, 5);
        assert_eq!(rows[1].trim_end(), "# not a heading");
        assert!(!rows[4].contains("m:"));
        let mut e = Viewer::loading(PathBuf::from("/e.md"));
        e.set_preview(Preview::Empty);
        let (rows, _) = draw(&mut e, 30, 5);
        assert!(rows[1].contains("빈 파일"), "{rows:?}");
        e.apply(Action::ToggleMarkdown);
        draw(&mut e, 0, 0);
        draw(&mut e, 3, 2);
    }
}

#[cfg(test)]
mod en_tests {
    use super::*;
    use crate::i18n::{Lang, with_lang};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn draw(v: &mut Viewer, w: u16, h: u16) -> Vec<String> {
        let th = crate::theme::builtin("mdir").unwrap();
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| render(f, v, &th, "Esc/q/F3/F10: close"))
            .unwrap();
        let buf = t.backend().buffer().clone();
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect())
            .collect()
    }

    #[test]
    fn english_footer_hint_loading_and_truncated_header() {
        with_lang(Lang::En, || {
            let mut v = Viewer::loading(PathBuf::from("/tmp/a.txt"));
            let r = draw(&mut v, 40, 5);
            assert!(r[1].starts_with(" Loading…"), "{:?}", r[1]);
            assert!(r[4].starts_with(" Esc/q/F3/F10: close"), "{:?}", r[4]);
            v.set_preview(Preview::Text {
                lines: vec!["a".into(), "b".into()],
                truncated: true,
            });
            let r = draw(&mut v, 40, 5);
            assert!(r[0].contains("1/2 · truncated"), "{:?}", r[0]);
        });
    }

    #[test]
    fn english_messages_and_not_found() {
        with_lang(Lang::En, || {
            let mut v = Viewer::loading(PathBuf::from("/x"));
            v.set_preview(Preview::Binary {
                size: 5,
                kind: "ELF executable",
            });
            assert_eq!(
                v.content,
                Content::Message("Binary file (ELF executable, 5B)".into())
            );
            v.set_preview(Preview::Empty);
            assert_eq!(v.content, Content::Message("Empty file".into()));
            v.set_preview(Preview::Text {
                lines: vec!["abc".into()],
                truncated: false,
            });
            v.query = Some("zzz".into());
            v.apply(Action::SearchNext);
            assert_eq!(v.notice.as_deref(), Some("Not found: zzz"));
        });
    }

    #[test]
    fn ndjson_auto_detects_cycles_modes_filters_and_renders() {
        let mut v = Viewer::loading(PathBuf::from("/var/log/app.jsonl"));
        v.set_preview(Preview::Text {
            lines: vec![
                r#"{"ts":"10:00:00","level":"info","msg":"started"}"#.into(),
                r#"{"ts":"10:00:01","level":"error","msg":"db down","req_id":"r7"}"#.into(),
                "plain warning line".into(),
            ],
            truncated: false,
        });
        assert_eq!(v.json_mode(), Some(crate::ndjson::RenderMode::Summary));
        assert_eq!(v.lines().len(), 3);
        assert!(v.lines()[1].contains("[ERROR] db down"));

        // Field filter narrows to the matching JSON line
        v.set_json_filter("level=error req_id");
        assert_eq!(v.lines().len(), 1);
        assert!(v.lines()[0].contains("db down"));

        // Render snapshot in Summary mode
        let backend = ratatui::backend::TestBackend::new(80, 8);
        let mut term = ratatui::Terminal::new(backend).unwrap();
        let theme = crate::theme::resolve("mdir", &[]).0;
        term.draw(|f| render(f, &mut v, &theme, "q")).unwrap();
        let buf = term.backend().buffer();
        let screen: String = (0..8)
            .map(|y| (0..80).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(screen.contains("[JSON]"), "{screen}");
        assert!(screen.contains("[ERROR]"), "{screen}");
        assert!(screen.contains("db down"), "{screen}");

        // Cycle Summary -> Pretty -> Raw -> Summary (with Pretty & filter-footer snapshots)
        v.apply(Action::ToggleJson);
        assert_eq!(v.json_mode(), Some(crate::ndjson::RenderMode::Pretty));
        assert!(v.lines().len() > 2);
        assert_eq!(v.lines()[0], "{");
        v.apply(Action::FollowFilter);
        term.draw(|f| render(f, &mut v, &theme, "q")).unwrap();
        let buf = term.backend().buffer();
        let pretty_screen: String = (0..8)
            .map(|y| (0..80).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(pretty_screen.contains("[JSON+]"), "{pretty_screen}");
        assert!(
            pretty_screen.contains(&format!("level=error req_id{}", crate::ui::CARET)),
            "{pretty_screen}"
        );
        v.input = None;

        v.apply(Action::ToggleJson);
        assert_eq!(v.json_mode(), Some(crate::ndjson::RenderMode::Raw));
        assert_eq!(v.lines().len(), 1);
        assert!(v.lines()[0].starts_with('{'));

        v.apply(Action::ToggleJson);
        assert_eq!(v.json_mode(), Some(crate::ndjson::RenderMode::Summary));

        // Pressing ToggleJson or FollowFilter on a Markdown file must not hide the Markdown view
        let mut mdv = Viewer::loading(PathBuf::from("/docs/readme.md"));
        mdv.set_preview(Preview::Text {
            lines: vec!["# Title".into(), "body".into()],
            truncated: false,
        });
        assert!(mdv.formatted());
        mdv.apply(Action::ToggleJson);
        assert_eq!(mdv.json_mode(), None);
        mdv.apply(Action::FollowFilter);
        assert!(mdv.input.is_none());
        mdv.set_json_filter("level=error");
        assert_eq!(mdv.json_mode(), None);
        assert!(mdv.formatted());

        // Plain/logfmt file in F3 viewer falls back to regex for field-like filters
        let mut logv = Viewer::loading(PathBuf::from("/var/log/plain.log"));
        logv.set_preview(Preview::Text {
            lines: vec![
                "ts=1 status=200 ok".into(),
                "ts=2 STATUS=500 boom".into(),
                r#"{"status":200,"note":"status=500"}"#.into(),
            ],
            truncated: false,
        });
        logv.set_json_filter("status=500");
        assert_eq!(logv.lines(), &["ts=2 STATUS=500 boom".to_string()]);
    }

    fn text_viewer(lines: &[&str]) -> Viewer {
        let mut v = Viewer::loading(PathBuf::from("/tmp/app.log"));
        v.set_preview(Preview::Text {
            lines: lines.iter().map(|l| l.to_string()).collect(),
            truncated: false,
        });
        v
    }

    #[test]
    fn a_field_filter_on_a_mostly_plain_file_tells_once_and_a_bad_regex_tells_always() {
        with_lang(Lang::En, || {
            let mut v = text_viewer(&["a=1", "b=2", r#"{"a":1}"#]);
            v.set_json_filter("level!=debug");
            let n = v.notice.clone().expect("notice");
            assert!(n.contains("plain lines are matched as text"), "{n}");
            v.set_json_filter("level=error");
            assert!(v.notice.is_none(), "only once");
            v.set_json_filter("msg~[");
            let n = v.notice.clone().expect("notice");
            assert!(n.contains("not a valid regex"), "{n}");

            let mut j = text_viewer(&[r#"{"a":1}"#, r#"{"a":2}"#, "x"]);
            j.set_json_filter("a=1");
            assert!(j.notice.is_none());
        });
    }
}
