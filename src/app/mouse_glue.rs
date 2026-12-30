//! What a press or a turn of the mouse does (docs/mouse.md), in the window
//! version and, through [`crate::term_mouse`], in a terminal.

use super::*;
use crate::dragout::{self, Decision, Grabbed, Left, Source};
use crate::select::Selection;
use crate::spots::{Spot, Spots};
use ratatui::crossterm::event::MouseButton;
use ratatui::layout::{Position, Rect};

/// Two presses within this are one double click.
const TWICE: Duration = Duration::from_millis(400);

#[derive(Default)]
pub(super) struct Mouse {
    /// Of the last picture.
    pub(super) spots: Spots,
    /// A cursor has moved since that picture.
    pub(super) moved: bool,
    /// The last press, unless it was the second of two.
    pressed: Option<Pressed>,
    /// Where the left button went down: moving on chooses text.
    held: Option<Held>,
    chosen: Option<Selection>,
    /// The entry the left button went down on, for a drag out of the window.
    grab: Option<(usize, OsString)>,
    /// That dragging out is not supported here was said once.
    told_not_here: bool,
    /// On or off for this run, whatever the settings say.
    here: Option<bool>,
    /// The button was let go in a terminal: what was chosen is copied, once
    /// a picture has shown it.
    let_go: bool,
    /// What was shown as chosen in a terminal with the button down, where
    /// something else has come to stand since: it is still what is meant.
    gone: Option<String>,
}

struct Held {
    /// What that cell was part of.
    place: Rect,
    from: Position,
    /// Where the pointer has come to since the last picture.
    to: Option<Position>,
}

/// What was pressed, and when.
struct Pressed {
    at: Instant,
    on: On,
}

#[derive(PartialEq)]
enum On {
    /// An entry of a panel.
    Entry(usize, OsString),
    /// A row of the list of another window, by its place on the screen.
    Row(u16),
    /// A row of the boxes of the directory tree.
    Pick(usize),
}

impl Pressed {
    /// Is a press on `on`, `now`, the second of two?
    fn twice(&self, on: &On, now: Instant) -> bool {
        self.on == *on && now.saturating_duration_since(self.at) <= TWICE
    }
}

impl App {
    /// Returns true when the screen changes.
    pub(super) fn mouse(&mut self, event: MouseEvent) -> bool {
        let before = self.mouse.pressed.take();
        if matches!(event.kind, MouseEventKind::Down(_)) {
            self.mouse.grab = None;
            if self.splash.take().is_some() {
                return true;
            }
            if self.hangul_notice.is_some() && !self.fail_box_visible() {
                self.close_hangul_notice();
                return true;
            }
        }
        if self.press_leaves_context_menu(&event) {
            return true;
        }
        if let Some(down) = turn_of(event.kind)
            && !self.fail_box_visible()
            && let Some((dialog, _)) = &mut self.dialog
            && dialog.scroll_by(if down { 3 } else { -3 })
        {
            return true;
        }
        let left = event.kind == MouseEventKind::Down(MouseButton::Left);
        let now = (self.mono)();
        if self.tool_window() == Some(crate::toolwin::Kind::Wiki)
            && !self.over_the_files()
            && self
                .wiki_win
                .as_ref()
                .is_some_and(|p| p.contains(event.column, event.row))
        {
            if let Some(down) = turn_of(event.kind) {
                self.handle_wiki_scroll(if down { 3 } else { -3 });
                return true;
            }
            if left {
                self.handle_wiki_click(event.column, event.row);
                return true;
            }
        }
        if self.mouse.spots.beside(event.column, event.row) {
            return self.mouse_beside(&event, before);
        }
        let turns = turn_of(event.kind);
        let settled = || self.mouse.spots.settled(event.column, event.row, now);
        let (side, index) = match self.mouse.spots.at(event.column, event.row) {
            Some((Spot::Rows { side, first }, row)) => (*side, Some(first + row)),
            Some((Spot::Side(side), _)) => (*side, None),
            Some((&Spot::Line { steps }, _)) if left => {
                return self.press_line(steps, &event, before);
            }
            Some((&Spot::Pick(row), _)) if left || turns.is_some() => {
                return self.pick_row(row, &event, before);
            }
            Some((Spot::Line { .. } | Spot::Turns | Spot::Item { .. }, _)) if turns.is_some() => {
                return turns.is_some_and(|down| self.turn(down));
            }
            Some((Spot::Bar(text), _)) if left && self.files_take_presses() => {
                // (after a tapped Ctrl or Alt the bar shows what goes with it)
                let held = event.modifiers | self.hints.bar_mods();
                let Some(key) = crate::key_hints::bar_key(text, held) else {
                    return false;
                };
                self.back_to_files();
                self.press_key(key);
                return true;
            }
            Some((Spot::Load, _)) if left && self.files_take_presses() => {
                self.back_to_files();
                // (the load is this computer's, also beside a server's panel)
                self.toggle_monitor_of(None);
                return true;
            }
            // (another window may have come since the picture was drawn)
            Some((&Spot::Key { code, of }, _)) if left && settled() => {
                let there = if self.fail_box_visible() {
                    self.fail_box.id() == Some(of)
                } else if let Some((dialog, _)) = &self.dialog {
                    dialog.id() == of
                } else if let Some(screen) = &self.screen {
                    screen.id() == of
                } else {
                    self.leader.is_some()
                };
                if there {
                    self.press_key(KeyEvent::from(code));
                }
                return there;
            }
            Some((Spot::Button { .. }, _)) => {
                let Some((index, of)) = self.button_pressed(&event) else {
                    return false;
                };
                let before = (self.dialog.as_mut()).and_then(|(d, _)| d.choose(index, of));
                let Some(before) = before else {
                    return false;
                };
                // (Enter is a part of the text there)
                let closes = self.theme_paste_is_open();
                self.press_key(KeyEvent::from(match closes {
                    true => KeyCode::Esc,
                    false => KeyCode::Enter,
                }));
                match &mut self.dialog {
                    // passed over: none of its buttons stays chosen for Enter
                    Some((
                        dialog,
                        PendingAction::NewVersion(_)
                        | PendingAction::OfflineMode(_)
                        | PendingAction::News(_)
                        | PendingAction::Space(_),
                    )) => {
                        dialog.choose(before, of);
                    }
                    Some((dialog, _)) => dialog.refused(before, of),
                    None => {}
                }
                return true;
            }
            Some((&Spot::Item { index, .. }, _)) if left && self.job_list.is_some() => {
                let steps = index as i32 - self.list_row() as i32;
                return self.press_line(steps, &event, before);
            }
            Some((&Spot::Item { index, of }, _)) if left && settled() => {
                let open = self.menu.as_mut().map(|m| &mut m.menu);
                let Some(menu) = open.filter(|m| crate::spots::name_of(&m.title) == of) else {
                    return false;
                };
                menu.cursor = index;
                self.press_key(KeyEvent::from(KeyCode::Enter));
                // (no Enter is held that could answer what comes up)
                self.palette_guard_until = None;
                return true;
            }
            _ => return false,
        };
        if !self.files_take_presses() {
            return false;
        }
        let selects = match event.kind {
            MouseEventKind::ScrollUp => return index.is_some() && self.roll(side, false),
            MouseEventKind::ScrollDown => return index.is_some() && self.roll(side, true),
            MouseEventKind::Down(MouseButton::Left) => {
                event.modifiers.contains(KeyModifiers::CONTROL)
            }
            MouseEventKind::Down(MouseButton::Right) => false,
            _ => return false,
        };
        self.back_to_files();
        self.focus_panel(side);
        let entry = index.and_then(|index| Some((index, self.entry_id(side, index)?)));
        if event.kind == MouseEventKind::Down(MouseButton::Right) {
            let entry = entry.map(|(index, entry)| {
                *self.list_place(side).0 = index;
                entry
            });
            self.press_context_menu(entry, (event.column, event.row));
        } else if let Some((index, entry)) = entry {
            *self.list_place(side).0 = index;
            self.status = None;
            if selects {
                self.select_pressed(side, entry);
            } else {
                let on = On::Entry(side, entry.clone());
                if before.is_some_and(|b| b.twice(&on, now)) {
                    self.handle_key(KeyEvent::from(KeyCode::Enter));
                    return true;
                }
                self.mouse.pressed = Some(Pressed { at: now, on });
                self.mouse.grab = Some((side, entry));
            }
        }
        // as after a key
        self.sync_filter();
        self.sync_leader();
        true
    }

    /// What was pressed is `key`. The picture is of the time before it: what
    /// comes now is new, also where it looks the same.
    fn press_key(&mut self, key: KeyEvent) {
        self.forget_places();
        self.handle_key(key);
    }

    /// Nothing can be pressed until the next picture, and then all of it is new.
    pub(super) fn forget_places(&mut self) {
        self.mouse.spots = Spots::default();
    }

    /// The button of a question that was pressed, and which question's.
    pub(super) fn button_pressed(&self, event: &MouseEvent) -> Option<(usize, u64)> {
        let (col, row) = (event.column, event.row);
        let left = event.kind == MouseEventKind::Down(MouseButton::Left);
        match self.mouse.spots.at(col, row) {
            Some((&Spot::Button { index, of }, _))
                if left && self.mouse.spots.settled(col, row, (self.mono)()) =>
            {
                Some((index, of))
            }
            _ => None,
        }
    }

    /// The row of a list, `steps` arrows down from its cursor: the cursor goes
    /// there, and the second of two presses is Enter.
    fn press_line(&mut self, steps: i32, event: &MouseEvent, before: Option<Pressed>) -> bool {
        let now = (self.mono)();
        // (in the search of the tree the arrows go from match to match)
        let searching = self.tree.as_ref().is_some_and(|t| t.search_active());
        if searching || self.boxes_came() || !self.mouse.spots.settled(event.column, event.row, now)
        {
            return false;
        }
        let on = On::Row(event.row);
        let twice = before.is_some_and(|b| b.twice(&on, now));
        // (not drawn since the cursor moved: it is on this row, or nobody
        // knows how far away)
        let steps = match (self.mouse.moved, twice) {
            (false, _) => steps,
            (true, true) => 0,
            (true, false) => return false,
        };
        let Some(key) = self.arrow_key(steps > 0) else {
            return false;
        };
        if steps == 0 && twice {
            // (there Enter does not open the row: it copies or deletes)
            let other = self.dircmp.is_some() || self.cleanup.is_some();
            if !other && self.job_list.is_none() {
                self.press_key(KeyEvent::from(KeyCode::Enter));
            }
            return true;
        }
        for _ in 0..steps.unsigned_abs() {
            self.handle_key(key);
        }
        self.mouse.moved = true;
        self.mouse.pressed = Some(Pressed { at: now, on });
        true
    }

    /// The window of a job, or why hdir does not quit, is there: it has the
    /// keys, also when it is not drawn yet.
    fn boxes_came(&self) -> bool {
        self.jobwin.is_open() || self.quit_block.is_open()
    }

    /// A row of the directory tree or of the boxes beside it: the cursor goes
    /// there, and the second of two presses is Enter. The wheel turns the box
    /// it is over.
    fn pick_row(&mut self, row: usize, event: &MouseEvent, before: Option<Pressed>) -> bool {
        let now = (self.mono)();
        let turns = turn_of(event.kind);
        let settled = self.mouse.spots.settled(event.column, event.row, now);
        if self.help_has_keys() {
            let Some(page) = self.screen.as_mut() else {
                return false;
            };
            // (the wheel over the list goes from topic to topic)
            return match turns {
                Some(down) => page.next_topic(down),
                None => settled && page.pick_topic(row),
            };
        }
        let free = self.dispatch_context() == Some(Context::Tree)
            && self.leader.is_none()
            && !self.fail_box_visible()
            && !self.boxes_came();
        let Some(tree) = self.tree.as_mut().filter(|_| free) else {
            return false;
        };
        // (in a search the arrows go from match to match)
        let searching = tree.search_active();
        if let Some(down) = turns {
            if !searching {
                tree.enter_part(tree.part_of(row));
            }
            return self.turn(down);
        }
        if searching || !settled || !tree.pick(row) {
            return false;
        }
        let on_place = tree.part() != crate::tree::Part::Tree;
        self.tree_note = None;
        let on = On::Pick(row);
        if before.is_some_and(|b| b.twice(&on, now)) {
            self.press_key(KeyEvent::from(KeyCode::Enter));
        } else {
            self.mouse.pressed = Some(Pressed { at: now, on });
            if on_place {
                self.schedule_tree_sync();
            } else {
                self.finish_tree_sync_into_tree();
            }
        }
        true
    }

    /// The help box is what the keys go to.
    fn help_has_keys(&self) -> bool {
        self.screen.as_ref().is_some_and(TextScreen::is_modal)
            && self.dispatch_context() == Some(Context::Viewer)
            && self.leader.is_none()
            && !self.fail_box_visible()
            && !self.boxes_came()
    }

    /// One row of the wheel, where the arrows turn what has the keys.
    fn turn(&mut self, down: bool) -> bool {
        // (there the arrows may be in the list beside the table)
        if self.help_has_keys()
            && let Some(page) = self.screen.as_mut()
        {
            return page.roll(down);
        }
        let Some(key) = self.arrow_key(down) else {
            return false;
        };
        self.handle_key(key);
        self.mouse.moved = true;
        true
    }

    /// The key that moves up or down in the window that has the keys. `None`:
    /// there is no such key, or something is being typed there.
    fn arrow_key(&self, down: bool) -> Option<KeyEvent> {
        let plain = match down {
            true => KeyEvent::from(KeyCode::Down),
            false => KeyEvent::from(KeyCode::Up),
        };
        if self.fail_box_visible() {
            return Some(plain);
        }
        let typed = self.leader.is_some()
            || self.dialog.is_some()
            || self.cmdline.is_some()
            || self.filter_input.is_some()
            || self.pane_typing()
            || self.viewer.as_ref().is_some_and(Viewer::typing)
            || (self.follow_takes_keys() && self.follow.as_ref().is_some_and(|f| f.typing()));
        if typed {
            return None;
        }
        let ctx = match self.dispatch_context() {
            Some(ctx) => ctx,
            None if self.tool_log().is_some() => Context::Follow,
            // (the tool windows read the panel's table, the others none)
            None if !self.over_the_files() && self.tool_window().is_some() => Context::Panel,
            None => return Some(plain),
        };
        self.key_of(ctx, down)
    }

    /// The arrow, or the key that does its work in `ctx`.
    fn key_of(&self, ctx: Context, down: bool) -> Option<KeyEvent> {
        let (action, arrow) = match down {
            true => (Action::CursorDown, KeyCode::Down),
            false => (Action::CursorUp, KeyCode::Up),
        };
        let keys = self.settings.keymap.keys_for(ctx, action);
        let arrow = keys.iter().find(|k| k.code == arrow && k.mods.is_empty());
        let key = arrow.or(keys.first())?;
        Some(KeyEvent::new(key.code, key.mods))
    }

    /// On the log, the tool window or the shell beside the files. A press brings
    /// the keys there; the wheel turns it wherever they are.
    fn mouse_beside(&mut self, event: &MouseEvent, before: Option<Pressed>) -> bool {
        if !self.files_take_presses() {
            return false;
        }
        let turns = turn_of(event.kind);
        let left = event.kind == MouseEventKind::Down(MouseButton::Left);
        if turns.is_none() && !left {
            return false;
        }
        if let Some(kind) = self.tool_beside() {
            if kind == crate::toolwin::Kind::Wiki {
                if let Some(down) = turns {
                    self.handle_wiki_scroll(if down { 3 } else { -3 });
                    return true;
                }
                self.tool_away = false;
                self.handle_wiki_click(event.column, event.row);
                return true;
            }
            let spot = self.mouse.spots.at(event.column, event.row);
            let line = match spot {
                Some((&Spot::Line { steps }, _)) => Some(steps),
                _ => None,
            };
            let log = self.open_tool_log().is_some();
            if let Some(down) = turns {
                let ctx = if log { Context::Follow } else { Context::Panel };
                let key = self.key_of(ctx, down);
                let list = line.is_some() || log || self.open_tool_details();
                let Some(key) = key.filter(|_| list && !self.tool_typing(kind)) else {
                    return false;
                };
                self.handle_tool_key(kind, key);
                self.mouse.moved = true;
                return true;
            }
            self.tool_away = false;
            if let Some(steps) = line {
                self.press_line(steps, event, before);
            }
        } else if let Some(log) = self.follow.as_mut() {
            let Some(down) = turns else {
                log.focused = true;
                return true;
            };
            let typing = log.typing();
            let Some(key) = self.key_of(Context::Follow, down).filter(|_| !typing) else {
                return false;
            };
            self.handle_follow_key(key);
        } else if let Some(down) = turns {
            return self.shell_turns(down);
        } else {
            self.focus_shell();
        }
        true
    }

    /// The keys go to the files, from what is beside them.
    fn back_to_files(&mut self) {
        if let Some(log) = self.follow.as_mut() {
            log.focused = false;
        }
        if self.tool_beside().is_some() {
            self.leave_tool();
        }
        if self.shell_takes_keys() {
            self.leave_shell();
        }
    }

    /// The pointer left the window with the left button down. `supported`:
    /// this system can drag files out.
    pub fn drag_left_window(&mut self, supported: bool) -> Left {
        let Some((side, entry)) = self.mouse.grab.take() else {
            return Left::Nothing;
        };
        if !self.files_take_presses() {
            return Left::Nothing;
        }
        let (source, grabbed, selection) = self.grabbed(side, entry);
        match dragout::decide(true, supported, source, grabbed.as_ref(), &selection) {
            Decision::Nothing => Left::Nothing,
            Decision::NotHere if self.mouse.told_not_here => Left::Nothing,
            Decision::NotHere => {
                self.mouse.told_not_here = true;
                self.status = Some(
                    crate::i18n::t(
                        "창 밖으로 끌어내기는 이 운영체제에서 아직 지원하지 않습니다",
                        "Dragging files out of the window is not supported on this system yet",
                    )
                    .into(),
                );
                Left::Said
            }
            Decision::Refused(_) => {
                self.status = Some(
                    crate::i18n::t(
                        "여기 있는 항목은 창 밖으로 끌어낼 수 없습니다 (로컬 폴더만)",
                        "These cannot be dragged out (local folders only)",
                    )
                    .into(),
                );
                Left::Said
            }
            Decision::Files(names) => {
                let panel = &self.panels[side];
                let paths: Vec<PathBuf> = names.iter().map(|n| panel.path_of(n)).collect();
                // the system reads each name here, on this thread, and the
                // other program must get exactly these
                let plain = |p: &Path| {
                    crate::platform::misread(p).and_then(|()| crate::platform::plain_only(p))
                };
                let far = crate::platform::on_another_computer;
                if let Some(why) = dragout::refusal(&paths, far, plain) {
                    self.status = Some(why);
                    return Left::Said;
                }
                // the drag is no choice of text any more
                self.mouse.held = None;
                self.mouse.chosen = None;
                Left::Drag(paths)
            }
        }
    }

    /// The panel, the row and the selection a drag from `side` is about.
    fn grabbed(&self, side: usize, entry: OsString) -> (Source, Option<Grabbed>, Vec<OsString>) {
        if let Some(view) = &self.trash_views[side] {
            let grabbed = Grabbed {
                selected: view.selected.contains(&entry),
                name: entry,
                parent: false,
            };
            return (Source::Trash, Some(grabbed), Vec::new());
        }
        let panel = &self.panels[side];
        let source = self.source_of(side);
        let grabbed = (panel.entries.iter())
            .find(|e| e.os_name == entry)
            .map(|e| Grabbed {
                parent: e.kind == EntryKind::Parent,
                selected: panel.selected.contains(&entry),
                name: entry.clone(),
            });
        let selection = (panel.entries.iter())
            .filter(|e| panel.selected.contains(&e.os_name))
            .map(|e| e.os_name.clone())
            .collect();
        (source, grabbed, selection)
    }

    /// The text chosen by dragging, as it is on the screen.
    pub fn chosen_text(&self) -> Option<&str> {
        self.mouse.chosen.as_ref()?.text()
    }

    /// The window's copy key. `false`: nothing is chosen, it is a key.
    pub fn copy_chosen(&mut self) -> bool {
        let Some(text) = self.chosen_text().map(str::to_string) else {
            return false;
        };
        self.copy_what_was_chosen(&text);
        true
    }

    fn copy_what_was_chosen(&mut self, text: &str) {
        let n = text.lines().count();
        let done = crate::tr!("글자를 복사함 ({n}줄)", "Text copied ({n} lines)");
        self.copy_raw_text(text, done);
    }

    /// The terminal is to tell of its mouse. (Not while something is to be
    /// pasted: its right button does that.)
    pub fn wants_mouse(&self) -> bool {
        self.mouse_is_on() && !self.theme_paste_is_open()
    }

    pub(super) fn mouse_is_on(&self) -> bool {
        self.mouse.here.unwrap_or(self.settings.mouse)
    }

    /// The mouse on or off, for this run.
    pub(super) fn toggle_mouse(&mut self) {
        let on = !self.mouse_is_on();
        self.mouse.here = Some(on);
        let t = crate::i18n::t;
        let key = crate::term_mouse::own_key(&crate::term::TermEnv::from_env());
        self.status = Some(match (on, self.settings.mouse) {
            (true, _) => crate::tr!(
                "마우스 켬. 터미널의 글자 고르기는 {key} 키를 누른 채 끌기",
                "Mouse on. To select as the terminal does, drag with {key} held"
            ),
            (false, true) => t(
                "마우스 끔, 이번만. 늘 끄려면 config.toml 맨 위에 mouse = false",
                "Mouse off, this time. To keep it off: mouse = false atop config.toml",
            )
            .into(),
            (false, false) => t("마우스 끔", "Mouse off").into(),
        });
    }

    /// Settings read again, in which the mouse is `now`: what was turned on
    /// or off by hand holds until they say something else.
    pub(super) fn mouse_setting(&mut self, now: bool) {
        if self.settings.mouse != now {
            self.mouse.here = None;
        }
    }

    /// It is as the settings say, whatever was done by hand.
    pub(super) fn mouse_as_set(&mut self) {
        self.mouse.here = None;
    }

    /// What was chosen in a terminal is still to be copied.
    pub(super) fn copy_is_due(&self) -> bool {
        self.mouse.let_go
    }

    /// Copy what was chosen in a terminal, once a picture has shown it: that
    /// is the text. A terminal has no key for it that would reach hdir.
    pub(super) fn tick_let_go(&mut self) -> bool {
        let drawn = self.mouse.held.as_ref().is_none_or(|h| h.to.is_none());
        if !drawn || !std::mem::take(&mut self.mouse.let_go) {
            return false;
        }
        let gone = self.mouse.gone.take();
        let text = self.chosen_text().map(str::to_string).or(gone);
        let Some(text) = text.filter(|text| !text.trim().is_empty()) else {
            return false;
        };
        self.copy_what_was_chosen(&text);
        true
    }

    /// A press or a key ends what was chosen: `true` if there was something.
    pub(super) fn ends_choice(&mut self, event: &Event) -> bool {
        let ends = match event {
            Event::Mouse(m) => matches!(m.kind, MouseEventKind::Down(_)),
            Event::Key(key) => {
                key.kind != KeyEventKind::Release && !matches!(key.code, KeyCode::Modifier(_))
            }
            Event::Paste(_) => true,
            _ => false,
        };
        if ends {
            self.mouse.gone = None;
        }
        ends && self.mouse.chosen.take().is_some()
    }

    /// What dragging does; `None`: it is another event.
    pub(super) fn drags(&mut self, event: &Event) -> Option<bool> {
        let Event::Mouse(m) = event else {
            return None;
        };
        let at = Position::new(m.column, m.row);
        match m.kind {
            MouseEventKind::Down(button) => {
                let place = self.mouse.spots.place(at.x, at.y);
                let place = place.filter(|_| button == MouseButton::Left);
                self.mouse.held = place.map(|place| Held {
                    place,
                    from: at,
                    to: None,
                });
                None
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                self.last_input = Some((self.mono)());
                let Some(held) = &mut self.mouse.held else {
                    return Some(false);
                };
                // (the next picture shows how far it goes)
                held.to = Some(at);
                Some(true)
            }
            MouseEventKind::Up(_) => {
                self.mouse.grab = None;
                self.mouse.let_go = !self.in_window;
                Some(false)
            }
            _ => None,
        }
    }

    /// Shows what is chosen on the finished picture, if it is still there:
    /// a press may have closed what it was on, or a window has come up.
    pub(super) fn draw_chosen(&mut self, frame: &mut Frame) {
        let spots = &self.mouse.spots;
        let there = |place: Rect, from: Position| spots.place(from.x, from.y) == Some(place);
        self.mouse.held.take_if(|h| !there(h.place, h.from));
        if self.mouse.held.is_none() {
            self.mouse.gone = None;
        }
        let mut chosen = self.mouse.chosen.take();
        if let Some(held) = &mut self.mouse.held
            && let Some(to) = held.to.take()
        {
            let new = || Selection::new(held.place, held.from);
            chosen.get_or_insert_with(new).reach(to);
        }
        let Some(mut chosen) = chosen.filter(|c| there(c.area(), c.from())) else {
            return;
        };
        let (all, area) = (frame.area(), chosen.area());
        let wraps = match self.box_is_open() {
            true => self.box_wraps(all, area),
            false => self.shell_wraps(all, area),
        };
        let wraps = wraps.unwrap_or_default();
        let on = |row: u16| {
            let row = usize::from(row.saturating_sub(area.y));
            wraps.get(row).is_some_and(|w| *w)
        };
        if chosen.lay(frame.buffer_mut(), on) {
            self.mouse.gone = None;
            self.mouse.chosen = Some(chosen);
        } else if !self.in_window {
            self.mouse.gone = chosen.text().map(str::to_string);
        }
    }

    /// Is nothing over the files and what is beside them?
    pub(crate) fn files_take_presses(&self) -> bool {
        let side = |kind| self.tool_beside() == Some(kind);
        !self.over_the_files()
            && !self.preview_full_shown()
            && self.viewer.is_none()
            && self.tool_window().is_none_or(side)
            && self.leader.is_none()
            && !self.boxes_came()
            && !self.fail_box_visible()
    }

    /// The cursor, the first row shown and the number of the entries.
    pub(super) fn list_place(&mut self, side: usize) -> (&mut usize, &mut usize, usize) {
        match self.trash_views[side].as_mut() {
            Some(v) => (&mut v.cursor, &mut v.scroll, v.entries.len()),
            None => {
                let p = &mut self.panels[side];
                (&mut p.cursor, &mut p.scroll, p.entries.len())
            }
        }
    }

    /// What tells entry `index` from the others.
    pub(super) fn entry_id(&self, side: usize, index: usize) -> Option<OsString> {
        match &self.trash_views[side] {
            Some(v) => Some(v.entries.get(index)?.id().to_os_string()),
            None => Some(self.panels[side].entries.get(index)?.os_name.clone()),
        }
    }

    /// The list moves a row; the cursor only as it would leave the screen.
    fn roll(&mut self, side: usize, down: bool) -> bool {
        let rows = self.page_height;
        let (cursor, scroll, len) = self.list_place(side);
        let was = *scroll;
        *scroll = match down {
            true => (was + 1).min(len.saturating_sub(rows)).max(was),
            false => was.saturating_sub(1),
        };
        *cursor = (*cursor).clamp(*scroll, *scroll + rows - 1);
        *scroll != was
    }

    fn select_pressed(&mut self, side: usize, entry: OsString) {
        let selected = match self.trash_views[side].as_mut() {
            Some(v) => &mut v.selected,
            None => {
                let p = &mut self.panels[side];
                if p.current().is_none_or(|e| e.kind == EntryKind::Parent) {
                    return;
                }
                &mut p.selected
            }
        };
        if !selected.remove(&entry) {
            selected.insert(entry);
        }
    }
}

/// Does the wheel turn down, or up?
pub(super) fn turn_of(kind: MouseEventKind) -> Option<bool> {
    match kind {
        MouseEventKind::ScrollUp => Some(false),
        MouseEventKind::ScrollDown => Some(true),
        _ => None,
    }
}
