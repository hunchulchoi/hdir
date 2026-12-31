//! Getting a repository from an address in the Git pane (HDIR-555): the two
//! questions before it, and where the user finds the new folder. The work is
//! `git_clone`'s.

use super::*;
use crate::git_clone::{self, Cloned, Wanted};
use crate::git_commit::Place;
use crate::git_do::Order;
use crate::i18n::t;

/// How much of a folder's path the questions show.
const FOLDER: usize = 40;

/// What came of it.
pub(super) fn cloned(done: &Cloned) -> String {
    let name = done.path.file_name().unwrap_or_default().to_string_lossy();
    let mut text = crate::tr!("clone함: {name}", "Cloned: {name}");
    if done.submodules {
        text += t(
            " · 하위 저장소는 받지 않음 (git submodule update --init)",
            " · without its submodules (git submodule update --init)",
        );
    }
    if done.login {
        text += t(
            " · 주소에 있던 로그인 정보가 .git/config에 저장됨",
            " · the login of the address is kept in .git/config",
        );
    }
    text
}

impl App {
    /// Why no repository can be put into the active panel's folder: git runs
    /// on this computer, and a list or an archive takes no new folder.
    pub(super) fn why_no_clone(&self) -> Option<String> {
        let here = self.trash_views[self.active].is_none()
            && matches!(self.active_panel().location, Location::Local);
        (!here).then(|| {
            t(
                "clone은 패널이 이 컴퓨터의 폴더에 있을 때만 됨",
                "Cloning needs a panel that is in a folder of this computer",
            )
            .into()
        })
    }

    /// `n`: a repository from an address, into the active panel's folder.
    pub(super) fn ask_git_clone(&mut self) {
        if let Some(why) = self.why_no_clone() {
            self.status = Some(why);
            return;
        }
        let into = self.active_panel().cwd.clone();
        self.status = None;
        self.ask_clone_address(into, "");
    }

    fn ask_clone_address(&mut self, into: PathBuf, typed: &str) {
        let folder = crate::dialog::middle(&into.to_string_lossy(), FOLDER);
        let dialog = Dialog::input(
            "git clone",
            &crate::tr!(
                "저장소 주소 (받을 곳: {folder}):",
                "Address of the repository (into {folder}):"
            ),
            typed,
        );
        self.dialog = Some((dialog, PendingAction::GitCloneFrom { into }));
    }

    fn ask_clone_name(&mut self, address: String, into: PathBuf, name: &str) {
        let folder = crate::dialog::middle(&into.to_string_lossy(), FOLDER);
        let top = self.git.as_ref().and_then(GitPane::top);
        let prompt = match top.is_some_and(|top| into.starts_with(top)) {
            true => crate::tr!(
                "새 폴더 이름 (이미 저장소 안인 {folder}에 만듦):",
                "Name of the new folder (in {folder}, inside a repository already):"
            ),
            false => crate::tr!(
                "새 폴더 이름 ({folder}에 만듦):",
                "Name of the new folder (in {folder}):"
            ),
        };
        let dialog = Dialog::input("git clone", &prompt, name);
        self.dialog = Some((dialog, PendingAction::GitCloneTo { address, into }));
    }

    /// The first answer. What is no address can be mended.
    pub(super) fn clone_from(&mut self, typed: String, into: PathBuf) {
        match git_clone::address(&typed) {
            Ok(address) => {
                let name = git_clone::name_of(&address);
                self.status = None;
                self.ask_clone_name(address, into, &name);
            }
            Err(why) => {
                self.ask_clone_address(into, &typed);
                self.status = Some(crate::compare_view::sanitize(&why));
            }
        }
    }

    /// The second answer. (Not a line's end that came with a pasted address.)
    pub(super) fn clone_to(&mut self, address: String, into: PathBuf, name: String) {
        if self.pasted_key_refused() {
            self.ask_clone_name(address, into, &name);
            return;
        }
        if let Err(e) = crate::fs_ops::validate_name(&name) {
            self.ask_clone_name(address, into, &name);
            self.status = Some(e.to_string());
            return;
        }
        self.start_git_write(Order::clone_of(Wanted {
            address,
            into,
            name,
            // (only a login needs the terminal, and git says so)
            place: Place::NoTerminal,
        }));
    }

    /// The new folder in the panels, and in the pane when that had nothing to
    /// show. The cursor goes there while the user is still in the pane.
    pub(super) fn show_cloned(&mut self, into: &Path, done: &Cloned) {
        let panel = self.active_panel();
        let stands = self.git_takes_keys()
            && self.why_no_clone().is_none()
            && crate::platform::same_dir(&panel.cwd, into);
        let name = done.path.file_name().filter(|_| stands);
        self.reload_after_op(self.active, name.map(OsStr::to_os_string));
        self.reload_after_op(1 - self.active, None);
        let Some(pane) = self.git.as_mut() else {
            return;
        };
        if !pane.has_no_repository() {
            pane.reload();
            return;
        }
        let reader = self
            .git_reader
            .get_or_insert_with(|| Arc::new(crate::git_run::Reader::system()));
        let folder = self.config_dir.clone();
        let mut new = GitPane::open(Arc::clone(reader), done.path.clone(), folder);
        new.full = pane.full;
        *pane = new;
    }
}
