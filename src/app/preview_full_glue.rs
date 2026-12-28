//! HDIR-461: `f` shows the preview on the whole screen.
//!
//! The lists are not drawn then, so no command may act on them: all but
//! those of [`stays`] leave the full view first ([`App::before_command`]).

use super::*;

/// What works on the full view without leaving it: moving (the preview
/// follows), looking closer, finding a command, and the key itself. Whatever
/// the command menu or the palette then runs is asked here again.
fn stays(action: Action) -> bool {
    use Action as A;
    matches!(
        action,
        A::PreviewFull
            | A::CursorUp
            | A::CursorDown
            | A::PageUp
            | A::PageDown
            | A::Home
            | A::End
            | A::View
            | A::Help
            | A::CommandPalette
    )
}

impl App {
    /// There is a preview to give the screen to: one that is on screen, or
    /// Quick View waiting for a wider window.
    pub(super) fn has_preview(&self) -> bool {
        // another window or pane has the screen or the keys
        if self.trash_views[self.active].is_some()
            || (self.tool_window().is_some() && self.tool_beside().is_none())
            || self.follow_takes_keys()
            || self.shell_takes_keys()
        {
            return false;
        }
        match self.mode {
            Mode::Dev => !self.active_panel().location.is_archive(),
            Mode::Classic => {
                let quick = self.quick_view
                    && self.follow.is_none()
                    && self.tool_beside().is_none()
                    && !self.shell_shown();
                quick || (self.third_wanted_width() > 0 && !self.third_remote())
            }
        }
    }

    /// The preview has the whole screen now.
    pub(super) fn preview_full_shown(&self) -> bool {
        self.preview_full && self.has_preview()
    }

    /// Why `f` does nothing: there is no preview, or (Quick View is on)
    /// something else has its place.
    pub(super) fn why_no_preview(&self) -> String {
        if self.mode == Mode::Dev {
            return crate::i18n::t(
                "압축 파일 안에서는 개발 모드의 미리보기가 없음",
                "Dev mode shows no preview inside an archive",
            )
            .into();
        }
        if self.quick_view {
            return crate::i18n::t(
                "로그·셸·도구 창이 미리보기 자리를 쓰는 중 (닫으면 보임)",
                "A log, shell or tool window has the place of the preview (close it first)",
            )
            .into();
        }
        let keys = &self.settings.keymap;
        match keys.keys_for(Context::Panel, Action::QuickView).first() {
            Some(key) => crate::tr!(
                "미리보기가 꺼져 있음 ({key}로 켬)",
                "No preview is shown ({key} turns it on)"
            ),
            None => crate::i18n::t("미리보기가 꺼져 있음", "No preview is shown").into(),
        }
    }

    /// `(3/27)`: where the cursor is among the entries (`..` is none).
    pub(super) fn place_in_list(&self) -> Option<String> {
        let panel = self.active_panel();
        let up = |e: &crate::panel::Entry| e.kind == EntryKind::Parent;
        panel.current().filter(|e| !up(e))?;
        let above = usize::from(panel.entries.first().is_some_and(up));
        let (at, of) = (panel.cursor + 1 - above, panel.entries.len() - above);
        Some(format!("({at}/{of})"))
    }

    /// What the bottom edge says when there is no message.
    pub(super) fn preview_full_hint(&self) -> String {
        let keys = self
            .settings
            .keymap
            .keys_for(Context::Panel, Action::PreviewFull);
        let mut back: Vec<String> = keys.iter().map(ToString::to_string).collect();
        back.push("Esc".into());
        let back = back.join("/");
        crate::tr!("{back}: 돌아가기", "{back}: back")
    }

    pub(super) fn toggle_preview_full(&mut self) {
        if self.preview_full {
            self.leave_preview_full();
            return;
        }
        self.preview_full = true;
        self.status = None;
        // the lists of the last picture cannot be pressed any more
        self.forget_places();
    }

    pub(super) fn leave_preview_full(&mut self) {
        if std::mem::take(&mut self.preview_full) {
            self.forget_places();
        }
    }

    /// The one place every command of the panels passes: one that could act
    /// on a list the user cannot see goes back to the screen with the lists.
    /// `None`: a command of the command menu that is no action (a sort).
    pub(super) fn before_command(&mut self, action: Option<Action>) {
        if !action.is_some_and(stays) {
            self.leave_preview_full();
        }
    }

    /// The preview went (the window became narrow, the panel went to a
    /// server): the full view does not come back with the next one.
    pub(super) fn sync_preview_full(&mut self) {
        if self.preview_full && !self.has_preview() {
            self.leave_preview_full();
        }
    }

    /// A key on the full view, before the panes beside the files are asked:
    /// their keys (Tab, the arrows) go back first too. `true`: it is used up.
    pub(super) fn preview_full_key(&mut self, key: &KeyEvent) -> bool {
        if !self.preview_full_shown() {
            return false;
        }
        let chord = key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if key.code == KeyCode::Esc && !chord {
            self.leave_preview_full();
            // (held on, it would stop a job)
            self.held_no = Some(key.code);
            return true;
        }
        if let Some(action) = self.settings.keymap.lookup(Context::Panel, key) {
            self.before_command(Some(action));
        }
        false
    }

    /// The Hangul of `key` stands where `f` is, and there is nothing for `f`
    /// to show: the box about the Korean input has nothing to tell.
    pub(super) fn idle_preview_key(&self, key: &KeyEvent) -> bool {
        let KeyCode::Char(c) = key.code else {
            return false;
        };
        let Some(latin) = crate::hangul::latin(c) else {
            return false;
        };
        let latin = KeyEvent::new(KeyCode::Char(latin), key.modifiers);
        self.settings.keymap.lookup(Context::Panel, &latin) == Some(Action::PreviewFull)
            && self.dispatch_context() == Some(Context::Panel)
            && self.leader.is_none()
            && !self.over_the_files()
            && !self.has_preview()
    }
}
