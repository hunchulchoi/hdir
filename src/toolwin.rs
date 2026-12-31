//! The tool windows: which there are, whether each was left in full
//! screen, and where one goes that has no place beside the files.

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use unicode_width::UnicodeWidthStr;

use crate::i18n::t;
use crate::theme::Theme;

/// Narrower than this a tool window is always the whole screen.
pub const MODAL_MIN_WIDTH: u16 = 80;
/// Lower than this, too: a window of it would show a few rows or none.
pub const MODAL_MIN_HEIGHT: u16 = 20;
/// Past this a row's first and last column are too far apart to read across.
pub const MODAL_MAX_WIDTH: u16 = 160;
/// A list longer than this is scrolled anyway: on a tall screen the panels
/// keep showing around the window.
pub const MODAL_MAX_HEIGHT: u16 = 48;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Git,
    Cron,
    Env,
    Companion,
    Docker,
    Services,
    Packages,
    Monitor,
    DiskUsage,
    FailureLog,
    Journal,
    Settings,
    Plugin,
    Wiki,
    Recipes,
}

impl Kind {
    pub const ALL: [Kind; 15] = [
        Kind::Git,
        Kind::Cron,
        Kind::Env,
        Kind::Companion,
        Kind::Docker,
        Kind::Services,
        Kind::Packages,
        Kind::Monitor,
        Kind::DiskUsage,
        Kind::FailureLog,
        Kind::Journal,
        Kind::Settings,
        Kind::Plugin,
        Kind::Wiki,
        Kind::Recipes,
    ];

    /// What it is called where it stands beside the files.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Git => "Git",
            Kind::Cron => t("예약 작업", "Scheduled jobs"),
            Kind::Env => ".env",
            Kind::Companion => t("동반 도구", "Companion tools"),
            Kind::Docker => "Docker",
            Kind::Services => t("서비스", "Services"),
            Kind::Packages => t("패키지", "Packages"),
            Kind::Monitor => t("모니터", "Monitor"),
            Kind::DiskUsage => t("디스크 사용량", "Disk usage"),
            Kind::FailureLog => t("실패 기록", "Failure log"),
            Kind::Journal => t("작업 저널", "Journal"),
            Kind::Settings => t("설정", "Settings"),
            Kind::Plugin => t("플러그인", "Plugins"),
            Kind::Wiki => t("위키", "Wiki"),
            Kind::Recipes => t("배포 레시피", "Deploy recipes"),
        }
    }
}

/// Which windows were left in full screen: kept while the program runs, not
/// saved.
#[derive(Debug, Clone, Copy, Default)]
pub struct Sizes([bool; Kind::ALL.len()]);

impl Sizes {
    /// Is the window of `kind` to cover the screen?
    pub fn full(&self, kind: Kind) -> bool {
        self.0[kind as usize]
    }

    pub fn set(&mut self, kind: Kind, full: bool) {
        self.0[kind as usize] = full;
    }
}

/// The smaller size where only one panel is shown: 90% of the screen, centred,
/// within the caps. (With two panels it has the other one's place.)
pub fn modal_rect(area: Rect) -> Rect {
    let ninety = |n: u16, cap: u16| ((u32::from(n) * 9 / 10) as u16).min(cap);
    crate::dialog::centered(
        area,
        ninety(area.width, MODAL_MAX_WIDTH),
        ninety(area.height, MODAL_MAX_HEIGHT),
    )
}

/// The frame of a window beside the files while they have the keys: like that
/// of the panel it stands for, not like the active one's.
pub fn quiet_frame(buf: &mut Buffer, area: Rect, theme: &Theme) {
    let area = area.intersection(buf.area);
    let edge = |x: u16, y: u16| {
        x == area.left() || x + 1 == area.right() || y == area.top() || y + 1 == area.bottom()
    };
    for (x, y) in area.positions().map(|p| (p.x, p.y)) {
        if edge(x, y) {
            let cell = &mut buf[(x, y)];
            cell.fg = theme.border;
            cell.modifier.remove(Modifier::BOLD);
        }
    }
}

/// One key of a window's bottom line: its rank (the lowest stays longest),
/// the key and what it does.
pub type HintKey<'a> = (u8, String, &'a str);

/// The keys of a window's bottom line in the order of `items`, as many as
/// `width` columns hold. One that does not fit is left out whole; the most
/// needed is always there. `tight`: they may stand closer together.
pub fn hint_line(items: &[HintKey], width: usize, tight: bool) -> String {
    let join = |kept: &[usize], sep: &str, one: fn(&HintKey) -> String| {
        let kept = (0..items.len()).filter(|i| kept.contains(i));
        kept.map(|i| one(&items[i])).collect::<Vec<_>>().join(sep)
    };
    let wide = |kept: &[usize]| join(kept, " · ", |(_, key, what)| format!("{key} {what}"));
    let close = |kept: &[usize]| {
        if tight {
            join(kept, " ", |(_, key, what)| format!("{key}:{what}"))
        } else {
            wide(kept)
        }
    };
    let mut by_rank: Vec<usize> = (0..items.len()).collect();
    by_rank.sort_by_key(|&i| items[i].0);
    let mut kept: Vec<usize> = Vec::new();
    for i in by_rank {
        kept.push(i);
        if kept.len() > 1 && close(&kept).width() > width {
            kept.pop();
        }
    }
    let text = wide(&kept);
    if text.width() <= width {
        return text;
    }
    close(&kept)
}

/// What a pane says to a plain letter it has no use for. (A letter used to
/// begin the filter, except where it was a command, and which ones were
/// differed from pane to pane: docs/keys.md.)
pub fn no_such_key(c: char) -> String {
    crate::tr!(
        "{c}: 여기서는 쓰지 않는 키 (거르기는 /)",
        "{c}: not a key here (/ filters)"
    )
}

/// [`no_such_key`] where there is nothing to filter.
pub fn no_such_key_nor_filter(c: char) -> String {
    crate::tr!(
        "{c}: 여기서는 쓰지 않는 키 (도움말은 ?)",
        "{c}: not a key here (? for help)"
    )
}

/// A key that is no text while a filter is typed ends the typing (what was
/// typed stays applied). `true`: the press is used up by that. A function key
/// never acts in the same press, nor does Delete, which is F8 in the windows;
/// the others go on to do their job.
pub fn end_typing(typing: &mut bool, code: KeyCode) -> bool {
    if !*typing || !ends_typing(code) {
        return false;
    }
    *typing = false;
    matches!(code, KeyCode::F(_) | KeyCode::Delete)
}

/// The keys that move or act.
fn ends_typing(code: KeyCode) -> bool {
    matches!(
        code,
        KeyCode::Up
            | KeyCode::Down
            | KeyCode::Left
            | KeyCode::Right
            | KeyCode::PageUp
            | KeyCode::PageDown
            | KeyCode::Home
            | KeyCode::End
            | KeyCode::Tab
            | KeyCode::BackTab
            | KeyCode::Delete
            | KeyCode::Insert
            | KeyCode::F(_)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys() -> Vec<HintKey<'static>> {
        [
            (3, "Enter", "보기"),
            (1, "m", "원격"),
            (2, "u", "올리기"),
            (4, "r", "읽기"),
            (0, "Esc", "닫기"),
        ]
        .map(|(rank, key, what)| (rank, key.to_string(), what))
        .to_vec()
    }

    #[test]
    fn toolwin_a_hint_leaves_out_whole_keys_the_least_needed_first() {
        let keys = keys();
        for (width, tight, want) in [
            (
                99,
                true,
                "Enter 보기 · m 원격 · u 올리기 · r 읽기 · Esc 닫기",
            ),
            (42, true, "Enter:보기 m:원격 u:올리기 r:읽기 Esc:닫기"),
            // (`r` fits where Enter does not)
            (31, true, "m:원격 u:올리기 r:읽기 Esc:닫기"),
            (27, true, "m:원격 u:올리기 Esc:닫기"),
            (30, false, "m 원격 · u 올리기 · Esc 닫기"),
            (27, false, "m 원격 · r 읽기 · Esc 닫기"),
            (3, true, "Esc:닫기"),
            (0, false, "Esc 닫기"),
        ] {
            assert_eq!(hint_line(&keys, width, tight), want, "{width} {tight}");
        }
        assert_eq!(hint_line(&[], 10, true), "");
    }

    #[test]
    fn toolwin_f8_and_delete_only_end_the_typing_of_a_filter() {
        for (code, used) in [
            (KeyCode::F(8), true),
            (KeyCode::Delete, true),
            (KeyCode::Down, false),
            (KeyCode::Tab, false),
        ] {
            let mut typing = true;
            assert_eq!(end_typing(&mut typing, code), used, "{code}");
            assert!(!typing, "{code}");
            assert!(!end_typing(&mut typing, code), "nothing is typed: {code}");
        }
    }

    #[test]
    fn toolwin_no_window_opens_in_full_screen_until_it_was_left_so() {
        let mut sizes = Sizes::default();
        assert!(Kind::ALL.iter().all(|&k| !sizes.full(k)));
        sizes.set(Kind::Git, true);
        assert!(sizes.full(Kind::Git) && !sizes.full(Kind::Cron));
    }

    #[test]
    fn toolwin_modal_is_ninety_percent_centred_and_capped() {
        let at = |w, h| modal_rect(Rect::new(0, 0, w, h));
        assert_eq!(at(120, 40), Rect::new(6, 2, 108, 36));
        assert_eq!(at(80, 24), Rect::new(4, 1, 72, 21));
        assert_eq!(at(300, 100), Rect::new(70, 26, 160, 48));
        assert_eq!(at(u16::MAX, u16::MAX).width, 160);
    }
}
