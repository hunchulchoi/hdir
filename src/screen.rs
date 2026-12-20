//! Full-screen scrollable text pages (help, key settings, config warnings).
//!
//! State and key handling are pure; keys arrive as keymap [`Action`]s from the
//! viewer context.

use std::path::Path;

use ratatui::Frame;
use ratatui::style::Style;
use ratatui::text::Line;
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
}

impl TextScreen {
    pub fn new(title: &str, lines: Vec<String>, footer: String) -> Self {
        Self {
            title: title.to_string(),
            lines,
            scroll: 0,
            footer,
            rows: 10,
        }
    }

    fn max_scroll(&self) -> usize {
        self.lines.len().saturating_sub(self.rows)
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
        Action::Rename => ("이름 변경", "Rename"),
        Action::Delete => ("삭제 (휴지통)", "Delete (to trash)"),
        Action::DeletePermanent => (
            "영구 삭제 (휴지통 안 거침)",
            "Delete permanently (skips the trash)",
        ),
        Action::TrashView => ("휴지통 보기", "View trash"),
        Action::EmptyTrash => ("휴지통 비우기", "Empty trash"),
        Action::Menu => ("메뉴", "Menu"),
        Action::Help => ("도움말", "Help"),
        Action::Quit => ("종료", "Quit"),
        Action::QuitNoCd => ("종료 (cd 안 함)", "Quit (no cd)"),
        Action::Undo => ("되돌리기", "Undo"),
        Action::CommandLine => ("명령줄", "Command line"),
        Action::ToggleMode => ("모드 전환", "Switch mode"),
        Action::ConnectLeft => ("왼쪽 패널 연결", "Connect left panel"),
        Action::ConnectRight => ("오른쪽 패널 연결", "Connect right panel"),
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
        Action::DirJump => (
            "자주 가는 폴더로 점프 (퍼지)",
            "Jump to a favorite or frequent folder (fuzzy)",
        ),
        Action::FeedPanel => (
            "결과를 패널 목록으로 보내기",
            "Send the results to the panel as a list",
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
    out.extend(tree_search_help_lines());
    out.push(String::new());
    out.extend(jump_help_lines());
    out.push(String::new());
    out.extend(dir_jump_help_lines());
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
            "F8",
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
        ("F3", t("파일 보기 (Esc로 돌아옴)", "view (Esc comes back)")),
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
            "Ctrl+G",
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
