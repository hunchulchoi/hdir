//! The commands part of the info column (HDIR-246): which commands make
//! sense right now, as `(key, label)` rows. Pure: the app describes the
//! situation, this picks the rows from the keymap and the leader menu.

use crate::i18n::t;
use crate::keymap::{Action, Context, Keymap};
use crate::leader::{Cmd, Leader, Node};

/// What the cursor is on, for choosing commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// An ordinary entry.
    Plain,
    /// An archive file in a folder: Enter opens it.
    OnArchive,
    /// The panel shows the inside of an archive.
    InArchive,
}

/// The state the commands depend on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Situation {
    /// The active panel's context: the list or the trash view.
    pub ctx: Context,
    /// Marked entries in the active panel.
    pub selected: usize,
    pub place: Place,
    /// The cursor is on `..`: nothing to copy, move, delete or rename.
    pub on_parent: bool,
    /// The other panel is a local folder (the only place to extract to).
    pub other_local: bool,
}

/// Does the place accept the entry: a command it runs, or a group with at
/// least one such command inside.
fn offered(node: &Node, refused: &dyn Fn(Action) -> bool) -> bool {
    match node {
        Node::Cmd(Cmd::Action(a)) => !refused(*a),
        Node::Cmd(_) => true,
        Node::Group(g) => g.items.iter().any(|i| offered(&i.node, refused)),
    }
}

/// One situational row: the action and a label that replaces its usual name.
type Pick = (Action, Option<(&'static str, &'static str)>);

fn plain(a: Action) -> Pick {
    (a, None)
}

fn named(a: Action, ko: &'static str, en: &'static str) -> Pick {
    (a, Some((ko, en)))
}

/// The actions that fit the situation, most useful first.
fn picks(s: &Situation) -> Vec<Pick> {
    use Action as A;
    if s.ctx == Context::Trash {
        return vec![
            named(A::Copy, "복원", "Restore"),
            named(A::Delete, "영구 삭제", "Purge"),
            plain(A::EmptyTrash),
            plain(A::SelectAll),
            named(A::SelectOlder, "오래된 항목 선택", "Select old items"),
            named(A::Sort, "최신순/크기순", "Newest / largest"),
        ];
    }
    if s.on_parent {
        // `..` can be entered, and the folder around it made
        return vec![plain(A::Enter), plain(A::Mkdir)];
    }
    match (s.place, s.selected) {
        (Place::InArchive, _) => {
            let mut v = Vec::new();
            // extracting needs a local folder on the other side
            if s.other_local {
                v.push(named(
                    A::Copy,
                    "다른 패널로 풀기",
                    "Extract to the other panel",
                ));
            }
            v.extend([plain(A::View), plain(A::Parent), plain(A::ToggleSelect)]);
            v
        }
        (Place::OnArchive, 0) => vec![
            named(A::Enter, "압축 파일 열기", "Open archive"),
            plain(A::Unpack),
            plain(A::View),
            plain(A::Copy),
            plain(A::Properties),
            plain(A::ToggleSelect),
        ],
        (_, 0) => vec![
            plain(A::Enter),
            plain(A::View),
            plain(A::Edit),
            plain(A::Copy),
            plain(A::Move),
            plain(A::Rename),
            plain(A::Delete),
            plain(A::Mkdir),
            plain(A::ToggleSelect),
            plain(A::Properties),
        ],
        (_, n) => {
            let mut v = vec![
                plain(A::Copy),
                plain(A::Move),
                plain(A::Delete),
                plain(A::Pack),
            ];
            if n >= 2 {
                v.push(plain(A::MultiRename));
            }
            v.extend([plain(A::InvertSelect), plain(A::SelectAll)]);
            v
        }
    }
}

/// `(key, label)` rows: first what fits the situation (with the keymap's
/// first key for each; an action without a key has no row), then the `\`
/// leader menu's own entries.
pub fn context_commands(
    km: &Keymap,
    leader: &Leader,
    s: &Situation,
    refused: &dyn Fn(Action) -> bool,
) -> Vec<(String, String)> {
    let mut rows = Vec::new();
    for (action, name) in picks(s) {
        if refused(action) {
            continue;
        }
        let Some(key) = km.keys_for(s.ctx, action).first().map(|k| k.to_string()) else {
            continue;
        };
        let label = match name {
            Some((ko, en)) => t(ko, en).to_string(),
            None => crate::leader::short_label(action),
        };
        rows.push((key, label));
    }
    if let (Some(lead), Some(menu)) = (leader.keys.first(), leader.menu_for(s.ctx)) {
        // the F-key digits are left to the popup: the rows above show what
        // the F keys do here, and ten more would push the letters out
        let own = menu.items.iter().filter(|i| !i.fkey);
        for item in own.filter(|i| offered(&i.node, refused)) {
            rows.push((format!("{lead} {}", item.key), item.text()));
        }
    }
    rows
}

/// Maximum number of completion candidates shown at once in the info column.
const INFO_CAND_ROWS: usize = 10;

/// Essential key rows (`Tab`, `Shift+Tab`, `Enter`, `Esc`) kept visible even
/// in a low info column.
const ESSENTIAL_KEY_ROWS: usize = 4;

/// Rows for the info column while typing in the quick filter (`Ctrl+F` / `\ f`)
/// or the pattern selection dialog (`+` / `-`). Usual file commands and leader
/// rows are omitted because those keys are text while typing.
///
/// When `max_rows` is given, candidate rows are capped to what remains after
/// the essential key rows (`Tab`, `Shift+Tab`, `Enter`, `Esc`) so those keys
/// never fall off the bottom of a short info column.
pub fn filter_help_rows(
    select_dialog: bool,
    candidates: Option<(
        &[crate::filter_complete::FilterCand],
        Option<usize>,
        usize,
        bool,
    )>,
    max_rows: Option<usize>,
) -> Vec<(String, String)> {
    let mut rows = Vec::new();
    let cand_budget = match max_rows {
        Some(h) => h.saturating_sub(ESSENTIAL_KEY_ROWS).min(INFO_CAND_ROWS),
        None => INFO_CAND_ROWS,
    };
    if let Some((items, selected, total, exact_total)) = candidates
        && !items.is_empty()
        && cand_budget > 0
    {
        let need_overflow = !exact_total || total > cand_budget;
        let show_limit = if need_overflow && cand_budget >= 2 {
            cand_budget - 1
        } else {
            cand_budget
        };
        let start = selected
            .map(|s| s.saturating_sub(show_limit / 2))
            .unwrap_or(0)
            .min(items.len().saturating_sub(show_limit));
        let end = (start + show_limit).min(items.len());
        for (idx, cand) in items.iter().enumerate().take(end).skip(start) {
            let mark = if selected == Some(idx) { "▸" } else { " " };
            rows.push((mark.to_string(), cand.display.clone()));
        }
        let left_out = total.saturating_sub(end - start);
        if (!exact_total || left_out > 0) && (!need_overflow || cand_budget >= 2) {
            let count_label = if exact_total {
                format!("+{left_out}")
            } else {
                format!("{}+", crate::filter_complete::MAX_CANDIDATES)
            };
            rows.push((
                count_label,
                t(
                    "더 있음 (더 입력해 좁히기)",
                    "more (type more to narrow it)",
                )
                .into(),
            ));
        }
    }

    rows.push((
        "Tab".into(),
        t("자동완성 / 다음 후보", "Complete / next").into(),
    ));
    rows.push(("Shift+Tab".into(), t("이전 후보", "Previous").into()));
    rows.push((
        "Enter".into(),
        t("적용 (후보 열림: 확정)", "Apply (or accept)").into(),
    ));
    rows.push((
        "Esc".into(),
        if select_dialog {
            t("닫기 (후보 열림: 후보 닫기)", "Close (or close list)").into()
        } else {
            t("필터 해제 (후보 열림: 후보 닫기)", "Clear (or close list)").into()
        },
    ));
    if !select_dialog {
        rows.push(("↑↓".into(), t("목록 이동", "Move cursor").into()));
    }
    rows.push((
        "ext:".into(),
        t("확장자 (ext:rs,toml)", "Extensions (ext:rs,toml)").into(),
    ));
    rows.push((
        "kind:".into(),
        t("종류 (kind:dir, kind:file)", "Kind (kind:dir, kind:file)").into(),
    ));
    rows.push((
        ">10M".into(),
        t("크기 (> >= < <= = K/M/G/T)", "Size (> >= < <= = K/M/G/T)").into(),
    ));
    rows.push((
        "newer:".into(),
        t(
            "수정 시각 (newer:7d, older:30d)",
            "Modified (newer:7d, older:30d)",
        )
        .into(),
    ));
    rows.push((
        "* ? /".into(),
        t(
            "* 여러 글자 · ? 한 글자 · 끝 / 폴더만",
            "* any text · ? any char · end / dirs",
        )
        .into(),
    ));
    rows.push((
        ";".into(),
        t(
            "여러 조건 (OR) · 공백 (AND)",
            "Multiple terms (OR) · space (AND)",
        )
        .into(),
    ));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{Lang, with_lang};

    fn settings() -> crate::config::Settings {
        crate::config::load_settings(None)
    }

    fn rows(s: &Situation) -> Vec<(String, String)> {
        let st = settings();
        with_lang(Lang::En, || {
            context_commands(&st.keymap, &st.leader, s, &|_| false)
        })
    }

    fn sit(selected: usize, place: Place) -> Situation {
        Situation {
            ctx: Context::Panel,
            selected,
            place,
            on_parent: false,
            other_local: true,
        }
    }

    fn has(r: &[(String, String)], key: &str, label: &str) -> bool {
        r.iter().any(|(k, l)| k == key && l.contains(label))
    }

    /// The rows before the leader menu's.
    fn own(r: &[(String, String)]) -> &[(String, String)] {
        let at = r.iter().position(|(k, _)| k.starts_with("\\ "));
        &r[..at.unwrap_or(r.len())]
    }

    fn labels(r: &[(String, String)]) -> String {
        r.iter()
            .map(|(_, l)| l.as_str())
            .collect::<Vec<_>>()
            .join("|")
    }

    #[test]
    fn nothing_selected_offers_the_everyday_file_commands_with_their_keys() {
        let r = rows(&sit(0, Place::Plain));
        assert!(has(&r, "F3", "View"), "{r:?}");
        assert!(has(&r, "F5", "Copy"), "{r:?}");
        assert!(has(&r, "F8", "Delete"), "{r:?}");
        assert!(has(&r, "Enter", ""), "{r:?}");
        assert!(labels(&r).contains("New folder"), "{r:?}");
        assert!(!labels(&r).contains("Open archive"));
    }

    #[test]
    fn a_selection_offers_selection_commands_and_not_the_single_file_ones() {
        let (one, many) = (rows(&sit(1, Place::Plain)), rows(&sit(3, Place::Plain)));
        let (one, many) = (own(&one).to_vec(), own(&many).to_vec());
        for r in [&one, &many] {
            assert!(has(r, "F5", "Copy"), "{r:?}");
            assert!(has(r, "F6", "Move"), "{r:?}");
            assert!(has(r, "F8", "Delete"), "{r:?}");
            assert!(labels(r).contains("Pack"), "{r:?}");
            assert!(labels(r).contains("Invert selection"), "{r:?}");
            assert!(labels(r).contains("Select all"), "{r:?}");
            assert!(!labels(r).contains("New folder"), "{r:?}");
            assert!(!labels(r).contains("Edit"), "{r:?}");
        }
        assert!(labels(&many).contains("Batch rename"), "{many:?}");
        assert!(!labels(&one).contains("Batch rename"), "{one:?}");
    }

    #[test]
    fn on_an_archive_the_first_command_opens_it_and_nothing_changes_it() {
        let r = rows(&sit(0, Place::OnArchive));
        assert_eq!(r[0].0, "Enter");
        assert!(r[0].1.contains("Open archive"), "{r:?}");
        assert!(has(&r, "F3", "View"), "{r:?}");
        assert!(!labels(own(&r)).contains("Delete"), "{r:?}");
    }

    #[test]
    fn inside_an_archive_copy_is_extract_and_nothing_writes() {
        let r = rows(&sit(0, Place::InArchive));
        assert!(has(&r, "F5", "Extract"), "{r:?}");
        for banned in ["Delete", "Move", "Rename", "New folder", "Edit"] {
            assert!(!labels(own(&r)).contains(banned), "{banned}: {r:?}");
        }
    }

    #[test]
    fn the_leader_entries_follow_with_the_leader_key_in_front() {
        let r = rows(&sit(0, Place::Plain));
        assert!(has(&r, "\\ T", "Trash"), "{r:?}");
        assert!(has(&r, "\\ V", "Select"), "a group: {r:?}");
        let first_leader = r.iter().position(|(k, _)| k.starts_with("\\ ")).unwrap();
        assert!(
            r[..first_leader].iter().all(|(k, _)| !k.starts_with("\\ ")),
            "the situation first"
        );
    }

    #[test]
    fn a_disabled_leader_adds_nothing_and_every_row_has_a_key_and_a_label() {
        let mut st = settings();
        st.leader.keys.clear();
        let r = with_lang(Lang::En, || {
            context_commands(&st.keymap, &st.leader, &sit(0, Place::Plain), &|_| false)
        });
        assert!(!r.is_empty());
        assert!(
            r.iter().all(|(k, l)| !k.is_empty() && !l.is_empty()),
            "{r:?}"
        );
        assert!(r.iter().all(|(k, _)| !k.starts_with("\\ ")), "{r:?}");
    }

    #[test]
    fn the_trash_view_offers_restore_and_the_trash_leader_menu() {
        let s = Situation {
            ctx: Context::Trash,
            selected: 0,
            place: Place::Plain,
            on_parent: false,
            other_local: true,
        };
        let r = rows(&s);
        assert!(labels(&r).contains("Restore"), "{r:?}");
        assert!(labels(&r).contains("Empty the trash"), "{r:?}");
        assert!(!labels(own(&r)).contains("New folder"), "{r:?}");
    }

    #[test]
    fn the_korean_labels_are_used_in_korean() {
        let st = settings();
        let r = with_lang(Lang::Ko, || {
            context_commands(&st.keymap, &st.leader, &sit(0, Place::OnArchive), &|_| {
                false
            })
        });
        assert!(r[0].1.contains("압축"), "{r:?}");
    }

    #[test]
    fn leader_entries_the_place_refuses_are_left_out_and_empty_groups_with_them() {
        use Action as A;
        let st = settings();
        let refuse = |a: Action| {
            let remote = matches!(a, A::ConnectLeft | A::ConnectRight | A::LeaveServer);
            remote || matches!(a, A::Undo | A::Pack)
        };
        let r = with_lang(Lang::En, || {
            context_commands(&st.keymap, &st.leader, &sit(0, Place::InArchive), &refuse)
        });
        let own_end = r.iter().position(|(k, _)| k.starts_with("\\ ")).unwrap();
        let lead = &r[own_end..];
        assert!(!lead.iter().any(|(_, l)| l == "Undo"), "{lead:?}");
        assert!(
            !lead.iter().any(|(_, l)| l.starts_with("Remote")),
            "{lead:?}"
        );
        assert!(
            lead.iter().any(|(_, l)| l.starts_with("Tools")),
            "partly allowed: {lead:?}"
        );
        assert!(lead.iter().any(|(_, l)| l == "Trash"), "{lead:?}");
        // the situation rows obey it too
        let sel = with_lang(Lang::En, || {
            context_commands(&st.keymap, &st.leader, &sit(2, Place::Plain), &refuse)
        });
        assert!(!own(&sel).iter().any(|(_, l)| l == "Pack"), "{sel:?}");
    }

    #[test]
    fn on_the_parent_entry_only_rows_that_work_there_show() {
        let st = settings();
        let s = Situation {
            on_parent: true,
            ..sit(0, Place::Plain)
        };
        let r = with_lang(Lang::En, || {
            context_commands(&st.keymap, &st.leader, &s, &|_| false)
        });
        for banned in ["Copy", "Move", "Delete", "Rename", "View", "Edit"] {
            assert!(!labels(own(&r)).contains(banned), "{banned}: {r:?}");
        }
        assert!(has(&r, "Enter", ""), "{r:?}");
        assert!(r.iter().any(|(k, _)| k.starts_with("\\ ")), "leader stays");
    }

    #[test]
    fn extract_shows_only_when_the_other_panel_is_local() {
        let st = settings();
        let mut s = sit(0, Place::InArchive);
        let on = with_lang(Lang::En, || {
            context_commands(&st.keymap, &st.leader, &s, &|_| false)
        });
        assert!(has(&on, "F5", "Extract"));
        s.other_local = false;
        let off = with_lang(Lang::En, || {
            context_commands(&st.keymap, &st.leader, &s, &|_| false)
        });
        assert!(!labels(own(&off)).contains("Extract"), "{off:?}");
    }
    #[test]
    fn the_f_key_digits_of_the_menu_are_not_repeated_in_the_column() {
        let r = rows(&sit(0, Place::Plain));
        for d in '0'..='9' {
            let k = format!("\\ {d}");
            assert!(!r.iter().any(|(key, _)| *key == k), "{k}: {r:?}");
        }
    }

    #[test]
    fn filter_help_keeps_key_rows_in_height_8_and_uses_narrow_overflow_and_wildcard_note() {
        let cands: Vec<crate::filter_complete::FilterCand> = (0..20)
            .map(|i| crate::filter_complete::FilterCand {
                display: format!("f{i:02}.txt"),
                insert: format!("f{i:02}.txt"),
                is_dir: false,
            })
            .collect();
        let r_en = with_lang(Lang::En, || {
            filter_help_rows(false, Some((&cands, Some(0), 600, true)), Some(8))
        });
        assert!(
            r_en.iter()
                .any(|(k, l)| k.starts_with('+') && l.contains("type more to narrow")),
            "overflow should say type more to narrow: {r_en:?}"
        );
        assert!(
            r_en.iter()
                .any(|(k, l)| k.contains('?') && l.contains("any char")),
            "wildcard help should explain ?: {r_en:?}"
        );
        let top8: Vec<&str> = r_en.iter().take(8).map(|(k, _)| k.as_str()).collect();
        assert!(
            top8.contains(&"Tab") && top8.contains(&"Enter") && top8.contains(&"Esc"),
            "key rows must stay visible in height 8: {top8:?}"
        );
    }
}
