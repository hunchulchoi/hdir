//! Full-screen scrollable text pages (help, key settings, config warnings).
//!
//! State and key handling are pure; keys arrive as keymap [`Action`]s from the
//! viewer context.

use std::path::Path;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};

use unicode_width::UnicodeWidthStr;

use crate::i18n::t;
use crate::keymap::{Action, Context, Keymap};
use crate::theme::Theme;
use crate::ui::fit_width;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextScreen {
    pub title: String,
    pub lines: Vec<String>,
    pub scroll: usize,
    pub footer: String,
    /// Visible rows as of the last render (page size for PageUp/PageDown).
    rows: usize,
    /// Help mode: drawn as a box over the screen, with a search line.
    modal: bool,
    pub query: String,
    /// `lines` filtered by `query`; `None` while the query is empty.
    filtered: Option<HelpFilter>,
}

/// Result of [`filter_help`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelpFilter {
    pub lines: Vec<String>,
    /// Matching rows (a matching header counts as one).
    pub matches: usize,
}

fn is_header(l: &str) -> bool {
    l.starts_with('[') && l.trim_end().ends_with(']')
}

fn fold_char(c: char) -> char {
    let mut it = c.to_lowercase();
    match (it.next(), it.next()) {
        (Some(l), None) => l,
        _ => c,
    }
}

/// Byte ranges of the non-overlapping, case-insensitive hits of `query` in `line`.
pub fn match_ranges(line: &str, query: &str) -> Vec<(usize, usize)> {
    let q: Vec<char> = query.chars().map(fold_char).collect();
    if q.is_empty() {
        return Vec::new();
    }
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    let folded: Vec<char> = chars.iter().map(|&(_, c)| fold_char(c)).collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i + q.len() <= folded.len() {
        if folded[i..i + q.len()] == q[..] {
            let end = chars.get(i + q.len()).map_or(line.len(), |&(b, _)| b);
            out.push((chars[i].0, end));
            i += q.len();
        } else {
            i += 1;
        }
    }
    out
}

/// The help lines that contain `query` (case-insensitive), each under its
/// `[section]` header. A header that matches brings its whole section.
pub fn filter_help(lines: &[String], query: &str) -> HelpFilter {
    if query.is_empty() {
        return HelpFilter {
            lines: lines.to_vec(),
            matches: lines.iter().filter(|l| !l.trim().is_empty()).count(),
        };
    }
    let hit = |l: &str| !match_ranges(l, query).is_empty();
    let mut out: Vec<String> = Vec::new();
    let mut matches = 0;
    let mut section: Vec<&String> = Vec::new();
    let flush = |section: &mut Vec<&String>, out: &mut Vec<String>, matches: &mut usize| {
        if let Some(head) = section.first().filter(|h| is_header(h)) {
            let all = hit(head);
            let body: Vec<&&String> = section[1..].iter().filter(|l| all || hit(l)).collect();
            if all || !body.is_empty() {
                if !out.is_empty() {
                    out.push(String::new());
                }
                out.push((*head).clone());
                *matches += if all { body.len().max(1) } else { body.len() };
                out.extend(body.into_iter().map(|l| (**l).clone()));
            }
        } else {
            let body: Vec<&&String> = section.iter().filter(|l| hit(l)).collect();
            if !body.is_empty() {
                if !out.is_empty() {
                    out.push(String::new());
                }
                *matches += body.len();
                out.extend(body.into_iter().map(|l| (**l).clone()));
            }
        }
        section.clear();
    };
    for l in lines {
        if is_header(l) {
            flush(&mut section, &mut out, &mut matches);
        }
        if l.trim().is_empty() {
            continue;
        }
        section.push(l);
    }
    flush(&mut section, &mut out, &mut matches);
    HelpFilter {
        lines: out,
        matches,
    }
}

impl TextScreen {
    pub fn new(title: &str, lines: Vec<String>, footer: String) -> Self {
        Self {
            title: title.to_string(),
            lines,
            scroll: 0,
            footer,
            rows: 10,
            modal: false,
            query: String::new(),
            filtered: None,
        }
    }

    /// A help window: a box over the screen that filters as you type.
    pub fn help(title: &str, lines: Vec<String>, footer: String) -> Self {
        Self {
            modal: true,
            ..Self::new(title, lines, footer)
        }
    }

    pub fn is_modal(&self) -> bool {
        self.modal
    }

    /// The rows on offer: all lines, or the ones matching the query.
    pub fn shown(&self) -> &[String] {
        self.filtered.as_ref().map_or(&self.lines, |f| &f.lines)
    }

    /// Matching rows while a query is set.
    pub fn match_count(&self) -> Option<usize> {
        self.filtered.as_ref().map(|f| f.matches)
    }

    fn refilter(&mut self) {
        self.filtered = (!self.query.is_empty()).then(|| filter_help(&self.lines, &self.query));
        self.scroll = 0;
    }

    pub fn type_char(&mut self, c: char) {
        if self.modal && !c.is_control() {
            self.query.push(c);
            self.refilter();
        }
    }

    pub fn backspace(&mut self) {
        if self.modal && self.query.pop().is_some() {
            self.refilter();
        }
    }

    /// Empties the query; true when there was one.
    pub fn clear_query(&mut self) -> bool {
        if self.query.is_empty() {
            return false;
        }
        self.query.clear();
        self.refilter();
        true
    }

    /// A key inside the help box. Printable keys (also `q`, `j`, `?`) edit the
    /// search; `action` is what the viewer keymap makes of the key. Returns
    /// true when the box should close.
    pub fn help_key(&mut self, key: &KeyEvent, action: Option<Action>) -> bool {
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match key.code {
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.clear_query();
                return false;
            }
            KeyCode::Char(c) if plain => {
                self.type_char(c);
                return false;
            }
            KeyCode::Backspace => {
                self.backspace();
                return false;
            }
            KeyCode::Esc => return !self.clear_query(),
            KeyCode::Enter | KeyCode::F(1) => return true,
            _ => {}
        }
        match action {
            Some(Action::Help) => true,
            Some(a) => self.apply(a),
            None => false,
        }
    }

    fn max_scroll(&self) -> usize {
        self.shown().len().saturating_sub(self.rows)
    }

    /// Apply a viewer-context action; returns true when the screen should close.
    pub fn apply(&mut self, action: Action) -> bool {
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
            _ => {}
        }
        false
    }
}

pub fn render(frame: &mut Frame, screen: &mut TextScreen, theme: &Theme) {
    let area = frame.area();
    let base = Style::default().fg(theme.fg).bg(theme.bg);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border_active).bg(theme.bg))
        .title(format!(" {} ", screen.title))
        .title_bottom(format!(" {} ", screen.footer))
        .style(base);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    screen.rows = inner.height as usize;
    screen.scroll = screen.scroll.min(screen.max_scroll());
    let w = inner.width as usize;
    let lines: Vec<Line> = screen
        .lines
        .iter()
        .skip(screen.scroll)
        .take(screen.rows)
        .map(|l| Line::styled(fit_width(l, w), base))
        .collect();
    frame.render_widget(Paragraph::new(lines).style(base), inner);
}

/// The help box: about 80% x 85% of the terminal, centred; the whole
/// terminal when that would be too small to read.
pub fn help_rect(area: Rect) -> Rect {
    // u32: a big GUI grid times 80 does not fit in u16
    let pct = |n: u16, p: u32| (u32::from(n) * p / 100) as u16;
    let w = pct(area.width, 80).max(60.min(area.width));
    let h = pct(area.height, 85).max(12.min(area.height));
    crate::dialog::centered(area, w, h)
}

/// `line` as spans, the parts that match `query` in the highlight style.
fn highlighted<'a>(line: &'a str, query: &str, plain: Style, hit: Style) -> Line<'a> {
    let end = line.trim_end().len();
    let mut spans = Vec::new();
    let mut at = 0;
    for (a, b) in match_ranges(&line[..end], query) {
        if a > at {
            spans.push(Span::styled(&line[at..a], plain));
        }
        spans.push(Span::styled(&line[a..b], hit));
        at = b;
    }
    spans.push(Span::styled(&line[at..], plain));
    Line::from(spans)
}

/// Draw a [`TextScreen::help`] as a box over whatever is already on screen.
pub fn render_modal(frame: &mut Frame, screen: &mut TextScreen, theme: &Theme) {
    let rect = help_rect(frame.area());
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    let base = Style::default().fg(theme.dialog_fg).bg(theme.dialog_bg);
    let accent = Style::default().fg(theme.title).bg(theme.dialog_bg);
    let hit = Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg);
    let title = match screen.match_count() {
        Some(1) => crate::tr!("{} · 1개 일치", "{} · 1 match", screen.title),
        Some(n) => crate::tr!("{} · {n}개 일치", "{} · {n} matches", screen.title),
        None => screen.title.clone(),
    };
    let hint = if screen.query.is_empty() {
        t(
            "글자 입력: 검색 · ↑↓ 스크롤 · Esc 닫기",
            "Type to search · ↑↓ scroll · Esc close",
        )
    } else {
        t(
            "Esc: 검색 지움 · ↑↓ 스크롤 · F1 닫기",
            "Esc: clear search · ↑↓ scroll · F1 close",
        )
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(accent)
        .title(Span::styled(format!(" {title} "), accent))
        .title_bottom(format!(" {hint} "))
        .style(base);
    let inner = block.inner(rect);
    crate::dialog::clear(frame, rect);
    frame.render_widget(block, rect);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let w = inner.width as usize;
    let body_rows = inner.height.saturating_sub(1);
    screen.rows = body_rows as usize;
    screen.scroll = screen.scroll.min(screen.max_scroll());
    let body = Rect {
        height: body_rows,
        ..inner
    };
    let shown = screen.shown();
    let lines: Vec<Line> = if shown.is_empty() {
        vec![Line::styled(
            fit_width(t("일치하는 항목 없음", "No matches"), w),
            base,
        )]
    } else {
        shown
            .iter()
            .skip(screen.scroll)
            .take(body_rows as usize)
            .map(|l| {
                let fitted = fit_width(l, w);
                let plain = if is_header(l) { accent } else { base };
                let line = highlighted(&fitted, &screen.query, plain, hit);
                Line::from(
                    line.spans
                        .into_iter()
                        .map(|s| Span::styled(s.content.into_owned(), s.style))
                        .collect::<Vec<_>>(),
                )
            })
            .collect()
    };
    frame.render_widget(Paragraph::new(lines).style(base), body);
    // the search line, last row of the box
    let row = Rect {
        y: inner.y + body_rows,
        height: 1,
        ..inner
    };
    let prompt = t("검색: ", "Search: ");
    let dim = base.add_modifier(Modifier::DIM);
    let room = w.saturating_sub(prompt.width());
    let text = if screen.query.is_empty() {
        Span::styled(fit_width(t("글자를 입력하세요", "type here"), room), dim)
    } else {
        let tail = crate::ui::tail_width(&screen.query, room.saturating_sub(1));
        Span::styled(format!("{tail}▏"), base)
    };
    frame.render_widget(
        Paragraph::new(Line::from(vec![Span::styled(prompt, accent), text])).style(base),
        row,
    );
}

/// Display name of an action in both languages: `(Korean, English)`.
pub fn action_texts(a: Action) -> (&'static str, &'static str) {
    match a {
        Action::CursorUp => ("위로 이동", "Move up"),
        Action::CursorDown => ("아래로 이동", "Move down"),
        Action::PageUp => ("페이지 위로", "Page up"),
        Action::PageDown => ("페이지 아래로", "Page down"),
        Action::Home => ("처음으로", "Go to top"),
        Action::End => ("끝으로", "Go to end"),
        Action::Enter => ("열기 / 실행", "Open / run"),
        Action::Parent => ("상위 디렉터리", "Parent directory"),
        Action::SwitchPanel => ("패널 전환", "Switch panel"),
        Action::FocusLeft => ("왼쪽 패널로", "Go to the left panel"),
        Action::FocusRight => ("오른쪽 패널로", "Go to the right panel"),
        Action::ToggleSelect => ("선택 토글", "Toggle selection"),
        Action::ToggleHidden => ("숨김 파일 토글", "Toggle hidden files"),
        Action::View => ("보기", "View"),
        Action::Edit => ("편집", "Edit"),
        Action::Copy => ("복사", "Copy"),
        Action::Move => ("이동", "Move"),
        Action::Mkdir => ("새 폴더", "New folder"),
        Action::NewFile => ("새 파일 (빈 파일)", "New file (empty)"),
        Action::Rename => ("이름 변경", "Rename"),
        Action::Delete => ("삭제 (휴지통)", "Delete (to trash)"),
        Action::DeletePermanent => (
            "영구 삭제 (휴지통 안 거침)",
            "Delete permanently (skips the trash)",
        ),
        Action::TrashView => ("휴지통 보기", "View trash"),
        Action::EmptyTrash => ("휴지통 비우기", "Empty trash"),
        Action::SelectOlder => (
            "오래된 항목 선택 (휴지통)",
            "Select items older than N days (trash)",
        ),
        Action::SelectAll => (
            "전체 선택 (다시 누르면 해제)",
            "Select all (again to clear)",
        ),
        Action::Menu => ("메뉴", "Menu"),
        Action::Help => ("도움말", "Help"),
        Action::Quit => ("종료", "Quit"),
        Action::QuitNoCd => ("종료 (cd 안 함)", "Quit (no cd)"),
        Action::Undo => ("되돌리기", "Undo"),
        Action::CommandLine => ("명령줄", "Command line"),
        Action::ToggleMode => ("모드 전환", "Switch mode"),
        Action::ConnectLeft => ("왼쪽 패널 연결", "Connect left panel"),
        Action::ConnectRight => ("오른쪽 패널 연결", "Connect right panel"),
        Action::Locations => ("드라이브·서버", "Drives & servers"),
        Action::OpenWith => ("연결 프로그램 선택", "Choose program"),
        Action::Favorites => ("즐겨찾기", "Favorites"),
        Action::History => ("최근 경로", "History"),
        Action::Tree => ("디렉터리 트리", "Directory tree"),
        Action::FindFiles => ("파일 찾기", "Find files"),
        Action::FileJump => (
            "하위 파일로 바로 이동 (퍼지)",
            "Jump to a file below (fuzzy)",
        ),
        Action::CommandPalette => (
            "명령 팔레트 (명령 검색)",
            "Command palette (search commands)",
        ),
        Action::Aliases => (
            "별칭 관리 (명령줄·셸 프로필 연동)",
            "Manage command aliases (synced to shell profile)",
        ),
        Action::DirJump => (
            "자주 가는 폴더로 점프 (퍼지)",
            "Jump to a favorite or frequent folder (fuzzy)",
        ),
        Action::FeedPanel => (
            "결과를 패널 목록으로 보내기",
            "Send the results to the panel as a list",
        ),
        Action::SearchRegex => (
            "정규식으로 다시 찾기 / 글자 그대로 찾기",
            "Search again as a regex / as plain text",
        ),
        Action::SearchCase => (
            "대소문자 구분해서 다시 찾기 / 구분 없이",
            "Search again with case mattering / not",
        ),
        Action::ShowFolder => (
            "항목이 든 폴더로 이동 (찾기 목록)",
            "Go to the entry's folder (found list)",
        ),
        Action::Sort => ("정렬", "Sort"),
        Action::Filter => ("빠른 필터", "Quick filter"),
        Action::SelectPattern => ("패턴으로 선택", "Select by pattern"),
        Action::UnselectPattern => ("패턴으로 선택 해제", "Unselect by pattern"),
        Action::InvertSelect => ("선택 반전", "Invert selection"),
        Action::SelectSameExt => (
            "커서 파일과 같은 확장자 선택",
            "Select same extension as cursor file",
        ),
        Action::UnselectSameExt => (
            "커서 파일과 같은 확장자 선택 해제",
            "Unselect same extension as cursor file",
        ),
        Action::CompareFiles => ("파일 내용 비교", "Compare files"),
        Action::CompareDirs => ("폴더 비교·동기화", "Compare folders"),
        Action::QuickView => (
            "빠른 보기 (반대편 패널에 미리보기)",
            "Quick view (preview in the other panel)",
        ),
        Action::ThirdColumn => (
            "정보 열 켜고 끄기 (미리보기·명령, 넓은 화면)",
            "Info column on or off (preview and commands, wide screens)",
        ),
        Action::PanelCount => ("패널 수 (한 개 또는 두 개)", "One or two panels"),
        Action::FollowLog => (
            "로그 따라가기 (tail -f, 커서 파일)",
            "Follow the file as it grows (tail -f)",
        ),
        Action::DiskUsage => (
            "디스크 사용량 분석 (큰 항목 찾기)",
            "Disk usage (find what is big)",
        ),
        Action::Monitor => (
            "시스템 모니터 (개요·프로세스·열린 포트)",
            "System monitor (overview, processes, listening ports)",
        ),
        Action::SystemMonitor => ("시스템 모니터 (btop)", "System monitor (btop)"),
        Action::CleanDownloads => (
            "다운로드 정리 (지울 만한 것 찾기)",
            "Clean up Downloads (find what could go)",
        ),
        Action::CleanFolder => (
            "이 폴더 정리 (지울 만한 것 찾기)",
            "Clean up this folder (find what could go)",
        ),
        Action::Update => ("업데이트", "Update hdir"),
        Action::Docker => (
            "Docker 컨테이너 (목록·로그·시작·중지·셸)",
            "Docker containers (list, logs, start, stop, shell)",
        ),
        Action::Services => (
            "systemd 서비스 (목록·로그·시작·중지·재시작)",
            "systemd services (list, journal, start, stop, restart)",
        ),
        Action::Cron => (
            "예약 작업 (crontab 보기·추가·편집·켜기·끄기)",
            "Scheduled jobs (view, add, edit, switch crontab entries)",
        ),
        Action::Git => (
            "Git (바뀐 파일·diff 보기)",
            "Git (changed files and their diffs)",
        ),
        Action::FollowPause => ("따라가기 멈춤 / 재개", "Pause / resume following"),
        Action::FollowFilter => ("로그 필터 (정규식)", "Log filter (regex)"),
        Action::FollowFull => ("전체 화면 전환 (로그)", "Full screen on / off (log)"),
        Action::GoHome => (
            "홈 폴더로 (서버에서는 원격 홈)",
            "Go to the home folder (remote home on a server)",
        ),
        Action::GoToPath => (
            "경로를 입력해 바로 이동 (파일이면 커서도)",
            "Type a path and go there (cursor on a file)",
        ),
        Action::Properties => ("속성 보기 (커서 항목)", "Properties (cursor entry)"),
        Action::CycleColumns => ("열 구성 전환 (활성 패널)", "Next column set (active panel)"),
        Action::CopyPath => ("경로를 클립보드로", "Copy path to clipboard"),
        Action::Pack => (
            "선택 파일 압축 (.zip, .tar.gz)",
            "Create archive (.zip, .tar.gz)",
        ),
        Action::ToggleExec => ("실행 권한 빠른 토글 (+x)", "Toggle execute permission (+x)"),
        Action::Chmod => ("권한 변경 (chmod)", "Change permissions (chmod)"),
        Action::Chown => ("소유자 변경 (chown)", "Change owner (chown)"),
        Action::MakeSymlink => ("심볼릭 링크 생성 (ln -s)", "Create symbolic link (ln -s)"),
        Action::Checksum => (
            "파일 체크섬 계산 (SHA-256, MD5)",
            "Calculate checksum (SHA-256, MD5)",
        ),
        Action::CompareChecksum => (
            "양쪽 파일 체크섬 비교 (SHA-256, MD5)",
            "Compare checksums of both files",
        ),
        Action::OpenIde => ("현재 폴더를 IDE로 열기", "Open folder in IDE"),
        Action::OpenTerminal => ("현재 폴더로 새 터미널 열기", "Open new terminal here"),
        Action::CopyPathMenu => (
            "경로 복사 메뉴 (절대·상대·이름·원격)",
            "Copy path menu (absolute, relative, name, remote)",
        ),
        Action::DirToRight => ("오른쪽으로 복사로 계획", "Plan copy to the right"),
        Action::DirToLeft => ("왼쪽으로 복사로 계획", "Plan copy to the left"),
        Action::DirSkip => ("건너뛰기 전환", "Toggle skip"),
        Action::DirClear => ("계획 지우기", "Clear plan"),
        Action::DirApply => ("계획대로 복사", "Copy as planned"),
        Action::DirShowOnlyLeft => ("왼쪽에만 있는 항목 보기 전환", "Show / hide left only"),
        Action::DirShowOnlyRight => ("오른쪽에만 있는 항목 보기 전환", "Show / hide right only"),
        Action::DirShowSame => ("같은 항목 보기 전환", "Show / hide same"),
        Action::DirShowNewer => ("더 새로운 항목 보기 전환", "Show / hide newer"),
        Action::DirShowDiffer => ("다른 항목 보기 전환", "Show / hide different"),
        Action::DirSubdirs => ("하위 폴더 포함 전환", "Include subfolders"),
        Action::DirContent => ("내용 비교 전환", "Compare content"),
        Action::NextHunk => ("다음 차이", "Next difference"),
        Action::PrevHunk => ("이전 차이", "Previous difference"),
        Action::ToggleEqual => ("같은 줄 숨김 전환", "Hide / show equal lines"),
        Action::MultiRename => ("이름 일괄 변경", "Rename many"),
        Action::ToggleMarkdown => (
            "서식 / 원문 전환 (Markdown)",
            "Formatted / source (Markdown)",
        ),
        Action::ToggleJson => ("JSON 로그 보기 전환", "Toggle JSON log view"),
        Action::Expand => ("펼치기", "Expand"),
        Action::Collapse => ("접기 / 상위", "Collapse / up"),
        Action::ExpandAll => ("하위 폴더 모두 펼치기", "Expand all folders below"),
        Action::CollapseAll => ("하위 폴더 모두 접기", "Collapse all folders below"),
        Action::CancelJob => ("작업 취소", "Cancel job"),
        Action::JobList => (
            "작업 목록 (대기·진행·완료)",
            "Job list (waiting, running, done)",
        ),
        Action::ScrollLeft => ("왼쪽으로 스크롤", "Scroll left"),
        Action::ScrollRight => ("오른쪽으로 스크롤", "Scroll right"),
        Action::Search => ("검색", "Search"),
        Action::SearchNext => ("다음 검색 결과", "Next match"),
        Action::ItemUp => ("항목 위로 (즐겨찾기)", "Move item up (favorites)"),
        Action::ItemDown => ("항목 아래로 (즐겨찾기)", "Move item down (favorites)"),
        Action::Separator => ("구분선 넣기 (즐겨찾기)", "Insert separator (favorites)"),
        Action::AddLabeled => ("이름 붙여 추가 (즐겨찾기)", "Add with a label (favorites)"),
        Action::AddPair => (
            "좌우 폴더 쌍 추가 (즐겨찾기)",
            "Add left+right pair (favorites)",
        ),
        Action::AddPairLabeled => (
            "이름 붙여 쌍 추가 (즐겨찾기)",
            "Add pair with a label (favorites)",
        ),
        Action::Hotlist1 => ("즐겨찾기 1번으로", "Go to favorite 1"),
        Action::Hotlist2 => ("즐겨찾기 2번으로", "Go to favorite 2"),
        Action::Hotlist3 => ("즐겨찾기 3번으로", "Go to favorite 3"),
        Action::Hotlist4 => ("즐겨찾기 4번으로", "Go to favorite 4"),
        Action::Hotlist5 => ("즐겨찾기 5번으로", "Go to favorite 5"),
        Action::Hotlist6 => ("즐겨찾기 6번으로", "Go to favorite 6"),
        Action::Hotlist7 => ("즐겨찾기 7번으로", "Go to favorite 7"),
        Action::Hotlist8 => ("즐겨찾기 8번으로", "Go to favorite 8"),
        Action::Hotlist9 => ("즐겨찾기 9번으로", "Go to favorite 9"),
        Action::Confirm => ("확인", "OK"),
        Action::Cancel => ("취소", "Cancel"),
    }
}

/// Display name of an action (help screen), in the screen language.
pub fn action_label(a: Action) -> &'static str {
    let (ko, en) = action_texts(a);
    t(ko, en)
}

fn context_label(c: Context) -> &'static str {
    match c {
        Context::Panel => t("패널", "Panel"),
        Context::Trash => t("휴지통", "Trash"),
        Context::Viewer => t("뷰어 / 도움말", "Viewer / help"),
        Context::Dialog => t("대화상자", "Dialog"),
        Context::Menu => t("메뉴", "Menu"),
        Context::Tree => t("디렉터리 트리", "Directory tree"),
        Context::Search => t("파일 찾기 결과", "Find results"),
        Context::Compare => t("파일 비교", "File compare"),
        Context::DirCompare => t("폴더 비교", "Folder compare"),
        Context::Follow => t("로그 따라가기", "Log follow"),
        Context::Cleanup => t("다운로드 정리", "Cleanup"),
        Context::Docker => "Docker",
        Context::Services => t("서비스", "Services"),
        Context::Cron => t("예약 작업", "Scheduled jobs"),
        Context::Git => "Git",
        Context::Favorites => t("즐겨찾기", "Favorites"),
        Context::Aliases => t("별칭", "Aliases"),
        Context::Locations => t("드라이브·서버", "Drives & servers"),
    }
}

const KEY_COL: usize = 26;

/// Help text: every context's bindings, generated from the live keymap.
pub fn help_lines(km: &Keymap) -> Vec<String> {
    let mut out = help_lines_for(
        km,
        &[
            Context::Panel,
            Context::Trash,
            Context::Viewer,
            Context::Dialog,
            Context::Menu,
            Context::Tree,
            Context::Search,
            Context::Compare,
            Context::DirCompare,
            Context::Follow,
        ],
    );
    out.push(String::new());
    out.extend(rule_help_lines());
    out.push(String::new());
    out.extend(location_help_lines());
    out.push(String::new());
    out.extend(tree_search_help_lines());
    out.push(String::new());
    out.extend(jump_help_lines());
    out.push(String::new());
    out.extend(dir_jump_help_lines());
    out.push(String::new());
    out.extend(cleanup_help_lines());
    out.push(String::new());
    out.extend(update_help_lines());
    out.push(String::new());
    out.extend(pane_help_lines());
    out.push(String::new());
    out.extend(log_filter_help_lines());
    out
}

/// The list of drives and servers (HDIR-306), for the help pages.
pub fn location_help_lines() -> Vec<String> {
    let mut out = vec![format!("[{}]", t("드라이브·서버", "Drives & servers"))];
    let rows: [(&str, &str); 6] = [
        (
            "\\ g d",
            t(
                "활성 패널의 로컬·드라이브·서버 목록 (F9 메뉴, 팔레트)",
                "local, drives, servers of the active panel (F9, palette)",
            ),
        ),
        (
            "a-z, Backspace",
            t(
                "목록에서 글자를 치면 거르기",
                "in that list: type to narrow",
            ),
        ),
        (
            "Tab",
            t(
                "추가·편집·삭제·에디터로 열기 (행에 따라)",
                "add, edit, delete, open in editor (by row)",
            ),
        ),
        (
            "Delete",
            t(
                "ssh Host 삭제 (묻고, 기본은 취소)",
                "delete an ssh Host (asks; Cancel first)",
            ),
        ),
        (
            "F4",
            t(
                "그 서버를 적은 파일의 줄을 에디터로",
                "editor at the server's line in its file",
            ),
        ),
        (
            "\\ a e d o",
            t(
                "거르기 전이면 리더 메뉴로 같은 동작",
                "before typing: the same from the leader menu",
            ),
        ),
    ];
    out.extend(rows.into_iter().map(|(k, what)| rule_help_row(k, what)));
    out
}

/// The log filter (`f` in the follow pane and the F3 viewer), for the help
/// pages: what the field syntax is and how plain lines are treated.
pub fn log_filter_help_lines() -> Vec<String> {
    let mut out = vec![format!("[{}]", t("로그 필터 (f)", "Log filter (f)"))];
    let rows: [(&str, &str); 6] = [
        (
            "level=error req_id",
            t(
                "JSON 줄의 필드 조건 (공백은 모두 만족)",
                "JSON fields (a space means all of them)",
            ),
        ),
        (
            "key=v  key!=v  key~part",
            t("같음 / 다름 / 포함", "equal / not equal / contains"),
        ),
        (
            ".key  !key",
            t("필드가 있음 / 없음", "field is set / unset"),
        ),
        (
            "tags=db",
            t(
                "배열은 원소 하나만 같아도 맞음",
                "an array matches if any element equals",
            ),
        ),
        (
            "level!=debug  !health",
            t(
                "JSON 아닌 줄은 식 전체를 글자로 찾음",
                "non-JSON lines: whole pattern as text",
            ),
        ),
        (
            "{ ...",
            t(
                "잘렸거나 64KiB 넘는 JSON 줄은 필드 조건에 안 맞음",
                "a cut or oversized JSON line never matches a field",
            ),
        ),
    ];
    out.extend(rows.into_iter().map(|(k, what)| rule_help_row(k, what)));
    out
}

/// The plain keys for F keys where there is no leader menu (HDIR-266); the
/// jumps and the tree search have theirs in their own sections.
pub fn pane_help_lines() -> Vec<String> {
    let mut out = vec![format!(
        "[{}]",
        t("F키 대신 (창·양식)", "Instead of F keys (panes, forms)")
    )];
    let rows: [(&str, &str); 3] = [
        (
            "!",
            t(
                "디스크 사용량·모니터: F8 (삭제·종료, 확인 창)",
                "disk usage, monitor: F8 (delete, end; asks)",
            ),
        ),
        (
            "+",
            t(
                "디스크 사용량·모니터: F3 (전체 화면)",
                "disk usage, monitor: F3 (full screen)",
            ),
        ),
        (
            "Tab, Space",
            t(
                "일괄 이름 변경의 정규식·대소문자 칸 (F5·F6)",
                "batch rename: regex and case boxes (F5, F6)",
            ),
        ),
    ];
    out.extend(rows.into_iter().map(|(k, what)| rule_help_row(k, what)));
    out
}

/// The update check (HDIR-268), for the help page.
pub fn update_help_lines() -> Vec<String> {
    [
        ("업데이트", "Updates"),
        (
            "  시작할 때와 6시간마다 새 버전 번호만 https로 읽습니다(보내는 정보 없음).",
            "  At start and every 6 hours the newest version number is read (https).",
        ),
        (
            "  새 버전이 있으면 상태 줄에 한 번 알리고 화면에 ↑버전을 남깁니다.",
            "  A newer one is told once on the status line and marked as ↑version.",
        ),
        (
            "  업데이트: 리더 메뉴 U 또는 명령 팔레트(명령을 보여 주고 묻습니다).",
            "  Update: leader menu U or the palette (shows the command and asks).",
        ),
        (
            "  끄기: config.toml [update] check = false, HDIR_NO_UPDATE_CHECK=1",
            "  Off: config.toml [update] check = false, or HDIR_NO_UPDATE_CHECK=1",
        ),
    ]
    .iter()
    .map(|(ko, en)| crate::i18n::t(ko, en).to_string())
    .collect()
}

/// The fixed keys of the cleanup view (HDIR-255), for the help page.
pub fn cleanup_help_lines() -> Vec<String> {
    let mut out = vec![format!(
        "[{}]",
        t(
            "다운로드 정리 (\\ x j, 명령 팔레트)",
            "Clean up Downloads (\\ x j, command palette)"
        )
    )];
    let rows: [(&str, &str); 6] = [
        (
            "Space",
            t(
                "항목 선택 / 해제 (처음엔 아무것도 선택 안 됨)",
                "select / unselect an item (nothing is preselected)",
            ),
        ),
        (
            "a, Ctrl+A",
            t(
                "커서가 있는 묶음 전체 선택 / 해제",
                "select / clear the group under the cursor",
            ),
        ),
        (
            "F8, Delete",
            t(
                "선택 항목을 휴지통으로 (확인, 하나씩 다시 검사)",
                "trash the selection (asks, checks each again)",
            ),
        ),
        (
            "Ctrl+Z",
            t(
                "되돌리기 (macOS는 Finder 휴지통 열기)",
                "undo (macOS: opens the Finder trash)",
            ),
        ),
        (
            "Enter",
            t(
                "활성 패널에서 그 항목으로 (창 닫음)",
                "go to the item in the panel (leaves)",
            ),
        ),
        (
            "Esc, q",
            t(
                "Esc: 검사 중지·닫기 (옮기기는 계속)",
                "Esc: stop scan, close (move goes on)",
            ),
        ),
    ];
    out.extend(
        rows.iter()
            .map(|(k, what)| format!("  {}{what}", fit_width(k, KEY_COL))),
    );
    out
}

/// The fixed keys of the folder-jump popup (Alt+Z), for the help page.
pub fn dir_jump_help_lines() -> Vec<String> {
    let mut out = vec![format!(
        "[{}]",
        t("폴더 점프 (Alt+Z)", "Jump to folder (Alt+Z)")
    )];
    let rows: [(&str, &str); 6] = [
        (
            t("글자", "any letter"),
            t(
                "모든 글자가 검색어 (폴더 이름에 맞춤)",
                "the query, on the folder name",
            ),
        ),
        (
            "Enter",
            t(
                "활성 패널을 그 폴더로 (없으면 알리고 그대로)",
                "the active panel goes there (missing: reported)",
            ),
        ),
        (
            "↑ ↓ PageUp PageDown",
            t(
                "이동 (Ctrl+P/Ctrl+N: 위/아래)",
                "move (Ctrl+P / Ctrl+N: up / down)",
            ),
        ),
        (
            "F8, Tab 8",
            t(
                "hdir 기록에서 지움 (나머지는 그대로)",
                "forget from hdir's history (rest stays)",
            ),
        ),
        (
            "F H Z",
            t(
                "줄 앞 글자: 즐겨찾기 · hdir 기록 · zoxide",
                "row letters: favorite · hdir · zoxide",
            ),
        ),
        ("Esc", t("닫기 (패널은 그대로)", "close (the panel stays)")),
    ];
    out.extend(rows.into_iter().map(|(k, what)| rule_help_row(k, what)));
    out
}

/// The fixed keys of the file-jump popup (Ctrl+P), for the help page. The
/// words are typed with the fuzzy syntax listed under the tree search.
pub fn jump_help_lines() -> Vec<String> {
    let mut out = vec![format!(
        "[{}]",
        t("파일 점프 (Ctrl+P)", "Jump to file (Ctrl+P)")
    )];
    let rows: [(&str, &str); 6] = [
        (
            t("글자", "any letter"),
            t(
                "모든 글자가 검색어 (문법은 위와 같음)",
                "the query (syntax as above)",
            ),
        ),
        (
            "Enter",
            t(
                "그 폴더로 가서 커서를 둠 (폴더도 같음)",
                "go to its folder, cursor on it",
            ),
        ),
        (
            "F3, Shift+Tab",
            t("파일 보기 (Esc로 돌아옴)", "view (Esc comes back)"),
        ),
        (
            "↑ ↓ PageUp PageDown",
            t(
                "이동 (Ctrl+P/Ctrl+N: 위/아래)",
                "move (Ctrl+P / Ctrl+N: up / down)",
            ),
        ),
        (
            "Tab",
            t(
                ".gitignore 켜기·끄기 (다시 훑음)",
                ".gitignore on / off (reads again)",
            ),
        ),
        ("Esc", t("닫기 (패널은 그대로)", "close (the panel stays)")),
    ];
    out.extend(rows.into_iter().map(|(k, what)| rule_help_row(k, what)));
    out
}

/// The fixed keys of the tree's search line and the fuzzy query syntax, for
/// the help page.
pub fn tree_search_help_lines() -> Vec<String> {
    let mut out = vec![format!(
        "[{}]",
        t("트리 검색줄 (/)", "Tree search line (/)")
    )];
    let rows: [(&str, &str); 9] = [
        (
            "PageUp / PageDown",
            t(
                "일치 목록을 한 쪽씩 (트리 오른쪽 목록)",
                "matches by a page (list beside the tree)",
            ),
        ),
        (
            "Tab",
            t(
                "열린 폴더 / 전체 폴더 범위 전환",
                "opened folders / all folders",
            ),
        ),
        (
            "Ctrl+G, Shift+Tab",
            t(
                "퍼지 검색 켜기·끄기 (트리가 열린 동안 유지)",
                "fuzzy search on / off (kept per tree)",
            ),
        ),
        (
            "foo bar",
            t(
                "퍼지: 단어마다 흩어져 있어도 됨, 모두 맞아야 함",
                "fuzzy: letters may be apart; every word must match",
            ),
        ),
        (
            "'exact",
            t(
                "퍼지: 틈 없이 그대로 포함",
                "fuzzy: that text as it is, no gaps",
            ),
        ),
        (
            "^prefix  suffix$",
            t("퍼지: 경로의 처음 / 끝", "fuzzy: start / end of the path"),
        ),
        (
            "!not",
            t(
                "퍼지: 포함하면 제외 (이것만으로는 검색 안 됨)",
                "fuzzy: leaves out what has it (not a search alone)",
            ),
        ),
        (
            "a\\ b",
            t("퍼지: 공백 자체를 찾기", "fuzzy: a space itself"),
        ),
        (
            "hdsrc",
            t(
                "퍼지: 상위 경로도 맞춤 (hdir/src 찾기)",
                "fuzzy: the path counts too (finds hdir/src)",
            ),
        ),
    ];
    out.extend(rows.into_iter().map(|(k, what)| rule_help_row(k, what)));
    out
}

/// The `+` / `-` / Ctrl+F rule syntax, for the help page.
pub fn rule_help_lines() -> Vec<String> {
    let mut out = vec![format!(
        "[{}]",
        t(
            "선택 규칙 (+ / - / Ctrl+F)",
            "Selection rules (+ / - / Ctrl+F)"
        )
    )];
    out.extend(
        rule_help_rows()
            .into_iter()
            .map(|(syntax, what)| rule_help_row(syntax, what)),
    );
    out
}

/// One row: the syntax padded to the key column, always with a gap.
fn rule_help_row(syntax: &str, what: &str) -> String {
    let pad = KEY_COL
        .saturating_sub(UnicodeWidthStr::width(syntax))
        .max(1);
    format!("  {syntax}{}{what}", " ".repeat(pad))
}

fn rule_help_rows() -> [(&'static str, &'static str); 9] {
    [
        (
            "*.log >10M; *.tmp older:7d",
            t(
                "공백으로 이은 조건은 모두, ; 로 이은 항목은 하나만 맞으면 됨",
                "space joins conditions (all), ; joins terms (any)",
            ),
        ),
        (
            ">10M  >=1K  <500  <=2G  =0",
            t(
                "크기 (K M G T, 1024 단위, 폴더는 안 맞음)",
                "size (K M G T, binary; never folders)",
            ),
        ),
        (
            "newer:7d  older:2h",
            t("수정 시각 (m 분, h 시간, d 일, w 주)", "modified (m h d w)"),
        ),
        (
            "newer:2024-01-31",
            t(
                "그날 0시(로컬) 이후 / older: 이전",
                "on or after that local midnight / older: before",
            ),
        ),
        (
            "ext:rs,toml",
            t("확장자 (대소문자 무시)", "extensions (case-blind)"),
        ),
        (
            "kind:dir  kind:file",
            t(
                "폴더만 / 파일만 (조건만 쓰면 모든 이름)",
                "folders / files only (conditions alone mean every name)",
            ),
        ),
        ("docs/", t("끝에 / 이면 폴더", "a trailing / means folders")),
        (
            "\\>x  \\newer:x",
            t(
                "이름으로 쓰려면 앞에 \\ (>, <, =, newer:, older:, ext:, kind:로 시작할 때)",
                "a leading \\ makes a word a name (for >, <, =, newer:, older:, ext:, kind:)",
            ),
        ),
        (
            "Ctrl+F >1M",
            t(
                "빠른 필터도 같은 규칙 (입력 중 덜 쓴 조건은 거르지 않음)",
                "the quick filter takes the same rules (a half-typed one filters nothing)",
            ),
        ),
    ]
}

/// Help text for just the given contexts.
pub fn help_lines_for(km: &Keymap, contexts: &[Context]) -> Vec<String> {
    let mut out = Vec::new();
    for &ctx in contexts {
        let rows = km.describe(ctx);
        if rows.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(String::new());
        }
        out.push(format!("[{}]", context_label(ctx)));
        for (keys, action) in rows {
            out.push(format!(
                "  {}{}",
                fit_width(&keys, KEY_COL),
                action_label(action)
            ));
        }
    }
    out
}

/// Key settings page: config file location, preset, then all bindings.
pub fn key_settings_lines(
    config_path: Option<&Path>,
    file_exists: bool,
    preset: &str,
    km: &Keymap,
) -> Vec<String> {
    let mut out = Vec::new();
    match config_path {
        Some(p) if file_exists => {
            out.push(crate::tr!("설정 파일: {}", "Config file: {}", p.display()))
        }
        Some(p) => out.push(crate::tr!(
            "설정 파일: {} (파일 없음 - 기본값 사용)",
            "Config file: {} (not found - using defaults)",
            p.display()
        )),
        None => out.push(
            t(
                "설정 파일: (설정 디렉터리를 알 수 없음)",
                "Config file: (config directory unknown)",
            )
            .to_string(),
        ),
    }
    out.push(crate::tr!("키 프리셋: {preset}", "Key preset: {preset}"));
    out.push(
        t(
            "[keys.bind] 등으로 재정의하고 '설정 다시 읽기'로 적용",
            "Override with [keys.bind] etc., apply with 'Reload config'",
        )
        .to_string(),
    );
    out.push(String::new());
    out.extend(help_lines(km));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap::KeysConfig;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::path::PathBuf;

    fn th() -> Theme {
        crate::theme::builtin("mdir").unwrap()
    }

    fn km(src: &str) -> Keymap {
        let cfg: KeysConfig = toml::from_str(src).unwrap();
        crate::keymap::build(&cfg).0
    }

    fn numbered(n: usize) -> TextScreen {
        TextScreen::new(
            "T",
            (0..n).map(|i| format!("line{i}")).collect(),
            "Esc 닫기".into(),
        )
    }

    fn draw(s: &mut TextScreen, w: u16, h: u16) -> Vec<String> {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| render(f, s, &th())).unwrap();
        let buf = t.backend().buffer().clone();
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect())
            .collect()
    }

    #[test]
    fn the_system_monitor_has_a_label_in_both_languages() {
        use crate::i18n::{Lang, with_lang};
        assert_eq!(
            with_lang(Lang::Ko, || action_label(Action::SystemMonitor)),
            "시스템 모니터 (btop)"
        );
        assert_eq!(
            with_lang(Lang::En, || action_label(Action::SystemMonitor)),
            "System monitor (btop)"
        );
    }

    #[test]
    fn render_shows_title_footer_and_first_lines() {
        let mut s = numbered(50);
        let rows = draw(&mut s, 40, 8);
        assert!(rows[0].contains(" T "), "{}", rows[0]);
        assert!(
            rows[7].contains("Esc 닫기") || rows[7].contains("Esc"),
            "{}",
            rows[7]
        );
        assert!(rows[1].contains("line0") && rows[6].contains("line5"));
        assert!(!rows.join("").contains("line6"));
    }

    #[test]
    fn scroll_keys_move_and_clamp() {
        let mut s = numbered(20);
        draw(&mut s, 40, 8); // 6 visible rows
        assert!(!s.apply(Action::CursorUp));
        assert_eq!(s.scroll, 0);
        s.apply(Action::CursorDown);
        assert_eq!(s.scroll, 1);
        s.apply(Action::PageDown);
        assert_eq!(s.scroll, 7);
        s.apply(Action::End);
        assert_eq!(s.scroll, 14);
        s.apply(Action::CursorDown);
        assert_eq!(s.scroll, 14, "clamped at the last page");
        s.apply(Action::PageUp);
        assert_eq!(s.scroll, 8);
        s.apply(Action::Home);
        assert_eq!(s.scroll, 0);
        let rows = draw(&mut s, 40, 8);
        assert!(rows[1].contains("line0"));
    }

    #[test]
    fn scrolled_render_shows_the_window() {
        let mut s = numbered(20);
        draw(&mut s, 40, 8);
        s.apply(Action::End);
        let rows = draw(&mut s, 40, 8);
        assert!(
            rows[1].contains("line14") && rows[6].contains("line19"),
            "{rows:?}"
        );
    }

    #[test]
    fn short_content_never_scrolls() {
        let mut s = numbered(3);
        draw(&mut s, 40, 10);
        s.apply(Action::End);
        s.apply(Action::PageDown);
        assert_eq!(s.scroll, 0);
    }

    #[test]
    fn quit_and_cancel_close() {
        let mut s = numbered(3);
        assert!(s.apply(Action::Quit));
        assert!(s.apply(Action::Cancel));
        assert!(!s.apply(Action::Help));
    }

    #[test]
    fn render_uses_theme_colors_and_survives_tiny_areas() {
        let mut s = numbered(3);
        let mut t = Terminal::new(TestBackend::new(40, 8)).unwrap();
        t.draw(|f| render(f, &mut s, &th())).unwrap();
        assert_eq!(t.backend().buffer()[(5, 3)].bg, th().bg);
        let mut t = Terminal::new(TestBackend::new(3, 2)).unwrap();
        t.draw(|f| render(f, &mut s, &th())).unwrap();
    }

    fn find<'a>(lines: &'a [String], needle: &str) -> Option<&'a String> {
        lines.iter().find(|l| l.contains(needle))
    }

    #[test]
    fn help_lists_default_bindings_with_labels() {
        let h = help_lines(&Keymap::preset("mdir").unwrap());
        assert_eq!(h[0], "[패널]");
        let copy = h.iter().find(|l| l.trim_end().ends_with("  복사")).unwrap();
        assert!(copy.contains("F5, Alt+5"), "{copy}");
        assert!(find(&h, "[휴지통]").is_some() && find(&h, "[대화상자]").is_some());
        assert!(find(&h, "Alt+F8").is_some());
    }

    #[test]
    fn the_help_explains_how_plain_lines_meet_a_field_filter_in_both_languages() {
        use unicode_width::UnicodeWidthStr;
        for lang in [crate::i18n::Lang::Ko, crate::i18n::Lang::En] {
            let h = crate::i18n::with_lang(lang, || {
                (
                    log_filter_help_lines(),
                    help_lines(&Keymap::preset("mdir").unwrap()),
                )
            });
            let (own, all) = h;
            let text = own.join("\n");
            assert!(text.contains("level!=debug"), "{lang:?}");
            assert!(
                text.contains("글자") || text.contains("as text"),
                "{lang:?}: {text}"
            );
            assert!(own.iter().all(|l| l.width() <= 78), "{lang:?}: {text}");
            assert!(all.join("\n").contains(&text), "{lang:?}");
        }
    }

    #[test]
    fn the_help_lists_the_jump_popup_keys_in_both_languages() {
        use unicode_width::UnicodeWidthStr;
        for lang in [crate::i18n::Lang::Ko, crate::i18n::Lang::En] {
            let h = crate::i18n::with_lang(lang, || help_lines(&Keymap::preset("mdir").unwrap()));
            let at = h
                .iter()
                .position(|l| l.starts_with("[파일 점프") || l.starts_with("[Jump to file"));
            let at = at.unwrap_or_else(|| panic!("{lang:?}: {h:?}"));
            assert!(h[at..].iter().any(|l| l.contains("Enter")));
            assert!(
                h[at..]
                    .iter()
                    .any(|l| l.contains("Tab") && l.contains(".gitignore"))
            );
            assert!(h[at..].iter().all(|l| l.width() <= 78), "{lang:?}");
            // and the opening key is in the panel's list
            assert!(h.iter().any(|l| l.contains("Ctrl+P, Alt+P")), "{lang:?}");
        }
    }

    #[test]
    fn the_tree_help_lists_expand_all_collapse_all_and_search() {
        for preset in ["mdir", "vim"] {
            let h = help_lines_for(&Keymap::preset(preset).unwrap(), &[Context::Tree]);
            let ko = find(&h, "하위 폴더 모두 펼치기").unwrap_or_else(|| panic!("{h:?}"));
            assert!(ko.contains('*'), "{ko}");
            let ko = find(&h, "하위 폴더 모두 접기").unwrap();
            assert!(ko.contains('_'), "{ko}");
            let ko = find(&h, "검색").unwrap();
            assert!(ko.contains("/, Ctrl+F"), "{ko}");
        }
        let en = crate::i18n::with_lang(crate::i18n::Lang::En, || {
            help_lines_for(&km("[tree]\nexpand_all = [\"F4\"]\n"), &[Context::Tree])
        });
        let line = find(&en, "Expand all folders below").unwrap();
        assert!(line.contains("F4") && !line.contains('*'), "{line}");
    }

    #[test]
    fn fuzzy_the_help_explains_the_tree_search_keys_and_the_fuzzy_syntax() {
        use unicode_width::UnicodeWidthStr;
        for lang in [crate::i18n::Lang::Ko, crate::i18n::Lang::En] {
            let h = crate::i18n::with_lang(lang, || help_lines(&Keymap::preset("mdir").unwrap()));
            let at = h
                .iter()
                // (Ctrl+G is also the panel's go-to-path key: the fuzzy line)
                .position(|l| l.contains("Ctrl+G") && (l.contains("퍼지") || l.contains("fuzzy")))
                .unwrap_or_else(|| panic!("{lang:?}: {h:?}"));
            let start = h[..at].iter().rposition(|l| l.starts_with('[')).unwrap();
            for want in ["Tab", "'exact", "^prefix", "suffix$", "!not"] {
                assert!(find(&h, want).is_some(), "{lang:?} {want}");
            }
            for l in &h[start..] {
                assert!(UnicodeWidthStr::width(l.as_str()) <= 78, "{lang:?} {l}");
            }
        }
    }

    #[test]
    fn help_reflects_remaps() {
        let h = help_lines(&km("[bind]\ncopy = [\"c\"]\nview = []\n"));
        let copy = h.iter().find(|l| l.trim_end().ends_with("  복사")).unwrap();
        assert!(copy.contains('c') && !copy.contains("F5"), "{copy}");
        // the panel list only: the results page has its own F3 "보기"
        let panel = help_lines_for(
            &km("[bind]\ncopy = [\"c\"]\nview = []\n"),
            &[Context::Panel],
        );
        assert!(
            !panel.iter().any(|l| l.trim_end().ends_with("  보기")),
            "disabled action is not listed"
        );
    }

    #[test]
    fn key_settings_show_path_preset_and_bindings() {
        let p = PathBuf::from("/home/u/.config/hdir/config.toml");
        let k = Keymap::preset("mdir").unwrap();
        let l = key_settings_lines(Some(&p), true, "mdir", &k);
        assert_eq!(l[0], format!("설정 파일: {}", p.display()));
        assert_eq!(l[1], "키 프리셋: mdir");
        assert!(find(&l, "F5, Alt+5").is_some());
        let l = key_settings_lines(Some(&p), false, "vim", &k);
        assert!(l[0].contains("파일 없음"), "{}", l[0]);
        assert_eq!(l[1], "키 프리셋: vim");
        let l = key_settings_lines(None, false, "mdir", &k);
        assert!(l[0].contains("알 수 없음"));
    }

    // ---- help modal: search ----

    fn sample() -> Vec<String> {
        [
            "[Panel]",
            "  F5, Alt+5                 복사",
            "  Ctrl+G                    Go to path",
            "",
            "[Dialog]",
            "  Enter                     확인",
            "  F7                        새 폴더",
        ]
        .iter()
        .map(ToString::to_string)
        .collect()
    }

    fn help_screen() -> TextScreen {
        TextScreen::help("Help", sample(), "footer".into())
    }

    #[test]
    fn filter_keeps_the_section_header_of_each_match() {
        let f = filter_help(&sample(), "복사");
        assert_eq!(f.lines, vec!["[Panel]", "  F5, Alt+5                 복사"]);
        assert_eq!(f.matches, 1);
    }

    #[test]
    fn filter_is_case_insensitive_and_matches_key_names() {
        for q in ["ctrl+g", "CTRL+G", "Ctrl+g"] {
            let f = filter_help(&sample(), q);
            assert_eq!(f.lines.len(), 2, "{q}");
            assert!(f.lines[1].contains("Ctrl+G"));
        }
        let f = filter_help(&sample(), "f7");
        assert_eq!(f.lines[0], "[Dialog]");
        assert!(f.lines[1].contains("F7"));
    }

    #[test]
    fn filter_separates_sections_with_a_blank_line() {
        let f = filter_help(&sample(), "e");
        assert!(f.lines.contains(&String::new()), "{:?}", f.lines);
        let blank = f.lines.iter().position(String::is_empty).unwrap();
        assert_eq!(f.lines[blank + 1], "[Dialog]");
    }

    #[test]
    fn filter_with_no_match_is_empty_and_an_empty_query_keeps_everything() {
        let f = filter_help(&sample(), "zzzz");
        assert!(f.lines.is_empty());
        assert_eq!(f.matches, 0);
        let all = filter_help(&sample(), "");
        assert_eq!(all.lines, sample());
    }

    #[test]
    fn a_matching_header_brings_its_whole_section() {
        let f = filter_help(&sample(), "dialog");
        assert_eq!(f.lines.len(), 3, "{:?}", f.lines);
    }

    #[test]
    fn match_ranges_are_case_insensitive_byte_ranges() {
        assert_eq!(
            match_ranges("Ctrl+G go ctrl+g", "ctrl+g"),
            vec![(0, 6), (10, 16)]
        );
        assert_eq!(match_ranges("새 폴더 복사", "복사"), vec![(11, 17)]);
        assert!(match_ranges("abc", "").is_empty());
    }

    #[test]
    fn typing_filters_and_resets_the_scroll() {
        let mut s = help_screen();
        s.scroll = 3;
        s.type_char('7');
        assert_eq!(s.query, "7");
        assert_eq!(s.scroll, 0);
        assert_eq!(s.shown().len(), 2);
        s.backspace();
        assert_eq!(s.shown().len(), sample().len());
        assert!(!s.clear_query());
        s.type_char('F');
        assert!(s.clear_query());
        assert_eq!(s.query, "");
    }

    #[test]
    fn scroll_is_clamped_after_filtering() {
        let mut s = TextScreen::help(
            "h",
            (0..30).map(|i| format!("  row{i}")).collect(),
            String::new(),
        );
        s.rows = 5;
        s.apply(Action::End);
        assert_eq!(s.scroll, 25);
        s.type_char('2');
        s.type_char('7');
        assert_eq!(s.scroll, 0, "only row27 matches");
        s.apply(Action::End);
        assert_eq!(s.scroll, 0);
        assert_eq!(s.shown().len(), 1);
    }

    #[test]
    fn plain_screens_ignore_typing() {
        let mut s = TextScreen::new("t", sample(), String::new());
        s.type_char('x');
        assert_eq!(s.shown().len(), sample().len());
        assert!(!s.is_modal());
    }

    // ---- help modal: drawing ----

    use crate::i18n::{Lang, with_lang};
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::widgets::Paragraph;

    /// A full screen of `x` (the panels), then the help box over it.
    fn draw_modal(s: &mut TextScreen, w: u16, h: u16) -> Buffer {
        let theme = th();
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| {
            let row = "x".repeat(w as usize);
            let bg = vec![row.as_str(); h as usize].join("\n");
            f.render_widget(Paragraph::new(bg), f.area());
            render_modal(f, s, &theme);
        })
        .unwrap();
        t.backend().buffer().clone()
    }

    /// The row's text; the cell after a wide character is skipped.
    fn row_text(buf: &Buffer, y: u16) -> String {
        let mut out = String::new();
        let mut x = 0;
        while x < buf.area.width {
            let sym = buf[(x, y)].symbol();
            out.push_str(sym);
            x += u16::try_from(UnicodeWidthStr::width(sym).max(1)).unwrap();
        }
        out
    }

    #[test]
    fn the_help_box_fits_a_huge_grid_without_overflow() {
        let r = help_rect(Rect::new(0, 0, 1000, 900));
        assert_eq!((r.width, r.height), (800, 765));
        let r = help_rect(Rect::new(0, 0, u16::MAX, u16::MAX));
        assert!(r.width > 50_000 && r.height > 50_000);
    }

    #[test]
    fn the_help_box_is_about_80_by_85_percent_and_fills_a_tiny_terminal() {
        let r = help_rect(Rect::new(0, 0, 100, 40));
        assert_eq!((r.width, r.height), (80, 34));
        assert_eq!((r.x, r.y), (10, 3));
        let tiny = Rect::new(0, 0, 30, 8);
        assert_eq!(help_rect(tiny), tiny);
        assert_eq!(help_rect(Rect::new(0, 0, 0, 0)), Rect::new(0, 0, 0, 0));
    }

    #[test]
    fn the_box_floats_over_the_panels_and_is_centred() {
        with_lang(Lang::En, || {
            let mut s = help_screen();
            let buf = draw_modal(&mut s, 100, 40);
            // outside the box the panels are still there
            assert_eq!(row_text(&buf, 0), "x".repeat(100));
            assert_eq!(row_text(&buf, 39), "x".repeat(100));
            assert!(row_text(&buf, 10).starts_with("xxxxxxxxxx"));
            assert!(row_text(&buf, 10).ends_with("xxxxxxxxxx"));
            // the border sits on the centred rect
            assert_eq!(buf[(10, 3)].symbol(), "┌");
            assert_eq!(buf[(89, 3)].symbol(), "┐");
            assert_eq!(buf[(10, 36)].symbol(), "└");
            assert_eq!(buf[(89, 36)].symbol(), "┘");
            assert!(row_text(&buf, 3).contains(" Help "));
            // the box is cleared: no panel text inside
            let inside: String = row_text(&buf, 20).chars().skip(11).take(78).collect();
            assert!(!inside.contains('x'), "{inside}");
            assert!(row_text(&buf, 4).contains("[Panel]"));
        });
    }

    #[test]
    fn the_box_shows_the_search_line_the_hint_and_the_count() {
        with_lang(Lang::En, || {
            let mut s = help_screen();
            let buf = draw_modal(&mut s, 100, 40);
            let hint = row_text(&buf, 36);
            assert!(hint.contains("Type to search"), "{hint}");
            assert!(hint.contains("Esc"), "{hint}");
            s.type_char('f');
            s.type_char('7');
            let buf = draw_modal(&mut s, 100, 40);
            let title = row_text(&buf, 3);
            assert!(title.contains("Help · 1 match"), "{title}");
            assert!(!title.contains("1 matches"), "{title}");
            assert!(row_text(&buf, 35).contains("f7"), "{}", row_text(&buf, 35));
            assert!(row_text(&buf, 36).contains("Esc"), "{}", row_text(&buf, 36));
            assert!(row_text(&buf, 4).contains("[Dialog]"));
            assert!(!row_text(&buf, 4).contains("[Panel]"));
        });
    }

    #[test]
    fn the_matched_text_is_highlighted_even_after_wide_characters() {
        with_lang(Lang::Ko, || {
            let theme = th();
            let mut s = help_screen();
            for c in "복사".chars() {
                s.type_char(c);
            }
            let buf = draw_modal(&mut s, 100, 40);
            let y = 5;
            let line = row_text(&buf, y);
            assert!(line.contains("복사"), "{line}");
            let x = (0..100u16).find(|&x| buf[(x, y)].symbol() == "복").unwrap();
            assert_eq!(buf[(x, y)].bg, theme.cursor_bg);
            assert_eq!(buf[(x, y)].fg, theme.cursor_fg);
            // the rest of the row is plain
            assert_eq!(buf[(x - 2, y)].bg, theme.dialog_bg);
            assert_eq!(buf[(x + 5, y)].bg, theme.dialog_bg);
        });
    }

    #[test]
    fn no_match_says_so() {
        for (lang, text) in [(Lang::Ko, "일치하는 항목 없음"), (Lang::En, "No matches")] {
            with_lang(lang, || {
                let mut s = help_screen();
                s.type_char('z');
                s.type_char('z');
                let buf = draw_modal(&mut s, 100, 40);
                assert!(row_text(&buf, 4).contains(text), "{}", row_text(&buf, 4));
            });
        }
    }

    #[test]
    fn the_box_scrolls_the_filtered_list_and_survives_tiny_areas() {
        let mut s = TextScreen::help(
            "h",
            (0..60).map(|i| format!("  row{i:02}")).collect(),
            String::new(),
        );
        let buf = draw_modal(&mut s, 60, 20);
        assert!(row_text(&buf, 2).contains("row00"));
        s.apply(Action::End);
        let buf = draw_modal(&mut s, 60, 20);
        assert!(
            row_text(&buf, 15).contains("row59"),
            "{}",
            row_text(&buf, 15)
        );
        for (w, h) in [(1, 1), (3, 2), (20, 3), (30, 8)] {
            draw_modal(&mut s, w, h);
        }
    }
}

#[cfg(test)]
mod en_tests {
    use super::*;
    use crate::i18n::{Lang, with_lang};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use unicode_width::UnicodeWidthStr;

    fn rows(s: &mut TextScreen, w: u16, h: u16) -> Vec<String> {
        let th = crate::theme::builtin("mdir").unwrap();
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| render(f, s, &th)).unwrap();
        let buf = t.backend().buffer().clone();
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect())
            .collect()
    }

    #[test]
    fn english_help_screen_snapshot() {
        with_lang(Lang::En, || {
            let km = crate::keymap::build(&Default::default()).0;
            let mut s = TextScreen::new("Help", help_lines(&km), "Esc/q/F3/F10: close".into());
            let r = rows(&mut s, 50, 8);
            assert!(r[0].starts_with("┌ Help "), "{:?}", r[0]);
            assert_eq!(r[1].trim_matches(['│', ' ']), "[Panel]");
            assert!(r[2].contains("Move up"), "{:?}", r[2]);
            assert!(r[7].contains("Esc/q/F3/F10: close"), "{:?}", r[7]);
        });
    }

    #[test]
    fn english_help_descriptions_start_in_one_column() {
        with_lang(Lang::En, || {
            let km = crate::keymap::build(&Default::default()).0;
            let lines = help_lines(&km);
            assert!(
                lines
                    .iter()
                    .all(|l| !l.chars().any(|c| ('가'..='힣').contains(&c)))
            );
            for l in lines.iter().filter(|l| l.starts_with("  ")) {
                // keys are padded to KEY_COL after the 2-space indent
                let desc_col = 2 + KEY_COL;
                assert!(UnicodeWidthStr::width(l.as_str()) > desc_col, "{l:?}");
            }
            assert!(lines.contains(&"[Dialog]".to_string()));
            assert!(lines.iter().any(|l| l.ends_with("Toggle hidden files")));
        });
    }

    #[test]
    fn every_rule_help_row_has_a_gap_before_its_description() {
        for lang in [Lang::Ko, Lang::En] {
            with_lang(lang, || {
                for (syntax, what) in rule_help_rows() {
                    let line = rule_help_row(syntax, what);
                    let rest = line.strip_prefix(&format!("  {syntax}")).unwrap();
                    assert!(rest.starts_with(' '), "{line:?}");
                    assert!(rest.ends_with(what) && !rest.trim_start().is_empty());
                    // descriptions line up where the syntax is short enough
                    if UnicodeWidthStr::width(syntax) < KEY_COL {
                        assert_eq!(
                            UnicodeWidthStr::width(&line[..line.len() - what.len()]),
                            2 + KEY_COL
                        );
                    }
                }
            });
        }
    }

    #[test]
    fn english_key_settings_header() {
        with_lang(Lang::En, || {
            let km = crate::keymap::build(&Default::default()).0;
            let l = key_settings_lines(None, false, "mdir", &km);
            assert_eq!(l[0], "Config file: (config directory unknown)");
            assert_eq!(l[1], "Key preset: mdir");
        });
    }
}
