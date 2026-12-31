//! The menu of the entry under the cursor: `|`, or the right button in
//! the window (HDIR-425, docs/mouse.md section 8).

use super::*;
use crate::context_menu::{self, Act, What};
use ratatui::layout::Rect;
use unicode_width::UnicodeWidthStr;

/// What the menu acts on. It is looked at again when a line is chosen: the
/// list may have changed under the open menu.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Of {
    /// Nothing but this entry, whatever is selected.
    Row(OsString),
    /// The selected entries, in order.
    Selected(Vec<OsString>),
    Nothing,
}

/// What it stands beside.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Anchor {
    Cursor,
    Cell(u16, u16),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ContextMenu {
    side: usize,
    /// The folder of the panel, and whose it is (this computer's, a server's).
    dir: PathBuf,
    location: Location,
    trash: bool,
    what: What,
    of: Of,
    /// Parallel to the lines of the menu; `None` is a rule.
    acts: Vec<Option<Act>>,
    anchor: Anchor,
    /// Where it was drawn.
    shown: Rect,
}

#[cfg(test)]
impl ContextMenu {
    pub(super) fn what_for_tests(&self) -> What {
        self.what
    }
}

/// The widest title: the name of a file can be any length.
const TITLE: usize = 36;
/// The cells of a reason that make the box wider. A longer one is cut there,
/// and Enter says all of it in the status line.
const REASON: usize = 44;

fn list_changed() -> String {
    crate::i18n::t(
        "메뉴를 연 뒤 목록이 바뀌어 실행하지 않음",
        "Not done: the list changed while the menu was open",
    )
    .into()
}

impl App {
    /// `|`: for what F8 would take, the selected entries or else the one
    /// under the cursor.
    pub(super) fn open_context_menu(&mut self) {
        let side = self.active;
        let selected = self.context_selection(side);
        let cursor = *self.list_place(side).0;
        let row = self.entry_id(side, cursor);
        let of = match row {
            // (that one alone: all that can be done with a single entry)
            Some(row) if selected.is_empty() || selected == [row.clone()] => Of::Row(row),
            _ if !selected.is_empty() => Of::Selected(selected),
            _ => Of::Nothing,
        };
        self.show_context_menu(of, Anchor::Cursor);
    }

    /// The right button, with the cursor on `entry` already. On one of the
    /// selected entries it is for all of them, on another for that one only.
    pub(super) fn press_context_menu(&mut self, entry: Option<OsString>, at: (u16, u16)) {
        let selected = self.context_selection(self.active);
        let of = match entry {
            Some(e) if selected.len() > 1 && selected.contains(&e) => Of::Selected(selected),
            Some(e) => Of::Row(e),
            None => Of::Nothing,
        };
        self.show_context_menu(of, Anchor::Cell(at.0, at.1));
    }

    fn context_selection(&self, side: usize) -> Vec<OsString> {
        let selected = match &self.trash_views[side] {
            Some(v) => &v.selected,
            None => &self.panels[side].selected,
        };
        let mut names: Vec<OsString> = selected.iter().cloned().collect();
        names.sort();
        names
    }

    fn show_context_menu(&mut self, of: Of, anchor: Anchor) {
        let side = self.active;
        let trash = self.trash_views[side].is_some();
        let panel = &self.panels[side];
        let what = match &of {
            Of::Nothing => What::Nothing,
            Of::Selected(_) => What::Many,
            Of::Row(_) if trash => What::File,
            Of::Row(_) => match panel.current().map(|e| &e.kind) {
                None => What::Nothing,
                Some(EntryKind::Parent) => What::Parent,
                Some(
                    EntryKind::Dir
                    | EntryKind::Symlink {
                        target_is_dir: true,
                    },
                ) => What::Folder,
                Some(_) => What::File,
            },
        };
        let names = match &of {
            Of::Row(name) => std::slice::from_ref(name),
            Of::Selected(names) => names,
            Of::Nothing => &[],
        };
        // listed only for what is all archive files
        let unpackable = !names.is_empty() && self.archives_among(side, names).is_ok();
        // and this one only for what is a log by its name
        let log = matches!(&of, Of::Row(name) if crate::logcolor::is_log_path(Path::new(name)));
        let acts = context_menu::lines(what, trash, |act| {
            trash
                || (fits(act, &panel.location)
                    && match act {
                        Act::Run(Action::Unpack) => unpackable,
                        Act::Run(Action::FollowLog) => log,
                        _ => true,
                    })
        });
        let open = ContextMenu {
            side,
            dir: panel.cwd.clone(),
            location: panel.location.clone(),
            trash,
            what,
            of,
            acts,
            anchor,
            shown: Rect::default(),
        };
        self.status = None;
        // (the answer about a file opened before would come too late)
        self.invalidate_probe();
        self.menu = Some(OpenMenu {
            menu: self.context_menu_of(&open),
            kind: MenuKind::Context(open),
        });
    }

    fn context_menu_of(&self, open: &ContextMenu) -> Menu {
        let ctx = match open.trash {
            true => Context::Trash,
            false => Context::Panel,
        };
        let archive = self.panels[open.side].location.is_archive();
        let label = |act: &Option<Act>| {
            let Some(act) = act else {
                return String::new();
            };
            let keys = match act {
                Act::Run(action) => self.label_for(ctx, *action),
                _ => None,
            };
            let name = match act {
                // (the key is a switch: here it would close the log)
                Act::Run(Action::FollowLog) if self.follows_this_file() => {
                    crate::i18n::t("로그 따라가기 끝내기", "Stop following the log").into()
                }
                _ => name_of(*act, open.what, open.trash, archive),
            };
            crate::leader::with_keys(&name, keys)
        };
        let items = open.acts.iter().map(label).collect();
        let rules = open.acts.iter().map(Option::is_none).collect();
        Menu::new(&self.context_title(open), items, 0).with_rules(rules)
    }

    /// Whose menu it is: what is deleted by it must be plain to see.
    fn context_title(&self, open: &ContextMenu) -> String {
        let one = |id: &OsStr| {
            let name = match &self.trash_views[open.side] {
                Some(v) => (v.entries.iter()).find(|e| e.id() == id).map(|e| e.name()),
                None => Some(id.to_string_lossy().into_owned()),
            };
            let name = crate::search_view::clean(&name.unwrap_or_default());
            crate::ui::tail_width(&name, TITLE)
        };
        match &open.of {
            // (what is listed for `..` is done here, not in the folder above)
            Of::Row(_) if open.what == What::Parent => {
                crate::i18n::t("이 폴더", "This folder").into()
            }
            Of::Row(id) => one(id),
            Of::Selected(ids) => match ids.as_slice() {
                // (it may be far from the cursor)
                [id] => crate::tr!("선택: {}", "Selected: {}", one(id)),
                ids => crate::tr!("{}개 선택", "{} selected", ids.len()),
            },
            Of::Nothing if open.trash => crate::i18n::t("휴지통", "Trash").into(),
            Of::Nothing => crate::i18n::t("이 폴더", "This folder").into(),
        }
    }

    /// The settings were read again: its lines name keys, in one language.
    pub(super) fn relabel_context_menu(&mut self) {
        let Some(MenuKind::Context(open)) = self.menu.as_ref().map(|m| &m.kind) else {
            return;
        };
        let menu = self.context_menu_of(open);
        if let Some(open) = self.menu.as_mut() {
            open.menu = Menu {
                cursor: open.menu.cursor,
                ..menu
            };
        }
    }

    /// Which of its lines do nothing now, and why, looked up at every drawing
    /// (as for the F9 menu) and as the line would be run: with the cursor on
    /// the menu's own entry, for one alone without what else is selected.
    pub(super) fn renew_context_menu(&mut self) {
        let Some(mut menu) = (self.menu).take_if(|m| matches!(m.kind, MenuKind::Context(_))) else {
            return;
        };
        if let MenuKind::Context(open) = &menu.kind {
            let off = self.context_off(open);
            // it does not get wider and narrower as the cursor moves
            let widest = off.iter().flatten().map(|why| why.width()).max();
            menu.menu.room = widest.unwrap_or(0).min(REASON);
            menu.menu.off = off;
            // (a log that ended meanwhile is started again, not closed)
            menu.menu.items = self.context_menu_of(open).items;
        }
        self.menu = Some(menu);
    }

    fn context_off(&mut self, open: &ContextMenu) -> Vec<Option<String>> {
        if !self.context_holds(open) {
            let why = |act: &Option<Act>| act.map(|_| list_changed());
            return open.acts.iter().map(why).collect();
        }
        let ctx = match open.trash {
            true => Context::Trash,
            false => Context::Panel,
        };
        let others = matches!(open.of, Of::Row(_)).then(|| {
            let selected = self.context_selected(open.side);
            std::mem::take(selected)
        });
        let off = (open.acts.iter())
            .map(|act| self.why_not_act(ctx, (*act)?))
            .collect();
        if let Some(others) = others {
            *self.context_selected(open.side) = others;
        }
        off
    }

    fn why_not_act(&self, ctx: Context, act: Act) -> Option<String> {
        match act {
            Act::Run(action) => self.why_not(ctx, action),
            Act::TerminalThere => {
                let panel = self.active_panel();
                crate::platform::plain_only(&panel.entry_path(panel.current()?)).err()
            }
            Act::OtherPanel | Act::Reload => None,
        }
    }

    /// The place of the open menu: the whole screen, in whose middle it
    /// stands, or for this one its very box beside the entry.
    pub(super) fn menu_area(&mut self, area: Rect) -> Rect {
        let side = self.active;
        let cursor = *self.list_place(side).0;
        let Some(open) = self.menu.as_mut() else {
            return area;
        };
        let MenuKind::Context(context) = &mut open.kind else {
            return area;
        };
        let row = match context.anchor {
            Anchor::Cell(x, y) => Some(Rect::new(x, y, 1, 1)),
            Anchor::Cursor => crate::spots::row_of(side, cursor),
        };
        // a reason does not push the box over the name beside it
        if let Some(row) = row {
            let free = usize::from(context_menu::beside(area, row));
            open.menu.room = open.menu.room.min(free.saturating_sub(6));
        }
        let size = open.menu.size();
        context.shown = match row {
            Some(row) => context_menu::place(area, row, size),
            None => crate::dialog::centered(area, size.0, size.1),
        };
        context.shown
    }

    /// A press outside the menu closes it and does no more.
    pub(super) fn press_leaves_context_menu(&mut self, event: &MouseEvent) -> bool {
        if !matches!(event.kind, MouseEventKind::Down(_))
            || self.dialog.is_some()
            || self.fail_box_visible()
        {
            return false;
        }
        let Some(MenuKind::Context(open)) = self.menu.as_ref().map(|m| &m.kind) else {
            return false;
        };
        let at = ratatui::layout::Position::new(event.column, event.row);
        let outside = !open.shown.is_empty() && !open.shown.contains(at);
        if outside {
            self.menu = None;
        }
        outside
    }

    /// What a key did to the menu, whose cursor was on `before`.
    pub(super) fn context_menu_event(&mut self, event: MenuEvent, before: usize) {
        match event {
            MenuEvent::Chosen(i) => {
                let Some(MenuKind::Context(open)) = self.menu.take().map(|m| m.kind) else {
                    return;
                };
                if let Some(act) = open.acts.get(i).copied().flatten() {
                    self.run_context(act, &open);
                    // as with the palette: the Enter that chose it may be
                    // held, or pressed twice, and must not answer what the
                    // action asks
                    let now = Instant::now();
                    self.palette_guard_until = Some(now + self.palette_settle);
                    self.palette_ran_at = Some(now);
                    self.held_no = Some(KeyCode::Enter);
                }
            }
            MenuEvent::Cancelled => self.menu = None,
            _ => {
                let Some(open) = self.menu.as_mut() else {
                    return;
                };
                let at = open.menu.cursor;
                if open.menu.rules.get(at) == Some(&true) {
                    // (a rule is never first nor last)
                    open.menu.cursor = if at > before { at + 1 } else { at - 1 };
                }
            }
        }
    }

    fn run_context(&mut self, act: Act, open: &ContextMenu) {
        if !self.context_holds(open) {
            self.status = Some(list_changed());
            return;
        }
        let side = open.side;
        // the title named this one, and nothing else is to go with it
        let alone = matches!(open.of, Of::Row(_)) && act.takes_selection();
        let let_go = alone.then(|| std::mem::take(self.context_selected(side)));
        let folder = {
            let panel = &self.panels[side];
            panel.current().map(|e| panel.entry_path(e))
        };
        match act {
            Act::Run(action) if open.trash => self.trash_action(action),
            Act::Run(action) => self.panel_action(action),
            Act::Reload => self.reload_after_op(side, None),
            Act::OtherPanel => {
                if let Some(folder) = folder {
                    self.close_trash_view(1 - side);
                    // it changes out of sight, and may still fail
                    let unseen = self.other_panel_hidden().then(|| {
                        let folder = ui::tilde_path(&folder);
                        crate::tr!(
                            "반대쪽 패널에서 여는 중: {folder}",
                            "Opening in the other panel: {folder}"
                        )
                    });
                    self.go_to_place_on(1 - side, folder, false);
                    self.status = self.status.take().or(unseen);
                }
            }
            Act::TerminalThere => {
                if let Some(folder) = folder {
                    self.open_terminal_at(folder);
                }
            }
        }
        // it was refused, or is under way: the others stay selected
        if let Some(names) = let_go
            && self.dialog.is_none()
            && self.menu.is_none()
        {
            *self.context_selected(side) = names;
        }
    }

    fn context_selected(&mut self, side: usize) -> &mut std::collections::HashSet<OsString> {
        match self.trash_views[side].as_mut() {
            Some(v) => &mut v.selected,
            None => &mut self.panels[side].selected,
        }
    }

    /// Is all it is about still there? The cursor goes back to its entry.
    fn context_holds(&mut self, open: &ContextMenu) -> bool {
        let side = open.side;
        let panel = &self.panels[side];
        if side != self.active
            || self.trash_views[side].is_some() != open.trash
            || panel.location != open.location
            || panel.cwd != open.dir
        {
            return false;
        }
        match &open.of {
            Of::Nothing => true,
            Of::Selected(names) => self.context_selection(side) == *names,
            Of::Row(id) => {
                let count = self.list_place(side).2;
                let at = (0..count).find(|i| self.entry_id(side, *i).as_ref() == Some(id));
                if let Some(at) = at {
                    *self.list_place(side).0 = at;
                }
                at.is_some()
            }
        }
    }
}

/// Is `act` one for a panel that shows this? (What depends on the other panel
/// is listed: the action says why it cannot.)
fn fits(act: Act, here: &Location) -> bool {
    match act {
        Act::OtherPanel | Act::TerminalThere => matches!(here, Location::Local | Location::List(_)),
        Act::Reload => true,
        Act::Run(Action::ShowFolder) => here.is_list(),
        Act::Run(Action::LeaveServer) => here.is_remote(),
        // (it reads a real file here, or runs `tail` on the server)
        Act::Run(Action::FollowLog)
            if here.is_archive() || here.session().is_some_and(|s| s.is_sftp()) =>
        {
            false
        }
        // (refused there with a word of their own)
        Act::Run(Action::OpenTerminal) if here.is_list() || here.is_remote() => false,
        Act::Run(Action::Pack | Action::Unpack | Action::MultiRename) if here.is_remote() => false,
        Act::Run(action) => {
            archive_block(action, here.is_archive(), false).is_none()
                && crate::feed::list_block(action, here.is_list(), false).is_none()
        }
    }
}

/// The name of a line.
fn name_of(act: Act, what: What, trash: bool, archive: bool) -> String {
    use crate::i18n::t;
    use Action as A;
    let action = match act {
        Act::OtherPanel => return t("반대쪽 패널에 열기", "Open in the other panel").into(),
        Act::TerminalThere => return t("터미널 열기", "Open a terminal there").into(),
        Act::Reload => return t("새로고침", "Reload").into(),
        Act::Run(action) => action,
    };
    let name = match (action, what) {
        (A::Copy, _) if trash => t("복원", "Restore"),
        (A::Delete, _) if trash => t("영구 삭제", "Purge"),
        (A::Sort, _) if trash => t("최신순/크기순", "Newest / largest"),
        (A::Cancel, _) => t("휴지통 닫기", "Leave the trash"),
        (A::EmptyTrash, _) => t("휴지통 비우기", "Empty the trash"),
        (A::SelectOlder, _) => t("오래된 항목 선택", "Select old items"),
        (A::Enter, What::Parent) => t("상위 폴더로", "To the parent folder"),
        (A::Enter, What::Folder) => t("들어가기", "Go in"),
        (A::Enter, _) => t("열기", "Open"),
        (A::View, _) => t("보기", "View"),
        (A::Edit, _) => t("편집", "Edit"),
        (A::Copy, _) if archive => t("밖으로 풀기", "Extract"),
        (A::Copy, _) => t("복사", "Copy"),
        (A::Move, _) => t("이동", "Move"),
        (A::Rename, _) => t("이름 변경", "Rename"),
        (A::Delete, _) => t("삭제", "Delete"),
        (A::Pack, _) => t("압축", "Pack"),
        (A::Unpack, _) => t("압축 풀기", "Unpack"),
        (A::Properties, What::Folder) => t("속성과 크기", "Properties and size"),
        (A::ShowFolder, _) => t("들어 있는 폴더로", "To its folder"),
        (A::NewFile, _) => t("새 파일", "New file"),
        (A::Mkdir, _) => t("새 폴더", "New folder"),
        (A::Sort, _) => t("정렬", "Sort"),
        (A::SelectAll, _) => t("전체 선택", "Select all"),
        _ => return crate::leader::short_label(action),
    };
    name.into()
}
