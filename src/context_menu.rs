//! The menu of what is under the cursor (docs/mouse.md, section 8): what it
//! lists, and where on the screen it stands. All of it is pure;
//! `app/context_menu_glue.rs` opens it and runs what is chosen.

use ratatui::layout::Rect;

use crate::keymap::Action;

/// What the menu is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum What {
    /// The panel itself: an empty place of it.
    Nothing,
    /// The `..` entry.
    Parent,
    File,
    Folder,
    /// The selected entries.
    Many,
}

/// A line of the menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    /// The same as the key of this action.
    Run(Action),
    /// The folder under the cursor, in the other panel.
    OtherPanel,
    /// A terminal of its own in the folder under the cursor.
    TerminalThere,
    /// The listing is read again.
    Reload,
}

impl Act {
    /// Does it work on the selected entries, where there are any?
    pub fn takes_selection(self) -> bool {
        use Action as A;
        matches!(
            self,
            Act::Run(
                A::Copy
                    | A::Move
                    | A::Delete
                    | A::Pack
                    | A::Unpack
                    | A::CopyPathMenu
                    | A::MultiRename
            )
        )
    }
}

/// The lines for `what`, of those that `fits` lets through; `None` is a
/// rule between two groups (never the first or the last line).
pub fn lines(what: What, trash: bool, fits: impl Fn(Act) -> bool) -> Vec<Option<Act>> {
    use Act::{OtherPanel, Reload, Run, TerminalThere};
    use Action as A;
    let one = matches!(what, What::File | What::Folder | What::Many);
    let groups: Vec<Vec<Act>> = match (trash, what) {
        (true, _) => vec![
            match one {
                true => vec![Run(A::Copy), Run(A::Delete)],
                false => Vec::new(),
            },
            vec![Run(A::SelectAll), Run(A::SelectOlder), Run(A::Sort)],
            vec![Run(A::EmptyTrash), Run(A::Cancel)],
        ],
        (_, What::File) => vec![
            vec![
                Run(A::Enter),
                Run(A::OpenWith),
                Run(A::View),
                Run(A::FollowLog),
                Run(A::Edit),
                Run(A::ShowFolder),
            ],
            vec![Run(A::Copy), Run(A::Move), Run(A::Rename), Run(A::Delete)],
            vec![
                Run(A::Pack),
                Run(A::Unpack),
                Run(A::CopyPathMenu),
                Run(A::Properties),
            ],
            vec![Run(A::LeaveServer)],
        ],
        (_, What::Folder) => vec![
            vec![Run(A::Enter), OtherPanel, TerminalThere, Run(A::ShowFolder)],
            vec![Run(A::Copy), Run(A::Move), Run(A::Rename), Run(A::Delete)],
            vec![Run(A::Pack), Run(A::CopyPathMenu), Run(A::Properties)],
            vec![Run(A::LeaveServer)],
        ],
        // (what works on the entry under the cursor only is not here)
        (_, What::Many) => vec![
            vec![
                Run(A::Copy),
                Run(A::Move),
                Run(A::MultiRename),
                Run(A::Delete),
            ],
            vec![Run(A::Pack), Run(A::Unpack), Run(A::CopyPathMenu)],
        ],
        (_, What::Parent | What::Nothing) => vec![
            match what {
                What::Parent => vec![Run(A::Enter)],
                _ => Vec::new(),
            },
            vec![Run(A::NewFile), Run(A::Mkdir), Reload],
            vec![Run(A::OpenTerminal), Run(A::Sort), Run(A::SelectAll)],
            vec![Run(A::LeaveServer)],
        ],
    };
    let mut out: Vec<Option<Act>> = Vec::new();
    for group in groups {
        let group: Vec<Act> = group.into_iter().filter(|act| fits(*act)).collect();
        if !group.is_empty() && !out.is_empty() {
            out.push(None);
        }
        out.extend(group.into_iter().map(Some));
    }
    out
}

/// How much of a row stays in sight to the left of the menu: the name.
const NAME: u16 = 24;

/// The widest box that fits beside `row` without covering its name.
pub fn beside(area: Rect, row: Rect) -> u16 {
    let after = row.x.saturating_add(NAME.min(row.width));
    let right = area.right().saturating_sub(after);
    right.max(row.x.saturating_sub(area.x))
}

/// Where a menu of `size` (columns, rows) stands in `area`: beside `row` (the
/// row of the entry, or the cell that was pressed), its first line level with
/// it. On the other side where there is no room, and always inside `area`.
pub fn place(area: Rect, row: Rect, size: (u16, u16)) -> Rect {
    let (w, h) = (size.0.min(area.width), size.1.min(area.height));
    let after = row.x.saturating_add(NAME.min(row.width));
    let x = if after.saturating_add(w) <= area.right() {
        after.max(area.x)
    } else if row.x >= area.x + w {
        // (a row far to the right of a screen that became smaller)
        (row.x - w).min(area.right() - w)
    } else {
        area.right() - w
    };
    let y = row.y.saturating_sub(1).clamp(area.y, area.bottom() - h);
    Rect::new(x, y, w, h)
}

#[cfg(test)]
mod tests {
    use super::*;
    use Action as A;

    const ALL: [What; 5] = [
        What::Nothing,
        What::Parent,
        What::File,
        What::Folder,
        What::Many,
    ];

    /// A box that wide leaves the start of the name free, and no wider one.
    #[test]
    fn what_fits_beside_a_row_does_not_cover_it() {
        for (width, x, w) in [(100, 1, 48), (100, 51, 48), (80, 41, 38), (60, 1, 58)] {
            let area = Rect::new(0, 0, width, 24);
            let row = Rect::new(x, 5, w, 1);
            let free = beside(area, row);
            let clear = |wide| {
                let at = place(area, row, (wide, 10));
                at.x >= x + NAME.min(w) || at.right() <= x
            };
            assert!(clear(free) && !clear(free + 1), "{width} {x}: {free}");
        }
    }

    #[test]
    fn a_rule_is_only_between_two_groups() {
        // (from everything to nothing, each group empty in turn)
        type Fits = fn(Act) -> bool;
        let fits: [Fits; 5] = [
            |_| true,
            |a| a.takes_selection(),
            |a| !a.takes_selection(),
            |a| a == Act::Run(A::Properties),
            |_| false,
        ];
        for what in ALL {
            for trash in [false, true] {
                for f in fits {
                    let got = lines(what, trash, f);
                    assert_ne!(got.first(), Some(&None), "{what:?} {trash}");
                    assert_ne!(got.last(), Some(&None), "{what:?} {trash}");
                    let twice = got.windows(2).any(|w| w == [None, None]);
                    assert!(!twice, "{what:?} {trash}: {got:?}");
                }
            }
        }
    }

    /// The worst a menu for several could do is to act on one of them only.
    #[test]
    fn for_several_there_is_only_what_takes_them_all() {
        let got = lines(What::Many, false, |_| true);
        assert!(got.iter().flatten().all(|a| a.takes_selection()), "{got:?}");
        assert!(got.contains(&Some(Act::Run(A::Delete))));
    }

    #[test]
    fn nothing_is_deleted_or_copied_from_an_empty_place() {
        for what in [What::Nothing, What::Parent] {
            for trash in [false, true] {
                let got = lines(what, trash, |_| true);
                assert!(!got.iter().flatten().any(|a| a.takes_selection()));
            }
        }
    }

    #[test]
    fn it_stands_beside_the_row_and_inside_the_screen() {
        let screen = Rect::new(0, 0, 100, 30);
        let size = (30, 12);
        // the left panel: after the name, the first line level with the row
        let left = Rect::new(1, 5, 48, 1);
        assert_eq!(place(screen, left, size), Rect::new(25, 4, 30, 12));
        // the right one: no room after the name, so before it
        let right = Rect::new(51, 5, 48, 1);
        assert_eq!(place(screen, right, size), Rect::new(21, 4, 30, 12));
        // the last row: as far down as it goes
        let last = Rect::new(1, 28, 48, 1);
        assert_eq!(place(screen, last, size), Rect::new(25, 18, 30, 12));
        // one narrow panel: the start of the name is in sight
        let narrow = Rect::new(0, 0, 40, 20);
        let row = Rect::new(1, 5, 38, 1);
        assert_eq!(place(narrow, row, size), Rect::new(10, 4, 30, 12));
        // a pressed cell stays free
        let cell = Rect::new(60, 10, 1, 1);
        assert_eq!(place(screen, cell, size), Rect::new(61, 9, 30, 12));
        let cell = Rect::new(99, 0, 1, 1);
        assert_eq!(place(screen, cell, size), Rect::new(69, 0, 30, 12));
    }

    #[test]
    fn it_never_leaves_the_screen_whatever_was_pressed() {
        for (w, h) in [(1, 1), (10, 3), (30, 12), (31, 13), (80, 24)] {
            let screen = Rect::new(0, 0, w, h);
            for x in [0, 1, 29, 30, 79, 200] {
                for y in [0, 1, 11, 23, 200] {
                    for width in [1, 40] {
                        let at = place(screen, Rect::new(x, y, width, 1), (30, 12));
                        assert_eq!(at.intersection(screen), at, "{screen:?} {x},{y}");
                        assert!(!at.is_empty());
                    }
                }
            }
        }
    }
}
