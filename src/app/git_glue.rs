//! The Git pane in the app (HDIR-329): opening it for the active panel's
//! folder, the keys it takes, the question before a repository with unknown
//! settings is opened, and going to a file. The pane is `git_view`, reading
//! the repository `git_run`.

use super::docker_glue::no_docker_by_env;
use super::*;
use crate::git_run::{Reader, Refused};
use crate::git_view::Outcome;
use crate::i18n::t;
use crate::toolwin::Kind;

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
    /// Keys go into the pane's filter.
    pub(super) fn git_typing(&self) -> bool {
        self.git_takes_keys() && self.git.as_ref().is_some_and(GitPane::typing)
    }

    /// The Git window, on the repository of the active panel's folder; see
    /// [`App::tool_toggles`] for when it is open already.
    pub(super) fn toggle_git(&mut self) {
        if self.tool_toggles(Kind::Git) {
            return;
        }
        let panel = &self.panels[self.active];
        let dir = panel.cwd.clone();
        let reader = self
            .git_reader
            .get_or_insert_with(|| Arc::new(Reader::system()));
        let pane = GitPane::open(Arc::clone(reader), dir, self.config_dir.clone());
        self.status = None;
        self.close_tools();
        self.git = Some(pane);
        self.tool_opened(Kind::Git);
    }

    /// Something may have changed the repository: a program that had the
    /// terminal.
    pub(super) fn reload_git(&mut self) {
        if let Some(pane) = self.git.as_mut() {
            pane.reload();
        }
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
        let pasted = self.key_is_pasted();
        let Some(pane) = self.git.as_mut() else {
            return;
        };
        // what an earlier key was told is about another file, or another read
        self.status = None;
        let out = pane.key(key, &self.settings.keymap);
        pane.asked_by = Some(key.code);
        pane.asked_by_paste = pasted;
        self.git_outcome(out);
        self.guard_new_question(key.code);
    }

    /// An entry of the pane's leader menu: its action, or its F key.
    pub(super) fn git_command(&mut self, cmd: crate::leader::Cmd) {
        use crate::leader::Cmd;
        let pasted = self.key_is_pasted();
        let Some(pane) = self.git.as_mut() else {
            return;
        };
        pane.asked_by = None;
        pane.asked_by_paste = pasted;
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
            Outcome::Close => self.tool_closes(Kind::Git),
            Outcome::Notice(msg) => self.status = Some(crate::compare_view::sanitize(&msg)),
            Outcome::Diff(view) => {
                self.status = None;
                self.compare = Some(*view);
            }
            Outcome::GoTo(path) => {
                if self.tool_beside() == Some(Kind::Git) {
                    self.leave_tool();
                } else {
                    // it covers the panel it goes to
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
            Outcome::Write(_) if self.pasted_key_refused() => {}
            Outcome::Write(order) => self.start_git_write(*order),
            Outcome::AskClone if self.pasted_key_refused() => {}
            Outcome::AskClone => self.ask_git_clone(),
            Outcome::AskBranch(from) => self.ask_git_branch(&from),
            Outcome::AskStash(new) => self.ask_git_stash(new),
            Outcome::AskDrop(stash) => self.ask_git_drop(*stash),
            Outcome::AskStop => self.ask_git_stop(),
            Outcome::AskTalk => self.ask_git_talk(),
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
        )
        .reflow();
        self.status = None;
        self.dialog = Some((dialog, PendingAction::GitTrust(Box::new((own, seal)))));
    }

    /// Take what the worker sent; true when something changed.
    pub(super) fn tick_git(&mut self) -> bool {
        let Some(pane) = self.git.as_mut() else {
            return false;
        };
        let changed = pane.tick();
        let (asked_by, pasted) = (pane.asked_by, pane.asked_by_paste);
        // it was for the pane as it was: not over a window opened since, nor
        // with the keys elsewhere
        if self.windows_in_the_way() != 0 || self.leader.is_some() || !self.git_takes_keys() {
            return changed | self.git.as_mut().is_some_and(GitPane::drop_late);
        }
        if let Some(out) = self.git.as_mut().and_then(GitPane::take_late) {
            if pasted && matches!(out, Outcome::Edit(_)) {
                self.status = Some(pasted_glue::came_together());
                return true;
            }
            self.git_outcome(out);
            self.guard_new_question(asked_by.unwrap_or(KeyCode::Null));
        }
        changed
    }
}
