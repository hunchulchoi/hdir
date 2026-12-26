//! A key that arrives as Hangul where a command key is expected (HDIR-274):
//! nothing is run or answered, a box says that the Korean input source is on.
//! Never where text is typed, and not where a letter starts a filter.
//!
//! Terminals send what the input method commits, so a jamo can come late,
//! together with the key after it (an Enter, a digit): what comes with it is
//! dropped, or the box would close before it was seen.
//!
//! A Ctrl/Alt chord with a jamo is the Latin chord, without a box.

use super::*;
use crate::ports_view::is_cursor_action;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use unicode_width::UnicodeWidthStr;

/// The box on screen: the character it names, and when the last key that
/// belongs to it came.
pub(super) struct HangulNotice {
    pub(super) ch: char,
    at: Instant,
}

fn chord(key: &KeyEvent) -> bool {
    key.modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
}

impl App {
    /// A Ctrl/Alt chord with a jamo as the Latin chord, unless the user bound
    /// the chord with the jamo.
    pub(super) fn hangul_chord(&self, key: KeyEvent) -> KeyEvent {
        match crate::hangul::as_latin(&key) {
            Some(latin) if chord(&key) && !self.hangul_is_bound(&key) => latin,
            _ => key,
        }
    }

    /// The box's say on a key, before anything else acts on it. `true` = the
    /// key is used up.
    pub(super) fn hangul_notice_key(&mut self, key: &KeyEvent) -> bool {
        if key.kind == KeyEventKind::Release {
            return false;
        }
        let typed = match key.code {
            KeyCode::Char(c) if !chord(key) && crate::hangul::is_hangul(c) => Some(c),
            _ => None,
        };
        let now = (self.mono)();
        if let Some(notice) = self.hangul_notice.as_mut() {
            if let Some(ch) = typed {
                *notice = HangulNotice { ch, at: now };
                return true;
            }
            // the commit Enter, or the rest of a paste
            let since = now.saturating_duration_since(notice.at);
            if since < self.palette_paste_gap || (self.burst && since < self.palette_settle) {
                notice.at = now;
                return true;
            }
            if key.kind == KeyEventKind::Repeat {
                return true;
            }
            let only_closes = key.modifiers.is_empty()
                && matches!(key.code, KeyCode::Esc | KeyCode::Enter | KeyCode::Char(' '));
            // no key answers a question the box covered
            let used = only_closes || self.dialog.is_some();
            self.close_hangul_notice();
            if used {
                self.held_no = Some(key.code);
            }
            return used;
        }
        match typed {
            Some(ch) if self.settings.hangul_notice && self.expects_command(key) => {
                self.hangul_notice = Some(HangulNotice { ch, at: now });
                true
            }
            _ => false,
        }
    }

    /// The box goes. A question under it starts its settle time again.
    pub(super) fn close_hangul_notice(&mut self) {
        if self.hangul_notice.take().is_none() {
            return;
        }
        let now_ms = self.mono_ms();
        let now = (self.mono)();
        let Some((dlg, action)) = self.dialog.as_mut() else {
            return;
        };
        dlg.note_key(now_ms);
        self.palette_guard_until = Some(Instant::now() + self.palette_settle);
        match action {
            PendingAction::Conflict | PendingAction::ExtractLarge if !self.ask_guard.is_zero() => {
                self.ask_ignore_until = Some(now + self.ask_guard);
            }
            PendingAction::Quit { .. } if self.quit_guard.is_some() => {
                self.quit_guard = Some(now + self.ask_guard);
            }
            _ => {}
        }
    }

    /// The configuration binds `key`, with its Hangul, where it would go.
    fn hangul_is_bound(&self, key: &KeyEvent) -> bool {
        if let KeyCode::Char(c) = key.code
            && !chord(key)
        {
            let ctx = match &self.leader {
                Some((ctx, _)) => Some(*ctx),
                None => self.leader_view(),
            };
            let menu = ctx.and_then(|ctx| self.leader_group(ctx));
            if menu.is_some() && self.settings.leader.is_leader(c) {
                return true;
            }
            if let (Some((_, nav)), Some(root)) = (&self.leader, menu)
                && nav.group(root).get(c).is_some()
            {
                return true;
            }
        }
        let bound = |c| self.settings.keymap.lookup(c, key).is_some();
        bound(self.dispatch_context().unwrap_or(Context::Panel))
            || ((self.job_list.is_some() || self.alias_view.is_some()) && bound(Context::Menu))
            || matches!(self.dialog, Some((_, PendingAction::Quit { ctx, .. })) if bound(ctx))
    }

    /// Would the Hangul of `key` be looked up as a command by whatever takes
    /// the next key? In the order `handle_key_inner` gives the keys.
    fn expects_command(&self, key: &KeyEvent) -> bool {
        if self.hangul_is_bound(key) {
            return false;
        }
        if let Some((ctx, _)) = &self.leader
            && self.leader_view() == Some(*ctx)
        {
            return true;
        }
        if self.cmdline.is_some() || self.filter_input.is_some() {
            return false;
        }
        if let Some((dlg, _)) = &self.dialog {
            return !matches!(dlg, Dialog::Input { .. });
        }
        // the job window reads its own letters as typed
        if (self.jobwin.is_open() || self.quit_block.is_open())
            && let KeyCode::Char(c) = key.code
            && super::jobwin_glue::window_letter(c).is_some()
        {
            return false;
        }
        if self.palette.is_some() {
            return false;
        }
        if self.job_list.is_some() {
            return true;
        }
        if self.server_ui.form.is_some()
            || self.cron_form.is_some()
            || self.git_write.form.is_some()
        {
            return false;
        }
        if let Some(v) = &self.alias_view {
            return v.form.is_none();
        }
        if self.props.open.is_some() {
            return true;
        }
        if let Some(tree) = &self.tree {
            return !tree.search_active();
        }
        if let Some(screen) = &self.screen {
            // the help page has a search box
            return !screen.is_modal();
        }
        if let Some(v) = &self.viewer {
            return v.input.is_none();
        }
        // the results list types no text: `handle_search_key` only looks
        // keys up (`typing_text` lists it too, for AltGr characters)
        if self.search.is_some() {
            return true;
        }
        if self.jump.is_some() || self.dir_jump.is_some() {
            return false;
        }
        if self.compare.is_some() || self.dircmp.is_some() || self.cleanup.is_some() {
            return true;
        }
        if self.rename.is_some() {
            return false;
        }
        if let Some(menu) = &self.menu {
            // the drives and servers list is narrowed by typing
            return !menu.filters_by_typing();
        }
        if self.follow_takes_keys() {
            return !self.follow.as_ref().is_some_and(|f| f.typing());
        }
        if self.du_takes_keys() {
            return true;
        }
        // the follow view's keys, not the list's letters
        if let Some(log) = self.tool_log() {
            return !log.typing();
        }
        if self.faillog_takes_keys() {
            return !self.faillog.as_ref().is_some_and(|p| p.typing());
        }
        // A pane that filters by any letter: Hangul goes on filtering unless
        // the letter on its key is a command there.
        let latin = crate::hangul::as_latin(key);
        let cursor = latin
            .is_some_and(|l| is_cursor_action(self.settings.keymap.lookup(Context::Panel, &l)));
        let refresh = latin.is_some_and(|l| l.code == KeyCode::Char('r'));
        let size = latin.is_some_and(|l| l.code == KeyCode::Char('f'));
        let leader = matches!(
            latin.map(|l| l.code),
            Some(KeyCode::Char(c)) if self.settings.leader.is_leader(c)
        );
        if self.monitor_takes_keys() {
            return self.monitor.as_ref().is_some_and(|m| match m.tab() {
                _ if m.typing_now() => false,
                crate::monitor_view::Tab::Overview => true,
                crate::monitor_view::Tab::Processes => cursor || size,
                crate::monitor_view::Tab::Ports | crate::monitor_view::Tab::Connections => {
                    refresh || cursor || size
                }
                // nothing is typed into the box of values
                crate::monitor_view::Tab::Network => {
                    m.net().box_open() || refresh || cursor || size
                }
            });
        }
        if self.docker_takes_keys() {
            let typing = self.docker.as_ref().is_some_and(DockerPane::typing);
            return !typing && (refresh || size || leader || cursor);
        }
        if self.services_takes_keys() {
            let typing = self.services.as_ref().is_some_and(ServicesPane::typing);
            return !typing && (refresh || size || leader || cursor);
        }
        // no letter starts its filter: each is a key or nothing
        if self.packages_takes_keys() {
            return !self.packages.as_ref().is_some_and(PackagesPane::typing);
        }
        !self.git_typing() && !self.shell_takes_keys()
    }

    /// The box, over everything; at the top while a question is open.
    pub(super) fn draw_hangul_notice(&self, frame: &mut Frame) {
        let Some(&HangulNotice { ch, .. }) = self.hangul_notice.as_ref() else {
            return;
        };
        let shown = crate::hangul::compatibility(ch);
        let latin = crate::hangul::latin(ch);
        let mut lines = vec![match latin {
            Some(l) => crate::tr!(
                "'{shown}' 키가 눌렸습니다 (영문 자리: {l}).",
                "Typed '{shown}' (the {l} key)."
            ),
            None => crate::tr!("'{shown}' 키가 눌렸습니다.", "Typed '{shown}'."),
        }];
        lines.push(
            crate::i18n::t(
                "영문 입력으로 바꾼 뒤 다시 누르세요.",
                "Switch to English input and press again.",
            )
            .into(),
        );
        if self.hangul_digits_work()
            && let Some(lead) = self.settings.leader.keys.first()
        {
            lines.push(crate::tr!(
                "{lead} 메뉴의 숫자 키는 한글 상태에서도 됩니다.",
                "Digits in the {lead} menu work in Korean too."
            ));
        }
        let title = format!(
            " {} ",
            crate::i18n::t("한글 입력 상태", "Korean input is on")
        );
        let hint = format!(
            " {} ",
            crate::i18n::t("Esc/Enter: 닫기", "Esc/Enter: close")
        );
        let inner = lines
            .iter()
            .map(|l| l.width() + 2)
            .chain([title.width(), hint.width()])
            .max()
            .unwrap_or(0);
        let area = frame.area();
        let width = u16::try_from(inner + 2).unwrap_or(u16::MAX);
        let height = u16::try_from(lines.len() + 2).unwrap_or(u16::MAX);
        let mut rect = crate::dialog::centered(area, width, height);
        if self.dialog.is_some() {
            // a question sits in the middle: it stays readable
            rect.y = area.y;
        }
        let base = Style::default()
            .fg(self.theme.dialog_fg)
            .bg(self.theme.dialog_bg);
        let accent = Style::default()
            .fg(self.theme.title)
            .bg(self.theme.dialog_bg);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(accent)
            .title(Span::styled(title, accent))
            .title_bottom(hint)
            .style(base);
        let text: Vec<Line> = lines.iter().map(|l| Line::raw(format!(" {l}"))).collect();
        crate::dialog::clear(frame, rect);
        frame.render_widget(Paragraph::new(text).block(block), rect);
    }

    /// Is there a `\` menu with digit entries to point to? The key types `₩`
    /// with the Korean input source on, so that has to open it.
    fn hangul_digits_work(&self) -> bool {
        if self.dialog.is_some() || !self.settings.leader.is_leader('₩') {
            return false;
        }
        let (ctx, nav) = match &self.leader {
            Some((ctx, nav)) => (Some(*ctx), Some(nav)),
            None => (self.leader_view(), None),
        };
        ctx.and_then(|ctx| self.leader_group(ctx))
            .is_some_and(|root| {
                let group = nav.map_or(root, |n| n.group(root));
                group.items.iter().any(|i| i.key.is_ascii_digit())
            })
    }
}
