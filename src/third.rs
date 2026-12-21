//! The commands part of the info column (HDIR-246): which commands make
//! sense right now, as `(key, label)` rows. Pure: the app describes the
//! situation, this picks the rows from the keymap and the leader menu.

use crate::i18n::t;
use crate::keymap::{Action, Context, Keymap};
use crate::leader::Leader;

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
        ];
    }
    match (s.place, s.selected) {
        (Place::InArchive, _) => vec![
            named(A::Copy, "다른 패널로 풀기", "Extract to the other panel"),
            plain(A::View),
            plain(A::Parent),
            plain(A::ToggleSelect),
        ],
        (Place::OnArchive, 0) => vec![
            named(A::Enter, "압축 파일 열기", "Open archive"),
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
pub fn context_commands(km: &Keymap, leader: &Leader, s: &Situation) -> Vec<(String, String)> {
    let mut rows = Vec::new();
    for (action, name) in picks(s) {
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
        for (key, label) in menu.rows() {
            rows.push((format!("{lead} {key}"), label));
        }
    }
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
        with_lang(Lang::En, || context_commands(&st.keymap, &st.leader, s))
    }

    fn sit(selected: usize, place: Place) -> Situation {
        Situation {
            ctx: Context::Panel,
            selected,
            place,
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
        assert!(has(&r, "\\ m", "Monitor"), "{r:?}");
        assert!(has(&r, "\\ e", "Select"), "a group: {r:?}");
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
            context_commands(&st.keymap, &st.leader, &sit(0, Place::Plain))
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
            context_commands(&st.keymap, &st.leader, &sit(0, Place::OnArchive))
        });
        assert!(r[0].1.contains("압축"), "{r:?}");
    }
}
