//! Configurable keymap: key strings, actions, presets, user overrides.
//!
//! Key -> [`Action`] resolution is a pure table lookup per [`Context`]; nothing
//! else in the app should hard-code keys.
//!
//! # Key string syntax
//! `Ctrl+` / `Alt+` / `Shift+` modifiers followed by `F1`..`F24`, `Enter`,
//! `Esc`, `Tab`, `Backspace`, `Delete`, `Insert`, `Home`, `End`, `PageUp`,
//! `PageDown`, `Up`/`Down`/`Left`/`Right`, `Space`, or a single character.
//! Modifier and key names are case-insensitive. `Opt+` and `Option+` are
//! `Alt+`; on a Mac the key is shown as `Opt`.
//!
//! # Character normalization
//! Single characters are case-sensitive: `"Q"` is the character `Q`, `"q"` is
//! `q`. Because terminals disagree on whether an uppercase letter carries
//! `SHIFT`, SHIFT is ignored for character keys on both sides of a comparison:
//! `Shift+q` is parsed as `Q`, and an event `Char('q') + SHIFT` is treated as
//! `Q`. With `Ctrl` or `Alt` the letter case is ignored (`Ctrl+Q` matches
//! `Ctrl+q` and `Ctrl+Shift+q`). For non-character keys (`F6`, `Enter`, ...)
//! modifiers must match exactly.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde::Deserialize;
use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    CursorUp,
    CursorDown,
    PageUp,
    PageDown,
    Home,
    End,
    Enter,
    Parent,
    SwitchPanel,
    /// The left panel becomes the active one.
    FocusLeft,
    /// The right panel becomes the active one.
    FocusRight,
    ToggleSelect,
    ToggleHidden,
    View,
    Edit,
    Copy,
    Move,
    Mkdir,
    /// An empty file in the panel's folder (Shift+F7).
    NewFile,
    Rename,
    Delete,
    /// Delete for good, skipping the trash (Shift+F8).
    DeletePermanent,
    TrashView,
    /// Select every item, or clear when all are (Ctrl+A).
    SelectAll,
    /// Trash view: select the items deleted more than N days ago (+).
    SelectOlder,
    /// Purge everything the trash view lists (F7 there).
    EmptyTrash,
    Menu,
    Help,
    Quit,
    QuitNoCd,
    /// Start hdir again, the panels where they are (HDIR-428).
    Restart,
    Undo,
    CommandLine,
    ToggleMode,
    ConnectLeft,
    ConnectRight,
    /// From a server panel back to this computer. No default key: `\\ R x`,
    /// the F9 menu, the file menu, or `exit` on the command line.
    LeaveServer,
    /// The drives and servers for the active panel.
    Locations,
    OpenWith,
    /// The favorite folders list (F11).
    Favorites,
    /// The folders visited in this run (F12).
    History,
    /// The directory tree view (Alt+F10).
    Tree,
    /// Find files by name / content under the panel's folder (Alt+F7).
    FindFiles,
    /// A name anywhere on this computer, by the system's index.
    FindComputer,
    /// Jump to a file anywhere below the panel's folder by a fuzzy name (Ctrl+P).
    FileJump,
    /// Search every command by name and run it (Ctrl+E).
    CommandPalette,
    /// Edit config.toml in the editor and read it again. No default key:
    /// the F9 menu, the leader menu `\ z e` or the palette.
    EditConfig,
    /// Read the active panel's folder again (Ctrl+F5; also `\ z r`, the F9
    /// menu and the palette).
    Reload,
    /// Manage command aliases synced to shell profiles (Alt+A).
    Aliases,
    /// Jump the panel to a favorite or often-visited folder, found by a
    /// fuzzy name (Alt+Z; hdir's own history and, if installed, zoxide).
    DirJump,
    /// Search results: show them in the active panel as one list.
    FeedPanel,
    /// Panel list of found files: go to the folder of the entry under the
    /// cursor.
    ShowFolder,
    /// Choose how the panel is sorted.
    Sort,
    /// Narrow the panel to the names matching a typed pattern.
    Filter,
    /// Select / unselect the files matching a pattern; invert the selection.
    SelectPattern,
    UnselectPattern,
    InvertSelect,
    /// Select / unselect the files with the cursor file's extension.
    SelectSameExt,
    UnselectSameExt,
    /// Show the properties of the cursor entry in a popup.
    Properties,
    /// Rename the selected items by a template, a counter and find / replace.
    MultiRename,
    /// Compare two files side by side.
    CompareFiles,
    /// Compare two folders and copy what differs.
    CompareDirs,
    /// Preview the cursor entry in the other panel's place (Total Commander's
    /// Quick View).
    QuickView,
    /// Give the preview (Quick View, Dev, info column) the whole screen, or
    /// take it back.
    PreviewFull,
    /// Show / hide the info column (preview and commands) right of the
    /// panels for this run. No default key: the leader menu `\ z t`.
    ThirdColumn,
    /// One panel or two, for this run. No default key: the leader menu `\ z p`.
    PanelCount,
    /// The mouse in a terminal on or off, for this run. No default key: the
    /// leader menu `\ z s`.
    ToggleMouse,
    /// Follow the cursor file as it grows (`tail -f`) in the other panel's
    /// place: open, switch to another file, or close (Shift+F3, Alt+V).
    FollowLog,
    /// Show what takes the disk space (ncdu style) in a tool window: open
    /// or close (Alt+B).
    DiskUsage,
    /// The system monitor (overview, system, processes, listening ports,
    /// connections, network) in a tool window: open or close (Alt+M). `ports`
    /// was its name when it showed only the listening ports.
    #[serde(alias = "ports")]
    Monitor,
    /// Look for what could be cleaned up in the Downloads folder (HDIR-255):
    /// the cleanup view. No default key: the leader menu `\ x j` or the
    /// palette.
    CleanDownloads,
    /// The cleanup view for the active panel's own (local) folder. No
    /// default key: the palette.
    CleanFolder,
    /// Check for a newer hdir and run the command that installs it (asks
    /// first). No default key: the leader menu `\ U` or the palette.
    Update,
    /// Suspend hdir and run btop (htop, top) on the terminal; on a server
    /// panel it runs there over `ssh -t`. No default key: the leader menu
    /// `\ x b` or the palette.
    SystemMonitor,
    /// The Docker containers pane (list, logs, start / stop / restart /
    /// remove, a shell in the container) in a tool window: open or close. On a server panel it is that server's docker. No default key:
    /// the leader menu `\ x k` or the palette.
    Docker,
    /// The systemd services pane (units of the system or the user, journal,
    /// start / stop / restart) in a tool window: open or close. On
    /// a server panel it is that server's systemd. No default key: the leader
    /// menu `\ x u` or the palette.
    Services,
    /// The installed packages (brew, apt, dnf, winget) in a tool window (again:
    /// close it). On a server panel they are that server's. No default key:
    /// the leader menu `\ x a` or the palette.
    Packages,
    /// The scheduled jobs pane (crontab) in a tool window (again: close it). No default key: the leader menu `\ x e` or the palette.
    Cron,
    /// The `.env` manager pane (view, filter, add, edit, delete, comment toggle) in a tool window (again: close it). Local folder only in Phase 1. No default key: the leader menu `\ x E` or the palette.
    Env,
    /// Companion TUI/CLI tools helper (`lazygit`, `lazydocker`, `rg`, `fd`, `zoxide`) in a tool window (again: close it). Local only in Phase 1. No default key: `\ x z` or the palette.
    CompanionTools,
    /// Shared server/folder wiki window (read-only Body & TOC tabs) in a tool window (again: close it). No default key: `\ x W` or the palette.
    Wiki,
    /// The deploy recipes (again: close it). No default key: the leader menu
    /// `\ x D` or the palette.
    Recipes,
    /// The window of the failure log (again: close it). No default key: the
    /// leader menu `\ x h` or the palette.
    FailureLog,
    /// The window of the journal of what was done (again: close it). No
    /// default key: the leader menu `\ x J` or the palette.
    Journal,
    /// The settings window (again: close it). No default key: the leader menu
    /// `\ z o` or the palette.
    Settings,
    /// The plugins of the config folder in a tool window (again: close it):
    /// a list, then the table of one. Local folder only. No default key: the
    /// leader menu `\ x +` or the palette.
    Plugins,
    /// The README that is built in, in the viewer. No default key: the leader
    /// menu `\ z ?`, the palette, or F2 in the help.
    Readme,
    /// The Git pane (the changed files of the folder's repository) in a tool
    /// window (again: close it). No default key: the leader menu
    /// `\ x g` or the palette.
    Git,
    /// Log follow pane: stop / resume following.
    FollowPause,
    /// Log follow pane: type a filter (a regular expression).
    FollowFilter,
    /// Log follow pane: full screen on / off.
    FollowFull,
    /// Switch the active panel to the next Classic column set.
    CycleColumns,
    /// Copy the full paths of the selection (or cursor entry) to the clipboard.
    CopyPath,
    /// Pack the selection (or cursor entry) into a .zip, .tar.gz or .7z archive
    /// (Alt+F5).
    Pack,
    /// Unpack the archive files chosen into folders, without opening them.
    Unpack,
    /// Toggle execute permission (+x / -x) on Unix targets.
    ToggleExec,
    /// Change Unix permission bits (chmod, with optional -R).
    Chmod,
    /// Change Unix owner / group (chown, with optional -R).
    Chown,
    /// Create a symbolic link (ln -s) on Unix targets.
    MakeSymlink,
    /// Compute SHA-256 and MD5 checksums for the cursor file on a background worker.
    Checksum,
    /// Compare SHA-256 and MD5 checksums of the left and right cursor files.
    CompareChecksum,
    /// Open the active panel's folder in the configured (or default) IDE.
    OpenIde,
    /// Open a new terminal window at the active panel's folder.
    OpenTerminal,
    /// The user's own shell in the active panel's folder, in this terminal;
    /// `exit` comes back.
    Subshell,
    /// The user's own shell in the other panel's place: open it, go to it,
    /// or hide it (HDIR-401).
    PanelShell,
    /// Open a menu to copy paths in another format (absolute, relative, name, remote host:/path) and separator.
    CopyPathMenu,
    /// The menu of the entry under the cursor (or of the selected ones),
    /// beside it (`|`).
    ContextMenu,
    /// Folder compare: plan a copy to the right / to the left, skip a row,
    /// clear its plan, run the plan.
    DirToRight,
    DirToLeft,
    DirSkip,
    DirClear,
    DirApply,
    /// Folder compare: show / hide a group of rows.
    DirShowOnlyLeft,
    DirShowOnlyRight,
    DirShowSame,
    DirShowNewer,
    DirShowDiffer,
    /// Folder compare: look into subfolders / compare the bytes of files.
    DirSubdirs,
    DirContent,
    /// Compare view: jump to the next / previous changed block.
    NextHunk,
    PrevHunk,
    /// Compare view: show only the changed blocks and their neighbours.
    ToggleEqual,
    /// Viewer: formatted Markdown / its source.
    ToggleMarkdown,
    /// Viewer / Follow: toggle or cycle JSON Lines (NDJSON) formatted view.
    ToggleJson,
    /// Viewer: toggle masking of secret `.env` values.
    ToggleEnvMask,
    /// Tree: open / close the folder under the cursor.
    Expand,
    Collapse,
    /// Tree: open / close every folder below the one under the cursor.
    ExpandAll,
    CollapseAll,
    CancelJob,
    /// The list of copy / move / delete jobs: running, waiting, finished.
    JobList,
    /// Go to the home folder (the server's own on a remote panel).
    GoHome,
    /// Type a path and go there: a folder is entered, a file's folder is
    /// entered with the cursor on the file (Ctrl+G).
    GoToPath,
    /// Viewer: horizontal scroll.
    ScrollLeft,
    ScrollRight,
    /// Viewer: start a forward search / jump to the next match.
    Search,
    SearchNext,
    /// File search results: search again reading the text as a regular
    /// expression, or as plain text (Alt+R).
    SearchRegex,
    /// File search results: search again with case mattering, or not (Alt+C).
    SearchCase,
    /// Favorites list: move the entry up / down, put a separator below it,
    /// add the current folder under a label.
    ItemUp,
    ItemDown,
    Separator,
    AddLabeled,
    /// Favorites list: add the left + right folders as one pair (the
    /// second asks for a label first).
    AddPair,
    AddPairLabeled,
    /// Panel: go to favorite number 1-9 without opening the list.
    Hotlist1,
    Hotlist2,
    Hotlist3,
    Hotlist4,
    Hotlist5,
    Hotlist6,
    Hotlist7,
    Hotlist8,
    Hotlist9,
    /// Dialog: accept.
    Confirm,
    /// Dialog/menu: dismiss.
    Cancel,
}

impl Action {
    /// `Hotlist1`..`Hotlist9`: the favorite number they go to.
    pub fn hotlist_number(self) -> Option<usize> {
        use Action::*;
        [
            Hotlist1, Hotlist2, Hotlist3, Hotlist4, Hotlist5, Hotlist6, Hotlist7, Hotlist8,
            Hotlist9,
        ]
        .iter()
        .position(|a| *a == self)
        .map(|i| i + 1)
    }

    /// The snake_case name `config.toml` uses for this action (the inverse
    /// of [`Action::from_name`]).
    pub fn name(self) -> String {
        match serde_json::to_value(self) {
            Ok(serde_json::Value::String(s)) => s,
            _ => String::new(),
        }
    }

    /// Parse a snake_case action name (as used in config files).
    pub fn from_name(s: &str) -> Option<Action> {
        use serde::de::IntoDeserializer;
        let d: serde::de::value::StrDeserializer<'_, serde::de::value::Error> =
            s.into_deserializer();
        Action::deserialize(d).ok()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Context {
    Panel,
    Viewer,
    Dialog,
    Menu,
    Trash,
    Tree,
    /// The results of a file search.
    Search,
    /// The side-by-side file compare.
    Compare,
    /// The folder compare.
    DirCompare,
    /// The log follow pane.
    Follow,
    /// The lists below have no key table of their own: their keys are fixed
    /// or come from the panel's or the menu's table. They name their leader
    /// menus (HDIR-266).
    Cleanup,
    Docker,
    Services,
    Packages,
    /// The scheduled jobs pane.
    Cron,
    /// The `.env` manager pane.
    Env,
    /// The companion tools pane.
    Companion,
    /// The shared wiki pane.
    Wiki,
    /// The window of the plugins.
    Plugin,
    /// The Git pane.
    Git,
    /// The shell in a panel's place: every key but the leader is its own.
    Shell,
    Favorites,
    Aliases,
    /// The drives and servers list: only its leader menu (its keys are the
    /// menu context's).
    Locations,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeySpec {
    pub code: KeyCode,
    pub mods: KeyModifiers,
}

fn map_char(c: char, upper: bool) -> char {
    let mut it: Box<dyn Iterator<Item = char>> = if upper {
        Box::new(c.to_uppercase())
    } else {
        Box::new(c.to_lowercase())
    };
    match (it.next(), it.next()) {
        (Some(x), None) => x,
        _ => c,
    }
}

/// See the module docs ("Character normalization").
fn normalize(code: KeyCode, mods: KeyModifiers) -> (KeyCode, KeyModifiers) {
    let KeyCode::Char(c) = code else {
        return (code, mods);
    };
    let shift = mods.contains(KeyModifiers::SHIFT);
    let mods = mods - KeyModifiers::SHIFT;
    let c = if mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
        map_char(c, false)
    } else if shift {
        map_char(c, true)
    } else {
        c
    };
    (KeyCode::Char(c), mods)
}

fn parse_key_name(s: &str) -> Result<KeyCode, String> {
    let mut chars = s.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        return Ok(KeyCode::Char(c));
    }
    let lower = s.to_lowercase();
    let code = match lower.as_str() {
        "enter" | "return" => KeyCode::Enter,
        "esc" | "escape" => KeyCode::Esc,
        "tab" => KeyCode::Tab,
        "backspace" => KeyCode::Backspace,
        "delete" | "del" => KeyCode::Delete,
        "insert" | "ins" => KeyCode::Insert,
        "home" => KeyCode::Home,
        "end" => KeyCode::End,
        "pageup" | "pgup" => KeyCode::PageUp,
        "pagedown" | "pgdn" | "pgdown" => KeyCode::PageDown,
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        "space" => KeyCode::Char(' '),
        other => {
            let n = other
                .strip_prefix('f')
                .and_then(|d| d.parse::<u8>().ok())
                .filter(|n| (1..=24).contains(n));
            match n {
                Some(n) => KeyCode::F(n),
                None => return Err(format!("unknown key '{s}'")),
            }
        }
    };
    Ok(code)
}

impl FromStr for KeySpec {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        let mut rest = s.trim();
        let mut mods = KeyModifiers::NONE;
        while let Some((head, tail)) = rest.split_once('+')
            && !tail.is_empty()
        {
            mods |= match head.to_lowercase().as_str() {
                "ctrl" | "control" => KeyModifiers::CONTROL,
                // (what a Mac's keyboard calls it, on every computer: the
                // settings may come from another one)
                "alt" | "opt" | "option" => KeyModifiers::ALT,
                "shift" => KeyModifiers::SHIFT,
                _ => return Err(format!("unknown modifier '{head}' in '{s}'")),
            };
            rest = tail;
        }
        if rest.is_empty() {
            return Err("empty key".into());
        }
        let code = parse_key_name(rest)?;
        let (code, mods) = normalize(code, mods);
        Ok(KeySpec { code, mods })
    }
}

/// Whether the keys are called as on a Mac. The tests say so themselves: their
/// texts are the same everywhere.
#[cfg(not(test))]
fn mac_names() -> bool {
    cfg!(target_os = "macos")
}

#[cfg(test)]
fn mac_names() -> bool {
    MAC_NAMES.get()
}

#[cfg(test)]
thread_local! {
    static MAC_NAMES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `f` with the keys called as on a Mac.
#[cfg(test)]
pub(crate) fn with_mac_names<R>(f: impl FnOnce() -> R) -> R {
    struct Back(bool);
    impl Drop for Back {
        fn drop(&mut self) {
            MAC_NAMES.set(self.0);
        }
    }
    let _back = Back(MAC_NAMES.replace(true));
    f()
}

/// The name of the Alt key: a Mac's keyboard says `option` there. As long as
/// `Alt`, so that no table and no line gets wider.
pub fn alt_name() -> &'static str {
    if mac_names() { "Opt" } else { "Alt" }
}

/// A text of hdir's own that names keys, with [`alt_name`]. Not for a text
/// that holds a name of the user's.
pub fn with_key_names(text: &'static str) -> Cow<'static, str> {
    if mac_names() && text.contains("Alt") {
        return text.replace("Alt", alt_name()).into();
    }
    text.into()
}

impl fmt::Display for KeySpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.mods.contains(KeyModifiers::CONTROL) {
            f.write_str("Ctrl+")?;
        }
        if self.mods.contains(KeyModifiers::ALT) {
            write!(f, "{}+", alt_name())?;
        }
        if self.mods.contains(KeyModifiers::SHIFT) {
            f.write_str("Shift+")?;
        }
        match self.code {
            KeyCode::Char(' ') => f.write_str("Space"),
            KeyCode::Char(c) => {
                let c = if self
                    .mods
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                {
                    map_char(c, true)
                } else {
                    c
                };
                write!(f, "{c}")
            }
            KeyCode::F(n) => write!(f, "F{n}"),
            KeyCode::Enter => f.write_str("Enter"),
            KeyCode::Esc => f.write_str("Esc"),
            KeyCode::Tab => f.write_str("Tab"),
            KeyCode::Backspace => f.write_str("Backspace"),
            KeyCode::Delete => f.write_str("Delete"),
            KeyCode::Insert => f.write_str("Insert"),
            KeyCode::Home => f.write_str("Home"),
            KeyCode::End => f.write_str("End"),
            KeyCode::PageUp => f.write_str("PageUp"),
            KeyCode::PageDown => f.write_str("PageDown"),
            KeyCode::Up => f.write_str("Up"),
            KeyCode::Down => f.write_str("Down"),
            KeyCode::Left => f.write_str("Left"),
            KeyCode::Right => f.write_str("Right"),
            other => write!(f, "{other:?}"),
        }
    }
}

impl KeySpec {
    pub fn matches(&self, ev: &KeyEvent) -> bool {
        normalize(self.code, self.mods) == normalize(ev.code, ev.modifiers)
    }
}

#[derive(Debug, Clone, Default)]
pub struct Keymap {
    maps: HashMap<Context, Vec<(KeySpec, Action)>>,
}

use Action as A;

const MDIR_PANEL: &[(Action, &[&str])] = &[
    (A::CursorUp, &["Up"]),
    (A::CursorDown, &["Down"]),
    (A::PageUp, &["PageUp"]),
    (A::PageDown, &["PageDown"]),
    (A::Home, &["Home"]),
    (A::End, &["End"]),
    (A::Enter, &["Enter"]),
    (A::Parent, &["Backspace"]),
    (A::SwitchPanel, &["Tab"]),
    (A::FocusLeft, &["Left"]),
    (A::FocusRight, &["Right"]),
    (A::ToggleSelect, &["Space", "Insert"]),
    (A::ToggleHidden, &["."]),
    (A::View, &["F3", "Alt+3"]),
    (A::Edit, &["F4", "Alt+4"]),
    (A::Copy, &["F5", "Alt+5"]),
    (A::Move, &["F6", "Alt+6"]),
    (A::Mkdir, &["F7", "Alt+7"]),
    (A::NewFile, &["Shift+F7"]),
    (A::Rename, &["F2", "Shift+F6", "Alt+2"]),
    (A::Delete, &["F8", "Alt+8", "Delete"]),
    (A::DeletePermanent, &["Shift+F8", "Shift+Delete"]),
    (A::TrashView, &["Alt+F8"]),
    (A::Menu, &["F9", "Alt+9"]),
    (A::Help, &["F1", "Alt+1"]),
    (A::Quit, &["F10", "q", "Alt+0"]),
    (A::QuitNoCd, &["Shift+F10", "Ctrl+X"]),
    (A::Undo, &["Ctrl+Z"]),
    (A::CommandLine, &[":"]),
    (A::ToggleMode, &["Ctrl+T"]),
    (A::ConnectLeft, &["Alt+F1"]),
    (A::ConnectRight, &["Alt+F2"]),
    (A::OpenWith, &["Shift+Enter", "Ctrl+O"]),
    (A::Favorites, &["F11", "Alt+D"]),
    (A::History, &["F12", "Alt+H"]),
    (A::Tree, &["Alt+F10", "Alt+T"]),
    (A::FindFiles, &["Alt+F7", "Alt+G"]),
    (A::ShowFolder, &["Alt+O"]),
    // The vim preset keeps Ctrl+P for the menu (it replaces this key), and
    // jumps with Alt+P.
    (A::FileJump, &["Ctrl+P", "Alt+P"]),
    // Ctrl+E reaches every terminal (Ctrl+Shift+P is Windows Terminal's own
    // palette and is not told apart from Ctrl+P elsewhere); Alt+X is Emacs'
    // M-x, for terminals that send Alt.
    (A::CommandPalette, &["Ctrl+E", "Alt+X"]),
    (A::DirJump, &["Alt+Z", "Ctrl+N"]),
    (A::Sort, &["Ctrl+S", "Alt+S"]),
    (A::Filter, &["Ctrl+F", "Alt+F"]),
    (A::MultiRename, &["Ctrl+R", "Alt+R"]),
    (A::CompareFiles, &["Ctrl+K", "Alt+K"]),
    (A::CompareDirs, &["Ctrl+Y", "Alt+Y"]),
    (A::QuickView, &["Ctrl+Q", "Alt+Q"]),
    (A::PreviewFull, &["f"]),
    (A::FollowLog, &["Shift+F3", "Alt+V"]),
    (A::DiskUsage, &["Alt+B"]),
    (A::Monitor, &["Alt+M"]),
    (A::CycleColumns, &["Ctrl+L", "Alt+L"]),
    (A::CopyPath, &["Ctrl+Insert", "Alt+C"]),
    (A::Pack, &["Alt+F5"]),
    (A::OpenIde, &["Alt+E"]),
    (A::OpenTerminal, &["Alt+N"]),
    (A::CopyPathMenu, &["Alt+W"]),
    // it reaches every terminal, and is the same with a Korean input source
    (A::ContextMenu, &["|"]),
    // Hotlist1..Hotlist9 have no default key: Ctrl+digit is not sent by
    // legacy terminals (Ctrl+3 is Esc, Ctrl+8 is Backspace) and Alt+digit
    // is taken. Bind them under [keys.bind] to a key your terminal sends.
    (A::SelectPattern, &["+"]),
    (A::UnselectPattern, &["-"]),
    (A::InvertSelect, &["*"]),
    (A::SelectAll, &["Ctrl+A"]),
    (A::SelectSameExt, &["Alt+="]),
    (A::UnselectSameExt, &["Alt+-"]),
    (A::CancelJob, &["Esc"]),
    (A::JobList, &["Alt+J"]),
    (A::Aliases, &["Alt+A"]),
    // Ctrl+R is the batch rename and F5 is Copy
    (A::Reload, &["Ctrl+F5"]),
];

/// `~` goes home and Ctrl+G asks for a path to go to, in every preset.
const GO_HOME_KEYS: &[(Action, &[&str])] = &[(A::GoHome, &["~"]), (A::GoToPath, &["Ctrl+G"])];

/// The properties popup, the same in every preset: Alt+I first (Windows
/// Terminal keeps Alt+Enter for full screen).
const PROPERTIES_KEYS: &[(Action, &[&str])] = &[(A::Properties, &["Alt+I", "Alt+Enter"])];

const MDIR_VIEWER: &[(Action, &[&str])] = &[
    (A::CursorUp, &["Up"]),
    (A::CursorDown, &["Down"]),
    (A::PageUp, &["PageUp"]),
    (A::PageDown, &["PageDown", "Space"]),
    (A::Home, &["Home"]),
    (A::End, &["End"]),
    (A::ScrollLeft, &["Left"]),
    (A::ScrollRight, &["Right"]),
    (A::Search, &["/"]),
    (A::SearchNext, &["n"]),
    (A::ToggleMarkdown, &["m"]),
    (A::ToggleJson, &["J"]),
    (A::ToggleEnvMask, &["v"]),
    // `&` as in a followed log, where `f` is the size
    (A::FollowFilter, &["f", "Ctrl+F", "&"]),
    (A::Edit, &["F4"]),
    (A::Help, &["F1"]),
    (A::Quit, &["Esc", "q", "F3", "F10"]),
];

const MDIR_DIALOG: &[(Action, &[&str])] = &[(A::Confirm, &["Enter"]), (A::Cancel, &["Esc"])];

const MDIR_MENU: &[(Action, &[&str])] = &[
    (A::CursorUp, &["Up"]),
    (A::CursorDown, &["Down"]),
    (A::Home, &["Home"]),
    (A::End, &["End"]),
    (A::Delete, &["Delete", "F8"]),
    (A::Enter, &["Enter"]),
    // the favorites list
    (A::Rename, &["F2", "r"]),
    (A::ItemUp, &["Shift+Up", "Alt+Up"]),
    (A::ItemDown, &["Shift+Down", "Alt+Down"]),
    (A::Separator, &["-"]),
    (A::AddLabeled, &["a", "Shift+Enter"]),
    (A::AddPair, &["p"]),
    (A::AddPairLabeled, &["P"]),
    // the aliases list: leave it and type the alias into the command line
    (A::CommandLine, &[":"]),
    // the servers of the drives and servers list: their file in the editor
    (A::Edit, &["F4"]),
    (A::Cancel, &["Esc", "F9"]),
];

const MDIR_TRASH: &[(Action, &[&str])] = &[
    (A::CursorUp, &["Up"]),
    (A::CursorDown, &["Down"]),
    (A::PageUp, &["PageUp"]),
    (A::PageDown, &["PageDown"]),
    (A::Home, &["Home"]),
    (A::End, &["End"]),
    (A::Enter, &["Enter"]),
    (A::Copy, &["F5"]),
    (A::Delete, &["F8", "Delete"]),
    (A::EmptyTrash, &["F7"]),
    (A::SelectAll, &["Ctrl+A"]),
    // a plain sign: no multiplexer takes it and no input method composes it
    (A::SelectOlder, &["+"]),
    // the panel's sort keys: newest / largest first
    (A::Sort, &["Ctrl+S", "Alt+S"]),
    // the trash view only has the permanent delete: the same as F8 there
    (A::DeletePermanent, &["Shift+F8", "Shift+Delete"]),
    (A::Parent, &["Backspace"]),
    (A::Cancel, &["Esc"]),
    (A::SwitchPanel, &["Tab"]),
    (A::FocusLeft, &["Left"]),
    (A::FocusRight, &["Right"]),
    (A::ToggleSelect, &["Space", "Insert"]),
    (A::TrashView, &["Alt+F8"]),
    (A::QuickView, &["Ctrl+Q", "Alt+Q"]),
    // closes an open pane there, or says why there is none to open
    (A::FollowLog, &["Shift+F3", "Alt+V"]),
    (A::ContextMenu, &["|"]),
    // the trash view says it cannot open the palette
    (A::CommandPalette, &["Ctrl+E", "Alt+X"]),
    (A::JobList, &["Alt+J"]),
    (A::Quit, &["F10", "q"]),
    (A::QuitNoCd, &["Shift+F10", "Ctrl+X"]),
];

/// Extra single-key bindings layered on top of mdir for the vim preset.
pub(crate) const VIM_PANEL: &[(Action, &[&str])] = &[
    (A::CursorDown, &["j"]),
    (A::CursorUp, &["k"]),
    (A::Parent, &["h"]),
    (A::Enter, &["l"]),
    (A::Home, &["g"]),
    (A::End, &["G"]),
    (A::PageDown, &["Ctrl+D"]),
    (A::PageUp, &["Ctrl+U"]),
    (A::View, &["v"]),
    (A::Edit, &["e"]),
    (A::Copy, &["y"]),
    (A::Move, &["m"]),
    (A::Mkdir, &["a"]),
    (A::Delete, &["d"]),
    (A::Rename, &["r"]),
    (A::TrashView, &["T"]),
    (A::Undo, &["u"]),
    (A::Help, &["?"]),
    (A::Menu, &["Ctrl+P"]),
    (A::CommandLine, &[":"]),
    (A::Quit, &["q"]),
];

const MDIR_TREE: &[(Action, &[&str])] = &[
    (A::CursorUp, &["Up"]),
    (A::CursorDown, &["Down"]),
    (A::PageUp, &["PageUp"]),
    (A::PageDown, &["PageDown"]),
    // the next of the lists: the tree, the favorites, the recent folders
    (A::SwitchPanel, &["Tab"]),
    // the top folder; `\\` first, as the hint shows it (a Korean keyboard
    // may send the won sign for it)
    (A::Home, &["\\", "Home", "₩"]),
    (A::End, &["End"]),
    (A::Expand, &["Right", "+"]),
    (A::Collapse, &["Left", "-"]),
    // one level up, whatever is open (the tree's own Parent, not a panel's)
    (A::Parent, &["Backspace"]),
    (A::ExpandAll, &["*"]),
    (A::CollapseAll, &["_"]),
    (A::Locations, &["u"]),
    (A::Search, &["/", "Ctrl+F"]),
    (A::Enter, &["Enter"]),
    (A::Cancel, &["Esc", "Alt+F10"]),
];

const MDIR_SEARCH: &[(Action, &[&str])] = &[
    (A::CursorUp, &["Up"]),
    (A::CursorDown, &["Down"]),
    (A::PageUp, &["PageUp"]),
    (A::PageDown, &["PageDown"]),
    (A::Home, &["Home"]),
    (A::End, &["End"]),
    (A::Enter, &["Enter"]),
    (A::View, &["F3"]),
    (A::Edit, &["F4"]),
    (A::FeedPanel, &["Tab", "Alt+L"]),
    (A::SearchRegex, &["Alt+R"]),
    (A::SearchCase, &["Alt+C"]),
    (A::ShowFolder, &["Alt+O"]),
    (A::QuickView, &["Ctrl+Q", "Alt+Q"]),
    (A::Cancel, &["Esc"]),
];

const MDIR_COMPARE: &[(Action, &[&str])] = &[
    (A::CursorUp, &["Up"]),
    (A::CursorDown, &["Down"]),
    (A::PageUp, &["PageUp"]),
    (A::PageDown, &["PageDown", "Space"]),
    (A::Home, &["Home"]),
    (A::End, &["End"]),
    (A::NextHunk, &["n", "F7"]),
    (A::PrevHunk, &["p", "Shift+F7"]),
    (A::ToggleEqual, &["e"]),
    (A::Cancel, &["Esc"]),
    (A::Quit, &["q", "F10"]),
];

const MDIR_FOLLOW: &[(Action, &[&str])] = &[
    (A::CursorUp, &["Up"]),
    (A::CursorDown, &["Down"]),
    (A::PageUp, &["PageUp"]),
    (A::PageDown, &["PageDown"]),
    (A::Home, &["Home"]),
    (A::End, &["End"]),
    (A::ScrollLeft, &["Left"]),
    (A::ScrollRight, &["Right"]),
    (A::FollowPause, &["Space"]),
    (A::Search, &["/"]),
    // Ctrl too: a Korean keyboard composes the plain letter
    (A::SearchNext, &["n", "Ctrl+N"]),
    // `&` as in less: some terminals pass no Ctrl
    (A::FollowFilter, &["&", "Ctrl+F"]),
    (A::ToggleJson, &["J"]),
    (A::FollowFull, &["f", "Enter", "F3"]),
    (A::SwitchPanel, &["Tab"]),
    (A::Cancel, &["Esc"]),
    (A::Quit, &["q", "F10"]),
    (A::FollowLog, &["Shift+F3", "Alt+V"]),
];

const MDIR_DIRCOMPARE: &[(Action, &[&str])] = &[
    (A::CursorUp, &["Up"]),
    (A::CursorDown, &["Down"]),
    (A::PageUp, &["PageUp"]),
    (A::PageDown, &["PageDown"]),
    (A::Home, &["Home"]),
    (A::End, &["End"]),
    (A::DirToRight, &["Right"]),
    (A::DirToLeft, &["Left"]),
    (A::DirSkip, &["Space"]),
    (A::DirClear, &["=", "Delete"]),
    (A::DirApply, &["F5", "Enter"]),
    (A::DirShowOnlyLeft, &["1"]),
    (A::DirShowOnlyRight, &["2"]),
    (A::DirShowSame, &["3"]),
    (A::DirShowNewer, &["4"]),
    (A::DirShowDiffer, &["5"]),
    (A::DirSubdirs, &["s"]),
    (A::DirContent, &["c"]),
    (A::ToggleHidden, &["."]),
    (A::Cancel, &["Esc"]),
    (A::Quit, &["q", "F10"]),
];

const VIM_DIRCOMPARE: &[(Action, &[&str])] = &[(A::DirToLeft, &["h"]), (A::DirToRight, &["l"])];

const VIM_TREE: &[(Action, &[&str])] = &[(A::Collapse, &["h"]), (A::Expand, &["l"])];

const VIM_LIST: &[(Action, &[&str])] = &[
    (A::CursorDown, &["j"]),
    (A::CursorUp, &["k"]),
    (A::Home, &["g"]),
    (A::End, &["G"]),
];

/// The built-in presets `[keys] preset` names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    Mdir,
    Vim,
}

impl Preset {
    /// A preset by name, in any case.
    pub fn parse(name: &str) -> Option<Preset> {
        match name.to_lowercase().as_str() {
            "mdir" => Some(Preset::Mdir),
            "vim" => Some(Preset::Vim),
            _ => None,
        }
    }

    /// The preset in force for this setting: `mdir` when it is not set or
    /// names none.
    pub fn of(name: Option<&str>) -> Preset {
        name.and_then(Preset::parse).unwrap_or(Preset::Mdir)
    }
}

impl Keymap {
    /// Insert `key -> action` in `ctx`, replacing any existing binding of `key`.
    fn insert(&mut self, ctx: Context, key: KeySpec, action: Action) {
        let list = self.maps.entry(ctx).or_default();
        list.retain(|(k, _)| *k != key);
        list.push((key, action));
    }

    fn add_table(&mut self, ctx: Context, table: &[(Action, &[&str])]) {
        for (action, keys) in table {
            for k in *keys {
                let spec = k.parse().expect("built-in key string");
                self.insert(ctx, spec, *action);
            }
        }
    }

    /// Built-in preset by name (case-insensitive): `mdir` or `vim`.
    pub fn preset(name: &str) -> Option<Keymap> {
        let preset = Preset::parse(name)?;
        let mut km = Keymap::default();
        km.add_table(Context::Panel, MDIR_PANEL);
        km.add_table(Context::Viewer, MDIR_VIEWER);
        km.add_table(Context::Dialog, MDIR_DIALOG);
        km.add_table(Context::Menu, MDIR_MENU);
        km.add_table(Context::Trash, MDIR_TRASH);
        km.add_table(Context::Tree, MDIR_TREE);
        km.add_table(Context::Search, MDIR_SEARCH);
        km.add_table(Context::Compare, MDIR_COMPARE);
        km.add_table(Context::DirCompare, MDIR_DIRCOMPARE);
        km.add_table(Context::Follow, MDIR_FOLLOW);
        km.add_table(Context::Panel, PROPERTIES_KEYS);
        km.add_table(Context::Panel, GO_HOME_KEYS);
        match preset {
            Preset::Mdir => Some(km),
            Preset::Vim => {
                km.add_table(Context::Panel, VIM_PANEL);
                km.add_table(Context::Viewer, VIM_LIST);
                km.add_table(Context::Menu, VIM_LIST);
                km.add_table(Context::Trash, VIM_LIST);
                km.add_table(Context::Tree, VIM_LIST);
                km.add_table(Context::Search, VIM_LIST);
                km.add_table(Context::Compare, VIM_LIST);
                km.add_table(Context::DirCompare, VIM_LIST);
                km.add_table(Context::Follow, VIM_LIST);
                km.add_table(Context::DirCompare, VIM_DIRCOMPARE);
                km.add_table(Context::Tree, VIM_TREE);
                Some(km)
            }
        }
    }

    pub fn lookup(&self, ctx: Context, ev: &KeyEvent) -> Option<Action> {
        self.maps
            .get(&ctx)?
            .iter()
            .find(|(k, _)| k.matches(ev))
            .map(|(_, a)| *a)
    }

    /// Whether the key does something anywhere.
    pub fn binds(&self, ev: &KeyEvent) -> bool {
        let mut all = self.maps.values().flatten();
        all.any(|(spec, _)| spec.matches(ev))
    }

    /// All keys bound to `action` in `ctx`, in binding order.
    pub fn keys_for(&self, ctx: Context, action: Action) -> Vec<KeySpec> {
        self.maps
            .get(&ctx)
            .map(|l| {
                l.iter()
                    .filter(|(_, a)| *a == action)
                    .map(|(k, _)| *k)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Every binding of `ctx`, in binding order.
    pub fn bindings(&self, ctx: Context) -> &[(KeySpec, Action)] {
        self.maps.get(&ctx).map_or(&[], Vec::as_slice)
    }

    /// `("F5, Alt+5", Copy)` rows for the help screen, one per bound action.
    pub fn describe(&self, ctx: Context) -> Vec<(String, Action)> {
        let mut order: Vec<Action> = Vec::new();
        if let Some(list) = self.maps.get(&ctx) {
            for (_, a) in list {
                if !order.contains(a) {
                    order.push(*a);
                }
            }
        }
        order
            .into_iter()
            .map(|a| {
                let keys: Vec<String> = self
                    .keys_for(ctx, a)
                    .iter()
                    .map(ToString::to_string)
                    .collect();
                (keys.join(", "), a)
            })
            .collect()
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum StringOrVec {
    One(String),
    Many(Vec<String>),
}

/// The `[keys]` table of `config.toml`. `[keys.bind]` is the panel context.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct KeysConfig {
    pub preset: Option<String>,
    pub bind: HashMap<String, StringOrVec>,
    pub viewer: HashMap<String, StringOrVec>,
    pub dialog: HashMap<String, StringOrVec>,
    pub menu: HashMap<String, StringOrVec>,
    pub trash: HashMap<String, StringOrVec>,
    pub tree: HashMap<String, StringOrVec>,
    pub search: HashMap<String, StringOrVec>,
    pub compare: HashMap<String, StringOrVec>,
    pub dircompare: HashMap<String, StringOrVec>,
    pub follow: HashMap<String, StringOrVec>,
    /// `[keys.leader]` (the panel's leader menu: entries and groups) or, as a
    /// plain string / list, the leader key itself; read by [`crate::leader`].
    pub leader: Option<toml::Value>,
    /// `leader_key = "\\"`, `[]` or `"none"`: the key that opens the menu.
    pub leader_key: Option<toml::Value>,
    /// `[keys.leader_trash]`, `[keys.leader_viewer]`...: the other menus.
    pub leader_trash: Option<toml::Value>,
    pub leader_viewer: Option<toml::Value>,
    pub leader_search: Option<toml::Value>,
    pub leader_cleanup: Option<toml::Value>,
    pub leader_docker: Option<toml::Value>,
    pub leader_services: Option<toml::Value>,
    pub leader_packages: Option<toml::Value>,
    pub leader_cron: Option<toml::Value>,
    pub leader_env: Option<toml::Value>,
    pub leader_companion: Option<toml::Value>,
    pub leader_wiki: Option<toml::Value>,
    pub leader_plugin: Option<toml::Value>,
    pub leader_git: Option<toml::Value>,
    pub leader_shell: Option<toml::Value>,
    pub leader_favorites: Option<toml::Value>,
    pub leader_aliases: Option<toml::Value>,
    pub leader_locations: Option<toml::Value>,
}

/// Dialog keys that can never be removed or rebound (prevents lock-out).
const DIALOG_LOCKED: &[(&str, Action)] = &[("Esc", Action::Cancel), ("Enter", Action::Confirm)];

fn locked_action(key: &KeySpec) -> Option<Action> {
    DIALOG_LOCKED
        .iter()
        .find(|(k, _)| k.parse::<KeySpec>().ok().as_ref() == Some(key))
        .map(|(_, a)| *a)
}

fn apply_section(
    km: &mut Keymap,
    ctx: Context,
    section_name: &str,
    section: &HashMap<String, StringOrVec>,
    warns: &mut Vec<String>,
) {
    let mut names: Vec<&String> = section.keys().collect();
    names.sort();
    let mut wanted: Vec<(&String, Action, Vec<KeySpec>)> = Vec::new();
    for name in names {
        let Some(action) = Action::from_name(name) else {
            warns.push(format!("[{section_name}] unknown action '{name}' ignored"));
            continue;
        };
        // an old name of an action (`ports`) gives way to its current one
        // (`monitor`) when both are set
        if *name != action.name() && section.contains_key(&action.name()) {
            warns.push(format!(
                "[{section_name}] '{name}' ignored: '{}' is set too",
                action.name()
            ));
            continue;
        }
        let raw: Vec<&str> = match &section[name] {
            StringOrVec::One(s) => vec![s.as_str()],
            StringOrVec::Many(v) => v.iter().map(String::as_str).collect(),
        };
        let mut specs: Vec<KeySpec> = Vec::new();
        let mut bad = 0;
        for r in raw {
            match r.parse::<KeySpec>() {
                Ok(k) => {
                    if !specs.contains(&k) {
                        specs.push(k);
                    }
                }
                Err(e) => {
                    bad += 1;
                    warns.push(format!("[{section_name}] {name}: invalid key '{r}' ({e})"));
                }
            }
        }
        if specs.is_empty() && bad > 0 {
            continue; // nothing usable: keep the preset binding
        }
        wanted.push((name, action, specs));
    }
    let list = km.maps.entry(ctx).or_default();
    // every configured action first gives up its default keys, so a key moved
    // from one action to another is not a conflict whatever their names
    list.retain(|(_, a)| !wanted.iter().any(|(_, w, _)| w == a));
    for (name, action, specs) in wanted {
        for k in specs {
            if ctx == Context::Dialog
                && let Some(locked) = locked_action(&k)
                && locked != action
            {
                warns.push(format!(
                    "[{section_name}] {name}: key '{k}' is locked in dialogs and cannot be rebound"
                ));
                continue;
            }
            if let Some(pos) = list.iter().position(|(o, _)| *o == k) {
                warns.push(format!(
                    "[{section_name}] key '{k}' bound to both {:?} and {action:?}; using {action:?}",
                    list[pos].1
                ));
                list.remove(pos);
            }
            list.push((k, action));
        }
    }
    if ctx == Context::Dialog {
        let list = km.maps.entry(ctx).or_default();
        for (key, action) in DIALOG_LOCKED {
            let spec: KeySpec = key.parse().expect("built-in key string");
            if !list.contains(&(spec, *action)) {
                warns.push(format!(
                    "[{section_name}] key '{spec}' is locked to {action:?} in dialogs; restored"
                ));
                list.retain(|(k, _)| *k != spec);
                list.push((spec, *action));
            }
        }
    }
}

/// Build the effective keymap from config. Problems never abort: they yield
/// warnings (for the status line) and the offending entry is ignored.
pub fn build(cfg: &KeysConfig) -> (Keymap, Vec<String>) {
    let mut warns = Vec::new();
    let mut km = match cfg.preset.as_deref() {
        None => Keymap::preset("mdir"),
        Some(name) => Keymap::preset(name).or_else(|| {
            warns.push(format!("[keys] unknown preset '{name}'; using 'mdir'"));
            Keymap::preset("mdir")
        }),
    }
    .expect("mdir preset exists");
    let sections = [
        (Context::Panel, "keys.bind", &cfg.bind),
        (Context::Viewer, "keys.viewer", &cfg.viewer),
        (Context::Dialog, "keys.dialog", &cfg.dialog),
        (Context::Menu, "keys.menu", &cfg.menu),
        (Context::Trash, "keys.trash", &cfg.trash),
        (Context::Tree, "keys.tree", &cfg.tree),
        (Context::Search, "keys.search", &cfg.search),
        (Context::Compare, "keys.compare", &cfg.compare),
        (Context::DirCompare, "keys.dircompare", &cfg.dircompare),
        (Context::Follow, "keys.follow", &cfg.follow),
    ];
    for (ctx, name, section) in sections {
        apply_section(&mut km, ctx, name, section, &mut warns);
    }
    // The trash view follows the panel's Quick View and log follow keys
    // unless it has its own.
    for (name, action) in [
        ("quick_view", Action::QuickView),
        ("preview_full", Action::PreviewFull),
        ("follow_log", Action::FollowLog),
    ] {
        if cfg.bind.contains_key(name) && !cfg.trash.contains_key(name) {
            let keys = km.keys_for(Context::Panel, action);
            let list = km.maps.entry(Context::Trash).or_default();
            list.retain(|(_, a)| *a != action);
            for k in keys {
                // a key the trash view uses for something else stays with that
                if !list.iter().any(|(o, _)| *o == k) {
                    list.push((k, action));
                }
            }
        }
    }
    (km, warns)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: KeyModifiers = KeyModifiers::NONE;
    const CTRL: KeyModifiers = KeyModifiers::CONTROL;
    const ALT: KeyModifiers = KeyModifiers::ALT;
    const SHIFT: KeyModifiers = KeyModifiers::SHIFT;

    fn ev(code: KeyCode, mods: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, mods)
    }
    fn ks(s: &str) -> KeySpec {
        s.parse().unwrap_or_else(|e| panic!("{s}: {e}"))
    }
    fn cfg(toml_src: &str) -> KeysConfig {
        #[derive(Deserialize)]
        struct Root {
            keys: KeysConfig,
        }
        toml::from_str::<Root>(toml_src).unwrap().keys
    }
    fn mdir() -> Keymap {
        Keymap::preset("mdir").unwrap()
    }
    fn look(km: &Keymap, ctx: Context, code: KeyCode, mods: KeyModifiers) -> Option<Action> {
        km.lookup(ctx, &ev(code, mods))
    }

    #[test]
    fn parse_named_keys() {
        let cases = [
            ("Enter", KeyCode::Enter),
            ("Esc", KeyCode::Esc),
            ("Tab", KeyCode::Tab),
            ("Backspace", KeyCode::Backspace),
            ("Delete", KeyCode::Delete),
            ("Insert", KeyCode::Insert),
            ("Home", KeyCode::Home),
            ("End", KeyCode::End),
            ("PageUp", KeyCode::PageUp),
            ("PageDown", KeyCode::PageDown),
            ("Up", KeyCode::Up),
            ("Down", KeyCode::Down),
            ("Left", KeyCode::Left),
            ("Right", KeyCode::Right),
            ("Space", KeyCode::Char(' ')),
            ("F1", KeyCode::F(1)),
            ("F10", KeyCode::F(10)),
            ("F12", KeyCode::F(12)),
        ];
        for (s, code) in cases {
            assert_eq!(ks(s), KeySpec { code, mods: NONE }, "{s}");
        }
    }

    #[test]
    fn parse_modifiers() {
        assert_eq!(
            ks("Ctrl+Q"),
            KeySpec {
                code: KeyCode::Char('q'),
                mods: CTRL
            }
        );
        assert_eq!(
            ks("alt+5"),
            KeySpec {
                code: KeyCode::Char('5'),
                mods: ALT
            }
        );
        assert_eq!(
            ks("Shift+F6"),
            KeySpec {
                code: KeyCode::F(6),
                mods: SHIFT
            }
        );
        assert_eq!(
            ks("Ctrl+Alt+Delete"),
            KeySpec {
                code: KeyCode::Delete,
                mods: CTRL | ALT
            }
        );
        assert_eq!(
            ks("Alt+F8"),
            KeySpec {
                code: KeyCode::F(8),
                mods: ALT
            }
        );
    }

    #[test]
    fn parse_is_case_insensitive_for_names_and_modifiers() {
        assert_eq!(ks("CTRL+q"), ks("ctrl+Q"));
        assert_eq!(ks("pageup"), ks("PageUp"));
        assert_eq!(ks("ESC"), ks("esc"));
        assert_eq!(ks("f5"), ks("F5"));
        assert_eq!(ks("SHIFT+f6"), ks("shift+F6"));
    }

    #[test]
    fn parse_single_chars_are_case_sensitive() {
        assert_eq!(ks("q").code, KeyCode::Char('q'));
        assert_eq!(ks("Q").code, KeyCode::Char('Q'));
        assert_ne!(ks("q"), ks("Q"));
        assert_eq!(ks(".").code, KeyCode::Char('.'));
        assert_eq!(ks(":").code, KeyCode::Char(':'));
        assert_eq!(ks("+").code, KeyCode::Char('+'));
        assert_eq!(
            ks("Ctrl++"),
            KeySpec {
                code: KeyCode::Char('+'),
                mods: CTRL
            }
        );
        assert_eq!(ks("한").code, KeyCode::Char('한'));
    }

    #[test]
    fn shift_letter_is_uppercase_char() {
        assert_eq!(ks("Shift+q"), ks("Q"));
        assert_eq!(ks("Shift+q").mods, NONE);
    }

    #[test]
    fn parse_rejects_bad_strings() {
        for s in [
            "", " ", "Ctrl+", "Foo", "F0", "F25", "Ctrl+Alt", "ab", "Ctrl+Foo", "Hyper+q",
        ] {
            assert!(s.parse::<KeySpec>().is_err(), "{s:?} should fail");
        }
    }

    #[test]
    fn display_roundtrip() {
        for s in [
            "F5",
            "Shift+F6",
            "Alt+F8",
            "Ctrl+Q",
            "Alt+5",
            "Ctrl+Alt+Delete",
            "Enter",
            "Esc",
            "Tab",
            "Backspace",
            "Insert",
            "PageUp",
            "PageDown",
            "Up",
            "Space",
            "q",
            "Q",
            ".",
            ":",
            "Ctrl+Z",
            "Home",
            "End",
            "Left",
            "Right",
        ] {
            let k = ks(s);
            assert_eq!(k.to_string(), s, "display of {s}");
            assert_eq!(ks(&k.to_string()), k);
        }
        assert_eq!(ks("ctrl+q").to_string(), "Ctrl+Q");
    }

    #[test]
    fn matches_ignores_shift_for_chars() {
        assert!(ks("Q").matches(&ev(KeyCode::Char('Q'), SHIFT)));
        assert!(ks("Q").matches(&ev(KeyCode::Char('Q'), NONE)));
        assert!(ks("Q").matches(&ev(KeyCode::Char('q'), SHIFT)));
        assert!(ks(":").matches(&ev(KeyCode::Char(':'), SHIFT)));
        assert!(!ks("q").matches(&ev(KeyCode::Char('Q'), SHIFT)));
        assert!(!ks("Q").matches(&ev(KeyCode::Char('q'), NONE)));
    }

    #[test]
    fn matches_ctrl_alt_letters_case_insensitively() {
        assert!(ks("Ctrl+Q").matches(&ev(KeyCode::Char('q'), CTRL)));
        assert!(ks("Ctrl+Q").matches(&ev(KeyCode::Char('Q'), CTRL | SHIFT)));
        assert!(ks("Alt+x").matches(&ev(KeyCode::Char('X'), ALT | SHIFT)));
        assert!(!ks("Ctrl+Q").matches(&ev(KeyCode::Char('q'), NONE)));
        assert!(!ks("q").matches(&ev(KeyCode::Char('q'), CTRL)));
    }

    #[test]
    fn matches_keeps_shift_for_non_chars() {
        assert!(ks("Shift+F6").matches(&ev(KeyCode::F(6), SHIFT)));
        assert!(!ks("F6").matches(&ev(KeyCode::F(6), SHIFT)));
        assert!(!ks("Shift+F6").matches(&ev(KeyCode::F(6), NONE)));
        assert!(!ks("F5").matches(&ev(KeyCode::F(5), ALT)));
    }

    #[test]
    fn mdir_preset_has_fkeys() {
        let km = mdir();
        let p = |c, m| look(&km, Context::Panel, c, m);
        assert_eq!(p(KeyCode::F(1), NONE), Some(Action::Help));
        assert_eq!(p(KeyCode::F(2), NONE), Some(Action::Rename));
        assert_eq!(p(KeyCode::F(6), SHIFT), Some(Action::Rename));
        assert_eq!(p(KeyCode::F(3), NONE), Some(Action::View));
        assert_eq!(p(KeyCode::F(4), NONE), Some(Action::Edit));
        assert_eq!(p(KeyCode::F(5), NONE), Some(Action::Copy));
        assert_eq!(p(KeyCode::F(6), NONE), Some(Action::Move));
        assert_eq!(p(KeyCode::F(7), NONE), Some(Action::Mkdir));
        assert_eq!(p(KeyCode::F(8), NONE), Some(Action::Delete));
        assert_eq!(p(KeyCode::F(8), ALT), Some(Action::TrashView));
        assert_eq!(p(KeyCode::F(9), NONE), Some(Action::Menu));
        assert_eq!(p(KeyCode::F(10), NONE), Some(Action::Quit));
        assert_eq!(p(KeyCode::Char('q'), NONE), Some(Action::Quit));
        assert_eq!(p(KeyCode::Char('z'), CTRL), Some(Action::Undo));
        assert_eq!(p(KeyCode::Esc, NONE), Some(Action::CancelJob));
        assert_eq!(p(KeyCode::Tab, NONE), Some(Action::SwitchPanel));
        assert_eq!(p(KeyCode::Up, NONE), Some(Action::CursorUp));
        assert_eq!(p(KeyCode::Down, NONE), Some(Action::CursorDown));
        assert_eq!(p(KeyCode::PageUp, NONE), Some(Action::PageUp));
        assert_eq!(p(KeyCode::PageDown, NONE), Some(Action::PageDown));
        assert_eq!(p(KeyCode::Home, NONE), Some(Action::Home));
        assert_eq!(p(KeyCode::End, NONE), Some(Action::End));
        assert_eq!(p(KeyCode::Enter, NONE), Some(Action::Enter));
        assert_eq!(p(KeyCode::Backspace, NONE), Some(Action::Parent));
        assert_eq!(p(KeyCode::Char('.'), NONE), Some(Action::ToggleHidden));
        assert_eq!(p(KeyCode::Char(' '), NONE), Some(Action::ToggleSelect));
        assert_eq!(p(KeyCode::Insert, NONE), Some(Action::ToggleSelect));
        assert_eq!(p(KeyCode::Char(':'), NONE), Some(Action::CommandLine));
        assert_eq!(p(KeyCode::Char('t'), CTRL), Some(Action::ToggleMode));
        assert_eq!(p(KeyCode::F(10), SHIFT), Some(Action::QuitNoCd));
        assert_eq!(p(KeyCode::Char('x'), CTRL), Some(Action::QuitNoCd));
        assert_eq!(p(KeyCode::F(1), ALT), Some(Action::ConnectLeft));
        assert_eq!(p(KeyCode::F(2), ALT), Some(Action::ConnectRight));
        assert_eq!(p(KeyCode::Char('o'), CTRL), Some(Action::OpenWith));
        assert_eq!(p(KeyCode::Enter, SHIFT), Some(Action::OpenWith));
        assert_eq!(p(KeyCode::Enter, NONE), Some(Action::Enter));
        assert_eq!(p(KeyCode::Char('x'), NONE), None);
    }

    #[test]
    fn mdir_preset_has_alt_digit_alternates() {
        let km = mdir();
        for (d, a) in [
            ('1', Action::Help),
            ('2', Action::Rename),
            ('3', Action::View),
            ('4', Action::Edit),
            ('5', Action::Copy),
            ('6', Action::Move),
            ('7', Action::Mkdir),
            ('8', Action::Delete),
            ('9', Action::Menu),
            ('0', Action::Quit),
        ] {
            assert_eq!(
                look(&km, Context::Panel, KeyCode::Char(d), ALT),
                Some(a),
                "Alt+{d}"
            );
        }
    }

    #[test]
    fn mdir_viewer_search_and_horizontal_scroll_keys() {
        let km = mdir();
        for (code, want) in [
            (KeyCode::Left, Action::ScrollLeft),
            (KeyCode::Right, Action::ScrollRight),
            (KeyCode::Char('/'), Action::Search),
            (KeyCode::Char('n'), Action::SearchNext),
            (KeyCode::F(3), Action::Quit),
            (KeyCode::F(10), Action::Quit),
        ] {
            assert_eq!(look(&km, Context::Viewer, code, NONE), Some(want));
        }
        assert_eq!(Action::from_name("scroll_left"), Some(Action::ScrollLeft));
        assert_eq!(Action::from_name("search_next"), Some(Action::SearchNext));
    }

    #[test]
    fn mdir_preset_other_contexts() {
        let km = mdir();
        assert_eq!(
            look(&km, Context::Dialog, KeyCode::Esc, NONE),
            Some(Action::Cancel)
        );
        assert_eq!(
            look(&km, Context::Dialog, KeyCode::Enter, NONE),
            Some(Action::Confirm)
        );
        assert_eq!(
            look(&km, Context::Viewer, KeyCode::Esc, NONE),
            Some(Action::Quit)
        );
        assert_eq!(
            look(&km, Context::Viewer, KeyCode::Char('q'), NONE),
            Some(Action::Quit)
        );
        assert_eq!(
            look(&km, Context::Viewer, KeyCode::Down, NONE),
            Some(Action::CursorDown)
        );
        assert_eq!(
            look(&km, Context::Menu, KeyCode::Enter, NONE),
            Some(Action::Enter)
        );
        assert_eq!(
            look(&km, Context::Menu, KeyCode::Esc, NONE),
            Some(Action::Cancel)
        );
        assert_eq!(
            look(&km, Context::Trash, KeyCode::Enter, NONE),
            Some(Action::Enter)
        );
        assert_eq!(
            look(&km, Context::Trash, KeyCode::F(8), NONE),
            Some(Action::Delete)
        );
        assert_eq!(
            look(&km, Context::Trash, KeyCode::Backspace, NONE),
            Some(Action::Parent)
        );
    }

    #[test]
    fn mdir_trash_context_covers_the_whole_trash_view() {
        let km = mdir();
        let t = |c, m| look(&km, Context::Trash, c, m);
        assert_eq!(t(KeyCode::Tab, NONE), Some(Action::SwitchPanel));
        assert_eq!(t(KeyCode::Char(' '), NONE), Some(Action::ToggleSelect));
        assert_eq!(t(KeyCode::Insert, NONE), Some(Action::ToggleSelect));
        assert_eq!(t(KeyCode::Char('q'), NONE), Some(Action::Quit));
        assert_eq!(t(KeyCode::F(8), ALT), Some(Action::TrashView));
        assert_eq!(t(KeyCode::F(5), NONE), Some(Action::Copy));
    }

    #[test]
    fn ctrl_a_selects_all_in_the_panel_and_the_trash_view_in_every_preset() {
        for name in ["mdir", "vim"] {
            let km = Keymap::preset(name).unwrap();
            for ctx in [Context::Panel, Context::Trash] {
                assert_eq!(
                    look(&km, ctx, KeyCode::Char('a'), CTRL),
                    Some(Action::SelectAll),
                    "{name} {ctx:?}"
                );
            }
        }
    }

    #[test]
    fn f7_empties_the_trash_in_every_preset_and_only_there() {
        for name in ["mdir", "vim"] {
            let km = Keymap::preset(name).unwrap();
            assert_eq!(
                look(&km, Context::Trash, KeyCode::F(7), NONE),
                Some(Action::EmptyTrash),
                "{name}"
            );
            assert_ne!(
                look(&km, Context::Panel, KeyCode::F(7), NONE),
                Some(Action::EmptyTrash),
                "{name}: F7 in a panel still makes a folder"
            );
        }
    }

    #[test]
    fn filter_and_pattern_selection_keys_exist_in_every_preset() {
        for name in ["mdir", "vim"] {
            let km = Keymap::preset(name).unwrap();
            let p = |c, m| look(&km, Context::Panel, KeyCode::Char(c), m);
            assert_eq!(p('f', CTRL), Some(Action::Filter), "{name}");
            assert_eq!(p('f', ALT), Some(Action::Filter), "{name}");
            assert_eq!(p('+', NONE), Some(Action::SelectPattern), "{name}");
            assert_eq!(p('-', NONE), Some(Action::UnselectPattern), "{name}");
            assert_eq!(p('*', NONE), Some(Action::InvertSelect), "{name}");
            // a shifted `+` / `*` event is the same key
            assert_eq!(p('+', SHIFT), Some(Action::SelectPattern), "{name}");
            assert_eq!(p('*', SHIFT), Some(Action::InvertSelect), "{name}");
        }
    }

    #[test]
    fn cursor_extension_selection_keys_exist_in_every_preset() {
        for name in ["mdir", "vim"] {
            let km = Keymap::preset(name).unwrap();
            let p = |c, m| look(&km, Context::Panel, KeyCode::Char(c), m);
            assert_eq!(p('=', ALT), Some(Action::SelectSameExt), "{name}");
            assert_eq!(p('-', ALT), Some(Action::UnselectSameExt), "{name}");
            // plain `-` is still the pattern unselect
            assert_eq!(p('-', NONE), Some(Action::UnselectPattern), "{name}");
            assert_eq!(p('=', NONE), None, "{name}");
            let keys = km.keys_for(Context::Panel, Action::SelectSameExt);
            assert_eq!(keys.len(), 1);
            assert_eq!(keys[0].to_string(), "Alt+=");
        }
    }

    #[test]
    fn the_results_page_sends_to_the_panel_and_a_list_shows_the_entrys_folder() {
        for name in ["mdir", "vim"] {
            let km = Keymap::preset(name).unwrap();
            for (code, mods) in [(KeyCode::Tab, NONE), (KeyCode::Char('l'), ALT)] {
                assert_eq!(
                    look(&km, Context::Search, code, mods),
                    Some(Action::FeedPanel),
                    "{name} {code:?}"
                );
            }
            assert_eq!(
                look(&km, Context::Panel, KeyCode::Char('o'), ALT),
                Some(Action::ShowFolder),
                "{name}"
            );
            // Alt+L stays the column sets on the panel itself
            assert_eq!(
                look(&km, Context::Panel, KeyCode::Char('l'), ALT),
                Some(Action::CycleColumns),
                "{name}"
            );
        }
        assert_eq!(Action::from_name("feed_panel"), Some(Action::FeedPanel));
        assert_eq!(Action::from_name("show_folder"), Some(Action::ShowFolder));
    }

    #[test]
    fn find_files_has_keys_in_every_preset_and_the_results_have_a_context() {
        for name in ["mdir", "vim"] {
            let km = Keymap::preset(name).unwrap();
            let f7 = look(&km, Context::Panel, KeyCode::F(7), ALT);
            assert_eq!(f7, Some(Action::FindFiles), "{name}");
            let g = look(&km, Context::Panel, KeyCode::Char('g'), ALT);
            assert_eq!(g, Some(Action::FindFiles), "{name}");
            // plain F7 is still the new folder
            let plain = look(&km, Context::Panel, KeyCode::F(7), NONE);
            assert_eq!(plain, Some(Action::Mkdir), "{name}");
            let s = |c, m| look(&km, Context::Search, c, m);
            assert_eq!(s(KeyCode::Enter, NONE), Some(Action::Enter), "{name}");
            assert_eq!(s(KeyCode::F(3), NONE), Some(Action::View), "{name}");
            assert_eq!(s(KeyCode::F(4), NONE), Some(Action::Edit), "{name}");
            assert_eq!(s(KeyCode::Esc, NONE), Some(Action::Cancel), "{name}");
            assert_eq!(s(KeyCode::PageDown, NONE), Some(Action::PageDown), "{name}");
        }
        let vim = Keymap::preset("vim").unwrap();
        let j = look(&vim, Context::Search, KeyCode::Char('j'), NONE);
        assert_eq!(j, Some(Action::CursorDown));
        assert_eq!(Action::from_name("find_files"), Some(Action::FindFiles));
        let (km, warns) = build(&cfg("[keys.search]\ncancel = [\"Esc\", \"q\"]\n"));
        assert!(warns.is_empty(), "{warns:?}");
        assert_eq!(
            look(&km, Context::Search, KeyCode::Char('q'), NONE),
            Some(Action::Cancel)
        );
    }

    #[test]
    fn file_jump_is_on_ctrl_p_and_alt_p_and_the_vim_menu_keeps_ctrl_p() {
        let mdir = Keymap::preset("mdir").unwrap();
        let p = |km: &Keymap, m| look(km, Context::Panel, KeyCode::Char('p'), m);
        assert_eq!(p(&mdir, CTRL), Some(Action::FileJump));
        assert_eq!(p(&mdir, ALT), Some(Action::FileJump));
        assert_eq!(p(&mdir, NONE), None, "a bare p is not bound");
        let vim = Keymap::preset("vim").unwrap();
        assert_eq!(p(&vim, CTRL), Some(Action::Menu), "vim keeps its menu key");
        assert_eq!(p(&vim, ALT), Some(Action::FileJump));
        assert_eq!(Action::from_name("file_jump"), Some(Action::FileJump));
        // the key can be moved like any other
        let (km, warns) = build(&cfg("[keys.bind]\nfile_jump = [\"Ctrl+B\"]\n"));
        assert!(warns.is_empty(), "{warns:?}");
        assert_eq!(
            look(&km, Context::Panel, KeyCode::Char('b'), CTRL),
            Some(Action::FileJump)
        );
        assert_eq!(p(&km, CTRL), None);
    }

    #[test]
    fn dir_jump_is_on_alt_z_and_ctrl_n_in_every_preset_and_can_move() {
        for name in ["mdir", "vim"] {
            let km = Keymap::preset(name).unwrap();
            let k = |c, m| look(&km, Context::Panel, KeyCode::Char(c), m);
            assert_eq!(k('z', ALT), Some(Action::DirJump), "{name}");
            assert_eq!(k('n', CTRL), Some(Action::DirJump), "{name}");
            assert_eq!(k('z', NONE), None, "a bare z is not bound: {name}");
            // none of the keys it took was bound to something else
            assert!(k('p', CTRL).is_some(), "{name}: Ctrl+P untouched");
            assert_eq!(k('z', CTRL), Some(Action::Undo), "{name}: Ctrl+Z is undo");
        }
        assert_eq!(Action::from_name("dir_jump"), Some(Action::DirJump));
        let (km, warns) = build(&cfg("[keys.bind]\ndir_jump = [\"Ctrl+B\"]\n"));
        assert!(warns.is_empty(), "{warns:?}");
        assert_eq!(
            look(&km, Context::Panel, KeyCode::Char('b'), CTRL),
            Some(Action::DirJump)
        );
        assert_eq!(look(&km, Context::Panel, KeyCode::Char('z'), ALT), None);
        // and every key it uses is free in the default tables
        let (_, warns) = build(&cfg("[keys]\n"));
        assert!(warns.is_empty(), "{warns:?}");
    }

    #[test]
    fn multi_rename_has_keys_in_every_preset() {
        for name in ["mdir", "vim"] {
            let km = Keymap::preset(name).unwrap();
            let r = |m| look(&km, Context::Panel, KeyCode::Char('r'), m);
            assert_eq!(r(CTRL), Some(Action::MultiRename), "{name}");
            assert_eq!(r(ALT), Some(Action::MultiRename), "{name}");
            // F2 / the vim letter are still the one-file rename
            let f2 = look(&km, Context::Panel, KeyCode::F(2), NONE);
            assert_eq!(f2, Some(Action::Rename), "{name}");
            // Ctrl+M is Enter in a terminal: never bound
            let m = look(&km, Context::Panel, KeyCode::Char('m'), CTRL);
            assert_ne!(m, Some(Action::MultiRename), "{name}");
        }
        let vim = Keymap::preset("vim").unwrap();
        assert_eq!(
            look(&vim, Context::Panel, KeyCode::Char('r'), NONE),
            Some(Action::Rename)
        );
        assert_eq!(Action::from_name("multi_rename"), Some(Action::MultiRename));
    }

    #[test]
    fn compare_has_keys_in_every_preset_and_its_own_context() {
        for name in ["mdir", "vim"] {
            let km = Keymap::preset(name).unwrap();
            let p = |c, m| look(&km, Context::Panel, KeyCode::Char(c), m);
            assert_eq!(p('k', CTRL), Some(Action::CompareFiles), "{name}");
            assert_eq!(p('k', ALT), Some(Action::CompareFiles), "{name}");
            let c = |code, m| look(&km, Context::Compare, code, m);
            assert_eq!(
                c(KeyCode::Char('n'), NONE),
                Some(Action::NextHunk),
                "{name}"
            );
            assert_eq!(
                c(KeyCode::Char('p'), NONE),
                Some(Action::PrevHunk),
                "{name}"
            );
            assert_eq!(c(KeyCode::F(7), NONE), Some(Action::NextHunk), "{name}");
            assert_eq!(c(KeyCode::F(7), SHIFT), Some(Action::PrevHunk), "{name}");
            assert_eq!(
                c(KeyCode::Char('e'), NONE),
                Some(Action::ToggleEqual),
                "{name}"
            );
            assert_eq!(c(KeyCode::Esc, NONE), Some(Action::Cancel), "{name}");
            assert_eq!(c(KeyCode::Char('q'), NONE), Some(Action::Quit), "{name}");
            assert_eq!(c(KeyCode::F(10), NONE), Some(Action::Quit), "{name}");
            assert_eq!(c(KeyCode::PageDown, NONE), Some(Action::PageDown), "{name}");
        }
        let vim = Keymap::preset("vim").unwrap();
        let j = look(&vim, Context::Compare, KeyCode::Char('j'), NONE);
        assert_eq!(j, Some(Action::CursorDown));
        assert_eq!(
            Action::from_name("compare_files"),
            Some(Action::CompareFiles)
        );
        let (km, warns) = build(&cfg("[keys.compare]\nnext_hunk = [\"Tab\"]\n"));
        assert!(warns.is_empty(), "{warns:?}");
        assert_eq!(
            look(&km, Context::Compare, KeyCode::Tab, NONE),
            Some(Action::NextHunk)
        );
    }

    #[test]
    fn cycle_columns_has_keys_in_every_preset_and_only_in_the_panel() {
        for name in ["mdir", "vim"] {
            let km = Keymap::preset(name).unwrap();
            let p = |c, m| look(&km, Context::Panel, KeyCode::Char(c), m);
            assert_eq!(p('l', CTRL), Some(Action::CycleColumns), "{name}");
            assert_eq!(p('l', ALT), Some(Action::CycleColumns), "{name}");
            // plain l keeps its preset meaning
            assert_ne!(p('l', NONE), Some(Action::CycleColumns), "{name}");
            assert_eq!(
                look(&km, Context::Viewer, KeyCode::Char('l'), CTRL),
                None,
                "{name}"
            );
            assert_eq!(km.keys_for(Context::Panel, Action::CycleColumns).len(), 2);
        }
        assert_eq!(
            Action::from_name("cycle_columns"),
            Some(Action::CycleColumns)
        );
        let (km, warns) = build(&cfg("[keys.bind]\ncycle_columns = [\"Ctrl+B\"]\n"));
        assert!(warns.is_empty(), "{warns:?}");
        assert_eq!(
            look(&km, Context::Panel, KeyCode::Char('b'), CTRL),
            Some(Action::CycleColumns)
        );
    }

    #[test]
    fn copy_path_has_ctrl_insert_and_alt_c_in_every_preset_only_in_the_panel() {
        for name in ["mdir", "vim"] {
            let km = Keymap::preset(name).unwrap();
            assert_eq!(
                look(&km, Context::Panel, KeyCode::Insert, CTRL),
                Some(Action::CopyPath),
                "{name}"
            );
            assert_eq!(
                look(&km, Context::Panel, KeyCode::Char('c'), ALT),
                Some(Action::CopyPath),
                "{name}"
            );
            assert_eq!(km.keys_for(Context::Panel, Action::CopyPath).len(), 2);
            assert_eq!(
                look(&km, Context::Viewer, KeyCode::Char('c'), ALT),
                None,
                "{name}"
            );
            // plain Insert and c keep their meaning
            assert_eq!(
                look(&km, Context::Panel, KeyCode::Insert, NONE),
                Some(Action::ToggleSelect)
            );
        }
        assert_eq!(
            "Ctrl+Insert".parse::<KeySpec>().unwrap().to_string(),
            "Ctrl+Insert"
        );
        assert_eq!(Action::from_name("copy_path"), Some(Action::CopyPath));
        let (km, warns) = build(&cfg("[keys.bind]\ncopy_path = [\"Ctrl+B\"]\n"));
        assert!(warns.is_empty(), "{warns:?}");
        assert_eq!(
            look(&km, Context::Panel, KeyCode::Char('b'), CTRL),
            Some(Action::CopyPath)
        );
        assert_eq!(look(&km, Context::Panel, KeyCode::Insert, CTRL), None);
    }

    #[test]
    fn quick_view_has_keys_in_every_preset_and_takes_no_other_key() {
        for name in ["mdir", "vim"] {
            let km = Keymap::preset(name).unwrap();
            let p = |c, m| look(&km, Context::Panel, KeyCode::Char(c), m);
            assert_eq!(p('q', CTRL), Some(Action::QuickView), "{name}");
            assert_eq!(p('q', ALT), Some(Action::QuickView), "{name}");
            // plain q still quits
            assert_eq!(p('q', NONE), Some(Action::Quit), "{name}");
            // the key is only bound in the panel context
            assert_eq!(
                look(&km, Context::Viewer, KeyCode::Char('q'), CTRL),
                None,
                "{name}"
            );
            assert_eq!(km.keys_for(Context::Panel, Action::QuickView).len(), 2);
        }
        assert_eq!(Action::from_name("quick_view"), Some(Action::QuickView));
        let (km, warns) = build(&cfg("[keys.bind]\nquick_view = [\"Ctrl+W\"]\n"));
        assert!(warns.is_empty(), "{warns:?}");
        assert_eq!(
            look(&km, Context::Panel, KeyCode::Char('w'), CTRL),
            Some(Action::QuickView)
        );
    }

    #[test]
    fn a_user_quit_on_ctrl_q_warns_and_keeps_quit_while_alt_q_stays_quick_view() {
        let (km, warns) = build(&cfg("[keys.bind]\nquit = [\"F10\", \"Ctrl+Q\"]\n"));
        assert_eq!(warns.len(), 1, "{warns:?}");
        assert!(warns[0].contains("Ctrl+Q"), "{warns:?}");
        let p = |m| look(&km, Context::Panel, KeyCode::Char('q'), m);
        assert_eq!(p(CTRL), Some(Action::Quit));
        assert_eq!(p(ALT), Some(Action::QuickView));
    }

    #[test]
    fn quick_view_can_be_turned_off_from_the_trash_context_too() {
        for name in ["mdir", "vim"] {
            let km = Keymap::preset(name).unwrap();
            let t = |m| look(&km, Context::Trash, KeyCode::Char('q'), m);
            assert_eq!(t(CTRL), Some(Action::QuickView), "{name}");
            assert_eq!(t(ALT), Some(Action::QuickView), "{name}");
        }
    }

    #[test]
    fn a_user_quick_view_key_reaches_the_trash_context_unless_it_has_its_own() {
        let (km, warns) = build(&cfg("[keys.bind]\nquick_view = [\"Ctrl+W\"]\n"));
        assert!(warns.is_empty(), "{warns:?}");
        let t = |c, m| look(&km, Context::Trash, KeyCode::Char(c), m);
        assert_eq!(t('w', CTRL), Some(Action::QuickView));
        assert_eq!(t('q', CTRL), None, "the preset key is gone there too");
        assert_eq!(t('q', ALT), None);
        // a trash section of its own wins
        let (km, warns) = build(&cfg(
            "[keys.bind]\nquick_view = [\"Ctrl+W\"]\n[keys.trash]\nquick_view = [\"Ctrl+B\"]\n",
        ));
        assert!(warns.is_empty(), "{warns:?}");
        let t = |c, m| look(&km, Context::Trash, KeyCode::Char(c), m);
        assert_eq!(t('b', CTRL), Some(Action::QuickView));
        assert_eq!(t('w', CTRL), None);
        // nothing set: the presets stay as they are
        let (km, _) = build(&cfg("[keys]\npreset = \"vim\"\n"));
        let t = |c, m| look(&km, Context::Trash, KeyCode::Char(c), m);
        assert_eq!(t('q', CTRL), Some(Action::QuickView));
    }

    #[test]
    fn dir_compare_has_keys_in_every_preset_and_its_own_context() {
        for name in ["mdir", "vim"] {
            let km = Keymap::preset(name).unwrap();
            let p = |c, m| look(&km, Context::Panel, KeyCode::Char(c), m);
            assert_eq!(p('y', CTRL), Some(Action::CompareDirs), "{name}");
            assert_eq!(p('y', ALT), Some(Action::CompareDirs), "{name}");
            // no other panel key was taken over
            assert_ne!(p('k', CTRL), Some(Action::CompareDirs), "{name}");
            let c = |code, m| look(&km, Context::DirCompare, code, m);
            let ch = KeyCode::Char;
            assert_eq!(c(KeyCode::Right, NONE), Some(Action::DirToRight), "{name}");
            assert_eq!(c(KeyCode::Left, NONE), Some(Action::DirToLeft), "{name}");
            assert_eq!(c(ch(' '), NONE), Some(Action::DirSkip), "{name}");
            assert_eq!(c(ch('='), NONE), Some(Action::DirClear), "{name}");
            assert_eq!(c(KeyCode::Delete, NONE), Some(Action::DirClear), "{name}");
            assert_eq!(c(KeyCode::F(5), NONE), Some(Action::DirApply), "{name}");
            assert_eq!(c(KeyCode::Enter, NONE), Some(Action::DirApply), "{name}");
            assert_eq!(c(ch('1'), NONE), Some(Action::DirShowOnlyLeft), "{name}");
            assert_eq!(c(ch('2'), NONE), Some(Action::DirShowOnlyRight), "{name}");
            assert_eq!(c(ch('3'), NONE), Some(Action::DirShowSame), "{name}");
            assert_eq!(c(ch('4'), NONE), Some(Action::DirShowNewer), "{name}");
            assert_eq!(c(ch('5'), NONE), Some(Action::DirShowDiffer), "{name}");
            assert_eq!(c(ch('s'), NONE), Some(Action::DirSubdirs), "{name}");
            assert_eq!(c(ch('c'), NONE), Some(Action::DirContent), "{name}");
            assert_eq!(c(ch('.'), NONE), Some(Action::ToggleHidden), "{name}");
            assert_eq!(c(KeyCode::Esc, NONE), Some(Action::Cancel), "{name}");
            assert_eq!(c(ch('q'), NONE), Some(Action::Quit), "{name}");
            assert_eq!(c(KeyCode::F(10), NONE), Some(Action::Quit), "{name}");
            assert_eq!(c(KeyCode::PageDown, NONE), Some(Action::PageDown), "{name}");
        }
        let vim = Keymap::preset("vim").unwrap();
        let v = |code| look(&vim, Context::DirCompare, code, NONE);
        assert_eq!(v(KeyCode::Char('j')), Some(Action::CursorDown));
        assert_eq!(v(KeyCode::Char('h')), Some(Action::DirToLeft));
        assert_eq!(v(KeyCode::Char('l')), Some(Action::DirToRight));
        assert_eq!(Action::from_name("compare_dirs"), Some(Action::CompareDirs));
        assert_eq!(Action::from_name("dir_apply"), Some(Action::DirApply));
        let (km, warns) = build(&cfg("[keys.dircompare]\ndir_apply = [\"F6\"]\n"));
        assert!(warns.is_empty(), "{warns:?}");
        assert_eq!(
            look(&km, Context::DirCompare, KeyCode::F(6), NONE),
            Some(Action::DirApply)
        );
    }

    #[test]
    fn vim_preset_has_single_keys() {
        let km = Keymap::preset("vim").unwrap();
        let p = |c| look(&km, Context::Panel, KeyCode::Char(c), NONE);
        assert_eq!(p('j'), Some(Action::CursorDown));
        assert_eq!(p('k'), Some(Action::CursorUp));
        assert_eq!(p('h'), Some(Action::Parent));
        assert_eq!(p('l'), Some(Action::Enter));
        assert_eq!(p(' '), Some(Action::ToggleSelect));
        assert_eq!(p('v'), Some(Action::View));
        assert_eq!(p('e'), Some(Action::Edit));
        assert_eq!(p('y'), Some(Action::Copy));
        assert_eq!(p('m'), Some(Action::Move));
        assert_eq!(p('d'), Some(Action::Delete));
        assert_eq!(p('r'), Some(Action::Rename));
        assert_eq!(p(':'), Some(Action::CommandLine));
        assert_eq!(p('q'), Some(Action::Quit));
        assert_eq!(
            look(&km, Context::Dialog, KeyCode::Esc, NONE),
            Some(Action::Cancel)
        );
    }

    #[test]
    fn unknown_preset_is_none() {
        assert!(Keymap::preset("emacs").is_none());
        assert!(Keymap::preset("MDIR").is_some());
    }

    #[test]
    fn empty_config_equals_mdir_preset() {
        let (km, warns) = build(&KeysConfig::default());
        assert!(warns.is_empty(), "{warns:?}");
        assert_eq!(
            look(&km, Context::Panel, KeyCode::F(5), NONE),
            Some(Action::Copy)
        );
    }

    #[test]
    fn user_binding_replaces_preset_keys_for_action() {
        let (km, warns) = build(&cfg("[keys.bind]\ncopy = \"c\"\n"));
        assert!(warns.is_empty(), "{warns:?}");
        assert_eq!(
            look(&km, Context::Panel, KeyCode::Char('c'), NONE),
            Some(Action::Copy)
        );
        assert_eq!(look(&km, Context::Panel, KeyCode::F(5), NONE), None);
        assert_eq!(look(&km, Context::Panel, KeyCode::Char('5'), ALT), None);
        // others untouched
        assert_eq!(
            look(&km, Context::Panel, KeyCode::F(6), NONE),
            Some(Action::Move)
        );
    }

    #[test]
    fn multi_bind() {
        let (km, warns) = build(&cfg("[keys.bind]\ncopy = [\"F5\", \"c\"]\n"));
        assert!(warns.is_empty(), "{warns:?}");
        assert_eq!(
            look(&km, Context::Panel, KeyCode::F(5), NONE),
            Some(Action::Copy)
        );
        assert_eq!(
            look(&km, Context::Panel, KeyCode::Char('c'), NONE),
            Some(Action::Copy)
        );
        assert_eq!(
            km.keys_for(Context::Panel, Action::Copy),
            vec![ks("F5"), ks("c")]
        );
    }

    #[test]
    fn empty_array_disables_action() {
        let (km, warns) = build(&cfg("[keys.bind]\nview = []\n"));
        assert!(warns.is_empty(), "{warns:?}");
        assert_eq!(look(&km, Context::Panel, KeyCode::F(3), NONE), None);
        assert!(km.keys_for(Context::Panel, Action::View).is_empty());
    }

    #[test]
    fn unknown_action_warns_and_is_ignored() {
        let (km, warns) = build(&cfg("[keys.bind]\nfrobnicate = \"x\"\n"));
        assert_eq!(warns.len(), 1);
        assert!(warns[0].contains("frobnicate"), "{warns:?}");
        assert_eq!(look(&km, Context::Panel, KeyCode::Char('x'), NONE), None);
    }

    #[test]
    fn bad_key_warns_and_is_ignored() {
        let (km, warns) = build(&cfg("[keys.bind]\ncopy = [\"Bogus+X\", \"c\"]\n"));
        assert_eq!(warns.len(), 1);
        assert!(warns[0].contains("Bogus+X"), "{warns:?}");
        assert_eq!(
            look(&km, Context::Panel, KeyCode::Char('c'), NONE),
            Some(Action::Copy)
        );
    }

    #[test]
    fn all_bad_keys_keep_preset() {
        let (km, warns) = build(&cfg("[keys.bind]\ncopy = \"Bogus+X\"\n"));
        assert_eq!(warns.len(), 1);
        assert_eq!(
            look(&km, Context::Panel, KeyCode::F(5), NONE),
            Some(Action::Copy)
        );
    }

    #[test]
    fn unknown_preset_warns_and_falls_back_to_mdir() {
        let (km, warns) = build(&cfg("[keys]\npreset = \"emacs\"\n"));
        assert_eq!(warns.len(), 1);
        assert!(warns[0].contains("emacs"), "{warns:?}");
        assert_eq!(
            look(&km, Context::Panel, KeyCode::F(5), NONE),
            Some(Action::Copy)
        );
    }

    #[test]
    fn the_tree_binds_expand_all_collapse_all_and_search_in_both_presets() {
        for name in ["mdir", "vim"] {
            let km = Keymap::preset(name).unwrap();
            // a terminal may or may not report SHIFT for `*` and `_`
            for mods in [NONE, SHIFT] {
                for (c, a) in [
                    ('*', Action::ExpandAll),
                    ('_', Action::CollapseAll),
                    ('/', Action::Search),
                ] {
                    assert_eq!(
                        look(&km, Context::Tree, KeyCode::Char(c), mods),
                        Some(a),
                        "{name} {c} {mods:?}"
                    );
                }
            }
            assert_eq!(
                look(&km, Context::Tree, KeyCode::Char('f'), CTRL),
                Some(Action::Search),
                "{name}"
            );
            // the old keys are still there
            assert_eq!(
                look(&km, Context::Tree, KeyCode::Char('+'), NONE),
                Some(Action::Expand)
            );
            assert_eq!(
                look(&km, Context::Tree, KeyCode::Char('-'), NONE),
                Some(Action::Collapse)
            );
        }
        // the panel's Ctrl+F (selection rule) is not touched
        assert_ne!(
            look(&mdir(), Context::Panel, KeyCode::Char('f'), CTRL),
            Some(Action::Search)
        );
        assert_eq!(Action::from_name("expand_all"), Some(Action::ExpandAll));
        assert_eq!(Action::from_name("collapse_all"), Some(Action::CollapseAll));
    }

    #[test]
    fn backspace_in_the_tree_is_the_parent_and_left_and_minus_still_collapse() {
        for name in ["mdir", "vim"] {
            let km = Keymap::preset(name).unwrap();
            assert_eq!(
                look(&km, Context::Tree, KeyCode::Backspace, NONE),
                Some(Action::Parent),
                "{name}"
            );
            for k in [KeyCode::Left, KeyCode::Char('-')] {
                assert_eq!(look(&km, Context::Tree, k, NONE), Some(Action::Collapse));
            }
            // the panel's Backspace is the same action
            assert_eq!(
                look(&km, Context::Panel, KeyCode::Backspace, NONE),
                Some(Action::Parent)
            );
        }
        let vim = Keymap::preset("vim").unwrap();
        assert_eq!(
            look(&vim, Context::Tree, KeyCode::Char('h'), NONE),
            Some(Action::Collapse)
        );
        // the user may give the key back to collapsing, or move the parent
        let (km, warns) = build(&cfg("[keys.tree]\ncollapse = [\"Backspace\"]\n"));
        assert_eq!(warns.len(), 1, "{warns:?}");
        assert_eq!(
            look(&km, Context::Tree, KeyCode::Backspace, NONE),
            Some(Action::Collapse)
        );
        let (km, warns) = build(&cfg("[keys.tree]\nparent = [\"F4\"]\n"));
        assert!(warns.is_empty(), "{warns:?}");
        assert_eq!(
            look(&km, Context::Tree, KeyCode::F(4), NONE),
            Some(Action::Parent)
        );
        assert_eq!(look(&km, Context::Tree, KeyCode::Backspace, NONE), None);
    }

    /// `\\` is the won sign on a Korean keyboard, and some send that.
    #[test]
    fn backslash_in_the_tree_goes_to_the_top_like_home() {
        for name in ["mdir", "vim"] {
            let km = Keymap::preset(name).unwrap();
            for k in [KeyCode::Char('\\'), KeyCode::Char('₩'), KeyCode::Home] {
                assert_eq!(
                    look(&km, Context::Tree, k, NONE),
                    Some(Action::Home),
                    "{name} {k:?}"
                );
            }
        }
    }

    #[test]
    fn the_tree_keys_can_be_remapped() {
        let (km, warns) = build(&cfg("[keys.tree]\nexpand_all = [\"F4\"]\n"));
        assert!(warns.is_empty(), "{warns:?}");
        assert_eq!(
            look(&km, Context::Tree, KeyCode::F(4), NONE),
            Some(Action::ExpandAll)
        );
        assert_eq!(look(&km, Context::Tree, KeyCode::Char('*'), NONE), None);
    }

    #[test]
    fn vim_preset_selected_by_config() {
        let (km, warns) = build(&cfg("[keys]\npreset = \"vim\"\n"));
        assert!(warns.is_empty());
        assert_eq!(
            look(&km, Context::Panel, KeyCode::Char('j'), NONE),
            Some(Action::CursorDown)
        );
    }

    #[test]
    fn left_and_right_focus_a_panel_in_every_preset() {
        for preset in ["mdir", "vim"] {
            let km = Keymap::preset(preset).unwrap();
            for ctx in [Context::Panel, Context::Trash] {
                let at = |c| km.lookup(ctx, &KeyEvent::new(c, KeyModifiers::NONE));
                assert_eq!(at(KeyCode::Left), Some(Action::FocusLeft), "{preset}");
                assert_eq!(at(KeyCode::Right), Some(Action::FocusRight), "{preset}");
            }
        }
    }

    #[test]
    fn a_default_key_taken_away_and_given_to_another_action_is_no_conflict() {
        let many = |v: &[&str]| StringOrVec::Many(v.iter().map(ToString::to_string).collect());
        // `enter` sorts before `focus_right`, `parent` after `focus_left`
        let cfg = KeysConfig {
            bind: HashMap::from([
                ("enter".to_string(), many(&["Enter", "Right"])),
                ("focus_right".to_string(), many(&[])),
                ("parent".to_string(), many(&["Backspace", "Left"])),
                ("focus_left".to_string(), many(&[])),
            ]),
            ..Default::default()
        };
        let (km, warns) = build(&cfg);
        assert!(warns.is_empty(), "{warns:?}");
        let at = |c| km.lookup(Context::Panel, &KeyEvent::new(c, KeyModifiers::NONE));
        assert_eq!(at(KeyCode::Right), Some(Action::Enter));
        assert_eq!(at(KeyCode::Left), Some(Action::Parent));
    }

    #[test]
    fn two_actions_that_swap_their_default_keys_are_no_conflict() {
        let one = |s: &str| StringOrVec::One(s.into());
        let cfg = KeysConfig {
            bind: HashMap::from([
                ("focus_left".to_string(), one("Right")),
                ("focus_right".to_string(), one("Left")),
            ]),
            ..Default::default()
        };
        let (km, warns) = build(&cfg);
        assert!(warns.is_empty(), "{warns:?}");
        let at = |c| km.lookup(Context::Panel, &KeyEvent::new(c, KeyModifiers::NONE));
        assert_eq!(at(KeyCode::Right), Some(Action::FocusLeft));
        assert_eq!(at(KeyCode::Left), Some(Action::FocusRight));
    }

    #[test]
    fn duplicate_key_warns_and_user_beats_preset() {
        // F6 is Move in the preset; user binds it to copy.
        let (km, warns) = build(&cfg("[keys.bind]\ncopy = [\"F6\"]\n"));
        assert_eq!(warns.len(), 1, "{warns:?}");
        assert!(warns[0].contains("F6"), "{warns:?}");
        assert_eq!(
            look(&km, Context::Panel, KeyCode::F(6), NONE),
            Some(Action::Copy)
        );
        assert!(
            !km.keys_for(Context::Panel, Action::Move)
                .contains(&ks("F6"))
        );
    }

    #[test]
    fn duplicate_among_user_entries_later_sorted_action_wins() {
        // sorted action names: "copy" < "delete" -> delete wins.
        let (km, warns) = build(&cfg("[keys.bind]\ndelete = \"x\"\ncopy = \"x\"\n"));
        assert_eq!(warns.len(), 1, "{warns:?}");
        assert_eq!(
            look(&km, Context::Panel, KeyCode::Char('x'), NONE),
            Some(Action::Delete)
        );
        assert!(km.keys_for(Context::Panel, Action::Copy).is_empty());
    }

    #[test]
    fn same_key_listed_twice_for_one_action_is_not_a_conflict() {
        let (km, warns) = build(&cfg("[keys.bind]\ncopy = [\"c\", \"C\", \"c\"]\n"));
        assert!(warns.is_empty(), "{warns:?}");
        assert_eq!(
            km.keys_for(Context::Panel, Action::Copy),
            vec![ks("c"), ks("C")]
        );
    }

    #[test]
    fn viewer_section_overrides_viewer_context_only() {
        let (km, warns) = build(&cfg("[keys.viewer]\nquit = \"x\"\n"));
        assert!(warns.is_empty(), "{warns:?}");
        assert_eq!(
            look(&km, Context::Viewer, KeyCode::Char('x'), NONE),
            Some(Action::Quit)
        );
        assert_eq!(look(&km, Context::Viewer, KeyCode::Char('q'), NONE), None);
        assert_eq!(
            look(&km, Context::Panel, KeyCode::Char('q'), NONE),
            Some(Action::Quit)
        );
        assert_eq!(look(&km, Context::Panel, KeyCode::Char('x'), NONE), None);
    }

    #[test]
    fn menu_and_trash_sections_apply() {
        let (km, warns) = build(&cfg(
            "[keys.menu]\nenter = \"l\"\n[keys.trash]\nparent = \"h\"\n",
        ));
        assert!(warns.is_empty(), "{warns:?}");
        assert_eq!(
            look(&km, Context::Menu, KeyCode::Char('l'), NONE),
            Some(Action::Enter)
        );
        assert_eq!(
            look(&km, Context::Trash, KeyCode::Char('h'), NONE),
            Some(Action::Parent)
        );
    }

    #[test]
    fn dialog_esc_and_enter_are_locked_against_rebinding() {
        let (km, warns) = build(&cfg("[keys.dialog]\nquit = [\"Esc\", \"Enter\"]\n"));
        assert_eq!(warns.len(), 2, "{warns:?}");
        assert_eq!(
            look(&km, Context::Dialog, KeyCode::Esc, NONE),
            Some(Action::Cancel)
        );
        assert_eq!(
            look(&km, Context::Dialog, KeyCode::Enter, NONE),
            Some(Action::Confirm)
        );
    }

    #[test]
    fn dialog_locked_keys_cannot_be_removed() {
        let (km, warns) = build(&cfg("[keys.dialog]\ncancel = []\nconfirm = \"y\"\n"));
        assert_eq!(warns.len(), 2, "{warns:?}");
        assert_eq!(
            look(&km, Context::Dialog, KeyCode::Esc, NONE),
            Some(Action::Cancel)
        );
        assert_eq!(
            look(&km, Context::Dialog, KeyCode::Enter, NONE),
            Some(Action::Confirm)
        );
        // extra key still added
        assert_eq!(
            look(&km, Context::Dialog, KeyCode::Char('y'), NONE),
            Some(Action::Confirm)
        );
    }

    #[test]
    fn dialog_extra_keys_allowed_without_warning() {
        let (km, warns) = build(&cfg("[keys.dialog]\ncancel = [\"Esc\", \"n\"]\n"));
        assert!(warns.is_empty(), "{warns:?}");
        assert_eq!(
            look(&km, Context::Dialog, KeyCode::Char('n'), NONE),
            Some(Action::Cancel)
        );
    }

    #[test]
    fn locked_keys_only_apply_to_dialog() {
        let (km, warns) = build(&cfg("[keys.menu]\ncancel = \"q\"\n"));
        assert!(warns.is_empty(), "{warns:?}");
        assert_eq!(look(&km, Context::Menu, KeyCode::Esc, NONE), None);
    }

    #[test]
    fn panel_count_is_a_named_action_with_no_default_key() {
        assert_eq!(Action::from_name("panel_count"), Some(Action::PanelCount));
        assert_eq!(Action::PanelCount.name(), "panel_count");
        for preset in ["mdir", "classic", "vim"] {
            if let Some(km) = Keymap::preset(preset) {
                for ctx in [Context::Panel, Context::Trash] {
                    assert!(km.keys_for(ctx, Action::PanelCount).is_empty(), "{preset}");
                }
            }
        }
    }

    #[test]
    fn third_column_is_a_named_action_with_no_default_key() {
        assert_eq!(Action::from_name("third_column"), Some(Action::ThirdColumn));
        assert_eq!(Action::ThirdColumn.name(), "third_column");
        for preset in ["mdir", "classic", "vim"] {
            if let Some(km) = Keymap::preset(preset) {
                for ctx in [Context::Panel, Context::Trash] {
                    assert!(km.keys_for(ctx, Action::ThirdColumn).is_empty(), "{preset}");
                }
            }
        }
        // a user may bind one
        let (km, warns) = build(&cfg("[keys.bind]\nthird_column = [\"Ctrl+B\"]\n"));
        assert!(warns.is_empty(), "{warns:?}");
        assert_eq!(
            look(&km, Context::Panel, KeyCode::Char('b'), CTRL),
            Some(Action::ThirdColumn)
        );
    }

    #[test]
    fn keys_for_lists_preset_order() {
        let km = mdir();
        assert_eq!(
            km.keys_for(Context::Panel, Action::Copy),
            vec![ks("F5"), ks("Alt+5")]
        );
        assert_eq!(km.keys_for(Context::Panel, Action::Quit)[0], ks("F10"));
        assert!(km.keys_for(Context::Viewer, Action::Copy).is_empty());
    }

    #[test]
    fn a_mac_calls_the_alt_key_opt() {
        let key: KeySpec = "Ctrl+Alt+F7".parse().unwrap();
        assert_eq!(key.to_string(), "Ctrl+Alt+F7");
        with_mac_names(|| {
            assert_eq!(key.to_string(), "Ctrl+Opt+F7");
            assert_eq!(with_key_names("F5/Alt+X · Ctrl/Alt"), "F5/Opt+X · Ctrl/Opt");
            assert_eq!(key.to_string().parse(), Ok(key), "read back");
        });
        assert_eq!(with_key_names("F5/Alt+X"), "F5/Alt+X");
        assert_eq!(alt_name().len(), with_mac_names(alt_name).len());
        // in the settings all three names are the same key, on every computer
        for name in ["Opt+M", "option+m", "OPTION+M"] {
            assert_eq!(name.parse::<KeySpec>(), "Alt+M".parse(), "{name}");
        }
    }

    #[test]
    fn describe_groups_keys_per_action() {
        let km = mdir();
        let d = km.describe(Context::Panel);
        let copy = d.iter().find(|(_, a)| *a == Action::Copy).unwrap();
        assert_eq!(copy.0, "F5, Alt+5");
        assert_eq!(d.iter().filter(|(_, a)| *a == Action::Copy).count(), 1);
    }

    #[test]
    fn plan_example_toml_parses() {
        let src = r#"
[keys]
preset = "mdir"
[keys.bind]
copy        = ["F5", "c"]
delete      = ["F8", "Delete"]
quit        = ["F10", "Ctrl+W"]
toggle_mode = "Ctrl+T"
view        = []
"#;
        let (km, warns) = build(&cfg(src));
        assert!(warns.is_empty(), "{warns:?}");
        let p = |c, m| look(&km, Context::Panel, c, m);
        assert_eq!(p(KeyCode::Char('c'), NONE), Some(Action::Copy));
        assert_eq!(p(KeyCode::Delete, NONE), Some(Action::Delete));
        assert_eq!(p(KeyCode::F(8), NONE), Some(Action::Delete));
        assert_eq!(p(KeyCode::Char('w'), CTRL), Some(Action::Quit));
        assert_eq!(p(KeyCode::F(10), NONE), Some(Action::Quit));
        assert_eq!(p(KeyCode::Char('q'), NONE), None); // quit replaced
        assert_eq!(p(KeyCode::Char('t'), CTRL), Some(Action::ToggleMode));
        assert_eq!(p(KeyCode::F(3), NONE), None);
        assert_eq!(
            km.describe(Context::Panel)
                .iter()
                .find(|(_, a)| *a == Action::View),
            None
        );
    }

    #[test]
    fn action_names_are_snake_case() {
        for (n, a) in [
            ("cursor_up", Action::CursorUp),
            ("quit_no_cd", Action::QuitNoCd),
            ("move", Action::Move),
            ("trash_view", Action::TrashView),
            ("open_with", Action::OpenWith),
            ("cancel_job", Action::CancelJob),
        ] {
            assert_eq!(Action::from_name(n), Some(a));
        }
        assert_eq!(Action::from_name("nope"), None);
    }

    #[test]
    fn hotlist_jumps_have_no_default_key_and_can_be_bound() {
        let km = mdir();
        for n in 1..=9u32 {
            let c = char::from_digit(n, 10).unwrap();
            for mods in [NONE, CTRL, ALT] {
                let got = look(&km, Context::Panel, KeyCode::Char(c), mods);
                assert!(
                    got.is_none_or(|a| a.hotlist_number().is_none()),
                    "{mods:?} {c}: {got:?}"
                );
            }
            assert_eq!(
                Action::from_name(&format!("hotlist{n}"))
                    .unwrap()
                    .hotlist_number(),
                Some(n as usize)
            );
        }
        let (km, w) = build(&cfg(
            "[keys.bind]\nhotlist3 = [\"Alt+!\", \"Ctrl+F9\"]\nhotlist1 = \"Ctrl+1\"\n",
        ));
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(
            look(&km, Context::Panel, KeyCode::Char('!'), ALT),
            Some(Action::Hotlist3)
        );
        assert_eq!(
            look(&km, Context::Panel, KeyCode::F(9), CTRL),
            Some(Action::Hotlist3)
        );
        assert_eq!(
            look(&km, Context::Panel, KeyCode::Char('1'), CTRL),
            Some(Action::Hotlist1)
        );
    }

    #[test]
    fn a_users_own_ctrl_f5_wins_over_reload() {
        let (km, w) = build(&cfg("[keys.bind]\nmonitor = \"Ctrl+F5\"\n"));
        assert_eq!(
            look(&km, Context::Panel, KeyCode::F(5), CTRL),
            Some(Action::Monitor)
        );
        assert!(km.keys_for(Context::Panel, Action::Reload).is_empty());
        assert!(w.iter().any(|w| w.contains("bound to both")), "{w:?}");
    }

    #[test]
    fn ctrl_f5_reloads_the_panel_in_both_presets() {
        for name in ["mdir", "vim"] {
            let km = Keymap::preset(name).unwrap();
            assert_eq!(
                look(&km, Context::Panel, KeyCode::F(5), CTRL),
                Some(Action::Reload),
                "{name}"
            );
            assert_eq!(
                km.keys_for(Context::Panel, Action::Reload),
                vec![ks("Ctrl+F5")],
                "{name}"
            );
            // F5 stays Copy, and no other view takes the chord
            assert_eq!(
                look(&km, Context::Panel, KeyCode::F(5), NONE),
                Some(Action::Copy),
                "{name}"
            );
            assert_eq!(look(&km, Context::Trash, KeyCode::F(5), CTRL), None);
        }
        assert_eq!(Action::from_name("reload"), Some(Action::Reload));
    }

    #[test]
    fn the_hotlist_list_has_keys_for_label_move_separator_and_add() {
        let km = mdir();
        assert_eq!(
            look(&km, Context::Menu, KeyCode::Char('r'), NONE),
            Some(Action::Rename)
        );
        assert_eq!(
            look(&km, Context::Menu, KeyCode::F(2), NONE),
            Some(Action::Rename)
        );
        assert_eq!(
            look(&km, Context::Menu, KeyCode::Up, SHIFT),
            Some(Action::ItemUp)
        );
        assert_eq!(
            look(&km, Context::Menu, KeyCode::Up, ALT),
            Some(Action::ItemUp)
        );
        assert_eq!(
            look(&km, Context::Menu, KeyCode::Down, SHIFT),
            Some(Action::ItemDown)
        );
        assert_eq!(
            look(&km, Context::Menu, KeyCode::Down, ALT),
            Some(Action::ItemDown)
        );
        assert_eq!(
            look(&km, Context::Menu, KeyCode::Char('-'), NONE),
            Some(Action::Separator)
        );
        assert_eq!(
            look(&km, Context::Menu, KeyCode::Char('a'), NONE),
            Some(Action::AddLabeled)
        );
        assert_eq!(
            look(&km, Context::Menu, KeyCode::Enter, SHIFT),
            Some(Action::AddLabeled)
        );
        assert_eq!(
            look(&km, Context::Menu, KeyCode::Up, NONE),
            Some(Action::CursorUp)
        );
    }

    #[test]
    fn the_hotlist_list_has_keys_for_adding_a_pair() {
        let km = mdir();
        assert_eq!(
            look(&km, Context::Menu, KeyCode::Char('p'), NONE),
            Some(Action::AddPair)
        );
        assert_eq!(
            look(&km, Context::Menu, KeyCode::Char('P'), SHIFT),
            Some(Action::AddPairLabeled)
        );
        assert_eq!(Action::from_name("add_pair"), Some(Action::AddPair));
        assert_eq!(
            Action::from_name("add_pair_labeled"),
            Some(Action::AddPairLabeled)
        );
    }
    // ---- HDIR-166: delete without the trash ----

    #[test]
    fn shift_f8_and_shift_delete_delete_for_good_in_the_panel_and_the_trash_view() {
        for preset in ["mdir", "vim"] {
            let km = Keymap::preset(preset).unwrap();
            for ctx in [Context::Panel, Context::Trash] {
                for code in [KeyCode::F(8), KeyCode::Delete] {
                    assert_eq!(
                        look(&km, ctx, code, SHIFT),
                        Some(Action::DeletePermanent),
                        "{preset} {ctx:?} {code:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn the_trash_delete_keys_keep_their_meaning() {
        for preset in ["mdir", "vim"] {
            let km = Keymap::preset(preset).unwrap();
            assert_eq!(
                look(&km, Context::Panel, KeyCode::F(8), NONE),
                Some(Action::Delete)
            );
            assert_eq!(
                look(&km, Context::Panel, KeyCode::Char('8'), ALT),
                Some(Action::Delete)
            );
            assert_eq!(
                look(&km, Context::Trash, KeyCode::F(8), NONE),
                Some(Action::Delete)
            );
            // a bare Delete is F8: to the trash, and in the trash view the purge
            for ctx in [Context::Panel, Context::Trash] {
                assert_eq!(
                    look(&km, ctx, KeyCode::Delete, NONE),
                    Some(Action::Delete),
                    "{preset} {ctx:?}"
                );
            }
            // other modifiers of the same keys are other keys
            for mods in [CTRL, ALT, CTRL | SHIFT] {
                assert_ne!(
                    look(&km, Context::Panel, KeyCode::Delete, mods),
                    Some(Action::DeletePermanent)
                );
            }
            assert_ne!(
                look(&km, Context::Panel, KeyCode::F(8), ALT),
                Some(Action::DeletePermanent)
            );
        }
        let vim = Keymap::preset("vim").unwrap();
        assert_eq!(
            look(&vim, Context::Panel, KeyCode::Char('d'), NONE),
            Some(Action::Delete)
        );
    }

    #[test]
    fn a_user_binding_named_delete_with_a_plain_delete_key_does_not_catch_shift_delete() {
        // README's example: delete = ["F8", "Delete"]
        let (km, warns) = build(&cfg("[keys.bind]\ndelete = [\"F8\", \"Delete\"]\n"));
        assert!(warns.is_empty(), "{warns:?}");
        assert_eq!(
            look(&km, Context::Panel, KeyCode::Delete, NONE),
            Some(Action::Delete)
        );
        assert_eq!(
            look(&km, Context::Panel, KeyCode::Delete, SHIFT),
            Some(Action::DeletePermanent)
        );
    }

    #[test]
    fn delete_permanent_can_be_remapped_like_the_other_actions() {
        assert_eq!(
            Action::from_name("delete_permanent"),
            Some(Action::DeletePermanent)
        );
        let (km, warns) = build(&cfg(
            "[keys.bind]\ndelete_permanent = [\"Ctrl+F12\"]\n[keys.trash]\ndelete_permanent = \"Ctrl+P\"\n",
        ));
        assert!(warns.is_empty(), "{warns:?}");
        assert_eq!(
            look(&km, Context::Panel, KeyCode::F(12), CTRL),
            Some(Action::DeletePermanent)
        );
        assert_eq!(look(&km, Context::Panel, KeyCode::F(8), SHIFT), None);
        assert_eq!(look(&km, Context::Panel, KeyCode::Delete, SHIFT), None);
        assert_eq!(
            look(&km, Context::Trash, KeyCode::Char('p'), CTRL),
            Some(Action::DeletePermanent)
        );
        assert_eq!(look(&km, Context::Trash, KeyCode::F(8), SHIFT), None);
        // F8 is untouched
        assert_eq!(
            look(&km, Context::Panel, KeyCode::F(8), NONE),
            Some(Action::Delete)
        );
        // off
        let (km, warns) = build(&cfg("[keys.bind]\ndelete_permanent = []\n"));
        assert!(warns.is_empty(), "{warns:?}");
        assert_eq!(look(&km, Context::Panel, KeyCode::F(8), SHIFT), None);
    }

    #[test]
    fn no_default_key_is_shadowed_by_another_action_in_either_preset() {
        type Table = &'static [(Action, &'static [&'static str])];
        let tables: [(Context, Table); 9] = [
            (Context::Panel, MDIR_PANEL),
            (Context::Viewer, MDIR_VIEWER),
            (Context::Dialog, MDIR_DIALOG),
            (Context::Menu, MDIR_MENU),
            (Context::Trash, MDIR_TRASH),
            (Context::Tree, MDIR_TREE),
            (Context::Search, MDIR_SEARCH),
            (Context::Compare, MDIR_COMPARE),
            (Context::DirCompare, MDIR_DIRCOMPARE),
        ];
        let km = mdir();
        for (ctx, table) in tables {
            for (action, keys) in table {
                for k in *keys {
                    let spec = ks(k);
                    let got = km.maps[&ctx]
                        .iter()
                        .find(|(s, _)| *s == spec)
                        .map(|(_, a)| *a);
                    // MDIR_PANEL lists `:` and `q` twice for the same action
                    assert_eq!(got, Some(*action), "{ctx:?} {k}");
                }
            }
        }
        // the vim keys layered on the panel do not take the new keys
        let vim = Keymap::preset("vim").unwrap();
        for (_, keys) in VIM_PANEL {
            for k in *keys {
                assert_ne!(ks(k), ks("Shift+F8"));
                assert_ne!(ks(k), ks("Shift+Delete"));
            }
        }
        assert_eq!(
            vim.keys_for(Context::Panel, Action::DeletePermanent),
            vec![ks("Shift+F8"), ks("Shift+Delete")]
        );
    }

    #[test]
    fn properties_is_alt_i_first_and_alt_enter_in_both_presets() {
        for name in ["mdir", "vim"] {
            let km = Keymap::preset(name).unwrap();
            assert_eq!(
                look(&km, Context::Panel, KeyCode::Char('i'), ALT),
                Some(Action::Properties),
                "{name}"
            );
            assert_eq!(
                look(&km, Context::Panel, KeyCode::Enter, ALT),
                Some(Action::Properties),
                "{name}"
            );
            let keys: Vec<String> = km
                .keys_for(Context::Panel, Action::Properties)
                .iter()
                .map(ToString::to_string)
                .collect();
            assert_eq!(keys, ["Alt+I", "Alt+Enter"], "{name}");
            // the plain and Shift variants keep their meaning
            assert_eq!(
                look(&km, Context::Panel, KeyCode::Enter, NONE),
                Some(Action::Enter),
                "{name}"
            );
            assert_eq!(
                look(&km, Context::Panel, KeyCode::Enter, SHIFT),
                Some(Action::OpenWith),
                "{name}"
            );
        }
    }

    #[test]
    fn properties_can_be_rebound_under_keys_bind() {
        assert_eq!(Action::from_name("properties"), Some(Action::Properties));
        let (km, w) = build(&cfg("[keys.bind]\nproperties = \"Alt+U\"\n"));
        assert_eq!(w, Vec::<String>::new());
        assert_eq!(
            look(&km, Context::Panel, KeyCode::Char('u'), ALT),
            Some(Action::Properties)
        );
        assert_eq!(look(&km, Context::Panel, KeyCode::Char('i'), ALT), None);
        assert_eq!(look(&km, Context::Panel, KeyCode::Enter, ALT), None);
        // a key another action has: the new binding wins, with one warning
        let (km, w) = build(&cfg("[keys.bind]\nproperties = \"F2\"\n"));
        assert_eq!(
            w,
            ["[keys.bind] key 'F2' bound to both Rename and Properties; using Properties"]
        );
        assert_eq!(
            look(&km, Context::Panel, KeyCode::F(2), NONE),
            Some(Action::Properties)
        );
    }
}

#[cfg(test)]
mod follow_keys_tests {
    use super::*;

    const NONE: KeyModifiers = KeyModifiers::NONE;
    const ALT: KeyModifiers = KeyModifiers::ALT;
    const SHIFT: KeyModifiers = KeyModifiers::SHIFT;

    fn look(km: &Keymap, ctx: Context, code: KeyCode, mods: KeyModifiers) -> Option<Action> {
        km.lookup(ctx, &KeyEvent::new(code, mods))
    }

    fn cfg(toml_src: &str) -> KeysConfig {
        #[derive(Deserialize)]
        struct Root {
            keys: KeysConfig,
        }
        toml::from_str::<Root>(toml_src).unwrap().keys
    }

    #[test]
    fn follow_log_keys_are_in_every_preset_and_free_in_every_other_context() {
        for name in ["mdir", "vim"] {
            let km = Keymap::preset(name).unwrap();
            assert_eq!(
                look(&km, Context::Panel, KeyCode::F(3), SHIFT),
                Some(Action::FollowLog),
                "{name}"
            );
            assert_eq!(
                look(&km, Context::Panel, KeyCode::Char('v'), ALT),
                Some(Action::FollowLog),
                "{name}"
            );
            // the plain keys keep their meaning
            assert_eq!(
                look(&km, Context::Panel, KeyCode::F(3), NONE),
                Some(Action::View)
            );
            for ctx in [
                Context::Viewer,
                Context::Dialog,
                Context::Menu,
                Context::Tree,
                Context::Search,
                Context::Compare,
                Context::DirCompare,
            ] {
                assert_eq!(look(&km, ctx, KeyCode::F(3), SHIFT), None, "{name} {ctx:?}");
                assert_eq!(
                    look(&km, ctx, KeyCode::Char('v'), ALT),
                    None,
                    "{name} {ctx:?}"
                );
            }
            // no other panel action took them
            let others = km
                .describe(Context::Panel)
                .into_iter()
                .filter(|(keys, a)| *a != Action::FollowLog && keys.contains("Shift+F3"))
                .count();
            assert_eq!(others, 0);
            assert_eq!(km.keys_for(Context::Panel, Action::FollowLog).len(), 2);
        }
        let (_, warns) = build(&KeysConfig::default());
        assert!(warns.is_empty(), "{warns:?}");
    }

    #[test]
    fn the_disk_usage_key_is_in_every_preset_and_takes_no_other_actions_key() {
        for name in ["mdir", "vim"] {
            let km = Keymap::preset(name).unwrap();
            assert_eq!(
                look(&km, Context::Panel, KeyCode::Char('b'), ALT),
                Some(Action::DiskUsage),
                "{name}"
            );
            assert_eq!(km.keys_for(Context::Panel, Action::DiskUsage).len(), 1);
            let others = km
                .describe(Context::Panel)
                .into_iter()
                .filter(|(keys, a)| *a != Action::DiskUsage && keys.contains("Alt+B"))
                .count();
            assert_eq!(others, 0, "{name}");
        }
        assert_eq!(Action::from_name("disk_usage"), Some(Action::DiskUsage));
        assert_eq!(Action::DiskUsage.name(), "disk_usage");
        let (_, warns) = build(&KeysConfig::default());
        assert!(warns.is_empty(), "{warns:?}");
    }

    #[test]
    fn the_go_to_path_key_is_in_every_preset_and_takes_no_other_actions_key() {
        for name in ["mdir", "vim"] {
            let km = Keymap::preset(name).unwrap();
            assert_eq!(
                look(
                    &km,
                    Context::Panel,
                    KeyCode::Char('g'),
                    KeyModifiers::CONTROL
                ),
                Some(Action::GoToPath),
                "{name}"
            );
            assert_eq!(km.keys_for(Context::Panel, Action::GoToPath).len(), 1);
            let others = km
                .describe(Context::Panel)
                .into_iter()
                .filter(|(keys, a)| *a != Action::GoToPath && keys.contains("Ctrl+G"))
                .count();
            assert_eq!(others, 0, "{name}");
        }
        assert_eq!(Action::from_name("go_to_path"), Some(Action::GoToPath));
        assert_eq!(Action::GoToPath.name(), "go_to_path");
        let (_, warns) = build(&KeysConfig::default());
        assert!(warns.is_empty(), "{warns:?}");
    }

    #[test]
    fn the_monitor_key_is_in_every_preset_and_takes_no_other_actions_key() {
        for name in ["mdir", "vim"] {
            let km = Keymap::preset(name).unwrap();
            assert_eq!(
                look(&km, Context::Panel, KeyCode::Char('m'), ALT),
                Some(Action::Monitor),
                "{name}"
            );
            assert_eq!(km.keys_for(Context::Panel, Action::Monitor).len(), 1);
            let others = km
                .describe(Context::Panel)
                .into_iter()
                .filter(|(keys, a)| *a != Action::Monitor && keys.contains("Alt+M"))
                .count();
            assert_eq!(others, 0, "{name}");
        }
        assert_eq!(Action::from_name("monitor"), Some(Action::Monitor));
        assert_eq!(Action::Monitor.name(), "monitor");
        // the name of the first version (the ports pane) in a config file still works
        assert_eq!(Action::from_name("ports"), Some(Action::Monitor));
        let (_, warns) = build(&KeysConfig::default());
        assert!(warns.is_empty(), "{warns:?}");
    }

    #[test]
    fn the_system_monitor_has_no_default_key_but_can_be_bound() {
        for name in ["mdir", "vim"] {
            let km = Keymap::preset(name).unwrap();
            assert!(
                km.keys_for(Context::Panel, Action::SystemMonitor)
                    .is_empty(),
                "{name}"
            );
        }
        assert_eq!(
            Action::from_name("system_monitor"),
            Some(Action::SystemMonitor)
        );
        assert_eq!(Action::SystemMonitor.name(), "system_monitor");
        let (km, warns) = build(&cfg("[keys.bind]\nsystem_monitor = [\"Ctrl+W\"]\n"));
        assert_eq!(
            look(
                &km,
                Context::Panel,
                KeyCode::Char('w'),
                KeyModifiers::CONTROL
            ),
            Some(Action::SystemMonitor)
        );
        assert!(warns.is_empty(), "{warns:?}");
    }

    #[test]
    fn when_a_config_binds_both_the_old_and_the_new_name_the_new_one_wins() {
        let (km, warns) = build(&cfg(
            "[keys.bind]\nports = [\"Ctrl+W\"]\nmonitor = [\"Ctrl+H\"]\n",
        ));
        let ctrl = |c| look(&km, Context::Panel, KeyCode::Char(c), KeyModifiers::CONTROL);
        assert_eq!(ctrl('h'), Some(Action::Monitor));
        assert_ne!(ctrl('w'), Some(Action::Monitor), "the old name is ignored");
        assert!(warns.iter().any(|w| w.contains("ports")), "{warns:?}");
        // the old name alone still binds
        let (km, warns) = build(&cfg("[keys.bind]\nports = [\"Ctrl+W\"]\n"));
        assert_eq!(
            look(
                &km,
                Context::Panel,
                KeyCode::Char('w'),
                KeyModifiers::CONTROL
            ),
            Some(Action::Monitor)
        );
        assert!(warns.is_empty(), "{warns:?}");
    }

    #[test]
    fn the_trash_context_has_the_follow_keys_to_close_a_pane_or_say_why_not() {
        for name in ["mdir", "vim"] {
            let km = Keymap::preset(name).unwrap();
            assert_eq!(
                look(&km, Context::Trash, KeyCode::F(3), SHIFT),
                Some(Action::FollowLog),
                "{name}"
            );
            assert_eq!(
                look(&km, Context::Trash, KeyCode::Char('v'), ALT),
                Some(Action::FollowLog),
                "{name}"
            );
        }
    }

    #[test]
    fn a_user_follow_log_key_reaches_the_trash_context_unless_it_has_its_own() {
        let (km, warns) = build(&cfg("[keys.bind]\nfollow_log = [\"Ctrl+W\"]\n"));
        assert!(warns.is_empty(), "{warns:?}");
        let t = |c, m| look(&km, Context::Trash, KeyCode::Char(c), m);
        assert_eq!(t('w', KeyModifiers::CONTROL), Some(Action::FollowLog));
        assert_eq!(t('v', ALT), None, "the preset key is gone there too");
        assert_eq!(
            look(&km, Context::Trash, KeyCode::F(3), SHIFT),
            None,
            "the preset key is gone there too"
        );
        let (km, warns) = build(&cfg(
            "[keys.bind]\nfollow_log = [\"Ctrl+W\"]\n[keys.trash]\nfollow_log = [\"Ctrl+B\"]\n",
        ));
        assert!(warns.is_empty(), "{warns:?}");
        let t = |c, m| look(&km, Context::Trash, KeyCode::Char(c), m);
        assert_eq!(t('b', KeyModifiers::CONTROL), Some(Action::FollowLog));
        assert_eq!(t('w', KeyModifiers::CONTROL), None);
    }

    #[test]
    fn the_follow_context_has_its_own_table_and_vim_adds_its_list_keys() {
        let km = Keymap::preset("mdir").unwrap();
        let f = |c, m| look(&km, Context::Follow, c, m);
        assert_eq!(f(KeyCode::Up, NONE), Some(Action::CursorUp));
        assert_eq!(f(KeyCode::Down, NONE), Some(Action::CursorDown));
        assert_eq!(f(KeyCode::PageUp, NONE), Some(Action::PageUp));
        assert_eq!(f(KeyCode::PageDown, NONE), Some(Action::PageDown));
        assert_eq!(f(KeyCode::Home, NONE), Some(Action::Home));
        assert_eq!(f(KeyCode::End, NONE), Some(Action::End));
        assert_eq!(f(KeyCode::Left, NONE), Some(Action::ScrollLeft));
        assert_eq!(f(KeyCode::Right, NONE), Some(Action::ScrollRight));
        assert_eq!(f(KeyCode::Char(' '), NONE), Some(Action::FollowPause));
        assert_eq!(f(KeyCode::Char('/'), NONE), Some(Action::Search));
        assert_eq!(f(KeyCode::Char('n'), NONE), Some(Action::SearchNext));
        assert_eq!(f(KeyCode::Char('f'), NONE), Some(Action::FollowFull));
        assert_eq!(f(KeyCode::Char('&'), NONE), Some(Action::FollowFilter));
        assert_eq!(f(KeyCode::Enter, NONE), Some(Action::FollowFull));
        assert_eq!(f(KeyCode::F(3), NONE), Some(Action::FollowFull));
        assert_eq!(f(KeyCode::Tab, NONE), Some(Action::SwitchPanel));
        assert_eq!(f(KeyCode::Esc, NONE), Some(Action::Cancel));
        assert_eq!(f(KeyCode::Char('q'), NONE), Some(Action::Quit));
        assert_eq!(f(KeyCode::F(10), NONE), Some(Action::Quit));
        assert_eq!(f(KeyCode::F(3), SHIFT), Some(Action::FollowLog));
        assert_eq!(f(KeyCode::Char('v'), ALT), Some(Action::FollowLog));
        assert_eq!(f(KeyCode::Char('j'), NONE), None);
        // reached while a Korean keyboard types syllables (a plain letter is not)
        let ctrl = KeyModifiers::CONTROL;
        assert_eq!(f(KeyCode::Char('f'), ctrl), Some(Action::FollowFilter));
        assert_eq!(f(KeyCode::Char('n'), ctrl), Some(Action::SearchNext));
        let vim = Keymap::preset("vim").unwrap();
        let v = |c, m| look(&vim, Context::Follow, c, m);
        assert_eq!(v(KeyCode::Char('j'), NONE), Some(Action::CursorDown));
        assert_eq!(v(KeyCode::Char('k'), NONE), Some(Action::CursorUp));
        assert_eq!(v(KeyCode::Char('g'), NONE), Some(Action::Home));
        assert_eq!(v(KeyCode::Char('G'), NONE), Some(Action::End));
    }

    #[test]
    fn the_viewer_and_follow_contexts_bind_capital_j_and_f_for_the_json_log_view() {
        let km = Keymap::preset("mdir").unwrap();
        for ctx in [Context::Viewer, Context::Follow] {
            assert_eq!(
                look(&km, ctx, KeyCode::Char('J'), NONE),
                Some(Action::ToggleJson),
                "{ctx:?}"
            );
            assert_eq!(
                look(&km, ctx, KeyCode::Char('J'), SHIFT),
                Some(Action::ToggleJson),
                "{ctx:?}"
            );
            assert_eq!(
                look(&km, ctx, KeyCode::Char('&'), NONE),
                Some(Action::FollowFilter),
                "{ctx:?}"
            );
            assert_eq!(
                look(&km, ctx, KeyCode::Char('f'), KeyModifiers::CONTROL),
                Some(Action::FollowFilter),
                "{ctx:?}"
            );
        }
    }

    #[test]
    fn the_follow_actions_have_config_names_and_the_follow_section_remaps() {
        for (name, a) in [
            ("follow_log", Action::FollowLog),
            ("follow_pause", Action::FollowPause),
            ("follow_filter", Action::FollowFilter),
            ("follow_full", Action::FollowFull),
        ] {
            assert_eq!(Action::from_name(name), Some(a));
            assert_eq!(a.name(), name);
        }
        let (km, warns) = build(&cfg(
            "[keys.follow]\nfollow_pause = [\"p\"]\nfollow_filter = \"Ctrl+F\"\n[keys.bind]\nfollow_log = [\"Ctrl+W\"]\n",
        ));
        assert!(warns.is_empty(), "{warns:?}");
        let f = |c, m| look(&km, Context::Follow, c, m);
        assert_eq!(f(KeyCode::Char('p'), NONE), Some(Action::FollowPause));
        assert_eq!(f(KeyCode::Char(' '), NONE), None);
        assert_eq!(
            f(KeyCode::Char('f'), KeyModifiers::CONTROL),
            Some(Action::FollowFilter)
        );
        assert_eq!(
            look(
                &km,
                Context::Panel,
                KeyCode::Char('w'),
                KeyModifiers::CONTROL
            ),
            Some(Action::FollowLog)
        );
        assert_eq!(look(&km, Context::Panel, KeyCode::F(3), SHIFT), None);
    }

    #[test]
    fn menus_have_alt_a_for_the_aliases_and_a_colon_for_the_command_line() {
        for name in ["mdir", "vim"] {
            let km = Keymap::preset(name).unwrap();
            assert_eq!(
                look(&km, Context::Panel, KeyCode::Char('a'), ALT),
                Some(Action::Aliases),
                "{name}"
            );
            assert_eq!(
                look(&km, Context::Menu, KeyCode::Char(':'), NONE),
                Some(Action::CommandLine),
                "{name}"
            );
            // the keys the aliases popup lists come from the menu keys
            assert_eq!(
                km.keys_for(Context::Menu, Action::AddLabeled)
                    .first()
                    .map(|k| k.to_string()),
                Some("a".to_string()),
                "{name}"
            );
        }
        // a user can rebind it
        let (km, warns) = build(&cfg("[keys.menu]\ncommand_line = [\"Ctrl+O\"]\n"));
        assert!(warns.is_empty(), "{warns:?}");
        assert_eq!(look(&km, Context::Menu, KeyCode::Char(':'), NONE), None);
        assert_eq!(
            look(
                &km,
                Context::Menu,
                KeyCode::Char('o'),
                KeyModifiers::CONTROL
            ),
            Some(Action::CommandLine)
        );
    }

    // ---- HDIR-255: trash view selection helpers ----

    #[test]
    fn the_trash_view_has_keys_to_select_old_items_and_change_the_order() {
        for name in ["mdir", "vim"] {
            let km = Keymap::preset(name).unwrap();
            let t = |c, m| look(&km, Context::Trash, KeyCode::Char(c), m);
            assert_eq!(
                t('+', KeyModifiers::NONE),
                Some(Action::SelectOlder),
                "{name}"
            );
            assert_eq!(
                t('+', KeyModifiers::SHIFT),
                Some(Action::SelectOlder),
                "{name}"
            );
            assert_eq!(t('s', KeyModifiers::CONTROL), Some(Action::Sort), "{name}");
            assert_eq!(t('s', KeyModifiers::ALT), Some(Action::Sort), "{name}");
        }
        assert_eq!(Action::from_name("select_older"), Some(Action::SelectOlder));
        let (km, warns) = build(&cfg("[keys.trash]\nselect_older = \"o\"\nsort = \"z\"\n"));
        assert!(warns.is_empty(), "{warns:?}");
        let t = |c| look(&km, Context::Trash, KeyCode::Char(c), KeyModifiers::NONE);
        assert_eq!(t('o'), Some(Action::SelectOlder));
        assert_eq!(t('z'), Some(Action::Sort));
        assert_eq!(t('+'), None);
    }
}
