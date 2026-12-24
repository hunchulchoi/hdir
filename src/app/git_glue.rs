//! The Git pane in the app (HDIR-329): opening it for the active panel's
//! folder, the keys it takes, the question before a repository with unknown
//! settings is opened, and going to a file. The pane is `git_view`, reading
//! the repository `git_run`.

use super::docker_glue::no_docker_by_env;
use super::*;
use crate::git_run::{Reader, Refused};
use crate::git_view::Outcome;
use crate::i18n::t;
use unicode_width::UnicodeWidthStr;

/// How many lines the names of the keys get in the question.
const KEY_LINES: usize = 7;

/// What a new app reads repositories with: the real git, except in a test
/// build, where nothing may start it (as with `HDIR_NO_GIT`).
pub(super) fn default_reader() -> Option<Arc<Reader>> {
    if cfg!(test) || no_docker_by_env(std::env::var_os("HDIR_NO_GIT").as_deref()) {
        let none: crate::git_run::Run = Arc::new(|_, _, _| Err(crate::gitstat::RunError::Missing));
        Some(Arc::new(Reader::new(none, None)))
    } else {
        None
    }
}

/// Add the lines of `names`, each its start and its end on two lines at
/// most, `most` lines in all; how many of them fit.
pub(super) fn push_names(
    message: &mut Vec<String>,
    names: &[String],
    room: usize,
    most: usize,
) -> usize {
    let (mut named, mut left) = (0, most);
    for name in names {
        let name = crate::compare_view::sanitize(name);
        let name = crate::dialog::middle(&name, 2 * (room - 2) - 2);
        let lines = crate::dialog::wrap_line(&name, room - 2);
        if lines.len() > left {
            break;
        }
        left -= lines.len();
        named += 1;
        message.extend(lines.iter().map(|l| format!("  {l}")));
    }
    named
}

impl App {
    /// The pane is on screen: it hides while a log follow has its place.
    fn git_visible(&self) -> bool {
        self.git.is_some() && self.follow.is_none()
    }

    /// Full screen: asked for, or the window is too narrow for two halves.
    pub(super) fn git_full(&self) -> bool {
        self.git_visible()
            && self
                .git
                .as_ref()
                .is_some_and(|p| p.full || (self.no_side() && !self.follow_makes_way()))
    }

    /// The pane has the keys: full screen, or the focus is on it.
    pub(super) fn git_takes_keys(&self) -> bool {
        self.git_visible() && (self.git_full() || self.git.as_ref().is_some_and(|p| p.focused))
    }

    /// Keys go into the pane's filter.
    pub(super) fn git_typing(&self) -> bool {
        self.git_takes_keys() && self.git.as_ref().is_some_and(GitPane::typing)
    }

    /// The pane in the other panel's place, on the repository of the active
    /// panel's folder, or close it.
    pub(super) fn toggle_git(&mut self) {
        if self.git.take().is_some() {
            return;
        }
        let panel = &self.panels[self.active];
        if !matches!(panel.location, Location::Local) {
            self.status = Some(
                t(
                    "이 컴퓨터의 폴더에서만 됩니다 (서버·압축·목록 패널은 안 됨)",
                    "Only in a folder of this computer (no server, archive or list)",
                )
                .into(),
            );
            return;
        }
        let dir = panel.cwd.clone();
        let reader = self
            .git_reader
            .get_or_insert_with(|| Arc::new(Reader::system()));
        let mut pane = GitPane::open(Arc::clone(reader), dir, self.config_dir.clone());
        self.status = None;
        self.follow = None;
        self.du = None;
        self.monitor = None;
        self.docker = None;
        self.services = None;
        self.close_cron();
        pane.focused = true;
        self.git = Some(pane);
    }

    /// Something may have changed the repository: a program that had the
    /// terminal.
    pub(super) fn reload_git(&mut self) {
        if let Some(pane) = self.git.as_mut() {
            pane.reload();
        }
    }

    /// While the focus is on the file panel and the pane is beside it: Tab,
    /// and the arrow towards the pane, move the focus to the pane.
    pub(super) fn git_focus_key(&mut self, key: &KeyEvent) -> bool {
        if !self.git_visible() || self.git.as_ref().is_none_or(|p| p.focused) {
            return false;
        }
        let ctx = if self.trash_views[self.active].is_some() {
            Context::Trash
        } else {
            Context::Panel
        };
        let towards = match self.settings.keymap.lookup(ctx, key) {
            Some(Action::SwitchPanel) => true,
            Some(Action::FocusRight) => self.active == 0,
            Some(Action::FocusLeft) => self.active == 1,
            _ => false,
        };
        if towards && let Some(p) = self.git.as_mut() {
            p.focused = true;
        }
        towards
    }

    pub(super) fn handle_git_key(&mut self, key: KeyEvent) {
        if self.git.as_ref().is_some_and(|p| p.waits_for(&key)) {
            return;
        }
        // (the menu's key too: what comes late would open under it)
        self.git.as_mut().map(GitPane::drop_late);
        if !self.git_typing()
            && self.settings.keymap.lookup(Context::Panel, &key).is_none()
            && self.open_leader(&key, Context::Git)
        {
            return;
        }
        let Some(pane) = self.git.as_mut() else {
            return;
        };
        // what an earlier key was told is about another file, or another read
        self.status = None;
        let out = pane.key(key, &self.settings.keymap);
        pane.asked_by = Some(key.code);
        self.git_outcome(out);
        self.guard_new_question(key.code);
    }

    /// An entry of the pane's leader menu: its action, or its F key.
    pub(super) fn git_command(&mut self, cmd: crate::leader::Cmd) {
        use crate::leader::Cmd;
        let Some(pane) = self.git.as_mut() else {
            return;
        };
        pane.asked_by = None;
        let out = match cmd {
            Cmd::Action(a) => pane.act(a),
            Cmd::Letter(c) => pane.key(
                KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE),
                &self.settings.keymap,
            ),
            Cmd::Key(n) => pane.key(
                KeyEvent::new(KeyCode::F(n), KeyModifiers::NONE),
                &self.settings.keymap,
            ),
            _ => return,
        };
        self.git_outcome(out);
    }

    fn git_outcome(&mut self, out: Outcome) {
        match out {
            Outcome::None => {}
            Outcome::Close => self.git = None,
            // (what it goes to would not be seen)
            Outcome::Unfocus if self.no_side() => {
                self.status = Some(
                    t(
                        "한 패널 화면이라 옮겨 갈 패널이 없음",
                        "One panel on this screen: none to go to",
                    )
                    .into(),
                );
            }
            Outcome::Unfocus => self.leave_git(),
            Outcome::Notice(msg) => self.status = Some(crate::compare_view::sanitize(&msg)),
            Outcome::Diff(view) => {
                self.status = None;
                self.compare = Some(*view);
            }
            Outcome::GoTo(path) => {
                self.leave_git();
                if self.git_full() {
                    // it would go on covering the panel
                    self.git = None;
                }
                self.trash_views[self.active] = None;
                self.go_to_found(&path);
            }
            Outcome::Edit(path) => {
                self.status = None;
                self.edit_or_sudoedit(path);
            }
            Outcome::EditAway(path, to) => {
                let to = crate::compare_view::sanitize(&to.to_string_lossy());
                let dialog = Dialog::danger_choice(
                    t("저장소 밖으로 가는 링크", "A link out of the repository"),
                    vec![
                        t(
                            "저장소의 파일이 아닌 것을 가리키는 링크입니다. 편집하면 이것이 바뀝니다:",
                            "This link leads to what is no file of the repository. Editing changes:",
                        )
                        .into(),
                        to,
                    ],
                    t("편집", "Edit"),
                    t("취소", "Cancel"),
                )
                .cut_lines(vec![1]);
                self.status = None;
                self.dialog = Some((dialog, PendingAction::GitEdit(path)));
            }
            Outcome::AskTrust(refused) => self.ask_git_trust(refused),
            Outcome::Write(order) => self.start_git_write(*order),
            Outcome::AskBranch(from) => self.ask_git_branch(&from),
            Outcome::AskStash(new) => self.ask_git_stash(new),
            Outcome::AskDrop(stash) => self.ask_git_drop(*stash),
            Outcome::AskStop => self.ask_git_stop(),
        }
    }

    /// The keys go back to the panel.
    fn leave_git(&mut self) {
        if let Some(pane) = self.git.as_mut() {
            pane.focused = false;
            pane.full = false;
        }
    }

    /// How wide a line of a question gets.
    pub(super) fn question_width(&self) -> usize {
        usize::from(self.term_width.saturating_sub(8)).clamp(16, 64)
    }

    /// Red, and a bare Enter cancels.
    fn ask_git_trust(&mut self, refused: Refused) {
        let Some((own, seal)) = refused.ask else {
            return;
        };
        // the box cuts a line that is too long, and gives up the last ones
        // on a low screen: the names, which are the repository's own words,
        // come after the warning and get few lines
        let room = self.question_width();
        let mut message: Vec<String> = [
            t(
                "저장소를 만든 사람을 믿을 때만 여세요. 모르는 키가 하는 일은 알 수 없습니다.",
                "Open it only if you trust who made it: what an unknown key does cannot be told.",
            )
            .to_string(),
            t(
                "이 설정이 바뀌면 다시 묻습니다.",
                "When these settings change, hdir asks again.",
            )
            .into(),
            crate::tr!(
                "hdir가 모르는 설정 키 {}개:",
                "Settings keys hdir does not know: {}",
                refused.keys.len()
            ),
        ]
        .iter()
        .flat_map(|text| crate::dialog::wrap_line(text, room))
        .collect();
        let named = push_names(&mut message, &refused.keys, room, KEY_LINES);
        if let Some(more) = refused.keys.len().checked_sub(named).filter(|n| *n > 0) {
            message.push(crate::tr!(
                "  외 {more}개 (취소하고 창에서 ↑↓로 보기)",
                "  and {more} more (cancel, and ↑↓ in the pane)"
            ));
        }
        let dialog = Dialog::danger_choice(
            t(
                "모르는 설정이 있는 저장소",
                "Repository with unknown settings",
            ),
            message,
            t("믿고 열기", "Open"),
            t("취소", "Cancel"),
        );
        self.status = None;
        self.dialog = Some((dialog, PendingAction::GitTrust(Box::new((own, seal)))));
    }

    /// Take what the worker sent; true when something changed.
    pub(super) fn tick_git(&mut self) -> bool {
        let Some(pane) = self.git.as_mut() else {
            return false;
        };
        let changed = pane.tick();
        let asked_by = pane.asked_by;
        // it was for the pane as it was: not over a window opened since, nor
        // with the keys elsewhere
        if self.windows_but_git() != 0 || self.leader.is_some() || !self.git_takes_keys() {
            return changed | self.git.as_mut().is_some_and(GitPane::drop_late);
        }
        if let Some(out) = self.git.as_mut().and_then(GitPane::take_late) {
            self.git_outcome(out);
            self.guard_new_question(asked_by.unwrap_or(KeyCode::Null));
        }
        changed
    }

    /// Where the pane is drawn this frame: full screen, the half beside the
    /// panel, or nowhere; and its key hint.
    pub(super) fn git_layout(
        &self,
        area: ratatui::layout::Rect,
        notice: &Option<String>,
    ) -> (bool, Option<ratatui::layout::Rect>, String) {
        let full = self.git_full();
        let rect = (self.git_visible() && !full && !(self.no_side() && self.follow_makes_way()))
            .then(|| ui::follow_area(self.mode, area, self.active));
        let width = rect.unwrap_or(area).width.saturating_sub(3);
        let menu = self.settings.leader.keys.first().copied();
        let hint_for = |room| {
            let pane = self.git.as_ref();
            pane.map_or_else(String::new, |p| p.hint(room, menu))
        };
        let hint = hint_for(width.into());
        // full screen covers the status bar: what it says goes in front
        let said = self
            .status_with_notice(self.status.as_deref())
            .or_else(|| notice.clone());
        let hint = match said {
            Some(said) if full => {
                // the way out stays, whatever is said
                let least = self.git.as_ref().map_or(0, |p| p.way_out().width());
                let room = usize::from(width);
                let said = crate::dialog::middle(&said, room.saturating_sub(least + 3));
                let left = room.saturating_sub(said.width() + 3);
                format!("{said} · {}", hint_for(left))
            }
            _ => hint,
        };
        (full, rect, hint)
    }
}
