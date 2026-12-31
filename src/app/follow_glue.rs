//! Following a log beside the files.

use super::*;

impl App {
    /// Full screen: asked for, or the window is too narrow for two halves
    /// (then the panels show while the command line or the quick filter,
    /// which have the keys, are open).
    pub(super) fn follow_full(&self) -> bool {
        self.follow
            .as_ref()
            .is_some_and(|f| f.full || (self.no_side() && !self.follow_makes_way()))
    }

    /// A narrow window shows the panels, not the pane, while an input line
    /// below them is open.
    pub(super) fn follow_makes_way(&self) -> bool {
        self.cmdline.is_some() || self.filter_input.is_some()
    }

    /// The pane has the keys: full screen, or the focus is on it.
    pub(super) fn follow_takes_keys(&self) -> bool {
        self.follow.is_some()
            && (self.follow_full() || self.follow.as_ref().is_some_and(|f| f.focused))
    }

    /// The file under the cursor, with the server it is on, or why it cannot
    /// be followed.
    pub(super) fn follow_target(
        &self,
    ) -> Result<(Option<Arc<RemoteSession>>, PathBuf), &'static str> {
        let loc = &self.active_panel().location;
        if self.trash_views[self.active].is_some() {
            Err(crate::i18n::t(
                "휴지통에서는 로그를 따라갈 수 없음",
                "Cannot follow a log in the trash view",
            ))
        } else if loc.is_archive() {
            Err(crate::i18n::t(
                "압축 파일 안의 파일은 따라갈 수 없음",
                "Cannot follow a file inside an archive",
            ))
        } else {
            let session = loc.session().cloned();
            if session.as_ref().is_some_and(|s| s.is_sftp()) {
                return Err(crate::session::no_sh_msg());
            }
            self.current_file()
                .map(|p| (session, p))
                .ok_or(crate::i18n::t(
                    "따라갈 파일을 고르세요 (폴더는 안 됨)",
                    "Choose a file to follow (not a folder)",
                ))
        }
    }

    /// Shift+F3 / Alt+V: follow the cursor file. Another file switches the
    /// pane to it; the same file, or no file to follow here, closes it.
    pub(super) fn toggle_follow(&mut self) {
        let here = self.follow_target();
        // by name alone: asking the disk could block the screen
        let open = self.follow.as_mut();
        match here {
            Ok((session, path)) => {
                self.status = None;
                match open {
                    Some(f) if f.same_file(session.as_ref(), &path) => {
                        // the panel's session, should it be a newer one
                        f.session = session;
                        // the same file closes it, unless the follow had
                        // ended: then the key starts it again
                        if f.can_reopen() {
                            if let Err(why) = f.reopen() {
                                self.status = Some(why.into());
                            }
                        } else {
                            self.close_follow();
                        }
                    }
                    // too many stopped local workers still hang (a mount that
                    // does not answer): another would only add to them
                    _ if session.is_none()
                        && let Some(why) = crate::follow_src::local_blocked() =>
                    {
                        self.status = Some(why.into());
                    }
                    // the old pane's worker stops as it is dropped
                    _ => {
                        self.close_tools();
                        self.follow = Some(FollowPane::open_on(session, path));
                    }
                }
            }
            Err(why) if open.is_none() => self.status = Some(why.into()),
            // nothing here to switch to
            Err(_) => self.close_follow(),
        }
    }

    /// Is the file under the cursor the one that is followed, so that the key
    /// closes the pane?
    pub(super) fn follows_this_file(&self) -> bool {
        self.follow.as_ref().is_some_and(|f| {
            let here = self.follow_target();
            !f.can_reopen() && here.is_ok_and(|(s, path)| f.same_file(s.as_ref(), &path))
        })
    }

    fn close_follow(&mut self) {
        self.follow = None;
    }

    /// While the focus is on the file panel and the pane is beside it: Tab,
    /// and the arrow towards the pane, move the focus to the pane.
    pub(super) fn follow_focus_key(&mut self, key: &KeyEvent) -> bool {
        if self.follow.as_ref().is_none_or(|f| f.focused) || self.tool_window().is_some() {
            return false;
        }
        let ctx = self.files_context();
        // the pane names it as its close key: it is not hdir's while a log is
        // beside the files
        if follow_view::closes_from_files(&self.settings.keymap, ctx, Context::Follow, key) {
            self.close_follow();
            self.closed_from_files(key);
            return true;
        }
        let towards = self.towards_side(ctx, key);
        if towards && let Some(f) = self.follow.as_mut() {
            f.focused = true;
        }
        towards
    }

    /// The table of the active panel's keys.
    pub(super) fn files_context(&self) -> Context {
        if self.trash_views[self.active].is_some() {
            Context::Trash
        } else {
            Context::Panel
        }
    }

    /// Does `key` go from the files to what stands beside them?
    pub(super) fn towards_side(&self, ctx: Context, key: &KeyEvent) -> bool {
        match self.settings.keymap.lookup(ctx, key) {
            Some(Action::SwitchPanel) => true,
            Some(Action::FocusRight) => self.active == 0,
            Some(Action::FocusLeft) => self.active == 1,
            _ => false,
        }
    }

    /// `key` closed the pane beside the files: held, it must not go on to
    /// quit hdir.
    pub(super) fn closed_from_files(&mut self, key: &KeyEvent) {
        self.held_no = Some(key.code);
        if !self.ask_guard.is_zero() {
            self.side_closer = Some(HeldAnswer {
                code: key.code,
                last: (self.mono)(),
                repeating: false,
            });
        }
    }

    /// The hint of a pane beside the files while they have the keys.
    pub(super) fn side_hint(&self, inside: Context, to: &str, width: usize) -> String {
        match self.leader_view() {
            Some(ctx @ (Context::Panel | Context::Trash)) if self.leader.is_none() => {
                follow_view::hint_from_files(&self.settings.keymap, ctx, inside, to, width)
            }
            // an input line or a question has the keys: `q` is its own
            _ => String::new(),
        }
    }

    pub(super) fn handle_follow_key(&mut self, key: KeyEvent) {
        let Some(pane) = self.follow.as_mut() else {
            return;
        };
        match pane.key(key, &self.settings.keymap) {
            follow_view::Outcome::Close => self.close_follow(),
            follow_view::Outcome::Unfocus => {
                pane.focused = false;
                pane.full = false;
            }
            follow_view::Outcome::None => {}
        }
    }
}
