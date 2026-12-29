//! Server and folder shared wiki: pure path bijection, ancestor inheritance,
//! untrusted Markdown sanitization, and width-cached rendering. No I/O.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::dircmp::NameRule;
use crate::markdown::{self, MdLine};
use crate::theme::Theme;

/// Maximum bytes of a single wiki Markdown file we read.
pub const MAX_WIKI_BYTES: usize = 256 * 1024;
/// Maximum number of wiki pages indexed per scope (`wiki_dir`).
pub const MAX_WIKI_PAGES: usize = 2_000;
/// Maximum directory depth scanned inside `wiki_dir`.
pub const MAX_SCAN_DEPTH: usize = 12;
/// Maximum filename bytes on standard filesystems (ext4, APFS, XFS, NTFS UTF-8).
const MAX_COMPONENT_BYTES: usize = 255;
/// Maximum cached terminal widths per [`WikiDoc`].
const MAX_CACHED_WIDTHS: usize = 4;
/// Prefix cap for non-scrolling info-column rendering (keeps even a 256 KiB
/// wiki page well under 5 ms on the UI thread while `clean_source` stays whole
/// for the future scrollable wiki window).
const INFO_MAX_BYTES: usize = 16 * 1024;
const INFO_MAX_RAW_LINES: usize = 120;

/// Sentinel folder path for the machine-wide `index.md` on Windows (`/` on Unix).
pub const WINDOWS_ROOT_SENTINEL: &str = "\\";

/// Whether a resolved wiki document belongs to the current folder itself or
/// was inherited from an ancestor folder (or root `index.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchKind {
    Exact,
    Inherited,
}

/// One indexed wiki page inside `wiki_dir`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WikiEntry {
    /// Logical folder path this page documents (`/` for `index.md` on Unix,
    /// `\` for `index.md` on Windows, `C:\...` for `pages/C/...` on Windows).
    pub folder: PathBuf,
    /// Relative path inside `wiki_dir` (`index.md` or `pages/<rel>.md`,
    /// always forward-slash normalized for cross-platform determinism).
    pub rel_file: PathBuf,
}

/// Result of resolving a panel's `cwd` against [`WikiIndex`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedWiki {
    pub entry: WikiEntry,
    pub kind: MatchKind,
}

impl ResolvedWiki {
    /// True when the inherited document is the root overview (`index.md`).
    pub fn is_root_overview(&self) -> bool {
        self.entry.rel_file == Path::new("index.md")
    }
}

/// Check that a single path segment is non-empty, not `.` or `..`, has no
/// path separators or control characters, and fits within `max_bytes`.
fn valid_segment(seg: &str, max_bytes: usize, windows: bool) -> bool {
    if seg.is_empty() || seg == "." || seg == ".." || seg.len() > max_bytes {
        return false;
    }
    if seg.chars().any(|c| c.is_control() || c == '/' || c == '\\') {
        return false;
    }
    if windows && seg.contains(':') {
        return false;
    }
    true
}

/// True if `text` looks like a Windows UNC path (`\\server\share` or `//server/share`).
fn is_unc_text(text: &str) -> bool {
    text.starts_with(r"\\") || text.starts_with("//")
}

/// Parse a logical folder path into canonical segments (`None` for non-UTF-8,
/// control characters, `..`, >255-byte names, relative paths, or Windows UNC).
///
/// Returns `Ok(Vec::new())` for the root overview (`/` on Unix, `\` on Windows),
/// or `Ok(segments)` where on Windows `segments[0]` is the single uppercase
/// ASCII drive letter (`"C"`).
fn split_folder_segments(folder: &Path, windows: bool) -> Option<Vec<String>> {
    let shown = if windows {
        crate::platform::shown_path(folder)
    } else {
        folder.to_path_buf()
    };
    let raw = shown.to_str()?;
    if raw.is_empty() || raw.chars().any(char::is_control) {
        return None;
    }
    if windows {
        if is_unc_text(raw) {
            return None;
        }
        let norm = raw.replace('/', "\\");
        if norm == WINDOWS_ROOT_SENTINEL {
            return Some(Vec::new());
        }
        let bytes = norm.as_bytes();
        if bytes.len() < 2 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' {
            return None;
        }
        let rest = &norm[2..];
        if !rest.is_empty() && !rest.starts_with('\\') {
            return None;
        }
        let drive = (bytes[0].to_ascii_uppercase() as char).to_string();
        let mut out = vec![drive];
        for seg in rest.split('\\').filter(|s| !s.is_empty()) {
            if !valid_segment(seg, MAX_COMPONENT_BYTES, true) {
                return None;
            }
            out.push(seg.to_string());
        }
        Some(out)
    } else {
        if !raw.starts_with('/') {
            return None;
        }
        let mut out = Vec::new();
        for seg in raw.split('/').filter(|s| !s.is_empty()) {
            if !valid_segment(seg, MAX_COMPONENT_BYTES, false) {
                return None;
            }
            out.push(seg.to_string());
        }
        Some(out)
    }
}

/// Build the canonical folder `PathBuf` from validated segments.
fn join_folder_segments(segments: &[String], windows: bool) -> PathBuf {
    if segments.is_empty() {
        return if windows {
            PathBuf::from(WINDOWS_ROOT_SENTINEL)
        } else {
            PathBuf::from("/")
        };
    }
    if windows {
        let mut s = format!("{}:\\", segments[0]);
        if segments.len() > 1 {
            s.push_str(&segments[1..].join("\\"));
        }
        PathBuf::from(s)
    } else {
        PathBuf::from(format!("/{}", segments.join("/")))
    }
}

/// Map a folder path to its relative Markdown file inside `wiki_dir`.
///
/// Strict 1:1 bijection:
/// - `/` (or `\` machine sentinel on Windows) -> `index.md`
/// - `/<a/b>` -> `pages/a/b.md`
/// - `C:\` -> `pages/C.md`, `C:\Users\me` -> `pages/C/Users/me.md`
///
/// Returns `None` (no wiki, not an error) when the path is non-UTF-8, relative,
/// a Windows UNC share, contains control characters or `.`/`..`, or any
/// generated filename component would exceed 255 bytes.
pub fn folder_to_rel(folder: &Path, windows: bool) -> Option<PathBuf> {
    let segments = split_folder_segments(folder, windows)?;
    if segments.is_empty() {
        return Some(PathBuf::from("index.md"));
    }
    let last_idx = segments.len() - 1;
    // The leaf gets `.md` (+3 bytes), so its stem must be <= 252 bytes.
    if segments[last_idx].len() + 3 > MAX_COMPONENT_BYTES {
        return None;
    }
    let mut rel = String::from("pages");
    for (i, seg) in segments.iter().enumerate() {
        rel.push('/');
        rel.push_str(seg);
        if i == last_idx {
            rel.push_str(".md");
        }
    }
    Some(PathBuf::from(rel))
}

/// Inverse of [`folder_to_rel`]: map a relative Markdown path inside `wiki_dir`
/// back to the logical folder path it documents.
///
/// Only canonical paths (`index.md` and `pages/<rel>.md`) are accepted so the
/// mapping is strictly 1:1 (`pages/etc/nginx/index.md` maps ONLY to
/// `/etc/nginx/index`, never as a fallback for `/etc/nginx`).
pub fn rel_to_folder(rel: &Path, windows: bool) -> Option<PathBuf> {
    let raw = rel.to_str()?;
    if raw.is_empty() || raw.chars().any(char::is_control) {
        return None;
    }
    let norm = if windows {
        raw.replace('\\', "/")
    } else {
        if raw.starts_with('/') {
            return None;
        }
        raw.to_string()
    };
    if norm.starts_with('/') || norm.ends_with('/') {
        return None;
    }
    let parts: Vec<&str> = norm.split('/').collect();
    if parts
        .iter()
        .any(|p| p.is_empty() || *p == "." || *p == "..")
    {
        return None;
    }
    if parts.as_slice() == ["index.md"] {
        return Some(join_folder_segments(&[], windows));
    }
    if parts.len() < 2 || parts[0] != "pages" {
        return None;
    }
    let page_parts = &parts[1..];
    if page_parts.len() > MAX_SCAN_DEPTH {
        return None;
    }
    let last_file = page_parts[page_parts.len() - 1];
    if last_file.len() > MAX_COMPONENT_BYTES {
        return None;
    }
    let stem = last_file.strip_suffix(".md")?;
    let mut segments = Vec::with_capacity(page_parts.len());
    for (i, &seg) in page_parts.iter().enumerate() {
        let s = if i + 1 == page_parts.len() { stem } else { seg };
        if !valid_segment(s, MAX_COMPONENT_BYTES, windows) {
            return None;
        }
        if windows && i == 0 {
            if s.len() != 1 || !s.as_bytes()[0].is_ascii_alphabetic() {
                return None;
            }
            segments.push(s.to_ascii_uppercase());
        } else {
            segments.push(s.to_string());
        }
    }
    Some(join_folder_segments(&segments, windows))
}

/// Folded lookup key for a validated segment list under `names`.
fn folded_segments_key(segments: &[String], names: NameRule) -> String {
    if segments.is_empty() {
        return "/".to_string();
    }
    let mut out = String::new();
    for seg in segments {
        out.push('/');
        out.push_str(&names.fold(seg));
    }
    out
}

/// In-memory table of contents for one `wiki_dir` scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WikiIndex {
    entries: BTreeMap<String, WikiEntry>,
    windows: bool,
    names: NameRule,
    /// True when scanning hit [`MAX_WIKI_PAGES`] and stopped early.
    pub truncated: bool,
    /// Subdirectory scan errors encountered (e.g. unreadable subfolder).
    pub scan_errors: usize,
}

impl Default for WikiIndex {
    fn default() -> Self {
        Self::new(false, NameRule::EXACT)
    }
}

impl WikiIndex {
    pub fn new(windows: bool, names: NameRule) -> Self {
        Self {
            entries: BTreeMap::new(),
            windows,
            names,
            truncated: false,
            scan_errors: 0,
        }
    }

    /// Build a [`WikiIndex`] from relative file paths discovered under `wiki_dir`.
    /// Non-matching files are ignored; case-insensitive collisions resolve
    /// deterministically by sorted relative path.
    pub fn from_rel_files<I>(rel_files: I, windows: bool, names: NameRule) -> Self
    where
        I: IntoIterator<Item = PathBuf>,
    {
        let mut normalized: Vec<(String, PathBuf)> = rel_files
            .into_iter()
            .filter_map(|rel| {
                let s = rel.to_str()?;
                let norm = if windows {
                    s.replace('\\', "/")
                } else {
                    s.to_string()
                };
                Some((norm.clone(), PathBuf::from(norm)))
            })
            .collect();
        normalized.sort_by(|a, b| a.0.cmp(&b.0));
        let mut idx = Self::new(windows, names);
        for (_, rel) in normalized {
            let Some(folder) = rel_to_folder(&rel, windows) else {
                continue;
            };
            let Some(segments) = split_folder_segments(&folder, windows) else {
                continue;
            };
            let key = folded_segments_key(&segments, names);
            idx.entries.entry(key).or_insert(WikiEntry {
                folder,
                rel_file: rel,
            });
        }
        idx
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Ordered entries for a future TOC view.
    pub fn entries(&self) -> impl Iterator<Item = &WikiEntry> {
        self.entries.values()
    }

    /// Resolve `cwd` to its exact wiki page, or else the nearest documented
    /// ancestor folder (including root `index.md`). O(depth), zero I/O.
    pub fn resolve(&self, cwd: &Path) -> Option<ResolvedWiki> {
        if self.entries.is_empty() {
            return None;
        }
        let mut segments = split_folder_segments(cwd, self.windows)?;
        let mut exact = true;
        loop {
            let key = folded_segments_key(&segments, self.names);
            if let Some(entry) = self.entries.get(&key) {
                return Some(ResolvedWiki {
                    entry: entry.clone(),
                    kind: if exact {
                        MatchKind::Exact
                    } else {
                        MatchKind::Inherited
                    },
                });
            }
            if segments.is_empty() {
                return None;
            }
            segments.pop();
            exact = false;
        }
    }
}

/// Sanitize one untrusted Markdown document:
/// - Normalizes `\r\n` and `\r` to `\n`
/// - Strips ANSI/CSI/OSC escape sequences, controls, BiDi overrides/isolates,
///   zero-width spoofing characters, and filler characters
/// - Extracts optional YAML frontmatter (`title:`)
/// - Expands Obsidian `[[target|label]]` links so `label` NEVER hides `target`
pub fn sanitize_markdown(raw: &str) -> (Option<String>, String) {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    // Strip ANSI / OSC / CSI / control / BiDi line by line while keeping blank lines!
    let mut cleaned_lines: Vec<String> = Vec::new();
    for raw_line in normalized.split('\n') {
        if raw_line.is_empty() {
            cleaned_lines.push(String::new());
            continue;
        }
        let parsed = crate::ansi::parse_lines(raw_line);
        let plain = match parsed.first() {
            Some(l) => crate::ansi::plain(l),
            None => String::new(),
        };
        cleaned_lines.push(crate::dialog::clean(&plain));
    }

    let (fm_title, body_slice) = extract_frontmatter(&cleaned_lines);
    let rewritten = rewrite_wikilinks(body_slice);
    let title = fm_title.or_else(|| first_heading(&rewritten));
    (title, rewritten.join("\n"))
}

/// Extract optional YAML frontmatter (`---` ... `---` at top of document).
fn extract_frontmatter(lines: &[String]) -> (Option<String>, &[String]) {
    if lines.first().map(String::as_str) != Some("---") {
        return (None, lines);
    }
    let max_scan = lines.len().min(40);
    let Some(end_offset) = lines[1..max_scan]
        .iter()
        .position(|l| l.trim() == "---" || l.trim() == "...")
    else {
        return (None, lines);
    };
    let end_idx = 1 + end_offset;
    let mut title = None;
    for fm_line in &lines[1..end_idx] {
        if let Some(rest) = fm_line.trim().strip_prefix("title:") {
            let val = rest.trim().trim_matches('"').trim_matches('\'').trim();
            if !val.is_empty() {
                title = Some(val.to_string());
            }
        }
    }
    (title, &lines[end_idx + 1..])
}

fn first_heading(lines: &[String]) -> Option<String> {
    let mut in_fence = false;
    for line in lines {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix('#') {
            let rest = rest.trim_start_matches('#');
            if rest.starts_with(' ') || rest.is_empty() {
                let t = rest.trim();
                if !t.is_empty() {
                    return Some(t.to_string());
                }
            }
        }
    }
    None
}

/// Rewrite Obsidian `[[target]]` / `[[target|label]]` outside fenced and inline
/// code so `label` never hides `target`:
/// - `[[/etc/nginx]]` -> `[[/etc/nginx]]`
/// - `[[/etc/nginx|Nginx 설정]]` -> `Nginx 설정 ([[/etc/nginx]])`
fn rewrite_wikilinks(lines: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(lines.len());
    let mut fence: Option<&'static str> = None;
    for line in lines {
        let trimmed = line.trim_start();
        if let Some(f) = fence {
            if trimmed.starts_with(f) {
                fence = None;
            }
            out.push(line.clone());
            continue;
        }
        if trimmed.starts_with("```") {
            fence = Some("```");
            out.push(line.clone());
            continue;
        }
        if trimmed.starts_with("~~~") {
            fence = Some("~~~");
            out.push(line.clone());
            continue;
        }
        out.push(rewrite_wikilinks_inline(line));
    }
    out
}

fn rewrite_wikilinks_inline(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut in_code = false;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            in_code = !in_code;
            out.push('`');
            i += 1;
            continue;
        }
        if !in_code
            && i + 1 < bytes.len()
            && bytes[i] == b'['
            && bytes[i + 1] == b'['
            && let Some(rel_end) = line[i + 2..].find("]]")
        {
            let inner = &line[i + 2..i + 2 + rel_end];
            if !inner.contains('\n') && !inner.contains('[') {
                match inner.split_once('|') {
                    Some((target, alias)) => {
                        let target = target.trim();
                        let alias = alias.trim();
                        if alias.is_empty() || alias == target {
                            out.push_str(&format!("[[{target}]]"));
                        } else {
                            out.push_str(&format!("{alias} ([[{target}]])"));
                        }
                    }
                    None => {
                        let target = inner.trim();
                        out.push_str(&format!("[[{target}]]"));
                    }
                }
                i += 2 + rel_end + 2;
                continue;
            }
        }
        let ch = line[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Terminal style of a Markdown segment (shared theme mapping with the viewer).
pub fn md_style(st: &markdown::Style, theme: &Theme) -> Style {
    use markdown::Kind;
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

/// Prefix of `src` bounded to at most `INFO_MAX_RAW_LINES` lines and
/// `INFO_MAX_BYTES` bytes (on a UTF-8 char boundary), plus whether it was cut.
fn info_prefix(src: &str) -> (&str, bool) {
    let mut end = src.len();
    let mut lines = 0usize;
    let mut cut = false;
    for (idx, ch) in src.char_indices() {
        if idx >= INFO_MAX_BYTES {
            end = idx;
            cut = true;
            break;
        }
        if ch == '\n' {
            lines += 1;
            if lines >= INFO_MAX_RAW_LINES {
                end = idx;
                cut = true;
                break;
            }
        }
    }
    (&src[..end], cut)
}

/// Pre-rendered full Markdown layout plus cached plain and lowercased text
/// lines so drawing and `/` search never allocate per frame (HDIR-497).
#[derive(Debug)]
pub struct FullLayout {
    pub lines: Vec<MdLine>,
    pub plain: Vec<String>,
    pub plain_lower: Vec<String>,
}

/// Pre-split raw text lines plus cached lowercased lines for `m` raw view.
#[derive(Debug)]
pub struct RawLayout {
    pub lines: Vec<String>,
    pub lines_lower: Vec<String>,
}

static NEXT_WIKI_DOC_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// A loaded, sanitized wiki document with per-width layout caching so the body
/// is rendered at most once per column width.
#[derive(Debug)]
pub struct WikiDoc {
    pub id: u64,
    pub title: Option<String>,
    pub clean_source: String,
    pub truncated: bool,
    /// Info-column prefix layouts (fast 16 KiB / 120-line prefix).
    layouts: Mutex<Vec<(usize, Arc<Vec<MdLine>>)>>,
    /// Full-document layouts for the scrollable wiki tool window (HDIR-497).
    full_layouts: Mutex<Vec<(usize, Arc<FullLayout>)>>,
    /// Pre-split raw lines for the `m` raw toggle (HDIR-497).
    raw_layout: Mutex<Option<Arc<RawLayout>>>,
    renders: AtomicUsize,
}

impl Clone for WikiDoc {
    fn clone(&self) -> Self {
        let cached = self.layouts.lock().unwrap().clone();
        let full_cached = self.full_layouts.lock().unwrap().clone();
        let raw_cached = self.raw_layout.lock().unwrap().clone();
        Self {
            id: self.id,
            title: self.title.clone(),
            clean_source: self.clean_source.clone(),
            truncated: self.truncated,
            layouts: Mutex::new(cached),
            full_layouts: Mutex::new(full_cached),
            raw_layout: Mutex::new(raw_cached),
            renders: AtomicUsize::new(self.renders.load(Ordering::Relaxed)),
        }
    }
}

impl PartialEq for WikiDoc {
    fn eq(&self, other: &Self) -> bool {
        self.title == other.title
            && self.clean_source == other.clean_source
            && self.truncated == other.truncated
    }
}

impl Eq for WikiDoc {}

impl WikiDoc {
    /// Sanitize raw UTF-8 wiki text and prepare a cacheable [`WikiDoc`].
    pub fn parse(raw: &str, truncated: bool) -> Self {
        let (title, clean_source) = sanitize_markdown(raw);
        Self {
            id: NEXT_WIKI_DOC_ID.fetch_add(1, Ordering::Relaxed),
            title,
            clean_source,
            truncated,
            layouts: Mutex::new(Vec::new()),
            full_layouts: Mutex::new(Vec::new()),
            raw_layout: Mutex::new(None),
            renders: AtomicUsize::new(0),
        }
    }

    /// Build a full sanitized Markdown layout plus plain/lowercased search
    /// lines for `width`. Safe to run on a background worker thread.
    pub fn build_full_layout(clean_source: &str, truncated: bool, width: usize) -> Arc<FullLayout> {
        let width = width.max(1);
        let mut rendered = markdown::render(clean_source, width);
        if truncated {
            if !rendered.is_empty() {
                rendered.push(Vec::new());
            }
            rendered.push(vec![(
                crate::i18n::t("… (문서가 길어 잘림)", "… (truncated)").to_string(),
                markdown::Style {
                    kind: markdown::Kind::Url,
                    bold: false,
                    italic: false,
                    strike: false,
                },
            )]);
        }
        let mut plain = Vec::with_capacity(rendered.len());
        let mut plain_lower = Vec::with_capacity(rendered.len());
        for line in &rendered {
            let p = markdown::plain(line);
            plain_lower.push(p.to_lowercase());
            plain.push(p);
        }
        Arc::new(FullLayout {
            lines: rendered,
            plain,
            plain_lower,
        })
    }

    /// Build pre-split raw text lines plus lowercased search lines. Safe to
    /// run on a background worker thread.
    pub fn build_raw_layout(clean_source: &str) -> Arc<RawLayout> {
        let mut lines = Vec::new();
        let mut lines_lower = Vec::new();
        for line in clean_source.lines() {
            lines.push(line.to_string());
            lines_lower.push(line.to_lowercase());
        }
        Arc::new(RawLayout { lines, lines_lower })
    }

    /// Full sanitized Markdown lines for the scrollable wiki tool window
    /// (HDIR-497), cached per width (up to 2 widths) separately from the info
    /// column's 16 KiB prefix cache.
    pub fn full_md_lines(&self, width: usize) -> Arc<FullLayout> {
        let width = width.max(1);
        if let Some(layout) = self.cached_full_md_lines(width) {
            return layout;
        }
        let arc = Self::build_full_layout(&self.clean_source, self.truncated, width);
        self.store_full_md_lines(width, Arc::clone(&arc));
        arc
    }

    /// Look up an already-cached full layout at `width`, or `None` if not yet rendered.
    pub fn cached_full_md_lines(&self, width: usize) -> Option<Arc<FullLayout>> {
        let width = width.max(1);
        self.full_layouts
            .lock()
            .unwrap()
            .iter()
            .find(|(w, _)| *w == width)
            .map(|(_, layout)| Arc::clone(layout))
    }

    /// Store a pre-rendered full layout (from a background worker) for `width`.
    pub fn store_full_md_lines(&self, width: usize, layout: Arc<FullLayout>) {
        let width = width.max(1);
        let mut cache = self.full_layouts.lock().unwrap();
        if let Some(pos) = cache.iter().position(|(w, _)| *w == width) {
            cache[pos].1 = layout;
            return;
        }
        if cache.len() >= 2 {
            cache.remove(0);
        }
        cache.push((width, layout));
    }

    /// Look up the cached raw-text layout, or `None` if not yet prepared.
    pub fn cached_raw_lines(&self) -> Option<Arc<RawLayout>> {
        self.raw_layout.lock().unwrap().clone()
    }

    /// Store a pre-built raw-text layout (from a background worker).
    pub fn store_raw_lines(&self, layout: Arc<RawLayout>) {
        *self.raw_layout.lock().unwrap() = Some(layout);
    }

    /// Rendered Markdown lines for the non-scrolling info column at `width`
    /// columns, computed at most once per `width` and bounded to a fast prefix
    /// so even a 256 KiB page stays well under 5 ms on the UI thread.
    pub fn md_lines(&self, width: usize) -> Arc<Vec<MdLine>> {
        let width = width.max(1);
        if let Some((_, lines)) = self
            .layouts
            .lock()
            .unwrap()
            .iter()
            .find(|(w, _)| *w == width)
        {
            return Arc::clone(lines);
        }
        self.renders.fetch_add(1, Ordering::Relaxed);
        let (src, prefix_cut) = info_prefix(&self.clean_source);
        let mut rendered = markdown::render(src, width);
        if self.truncated || prefix_cut {
            if !rendered.is_empty() {
                rendered.push(Vec::new());
            }
            let notice = if self.truncated {
                crate::i18n::t("… (문서가 길어 잘림)", "… (truncated)")
            } else {
                crate::i18n::t("… (이어짐)", "… (continues)")
            };
            rendered.push(vec![(
                notice.to_string(),
                markdown::Style {
                    kind: markdown::Kind::Url,
                    bold: false,
                    italic: false,
                    strike: false,
                },
            )]);
        }
        let arc = Arc::new(rendered);
        let mut cache = self.layouts.lock().unwrap();
        if cache.len() >= MAX_CACHED_WIDTHS {
            cache.remove(0);
        }
        cache.push((width, Arc::clone(&arc)));
        arc
    }

    /// Convert only the first `max_lines` cached [`MdLine`]s for `width` into
    /// styled ratatui [`Line`]s (avoids allocating styles for off-screen lines).
    pub fn styled_lines_take(
        &self,
        width: usize,
        max_lines: usize,
        theme: &Theme,
    ) -> Vec<Line<'static>> {
        if max_lines == 0 {
            return Vec::new();
        }
        let md = self.md_lines(width);
        md.iter()
            .take(max_lines)
            .map(|line| {
                if line.is_empty() {
                    Line::default()
                } else {
                    Line::from(
                        line.iter()
                            .map(|(text, st)| Span::styled(text.clone(), md_style(st, theme)))
                            .collect::<Vec<_>>(),
                    )
                }
            })
            .collect()
    }

    /// Number of times `markdown::render` ran for this document (for tests).
    pub fn render_count(&self) -> usize {
        self.renders.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn posix_folder_to_rel_and_back_is_strict_one_to_one_bijection() {
        let cases = [
            ("/", "index.md"),
            ("/etc/nginx", "pages/etc/nginx.md"),
            ("/etc/nginx/conf.d", "pages/etc/nginx/conf.d.md"),
            ("/etc/nginx/index", "pages/etc/nginx/index.md"),
            ("/index", "pages/index.md"),
            ("/srv/docs.md", "pages/srv/docs.md.md"),
            ("/var/log/한글 폴더", "pages/var/log/한글 폴더.md"),
        ];
        for (folder, rel) in cases {
            let got_rel = folder_to_rel(Path::new(folder), false).expect(folder);
            assert_eq!(got_rel.to_str(), Some(rel), "folder={folder}");
            let back = rel_to_folder(&got_rel, false).expect(rel);
            assert_eq!(back.to_str(), Some(folder), "rel={rel}");
        }

        // Trailing or repeated slashes normalize cleanly to the canonical path.
        assert_eq!(
            folder_to_rel(Path::new("/etc//nginx/"), false)
                .as_deref()
                .and_then(Path::to_str),
            Some("pages/etc/nginx.md")
        );

        // `pages/etc/nginx/index.md` is ONLY `/etc/nginx/index`, NEVER `/etc/nginx`,
        // and files outside `pages/` (except top-level `index.md`) are rejected.
        assert_eq!(
            rel_to_folder(Path::new("pages/etc/nginx/index.md"), false),
            Some(PathBuf::from("/etc/nginx/index"))
        );
        assert_eq!(rel_to_folder(Path::new("etc/nginx.md"), false), None);
        assert_eq!(rel_to_folder(Path::new("README.md"), false), None);
    }

    #[test]
    fn windows_drives_map_cleanly_and_unc_is_skipped() {
        assert_eq!(
            folder_to_rel(Path::new(WINDOWS_ROOT_SENTINEL), true),
            Some(PathBuf::from("index.md"))
        );
        assert_eq!(
            rel_to_folder(Path::new("index.md"), true),
            Some(PathBuf::from(WINDOWS_ROOT_SENTINEL))
        );
        assert_eq!(
            folder_to_rel(Path::new(r"c:\"), true),
            Some(PathBuf::from("pages/C.md"))
        );
        assert_eq!(
            rel_to_folder(Path::new("pages/C.md"), true),
            Some(PathBuf::from(r"C:\"))
        );
        assert_eq!(
            folder_to_rel(Path::new(r"C:\Users\me\Work"), true)
                .as_deref()
                .and_then(Path::to_str),
            Some("pages/C/Users/me/Work.md")
        );
        assert_eq!(
            rel_to_folder(Path::new("pages/c/Users/me/Work.md"), true)
                .as_deref()
                .and_then(Path::to_str),
            Some(r"C:\Users\me\Work")
        );

        // Windows UNC paths have no wiki (not an error).
        for unc in [
            r"\\server\share",
            r"\\server\share\dir",
            r"\\?\UNC\server\share\dir",
            "//server/share/dir",
        ] {
            assert_eq!(folder_to_rel(Path::new(unc), true), None, "unc={unc}");
        }
    }

    #[test]
    fn rejects_overlong_names_controls_traversal_and_non_utf8() {
        // 252-byte leaf + ".md" = 255 bytes -> allowed; 253-byte leaf + ".md" = 256 -> None.
        let ok_leaf = format!("/srv/{}", "a".repeat(252));
        let too_long_leaf = format!("/srv/{}", "a".repeat(253));
        let too_long_mid = format!("/{}/sub", "b".repeat(256));
        assert!(folder_to_rel(Path::new(&ok_leaf), false).is_some());
        assert_eq!(folder_to_rel(Path::new(&too_long_leaf), false), None);
        assert_eq!(folder_to_rel(Path::new(&too_long_mid), false), None);
        assert_eq!(
            rel_to_folder(
                Path::new(&format!("pages/srv/{}.md", "a".repeat(253))),
                false
            ),
            None
        );

        // Control chars, relative paths, and `..` traversal are rejected.
        for bad in [
            "/srv/bad\nname",
            "/srv/bad\x07",
            "/srv/bad\x7f",
            "relative/dir",
        ] {
            assert_eq!(folder_to_rel(Path::new(bad), false), None, "bad={bad:?}");
        }
        for bad_rel in [
            "pages/../index.md",
            "pages/etc/../../passwd.md",
            "pages/./etc.md",
            "/pages/etc.md",
            "pages/etc/bad\nname.md",
            "pages/.md",
        ] {
            assert_eq!(
                rel_to_folder(Path::new(bad_rel), false),
                None,
                "bad_rel={bad_rel:?}"
            );
        }

        #[cfg(unix)]
        {
            use std::ffi::OsStr;
            use std::os::unix::ffi::OsStrExt;
            let non_utf8 = Path::new(OsStr::from_bytes(b"/srv/not-\xff-utf8"));
            assert_eq!(folder_to_rel(non_utf8, false), None);
        }
    }

    #[test]
    fn index_resolves_exact_nearest_ancestor_root_and_case_folding() {
        let idx = WikiIndex::from_rel_files(
            [
                PathBuf::from("index.md"),
                PathBuf::from("pages/srv/myapp.md"),
                PathBuf::from("pages/etc/nginx/index.md"),
            ],
            false,
            NameRule::EXACT,
        );

        // Exact match on `/srv/myapp`
        let r = idx.resolve(Path::new("/srv/myapp")).unwrap();
        assert_eq!(r.kind, MatchKind::Exact);
        assert_eq!(r.entry.folder, Path::new("/srv/myapp"));

        // Subfolder `/srv/myapp/releases/logs` inherits `/srv/myapp` (not `/`)
        let r = idx.resolve(Path::new("/srv/myapp/releases/logs")).unwrap();
        assert_eq!(r.kind, MatchKind::Inherited);
        assert_eq!(r.entry.folder, Path::new("/srv/myapp"));
        assert!(!r.is_root_overview());

        // `/etc/nginx` does NOT match `pages/etc/nginx/index.md`; it falls back to `/`
        let r = idx.resolve(Path::new("/etc/nginx")).unwrap();
        assert_eq!(r.kind, MatchKind::Inherited);
        assert_eq!(r.entry.folder, Path::new("/"));
        assert!(r.is_root_overview());

        // `/etc/nginx/index` matches `pages/etc/nginx/index.md` exactly
        let r = idx.resolve(Path::new("/etc/nginx/index")).unwrap();
        assert_eq!(r.kind, MatchKind::Exact);

        // Case-insensitive + NFC/NFD disk (macOS/Windows style)
        let ci_rule = NameRule {
            fold_case: true,
            nfc: true,
        };
        // NFD decomposed "한글"
        let nfd = "/Users/Me/\u{1112}\u{1161}\u{11ab}\u{1100}\u{1173}\u{11af}";
        let ci =
            WikiIndex::from_rel_files([PathBuf::from("pages/Users/me/한글.md")], false, ci_rule);
        let hit = ci.resolve(Path::new(nfd)).unwrap();
        assert_eq!(hit.kind, MatchKind::Exact);
        assert_eq!(hit.entry.rel_file, Path::new("pages/Users/me/한글.md"));

        // Windows drive + machine root fallback
        let win_idx = WikiIndex::from_rel_files(
            [PathBuf::from("index.md"), PathBuf::from("pages/C/Work.md")],
            true,
            NameRule {
                fold_case: true,
                nfc: false,
            },
        );
        let hit_c = win_idx.resolve(Path::new(r"c:\work\sub")).unwrap();
        assert_eq!(hit_c.kind, MatchKind::Inherited);
        assert_eq!(hit_c.entry.folder, Path::new(r"C:\Work"));
        let hit_d = win_idx.resolve(Path::new(r"D:\data")).unwrap();
        assert_eq!(hit_d.kind, MatchKind::Inherited);
        assert!(hit_d.is_root_overview());
    }

    #[test]
    fn untrusted_markdown_strips_ansi_bidi_controls_and_exposes_wikilink_targets() {
        let hostile = concat!(
            "---\n",
            "title: \"Nginx \x1b[31m운영\x1b[0m\u{202e}스포핑\"\n",
            "---\n",
            "경고\x07\x08\u{202e}숨김\u{2066}격리\u{3164}채움\n",
            "\x1b]8;;https://evil.example/pwn\x07가짜링크\x1b]8;;\x07\n",
            "이동: [[/etc/shadow|/var/log/safe]] 및 [[/srv/app]] 과 [[/srv/same|/srv/same]]\n",
            "코드 안 `[[/etc/shadow|숨김아님]]` 은 그대로\n",
            "```sh\n",
            "echo [[/raw|code]]\n",
            "```\n",
            "[외부](https://evil.example/x) ![그림](https://evil.example/img.png)\n",
            "<script>alert(1)</script>\n"
        );
        let doc = WikiDoc::parse(hostile, false);
        assert_eq!(doc.title.as_deref(), Some("Nginx 운영스포핑"));
        // No ESC, BEL, BS, BiDi RLO/LRI, or Hangul filler survives in clean_source.
        for forbidden in ['\x1b', '\x07', '\x08', '\u{202e}', '\u{2066}', '\u{3164}'] {
            assert!(
                !doc.clean_source.contains(forbidden),
                "forbidden char U+{:04X} survived in {:?}",
                forbidden as u32,
                doc.clean_source
            );
        }
        // OSC 8 target stripped, plain label kept
        assert!(!doc.clean_source.contains("evil.example/pwn"));
        assert!(doc.clean_source.contains("가짜링크"));

        // `[[path|alias]]` MUST NOT hide `path`!
        assert!(
            doc.clean_source.contains("/var/log/safe ([[/etc/shadow]])"),
            "alias must never hide actual path: {}",
            doc.clean_source
        );
        assert!(doc.clean_source.contains("[[/srv/app]]"));
        assert!(doc.clean_source.contains("[[/srv/same]]"));
        assert!(!doc.clean_source.contains("/srv/same ([[/srv/same]])"));
        // Inline and fenced code stay literal
        assert!(doc.clean_source.contains("`[[/etc/shadow|숨김아님]]`"));
        assert!(doc.clean_source.contains("echo [[/raw|code]]"));

        // Rendered lines show external link/image targets as plain text (no network/open)
        let lines = doc.md_lines(80);
        let rendered_text: String = lines
            .iter()
            .map(markdown::plain)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered_text.contains("https://evil.example/x"));
        assert!(rendered_text.contains("https://evil.example/img.png"));
        assert!(rendered_text.contains("<script>alert(1)</script>"));
    }

    #[test]
    fn doc_renders_at_most_once_per_width() {
        let doc = WikiDoc::parse(
            "# 제목\n\n본문 첫 문단입니다.\n\n- 항목 1\n- 항목 2\n",
            false,
        );
        assert_eq!(doc.render_count(), 0);
        let a = doc.md_lines(44);
        assert_eq!(doc.render_count(), 1);
        let b = doc.md_lines(44);
        assert_eq!(doc.render_count(), 1, "same width must reuse cached layout");
        assert!(Arc::ptr_eq(&a, &b));

        let _ = doc.md_lines(60);
        assert_eq!(doc.render_count(), 2);
        let _ = doc.md_lines(44);
        assert_eq!(doc.render_count(), 2, "previous width remains cached");
    }

    #[test]
    fn large_256kib_page_bounds_info_column_rendering_and_keeps_full_source() {
        let mut raw = String::from("# Big Ops Runbook\n\n");
        for i in 0..4000 {
            raw.push_str(&format!(
                "- Step {i:04}: check `systemctl status app-{i:04}` and verify **metrics**.\n"
            ));
        }
        assert!(raw.len() >= MAX_WIKI_BYTES);
        let raw = &raw[..MAX_WIKI_BYTES];

        let doc = WikiDoc::parse(raw, false);
        assert!(
            doc.clean_source.len() > INFO_MAX_BYTES,
            "full clean_source must remain intact for the wiki window"
        );

        let md = doc.md_lines(48);
        assert!(
            md.len() < 400,
            "info-column layout must be bounded to the prefix, got {} lines",
            md.len()
        );
        // File itself was not >256 KiB (`truncated = false`), so the column says
        // "continues", NOT "truncated".
        let last_line = markdown::plain(md.last().unwrap());
        assert!(
            last_line.contains("이어짐") || last_line.contains("continues"),
            "non-truncated prefix cut should say continues, got {last_line:?}"
        );
        let trunc_doc = WikiDoc::parse(raw, true);
        let trunc_last = markdown::plain(trunc_doc.md_lines(48).last().unwrap());
        assert!(
            trunc_last.contains("길어 잘림") || trunc_last.contains("truncated"),
            "over-256KiB doc should keep truncated wording, got {trunc_last:?}"
        );

        let theme = crate::theme::builtin("mdir").unwrap();
        let styled = doc.styled_lines_take(48, 15, &theme);
        assert_eq!(styled.len(), 15);
    }
}
