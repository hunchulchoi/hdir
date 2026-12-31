//! The command palette: a popup that lists the commands a panel can run,
//! filtered by what is typed (fuzzy, over the Korean and English names and
//! the name `config.toml` uses), with the keys that run them.
//!
//! Everything here is pure state; `app.rs` opens it, feeds it keys and runs
//! the [`Event::Run`] action through the very path of the action's own key.

use std::path::PathBuf;

use crate::spots;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::fuzzy::{Query, Scorer};
use crate::keymap::{Action, Context, Keymap};

/// How many recently run commands are remembered (this run only).
pub const MAX_RECENT: usize = 8;

/// Whether the palette lists an action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Offer {
    /// Always.
    Yes,
    /// Only when the active panel targets a Unix filesystem (local Unix or remote SSH).
    UnixTarget,
    /// Only while a copy / move job runs.
    WhileJob,
    /// Never.
    No,
}

/// Decide for every action. No wildcard: a new `Action` does not compile
/// until it is decided here (and, if offered, put into [`ORDER`]).
///
/// Left out, and why:
/// - cursor and text movement (`CursorUp`..`End`): moving is not a command;
/// - `CommandPalette`: it is already open;
/// - `Confirm`, `Cancel`: dialog and menu internals;
/// - every action of the viewer, tree, search results, file compare, folder
///   compare and the favorites list (`Expand`.. `AddPairLabeled`, `FeedPanel`,
///   `ScrollLeft`.., `Search`, `NextHunk`.., `Dir*`): they only mean
///   something inside that screen, and `panel_action` ignores them.
pub fn offer(action: Action) -> Offer {
    use Action::*;
    match action {
        Enter | Parent | SwitchPanel | FocusLeft | FocusRight | ToggleSelect | ToggleHidden
        | View | Edit | Copy | Move | Mkdir | NewFile | Rename | Delete | TrashView | Menu
        | Help | Quit | QuitNoCd | Restart | Undo | CommandLine | ToggleMode | ConnectLeft
        | ConnectRight | LeaveServer | Locations | OpenWith | Favorites | History | Tree
        | FindFiles | FindComputer | FileJump | DirJump | Aliases | Sort | Filter
        | SelectPattern | UnselectPattern | InvertSelect | SelectAll | SelectSameExt
        | UnselectSameExt | MultiRename | CompareFiles | CompareDirs | QuickView | PreviewFull
        | ThirdColumn | PanelCount | ToggleMouse | FollowLog | DiskUsage | Monitor
        | SystemMonitor | Docker | Services | Packages | Cron | Env | CompanionTools | Recipes
        | Wiki | Git | FailureLog | Journal | Settings | Plugins | Readme | CycleColumns
        | CopyPath | Pack | Unpack | Checksum | CompareChecksum | Hotlist1 | Hotlist2
        | Hotlist3 | Hotlist4 | Hotlist5 | Hotlist6 | Hotlist7 | Hotlist8 | Hotlist9
        | Properties | JobList | ShowFolder | GoHome | GoToPath | OpenIde | OpenTerminal
        | Subshell | PanelShell | CopyPathMenu | ContextMenu | DeletePermanent | CleanDownloads
        | CleanFolder | Update | EditConfig | Reload => Offer::Yes,
        CancelJob => Offer::WhileJob,
        ToggleExec | Chmod | Chown | MakeSymlink => Offer::UnixTarget,
        CursorUp | CursorDown | PageUp | PageDown | Home | End | CommandPalette | Confirm
        | Cancel | DirToRight | DirToLeft | DirSkip | DirClear | DirApply | DirShowOnlyLeft
        | DirShowOnlyRight | DirShowSame | DirShowNewer | DirShowDiffer | DirSubdirs
        | DirContent | NextHunk | PrevHunk | ToggleEqual | ToggleMarkdown | ToggleJson
        | ToggleEnvMask | Expand | Collapse | ExpandAll | CollapseAll | ScrollLeft
        | ScrollRight | Search | SearchNext | ItemUp | ItemDown | Separator | AddLabeled
        | AddPair | AddPairLabeled | FeedPanel | SearchRegex | SearchCase | FollowPause
        | FollowFilter | FollowFull | EmptyTrash | SelectOlder => Offer::No,
    }
}

/// The offered actions in the order an empty query shows them and equal
/// scores keep: the everyday file operations first.
pub const ORDER: &[Action] = &{
    use Action::*;
    [
        // file operations
        Copy,
        Move,
        Delete,
        DeletePermanent,
        Rename,
        Mkdir,
        NewFile,
        View,
        Edit,
        Properties,
        Undo,
        TrashView,
        OpenWith,
        CopyPath,
        Pack,
        Unpack,
        ToggleExec,
        Chmod,
        Chown,
        MakeSymlink,
        Checksum,
        CompareChecksum,
        OpenIde,
        OpenTerminal,
        Subshell,
        PanelShell,
        CopyPathMenu,
        ContextMenu,
        MultiRename,
        // selecting
        ToggleSelect,
        SelectPattern,
        UnselectPattern,
        InvertSelect,
        SelectAll,
        SelectSameExt,
        UnselectSameExt,
        Filter,
        // finding and going somewhere
        FileJump,
        DirJump,
        Aliases,
        FindFiles,
        FindComputer,
        ShowFolder,
        Tree,
        Favorites,
        History,
        GoHome,
        GoToPath,
        Parent,
        Enter,
        Hotlist1,
        Hotlist2,
        Hotlist3,
        Hotlist4,
        Hotlist5,
        Hotlist6,
        Hotlist7,
        Hotlist8,
        Hotlist9,
        // the panels
        SwitchPanel,
        FocusLeft,
        FocusRight,
        ConnectLeft,
        ConnectRight,
        LeaveServer,
        Locations,
        Sort,
        ToggleHidden,
        CycleColumns,
        QuickView,
        PreviewFull,
        ThirdColumn,
        PanelCount,
        ToggleMouse,
        FollowLog,
        DiskUsage,
        CleanDownloads,
        CleanFolder,
        Monitor,
        SystemMonitor,
        Docker,
        Services,
        Packages,
        Cron,
        Env,
        CompanionTools,
        Recipes,
        Wiki,
        Git,
        FailureLog,
        Journal,
        Plugins,
        Readme,
        ToggleMode,
        // comparing
        CompareFiles,
        CompareDirs,
        // the rest
        CommandLine,
        Menu,
        Settings,
        EditConfig,
        Reload,
        Help,
        Update,
        JobList,
        CancelJob,
        Quit,
        QuitNoCd,
        Restart,
    ]
};

/// Put `action` first in `recent` (most recent first), once, bounded.
pub fn remember(recent: &mut Vec<Action>, action: Action) {
    recent.retain(|a| *a != action);
    recent.insert(0, action);
    recent.truncate(MAX_RECENT);
}

/// One row.
#[derive(Debug, Clone)]
pub struct Entry {
    pub action: Action,
    /// The label of a command in the screen language; see [`Entry::label`].
    pub label: &'static str,
    ko: &'static str,
    en: &'static str,
    /// A row that opens a plugin, not a command of hdir.
    plugin: Option<PluginRow>,
    /// The `config.toml` name (`toggle_hidden`).
    pub name: String,
    /// The keys now bound in the panel, as the help screen spells them
    /// (`F5, Alt+5`); empty when there is none.
    pub keys: String,
}

#[derive(Debug, Clone)]
struct PluginRow {
    dir: PathBuf,
    ko: String,
    en: String,
}

impl Entry {
    /// What the row says, in the screen language.
    pub fn label(&self) -> &str {
        match &self.plugin {
            None => self.label,
            Some(p) => {
                if crate::i18n::lang() == crate::i18n::Lang::Ko {
                    &p.ko
                } else {
                    &p.en
                }
            }
        }
    }

    /// Both spellings, to be searched whatever the screen shows.
    fn texts(&self) -> (&str, &str) {
        match &self.plugin {
            None => (self.ko, self.en),
            Some(p) => (&p.ko, &p.en),
        }
    }
}

/// What a key did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    None,
    Close,
    /// Close, then run this action as its key would.
    Run(Action),
    /// Close, then open the table of the plugin in this folder.
    Plugin(PathBuf),
}

/// The keys of `action` in the panels, as the palette lists them.
fn keys_text(keymap: &Keymap, action: Action) -> String {
    let keys: Vec<String> = keymap
        .keys_for(Context::Panel, action)
        .iter()
        .map(ToString::to_string)
        .collect();
    keys.join(", ")
}

pub struct Palette {
    entries: Vec<Entry>,
    recent: Vec<Action>,
    pub query: String,
    pub caret: usize,
    /// Indices into `entries`, best first.
    shown: Vec<usize>,
    pub cursor: usize,
    pub scroll: usize,
    /// List rows of the last drawing (the size of a page).
    pub rows: usize,
    /// The commands that do nothing now, and why (renewed at every drawing).
    pub off: Vec<(Action, String)>,
    scorer: Scorer,
}

impl Palette {
    /// Open on the commands of the panel context under `keymap`.
    /// `job_running`: a copy / move runs (so it can be cancelled).
    pub fn open(keymap: &Keymap, job_running: bool, recent: &[Action]) -> Palette {
        Self::open_for(keymap, job_running, cfg!(unix), recent)
    }

    /// Open on the commands of the panel context under `keymap`, filtering
    /// Unix-only actions by `unix_target` (true for local Unix or remote SSH).
    pub fn open_for(
        keymap: &Keymap,
        job_running: bool,
        unix_target: bool,
        recent: &[Action],
    ) -> Palette {
        let entries = ORDER
            .iter()
            .copied()
            .filter(|a| match offer(*a) {
                Offer::Yes => true,
                Offer::UnixTarget => unix_target,
                Offer::WhileJob => job_running,
                Offer::No => false,
            })
            .map(|action| {
                // both languages are searched whatever the screen shows
                let (ko, en) = crate::screen::action_texts(action);
                Entry {
                    action,
                    label: crate::i18n::t(ko, en),
                    ko,
                    en,
                    plugin: None,
                    name: action.name(),
                    keys: keys_text(keymap, action),
                }
            })
            .collect();
        let mut p = Palette {
            entries,
            recent: recent.to_vec(),
            query: String::new(),
            caret: 0,
            shown: Vec::new(),
            cursor: 0,
            scroll: 0,
            rows: 10,
            off: Vec::new(),
            scorer: Scorer::new(),
        };
        p.refilter();
        p
    }

    /// A row for each plugin, below the one of the list of them. The palette
    /// is given these when it opens and never again.
    pub fn add_plugins(&mut self, plugins: &[(PathBuf, String)]) {
        let at = self
            .entries
            .iter()
            .position(|e| e.action == Action::Plugins);
        let at = at.map_or(self.entries.len(), |i| i + 1);
        let rows = plugins.iter().map(|(dir, title)| {
            let name = dir.file_name().unwrap_or_default().to_string_lossy();
            Entry {
                action: Action::Plugins,
                label: "",
                ko: "",
                en: "",
                name: crate::search_view::escaped(&name),
                keys: String::new(),
                plugin: Some(PluginRow {
                    dir: dir.clone(),
                    ko: format!("플러그인: {title}"),
                    en: format!("Plugin: {title}"),
                }),
            }
        });
        let rows: Vec<Entry> = rows.collect();
        self.entries.splice(at..at, rows);
        self.refilter();
    }

    /// The settings were read again: show their keys and language. The query
    /// and the cursor stay.
    pub fn rekey(&mut self, keymap: &Keymap) {
        for e in &mut self.entries {
            e.label = crate::i18n::t(e.ko, e.en);
            if e.plugin.is_none() {
                e.keys = keys_text(keymap, e.action);
            }
        }
    }

    /// The listed rows, best first.
    pub fn rows_shown(&self) -> Vec<&Entry> {
        self.shown.iter().map(|&i| &self.entries[i]).collect()
    }

    /// Every command it can list.
    pub fn actions(&self) -> impl Iterator<Item = Action> + '_ {
        let commands = self.entries.iter().filter(|e| e.plugin.is_none());
        commands.map(|e| e.action)
    }

    /// Why the command does nothing now.
    pub fn why_off(&self, action: Action) -> Option<&str> {
        let (_, why) = self.off.iter().find(|(a, _)| *a == action)?;
        Some(why)
    }

    /// The row under the cursor.
    pub fn current(&self) -> Option<&Entry> {
        self.shown.get(self.cursor).map(|&i| &self.entries[i])
    }

    /// Order the rows for the query: the best score first, then the
    /// recently run, then the fixed order. With no query (or only `!` words)
    /// it is the recent ones, then the fixed order. The cursor goes to the
    /// first row.
    fn refilter(&mut self) {
        // the labels and names are matched without regard to case
        let query = Query::parse(&self.query.to_lowercase());
        let recent = &self.recent;
        let rank = |a: Action| recent.iter().position(|r| *r == a).unwrap_or(usize::MAX);
        let mut scored: Vec<(u32, usize)> = Vec::new();
        for (i, e) in self.entries.iter().enumerate() {
            if query.is_empty() {
                scored.push((0, i));
                continue;
            }
            // the best of the three spellings; plain scores, not the path
            // rules (a label is not a path)
            let (ko, en) = e.texts();
            let best = [ko, en, e.name.as_str()]
                .into_iter()
                .filter_map(|text| self.scorer.score(&query, text))
                .max();
            if let Some(score) = best {
                scored.push((score, i));
            }
        }
        scored.sort_by(|a, b| {
            // (a plugin's row is not the command that was run)
            let of = |i: usize| match self.entries[i].plugin {
                None => rank(self.entries[i].action),
                Some(_) => usize::MAX,
            };
            let (ra, rb) = (of(a.1), of(b.1));
            b.0.cmp(&a.0).then(ra.cmp(&rb)).then(a.1.cmp(&b.1))
        });
        self.shown = scored.into_iter().map(|(_, i)| i).collect();
        self.cursor = 0;
        self.scroll = 0;
    }

    fn move_by(&mut self, delta: isize) {
        let last = self.shown.len().saturating_sub(1) as isize;
        self.cursor = (self.cursor as isize + delta).clamp(0, last) as usize;
    }

    /// Every character is query text; the rest is fixed (a text line, like
    /// the file jump's), so nothing a key does here reaches another screen.
    pub fn key(&mut self, key: KeyEvent) -> Event {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let page = self.rows.max(1) as isize;
        match key.code {
            KeyCode::Esc => return Event::Close,
            KeyCode::Enter => {
                return self.current().map_or(Event::None, |e| match &e.plugin {
                    Some(p) => Event::Plugin(p.dir.clone()),
                    None => Event::Run(e.action),
                });
            }
            KeyCode::Up => self.move_by(-1),
            KeyCode::Down => self.move_by(1),
            KeyCode::Char('p') if ctrl && !alt => self.move_by(-1),
            KeyCode::Char('n') if ctrl && !alt => self.move_by(1),
            KeyCode::PageUp => self.move_by(-page),
            KeyCode::PageDown => self.move_by(page),
            _ => {
                let before = self.query.clone();
                let _ = crate::dialog::input_key(&mut self.query, &mut self.caret, key);
                if self.query != before {
                    self.refilter();
                }
            }
        }
        Event::None
    }
}

/// `s` cut to `width` columns with a `…`, not padded.
fn clip(s: &str, width: usize) -> String {
    crate::ui::fit_width(s, width).trim_end().to_string()
}

/// Draw the popup over whatever is on the screen: the query line, then one
/// row per command with its label, the `config.toml` name (when there is
/// room) and its keys at the right.
pub fn render(
    frame: &mut ratatui::Frame,
    palette: &mut Palette,
    theme: &crate::theme::Theme,
    hint: &str,
) {
    use ratatui::style::Style;
    use ratatui::text::{Line, Span};
    use ratatui::widgets::{Block, Borders, Paragraph};
    use unicode_width::UnicodeWidthStr;

    let area = frame.area();
    let rect = crate::dialog::centered(area, area.width.min(76), area.height.min(20));
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    let base = Style::default().fg(theme.dialog_fg).bg(theme.dialog_bg);
    let sel = Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg);
    let accent = Style::default().fg(theme.title).bg(theme.dialog_bg);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(accent)
        .title(Span::styled(
            format!(" {} ", crate::i18n::t("명령 팔레트", "Command palette")),
            accent,
        ))
        .title_bottom(format!(" {hint} "))
        .style(base);
    let inner = block.inner(rect);
    crate::dialog::clear(frame, rect);
    frame.render_widget(block, rect);
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    let w = inner.width as usize;
    // the query line; the text scrolls to keep the caret in view
    let prompt = "> ";
    let query_row = ratatui::layout::Rect { height: 1, ..inner };
    let shown = crate::search_view::clean(&palette.query);
    let room = w.saturating_sub(prompt.width());
    frame.render_widget(
        Paragraph::new(crate::ui::fit_width(prompt, w)).style(base),
        query_row,
    );
    if room > 0 {
        let line = crate::dialog::input_line(&shown, palette.caret, room, base);
        frame.render_widget(
            Paragraph::new(line).style(base),
            ratatui::layout::Rect {
                x: inner.x + prompt.width() as u16,
                width: room as u16,
                ..query_row
            },
        );
        let start = crate::dialog::input_window_start(&shown, palette.caret, room);
        let before: usize = shown
            .chars()
            .skip(start)
            .take(palette.caret.saturating_sub(start))
            .map(|c| unicode_width::UnicodeWidthChar::width(c).unwrap_or(0))
            .sum();
        let x = (prompt.width() + before).min(w.saturating_sub(1)) as u16;
        frame.set_cursor_position((inner.x + x, inner.y));
    }
    palette.rows = (inner.height as usize).saturating_sub(1);
    if palette.rows == 0 {
        return;
    }
    let list = ratatui::layout::Rect {
        y: inner.y + 1,
        height: inner.height - 1,
        ..inner
    };
    if palette.shown.is_empty() {
        let note = crate::i18n::t("일치하는 명령 없음", "No matching command");
        frame.render_widget(
            Paragraph::new(crate::ui::fit_width(note, w)).style(base),
            list,
        );
        return;
    }
    palette.scroll = crate::ui::visible_offset(palette.cursor, palette.scroll, palette.rows);
    let (first, cursor) = (palette.scroll, palette.cursor);
    spots::note_lines(list, first, cursor, palette.shown.len());
    let lines: Vec<Line> = palette
        .shown
        .iter()
        .enumerate()
        .skip(palette.scroll)
        .take(palette.rows)
        .map(|(row, &i)| {
            let e = &palette.entries[i];
            let cur = row == palette.cursor;
            let (text, dim, key_style) = if cur {
                (sel, sel, sel)
            } else if palette.why_off(e.action).is_some() {
                let off = base.fg(theme.faded(theme.dialog_fg, theme.dialog_bg));
                (off, off, off)
            } else {
                (base, base.fg(theme.hidden), accent)
            };
            // one blank at each end; the keys keep their width up to two
            // thirds of the row, the label takes the rest, the name only
            // what is left over after both
            let avail = w.saturating_sub(2);
            let keys = clip(&e.keys, avail * 2 / 3);
            let keys_w = keys.width();
            let label_room = avail.saturating_sub(keys_w + if keys_w > 0 { 2 } else { 0 });
            let label = clip(e.label(), label_room);
            let name = if label.width() + 2 + e.name.width() + 2 + keys_w <= avail {
                format!("  {}", e.name)
            } else {
                String::new()
            };
            let used = 1 + label.width() + name.width() + keys_w + 1;
            let gap = w.saturating_sub(used);
            Line::from(vec![
                Span::styled(format!(" {label}"), text),
                Span::styled(name, dim),
                Span::styled(" ".repeat(gap), text),
                Span::styled(format!("{keys} "), key_style),
            ])
        })
        .collect();
    frame.render_widget(Paragraph::new(lines).style(base), list);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{Lang, with_lang};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::KeyEventKind;

    /// Every action, the way the enum lists them.
    const ALL: &[Action] = &{
        use Action::*;
        [
            CursorUp,
            CursorDown,
            PageUp,
            PageDown,
            Home,
            End,
            Enter,
            Parent,
            SwitchPanel,
            FocusLeft,
            FocusRight,
            ToggleSelect,
            ToggleHidden,
            View,
            Edit,
            Copy,
            Move,
            Mkdir,
            NewFile,
            Rename,
            Delete,
            DeletePermanent,
            TrashView,
            EmptyTrash,
            SelectOlder,
            Menu,
            Help,
            Quit,
            QuitNoCd,
            Restart,
            Undo,
            CommandLine,
            ToggleMode,
            ConnectLeft,
            ConnectRight,
            LeaveServer,
            Locations,
            OpenWith,
            Favorites,
            History,
            Tree,
            FindFiles,
            FindComputer,
            FileJump,
            CommandPalette,
            Settings,
            EditConfig,
            Reload,
            Aliases,
            DirJump,
            FeedPanel,
            SearchRegex,
            SearchCase,
            ShowFolder,
            Sort,
            Filter,
            SelectPattern,
            UnselectPattern,
            InvertSelect,
            SelectAll,
            SelectSameExt,
            UnselectSameExt,
            MultiRename,
            CompareFiles,
            CompareDirs,
            QuickView,
            PreviewFull,
            ThirdColumn,
            PanelCount,
            ToggleMouse,
            FollowLog,
            DiskUsage,
            CleanDownloads,
            CleanFolder,
            Update,
            Monitor,
            SystemMonitor,
            Docker,
            Services,
            Packages,
            Cron,
            Env,
            CompanionTools,
            Recipes,
            Wiki,
            Git,
            FailureLog,
            Journal,
            Plugins,
            Readme,
            FollowPause,
            FollowFilter,
            FollowFull,
            CycleColumns,
            CopyPath,
            Pack,
            Unpack,
            ToggleExec,
            Chmod,
            Chown,
            MakeSymlink,
            Checksum,
            CompareChecksum,
            OpenIde,
            OpenTerminal,
            Subshell,
            PanelShell,
            CopyPathMenu,
            ContextMenu,
            DirToRight,
            DirToLeft,
            DirSkip,
            DirClear,
            DirApply,
            DirShowOnlyLeft,
            DirShowOnlyRight,
            DirShowSame,
            DirShowNewer,
            DirShowDiffer,
            DirSubdirs,
            DirContent,
            NextHunk,
            PrevHunk,
            ToggleEqual,
            ToggleMarkdown,
            ToggleJson,
            ToggleEnvMask,
            Expand,
            Collapse,
            ExpandAll,
            CollapseAll,
            CancelJob,
            ScrollLeft,
            ScrollRight,
            Search,
            SearchNext,
            ItemUp,
            ItemDown,
            Separator,
            AddLabeled,
            AddPair,
            AddPairLabeled,
            Hotlist1,
            Hotlist2,
            Hotlist3,
            Hotlist4,
            Hotlist5,
            Hotlist6,
            Hotlist7,
            Hotlist8,
            Hotlist9,
            GoHome,
            GoToPath,
            Properties,
            JobList,
            Confirm,
            Cancel,
        ]
    };

    fn km() -> Keymap {
        Keymap::preset("mdir").unwrap()
    }

    fn open() -> Palette {
        Palette::open(&km(), false, &[])
    }

    fn press(p: &mut Palette, code: KeyCode) -> Event {
        p.key(KeyEvent::new_with_kind(
            code,
            KeyModifiers::NONE,
            KeyEventKind::Press,
        ))
    }

    fn mods(p: &mut Palette, code: KeyCode, m: KeyModifiers) -> Event {
        p.key(KeyEvent::new_with_kind(code, m, KeyEventKind::Press))
    }

    fn type_text(p: &mut Palette, text: &str) {
        for c in text.chars() {
            press(p, KeyCode::Char(c));
        }
    }

    fn actions(p: &Palette) -> Vec<Action> {
        p.rows_shown().iter().map(|e| e.action).collect()
    }

    fn typed(text: &str) -> Palette {
        let mut p = open();
        type_text(&mut p, text);
        p
    }

    #[test]
    fn every_action_is_decided_and_the_offered_ones_are_in_the_fixed_order() {
        for a in ALL {
            assert_eq!(
                offer(*a) != Offer::No,
                ORDER.contains(a),
                "{a:?}: offer and ORDER disagree"
            );
        }
        let mut seen = Vec::new();
        for a in ORDER {
            assert!(!seen.contains(a), "{a:?} twice in ORDER");
            seen.push(*a);
        }
        assert_eq!(ALL.len(), {
            let mut all = ALL.to_vec();
            all.dedup();
            all.len()
        });
        for a in [
            Action::Copy,
            Action::Delete,
            Action::Rename,
            Action::FileJump,
            Action::DirJump,
        ] {
            assert_eq!(offer(a), Offer::Yes);
        }
        for a in [
            Action::CursorUp,
            Action::PageDown,
            Action::CommandPalette,
            Action::Confirm,
            Action::Search,
            Action::DirApply,
        ] {
            assert_eq!(offer(a), Offer::No, "{a:?}");
        }
        assert_eq!(offer(Action::CancelJob), Offer::WhileJob);
    }

    #[test]
    fn config_names_round_trip_through_from_name() {
        for a in ALL {
            assert_eq!(Action::from_name(&a.name()), Some(*a), "{a:?}");
        }
        assert_eq!(Action::ToggleHidden.name(), "toggle_hidden");
        assert_eq!(Action::CommandPalette.name(), "command_palette");
        assert_eq!(Action::Hotlist3.name(), "hotlist3");
    }

    #[test]
    fn remember_puts_the_action_first_once_and_keeps_a_bounded_list() {
        let mut r = Vec::new();
        remember(&mut r, Action::Copy);
        remember(&mut r, Action::Move);
        remember(&mut r, Action::Copy);
        assert_eq!(r, [Action::Copy, Action::Move]);
        for a in ORDER.iter().take(MAX_RECENT + 3) {
            remember(&mut r, *a);
        }
        assert_eq!(r.len(), MAX_RECENT);
        assert_eq!(r[0], ORDER[MAX_RECENT + 2]);
    }

    fn offered_default(a: Action) -> bool {
        match offer(a) {
            Offer::Yes => true,
            Offer::UnixTarget => cfg!(unix),
            Offer::WhileJob | Offer::No => false,
        }
    }

    #[test]
    fn it_lists_every_offered_action_and_the_cancel_job_only_while_one_runs() {
        let p = open();
        let want: Vec<Action> = ORDER
            .iter()
            .copied()
            .filter(|a| offered_default(*a))
            .collect();
        assert_eq!(actions(&p), want);
        assert!(!actions(&p).contains(&Action::CancelJob));
        let busy = Palette::open(&km(), true, &[]);
        assert!(actions(&busy).contains(&Action::CancelJob));
        assert_eq!(busy.rows_shown().len(), want.len() + 1);
    }

    #[test]
    fn an_empty_query_shows_the_recent_ones_first_then_the_rest_in_order() {
        let p = Palette::open(&km(), false, &[Action::Mkdir, Action::Help]);
        let got = actions(&p);
        assert_eq!(&got[..2], [Action::Mkdir, Action::Help]);
        let rest: Vec<Action> = ORDER
            .iter()
            .copied()
            .filter(|a| offered_default(*a) && *a != Action::Mkdir && *a != Action::Help)
            .collect();
        assert_eq!(&got[2..], rest.as_slice());
    }

    #[test]
    fn english_and_korean_and_the_config_name_all_find_the_action_in_either_ui_language() {
        for lang in [Lang::Ko, Lang::En] {
            with_lang(lang, || {
                for q in ["rename", "이름 변경", "이름"] {
                    let p = typed(q);
                    assert!(
                        actions(&p).contains(&Action::Rename),
                        "{lang:?} {q}: {:?}",
                        actions(&p)
                    );
                }
                assert_eq!(actions(&typed("toggle_hidden"))[0], Action::ToggleHidden);
                assert_eq!(actions(&typed("hidden"))[0], Action::ToggleHidden);
                assert_eq!(actions(&typed("숨김"))[0], Action::ToggleHidden);
            });
        }
        // the label shown follows the screen language
        let en = with_lang(Lang::En, || typed("이름").rows_shown()[0].label);
        let ko = with_lang(Lang::Ko, || typed("rename").rows_shown()[0].label);
        assert_eq!((en, ko), ("Rename", "이름 변경"));
    }

    #[test]
    fn the_query_is_fuzzy_and_its_words_all_have_to_match() {
        assert_eq!(actions(&typed("dlt"))[0], Action::Delete);
        let p = typed("copy path");
        assert_eq!(actions(&p)[0], Action::CopyPath);
        assert!(!actions(&p).contains(&Action::Delete));
        assert!(actions(&typed("zzzzqq")).is_empty());
        assert!(typed("zzzzqq").current().is_none());
    }

    #[test]
    fn a_query_of_only_not_words_is_no_query_and_lists_everything() {
        assert_eq!(actions(&typed("!zzz")), actions(&open()));
        assert_eq!(actions(&typed("  ")), actions(&open()));
    }

    #[test]
    fn a_slash_in_a_label_is_an_ordinary_letter() {
        with_lang(Lang::En, || {
            assert_eq!(actions(&typed("open run"))[0], Action::Enter);
            assert_eq!(actions(&typed("/")), [Action::Enter]);
            assert_eq!(actions(&typed("open / run")), [Action::Enter]);
        });
        with_lang(Lang::Ko, || {
            assert_eq!(actions(&typed("열기 실행"))[0], Action::Enter);
        });
    }

    #[test]
    fn a_better_score_wins_then_the_recent_one_then_the_fixed_order() {
        // the nine favorite numbers score alike
        let p = typed("go to favorite");
        let hot: Vec<Action> = actions(&p)
            .into_iter()
            .filter(|a| a.hotlist_number().is_some())
            .collect();
        assert_eq!(hot.len(), 9);
        assert!(
            hot.windows(2)
                .all(|w| w[0].hotlist_number() < w[1].hotlist_number())
        );
        let mut p = Palette::open(&km(), false, &[Action::Hotlist7, Action::Hotlist3]);
        type_text(&mut p, "go to favorite");
        let hot: Vec<Action> = actions(&p)
            .into_iter()
            .filter(|a| a.hotlist_number().is_some())
            .collect();
        assert_eq!(
            &hot[..3],
            [Action::Hotlist7, Action::Hotlist3, Action::Hotlist1]
        );
        // but a recent action does not beat a better score
        let mut p = Palette::open(&km(), false, &[Action::Hotlist7]);
        type_text(&mut p, "copy");
        assert_eq!(actions(&p)[0], Action::Copy);
    }

    #[test]
    fn the_keys_column_is_the_help_screens_spelling_of_the_effective_keys() {
        let km = km();
        let p = Palette::open(&km, false, &[]);
        for e in p.rows_shown() {
            let help = km
                .describe(Context::Panel)
                .into_iter()
                .find(|(_, a)| *a == e.action)
                .map(|(k, _)| k)
                .unwrap_or_default();
            assert_eq!(e.keys, help, "{:?}", e.action);
        }
        let copy = p
            .rows_shown()
            .into_iter()
            .find(|e| e.action == Action::Copy);
        assert_eq!(copy.unwrap().keys, "F5, Alt+5");
        let hot = p
            .rows_shown()
            .into_iter()
            .find(|e| e.action == Action::Hotlist1);
        assert_eq!(hot.unwrap().keys, "", "no key: blank");
        let (user, _) =
            crate::keymap::build(&toml::from_str("[bind]\ncopy = [\"Ctrl+B\"]\n").unwrap());
        let p = Palette::open(&user, false, &[]);
        let copy = p
            .rows_shown()
            .into_iter()
            .find(|e| e.action == Action::Copy);
        assert_eq!(copy.unwrap().keys, "Ctrl+B");
        let vim = Keymap::preset("vim").unwrap();
        let p = Palette::open(&vim, false, &[]);
        let del = p
            .rows_shown()
            .into_iter()
            .find(|e| e.action == Action::Delete);
        assert!(del.unwrap().keys.contains('d'), "vim's own key");
    }

    #[test]
    fn the_palette_opens_with_a_key_of_its_own_in_every_preset() {
        for preset in ["mdir", "vim"] {
            let km = Keymap::preset(preset).unwrap();
            for (code, m) in [
                (KeyCode::Char('e'), KeyModifiers::CONTROL),
                (KeyCode::Char('x'), KeyModifiers::ALT),
            ] {
                let ev = KeyEvent::new(code, m);
                assert_eq!(km.lookup(Context::Panel, &ev), Some(Action::CommandPalette));
                assert_eq!(km.lookup(Context::Trash, &ev), Some(Action::CommandPalette));
            }
            // and nothing else lost it
            let ev = KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL);
            assert_ne!(km.lookup(Context::Panel, &ev), Some(Action::CommandPalette));
        }
    }

    #[test]
    fn typing_edits_the_query_line_and_every_letter_is_text() {
        let mut p = open();
        type_text(&mut p, "jkq+-*한");
        assert_eq!(p.query, "jkq+-*한");
        assert_eq!(p.caret, 7);
        press(&mut p, KeyCode::Left);
        press(&mut p, KeyCode::Backspace);
        assert_eq!((p.query.as_str(), p.caret), ("jkq+-한", 5));
        press(&mut p, KeyCode::Home);
        press(&mut p, KeyCode::Delete);
        assert_eq!(p.query, "kq+-한");
        mods(&mut p, KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert_eq!((p.query.as_str(), p.caret), ("", 0));
        // a modified letter is not text
        mods(&mut p, KeyCode::Char('x'), KeyModifiers::ALT);
        assert_eq!(p.query, "");
    }

    #[test]
    fn all_lists_every_variant_of_the_enum() {
        // read the enum's own source: a variant added without a place in
        // `ALL` (and so without a decision in `offer`) fails here
        // (a checkout may have CRLF line ends)
        let src = include_str!("keymap.rs").replace("\r\n", "\n");
        let body = src.split("pub enum Action {").nth(1).unwrap();
        let body = body.split("\n}\n").next().unwrap();
        let names: Vec<&str> = body
            .lines()
            .map(str::trim)
            .filter(|l| !l.starts_with("//") && l.ends_with(',') && !l.contains(' '))
            .map(|l| l.trim_end_matches(','))
            .collect();
        assert!(names.len() > 80, "{names:?}");
        for n in &names {
            assert!(
                ALL.iter().any(|a| format!("{a:?}") == *n),
                "{n} is not in ALL"
            );
        }
        assert_eq!(names.len(), ALL.len());
    }

    #[test]
    fn a_capital_in_the_query_does_not_matter() {
        with_lang(Lang::En, || {
            assert_eq!(actions(&typed("RENAME"))[0], Action::Rename);
            assert_eq!(actions(&typed("Toggle_Hidden"))[0], Action::ToggleHidden);
            assert_eq!(actions(&typed("DLT"))[0], Action::Delete);
        });
    }

    #[test]
    fn the_caret_follows_wide_text_by_its_columns() {
        let mut p = typed("한글");
        let (rows, cursor) = drawn(&mut p, 80, 24);
        let (x, y) = cursor.expect("caret");
        let row = rows.iter().position(|r| r.contains("> 한글")).unwrap();
        assert_eq!(y as usize, row);
        let col = rows[row].find("> 한글").unwrap();
        let col = rows[row][..col].chars().count();
        assert_eq!(x as usize, col + 2 + 4, "two wide letters are four columns");
        press(&mut p, KeyCode::Left);
        let (_, cursor) = drawn(&mut p, 80, 24);
        assert_eq!(cursor.unwrap().0 as usize, col + 2 + 2);
    }

    #[test]
    fn the_cursor_starts_on_the_best_moves_clamps_and_goes_back_when_the_query_changes() {
        let mut p = typed("o");
        assert!(p.rows_shown().len() > 3);
        assert_eq!(p.cursor, 0);
        press(&mut p, KeyCode::Up);
        assert_eq!(p.cursor, 0, "clamped at the top");
        press(&mut p, KeyCode::Down);
        press(&mut p, KeyCode::Down);
        assert_eq!(p.cursor, 2);
        mods(&mut p, KeyCode::Char('p'), KeyModifiers::CONTROL);
        assert_eq!(p.cursor, 1);
        mods(&mut p, KeyCode::Char('n'), KeyModifiers::CONTROL);
        assert_eq!(p.cursor, 2);
        p.rows = 3;
        press(&mut p, KeyCode::PageDown);
        assert_eq!(p.cursor, 5);
        press(&mut p, KeyCode::PageUp);
        assert_eq!(p.cursor, 2);
        let last = p.rows_shown().len() - 1;
        for _ in 0..40 {
            press(&mut p, KeyCode::PageDown);
        }
        assert_eq!(p.cursor, last);
        type_text(&mut p, "p");
        assert_eq!(p.cursor, 0);
    }

    #[test]
    fn enter_runs_the_row_under_the_cursor_and_esc_closes() {
        let mut p = typed("rename");
        let first = p.current().unwrap().action;
        assert_eq!(press(&mut p, KeyCode::Enter), Event::Run(first));
        press(&mut p, KeyCode::Down);
        let second = p.current().unwrap().action;
        assert_ne!(first, second);
        assert_eq!(press(&mut p, KeyCode::Enter), Event::Run(second));
        assert_eq!(press(&mut p, KeyCode::Esc), Event::Close);
        let mut none = typed("zzzzqq");
        assert_eq!(press(&mut none, KeyCode::Enter), Event::None);
        assert_eq!(press(&mut none, KeyCode::Esc), Event::Close);
        // other keys do nothing but are not lost to anything else
        assert_eq!(press(&mut p, KeyCode::F(8)), Event::None);
        assert_eq!(press(&mut p, KeyCode::Tab), Event::None);
    }

    fn drawn(p: &mut Palette, w: u16, h: u16) -> (Vec<String>, Option<(u16, u16)>) {
        let theme = crate::theme::builtin("mdir").unwrap();
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| render(f, p, &theme, "Enter run · Esc close"))
            .unwrap();
        let pos = t.get_cursor_position().ok().map(|p| (p.x, p.y));
        let buf = t.backend().buffer().clone();
        let rows = (0..h)
            .map(|y| {
                let mut row = String::new();
                let mut x = 0;
                while x < w {
                    let sym = buf[(x, y)].symbol();
                    row.push_str(sym);
                    x += if unicode_width::UnicodeWidthStr::width(sym) > 1 {
                        2
                    } else {
                        1
                    };
                }
                row
            })
            .collect();
        (rows, pos)
    }

    #[test]
    fn the_popup_at_80_columns_in_english_shows_label_name_and_keys() {
        with_lang(Lang::En, || {
            let mut p = typed("rename");
            let (rows, cursor) = drawn(&mut p, 80, 24);
            let text = rows.join("\n");
            assert!(text.contains("Command palette"), "{text}");
            assert!(text.contains("> rename"), "{text}");
            let line = rows.iter().find(|r| r.contains("Rename")).expect(&text);
            assert!(line.contains("rename"), "the config name: {line}\n{text}");
            assert!(line.contains("F2, Shift+F6, Alt+2"), "the keys: {line}");
            assert!(
                line.trim_end().ends_with("Alt+2 │"),
                "keys at the right edge: {line:?}"
            );
            assert!(text.contains("Enter run"), "the hint: {text}");
            assert!(
                rows.iter()
                    .all(|r| unicode_width::UnicodeWidthStr::width(r.as_str()) <= 80)
            );
            let (x, y) = cursor.expect("the caret is shown");
            let query_row = rows.iter().position(|r| r.contains("> rename")).unwrap();
            assert_eq!(y as usize, query_row);
            let col = rows[query_row].find("> rename").unwrap();
            let col = rows[query_row][..col].chars().count();
            assert_eq!(x as usize, col + 8, "right after the typed text");
        });
    }

    #[test]
    fn the_popup_at_80_columns_in_korean_shows_the_korean_labels() {
        with_lang(Lang::Ko, || {
            let mut p = typed("rename");
            let (rows, _) = drawn(&mut p, 80, 24);
            let text = rows.join("\n");
            assert!(text.contains("명령 팔레트"), "{text}");
            let line = rows.iter().find(|r| r.contains("이름 변경")).expect(&text);
            assert!(line.contains("F2"), "{line}");
            assert!(
                text.contains("Enter run") || text.contains("Enter"),
                "{text}"
            );
        });
    }

    #[test]
    fn the_name_is_left_out_when_there_is_no_room_and_the_label_and_keys_stay() {
        with_lang(Lang::En, || {
            let mut p = typed("rename");
            let (rows, _) = drawn(&mut p, 60, 12);
            let line = rows.iter().find(|r| r.contains("Rename")).expect("a row");
            assert!(line.contains("Alt+2"), "{line}");
            let (rows, _) = drawn(&mut p, 36, 12);
            let line = rows.iter().find(|r| r.contains("Rename")).expect("a row");
            assert!(!line.contains("rename"), "no room for the name: {line}");
            assert!(line.contains("F2"), "{line}");
        });
    }

    #[test]
    fn a_low_window_keeps_the_cursor_row_in_view_in_both_languages() {
        for lang in [Lang::En, Lang::Ko] {
            with_lang(lang, || {
                let mut p = open();
                for _ in 0..30 {
                    press(&mut p, KeyCode::Down);
                }
                let want = p.current().unwrap().label;
                let (rows, _) = drawn(&mut p, 60, 12);
                assert_eq!(rows.len(), 12);
                // in 60 columns a long label is cut short with `…`: some row
                // shows the whole label, or a start of it that long
                let shows = |r: &String| {
                    r.contains(want)
                        || r.find('…').is_some_and(|i| {
                            let shown = r[..i].trim_start_matches(['│', '>', ' ']);
                            shown.chars().count() >= 8 && want.starts_with(shown)
                        })
                };
                assert!(rows.iter().any(shows), "{lang:?} {want}: {rows:?}");
                assert!(rows[0].contains('┌'), "{rows:?}");
                assert!(rows[11].contains('└'), "{rows:?}");
            });
        }
    }

    #[test]
    fn nothing_matching_says_so() {
        with_lang(Lang::En, || {
            let mut p = typed("zzzzqq");
            let (rows, _) = drawn(&mut p, 80, 24);
            assert!(rows.join("\n").contains("No matching command"));
        });
        with_lang(Lang::Ko, || {
            let mut p = typed("zzzzqq");
            let (rows, _) = drawn(&mut p, 80, 24);
            assert!(rows.join("\n").contains("일치하는 명령 없음"));
        });
    }

    #[test]
    fn a_long_query_scrolls_so_the_caret_stays_in_view_and_tiny_windows_do_not_panic() {
        let mut p = typed(&"가".repeat(60));
        let (rows, cursor) = drawn(&mut p, 40, 12);
        let (x, _) = cursor.expect("caret");
        assert!(x < 40, "{x}");
        assert!(
            rows.iter()
                .all(|r| unicode_width::UnicodeWidthStr::width(r.as_str()) <= 40)
        );
        for (w, h) in [(0, 0), (1, 1), (2, 2), (5, 3), (10, 1), (3, 40), (80, 2)] {
            let mut p = open();
            let _ = drawn(&mut p, w, h);
        }
    }

    #[test]
    fn unix_target_actions_hide_on_windows_local_and_show_on_unix_or_remote() {
        let km = Keymap::default();
        let unix_p = Palette::open_for(&km, false, true, &[]);
        let win_p = Palette::open_for(&km, false, false, &[]);
        let unix_actions = actions(&unix_p);
        let win_actions = actions(&win_p);
        for a in [
            Action::ToggleExec,
            Action::Chmod,
            Action::Chown,
            Action::MakeSymlink,
        ] {
            assert!(unix_actions.contains(&a), "unix should include {a:?}");
            assert!(!win_actions.contains(&a), "windows local should hide {a:?}");
        }
    }
}
