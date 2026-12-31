//! The leader key menu (HDIR-247): `\` opens a popup of single-key commands
//! and groups, for terminals where a multiplexer (herdr, tmux, zellij) takes
//! the Ctrl and Alt chords first. This module is pure: the menu tree, the
//! default menus, the config merge and the navigation state machine. The app
//! glue is `app/leader_glue.rs`; the popup is drawn by
//! [`crate::key_hints::render_box_with_head`].

use crate::help_table::{Row, Section};
use crate::i18n::t;
use crate::keymap::{Action, Context, Keymap, KeysConfig};
use crate::leader_table::Band;
use crate::panel::SortKey;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

/// What a menu entry does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cmd {
    /// Run a keymap action in the menu's context.
    Action(Action),
    /// Order the active panel by this key (again on the same key: reversed).
    Sort(SortKey),
    /// Order the active panel by this key, the other way round.
    SortDown(SortKey),
    /// Reverse the active panel's order.
    SortReverse,
    /// Back to the order a panel starts with.
    SortDefault,
    /// Press the F key with this number in a pane whose F keys are its own
    /// (Docker, services): `"f4"` in the config.
    Key(u8),
    /// Press this letter, a command of the pane that no action stands for
    /// (Git): `"key_h"` in the config.
    Letter(char),
}

impl Cmd {
    /// The key a pane is pressed with for an entry that stands for one.
    pub fn key_code(self) -> Option<KeyCode> {
        match self {
            Cmd::Key(n) => Some(KeyCode::F(n)),
            Cmd::Letter(c) => Some(KeyCode::Char(c)),
            Cmd::Action(_)
            | Cmd::Sort(_)
            | Cmd::SortDown(_)
            | Cmd::SortReverse
            | Cmd::SortDefault => None,
        }
    }
}

/// How an entry is named on screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Label {
    /// The command's own name.
    Auto,
    /// Korean and English.
    Text(&'static str, &'static str),
    /// A name from the config.
    Raw(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    Cmd(Cmd),
    Group(Group),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub key: char,
    pub label: Label,
    pub node: Node,
    /// A default digit that stands for an F key: the popup sets these out in
    /// a block of their own. An entry from the config never is one.
    pub fkey: bool,
}

/// A list of entries: the menu itself or a submenu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub title: Label,
    pub items: Vec<Item>,
}

/// The resolved menus and the keys that open them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Leader {
    /// Empty = the menu is off.
    pub keys: Vec<char>,
    pub panel: Group,
    pub trash: Group,
    pub viewer: Group,
    pub search: Group,
    pub cleanup: Group,
    pub docker: Group,
    pub services: Group,
    pub packages: Group,
    pub cron: Group,
    pub env: Group,
    pub companion: Group,
    pub wiki: Group,
    pub plugin: Group,
    pub git: Group,
    pub shell: Group,
    pub favorites: Group,
    pub aliases: Group,
    pub locations: Group,
}

/// Every context with a menu, and the name of its config table.
pub const MENUS: [(Context, &str); 18] = [
    (Context::Panel, "keys.leader"),
    (Context::Trash, "keys.leader_trash"),
    (Context::Viewer, "keys.leader_viewer"),
    (Context::Search, "keys.leader_search"),
    (Context::Cleanup, "keys.leader_cleanup"),
    (Context::Docker, "keys.leader_docker"),
    (Context::Services, "keys.leader_services"),
    (Context::Packages, "keys.leader_packages"),
    (Context::Cron, "keys.leader_cron"),
    (Context::Env, "keys.leader_env"),
    (Context::Companion, "keys.leader_companion"),
    (Context::Wiki, "keys.leader_wiki"),
    (Context::Plugin, "keys.leader_plugin"),
    (Context::Git, "keys.leader_git"),
    (Context::Shell, "keys.leader_shell"),
    (Context::Favorites, "keys.leader_favorites"),
    (Context::Aliases, "keys.leader_aliases"),
    (Context::Locations, "keys.leader_locations"),
];

/// A key as the menu sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavKey {
    Char(char),
    Esc,
    Backspace,
    /// The arrows move the highlight; see [`Nav::press`].
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    /// Runs or opens the highlighted entry.
    Enter,
    /// Anything else (a function key, Tab, an Alt chord...).
    Other,
}

/// What a key did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// The menu stays (a group was entered or left).
    Stay,
    /// Close the menu and run this.
    Run(Cmd),
    /// Close the menu, nothing else.
    Close,
    /// A key with no entry: close and say so.
    Unknown,
}

/// Where in the menu tree the user is: the keys pressed after the leader.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Nav {
    pub path: Vec<char>,
    /// The key of the highlighted entry; `None` until an arrow is pressed.
    pub at: Option<char>,
    /// The screen the menu was drawn on last (width, height): the arrows
    /// move over the entries as they stand there.
    pub screen: (u16, u16),
}

/// An arrow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    Up,
    Down,
    Left,
    Right,
}

/// The entries the menu shows on a screen of this size, in reading order,
/// each with its place. The same layout as [`render`] draws.
pub fn cells(nav: &Nav, root: &Group, leader: char, area: Rect) -> Vec<(char, Rect)> {
    let title = nav.title(root, leader);
    let hint = hint(nav, leader);
    let group = nav.group(root);
    let bands = bands(group);
    let first = |k: &str| k.chars().next().unwrap_or_default();
    let mut out: Vec<(char, Rect)> = match crate::leader_table::cells(&bands, &title, &hint, area) {
        Some(places) => bands
            .iter()
            .flat_map(|b| &b.items)
            .map(|(k, _)| first(k))
            .zip(places)
            .collect(),
        None => {
            let (fkeys, others) = compact_rows(group);
            let head = (fkeys_tag(), fkeys.as_slice());
            crate::key_hints::box_cells(area, &title, &hint, head, &others)
                .into_iter()
                .filter_map(|(i, place)| {
                    let (k, _) = fkeys.iter().chain(&others).nth(i)?;
                    Some((first(k), place))
                })
                .collect()
        }
    };
    out.sort_by_key(|(_, r)| (r.y, r.x));
    out
}

/// The entry next to `from` as drawn: left and right along its row, up and
/// down to the closest one of the next row.
pub fn neighbour(cells: &[(char, Rect)], from: char, dir: Dir) -> Option<char> {
    let &(_, at) = cells.iter().find(|c| c.0 == from)?;
    // twice the middle, so that it stays a whole number
    let middle = |r: &Rect| 2 * u32::from(r.x) + u32::from(r.width);
    let near = |r: &Rect| middle(r).abs_diff(middle(&at));
    let found = match dir {
        Dir::Left => cells
            .iter()
            .filter(|(_, r)| r.y == at.y && r.x < at.x)
            .max_by_key(|(_, r)| r.x),
        Dir::Right => cells
            .iter()
            .filter(|(_, r)| r.y == at.y && r.x > at.x)
            .min_by_key(|(_, r)| r.x),
        Dir::Up => cells
            .iter()
            .filter(|(_, r)| r.y < at.y)
            .min_by_key(|(_, r)| (at.y - r.y, near(r), r.x)),
        Dir::Down => cells
            .iter()
            .filter(|(_, r)| r.y > at.y)
            .min_by_key(|(_, r)| (r.y - at.y, near(r), r.x)),
    };
    found.map(|c| c.0)
}

pub const DEFAULT_KEYS: [char; 2] = ['\\', '₩'];

impl Cmd {
    /// The snake_case name `config.toml` uses: an action's own name, or
    /// `sort_name`, `sort_ext`, `sort_size`, `sort_date` (each also with
    /// `_reversed`), `sort_reverse`, `sort_default`.
    pub fn name(&self) -> String {
        match self {
            Cmd::Action(a) => a.name(),
            Cmd::Sort(SortKey::Name) => "sort_name".into(),
            Cmd::Sort(SortKey::Ext) => "sort_ext".into(),
            Cmd::Sort(SortKey::Size) => "sort_size".into(),
            Cmd::Sort(SortKey::Time) => "sort_date".into(),
            Cmd::SortDown(key) => format!("{}_reversed", Cmd::Sort(*key).name()),
            Cmd::SortReverse => "sort_reverse".into(),
            Cmd::SortDefault => "sort_default".into(),
            Cmd::Key(n) => format!("f{n}"),
            Cmd::Letter(c) => format!("key_{c}"),
        }
    }

    pub fn from_name(s: &str) -> Option<Cmd> {
        match s {
            "sort_name" => Some(Cmd::Sort(SortKey::Name)),
            "sort_ext" => Some(Cmd::Sort(SortKey::Ext)),
            "sort_size" => Some(Cmd::Sort(SortKey::Size)),
            "sort_date" => Some(Cmd::Sort(SortKey::Time)),
            "sort_reverse" => Some(Cmd::SortReverse),
            "sort_default" => Some(Cmd::SortDefault),
            _ if s.starts_with("sort_") && s.ends_with("_reversed") => {
                match Cmd::from_name(s.strip_suffix("_reversed")?) {
                    Some(Cmd::Sort(key)) => Some(Cmd::SortDown(key)),
                    _ => None,
                }
            }
            _ if s.starts_with("key_") => {
                let mut letter = s["key_".len()..].chars();
                match (letter.next(), letter.next()) {
                    (Some(c), None) => Some(Cmd::Letter(c)),
                    _ => None,
                }
            }
            _ => match s.strip_prefix('f').and_then(|n| n.parse().ok()) {
                Some(n) => Some(Cmd::Key(n)),
                None => Action::from_name(s).map(Cmd::Action),
            },
        }
    }

    /// The name shown when the entry has no label of its own.
    pub fn label(&self) -> String {
        match self {
            Cmd::Action(a) => crate::screen::action_label(*a).to_string(),
            Cmd::Sort(k) => k.label().to_string(),
            Cmd::SortDown(k) => crate::tr!("{} 반대로", "{} reversed", k.label()),
            Cmd::SortReverse => t("뒤집기", "Reverse").to_string(),
            Cmd::SortDefault => t("기본으로", "Default").to_string(),
            Cmd::Key(n) => format!("F{n}"),
            Cmd::Letter(c) => c.to_string(),
        }
    }
}

impl Cmd {
    /// Does the context's key handler do something with this command? The
    /// panel runs any action and the sorts; the other screens only what they
    /// handle.
    pub fn fits(&self, ctx: Context) -> bool {
        use Action as A;
        let moves = |a: &Action| {
            matches!(
                a,
                A::CursorUp | A::CursorDown | A::PageUp | A::PageDown | A::Home | A::End
            )
        };
        match (ctx, self) {
            (Context::Panel, c) => !matches!(c, Cmd::Key(_) | Cmd::Letter(_)),
            (Context::Search, Cmd::Action(a)) => {
                moves(a)
                    || matches!(
                        a,
                        A::Enter
                            | A::View
                            | A::Edit
                            | A::FeedPanel
                            | A::SearchRegex
                            | A::SearchCase
                            | A::ShowFolder
                            | A::QuickView
                            | A::Cancel
                    )
            }
            (Context::Cleanup, Cmd::Action(a)) => {
                moves(a)
                    || matches!(
                        a,
                        A::Enter
                            | A::ToggleSelect
                            | A::SelectAll
                            | A::Delete
                            | A::DeletePermanent
                            | A::Undo
                            | A::Help
                            | A::Quit
                            | A::QuitNoCd
                    )
            }
            (Context::Docker, Cmd::Key(n)) => matches!(n, 2..=6 | 8),
            (Context::Docker, Cmd::Letter(c)) => *c == 'o',
            (Context::Services, Cmd::Key(n)) => matches!(n, 2 | 4 | 5 | 6),
            (Context::Packages | Context::Plugin, Cmd::Key(n)) => *n == 8,
            (Context::Packages, Cmd::Letter(c)) => {
                matches!(
                    c,
                    '/' | 's'
                        | '<'
                        | '>'
                        | '='
                        | 'm'
                        | 'r'
                        | 'a'
                        | 'A'
                        | 'y'
                        | 'u'
                        | 'U'
                        | 'd'
                        | 'R'
                        | 'i'
                        | 'I'
                )
            }
            (Context::Packages, Cmd::Action(a)) => {
                moves(a)
                    || matches!(
                        a,
                        A::Packages | A::Enter | A::View | A::Quit | A::Cancel | A::SwitchPanel
                    )
            }
            (Context::Cron, Cmd::Key(n)) => matches!(n, 2 | 4 | 5 | 7 | 8),
            (Context::Cron, Cmd::Action(a)) => {
                moves(a)
                    || matches!(
                        a,
                        A::Cron | A::Enter | A::View | A::Quit | A::Cancel | A::SwitchPanel
                    )
            }
            (Context::Env, Cmd::Key(n)) => matches!(n, 2 | 4 | 5 | 7 | 8),
            (Context::Env, Cmd::Letter(c)) => matches!(c, 'u' | 'S' | 'I' | 'P'),
            (Context::Env, Cmd::Action(a)) => {
                moves(a)
                    || matches!(
                        a,
                        A::Env
                            | A::Enter
                            | A::Filter
                            | A::View
                            | A::Quit
                            | A::Cancel
                            | A::SwitchPanel
                    )
            }
            (Context::Companion, Cmd::Key(n)) => *n == 5,
            (Context::Companion, Cmd::Letter(c)) => *c == 'i',
            (Context::Companion, Cmd::Action(a)) => {
                moves(a)
                    || matches!(
                        a,
                        A::CompanionTools
                            | A::Enter
                            | A::View
                            | A::Quit
                            | A::Cancel
                            | A::SwitchPanel
                    )
            }
            (Context::Wiki, Cmd::Key(n)) => matches!(n, 4 | 5 | 7 | 8),
            (Context::Wiki, Cmd::Letter(c)) => matches!(c, 'm' | 'o' | 'r'),
            (Context::Wiki, Cmd::Action(a)) => {
                moves(a)
                    || matches!(
                        a,
                        A::Wiki | A::Enter | A::View | A::Quit | A::Cancel | A::SwitchPanel
                    )
            }
            (Context::Plugin, Cmd::Letter(c)) => {
                matches!(
                    c,
                    'a' | '/' | '<' | '>' | '=' | 'y' | 'o' | 'r' | 'i' | 'u' | 'd'
                )
            }
            (Context::Plugin, Cmd::Action(a)) => {
                moves(a)
                    || matches!(
                        a,
                        A::Plugins | A::FailureLog | A::Enter | A::Parent | A::Quit | A::Cancel
                    )
            }
            (Context::Shell, Cmd::Letter(c)) => {
                matches!(c, ';' | 'f' | '[' | 'q' | 'c' | 'g' | 'n')
            }
            // what stands over the shell, and comes back to it
            (Context::Shell, Cmd::Action(a)) => matches!(
                a,
                A::Monitor
                    | A::SystemMonitor
                    | A::DiskUsage
                    | A::Docker
                    | A::Services
                    | A::Packages
                    | A::Cron
                    | A::Env
                    | A::CompanionTools
                    | A::Recipes
                    | A::Wiki
                    | A::Git
                    | A::FailureLog
                    | A::Journal
                    | A::Plugins
                    | A::JobList
                    | A::Help
            ),
            (Context::Git, Cmd::Key(n)) => matches!(n, 2 | 5 | 7 | 8),
            (Context::Git, Cmd::Letter(c)) => {
                matches!(c, 'g' | 'h' | 'b' | 's' | 'c' | 'u' | 'm' | 'n')
            }
            (Context::Git, Cmd::Action(a)) => {
                moves(a)
                    || matches!(
                        a,
                        A::Git
                            | A::Enter
                            | A::Edit
                            | A::ShowFolder
                            | A::Filter
                            | A::View
                            | A::Quit
                            | A::Cancel
                            | A::SwitchPanel
                    )
            }
            (Context::Docker | Context::Services, Cmd::Action(a)) => {
                let own = if ctx == Context::Docker {
                    A::Docker
                } else {
                    A::Services
                };
                moves(a)
                    || *a == own
                    || matches!(
                        a,
                        A::Enter | A::View | A::Quit | A::Cancel | A::SwitchPanel | A::Delete
                    ) && (ctx == Context::Docker || *a != A::Delete)
            }
            (Context::Favorites, Cmd::Action(a)) => {
                moves(a)
                    || matches!(
                        a,
                        A::Enter
                            | A::Cancel
                            | A::Delete
                            | A::Rename
                            | A::ItemUp
                            | A::ItemDown
                            | A::Separator
                            | A::AddLabeled
                            | A::AddPair
                            | A::AddPairLabeled
                    )
            }
            (Context::Locations, Cmd::Action(a)) => {
                moves(a)
                    || matches!(
                        a,
                        A::Cancel | A::AddLabeled | A::Rename | A::Delete | A::Edit
                    )
            }
            (Context::Aliases, Cmd::Action(a)) => {
                moves(a)
                    || matches!(
                        a,
                        A::Enter
                            | A::Cancel
                            | A::Delete
                            | A::Rename
                            | A::ItemUp
                            | A::ItemDown
                            | A::AddLabeled
                            | A::CommandLine
                    )
            }
            (Context::Trash, Cmd::Action(a)) => matches!(
                a,
                A::Cancel
                    | A::PanelCount
                    | A::ContextMenu
                    | A::Parent
                    | A::SwitchPanel
                    | A::FocusLeft
                    | A::FocusRight
                    | A::Quit
                    | A::QuitNoCd
                    | A::Restart
                    | A::TrashView
                    | A::JobList
                    | A::QuickView
                    | A::FollowLog
                    | A::Delete
                    | A::DeletePermanent
                    | A::EmptyTrash
                    | A::SelectAll
                    | A::SelectOlder
                    | A::Sort
                    | A::Copy
                    | A::Enter
                    | A::CursorUp
                    | A::CursorDown
                    | A::PageUp
                    | A::PageDown
                    | A::Home
                    | A::End
                    | A::ToggleSelect
            ),
            (Context::Viewer, Cmd::Action(a)) => matches!(
                a,
                A::Quit
                    | A::Cancel
                    | A::CursorUp
                    | A::CursorDown
                    | A::PageUp
                    | A::PageDown
                    | A::Home
                    | A::End
                    | A::ScrollLeft
                    | A::ScrollRight
                    | A::Search
                    | A::SearchNext
                    | A::FollowFilter
                    | A::ToggleJson
                    | A::ToggleMarkdown
                    | A::ToggleEnvMask
                    | A::Edit
                    | A::Help
            ),
            _ => false,
        }
    }
}

impl Label {
    /// The text shown; `Auto` is the command's own name.
    pub fn text(&self, cmd: Option<&Cmd>) -> String {
        match self {
            Label::Auto => cmd.map(Cmd::label).unwrap_or_default(),
            Label::Text(ko, en) => t(ko, en).to_string(),
            Label::Raw(s) => s.clone(),
        }
    }
}

impl Item {
    /// The label as the popup shows it (a group's ends in `▸`).
    pub fn text(&self) -> String {
        match &self.node {
            Node::Cmd(_) => self.name(),
            Node::Group(_) => format!("{} {GROUP_MARK}", self.name()),
        }
    }

    /// The label alone.
    fn name(&self) -> String {
        match (&self.node, &self.label) {
            (Node::Cmd(c), label) => label.text(Some(c)),
            (Node::Group(g), Label::Auto) => g.title.text(None),
            (Node::Group(_), label) => label.text(None),
        }
    }
}

/// Ends a group's label in the popup.
const GROUP_MARK: &str = "▸";

impl Group {
    pub fn get(&self, c: char) -> Option<&Item> {
        self.items.iter().find(|i| i.key == c)
    }

    /// The keys that reach `cmd` from this menu, the nearest entry first.
    pub fn path_to(&self, cmd: Cmd) -> Option<Vec<char>> {
        if let Some(item) = (self.items.iter()).find(|i| matches!(i.node, Node::Cmd(c) if c == cmd))
        {
            return Some(vec![item.key]);
        }
        self.items.iter().find_map(|item| match &item.node {
            Node::Group(g) => {
                let mut path = g.path_to(cmd)?;
                path.insert(0, item.key);
                Some(path)
            }
            Node::Cmd(_) => None,
        })
    }

    /// The keys that reach the first submenu, nearest first, whose every
    /// entry is a command that `only` accepts.
    pub fn group_path(&self, only: fn(&Cmd) -> bool) -> Option<Vec<char>> {
        self.items.iter().find_map(|item| match &item.node {
            Node::Group(g)
                if !g.items.is_empty()
                    && g.items
                        .iter()
                        .all(|i| matches!(&i.node, Node::Cmd(c) if only(c))) =>
            {
                Some(vec![item.key])
            }
            Node::Group(g) => {
                let mut path = g.group_path(only)?;
                path.insert(0, item.key);
                Some(path)
            }
            Node::Cmd(_) => None,
        })
    }

    fn get_mut(&mut self, c: char) -> Option<&mut Item> {
        self.items.iter_mut().find(|i| i.key == c)
    }

    /// The submenu reached by `path` (empty = this one).
    pub fn at(&self, path: &[char]) -> Option<&Group> {
        let Some((first, rest)) = path.split_first() else {
            return Some(self);
        };
        match &self.get(*first)?.node {
            Node::Group(g) => g.at(rest),
            Node::Cmd(_) => None,
        }
    }

    /// `(key, label)` rows for the popup; a group's label ends in `▸`.
    pub fn rows(&self) -> Vec<(String, String)> {
        self.items
            .iter()
            .map(|i| (i.key.to_string(), i.text()))
            .collect()
    }

    fn remove(&mut self, c: char) {
        self.items.retain(|i| i.key != c);
    }

    fn put(&mut self, item: Item) {
        match self.get_mut(item.key) {
            Some(old) => *old = item,
            None => self.items.push(item),
        }
    }
}

fn cmd(key: char, c: Cmd) -> Item {
    Item {
        key,
        label: Label::Auto,
        node: Node::Cmd(c),
        fkey: false,
    }
}

/// An action, under its short menu name where the usual label is long.
fn act(key: char, a: Action) -> Item {
    match short_name(a) {
        Some((ko, en)) => named(key, a, ko, en),
        None => cmd(key, Cmd::Action(a)),
    }
}

/// The short menu name of an action, or its usual label.
pub fn short_label(a: Action) -> String {
    match short_name(a) {
        Some((ko, en)) => t(ko, en).to_string(),
        None => crate::screen::action_label(a).to_string(),
    }
}

/// A name that fits the narrow columns of the popup.
fn short_name(a: Action) -> Option<(&'static str, &'static str)> {
    use Action as A;
    Some(match a {
        A::FindFiles => ("찾기", "Find"),
        A::LeaveServer => ("서버에서 나오기", "Leave the server"),
        A::FindComputer => ("전체 찾기", "Find all"),
        A::Filter => ("필터", "Filter"),
        A::FileJump => ("파일 점프", "Jump to file"),
        A::CommandPalette => ("명령 팔레트", "Commands"),
        A::CommandLine => ("명령줄", "Command line"),
        A::Undo => ("되돌리기", "Undo"),
        A::Properties => ("속성", "Properties"),
        A::OpenWith => ("연결 프로그램", "Open with"),
        A::CopyPathMenu => ("경로 복사", "Copy path"),
        A::ContextMenu => ("파일 메뉴", "File menu"),
        A::MultiRename => ("일괄 이름 변경", "Batch rename"),
        A::TrashView => ("휴지통", "Trash"),
        A::Monitor => ("모니터", "Monitor"),
        A::SystemMonitor => ("시스템 모니터", "System monitor"),
        A::Docker => ("Docker", "Docker"),
        A::Services => ("서비스", "Services"),
        A::Packages => ("패키지", "Packages"),
        A::Cron => ("예약 작업", "Scheduled jobs"),
        A::Env => (".env 관리", ".env manager"),
        A::CompanionTools => ("동반 도구", "Companion tools"),
        A::Recipes => ("배포 레시피", "Deploy recipes"),
        A::Wiki => ("위키", "Wiki"),
        A::Git => ("Git", "Git"),
        A::FailureLog => ("실패 기록", "Failure log"),
        A::Journal => ("작업 저널", "Journal"),
        A::Plugins => ("플러그인", "Plugins"),
        A::EditConfig => ("설정 파일 편집", "Edit config file"),
        A::Settings => ("설정", "Settings"),
        A::Readme => ("설명서 (README)", "Manual (README)"),
        A::Aliases => ("별칭", "Aliases"),
        A::Help => ("도움말", "Help"),
        A::ToggleMarkdown => ("마크다운 원문", "Markdown source"),
        A::ToggleJson => ("JSON 서식", "JSON view"),
        A::ToggleEnvMask => ("값 가리기/보기", "Hide/show values"),
        A::JobList => ("작업 목록", "Jobs"),
        A::DeletePermanent => ("영구 삭제", "Delete for good"),
        A::QuitNoCd => ("이동 없이 종료", "Quit, stay here"),
        A::Restart => ("다시 시작", "Restart"),
        A::ShowFolder => ("항목의 폴더", "Go to its folder"),
        A::Chmod => ("권한 (chmod)", "chmod"),
        A::Chown => ("소유자 (chown)", "chown"),
        A::SelectAll => ("전체 선택", "Select all"),
        A::SelectPattern => ("패턴 선택", "Select by pattern"),
        A::UnselectPattern => ("패턴 해제", "Unselect by pattern"),
        A::InvertSelect => ("선택 반전", "Invert selection"),
        A::SelectSameExt => ("같은 확장자 선택", "Select same ext"),
        A::UnselectSameExt => ("같은 확장자 해제", "Unselect same ext"),
        A::QuickView => ("빠른 보기", "Quick view"),
        A::PreviewFull => ("미리보기 전체 화면", "Full preview"),
        A::ThirdColumn => ("정보 열", "Info column"),
        A::PanelCount => ("패널 수", "One or two panels"),
        A::ToggleMouse => ("마우스", "Mouse"),
        A::CycleColumns => ("열 전환", "Columns"),
        A::Reload => ("새로 고침", "Reload"),
        A::ToggleHidden => ("숨김 파일", "Hidden files"),
        A::ToggleMode => ("모드 전환", "Mode"),
        A::DiskUsage => ("디스크 사용량", "Disk usage"),
        A::CleanDownloads => ("다운로드 정리", "Clean Downloads"),
        A::CleanFolder => ("이 폴더 정리", "Clean this folder"),
        A::Update => ("업데이트", "Update hdir"),
        A::FollowLog => ("로그 따라가기", "Follow log"),
        A::CompareFiles => ("파일 비교", "Compare files"),
        A::CompareDirs => ("폴더 비교", "Compare folders"),
        A::Checksum => ("체크섬", "Checksum"),
        A::CompareChecksum => ("체크섬 비교", "Compare checksums"),
        A::Pack => ("압축", "Pack"),
        A::Unpack => ("압축 풀기", "Unpack"),
        A::OpenIde => ("IDE 열기", "Open IDE"),
        A::OpenTerminal => ("터미널 열기", "Open terminal"),
        A::Subshell => ("셸 열기", "Shell here"),
        A::PanelShell => ("패널 셸", "Panel shell"),
        A::ToggleExec => ("실행 권한", "Exec bit"),
        A::MakeSymlink => ("심볼릭 링크", "Symlink"),
        A::NewFile => ("새 파일", "New file"),
        A::GoToPath => ("경로로 이동", "Go to path"),
        A::GoHome => ("홈", "Home"),
        A::History => ("최근 경로", "History"),
        A::Favorites => ("즐겨찾기", "Favorites"),
        A::Tree => ("디렉터리 트리", "Tree"),
        A::DirJump => ("폴더 점프", "Jump to folder"),
        A::Hotlist1 => ("즐겨찾기 1", "Favorite 1"),
        A::Hotlist2 => ("즐겨찾기 2", "Favorite 2"),
        A::Hotlist3 => ("즐겨찾기 3", "Favorite 3"),
        A::Hotlist4 => ("즐겨찾기 4", "Favorite 4"),
        A::Hotlist5 => ("즐겨찾기 5", "Favorite 5"),
        A::Hotlist6 => ("즐겨찾기 6", "Favorite 6"),
        A::Hotlist7 => ("즐겨찾기 7", "Favorite 7"),
        A::Hotlist8 => ("즐겨찾기 8", "Favorite 8"),
        A::Hotlist9 => ("즐겨찾기 9", "Favorite 9"),
        _ => return None,
    })
}

/// An action under a name of its own (the trash view's Copy restores).
fn named(key: char, a: Action, ko: &'static str, en: &'static str) -> Item {
    Item {
        label: Label::Text(ko, en),
        ..cmd(key, Cmd::Action(a))
    }
}

/// The digit that stands for the F key with that number (0 = F10).
fn f(key: char, a: Action, ko: &'static str, en: &'static str) -> Item {
    Item {
        fkey: true,
        ..named(key, a, ko, en)
    }
}

fn group(key: char, ko: &'static str, en: &'static str, items: Vec<Item>) -> Item {
    Item {
        key,
        label: Label::Text(ko, en),
        node: Node::Group(Group {
            title: Label::Text(ko, en),
            items,
        }),
        fkey: false,
    }
}

fn root(items: Vec<Item>) -> Group {
    Group {
        title: Label::Text("메뉴", "Menu"),
        items,
    }
}

fn panel_menu() -> Group {
    use Action as A;
    let hotlist = [
        A::Hotlist1,
        A::Hotlist2,
        A::Hotlist3,
        A::Hotlist4,
        A::Hotlist5,
        A::Hotlist6,
        A::Hotlist7,
        A::Hotlist8,
        A::Hotlist9,
    ];
    let mut go = vec![
        act('g', A::GoToPath),
        act('h', A::GoHome),
        act('r', A::History),
        act('f', A::Favorites),
        act('t', A::Tree),
        act('z', A::DirJump),
        act('d', A::Locations),
    ];
    go.push(act('o', A::ShowFolder));
    go.extend(hotlist.iter().zip('1'..='9').map(|(a, k)| act(k, *a)));
    root(vec![
        f('1', A::Help, "도움말", "Help"),
        f('2', A::Rename, "이름 변경", "Rename"),
        f('3', A::View, "보기", "View"),
        f('4', A::Edit, "편집", "Edit"),
        f('5', A::Copy, "복사", "Copy"),
        f('6', A::Move, "이동", "Move"),
        f('7', A::Mkdir, "새 폴더", "Mkdir"),
        f('8', A::Delete, "삭제", "Delete"),
        f('9', A::Menu, "메뉴", "Menu"),
        f('0', A::Quit, "종료", "Quit"),
        // the letters that do what these keys do, as the `vim` panel keys
        named('y', A::Copy, "복사", "Copy"),
        named('m', A::Move, "이동", "Move"),
        named('d', A::Delete, "삭제", "Delete"),
        named('r', A::Rename, "이름 변경", "Rename"),
        named('a', A::Mkdir, "새 폴더", "Mkdir"),
        named('e', A::Edit, "편집", "Edit"),
        named('v', A::View, "보기", "View"),
        act('/', A::FindFiles),
        act('F', A::FindComputer),
        act('f', A::Filter),
        act('j', A::FileJump),
        act('p', A::CommandPalette),
        act(':', A::CommandLine),
        // the shell escape of less, vim and ftp
        act('!', A::Subshell),
        act(';', A::PanelShell),
        act('u', A::Undo),
        act('i', A::Properties),
        act('o', A::OpenWith),
        act('Y', A::CopyPathMenu),
        act('n', A::MultiRename),
        act('T', A::TrashView),
        act('A', A::Aliases),
        act('?', A::Help),
        act('w', A::JobList),
        act('D', A::DeletePermanent),
        act('U', A::Update),
        // not `q`: that is how one tries to leave a menu
        act('Q', A::QuitNoCd),
        // beside Q; a Korean layout has a shifted letter for it too
        act('W', A::Restart),
        group(
            's',
            "정렬",
            "Sort",
            vec![
                cmd('n', Cmd::Sort(SortKey::Name)),
                cmd('s', Cmd::Sort(SortKey::Size)),
                cmd('d', Cmd::Sort(SortKey::Time)),
                cmd('e', Cmd::Sort(SortKey::Ext)),
                cmd('r', Cmd::SortReverse),
                cmd('N', Cmd::SortDown(SortKey::Name)),
                cmd('S', Cmd::SortDown(SortKey::Size)),
                cmd('D', Cmd::SortDown(SortKey::Time)),
                cmd('E', Cmd::SortDown(SortKey::Ext)),
                cmd('x', Cmd::SortDefault),
            ],
        ),
        group(
            'V',
            "선택",
            "Select",
            vec![
                act('a', A::SelectAll),
                act('+', A::SelectPattern),
                act('-', A::UnselectPattern),
                act('*', A::InvertSelect),
                act('x', A::SelectSameExt),
                act('u', A::UnselectSameExt),
            ],
        ),
        group(
            'z',
            "보기",
            "View",
            vec![
                act('q', A::QuickView),
                act('f', A::PreviewFull),
                act('t', A::ThirdColumn),
                act('p', A::PanelCount),
                act('b', A::ContextMenu),
                act('c', A::CycleColumns),
                act('h', A::ToggleHidden),
                act('r', A::Reload),
                act('m', A::ToggleMode),
                act('s', A::ToggleMouse),
                act('o', A::Settings),
                act('e', A::EditConfig),
                act('?', A::Readme),
            ],
        ),
        group('g', "이동", "Go", go),
        group(
            'x',
            "도구",
            "Tools",
            vec![
                act('m', A::Monitor),
                act('d', A::DiskUsage),
                named(
                    'j',
                    A::CleanDownloads,
                    "다운로드 정리",
                    "Clean up Downloads",
                ),
                act('b', A::SystemMonitor),
                act('k', A::Docker),
                act('u', A::Services),
                act('a', A::Packages),
                act('e', A::Cron),
                act('E', A::Env),
                act('g', A::Git),
                act('h', A::FailureLog),
                act('J', A::Journal),
                act('l', A::FollowLog),
                act('c', A::CompareFiles),
                act('r', A::CompareDirs),
                act('s', A::Checksum),
                act('v', A::CompareChecksum),
                act('p', A::Pack),
                act('P', A::Unpack),
                act('i', A::OpenIde),
                act('t', A::OpenTerminal),
                act('x', A::ToggleExec),
                act('y', A::MakeSymlink),
                act('n', A::NewFile),
                act('f', A::CleanFolder),
                act('o', A::Chmod),
                act('w', A::Chown),
                act('W', A::Wiki),
                act('z', A::CompanionTools),
                act('D', A::Recipes),
                act('+', A::Plugins),
            ],
        ),
        group(
            'R',
            "원격",
            "Remote",
            vec![
                named(
                    'l',
                    A::ConnectLeft,
                    "왼쪽 패널에 연결",
                    "Connect left panel",
                ),
                named(
                    'r',
                    A::ConnectRight,
                    "오른쪽 패널에 연결",
                    "Connect right panel",
                ),
                // as `x` leaves the trash, the viewer and the search
                act('x', A::LeaveServer),
            ],
        ),
    ])
}

fn trash_menu() -> Group {
    use Action as A;
    root(vec![
        f('5', A::Copy, "복원", "Restore"),
        f('7', A::EmptyTrash, "비우기", "Empty"),
        f('8', A::Delete, "영구 삭제", "Purge"),
        f('0', A::Quit, "종료", "Quit"),
        named('r', A::Copy, "복원", "Restore"),
        named('d', A::Delete, "영구 삭제", "Purge"),
        named('e', A::EmptyTrash, "휴지통 비우기", "Empty the trash"),
        named('a', A::SelectAll, "전체 선택", "Select all"),
        named('s', A::ToggleSelect, "선택 토글", "Toggle selection"),
        named('+', A::SelectOlder, "오래된 항목 선택", "Select old items"),
        named('o', A::Sort, "최신순/크기순", "Newest / largest"),
        act('q', A::QuickView),
        act('b', A::ContextMenu),
        act('p', A::PanelCount),
        act('j', A::JobList),
        named('x', A::Cancel, "휴지통 닫기", "Leave the trash"),
        act('Q', A::QuitNoCd),
        act('W', A::Restart),
    ])
}

fn viewer_menu() -> Group {
    use Action as A;
    root(vec![
        f('1', A::Help, "도움말", "Help"),
        f('3', A::Quit, "닫기", "Close"),
        f('4', A::Edit, "편집", "Edit"),
        f('0', A::Quit, "닫기", "Close"),
        act('/', A::Search),
        act('n', A::SearchNext),
        act('f', A::FollowFilter),
        act('e', A::Edit),
        act('m', A::ToggleMarkdown),
        act('j', A::ToggleJson),
        act('v', A::ToggleEnvMask),
        named('t', A::Home, "맨 위로", "Top"),
        named('b', A::End, "맨 아래로", "Bottom"),
        act('?', A::Help),
        named('x', A::Quit, "닫기", "Close"),
    ])
}

fn search_menu() -> Group {
    use Action as A;
    root(vec![
        f('3', A::View, "보기", "View"),
        f('4', A::Edit, "편집", "Edit"),
        named('v', A::View, "보기", "View"),
        named('e', A::Edit, "편집", "Edit"),
        act('o', A::ShowFolder),
        named('r', A::SearchRegex, "정규식", "Regex"),
        named('c', A::SearchCase, "대소문자 구분", "Match case"),
        act('q', A::QuickView),
        named('p', A::FeedPanel, "패널로 보내기", "Send to panel"),
        named('x', A::Cancel, "중지 / 닫기", "Stop / close"),
    ])
}

fn cleanup_menu() -> Group {
    use Action as A;
    root(vec![
        f('1', A::Help, "도움말", "Help"),
        f('8', A::Delete, "휴지통으로", "To the trash"),
        f('0', A::Quit, "닫기", "Close"),
        named('d', A::Delete, "휴지통으로", "To the trash"),
        act('u', A::Undo),
        named('a', A::SelectAll, "묶음 전체 선택", "Select the group"),
        act('?', A::Help),
        named('x', A::Quit, "닫기", "Close"),
    ])
}

/// A digit that presses that F key in the pane.
fn fk(n: u8, ko: &'static str, en: &'static str) -> Item {
    Item {
        fkey: true,
        ..kk(char::from(b'0' + n), n, ko, en)
    }
}

/// A letter that presses the F key `n` in the pane.
fn kk(key: char, n: u8, ko: &'static str, en: &'static str) -> Item {
    Item {
        label: Label::Text(ko, en),
        ..cmd(key, Cmd::Key(n))
    }
}

/// A letter that is that letter in the pane.
fn letter(key: char, ko: &'static str, en: &'static str) -> Item {
    Item {
        label: Label::Text(ko, en),
        ..cmd(key, Cmd::Letter(key))
    }
}

fn docker_menu() -> Group {
    use Action as A;
    root(vec![
        fk(2, "시작", "Start"),
        fk(3, "자세히", "Details"),
        fk(4, "중지", "Stop"),
        fk(5, "재시작", "Restart"),
        fk(6, "셸", "Shell"),
        fk(8, "삭제", "Remove"),
        f('0', A::Quit, "닫기", "Close"),
        kk('u', 2, "시작", "Start"),
        kk('s', 4, "중지", "Stop"),
        kk('R', 5, "재시작", "Restart"),
        kk('e', 6, "셸", "Shell"),
        kk('d', 8, "삭제", "Remove"),
        kk('i', 3, "자세히", "Details"),
        named('l', A::Enter, "로그", "Logs"),
        letter('o', "폴더·설정 파일", "Go to its folder"),
        named('x', A::Quit, "닫기", "Close"),
    ])
}

fn services_menu() -> Group {
    use Action as A;
    root(vec![
        fk(2, "시작", "Start"),
        fk(4, "중지", "Stop"),
        fk(5, "재시작", "Restart"),
        fk(6, "시스템/사용자", "System/user"),
        f('0', A::Quit, "닫기", "Close"),
        kk('u', 2, "시작", "Start"),
        kk('s', 4, "중지", "Stop"),
        kk('R', 5, "재시작", "Restart"),
        kk('c', 6, "시스템/사용자", "System/user"),
        named('l', A::Enter, "로그", "Logs"),
        named('x', A::Quit, "닫기", "Close"),
    ])
}

fn packages_menu() -> Group {
    use Action as A;
    root(vec![
        fk(8, "삭제", "Remove"),
        f('0', A::Quit, "닫기", "Close"),
        named('l', A::Enter, "자세히", "Details"),
        letter('/', "거르기", "Filter"),
        letter('s', "정렬", "Sort"),
        letter('m', "다음 관리자", "Next manager"),
        letter('r', "다시 읽기", "Read again"),
        letter('a', "의존성", "Dependencies"),
        letter('A', "취약점 검사", "Audit"),
        letter('y', "이름 복사", "Copy the name"),
        letter('u', "업그레이드", "Upgrade"),
        letter('U', "전부 업그레이드", "Upgrade all"),
        letter('d', "삭제", "Remove"),
        letter('R', "색인·새 버전", "Index, updates"),
        letter('i', "검색", "Search"),
        letter('I', "설치", "Install"),
        named('x', A::Quit, "닫기", "Close"),
    ])
}

fn git_menu() -> Group {
    use Action as A;
    root(vec![
        fk(2, "stage 넣기/빼기", "Stage/unstage"),
        f('4', A::Edit, "편집", "Edit"),
        fk(5, "새로고침", "Reload"),
        fk(7, "모두 stage/추가", "Stage all/add"),
        fk(8, "버리기", "Discard/drop"),
        f('0', A::Quit, "닫기", "Close"),
        kk('t', 2, "stage 넣기/빼기", "Stage/unstage"),
        kk('a', 7, "모두 stage/추가", "Stage all/add"),
        letter('c', "커밋", "Commit"),
        letter('m', "fetch/pull/push", "Fetch/pull/push"),
        letter('n', "clone", "Clone"),
        letter('u', "전환/꺼내기", "Switch/take out"),
        kk('d', 8, "버리기", "Discard/drop"),
        letter('g', "변경", "Changes"),
        letter('h', "기록", "History"),
        letter('b', "브랜치", "Branches"),
        letter('s', "stash", "Stashes"),
        named('o', A::ShowFolder, "패널에서 보기", "Show in panel"),
        named('e', A::Edit, "편집", "Edit"),
        named('/', A::Filter, "거르기", "Filter"),
        kk('r', 5, "새로고침", "Reload"),
        named('x', A::Quit, "닫기", "Close"),
    ])
}

/// The shell keeps every key but the leader: this is all hdir has there. The
/// app itself takes Tab (to the files) and the leader key again (typed into
/// the shell).
fn shell_menu() -> Group {
    use Action as A;
    root(vec![
        letter('f', "전체 화면·되돌리기", "Full screen, back"),
        letter(';', "숨기기", "Hide"),
        letter('[', "지난 출력", "Earlier output"),
        letter('n', "파일 이름 넣기", "Insert file names"),
        letter('c', "셸을 패널 폴더로", "cd to the panel's"),
        letter('g', "패널을 셸 폴더로", "Panel to the shell's"),
        group(
            'x',
            "도구",
            "Tools",
            vec![
                act('m', A::Monitor),
                act('d', A::DiskUsage),
                act('b', A::SystemMonitor),
                act('k', A::Docker),
                act('u', A::Services),
                act('a', A::Packages),
                act('e', A::Cron),
                act('E', A::Env),
                act('g', A::Git),
                act('h', A::FailureLog),
                act('J', A::Journal),
                act('D', A::Recipes),
                act('+', A::Plugins),
            ],
        ),
        act('w', A::JobList),
        act('?', A::Help),
        letter('q', "닫기", "Close"),
    ])
}

fn cron_menu() -> Group {
    use Action as A;
    root(vec![
        fk(2, "켜기/끄기", "On/off"),
        fk(4, "편집", "Edit"),
        fk(5, "새로고침", "Reload"),
        fk(7, "추가", "Add"),
        fk(8, "삭제", "Delete"),
        f('0', A::Quit, "닫기", "Close"),
        kk('a', 7, "추가", "Add"),
        kk('e', 4, "편집", "Edit"),
        kk('t', 2, "켜기/끄기", "On/off"),
        kk('d', 8, "삭제", "Delete"),
        kk('r', 5, "새로고침", "Reload"),
        named('x', A::Quit, "닫기", "Close"),
    ])
}

fn companion_menu() -> Group {
    use Action as A;
    root(vec![
        fk(5, "새로고침", "Reload"),
        f('0', A::Quit, "닫기", "Close"),
        named('e', A::Enter, "실행/설치", "Run/install"),
        letter('i', "설치", "Install"),
        kk('r', 5, "새로고침", "Reload"),
        named('x', A::Quit, "닫기", "Close"),
    ])
}

fn wiki_menu() -> Group {
    use Action as A;
    root(vec![
        fk(4, "편집", "Edit"),
        fk(5, "새로고침", "Reload"),
        fk(7, "추가", "Add"),
        fk(8, "삭제", "Delete"),
        f('0', A::Quit, "닫기", "Close"),
        named('v', A::Enter, "열기", "Open"),
        kk('a', 7, "추가", "Add"),
        kk('e', 4, "편집", "Edit"),
        kk('d', 8, "삭제", "Delete"),
        letter('m', "원문/서식", "Raw/formatted"),
        letter('o', "폴더로", "Jump to folder"),
        kk('r', 5, "새로고침", "Reload"),
        named('x', A::Quit, "닫기", "Close"),
    ])
}

fn plugin_menu() -> Group {
    use Action as A;
    root(vec![
        fk(8, "플러그인 제거", "Remove the plugin"),
        f('0', A::Quit, "닫기", "Close"),
        named('e', A::Enter, "열기", "Open"),
        letter('a', "동작 목록", "Actions"),
        letter('/', "거르기", "Filter"),
        letter('<', "앞 열로 정렬", "Sort: column before"),
        letter('>', "다음 열로 정렬", "Sort: next column"),
        letter('=', "거꾸로 정렬", "Sort: reverse"),
        letter('y', "복사", "Copy"),
        letter('o', "패널에서 보기", "Show in the panel"),
        letter('r', "새로고침", "Reload"),
        letter('i', "저장소에서 설치", "Install"),
        letter('u', "업데이트", "Update"),
        letter('d', "플러그인 제거", "Remove the plugin"),
        named('h', A::FailureLog, "실패 기록", "Failures"),
        named('x', A::Quit, "닫기", "Close"),
    ])
}

fn env_menu() -> Group {
    use Action as A;
    root(vec![
        fk(2, "주석 전환", "Comment"),
        fk(4, "편집", "Edit"),
        fk(5, "새로고침", "Reload"),
        fk(7, "추가", "Add"),
        fk(8, "삭제", "Delete"),
        f('0', A::Quit, "닫기", "Close"),
        kk('a', 7, "추가", "Add"),
        kk('e', 4, "편집", "Edit"),
        kk('t', 2, "주석 전환", "Comment"),
        kk('d', 8, "삭제", "Delete"),
        named('/', A::Filter, "거르기", "Filter"),
        kk('r', 5, "새로고침", "Reload"),
        letter('u', "이 파일을 .env로", "Use as .env"),
        letter('S', ".env.example 맞추기", "Match .env.example"),
        letter('I', ".gitignore에 추가", "Add to .gitignore"),
        letter('P', "나만 보게 (권한)", "Only me (rights)"),
        named('x', A::Quit, "닫기", "Close"),
    ])
}

fn favorites_menu() -> Group {
    use Action as A;
    root(vec![
        f('2', A::Rename, "이름 바꾸기", "Rename"),
        f('8', A::Delete, "삭제", "Delete"),
        f('9', A::Cancel, "닫기", "Close"),
        named('r', A::Rename, "이름 바꾸기", "Rename"),
        named('d', A::Delete, "삭제", "Delete"),
        named('u', A::ItemUp, "위로", "Move up"),
        named('n', A::ItemDown, "아래로", "Move down"),
        named('x', A::Cancel, "닫기", "Close"),
    ])
}

fn aliases_menu() -> Group {
    use Action as A;
    root(vec![
        f('2', A::Rename, "편집", "Edit"),
        f('8', A::Delete, "삭제", "Delete"),
        f('9', A::Cancel, "닫기", "Close"),
        named('e', A::Rename, "편집", "Edit"),
        named('d', A::Delete, "삭제", "Delete"),
        named('u', A::ItemUp, "위로", "Move up"),
        named('n', A::ItemDown, "아래로", "Move down"),
        named('x', A::Cancel, "닫기", "Close"),
    ])
}

fn locations_menu() -> Group {
    use Action as A;
    root(vec![
        f('4', A::Edit, "에디터", "Editor"),
        f('8', A::Delete, "삭제", "Delete"),
        f('9', A::Cancel, "닫기", "Close"),
        named('a', A::AddLabeled, "추가", "Add"),
        named('e', A::Rename, "편집", "Edit"),
        named('d', A::Delete, "삭제", "Delete"),
        named('o', A::Edit, "에디터로 열기", "Open in editor"),
        named('x', A::Cancel, "닫기", "Close"),
    ])
}

impl Leader {
    /// The built-in menu of a context; `None` for a context without one.
    pub fn default_menu(ctx: Context) -> Option<Group> {
        match ctx {
            Context::Panel => Some(panel_menu()),
            Context::Trash => Some(trash_menu()),
            Context::Viewer => Some(viewer_menu()),
            Context::Search => Some(search_menu()),
            Context::Cleanup => Some(cleanup_menu()),
            Context::Docker => Some(docker_menu()),
            Context::Services => Some(services_menu()),
            Context::Packages => Some(packages_menu()),
            Context::Cron => Some(cron_menu()),
            Context::Env => Some(env_menu()),
            Context::Companion => Some(companion_menu()),
            Context::Wiki => Some(wiki_menu()),
            Context::Plugin => Some(plugin_menu()),
            Context::Git => Some(git_menu()),
            Context::Shell => Some(shell_menu()),
            Context::Favorites => Some(favorites_menu()),
            Context::Aliases => Some(aliases_menu()),
            Context::Locations => Some(locations_menu()),
            _ => None,
        }
    }

    /// The menu of a context (also what a context's command candidates are
    /// read from); `None` where the leader key does nothing.
    pub fn menu_for(&self, ctx: Context) -> Option<&Group> {
        match ctx {
            Context::Panel => Some(&self.panel),
            Context::Trash => Some(&self.trash),
            Context::Viewer => Some(&self.viewer),
            Context::Search => Some(&self.search),
            Context::Cleanup => Some(&self.cleanup),
            Context::Docker => Some(&self.docker),
            Context::Services => Some(&self.services),
            Context::Packages => Some(&self.packages),
            Context::Cron => Some(&self.cron),
            Context::Env => Some(&self.env),
            Context::Companion => Some(&self.companion),
            Context::Wiki => Some(&self.wiki),
            Context::Plugin => Some(&self.plugin),
            Context::Git => Some(&self.git),
            Context::Shell => Some(&self.shell),
            Context::Favorites => Some(&self.favorites),
            Context::Aliases => Some(&self.aliases),
            Context::Locations => Some(&self.locations),
            _ => None,
        }
    }

    fn menu_mut(&mut self, ctx: Context) -> &mut Group {
        match ctx {
            Context::Trash => &mut self.trash,
            Context::Viewer => &mut self.viewer,
            Context::Search => &mut self.search,
            Context::Cleanup => &mut self.cleanup,
            Context::Docker => &mut self.docker,
            Context::Services => &mut self.services,
            Context::Packages => &mut self.packages,
            Context::Cron => &mut self.cron,
            Context::Env => &mut self.env,
            Context::Companion => &mut self.companion,
            Context::Wiki => &mut self.wiki,
            Context::Plugin => &mut self.plugin,
            Context::Git => &mut self.git,
            Context::Shell => &mut self.shell,
            Context::Favorites => &mut self.favorites,
            Context::Aliases => &mut self.aliases,
            Context::Locations => &mut self.locations,
            _ => &mut self.panel,
        }
    }

    /// The menu is on (a leader key is set).
    pub fn enabled(&self) -> bool {
        !self.keys.is_empty()
    }

    pub fn is_leader(&self, c: char) -> bool {
        self.keys.contains(&c)
    }

    /// The leader key and the path under it that run `action` in `ctx`.
    pub fn path_text(&self, ctx: Context, action: Action) -> Option<String> {
        let path = self.menu_for(ctx)?.path_to(Cmd::Action(action))?;
        self.spoken(path)
    }

    /// [`path_text`](Self::path_text) for any command.
    pub fn cmd_text(&self, ctx: Context, cmd: Cmd) -> Option<String> {
        self.spoken(self.menu_for(ctx)?.path_to(cmd)?)
    }

    /// The leader key and the path under it that press the F key `n` in the
    /// pane of `ctx`, for a terminal that does not send it. Without blanks
    /// (`\4`): it stands in a line of keys with blanks between them.
    pub fn fkey_text(&self, ctx: Context, n: u8) -> Option<String> {
        let way = self.spoken(self.menu_for(ctx)?.path_to(Cmd::Key(n))?)?;
        Some(way.replace(' ', ""))
    }

    /// The leader key and then `path`, as a label names them.
    fn spoken(&self, path: Vec<char>) -> Option<String> {
        let lead = *self.keys.first()?;
        let keys: Vec<String> = std::iter::once(lead)
            .chain(path)
            .map(String::from)
            .collect();
        Some(keys.join(" "))
    }

    /// The leader key and the path to the submenu whose entries do what
    /// `action` opens a choice of, where it has one (sorting: `s`).
    fn submenu_text(&self, ctx: Context, action: Action) -> Option<String> {
        let only: fn(&Cmd) -> bool = match action {
            Action::Sort => |c: &Cmd| {
                matches!(
                    c,
                    Cmd::Sort(_) | Cmd::SortDown(_) | Cmd::SortReverse | Cmd::SortDefault
                )
            },
            _ => return None,
        };
        let path = self.menu_for(ctx)?.group_path(only)?;
        self.spoken(path)
    }

    /// How a label names the way to `action` (HDIR-375): its first key
    /// without Shift, Alt or Ctrl, which many terminals do not send; else
    /// the leader menu's path to it, or to the submenu that does it, if it
    /// has one; else its first key.
    pub fn label_for(&self, km: &Keymap, ctx: Context, action: Action) -> Option<String> {
        let keys = km.keys_for(ctx, action);
        if let Some(plain) = keys.iter().find(|key| key.mods.is_empty()) {
            return Some(plain.to_string());
        }
        self.path_text(ctx, action)
            .or_else(|| self.submenu_text(ctx, action))
            .or_else(|| keys.first().map(|key| key.to_string()))
    }
}

/// `name`, with `keys` in brackets after it where there are any.
pub fn with_keys(name: &str, keys: Option<String>) -> String {
    match keys {
        Some(keys) => format!("{name} ({keys})"),
        None => name.to_string(),
    }
}

impl Default for Leader {
    fn default() -> Self {
        Leader {
            keys: DEFAULT_KEYS.to_vec(),
            panel: panel_menu(),
            trash: trash_menu(),
            viewer: viewer_menu(),
            search: search_menu(),
            cleanup: cleanup_menu(),
            docker: docker_menu(),
            services: services_menu(),
            packages: packages_menu(),
            cron: cron_menu(),
            env: env_menu(),
            companion: companion_menu(),
            wiki: wiki_menu(),
            plugin: plugin_menu(),
            git: git_menu(),
            shell: shell_menu(),
            favorites: favorites_menu(),
            aliases: aliases_menu(),
            locations: locations_menu(),
        }
    }
}

impl Nav {
    /// Take a key: move the highlight, enter a group, go back, or finish.
    pub fn press(&mut self, root: &Group, leader: &[char], key: NavKey) -> Step {
        match key {
            NavKey::Char(c) if leader.contains(&c) => Step::Close,
            NavKey::Esc | NavKey::Backspace => {
                if self.back() {
                    Step::Stay
                } else {
                    Step::Close
                }
            }
            NavKey::Left
            | NavKey::Right
            | NavKey::Up
            | NavKey::Down
            | NavKey::Home
            | NavKey::End => {
                self.move_to(root, leader, key);
                Step::Stay
            }
            NavKey::Enter => {
                let cells = self.drawn(root, leader);
                match self.highlighted(&cells) {
                    Some(c) => match self.group(root).get(c).map(|i| &i.node) {
                        Some(Node::Cmd(cmd)) => Step::Run(*cmd),
                        Some(Node::Group(_)) => {
                            self.open(root, leader, c);
                            Step::Stay
                        }
                        None => Step::Stay,
                    },
                    None => Step::Stay,
                }
            }
            NavKey::Char(c) => match self.group(root).get(c).map(|i| &i.node) {
                Some(Node::Cmd(cmd)) => Step::Run(*cmd),
                Some(Node::Group(_)) => {
                    self.path.push(c);
                    self.at = None;
                    Step::Stay
                }
                None => Step::Unknown,
            },
            NavKey::Other => Step::Unknown,
        }
    }

    /// An arrow, Home or End. Left never closes the menu.
    fn move_to(&mut self, root: &Group, leader: &[char], key: NavKey) {
        let cells = self.drawn(root, leader);
        let first = cells.first().map(|c| c.0);
        let at = self.highlighted(&cells);
        let next = at.and_then(|at| {
            let dir = match key {
                NavKey::Left => Dir::Left,
                NavKey::Right => Dir::Right,
                NavKey::Up => Dir::Up,
                _ => Dir::Down,
            };
            neighbour(&cells, at, dir)
        });
        match key {
            NavKey::Home => self.at = first.or(self.at),
            NavKey::End => self.at = cells.last().map(|c| c.0).or(self.at),
            // nothing to the left: back to the menu above
            NavKey::Left if next.is_none() && !self.path.is_empty() => {
                self.back();
            }
            _ => match (at, next) {
                (None, _) => self.at = first.or(self.at),
                (Some(_), Some(next)) => self.at = Some(next),
                // nothing to the right of a submenu: open it
                (Some(at), None) if key == NavKey::Right => {
                    if matches!(
                        self.group(root).get(at).map(|i| &i.node),
                        Some(Node::Group(_))
                    ) {
                        self.open(root, leader, at);
                    }
                }
                (Some(_), None) => {}
            },
        }
    }

    /// Open the submenu `c` with the arrows: its first entry is highlighted.
    fn open(&mut self, root: &Group, leader: &[char], c: char) {
        self.path.push(c);
        self.at = None;
        self.at = self.drawn(root, leader).first().map(|c| c.0);
    }

    /// One level up; `false` at the top. Whoever was using the arrows finds
    /// the highlight on the submenu that was left.
    fn back(&mut self) -> bool {
        let Some(left) = self.path.pop() else {
            return false;
        };
        self.at = self.at.map(|_| left);
        true
    }

    /// The entries as they stand on the screen drawn last.
    fn drawn(&self, root: &Group, leader: &[char]) -> Vec<(char, Rect)> {
        let lead = leader.first().copied().unwrap_or(DEFAULT_KEYS[0]);
        let area = Rect::new(0, 0, self.screen.0, self.screen.1);
        cells(self, root, lead, area)
    }

    /// The highlighted entry, if it is one of those drawn.
    fn highlighted(&self, cells: &[(char, Rect)]) -> Option<char> {
        self.at.filter(|at| cells.iter().any(|c| c.0 == *at))
    }

    /// The group on screen.
    pub fn group<'a>(&self, root: &'a Group) -> &'a Group {
        root.at(&self.path).unwrap_or(root)
    }

    /// The popup title: the leader, the keys so far and the group's name.
    pub fn title(&self, root: &Group, leader: char) -> String {
        let mut out = leader.to_string();
        for c in &self.path {
            out.push(' ');
            out.push(*c);
        }
        out.push(' ');
        out.push_str(&self.group(root).title.text(None));
        out
    }
}

/// The keys of `[keys] leader_key` (or a plain `leader`): `None` when the
/// value is not usable (warned).
fn parse_keys(v: &toml::Value, name: &str, warns: &mut Vec<String>) -> Option<Vec<char>> {
    let one = |s: &str| -> Option<char> {
        let mut it = s.chars();
        match (it.next(), it.next()) {
            (Some(c), None) if !c.is_whitespace() && !c.is_control() => Some(c),
            _ => None,
        }
    };
    let mut keys = match v {
        toml::Value::String(s) if matches!(s.trim(), "" | "none" | "off") => Vec::new(),
        toml::Value::String(s) => match one(s) {
            Some(c) => vec![c],
            None => {
                warns.push(format!(
                    "[keys] {name} '{s}': one character, \"none\" or [] expected; using the default"
                ));
                return None;
            }
        },
        toml::Value::Array(a) => {
            let mut keys = Vec::new();
            for e in a {
                match e.as_str().and_then(one) {
                    Some(c) => keys.push(c),
                    None => warns.push(format!(
                        "[keys] {name}: '{e}' is not one character; ignored"
                    )),
                }
            }
            if keys.is_empty() && !a.is_empty() {
                return None;
            }
            keys
        }
        _ => {
            warns.push(format!(
                "[keys] {name} must be a string or a list; using the default"
            ));
            return None;
        }
    };
    if keys.contains(&'\\') && !keys.contains(&'₩') {
        keys.push('₩');
    }
    Some(keys)
}

/// Merge one `[keys.leader*]` table into `group`.
fn apply(
    group: &mut Group,
    table: &toml::Table,
    section: &str,
    ctx: Context,
    keys: &[char],
    warns: &mut Vec<String>,
) {
    let mut names: Vec<&String> = table.keys().collect();
    names.sort();
    for name in names {
        let value = &table[name];
        if name == "title" {
            match value {
                toml::Value::String(s) => group.title = Label::Raw(s.clone()),
                _ => warns.push(format!("[{section}] title must be a string; ignored")),
            }
            continue;
        }
        let mut chars = name.chars();
        let (Some(key), None) = (chars.next(), chars.next()) else {
            warns.push(format!(
                "[{section}] '{name}': a key is one character; ignored"
            ));
            continue;
        };
        if keys.contains(&key) || key.is_whitespace() || key.is_control() {
            warns.push(format!(
                "[{section}] '{name}' cannot be an entry (the leader key closes the menu)"
            ));
            continue;
        }
        match value {
            toml::Value::String(s) if matches!(s.trim(), "" | "none") => group.remove(key),
            toml::Value::String(s) => match Cmd::from_name(s.trim()) {
                Some(c) if !c.fits(ctx) => warns.push(format!(
                    "[{section}] '{s}' does nothing in this menu; '{key}' ignored"
                )),
                Some(c) => group.put(cmd(key, c)),
                None => warns.push(format!(
                    "[{section}] unknown action '{s}' for '{key}' ignored"
                )),
            },
            toml::Value::Table(sub) => {
                let sub_section = format!("{section}.{key}");
                let mut g = match group.get(key).map(|i| i.node.clone()) {
                    Some(Node::Group(g)) => g,
                    _ => Group {
                        title: Label::Raw(key.to_string()),
                        items: Vec::new(),
                    },
                };
                apply(&mut g, sub, &sub_section, ctx, keys, warns);
                if g.items.is_empty() {
                    group.remove(key);
                } else {
                    let label = g.title.clone();
                    group.put(Item {
                        key,
                        label,
                        node: Node::Group(g),
                        fkey: false,
                    });
                }
            }
            _ => warns.push(format!(
                "[{section}] '{key}' must be an action name or a table; ignored"
            )),
        }
    }
}

/// Warn where a leader key would be hidden or never reach the menu: it is
/// also a top-level menu key (the group behind it can not be reached), or
/// the keymap binds it (the binding wins, the menu never opens there).
fn check_leader_keys(l: &Leader, km: &Keymap, warns: &mut Vec<String>) {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    for &c in &l.keys {
        let hidden: Vec<&str> = MENUS
            .iter()
            .filter(|(ctx, _)| l.menu_for(*ctx).is_some_and(|g| g.get(c).is_some()))
            .map(|(_, n)| *n)
            .collect();
        if !hidden.is_empty() {
            warns.push(format!(
                "[keys] leader_key '{c}' is also an entry of {}: that entry can not be reached",
                hidden.join(", ")
            ));
        }
        for (ctx, section) in [
            (Context::Panel, "keys.bind"),
            (Context::Trash, "keys.trash"),
            (Context::Viewer, "keys.viewer"),
            (Context::Search, "keys.search"),
            (Context::Menu, "keys.menu"),
        ] {
            if km
                .lookup(ctx, &KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE))
                .is_some()
            {
                warns.push(format!(
                    "[keys] leader_key '{c}' is bound in [{section}]: the binding wins and the menu does not open there"
                ));
            }
        }
    }
}

/// Panel menu letters that moved in 0.1.42: `(old key, new path)` (HDIR-469).
/// A config or a habit may still use the old one.
const MOVED_LETTERS: [(char, &str); 8] = [
    ('c', ":"),
    ('t', "T"),
    ('y', "Y"),
    ('a', "A"),
    ('e', "V"),
    ('v', "z"),
    ('r', "R"),
    ('m', "xm"),
];

/// Panel menu letters that 0.1.42 added: nothing was at them before.
const NEW_LETTERS: [char; 8] = [':', 'T', 'Y', 'A', 'V', 'z', 'R', 'd'];

/// The new path of a moved letter.
fn moved_path(key: char) -> Option<Vec<char>> {
    (MOVED_LETTERS.iter())
        .find(|(old, _)| *old == key)
        .map(|(_, to)| to.chars().collect())
}

/// The entry at the end of `path`.
fn item_at<'a>(menu: &'a Group, path: &[char]) -> Option<&'a Item> {
    let (last, parents) = path.split_last()?;
    menu.at(parents)?.get(*last)
}

/// Where the menu in force has `old`, the built-in entry that is at `to`.
fn now_at(after: &Group, old: &Item, to: &[char]) -> Option<Vec<char>> {
    let there = item_at(after, to);
    // a group is still the built-in one however its entries were changed; a
    // command the config moved is named where it is
    match &old.node {
        Node::Group(_) => there
            .is_some_and(|i| matches!(i.node, Node::Group(_)))
            .then(|| to.to_vec()),
        Node::Cmd(_) if there.is_some_and(|i| i.node == old.node) => Some(to.to_vec()),
        Node::Cmd(c) => after.path_to(*c),
    }
}

/// A table that leaves no entry must not take a command that 0.1.42 put at
/// its letter with it: put it back where it was (`before` is the menu before
/// the config).
fn restore_commands(before: &Group, table: &toml::Table, panel: &mut Group) {
    for (i, item) in before.items.iter().enumerate() {
        let emptied = matches!(item.node, Node::Cmd(_))
            && (NEW_LETTERS.contains(&item.key) || moved_path(item.key).is_some())
            && table
                .get(&item.key.to_string())
                .is_some_and(toml::Value::is_table)
            && panel.get(item.key).is_none();
        if emptied {
            // before the next entry that is still there
            let at = (before.items[i + 1..].iter())
                .find_map(|next| panel.items.iter().position(|p| p.key == next.key))
                .unwrap_or(panel.items.len());
            panel.items.insert(at, item.clone());
        }
    }
}

/// An entry's name, as a warning gives it.
fn warned_name(item: &Item) -> String {
    match &item.node {
        // the short menu name, also for an entry of the config
        Node::Cmd(Cmd::Action(a)) if item.label == Label::Auto => short_label(*a).to_lowercase(),
        Node::Cmd(c) => item.label.text(Some(c)).to_lowercase(),
        Node::Group(g) => g.title.text(None).to_lowercase(),
    }
}

/// A built-in entry, as a warning names it.
fn warned_entry(item: &Item) -> String {
    let name = warned_name(item);
    match item.node {
        Node::Cmd(_) => crate::tr!("{name} 항목", "{name} entry"),
        Node::Group(_) => crate::tr!("{name} 그룹", "{name} group"),
    }
}

/// Say what `[keys.leader]` entries and tables written for the letters of
/// before 0.1.42, or over a command the menu now has, come to (HDIR-383,
/// HDIR-469). The config has been obeyed: `before` is the menu before it and
/// `after` the menu in force.
fn letter_warnings(
    table: &toml::Table,
    before: &Group,
    after: &Group,
    section: &str,
    keys: &[char],
    warns: &mut Vec<String>,
) {
    let mut names: Vec<&String> = table.keys().collect();
    names.sort();
    for name in names {
        let mut chars = name.chars();
        let (Some(key), None) = (chars.next(), chars.next()) else {
            continue;
        };
        if keys.contains(&key) {
            continue;
        }
        let value = &table[name];
        // an action or "none" that `apply` takes
        let plain = value.as_str().map(str::trim).is_some_and(|s| {
            matches!(s, "" | "none") || Cmd::from_name(s).is_some_and(|c| c.fits(Context::Panel))
        });
        let default = before.get(key);
        let now = after.get(key);
        let new_letter = if NEW_LETTERS.contains(&key) {
            t(" (0.1.42에 새로 생긴 글자)", " (a new letter in 0.1.42)")
        } else {
            ""
        };
        if let Some(to) = moved_path(key) {
            let Some(old) = item_at(before, &to) else {
                continue;
            };
            let old_group = matches!(old.node, Node::Group(_));
            let grouped = matches!(
                now,
                Some(Item {
                    node: Node::Group(_),
                    ..
                })
            );
            if plain || (value.is_table() && (old_group || grouped)) {
                warns.push(old_letter_warning(section, key, default, after, old, &to));
            }
        } else if value.is_table() {
            // a table over a command makes a group of its letter
            if let Some(item) = default
                && matches!(item.node, Node::Cmd(_))
                && matches!(
                    now,
                    Some(Item {
                        node: Node::Group(_),
                        ..
                    })
                )
            {
                let what = warned_entry(item);
                warns.push(crate::tr!(
                    "[{section}.{key}]: `{key}`가 메뉴의 {what} 대신 그룹이 됨{new_letter}",
                    "[{section}.{key}] makes `{key}` a group in place of the {what} of the menu{new_letter}"
                ));
            }
        } else if plain
            && NEW_LETTERS.contains(&key)
            && let Some(item) = default
            && now.map(|i| &i.node) != Some(&item.node)
        {
            let what = warned_entry(item);
            warns.push(match now {
                Some(_) => crate::tr!(
                    "[{section}]의 `{key}`: 메뉴의 {what} 자리를 바꿈{new_letter}",
                    "`{key}` in [{section}] replaces the {what} of the menu{new_letter}"
                ),
                None => crate::tr!(
                    "[{section}]의 `{key}`: 메뉴의 {what} 제거{new_letter}",
                    "`{key}` in [{section}] removes the {what} of the menu{new_letter}"
                ),
            });
        }
    }
}

/// The warning for an entry at a moved letter: what the letter is by default
/// (`default`), what it is in the menu in force, and whether the entry that
/// was there before (`old`) is at its new path `to`.
fn old_letter_warning(
    section: &str,
    key: char,
    default: Option<&Item>,
    after: &Group,
    old: &Item,
    to: &[char],
) -> String {
    let would = default.map_or_else(|| t("비어 있음", "empty").to_string(), warned_name);
    let mine = match after.get(key) {
        None => t("설정에 따라 비어 있음", "your settings leave it empty").to_string(),
        Some(item) if default.is_some_and(|d| d.node == item.node) => {
            crate::tr!("설정대로 {would} 유지", "your settings keep {would} there")
        }
        Some(item) if matches!(item.node, Node::Cmd(_)) => {
            let name = warned_name(item);
            crate::tr!("설정대로 {name}", "your settings put {name} there")
        }
        Some(_) => t("설정대로 그룹", "your settings make it a group").to_string(),
    };
    let place = match now_at(after, old, to) {
        Some(path) => {
            let path: Vec<String> = path.iter().map(char::to_string).collect();
            let path = path.join(" ");
            crate::tr!("`{path}`", "at `{path}`")
        }
        None => t("메뉴에 없음", "not in the menu").to_string(),
    };
    let old = warned_entry(old);
    crate::tr!(
        "[{section}] `{key}`: 0.1.42부터 `{key}` 기본값은 {would}; {mine}; 원래 {old} 위치: {place}",
        "[{section}] `{key}`: since 0.1.42 `{key}` is {would} by default; {mine}; the built-in {old} is {place}"
    )
}

/// `word` with the Korean topic particle (은 after a final consonant).
fn topic(word: &str) -> String {
    let last = word.chars().last().map_or(0, u32::from);
    let closed = (0xAC00..=0xD7A3).contains(&last) && !(last - 0xAC00).is_multiple_of(28);
    format!("{word}{}", if closed { "은" } else { "는" })
}

impl Leader {
    /// What to say for a letter of before 0.1.42 that the panel menu in force
    /// has nothing at: where that entry is now. `None` for any other letter,
    /// and where the menu has it nowhere.
    pub fn moved_hint(&self, c: char) -> Option<String> {
        if self.panel.get(c).is_some() {
            return None;
        }
        let to = moved_path(c)?;
        let before = panel_menu();
        let old = item_at(&before, &to)?;
        let path = now_at(&self.panel, old, &to)?;
        let was = self.spoken(vec![c])?;
        let now = self.spoken(path)?;
        let name = warned_name(old);
        Some(match old.node {
            Node::Cmd(_) => {
                let topic = topic(&name);
                crate::tr!("`{was}`: {topic} `{now}`", "`{was}`: {name} is at `{now}`")
            }
            Node::Group(_) => crate::tr!(
                "`{was}`: {name} 그룹은 `{now}`",
                "`{was}`: {name} group is at `{now}`"
            ),
        })
    }
}

/// Build the menus from the `[keys]` config; problems are warnings and the
/// offending entry is ignored.
pub fn build(cfg: &KeysConfig, km: &Keymap) -> (Leader, Vec<String>) {
    let mut warns = Vec::new();
    let mut l = Leader::default();
    if let Some(v) = &cfg.leader_key
        && let Some(keys) = parse_keys(v, "leader_key", &mut warns)
    {
        l.keys = keys;
    }
    if cfg.leader.as_ref().is_some_and(|v| !v.is_table()) {
        warns.push(
            "[keys] leader must be a table of entries; the key itself is leader_key".to_string(),
        );
    }
    check_leader_keys(&l, km, &mut warns);
    // one for each of `MENUS`, in its order
    let tables: [Option<&toml::Value>; MENUS.len()] = [
        cfg.leader.as_ref(),
        cfg.leader_trash.as_ref(),
        cfg.leader_viewer.as_ref(),
        cfg.leader_search.as_ref(),
        cfg.leader_cleanup.as_ref(),
        cfg.leader_docker.as_ref(),
        cfg.leader_services.as_ref(),
        cfg.leader_packages.as_ref(),
        cfg.leader_cron.as_ref(),
        cfg.leader_env.as_ref(),
        cfg.leader_companion.as_ref(),
        cfg.leader_wiki.as_ref(),
        cfg.leader_plugin.as_ref(),
        cfg.leader_git.as_ref(),
        cfg.leader_shell.as_ref(),
        cfg.leader_favorites.as_ref(),
        cfg.leader_aliases.as_ref(),
        cfg.leader_locations.as_ref(),
    ];
    for ((ctx, name), value) in MENUS.into_iter().zip(tables) {
        let Some(value) = value else { continue };
        let Some(table) = value.as_table() else {
            if ctx != Context::Panel {
                warns.push(format!("[{name}] must be a table; ignored"));
            }
            continue;
        };
        let keys = l.keys.clone();
        // the panel menu as it was, to warn about moved letters (HDIR-383)
        let before = (ctx == Context::Panel).then(|| l.panel.clone());
        apply(l.menu_mut(ctx), table, name, ctx, &keys, &mut warns);
        if let Some(before) = before {
            restore_commands(&before, table, &mut l.panel);
            letter_warnings(table, &before, &l.panel, name, &keys, &mut warns);
        }
    }
    (l, warns)
}

/// The bands of a menu's table: the F-key digits, the commands, the
/// sub-menus, each in menu order.
fn bands(group: &Group) -> Vec<Band> {
    let band = |name: &str, wanted: fn(&Item) -> bool| Band {
        name: name.to_string(),
        items: group
            .items
            .iter()
            .filter(|i| wanted(i))
            .map(|i| (i.key.to_string(), i.text()))
            .collect(),
    };
    vec![
        band(t("F키", "F keys"), |i| i.fkey),
        band(t("명령", "Commands"), |i| {
            !i.fkey && matches!(i.node, Node::Cmd(_))
        }),
        band(t("하위 메뉴", "Submenus"), |i| {
            !i.fkey && matches!(i.node, Node::Group(_))
        }),
    ]
}

/// The line at the bottom of the box.
fn hint(nav: &Nav, leader: char) -> String {
    if nav.path.is_empty() {
        t(
            "키/↑↓←→ Enter 실행 · Esc 닫기",
            "key or ↑↓←→ Enter · Esc closes",
        )
        .to_string()
    } else {
        crate::tr!(
            "↑↓←→ Enter · Esc 이전 · {leader} 닫기",
            "↑↓←→ Enter · Esc up · {leader} closes"
        )
    }
}

fn fkeys_tag() -> &'static str {
    t("F키", "F keys")
}

/// `(key, label)` pairs.
type Rows = Vec<(String, String)>;

/// The compact list's two parts: the F keys and the rest.
fn compact_rows(group: &Group) -> (Rows, Rows) {
    let row = |i: &Item| (i.key.to_string(), i.text());
    let (fkeys, others): (Vec<&Item>, Vec<&Item>) = group.items.iter().partition(|i| i.fkey);
    (
        fkeys.into_iter().map(row).collect(),
        others.into_iter().map(row).collect(),
    )
}

/// Draw the menu popup: a table in the middle of the screen, or on a screen
/// too small for it the compact list over the bottom. The highlighted entry
/// gets the cursor's colours, and a line under it for where colours are not
/// seen. `off` says why a command does nothing now: it is drawn dim, and
/// while it is highlighted the reason stands in the bottom line.
pub fn render(
    frame: &mut ratatui::Frame,
    nav: &Nav,
    root: &Group,
    leader: char,
    theme: &crate::theme::Theme,
    off: &dyn Fn(Cmd) -> Option<String>,
) {
    let hint = hint(nav, leader);
    let title = nav.title(root, leader);
    let group = nav.group(root);
    let why = |key: char| match group.get(key)?.node {
        Node::Cmd(cmd) => off(cmd),
        Node::Group(_) => None,
    };
    let said = nav.at.and_then(why);
    let said = said.as_deref();
    if !crate::leader_table::render(frame, &title, &hint, said, &bands(group), theme) {
        let (fkeys, others) = compact_rows(group);
        crate::key_hints::render_box_with_head(
            frame,
            &title,
            &hint,
            said,
            (fkeys_tag(), &fkeys),
            &others,
            t("항목 없음", "No entries"),
            theme,
        );
    }
    let cursor = Style::default()
        .fg(theme.cursor_fg)
        .bg(theme.cursor_bg)
        .add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
    // (the badge of the key goes with it)
    let dim = Style::default()
        .fg(theme.faded(theme.dialog_fg, theme.dialog_bg))
        .bg(theme.dialog_bg)
        .remove_modifier(Modifier::BOLD);
    for (key, place) in cells(nav, root, leader, frame.area()) {
        if nav.at == Some(key) {
            frame.buffer_mut().set_style(place, cursor);
        } else if why(key).is_some() {
            frame.buffer_mut().set_style(place, dim);
        }
    }
}

/// A row of the help page for a menu entry.
fn help_row(key: String, it: &Item, off: &dyn Fn(Cmd) -> bool) -> Row {
    Row::Pair {
        key,
        text: it.text(),
        off: matches!(it.node, Node::Cmd(cmd) if off(cmd)),
    }
}

/// The help page's sections of one context's menu: what a note says about the
/// keys and the entries of the menu, then a section for each of its sub-menus
/// with all that is in it. `off`: the command does nothing now.
pub fn help_sections(l: &Leader, ctx: Context, off: &dyn Fn(Cmd) -> bool) -> Vec<Section> {
    let (Some(lead), Some(menu)) = (l.keys.first(), l.menu_for(ctx)) else {
        return Vec::new();
    };
    let mut rows = vec![
        Row::Note(
            crate::keymap::with_key_names(t(
                "터미널 멀티플렉서가 Ctrl/Alt를 가로챌 때: 리더 키를 누른 뒤 키 하나",
                "When a multiplexer takes Ctrl/Alt: press the leader key, then one key",
            ))
            .into_owned(),
        ),
        Row::Note(
            t(
                "↑↓←→로 고르고 Enter로 실행해도 됨 (Home/End: 처음/끝)",
                "Or pick with ↑↓←→ and run with Enter (Home/End: first/last)",
            )
            .to_string(),
        ),
    ];
    if menu.items.iter().any(|i| i.fkey) {
        rows.push(Row::Note(
            t(
                "맨 위 메뉴의 숫자 = F1~F10 (0은 F10): F키가 안 듣는 터미널용",
                "Digits at the top level = F1~F10 (0 is F10), where F keys do not work",
            )
            .to_string(),
        ));
    }
    fn entries(g: &Group, prefix: &str, off: &dyn Fn(Cmd) -> bool, out: &mut Vec<Row>) {
        for it in &g.items {
            let keys = format!("{prefix} {}", it.key);
            out.push(help_row(keys.clone(), it, off));
            if let Node::Group(sub) = &it.node {
                entries(sub, &keys, off, out);
            }
        }
    }
    let keys = |it: &Item| format!("{lead} {}", it.key);
    rows.extend(menu.items.iter().map(|it| help_row(keys(it), it, off)));
    let section = |title, rows| Section {
        title,
        whole_by: None,
        rows,
    };
    let mut out = vec![section(crate::tr!("{lead} 메뉴", "{lead} menu"), rows)];
    for it in &menu.items {
        if let Node::Group(sub) = &it.node {
            let mut rows = Vec::new();
            entries(sub, &keys(it), off, &mut rows);
            if !rows.is_empty() {
                out.push(section(format!("{} {}", keys(it), it.name()), rows));
            }
        }
    }
    out
}

/// The help page's short list of the other screens' menus: a section each,
/// with its top entries.
/// `off`: the command does nothing now.
pub fn help_other_sections(l: &Leader, off: &dyn Fn(Context, Cmd) -> bool) -> Vec<Section> {
    let Some(lead) = l.keys.first() else {
        return Vec::new();
    };
    let views = [
        (Context::Viewer, t("뷰어", "Viewer")),
        (Context::Trash, t("휴지통", "Trash")),
        (Context::Search, t("검색 결과", "Find results")),
        (Context::Cleanup, t("다운로드 정리", "Cleanup")),
        (Context::Docker, "Docker"),
        (Context::Services, t("서비스", "Services")),
        (Context::Packages, t("패키지", "Packages")),
        (Context::Cron, t("예약 작업", "Scheduled jobs")),
        (Context::Env, ".env"),
        (Context::Companion, t("동반 도구", "Companion tools")),
        (Context::Wiki, t("위키", "Wiki")),
        (Context::Plugin, t("플러그인", "Plugins")),
        (Context::Git, "Git"),
        (Context::Shell, t("패널 셸", "Panel shell")),
        (Context::Favorites, t("즐겨찾기", "Favorites")),
        (Context::Aliases, t("별칭", "Aliases")),
        (Context::Locations, t("드라이브·서버", "Drives & servers")),
    ];
    views
        .into_iter()
        .filter_map(|(ctx, name)| {
            let menu = l.menu_for(ctx).filter(|m| !m.items.is_empty())?;
            Some(Section {
                title: name.to_string(),
                whole_by: None,
                rows: menu
                    .items
                    .iter()
                    .map(|it| help_row(format!("{lead} {}", it.key), it, &|cmd| off(ctx, cmd)))
                    .collect(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::leader_table::squeeze;
    use std::collections::HashSet;
    use unicode_width::UnicodeWidthStr;

    fn cfg(src: &str) -> KeysConfig {
        #[derive(serde::Deserialize)]
        struct Root {
            keys: KeysConfig,
        }
        toml::from_str::<Root>(src).unwrap().keys
    }

    fn build(c: &KeysConfig) -> (Leader, Vec<String>) {
        super::build(c, &Keymap::preset("mdir").unwrap())
    }

    /// The leader menus and the keymap from the same config text.
    fn build_both(src: &str) -> (Leader, Vec<String>) {
        let c = cfg(src);
        let (km, _) = crate::keymap::build(&c);
        super::build(&c, &km)
    }

    fn panel() -> Group {
        Leader::default().panel
    }

    fn walk(g: &Group, f: &mut dyn FnMut(&Group, &Item)) {
        for it in &g.items {
            f(g, it);
            if let Node::Group(sub) = &it.node {
                walk(sub, f);
            }
        }
    }

    fn cmd_at(l: &Leader, ctx: Context, path: &str) -> Option<Cmd> {
        let chars: Vec<char> = path.chars().collect();
        let (last, parents) = chars.split_last()?;
        let g = l.menu_for(ctx)?.at(parents)?;
        match &g.get(*last)?.node {
            Node::Cmd(c) => Some(*c),
            Node::Group(_) => None,
        }
    }

    #[test]
    fn default_keys_are_backslash_and_won_sign() {
        let l = Leader::default();
        assert!(l.enabled());
        assert!(l.is_leader('\\'));
        assert!(l.is_leader('₩'));
        assert!(!l.is_leader('/'));
    }

    #[test]
    fn default_menu_keys_are_unique_at_every_level_and_never_a_leader_key() {
        for (leader, (ctx, _)) in MENUS.map(|m| (Leader::default(), m)) {
            let g = leader.menu_for(ctx).unwrap();
            assert!(!g.items.is_empty(), "{ctx:?}");
            let mut stack = vec![g];
            while let Some(g) = stack.pop() {
                let keys: HashSet<char> = g.items.iter().map(|i| i.key).collect();
                assert_eq!(keys.len(), g.items.len(), "{ctx:?} {:?}", g.title);
                for k in keys {
                    assert!(!DEFAULT_KEYS.contains(&k), "{k}");
                }
                for it in &g.items {
                    if let Node::Group(s) = &it.node {
                        stack.push(s);
                    }
                }
            }
        }
    }

    #[test]
    fn every_action_in_the_default_menus_has_a_config_name() {
        for (ctx, _) in MENUS {
            let g = Leader::default_menu(ctx).unwrap();
            walk(&g, &mut |_, it| {
                if let Node::Cmd(c) = &it.node {
                    let name = c.name();
                    assert!(!name.is_empty(), "{:?}", it.key);
                    assert_eq!(Cmd::from_name(&name), Some(*c), "{name}");
                    assert!(!c.label().is_empty());
                }
            });
        }
    }

    /// Every entry of a menu, submenus included, by its path, in menu order.
    fn entries(g: &Group) -> Vec<(String, Option<Cmd>)> {
        let mut out = Vec::new();
        for it in &g.items {
            match &it.node {
                Node::Cmd(c) => out.push((it.key.to_string(), Some(*c))),
                Node::Group(sub) => {
                    out.push((it.key.to_string(), None));
                    out.extend(
                        entries(sub)
                            .into_iter()
                            .map(|(path, c)| (format!("{}{path}", it.key), c)),
                    );
                }
            }
        }
        out
    }

    /// Every entry's path, label, `fkey` and submenu title, in menu order.
    fn looks(g: &Group) -> Vec<String> {
        let name = |l: &Label| match l {
            Label::Auto => "-".to_string(),
            Label::Text(ko, en) => format!("{ko}|{en}"),
            Label::Raw(s) => format!("raw {s}"),
        };
        let mut out = Vec::new();
        for it in &g.items {
            let fkey = if it.fkey { " F" } else { "" };
            let line = format!("{} {}{fkey}", it.key, name(&it.label));
            match &it.node {
                Node::Cmd(_) => out.push(line),
                Node::Group(sub) => {
                    out.push(format!("{line} > {}", name(&sub.title)));
                    out.extend(looks(sub).into_iter().map(|l| format!("{}{l}", it.key)));
                }
            }
        }
        out
    }

    /// The panel menu of both presets, entry by entry: a change to it is a
    /// change to what every user presses.
    #[test]
    fn the_panel_menu_is_pinned_and_both_presets_have_it() {
        use Action as A;
        let act = |path: &str, a: Action| (path.to_string(), Some(Cmd::Action(a)));
        let run = |path: &str, c: Cmd| (path.to_string(), Some(c));
        let sub = |path: &str| (path.to_string(), None);
        let want = vec![
            act("1", A::Help),
            act("2", A::Rename),
            act("3", A::View),
            act("4", A::Edit),
            act("5", A::Copy),
            act("6", A::Move),
            act("7", A::Mkdir),
            act("8", A::Delete),
            act("9", A::Menu),
            act("0", A::Quit),
            act("y", A::Copy),
            act("m", A::Move),
            act("d", A::Delete),
            act("r", A::Rename),
            act("a", A::Mkdir),
            act("e", A::Edit),
            act("v", A::View),
            act("/", A::FindFiles),
            act("F", A::FindComputer),
            act("f", A::Filter),
            act("j", A::FileJump),
            act("p", A::CommandPalette),
            act(":", A::CommandLine),
            act("!", A::Subshell),
            act(";", A::PanelShell),
            act("u", A::Undo),
            act("i", A::Properties),
            act("o", A::OpenWith),
            act("Y", A::CopyPathMenu),
            act("n", A::MultiRename),
            act("T", A::TrashView),
            act("A", A::Aliases),
            act("?", A::Help),
            act("w", A::JobList),
            act("D", A::DeletePermanent),
            act("U", A::Update),
            act("Q", A::QuitNoCd),
            act("W", A::Restart),
            sub("s"),
            run("sn", Cmd::Sort(SortKey::Name)),
            run("ss", Cmd::Sort(SortKey::Size)),
            run("sd", Cmd::Sort(SortKey::Time)),
            run("se", Cmd::Sort(SortKey::Ext)),
            run("sr", Cmd::SortReverse),
            run("sN", Cmd::SortDown(SortKey::Name)),
            run("sS", Cmd::SortDown(SortKey::Size)),
            run("sD", Cmd::SortDown(SortKey::Time)),
            run("sE", Cmd::SortDown(SortKey::Ext)),
            run("sx", Cmd::SortDefault),
            sub("V"),
            act("Va", A::SelectAll),
            act("V+", A::SelectPattern),
            act("V-", A::UnselectPattern),
            act("V*", A::InvertSelect),
            act("Vx", A::SelectSameExt),
            act("Vu", A::UnselectSameExt),
            sub("z"),
            act("zq", A::QuickView),
            act("zf", A::PreviewFull),
            act("zt", A::ThirdColumn),
            act("zp", A::PanelCount),
            act("zb", A::ContextMenu),
            act("zc", A::CycleColumns),
            act("zh", A::ToggleHidden),
            act("zr", A::Reload),
            act("zm", A::ToggleMode),
            act("zs", A::ToggleMouse),
            act("zo", A::Settings),
            act("ze", A::EditConfig),
            act("z?", A::Readme),
            sub("g"),
            act("gg", A::GoToPath),
            act("gh", A::GoHome),
            act("gr", A::History),
            act("gf", A::Favorites),
            act("gt", A::Tree),
            act("gz", A::DirJump),
            act("gd", A::Locations),
            act("go", A::ShowFolder),
            act("g1", A::Hotlist1),
            act("g2", A::Hotlist2),
            act("g3", A::Hotlist3),
            act("g4", A::Hotlist4),
            act("g5", A::Hotlist5),
            act("g6", A::Hotlist6),
            act("g7", A::Hotlist7),
            act("g8", A::Hotlist8),
            act("g9", A::Hotlist9),
            sub("x"),
            act("xm", A::Monitor),
            act("xd", A::DiskUsage),
            act("xj", A::CleanDownloads),
            act("xb", A::SystemMonitor),
            act("xk", A::Docker),
            act("xu", A::Services),
            act("xa", A::Packages),
            act("xe", A::Cron),
            act("xE", A::Env),
            act("xg", A::Git),
            act("xh", A::FailureLog),
            act("xJ", A::Journal),
            act("xl", A::FollowLog),
            act("xc", A::CompareFiles),
            act("xr", A::CompareDirs),
            act("xs", A::Checksum),
            act("xv", A::CompareChecksum),
            act("xp", A::Pack),
            act("xP", A::Unpack),
            act("xi", A::OpenIde),
            act("xt", A::OpenTerminal),
            act("xx", A::ToggleExec),
            act("xy", A::MakeSymlink),
            act("xn", A::NewFile),
            act("xf", A::CleanFolder),
            act("xo", A::Chmod),
            act("xw", A::Chown),
            act("xW", A::Wiki),
            act("xz", A::CompanionTools),
            act("xD", A::Recipes),
            act("x+", A::Plugins),
            sub("R"),
            act("Rl", A::ConnectLeft),
            act("Rr", A::ConnectRight),
            act("Rx", A::LeaveServer),
        ];
        assert_eq!(entries(&panel()), want);
        // how each looks: `ko|en` (`-`: the command's own name), `F` for an
        // F-key digit and `> title` for a submenu
        let looks_want = [
            "1 도움말|Help F",
            "2 이름 변경|Rename F",
            "3 보기|View F",
            "4 편집|Edit F",
            "5 복사|Copy F",
            "6 이동|Move F",
            "7 새 폴더|Mkdir F",
            "8 삭제|Delete F",
            "9 메뉴|Menu F",
            "0 종료|Quit F",
            "y 복사|Copy",
            "m 이동|Move",
            "d 삭제|Delete",
            "r 이름 변경|Rename",
            "a 새 폴더|Mkdir",
            "e 편집|Edit",
            "v 보기|View",
            "/ 찾기|Find",
            "F 전체 찾기|Find all",
            "f 필터|Filter",
            "j 파일 점프|Jump to file",
            "p 명령 팔레트|Commands",
            ": 명령줄|Command line",
            "! 셸 열기|Shell here",
            "; 패널 셸|Panel shell",
            "u 되돌리기|Undo",
            "i 속성|Properties",
            "o 연결 프로그램|Open with",
            "Y 경로 복사|Copy path",
            "n 일괄 이름 변경|Batch rename",
            "T 휴지통|Trash",
            "A 별칭|Aliases",
            "? 도움말|Help",
            "w 작업 목록|Jobs",
            "D 영구 삭제|Delete for good",
            "U 업데이트|Update hdir",
            "Q 이동 없이 종료|Quit, stay here",
            "W 다시 시작|Restart",
            "s 정렬|Sort > 정렬|Sort",
            "sn -",
            "ss -",
            "sd -",
            "se -",
            "sr -",
            "sN -",
            "sS -",
            "sD -",
            "sE -",
            "sx -",
            "V 선택|Select > 선택|Select",
            "Va 전체 선택|Select all",
            "V+ 패턴 선택|Select by pattern",
            "V- 패턴 해제|Unselect by pattern",
            "V* 선택 반전|Invert selection",
            "Vx 같은 확장자 선택|Select same ext",
            "Vu 같은 확장자 해제|Unselect same ext",
            "z 보기|View > 보기|View",
            "zq 빠른 보기|Quick view",
            "zf 미리보기 전체 화면|Full preview",
            "zt 정보 열|Info column",
            "zp 패널 수|One or two panels",
            "zb 파일 메뉴|File menu",
            "zc 열 전환|Columns",
            "zh 숨김 파일|Hidden files",
            "zr 새로 고침|Reload",
            "zm 모드 전환|Mode",
            "zs 마우스|Mouse",
            "zo 설정|Settings",
            "ze 설정 파일 편집|Edit config file",
            "z? 설명서 (README)|Manual (README)",
            "g 이동|Go > 이동|Go",
            "gg 경로로 이동|Go to path",
            "gh 홈|Home",
            "gr 최근 경로|History",
            "gf 즐겨찾기|Favorites",
            "gt 디렉터리 트리|Tree",
            "gz 폴더 점프|Jump to folder",
            "gd -",
            "go 항목의 폴더|Go to its folder",
            "g1 즐겨찾기 1|Favorite 1",
            "g2 즐겨찾기 2|Favorite 2",
            "g3 즐겨찾기 3|Favorite 3",
            "g4 즐겨찾기 4|Favorite 4",
            "g5 즐겨찾기 5|Favorite 5",
            "g6 즐겨찾기 6|Favorite 6",
            "g7 즐겨찾기 7|Favorite 7",
            "g8 즐겨찾기 8|Favorite 8",
            "g9 즐겨찾기 9|Favorite 9",
            "x 도구|Tools > 도구|Tools",
            "xm 모니터|Monitor",
            "xd 디스크 사용량|Disk usage",
            "xj 다운로드 정리|Clean up Downloads",
            "xb 시스템 모니터|System monitor",
            "xk Docker|Docker",
            "xu 서비스|Services",
            "xa 패키지|Packages",
            "xe 예약 작업|Scheduled jobs",
            "xE .env 관리|.env manager",
            "xg Git|Git",
            "xh 실패 기록|Failure log",
            "xJ 작업 저널|Journal",
            "xl 로그 따라가기|Follow log",
            "xc 파일 비교|Compare files",
            "xr 폴더 비교|Compare folders",
            "xs 체크섬|Checksum",
            "xv 체크섬 비교|Compare checksums",
            "xp 압축|Pack",
            "xP 압축 풀기|Unpack",
            "xi IDE 열기|Open IDE",
            "xt 터미널 열기|Open terminal",
            "xx 실행 권한|Exec bit",
            "xy 심볼릭 링크|Symlink",
            "xn 새 파일|New file",
            "xf 이 폴더 정리|Clean this folder",
            "xo 권한 (chmod)|chmod",
            "xw 소유자 (chown)|chown",
            "xW 위키|Wiki",
            "xz 동반 도구|Companion tools",
            "xD 배포 레시피|Deploy recipes",
            "x+ 플러그인|Plugins",
            "R 원격|Remote > 원격|Remote",
            "Rl 왼쪽 패널에 연결|Connect left panel",
            "Rr 오른쪽 패널에 연결|Connect right panel",
            "Rx 서버에서 나오기|Leave the server",
        ];
        assert_eq!(looks(&panel()), looks_want);
        // the text of those that go by the command's own name
        use crate::i18n::{Lang, with_lang};
        for (lang, want) in [
            (
                Lang::En,
                [
                    "Name",
                    "Size",
                    "Date",
                    "Extension",
                    "Reverse",
                    "Drives & servers",
                ],
            ),
            (
                Lang::Ko,
                ["이름", "크기", "날짜", "확장자", "뒤집기", "드라이브·서버"],
            ),
        ] {
            let menu = panel();
            let got = with_lang(lang, || {
                ["sn", "ss", "sd", "se", "sr", "gd"].map(|path| {
                    let chars: Vec<char> = path.chars().collect();
                    let g = menu.at(&chars[..1]).unwrap();
                    g.get(chars[1]).unwrap().text()
                })
            });
            assert_eq!(got, want);
        }
        assert_eq!(panel().title, Label::Text("메뉴", "Menu"));
        for preset in ["mdir", "vim", "Vim", "VIM", "", "emacs"] {
            let (built, w) = build_both(&format!("[keys]\npreset = \"{preset}\"\n"));
            assert_eq!(built, Leader::default(), "{preset}");
            assert!(preset == "emacs" || w.is_empty(), "{preset}: {w:?}");
        }
    }

    /// `\ y` and `y` are the same. The two exceptions move the cursor as
    /// plain keys, which the menu has no use for: it keeps `j` (jump to a
    /// file) and `g` (the go group).
    #[test]
    fn a_vim_panel_letter_in_the_menu_does_what_the_plain_key_does() {
        let menu = panel();
        let mut same = String::new();
        let mut different = String::new();
        for (action, keys) in crate::keymap::VIM_PANEL {
            for key in *keys {
                let mut chars = key.chars();
                let (Some(c), None) = (chars.next(), chars.next()) else {
                    continue;
                };
                let Some(item) = menu.get(c) else { continue };
                if item.node == Node::Cmd(Cmd::Action(*action)) {
                    same.push(c);
                } else {
                    different.push(c);
                }
            }
        }
        assert_eq!(different, "jg");
        for c in "ymdraevTu?:".chars() {
            assert!(same.contains(c), "{c}: {same}");
        }
    }

    #[test]
    fn the_korean_topic_particle_follows_the_last_syllable() {
        assert_eq!(topic("휴지통"), "휴지통은");
        assert_eq!(topic("명령줄"), "명령줄은");
        assert_eq!(topic("모니터"), "모니터는");
        assert_eq!(topic("경로 복사"), "경로 복사는");
        assert_eq!(topic("Docker"), "Docker는");
    }

    #[test]
    fn a_leader_key_that_is_a_menu_key_warns() {
        for preset in ["mdir", "vim"] {
            let src = format!("[keys]\npreset = \"{preset}\"\nleader_key = \"V\"\n");
            let (_, w) = build_both(&src);
            assert!(w.iter().any(|w| w.contains("leader_key 'V'")), "{w:?}");
        }
    }

    /// [`build_both`] of a `[keys.leader]` table, the warnings in English: the
    /// same with either preset.
    fn build_table(table: &str) -> (Leader, Vec<String>) {
        let [mdir, vim] = ["mdir", "vim"].map(|preset| {
            let src = format!("[keys]\npreset = \"{preset}\"\n[keys.leader]\n{table}");
            crate::i18n::with_lang(crate::i18n::Lang::En, || build_both(&src))
        });
        assert_eq!(mdir, vim, "{table}");
        mdir
    }

    fn old_letter(key: char, would: &str, mine: &str, old: &str, place: &str) -> String {
        format!(
            "[keys.leader] `{key}`: since 0.1.42 `{key}` is {would} by default; {mine}; the built-in {old} is {place}"
        )
    }

    #[test]
    fn a_table_for_an_old_group_letter_is_obeyed_and_warns_with_the_new_letter() {
        for (old, would, group, new) in [
            ('e', "edit", "select group", 'V'),
            ('v', "view", "view group", 'z'),
            ('r', "rename", "remote group", 'R'),
        ] {
            let (l, w) = build_table(&format!("{old}.k = \"undo\"\n"));
            assert_eq!(
                cmd_at(&l, Context::Panel, &format!("{old}k")),
                Some(Cmd::Action(Action::Undo))
            );
            assert_eq!(l.panel.at(&[old]).unwrap().items.len(), 1, "{old}");
            // nothing of theirs is moved
            assert_eq!(cmd_at(&l, Context::Panel, &format!("{new}k")), None);
            let mine = "your settings make it a group";
            let place = format!("at `{new}`");
            assert_eq!(w, [old_letter(old, would, mine, group, &place)]);
        }
    }

    #[test]
    fn a_plain_entry_on_a_new_letter_is_obeyed_and_warns() {
        for (key, what) in [
            (':', "command line entry"),
            ('T', "trash entry"),
            ('Y', "copy path entry"),
            ('A', "aliases entry"),
            ('d', "delete entry"),
            ('V', "select group"),
            ('z', "view group"),
            ('R', "remote group"),
        ] {
            let (l, w) = build_table(&format!("\"{key}\" = \"undo\"\n"));
            assert_eq!(
                cmd_at(&l, Context::Panel, &key.to_string()),
                Some(Cmd::Action(Action::Undo))
            );
            assert_eq!(
                w,
                [format!(
                    "`{key}` in [keys.leader] replaces the {what} of the menu (a new letter in 0.1.42)"
                )]
            );
            let (l, w) = build_table(&format!("\"{key}\" = \"none\"\n"));
            assert_eq!(l.panel.get(key), None, "{key}");
            assert_eq!(
                w,
                [format!(
                    "`{key}` in [keys.leader] removes the {what} of the menu (a new letter in 0.1.42)"
                )]
            );
        }
    }

    #[test]
    fn an_entry_that_changes_nothing_is_not_said_to_replace() {
        let (_, w) = build_table("d = \"delete\"\n");
        assert!(w.is_empty(), "{w:?}");
        // only the warning that the action is unknown
        for key in ["z", "t"] {
            let (_, w) = build_table(&format!("{key} = \"bogus\"\n"));
            assert_eq!(w.len(), 1, "{w:?}");
            assert!(w[0].contains("unknown action"), "{w:?}");
        }
    }

    #[test]
    fn a_plain_entry_on_a_moved_letter_is_obeyed_and_says_what_moved() {
        const EMPTY: &str = "your settings leave it empty";
        const UNDO: &str = "your settings put undo there";
        for (key, value, would, mine, old, place) in [
            ('e', "undo", "edit", UNDO, "select group", "at `V`"),
            ('v', "none", "view", EMPTY, "view group", "at `z`"),
            ('r', "undo", "rename", UNDO, "remote group", "at `R`"),
            ('t', "none", "empty", EMPTY, "trash entry", "at `T`"),
            ('c', "undo", "empty", UNDO, "command line entry", "at `:`"),
            ('y', "undo", "copy", UNDO, "copy path entry", "at `Y`"),
            ('a', "none", "mkdir", EMPTY, "aliases entry", "at `A`"),
            ('m', "none", "move", EMPTY, "monitor entry", "at `x m`"),
        ] {
            let (l, w) = build_table(&format!("{key} = \"{value}\"\n"));
            let want = (value == "undo").then_some(Cmd::Action(Action::Undo));
            assert_eq!(cmd_at(&l, Context::Panel, &key.to_string()), want, "{key}");
            assert_eq!(w, [old_letter(key, would, mine, old, place)]);
        }
    }

    #[test]
    fn the_warning_names_a_place_only_if_the_entry_is_there() {
        for (table, last) in [
            (
                "V = \"none\"\ne = \"undo\"\n",
                old_letter(
                    'e',
                    "edit",
                    "your settings put undo there",
                    "select group",
                    "not in the menu",
                ),
            ),
            (
                "T = \"undo\"\nt = \"none\"\n",
                old_letter(
                    't',
                    "empty",
                    "your settings leave it empty",
                    "trash entry",
                    "not in the menu",
                ),
            ),
            (
                "Y = \"none\"\ny = \"copy_path_menu\"\n",
                old_letter(
                    'y',
                    "copy",
                    "your settings put copy path there",
                    "copy path entry",
                    "at `y`",
                ),
            ),
            (
                "e = \"edit\"\n",
                old_letter(
                    'e',
                    "edit",
                    "your settings keep edit there",
                    "select group",
                    "at `V`",
                ),
            ),
        ] {
            let (_, w) = build_table(table);
            assert_eq!(w.last(), Some(&last), "{table}: {w:?}");
        }
    }

    #[test]
    fn a_table_that_leaves_no_entry_does_not_take_a_command_away() {
        let keys = |g: &Group| -> String { g.items.iter().map(|i| i.key).collect() };
        let all = keys(&panel());
        for (old, would, group, new) in [
            ('e', "edit", "select group", 'V'),
            ('v', "view", "view group", 'z'),
            ('r', "rename", "remote group", 'R'),
        ] {
            let (l, w) = build_table(&format!("{old}.q = \"none\"\n"));
            // where it was, not at the end
            assert_eq!(keys(&l.panel), all, "{old}");
            let mine = format!("your settings keep {would} there");
            let place = format!("at `{new}`");
            assert_eq!(w, [old_letter(old, would, &mine, group, &place)]);
        }
        // an entry before it is gone too
        let (l, _) = build_table("y = \"none\"\ne.q = \"none\"\n");
        assert_eq!(keys(&l.panel), all.replacen('y', "", 1));
    }

    #[test]
    fn a_table_over_a_command_is_obeyed_and_warns() {
        let over = |key: char, what: &str| {
            let new = if key == 'u' {
                ""
            } else {
                " (a new letter in 0.1.42)"
            };
            format!(
                "[keys.leader.{key}] makes `{key}` a group in place of the {what} of the menu{new}"
            )
        };
        let old = |key, would, old, place| {
            old_letter(key, would, "your settings make it a group", old, place)
        };
        for (key, warning) in [
            ('d', over('d', "delete entry")),
            ('T', over('T', "trash entry")),
            ('Y', over('Y', "copy path entry")),
            ('A', over('A', "aliases entry")),
            (':', over(':', "command line entry")),
            ('u', over('u', "undo entry")),
            ('y', old('y', "copy", "copy path entry", "at `Y`")),
            ('a', old('a', "mkdir", "aliases entry", "at `A`")),
            ('m', old('m', "move", "monitor entry", "at `x m`")),
            ('t', old('t', "empty", "trash entry", "at `T`")),
            ('c', old('c', "empty", "command line entry", "at `:`")),
        ] {
            let table = format!("\"{key}\".k = \"undo\"\n");
            let (l, w) = build_table(&table);
            assert_eq!(
                cmd_at(&l, Context::Panel, &format!("{key}k")),
                Some(Cmd::Action(Action::Undo))
            );
            assert_eq!(w, [warning]);
        }
    }

    #[test]
    fn an_empty_table_over_a_command_leaves_it_without_a_warning() {
        let all = panel();
        for key in ['d', 'T', 'Y', 'A', ':', 'y', 'a', 'm'] {
            let (l, w) = build_table(&format!("\"{key}\".q = \"none\"\n"));
            assert_eq!(l.panel, all, "{key}");
            assert!(w.is_empty(), "{key}: {w:?}");
        }
    }

    #[test]
    fn the_new_letters_and_the_other_menus_do_not_warn() {
        for src in [
            "[keys]\npreset = \"vim\"\n[keys.leader]\nV.q = \"undo\"\n",
            "[keys.leader]\nV.q = \"undo\"\n",
            "[keys.leader]\nk = \"undo\"\nu = \"none\"\nd = \"delete\"\n",
            "[keys]\npreset = \"vim\"\n[keys.leader_docker.e]\nq = \"f2\"\n",
            "[keys.leader_docker.e]\nq = \"f2\"\n",
        ] {
            let (_, w) = build_both(src);
            assert!(w.is_empty(), "{src}: {w:?}");
        }
    }

    #[test]
    fn the_default_panel_menu_has_the_planned_groups_and_commands() {
        let l = Leader::default();
        assert_eq!(
            cmd_at(&l, Context::Panel, "A"),
            Some(Cmd::Action(Action::Aliases))
        );
        assert_eq!(
            cmd_at(&l, Context::Panel, "m"),
            Some(Cmd::Action(Action::Move))
        );
        assert_eq!(
            cmd_at(&l, Context::Panel, "/"),
            Some(Cmd::Action(Action::FindFiles))
        );
        assert_eq!(
            cmd_at(&l, Context::Panel, "T"),
            Some(Cmd::Action(Action::TrashView))
        );
        assert_eq!(
            cmd_at(&l, Context::Panel, "sn"),
            Some(Cmd::Sort(SortKey::Name))
        );
        assert_eq!(
            cmd_at(&l, Context::Panel, "ss"),
            Some(Cmd::Sort(SortKey::Size))
        );
        assert_eq!(
            cmd_at(&l, Context::Panel, "sd"),
            Some(Cmd::Sort(SortKey::Time))
        );
        assert_eq!(
            cmd_at(&l, Context::Panel, "se"),
            Some(Cmd::Sort(SortKey::Ext))
        );
        assert_eq!(cmd_at(&l, Context::Panel, "sr"), Some(Cmd::SortReverse));
        assert_eq!(
            cmd_at(&l, Context::Panel, "zt"),
            Some(Cmd::Action(Action::ThirdColumn)),
            "the info column toggle is in the view group"
        );
        assert_eq!(
            cmd_at(&l, Context::Panel, "Va"),
            Some(Cmd::Action(Action::SelectAll))
        );
        assert_eq!(
            cmd_at(&l, Context::Panel, "V+"),
            Some(Cmd::Action(Action::SelectPattern))
        );
        assert_eq!(
            cmd_at(&l, Context::Panel, "V-"),
            Some(Cmd::Action(Action::UnselectPattern))
        );
        assert_eq!(
            cmd_at(&l, Context::Panel, "V*"),
            Some(Cmd::Action(Action::InvertSelect))
        );
        assert_eq!(
            cmd_at(&l, Context::Panel, "zq"),
            Some(Cmd::Action(Action::QuickView))
        );
        assert_eq!(
            cmd_at(&l, Context::Panel, "zc"),
            Some(Cmd::Action(Action::CycleColumns))
        );
        assert_eq!(
            cmd_at(&l, Context::Panel, "zh"),
            Some(Cmd::Action(Action::ToggleHidden))
        );
        assert_eq!(
            cmd_at(&l, Context::Panel, "zm"),
            Some(Cmd::Action(Action::ToggleMode))
        );
        assert_eq!(
            cmd_at(&l, Context::Panel, "xm"),
            Some(Cmd::Action(Action::Monitor))
        );
        assert_eq!(
            cmd_at(&l, Context::Panel, "xd"),
            Some(Cmd::Action(Action::DiskUsage))
        );
        assert_eq!(
            cmd_at(&l, Context::Panel, "xb"),
            Some(Cmd::Action(Action::SystemMonitor))
        );
        assert_eq!(
            cmd_at(&l, Context::Panel, "xl"),
            Some(Cmd::Action(Action::FollowLog))
        );
        assert_eq!(
            cmd_at(&l, Context::Panel, "xc"),
            Some(Cmd::Action(Action::CompareFiles))
        );
        assert_eq!(
            cmd_at(&l, Context::Panel, "xs"),
            Some(Cmd::Action(Action::Checksum))
        );
        assert_eq!(
            cmd_at(&l, Context::Panel, "xp"),
            Some(Cmd::Action(Action::Pack))
        );
        assert_eq!(
            cmd_at(&l, Context::Panel, "gg"),
            Some(Cmd::Action(Action::GoToPath))
        );
        assert_eq!(
            cmd_at(&l, Context::Panel, "gh"),
            Some(Cmd::Action(Action::GoHome))
        );
        assert_eq!(
            cmd_at(&l, Context::Panel, "gr"),
            Some(Cmd::Action(Action::History))
        );
        assert_eq!(
            cmd_at(&l, Context::Panel, "gf"),
            Some(Cmd::Action(Action::Favorites))
        );
        assert_eq!(
            cmd_at(&l, Context::Panel, "gt"),
            Some(Cmd::Action(Action::Tree))
        );
        assert_eq!(
            cmd_at(&l, Context::Panel, "g1"),
            Some(Cmd::Action(Action::Hotlist1))
        );
        assert_eq!(
            cmd_at(&l, Context::Panel, "Rl"),
            Some(Cmd::Action(Action::ConnectLeft))
        );
        assert_eq!(
            cmd_at(&l, Context::Panel, "Rr"),
            Some(Cmd::Action(Action::ConnectRight))
        );
    }

    #[test]
    fn the_path_to_a_command_goes_through_submenus_and_prefers_the_nearest() {
        let l = Leader::default();
        let jobs = Cmd::Action(Action::JobList);
        assert_eq!(l.panel.path_to(jobs), Some(vec!['w']));
        assert_eq!(l.trash.path_to(jobs), Some(vec!['j']));
        assert_eq!(l.viewer.path_to(jobs), None);
        // in a submenu: `s` sorts, `r` reverses
        assert_eq!(l.panel.path_to(Cmd::SortReverse), Some(vec!['s', 'r']));
    }

    #[test]
    fn menu_for_picks_the_context_and_other_contexts_have_none() {
        let l = Leader::default();
        assert_eq!(l.menu_for(Context::Panel), Some(&l.panel));
        assert_eq!(l.menu_for(Context::Trash), Some(&l.trash));
        assert_eq!(l.menu_for(Context::Viewer), Some(&l.viewer));
        assert_eq!(l.menu_for(Context::Tree), None);
        assert_eq!(l.menu_for(Context::Dialog), None);
    }

    #[test]
    fn the_trash_menu_selects_old_items_and_changes_the_order() {
        let l = Leader::default();
        assert_eq!(
            cmd_at(&l, Context::Trash, "+"),
            Some(Cmd::Action(Action::SelectOlder))
        );
        assert_eq!(
            cmd_at(&l, Context::Trash, "o"),
            Some(Cmd::Action(Action::Sort))
        );
    }

    #[test]
    fn trash_and_viewer_have_their_own_small_menus() {
        let l = Leader::default();
        assert_eq!(
            cmd_at(&l, Context::Trash, "r"),
            Some(Cmd::Action(Action::Copy))
        );
        assert_eq!(
            cmd_at(&l, Context::Trash, "e"),
            Some(Cmd::Action(Action::EmptyTrash))
        );
        assert_eq!(
            cmd_at(&l, Context::Viewer, "/"),
            Some(Cmd::Action(Action::Search))
        );
        assert_eq!(
            cmd_at(&l, Context::Viewer, "e"),
            Some(Cmd::Action(Action::Edit))
        );
    }

    #[test]
    fn rows_show_key_and_label_and_mark_groups() {
        let rows = panel().rows();
        let m = rows.iter().find(|(k, _)| k == "T").unwrap();
        assert_eq!(
            m.1,
            t("휴지통", "Trash"),
            "a short name, not the long label"
        );
        let s = rows.iter().find(|(k, _)| k == "s").unwrap();
        assert!(s.1.ends_with('▸'), "{s:?}");
    }

    // ---- config ----

    #[test]
    fn no_config_gives_the_defaults() {
        let (l, w) = build(&KeysConfig::default());
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(l, Leader::default());
    }

    #[test]
    fn config_overrides_adds_and_removes_entries() {
        let c = cfg("[keys.leader]\nf = \"disk_usage\"\nk = \"checksum\"\nn = \"none\"\n");
        let (l, w) = build(&c);
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(
            cmd_at(&l, Context::Panel, "f"),
            Some(Cmd::Action(Action::DiskUsage))
        );
        assert_eq!(
            cmd_at(&l, Context::Panel, "k"),
            Some(Cmd::Action(Action::Checksum))
        );
        assert_eq!(l.panel.get('n'), None, "removed");
        assert_eq!(
            cmd_at(&l, Context::Panel, "sn"),
            Some(Cmd::Sort(SortKey::Name))
        );
    }

    #[test]
    fn config_reaches_into_groups_with_dotted_keys_and_tables() {
        let c = cfg("[keys.leader]\ns.n = \"sort_size\"\n[keys.leader.x]\nz = \"pack\"\n");
        let (l, w) = build(&c);
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(
            cmd_at(&l, Context::Panel, "sn"),
            Some(Cmd::Sort(SortKey::Size))
        );
        assert_eq!(
            cmd_at(&l, Context::Panel, "xz"),
            Some(Cmd::Action(Action::Pack))
        );
        assert_eq!(
            cmd_at(&l, Context::Panel, "xm"),
            Some(Cmd::Action(Action::Monitor)),
            "kept"
        );
    }

    #[test]
    fn config_makes_a_new_group_with_a_title() {
        let c = cfg("[keys.leader.q]\ntitle = \"내 것\"\na = \"undo\"\n");
        let (l, w) = build(&c);
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(
            cmd_at(&l, Context::Panel, "qa"),
            Some(Cmd::Action(Action::Undo))
        );
        let q = l.panel.get('q').unwrap();
        assert_eq!(q.label, Label::Raw("내 것".into()));
        let Node::Group(g) = &q.node else { panic!() };
        assert_eq!(g.items.len(), 1, "title is not an entry");
    }

    #[test]
    fn the_readme_example_builds_without_warnings() {
        let c = cfg(
            "[keys]\nleader_key = \"\\\\\"\n[keys.leader]\nf = \"disk_usage\"\nk = \"checksum\"\nn = \"none\"\ns.n = \"sort_size\"\ns.title = \"정렬 방식\"\n[keys.leader.q]\ntitle = \"내 것\"\na = \"undo\"\n[keys.leader_trash]\nz = \"quick_view\"\n",
        );
        let (l, w) = build(&c);
        assert!(w.is_empty(), "{w:?}");
        let s = l.panel.get('s').unwrap();
        assert_eq!(s.label, Label::Raw("정렬 방식".into()));
        assert_eq!(
            cmd_at(&l, Context::Panel, "sn"),
            Some(Cmd::Sort(SortKey::Size))
        );
        assert_eq!(
            cmd_at(&l, Context::Panel, "ss"),
            Some(Cmd::Sort(SortKey::Size))
        );
    }

    #[test]
    fn removing_the_last_entry_of_a_group_removes_the_group() {
        let c = cfg("[keys.leader.R]\nl = \"none\"\nr = \"none\"\nx = \"none\"\n");
        let (l, _) = build(&c);
        assert_eq!(l.panel.get('R'), None);
    }

    #[test]
    fn trash_and_viewer_menus_are_set_in_their_own_tables() {
        let c =
            cfg("[keys.leader_trash]\nz = \"quick_view\"\n[keys.leader_viewer]\nz = \"help\"\n");
        let (l, w) = build(&c);
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(
            cmd_at(&l, Context::Trash, "z"),
            Some(Cmd::Action(Action::QuickView))
        );
        assert_eq!(
            cmd_at(&l, Context::Viewer, "z"),
            Some(Cmd::Action(Action::Help))
        );
        assert_eq!(cmd_at(&l, Context::Panel, "z"), None);
    }

    #[test]
    fn bad_entries_warn_and_are_ignored() {
        let c = cfg(
            "[keys.leader]\nm = \"no_such_action\"\nab = \"undo\"\nq = 5\n\"\\\\\" = \"undo\"\n",
        );
        let (l, w) = build(&c);
        assert_eq!(w.len(), 4, "{w:?}");
        assert!(w.iter().all(|s| s.contains("keys.leader")), "{w:?}");
        assert_eq!(
            cmd_at(&l, Context::Panel, "m"),
            Some(Cmd::Action(Action::Move)),
            "kept"
        );
        assert_eq!(l.panel.get('q'), None);
        assert_eq!(l.panel.get('\\'), None);
    }

    #[test]
    fn the_leader_key_can_be_changed_or_turned_off() {
        let (l, w) = build(&cfg("[keys]\nleader_key = \",\"\n"));
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(l.keys, vec![',']);
        let (l, _) = build(&cfg("[keys]\nleader_key = [\"\\\\\"]\n"));
        assert_eq!(l.keys, vec!['\\', '₩'], "the won sign comes along");
        for off in [
            "leader_key = []",
            "leader_key = \"none\"",
            "leader_key = \"\"",
        ] {
            let (l, w) = build(&cfg(&format!("[keys]\n{off}\n")));
            assert!(w.is_empty(), "{off}: {w:?}");
            assert!(!l.enabled(), "{off}");
        }
        let (l, w) = build(&cfg("[keys]\nleader_key = \"ab\"\n"));
        assert_eq!(w.len(), 1, "{w:?}");
        assert_eq!(l.keys, DEFAULT_KEYS.to_vec(), "default stays");
    }

    #[test]
    fn a_plain_value_under_leader_is_not_the_key_and_warns() {
        for v in ["\";\"", "[]", "[\";\"]"] {
            let (l, w) = build(&cfg(&format!("[keys]\nleader = {v}\n")));
            assert_eq!(w.len(), 1, "{v}: {w:?}");
            assert!(w[0].contains("leader_key"), "{w:?}");
            assert_eq!(l, Leader::default(), "{v}: nothing changes");
        }
    }

    #[test]
    fn a_leader_key_that_is_a_top_level_menu_key_warns() {
        let (l, w) = build(&cfg("[keys]\nleader_key = \"e\"\n"));
        assert_eq!(l.keys, vec!['e']);
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].contains("leader_key") && w[0].contains('e'), "{w:?}");
        // a key no menu uses is fine
        let (_, w) = build(&cfg("[keys]\nleader_key = \",\"\n"));
        assert!(w.is_empty(), "{w:?}");
        // the trash and viewer menus count too
        let (_, w) = build(&cfg("[keys]\nleader_key = \"x\"\n"));
        assert_eq!(w.len(), 1, "{w:?}");
    }

    #[test]
    fn a_leader_key_the_keymap_binds_warns() {
        let (_, w) = build_both("[keys]\nleader_key = \",\"\n[keys.bind]\nhelp = [\",\"]\n");
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(
            w[0].contains("leader_key") && w[0].contains("keys.bind"),
            "{w:?}"
        );
        let (_, w) = build_both("[keys]\nleader_key = \",\"\n[keys.viewer]\nhelp = [\",\"]\n");
        assert_eq!(w.len(), 1, "{w:?}");
        let (_, w) = build_both("[keys]\nleader_key = \",\"\n[keys.trash]\nquick_view = [\",\"]\n");
        assert_eq!(w.len(), 1, "{w:?}");
        // the default keys are free in all three
        let (_, w) = build_both("[keys]\n");
        assert!(w.is_empty(), "{w:?}");
    }

    #[test]
    fn a_command_that_does_not_work_in_the_menu_warns_and_is_ignored() {
        let c = cfg("[keys.leader_trash]\nz = \"sort_name\"\ny = \"monitor\"\n\
             [keys.leader_viewer]\nz = \"sort_size\"\ny = \"copy\"\nx = \"help\"\n\
             [keys.leader]\nk = \"sort_name\"\n");
        let (l, w) = build(&c);
        assert_eq!(w.len(), 4, "{w:?}");
        assert!(w.iter().all(|s| s.contains("keys.leader_")), "{w:?}");
        assert_eq!(l.trash.get('z'), None);
        assert_eq!(l.trash.get('y'), None);
        assert_eq!(l.viewer.get('z'), None);
        assert_eq!(l.viewer.get('y'), None);
        assert_eq!(
            cmd_at(&l, Context::Viewer, "x"),
            Some(Cmd::Action(Action::Help))
        );
        assert_eq!(
            cmd_at(&l, Context::Panel, "k"),
            Some(Cmd::Sort(SortKey::Name))
        );
    }

    #[test]
    fn a_letter_of_the_git_pane_can_be_put_in_its_menu_only() {
        for c in ['g', 'h', 'b', 's'] {
            let name = Cmd::Letter(c).name();
            assert_eq!(Cmd::from_name(&name), Some(Cmd::Letter(c)));
        }
        for bad in ["key_", "key_hh", "key"] {
            assert_eq!(Cmd::from_name(bad), None, "{bad}");
        }
        let (l, w) = build(&cfg("[keys.leader_git]\ny = \"key_h\"\nz = \"key_q\"\n\
             [keys.leader]\ny = \"key_h\"\n[keys.leader_viewer]\nz = \"key_h\"\n"));
        assert_eq!(cmd_at(&l, Context::Git, "y"), Some(Cmd::Letter('h')));
        assert_eq!(cmd_at(&l, Context::Git, "z"), None);
        assert_eq!(l.viewer.get('z'), None);
        assert_eq!(w.len(), 3, "{w:?}");
    }

    #[test]
    fn every_default_entry_fits_its_menu() {
        for (ctx, _) in MENUS {
            let g = Leader::default_menu(ctx).unwrap();
            walk(&g, &mut |_, it| {
                if let Node::Cmd(c) = &it.node {
                    assert!(c.fits(ctx), "{ctx:?} {c:?}");
                }
            });
        }
    }

    #[test]
    fn an_entry_on_the_leader_key_warns() {
        let (_, w) = build(&cfg(
            "[keys]\nleader_key = \",\"\n[keys.leader]\n\",\" = \"undo\"\n",
        ));
        assert_eq!(w.len(), 1, "{w:?}");
    }

    // ---- navigation ----

    fn press(nav: &mut Nav, root: &Group, k: NavKey) -> Step {
        nav.press(root, &DEFAULT_KEYS, k)
    }

    #[test]
    fn a_command_key_runs_it() {
        let root = panel();
        let mut nav = Nav::default();
        assert_eq!(
            press(&mut nav, &root, NavKey::Char('m')),
            Step::Run(Cmd::Action(Action::Move))
        );
    }

    #[test]
    fn a_group_key_enters_it_and_backspace_goes_back() {
        let root = panel();
        let mut nav = Nav::default();
        assert_eq!(press(&mut nav, &root, NavKey::Char('s')), Step::Stay);
        assert_eq!(nav.path, vec!['s']);
        assert!(nav.group(&root).get('n').is_some());
        assert_eq!(press(&mut nav, &root, NavKey::Backspace), Step::Stay);
        assert!(nav.path.is_empty());
        assert_eq!(
            press(&mut nav, &root, NavKey::Backspace),
            Step::Close,
            "top: closes"
        );
        assert_eq!(press(&mut nav, &root, NavKey::Char('s')), Step::Stay);
        assert_eq!(
            press(&mut nav, &root, NavKey::Char('n')),
            Step::Run(Cmd::Sort(SortKey::Name))
        );
    }

    #[test]
    fn the_leader_keys_close_from_any_level() {
        let root = panel();
        for k in [NavKey::Char('\\'), NavKey::Char('₩')] {
            for enter in ["", "s"] {
                let mut nav = Nav::default();
                for c in enter.chars() {
                    press(&mut nav, &root, NavKey::Char(c));
                }
                assert_eq!(press(&mut nav, &root, k), Step::Close, "{k:?} {enter}");
            }
        }
    }

    #[test]
    fn left_esc_and_backspace_go_back_from_a_submenu() {
        let root = panel();
        for k in [NavKey::Left, NavKey::Esc, NavKey::Backspace] {
            let mut nav = Nav::default();
            press(&mut nav, &root, NavKey::Char('s'));
            assert_eq!(press(&mut nav, &root, k), Step::Stay, "{k:?}");
            assert!(nav.path.is_empty(), "{k:?}");
        }
    }

    #[test]
    fn a_nested_submenu_goes_back_one_level_at_a_time() {
        let root = root(vec![group(
            'a',
            "가",
            "A",
            vec![group('b', "나", "B", vec![act('m', Action::Monitor)])],
        )]);
        let mut nav = Nav::default();
        press(&mut nav, &root, NavKey::Char('a'));
        press(&mut nav, &root, NavKey::Char('b'));
        assert_eq!(press(&mut nav, &root, NavKey::Left), Step::Stay);
        assert_eq!(nav.path, vec!['a']);
        assert_eq!(press(&mut nav, &root, NavKey::Esc), Step::Stay);
        assert!(nav.path.is_empty());
        assert_eq!(press(&mut nav, &root, NavKey::Esc), Step::Close);
    }

    #[test]
    fn esc_closes_at_the_top_and_the_left_arrow_does_nothing_there() {
        let root = panel();
        let mut nav = Nav::default();
        assert_eq!(press(&mut nav, &root, NavKey::Esc), Step::Close);
        assert_eq!(press(&mut nav, &root, NavKey::Left), Step::Stay);
        assert!(nav.path.is_empty());
    }

    // ---- the arrows ----

    const SIZES: [(u16, u16); 4] = [(120, 40), (80, 24), (60, 18), (40, 15)];

    fn on(w: u16, h: u16) -> Nav {
        Nav {
            screen: (w, h),
            ..Nav::default()
        }
    }

    fn shown(nav: &Nav, root: &Group) -> Vec<(char, Rect)> {
        cells(nav, root, '\\', Rect::new(0, 0, nav.screen.0, nav.screen.1))
    }

    /// Every menu and submenu of the defaults.
    fn every_group(f: &mut dyn FnMut(Context, &Group, Vec<char>)) {
        for leader in [Leader::default()] {
            for (ctx, _) in MENUS {
                let root = leader.menu_for(ctx).unwrap();
                f(ctx, root, Vec::new());
                for it in &root.items {
                    if matches!(it.node, Node::Group(_)) {
                        f(ctx, root, vec![it.key]);
                    }
                }
            }
        }
    }

    #[test]
    fn every_drawn_entry_is_reached_from_every_other_with_the_arrows() {
        for (w, h) in SIZES {
            every_group(&mut |ctx, root, path| {
                let nav = Nav {
                    path: path.clone(),
                    ..on(w, h)
                };
                let cells = shown(&nav, root);
                assert!(!cells.is_empty(), "{w}x{h} {ctx:?} {path:?}");
                for &(from, _) in &cells {
                    let mut seen = HashSet::from([from]);
                    let mut todo = vec![from];
                    while let Some(c) = todo.pop() {
                        for d in [Dir::Up, Dir::Down, Dir::Left, Dir::Right] {
                            if let Some(n) = neighbour(&cells, c, d)
                                && seen.insert(n)
                            {
                                todo.push(n);
                            }
                        }
                    }
                    assert_eq!(seen.len(), cells.len(), "{w}x{h} {ctx:?} {path:?} {from}");
                }
            });
        }
    }

    #[test]
    fn a_table_that_fits_shows_every_entry_once_in_reading_order() {
        every_group(&mut |ctx, root, path| {
            let nav = Nav {
                path: path.clone(),
                ..on(120, 40)
            };
            let cells = shown(&nav, root);
            let keys: HashSet<char> = cells.iter().map(|c| c.0).collect();
            assert_eq!(cells.len(), nav.group(root).items.len(), "{ctx:?} {path:?}");
            assert_eq!(keys.len(), cells.len());
            assert!(
                cells
                    .windows(2)
                    .all(|p| (p[0].1.y, p[0].1.x) < (p[1].1.y, p[1].1.x))
            );
        });
    }

    fn at(x: u16, y: u16) -> Rect {
        Rect::new(x, y, 8, 1)
    }

    #[test]
    fn neighbours_are_in_the_same_row_or_the_nearest_in_the_next() {
        // a b c
        // d e
        //
        // f
        let cells = [
            ('a', at(0, 0)),
            ('b', at(10, 0)),
            ('c', at(20, 0)),
            ('d', at(0, 1)),
            ('e', at(10, 1)),
            ('f', at(0, 3)),
        ];
        let n = |c, d| neighbour(&cells, c, d);
        assert_eq!(n('a', Dir::Right), Some('b'));
        assert_eq!(n('c', Dir::Right), None);
        assert_eq!(n('c', Dir::Left), Some('b'));
        assert_eq!(n('a', Dir::Left), None);
        assert_eq!(n('c', Dir::Down), Some('e'), "the closest of a short row");
        assert_eq!(n('e', Dir::Down), Some('f'), "over a band's line");
        assert_eq!(n('f', Dir::Down), None);
        assert_eq!(n('f', Dir::Up), Some('d'));
        assert_eq!(n('a', Dir::Up), None);
    }

    #[test]
    fn nothing_is_highlighted_at_first_and_enter_then_does_nothing() {
        let root = panel();
        let mut nav = on(80, 24);
        assert_eq!(nav.at, None);
        assert_eq!(press(&mut nav, &root, NavKey::Enter), Step::Stay);
        assert_eq!((nav.at, nav.path.len()), (None, 0));
    }

    #[test]
    fn the_first_arrow_highlights_the_top_left_entry() {
        let root = panel();
        for k in [NavKey::Up, NavKey::Down, NavKey::Left, NavKey::Right] {
            let mut nav = on(80, 24);
            assert_eq!(press(&mut nav, &root, k), Step::Stay);
            assert_eq!(nav.at, Some('1'), "{k:?}");
        }
    }

    #[test]
    fn home_and_end_go_to_the_first_and_last_entry() {
        let root = panel();
        let mut nav = on(80, 24);
        press(&mut nav, &root, NavKey::End);
        assert_eq!(nav.at, Some(shown(&nav, &root).last().unwrap().0));
        press(&mut nav, &root, NavKey::Home);
        assert_eq!(nav.at, Some('1'));
    }

    #[test]
    fn enter_runs_the_highlighted_command() {
        let root = panel();
        let mut nav = on(80, 24);
        press(&mut nav, &root, NavKey::Down);
        press(&mut nav, &root, NavKey::Right);
        assert_eq!(
            press(&mut nav, &root, NavKey::Enter),
            Step::Run(Cmd::Action(Action::Rename))
        );
    }

    #[test]
    fn enter_and_right_open_a_submenu_with_its_first_entry_highlighted() {
        let root = panel();
        for k in [NavKey::Enter, NavKey::Right] {
            let mut nav = on(80, 24);
            // the last entry: a submenu with nothing to its right
            press(&mut nav, &root, NavKey::End);
            assert_eq!(nav.at, Some('R'), "{k:?}");
            assert_eq!(press(&mut nav, &root, k), Step::Stay);
            assert_eq!((nav.path.as_slice(), nav.at), (&['R'][..], Some('l')));
        }
    }

    #[test]
    fn right_moves_before_it_opens_a_submenu() {
        let root = panel();
        let mut nav = on(80, 24);
        nav.at = Some('s');
        press(&mut nav, &root, NavKey::Right);
        assert_eq!((nav.path.len(), nav.at), (0, Some('V')));
    }

    #[test]
    fn a_submenu_opened_by_its_letter_has_no_highlight() {
        let root = panel();
        let mut nav = on(80, 24);
        press(&mut nav, &root, NavKey::Down);
        press(&mut nav, &root, NavKey::Char('s'));
        assert_eq!(nav.at, None);
        assert_eq!(press(&mut nav, &root, NavKey::Enter), Step::Stay);
        press(&mut nav, &root, NavKey::Left);
        assert_eq!((nav.path.len(), nav.at), (0, None));
    }

    #[test]
    fn going_back_highlights_the_submenu_left_when_the_arrows_were_used() {
        let root = panel();
        for k in [NavKey::Left, NavKey::Esc, NavKey::Backspace] {
            let mut nav = on(80, 24);
            nav.at = Some('s');
            press(&mut nav, &root, NavKey::Enter);
            assert_eq!(press(&mut nav, &root, k), Step::Stay, "{k:?}");
            assert_eq!((nav.path.len(), nav.at), (0, Some('s')), "{k:?}");
        }
    }

    #[test]
    fn left_in_a_submenu_moves_left_before_it_goes_back() {
        let root = panel();
        let mut nav = on(80, 24);
        press(&mut nav, &root, NavKey::Char('s'));
        press(&mut nav, &root, NavKey::Down);
        press(&mut nav, &root, NavKey::Right);
        assert_eq!(nav.at, Some('s'), "the second entry of Sort");
        press(&mut nav, &root, NavKey::Left);
        assert_eq!((nav.path.len(), nav.at), (1, Some('n')));
        press(&mut nav, &root, NavKey::Left);
        assert_eq!((nav.path.len(), nav.at), (0, Some('s')));
    }

    #[test]
    fn left_at_the_top_never_closes() {
        let root = panel();
        let mut nav = on(80, 24);
        for _ in 0..3 {
            assert_eq!(press(&mut nav, &root, NavKey::Left), Step::Stay);
        }
        assert_eq!(nav.at, Some('1'));
    }

    #[test]
    fn the_highlight_is_the_same_entry_after_the_size_changes() {
        let root = panel();
        let mut nav = on(120, 40);
        nav.at = Some('m');
        nav.screen = (80, 24);
        assert_eq!(
            press(&mut nav, &root, NavKey::Enter),
            Step::Run(Cmd::Action(Action::Move))
        );
    }

    #[test]
    fn an_entry_that_is_not_drawn_is_not_run() {
        let root = panel();
        let mut nav = on(40, 8);
        let drawn: HashSet<char> = shown(&nav, &root).iter().map(|c| c.0).collect();
        let hidden = root.items.iter().find(|i| !drawn.contains(&i.key)).unwrap();
        nav.at = Some(hidden.key);
        assert_eq!(press(&mut nav, &root, NavKey::Enter), Step::Stay);
        press(&mut nav, &root, NavKey::Down);
        assert!(drawn.contains(&nav.at.unwrap()));
    }

    /// The screen with the menu on it.
    fn buffer(nav: &Nav, root: &Group, theme: &crate::theme::Theme) -> ratatui::buffer::Buffer {
        let (w, h) = nav.screen;
        let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        t.draw(|f| render(f, nav, root, '\\', theme, &|_| None))
            .unwrap();
        t.backend().buffer().clone()
    }

    #[test]
    fn exactly_the_highlighted_entry_has_the_cursor_style() {
        use ratatui::style::Modifier;
        for name in crate::theme::builtin_names() {
            let theme = crate::theme::builtin(name).unwrap();
            for (w, h) in SIZES {
                let root = panel();
                let mut nav = on(w, h);
                let plain = buffer(&nav, &root, &theme);
                assert!(
                    plain
                        .content
                        .iter()
                        .all(|c| !c.modifier.contains(Modifier::UNDERLINED)),
                    "{name}"
                );
                for (key, rect) in shown(&nav, &root) {
                    nav.at = Some(key);
                    let buf = buffer(&nav, &root, &theme);
                    let mut text = String::new();
                    for y in 0..h {
                        let mut x = 0;
                        while x < w {
                            let cell = &buf[(x, y)];
                            let inside = rect.contains((x, y).into());
                            assert_eq!(
                                cell.modifier.contains(Modifier::UNDERLINED),
                                inside,
                                "{name} {w}x{h} {key} at {x},{y}"
                            );
                            if inside {
                                assert_eq!(cell.bg, theme.cursor_bg, "{name}");
                                assert_eq!(cell.fg, theme.cursor_fg, "{name}");
                                text.push_str(cell.symbol());
                            } else {
                                assert_eq!(*cell, plain[(x, y)], "{name} {key}");
                            }
                            // the cell behind a wide character is not sent
                            x += u16::try_from(cell.symbol().width().max(1)).unwrap();
                        }
                    }
                    let item = root.get(key).unwrap();
                    let start: String = item.text().chars().take(1).collect();
                    assert!(
                        text.trim_start().starts_with(key) && text.contains(&start),
                        "{w}x{h} {key}: '{text}'"
                    );
                }
            }
        }
    }

    #[test]
    fn an_unknown_key_closes_with_a_note() {
        let root = panel();
        for k in [NavKey::Char('&'), NavKey::Other, NavKey::Char('가')] {
            let mut nav = Nav::default();
            assert_eq!(press(&mut nav, &root, k), Step::Unknown, "{k:?}");
        }
        let mut nav = Nav::default();
        press(&mut nav, &root, NavKey::Char('s'));
        assert_eq!(
            press(&mut nav, &root, NavKey::Char('m')),
            Step::Unknown,
            "not in the group"
        );
    }

    #[test]
    fn the_title_is_the_path() {
        let root = panel();
        let mut nav = Nav::default();
        assert_eq!(nav.title(&root, '\\'), "\\ 메뉴");
        press(&mut nav, &root, NavKey::Char('s'));
        assert_eq!(nav.title(&root, '\\'), "\\ s 정렬");
    }

    // ---- help ----

    #[test]
    fn help_lists_the_menu_and_is_empty_when_off() {
        let sections = help_sections(&Leader::default(), Context::Panel, &|_| false);
        let text = crate::help_table::to_lines(&sections).join("\n");
        assert!(text.contains("\u{2191}\u{2193}\u{2190}\u{2192}"), "{text}");
        assert!(text.contains("\\ m"), "{text}");
        assert!(text.contains("\\ s n"), "{text}");
        let (off, _) = build(&cfg("[keys]\nleader_key = []\n"));
        assert!(help_sections(&off, Context::Panel, &|_| false).is_empty());
        assert!(help_other_sections(&off, &|_, _| false).is_empty());
    }

    // ---- the popup ----

    fn draw(w: u16, h: u16, nav: &Nav, root: &Group) -> Vec<String> {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        use unicode_width::UnicodeWidthStr;
        let theme = crate::theme::builtin("mdir").unwrap();
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| render(f, nav, root, '\\', &theme, &|_| None))
            .unwrap();
        let buf = t.backend().buffer().clone();
        (0..h)
            .map(|y| {
                let mut row = String::new();
                let mut x = 0;
                while x < w {
                    let sym = buf[(x, y)].symbol();
                    row.push_str(sym);
                    x += u16::try_from(sym.width().max(1)).unwrap();
                }
                row.trim_end().to_string()
            })
            .collect()
    }

    #[test]
    fn the_top_level_popup_snapshot() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let rows = draw(80, 24, &Nav::default(), &panel());
            let text = squeeze(&rows.join("\n"));
            assert!(text.contains("\\ Menu"), "{text}");
            assert!(text.contains("m Move"), "{text}");
            assert!(text.contains("/ Find"), "{text}");
            assert!(text.contains("s Sort \u{25b8}"), "{text}");
            assert!(text.contains("Esc"), "{text}");
            // in the middle: the last row (the key bar) stays free
            assert_eq!(rows[23], "");
            let top = rows.iter().position(|r| r.contains('\u{250c}')).unwrap();
            let bottom = rows.iter().position(|r| r.contains('\u{2514}')).unwrap();
            assert!(top.abs_diff(22 - bottom) <= 1, "{text}");
        });
    }

    #[test]
    fn a_screen_too_low_for_the_table_keeps_the_compact_list_at_the_bottom() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let rows = draw(80, 14, &Nav::default(), &panel());
            let text = rows.join("\n");
            assert!(text.contains("m Move"), "one blank: {text}");
            assert!(!text.contains('\u{253c}'), "no table: {text}");
            assert_eq!(rows[13], "");
            assert!(rows[12].contains('\u{2514}'), "{text}");
        });
    }

    #[test]
    fn the_group_popup_snapshot_shows_the_path_and_its_entries() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let root = panel();
            let mut nav = Nav::default();
            nav.press(&root, &DEFAULT_KEYS, NavKey::Char('s'));
            let text = squeeze(&draw(80, 14, &nav, &root).join("\n"));
            assert!(text.contains("\\ s Sort"), "{text}");
            assert!(text.contains("n Name"), "{text}");
            assert!(text.contains("r Reverse"), "{text}");
            assert!(!text.contains("Monitor"), "only the group: {text}");
            assert!(text.contains("Esc up \u{b7} \\ closes"), "{text}");
            assert!(text.contains('\u{2534}'), "the same table: {text}");
        });
    }

    #[test]
    fn the_hint_names_the_way_back_and_the_users_leader_key() {
        use crate::i18n::{Lang, with_lang};
        let root = panel();
        let mut nav = Nav::default();
        nav.press(&root, &[','], NavKey::Char('s'));
        for (lang, top, sub) in [
            (
                Lang::Ko,
                "키/↑↓←→ Enter 실행 · Esc 닫기",
                "↑↓←→ Enter · Esc 이전 · , 닫기",
            ),
            (
                Lang::En,
                "key or ↑↓←→ Enter · Esc closes",
                "↑↓←→ Enter · Esc up · , closes",
            ),
        ] {
            with_lang(lang, || {
                let theme = crate::theme::builtin("mdir").unwrap();
                for (nav, want) in [(&Nav::default(), top), (&nav, sub)] {
                    let mut term =
                        ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
                    term.draw(|f| render(f, nav, &root, ',', &theme, &|_| None))
                        .unwrap();
                    let buf = term.backend().buffer().clone();
                    let mut text = String::new();
                    for y in 0..24 {
                        let mut x = 0;
                        while x < 80 {
                            let sym = buf[(x, y)].symbol();
                            text.push_str(sym);
                            x += u16::try_from(sym.width().max(1)).unwrap();
                        }
                        text.push('\n');
                    }
                    assert!(text.contains(want), "{want}\n{text}");
                }
            });
        }
    }

    #[test]
    fn the_whole_hint_fits_every_submenu_at_80x24_and_60x18() {
        use crate::i18n::{Lang, with_lang};
        let l = Leader::default();
        for (lang, want) in [
            (Lang::Ko, "↑↓←→ Enter · Esc 이전 · \\ 닫기"),
            (Lang::En, "↑↓←→ Enter · Esc up · \\ closes"),
        ] {
            with_lang(lang, || {
                for (w, h) in [(80, 24), (60, 18), (80, 14), (40, 24), (40, 15)] {
                    for (ctx, _) in MENUS {
                        let root = l.menu_for(ctx).unwrap();
                        for it in &root.items {
                            if let Node::Group(_) = it.node {
                                let text = screen(&l, ctx, &it.key.to_string(), w, h);
                                assert!(text.contains(want), "{w}x{h} {ctx:?}\n{text}");
                            }
                        }
                    }
                }
            });
        }
    }

    #[test]
    fn the_top_hint_fits_at_80x24_60x18_and_40_columns() {
        use crate::i18n::{Lang, with_lang};
        let l = Leader::default();
        for (lang, want) in [
            (Lang::Ko, "키/↑↓←→ Enter 실행 · Esc 닫기"),
            (Lang::En, "key or ↑↓←→ Enter · Esc closes"),
        ] {
            with_lang(lang, || {
                for (w, h) in [(80, 24), (60, 18), (40, 24), (40, 15)] {
                    for (ctx, _) in MENUS {
                        let text = screen(&l, ctx, "", w, h);
                        assert!(text.contains(want), "{w}x{h} {ctx:?}\n{text}");
                    }
                }
            });
        }
    }

    /// Lines of the box, borders and rows alike.
    fn box_lines(text: &str) -> usize {
        let edge = ['\u{2502}', '\u{250c}', '\u{251c}', '\u{2514}'];
        text.lines()
            .filter(|s| s.trim_start().starts_with(edge))
            .count()
    }

    #[test]
    fn the_main_menu_is_a_table_with_bands() {
        use crate::i18n::{Lang, with_lang};
        let l = Leader::default();
        with_lang(Lang::Ko, || {
            // 80x24: three columns, too many rows for lines between them
            let text = screen(&l, Context::Panel, "", 80, 24);
            let at = |s: &str| {
                text.find(s)
                    .unwrap_or_else(|| panic!("{s} missing:\n{text}"))
            };
            assert!(at("\u{251c}\u{2500} F키 ") < at("\u{251c}\u{2500} 명령 "));
            assert!(at("\u{251c}\u{2500} 명령 ") < at("\u{251c}\u{2500} 하위 메뉴 "));
            // 16 rows of entries, 3 band names, the top and the bottom
            assert_eq!(box_lines(&text), 21, "{text}");
            // 100x30: 12 rows, with a line between each two
            let text = screen(&l, Context::Panel, "", 100, 30);
            assert_eq!(box_lines(&text), 26, "{text}");
        });
        with_lang(Lang::En, || {
            let text = screen(&l, Context::Panel, "", 100, 30);
            for name in ["F keys", "Commands", "Submenus"] {
                let band = format!("\u{251c}\u{2500} {name} ");
                assert!(text.contains(&band), "{text}");
            }
        });
    }

    #[test]
    fn a_small_screen_drops_the_row_lines_then_the_table() {
        use crate::i18n::{Lang, with_lang};
        let l = Leader::default();
        with_lang(Lang::Ko, || {
            // 31 tools in two columns: the table, without row lines
            let text = screen(&l, Context::Panel, "x", 60, 19);
            assert_eq!(box_lines(&text), 16 + 2, "{text}");
            assert!(text.contains('\u{252c}'), "{text}");
            // one row less: the compact list, with every tool in it
            let text = screen(&l, Context::Panel, "x", 60, 18);
            assert!(!text.contains('\u{252c}'), "{text}");
            for name in ["m 모니터", "J 작업 저널", "D 배포 레시피", "+ 플러그인"] {
                assert!(text.contains(name), "{name}: {text}");
            }
            // the main menu is too long even so: the compact list
            let text = screen(&l, Context::Panel, "", 60, 18);
            assert!(!text.contains('\u{253c}'), "{text}");
            assert!(text.contains("m 이동"), "{text}");
        });
    }

    #[test]
    fn a_very_small_screen_does_not_panic() {
        for w in [0, 1, 2, 3, 5, 12, 20, 40] {
            for h in [0, 1, 2, 3, 5, 12, 40] {
                let _ = draw(w.max(1), h.max(1), &Nav::default(), &panel());
            }
        }
    }

    #[test]
    fn a_user_menu_with_one_entry_and_with_sixty() {
        let one = root(vec![act('m', Action::Monitor)]);
        let keys = ('a'..='z').chain('A'..='Z').chain('0'..='7');
        let sixty = root(keys.map(|k| act(k, Action::Monitor)).collect());
        assert_eq!(sixty.items.len(), 60);
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let text = squeeze(&draw(80, 24, &Nav::default(), &one).join("\n"));
            assert!(
                text.contains("m System monitor") || text.contains("m Monitor"),
                "{text}"
            );
            assert!(text.contains("key or"), "{text}");
            let text = squeeze(&draw(160, 24, &Nav::default(), &sixty).join("\n"));
            for it in &sixty.items {
                let want = format!("{} {}", it.key, it.text());
                assert!(text.contains(&want), "{want}\n{text}");
            }
            assert!(
                text.contains('\u{253c}') || text.contains('\u{252c}'),
                "{text}"
            );
        });
    }

    #[test]
    fn a_tiny_screen_draws_nothing_and_does_not_panic() {
        let _ = draw(10, 3, &Nav::default(), &panel());
    }
    // ---- F keys and Alt functions in the menu ----

    #[test]
    fn panel_digits_mirror_the_f_keys_and_the_new_letters_are_there() {
        use Action as A;
        let l = Leader::default();
        for (path, a) in [
            ("1", A::Help),
            ("2", A::Rename),
            ("3", A::View),
            ("4", A::Edit),
            ("5", A::Copy),
            ("6", A::Move),
            ("7", A::Mkdir),
            ("8", A::Delete),
            ("9", A::Menu),
            ("0", A::Quit),
            ("w", A::JobList),
            ("D", A::DeletePermanent),
            ("Q", A::QuitNoCd),
            ("go", A::ShowFolder),
            ("xf", A::CleanFolder),
            ("xo", A::Chmod),
            ("xw", A::Chown),
        ] {
            assert_eq!(
                cmd_at(&l, Context::Panel, path),
                Some(Cmd::Action(a)),
                "{path}"
            );
        }
    }

    #[test]
    fn trash_and_viewer_digits_mirror_their_f_keys() {
        use Action as A;
        let l = Leader::default();
        for (ctx, path, a) in [
            (Context::Trash, "5", A::Copy),
            (Context::Trash, "7", A::EmptyTrash),
            (Context::Trash, "8", A::Delete),
            (Context::Trash, "0", A::Quit),
            (Context::Trash, "Q", A::QuitNoCd),
            (Context::Viewer, "1", A::Help),
            (Context::Viewer, "3", A::Quit),
            (Context::Viewer, "4", A::Edit),
            (Context::Viewer, "0", A::Quit),
        ] {
            assert_eq!(
                cmd_at(&l, ctx, path),
                Some(Cmd::Action(a)),
                "{ctx:?} {path}"
            );
        }
    }

    /// A key a macOS terminal (media keys, Option typing characters) or a
    /// multiplexer may not deliver.
    fn hard(k: &crate::keymap::KeySpec) -> bool {
        use ratatui::crossterm::event::{KeyCode, KeyModifiers};
        matches!(k.code, KeyCode::F(_) | KeyCode::Insert | KeyCode::Delete)
            || k.mods
                .intersects(KeyModifiers::ALT | KeyModifiers::CONTROL | KeyModifiers::SHIFT)
    }

    /// Every screen with keys, the key table it reads, and its menu.
    const SCREENS: [(Context, Context); 23] = [
        (Context::Panel, Context::Panel),
        (Context::Trash, Context::Trash),
        (Context::Viewer, Context::Viewer),
        (Context::Search, Context::Search),
        (Context::Cleanup, Context::Panel),
        (Context::Docker, Context::Panel),
        (Context::Services, Context::Panel),
        (Context::Packages, Context::Panel),
        (Context::Cron, Context::Panel),
        (Context::Env, Context::Panel),
        (Context::Companion, Context::Panel),
        (Context::Wiki, Context::Panel),
        (Context::Plugin, Context::Panel),
        (Context::Git, Context::Panel),
        (Context::Favorites, Context::Menu),
        (Context::Aliases, Context::Menu),
        (Context::Locations, Context::Menu),
        // no menu: every function needs a plain key
        (Context::Tree, Context::Tree),
        (Context::Compare, Context::Compare),
        (Context::DirCompare, Context::DirCompare),
        (Context::Follow, Context::Follow),
        (Context::Dialog, Context::Dialog),
        // the F9, sort, history, location... popups
        (Context::Menu, Context::Menu),
    ];

    /// Actions left without a plain key and out of the menu, and why.
    fn exceptions(ctx: Context) -> &'static [(Action, &'static str)] {
        use Action as A;
        match ctx {
            Context::Panel => &[
                (A::Sort, "the `s` group sorts by each key directly"),
                (
                    A::CopyPath,
                    "`y` opens the copy menu; its first row is this copy",
                ),
            ],
            Context::Trash => &[
                (A::TrashView, "already in the trash view"),
                (A::DeletePermanent, "the same as Delete there (8, d)"),
                (
                    A::FollowLog,
                    "nothing to follow there: it only closes a pane",
                ),
                (A::CommandPalette, "the trash view refuses the palette"),
            ],
            Context::Cleanup => &[
                (
                    A::DeletePermanent,
                    "Shift+F8 only: F8 asks where there is no trash",
                ),
                (A::QuitNoCd, "closes the view, as `q` does"),
            ],
            Context::Follow => &[(A::FollowLog, "closes the pane, as Esc and `q` do")],
            // the F9 popup and the other lists take no such keys; the ones
            // of the favorites are in their menu
            Context::Menu => &[
                (A::Delete, "favorites only: in their menu"),
                (A::ItemUp, "favorites only: in their menu"),
                (A::ItemDown, "favorites only: in their menu"),
                (A::Edit, "the drives and servers list only: in its menu"),
            ],
            Context::Services
            | Context::Packages
            | Context::Cron
            | Context::Env
            | Context::Companion
            | Context::Wiki
            | Context::Git => &[(A::View, "a tool window's size key is `f` alone")],
            _ => &[],
        }
    }

    /// What the screen does with `a`: the Docker pane removes with F8 or
    /// Delete itself, so its menu's F key covers the action.
    fn covered(ctx: Context, a: Action, menu: Option<&Group>) -> bool {
        let Some(menu) = menu else { return false };
        let mut found = false;
        walk(menu, &mut |_, it| match it.node {
            Node::Cmd(Cmd::Action(b)) => found |= a == b,
            Node::Cmd(Cmd::Key(3)) => {
                found |= ctx == Context::Docker && a == Action::View;
            }
            Node::Cmd(Cmd::Key(8)) => {
                found |= ctx == Context::Docker && a == Action::Delete;
            }
            _ => {}
        });
        found
    }

    /// The panel table's actions a menu-less screen of it handles are
    /// filtered by what the menu's context takes.
    #[test]
    fn every_action_behind_f_alt_or_ctrl_keys_only_is_in_the_menu() {
        for preset in ["mdir", "vim"] {
            let km = Keymap::preset(preset).unwrap();
            let leader = Leader::default();
            for (ctx, table) in SCREENS {
                let menu = leader.menu_for(ctx).cloned();
                let mut missing = Vec::new();
                for (_, a) in km.bindings(table) {
                    // a screen reading another's table handles only a part
                    if ctx != table && !Cmd::Action(*a).fits(ctx) {
                        continue;
                    }
                    let skip = covered(ctx, *a, menu.as_ref())
                        || exceptions(ctx).iter().any(|(e, _)| e == a)
                        || !km.keys_for(table, *a).iter().all(hard);
                    if !skip && !missing.contains(a) {
                        missing.push(*a);
                    }
                }
                assert!(missing.is_empty(), "{preset} {ctx:?}: {missing:?}");
            }
        }
    }

    /// A screen whose keys are written out in its own file: the F keys and
    /// the actions its code names must each have a plain way.
    struct Fixed {
        file: &'static str,
        source: &'static str,
        ctx: Context,
        /// F keys reached other than by a menu entry, and how.
        f_keys: &'static [(u8, &'static str)],
        /// Actions reached other than by a menu or a plain key, and how.
        actions: &'static [(Action, &'static str)],
    }

    fn fixed_screens() -> Vec<Fixed> {
        use Action as A;
        macro_rules! screen {
            ($file:literal, $ctx:expr, $f:expr, $a:expr) => {
                Fixed {
                    file: $file,
                    source: include_str!($file),
                    ctx: $ctx,
                    f_keys: $f,
                    actions: $a,
                }
            };
        }
        vec![
            screen!("docker_view.rs", Context::Docker, &[], &[]),
            screen!("services_view.rs", Context::Services, &[], &[]),
            screen!("packages_view.rs", Context::Packages, &[], &[]),
            screen!("cron_view.rs", Context::Cron, &[], &[]),
            screen!("env_view.rs", Context::Env, &[], &[]),
            screen!("companion_view.rs", Context::Companion, &[], &[]),
            screen!("wiki_view.rs", Context::Wiki, &[], &[]),
            screen!("plugin_view.rs", Context::Plugin, &[], &[]),
            screen!("git_view.rs", Context::Git, &[], &[]),
            screen!(
                "cleanup_view.rs",
                Context::Cleanup,
                &[],
                &[
                    (
                        A::DeletePermanent,
                        "Shift+F8 only: F8 asks where there is no trash"
                    ),
                    (A::QuitNoCd, "closes the view, as `q` does"),
                ]
            ),
            screen!(
                "alias_view.rs",
                Context::Aliases,
                &[],
                &[(A::Aliases, "closes the list, as Esc does"),]
            ),
            screen!(
                "monitor_view.rs",
                Context::Panel,
                &[(8, "`!`")],
                &[
                    (A::Delete, "`!`"),
                    (A::View, "`+`"),
                    (A::Monitor, "closes the pane, as Esc does"),
                ]
            ),
            screen!(
                "ports_view.rs",
                Context::Panel,
                &[(8, "`!`")],
                &[
                    (A::Delete, "`!`"),
                    (A::View, "`+`"),
                    (A::Monitor, "closes the pane, as Esc does"),
                ]
            ),
            screen!(
                "netinfo_view.rs",
                Context::Panel,
                &[],
                &[(A::Monitor, "closes the pane, as Esc does")]
            ),
            screen!(
                "sysinfo_view.rs",
                Context::Panel,
                &[],
                &[(A::Monitor, "closes the pane, as Esc does")]
            ),
            screen!(
                "du_view.rs",
                Context::Panel,
                &[],
                &[
                    (A::Delete, "`!`"),
                    (A::View, "`+`"),
                    (A::DiskUsage, "closes the pane, as Esc does"),
                    (A::Edit, "`o`"),
                ]
            ),
            screen!(
                "fail_view.rs",
                Context::Panel,
                &[(8, "`d`")],
                &[(A::FailureLog, "closes the window, as Esc does")]
            ),
            screen!(
                "journal_view.rs",
                Context::Panel,
                &[(8, "`d`")],
                &[(A::Journal, "closes the window, as Esc does")]
            ),
            screen!(
                "plugin_view.rs",
                Context::Panel,
                &[(8, "`d`")],
                &[(A::Plugins, "closes the window, as Esc and `q` do")]
            ),
            screen!(
                "recipe_view.rs",
                Context::Panel,
                &[(4, "`e`"), (5, "`r`")],
                &[(A::Recipes, "closes the window, as Esc and `q` do")]
            ),
            screen!(
                "setting_view.rs",
                Context::Panel,
                &[(4, "`e`")],
                &[(A::Settings, "closes the window, as Esc does")]
            ),
            screen!("jump_view.rs", Context::Tree, &[(3, "Shift+Tab")], &[]),
            screen!("dirjump_view.rs", Context::Tree, &[(8, "Tab, then 8")], &[]),
            screen!(
                "rename_view.rs",
                Context::Tree,
                &[(5, "Tab to the box, Space"), (6, "Tab to the box, Space"),],
                &[]
            ),
            screen!("palette.rs", Context::Tree, &[], &[]),
            screen!(
                "follow_view.rs",
                Context::Follow,
                &[],
                &[(A::FollowLog, "closes the pane, as Esc and `q` do")]
            ),
        ]
    }

    /// The names after `prefix` in the file's code (not its tests).
    fn named_in<'a>(source: &'a str, prefix: &str) -> Vec<&'a str> {
        let code = ["#[cfg(test)]\nmod ", "#[cfg(test)]\r\nmod "]
            .iter()
            .fold(source, |code, tests| {
                code.split(tests).next().unwrap_or(code)
            });
        code.lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .flat_map(|l| l.split(prefix).skip(1))
            .filter_map(|rest| rest.split(|c: char| !c.is_alphanumeric()).next())
            .filter(|name| !name.is_empty())
            .collect()
    }

    /// `CursorUp` -> the action whose config name is `cursor_up`.
    fn action_called(name: &str) -> Option<Action> {
        let mut snake = String::new();
        for (i, c) in name.chars().enumerate() {
            if c.is_uppercase() && i > 0 {
                snake.push('_');
            }
            snake.extend(c.to_lowercase());
        }
        Action::from_name(&snake)
    }

    #[test]
    fn every_f_key_and_action_written_into_a_screen_has_a_plain_way() {
        let km = Keymap::preset("mdir").unwrap();
        for s in fixed_screens() {
            let menu = Leader::default_menu(s.ctx)
                .filter(|_| !matches!(s.ctx, Context::Panel | Context::Tree));
            for n in named_in(s.source, "KeyCode::F(") {
                let n: u8 = n.parse().unwrap_or_else(|_| panic!("{}: F({n})", s.file));
                let mut ok = s.f_keys.iter().any(|(m, _)| *m == n);
                if let Some(menu) = &menu {
                    walk(menu, &mut |_, it| {
                        ok |= it.node == Node::Cmd(Cmd::Key(n))
                            || (it.fkey && it.key == char::from(b'0' + n));
                    });
                }
                assert!(ok, "{}: F{n} has no plain way", s.file);
            }
            for name in named_in(s.source, "Action::") {
                // an associated function, not an action
                let Some(a) = action_called(name) else {
                    continue;
                };
                let table = match s.ctx {
                    Context::Aliases => Context::Menu,
                    Context::Follow => Context::Follow,
                    _ => Context::Panel,
                };
                let keys = km.keys_for(table, a);
                // (an action with no key at all is lost to no terminal)
                let ok = covered(s.ctx, a, menu.as_ref())
                    || s.actions.iter().any(|(e, _)| *e == a)
                    || keys.is_empty()
                    || keys.iter().any(|k| !hard(k));
                assert!(ok, "{}: {a:?} has no plain way", s.file);
            }
        }
    }

    /// A new view has to be scanned too, or named here with the reason.
    #[test]
    fn every_view_file_is_known_to_the_scan() {
        // their keys are in the key tables of their own contexts, which
        // `every_action_behind_f_alt_or_ctrl_keys_only_is_in_the_menu` reads
        let by_table = [
            "compare_view.rs",
            // letters only, and the keys of the file compare
            "env_compare_view.rs",
            "dircmp_view.rs",
            "search_view.rs",
            // no keys of its own beside the pager's
            "props_view.rs",
            // letters, Esc and the panel table's cursor keys: no F key
            "fold_view.rs",
        ];
        let scanned: Vec<_> = fixed_screens().iter().map(|s| s.file).collect();
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut seen = 0;
        for entry in std::fs::read_dir(dir).unwrap() {
            let name = entry.unwrap().file_name().into_string().unwrap();
            if name.ends_with("_view.rs") {
                seen += 1;
                assert!(
                    scanned.contains(&name.as_str()) || by_table.contains(&name.as_str()),
                    "{name}: add it to `fixed_screens`"
                );
            }
        }
        assert!(seen >= 15, "{seen}");
    }

    /// The scan sees what it should: an F key or an action added to a pane
    /// without a plain way would be named.
    #[test]
    fn the_source_scan_finds_the_keys_of_a_pane() {
        let src = include_str!("docker_view.rs");
        let f = named_in(src, "KeyCode::F(");
        assert!(
            ["2", "4", "5", "6", "8"].iter().all(|n| f.contains(n)),
            "{f:?}"
        );
        let a = named_in(src, "Action::");
        assert!(a.contains(&"Quit") && a.contains(&"Delete"), "{a:?}");
        // a checkout on Windows may have CRLF: the tests stay out there too
        let crlf = "KeyCode::F(2)\r\n#[cfg(test)]\r\nmod tests {\r\nKeyCode::F(3)\r\n}\r\n";
        assert_eq!(named_in(crlf, "KeyCode::F("), ["2"]);
    }

    /// The plain keys that stand for F keys are really in the pane's code.
    #[test]
    fn the_panes_plain_keys_are_in_their_code() {
        for (name, src) in [
            ("du", include_str!("du_view.rs")),
            ("monitor", include_str!("monitor_view.rs")),
            ("ports", include_str!("ports_view.rs")),
        ] {
            let both = src.contains("Char('d' | '!')");
            let each = src.contains("Char('d')") && src.contains("Char('!')");
            assert!(both || each, "{name}");
        }
    }

    #[test]
    fn the_new_menus_mirror_their_f_keys() {
        use Action as A;
        let l = Leader::default();
        let act = |a| Some(Cmd::Action(a));
        for (ctx, path, want) in [
            (Context::Search, "3", act(A::View)),
            (Context::Search, "4", act(A::Edit)),
            (Context::Cleanup, "1", act(A::Help)),
            (Context::Cleanup, "8", act(A::Delete)),
            (Context::Cleanup, "0", act(A::Quit)),
            (Context::Docker, "2", Some(Cmd::Key(2))),
            (Context::Docker, "3", Some(Cmd::Key(3))),
            (Context::Docker, "f", None),
            (Context::Docker, "4", Some(Cmd::Key(4))),
            (Context::Docker, "5", Some(Cmd::Key(5))),
            (Context::Docker, "6", Some(Cmd::Key(6))),
            (Context::Docker, "8", Some(Cmd::Key(8))),
            (Context::Docker, "0", act(A::Quit)),
            (Context::Packages, "8", Some(Cmd::Key(8))),
            (Context::Plugin, "8", Some(Cmd::Key(8))),
            (Context::Services, "2", Some(Cmd::Key(2))),
            (Context::Services, "6", Some(Cmd::Key(6))),
            (Context::Favorites, "2", act(A::Rename)),
            (Context::Favorites, "8", act(A::Delete)),
            (Context::Favorites, "9", act(A::Cancel)),
            (Context::Aliases, "2", act(A::Rename)),
            (Context::Aliases, "8", act(A::Delete)),
        ] {
            assert_eq!(cmd_at(&l, ctx, path), want, "{ctx:?} {path}");
        }
    }

    #[test]
    fn the_new_menu_tables_are_read_and_checked() {
        let (l, w) = build(&cfg(r#"
[keys.leader_search]
z = "view"
[keys.leader_services]
y = "f4"
z = "f8"
[keys.leader_shell]
h = "key_;"
[keys.leader_aliases]
d = "none"
"#));
        assert_eq!(
            cmd_at(&l, Context::Search, "z"),
            Some(Cmd::Action(Action::View))
        );
        assert_eq!(cmd_at(&l, Context::Services, "y"), Some(Cmd::Key(4)));
        assert_eq!(cmd_at(&l, Context::Aliases, "d"), None);
        assert_eq!(cmd_at(&l, Context::Shell, "h"), Some(Cmd::Letter(';')));
        assert_eq!(w.len(), 1, "services has no F8: {w:?}");
    }

    #[test]
    fn the_other_screens_menus_are_sections_of_their_entries() {
        use crate::i18n::{Lang, with_lang};
        for lang in [Lang::Ko, Lang::En] {
            with_lang(lang, || {
                let sections = help_other_sections(&Leader::default(), &|_, _| false);
                assert!(sections.len() > 6);
                for s in &sections {
                    assert!(!s.rows.is_empty(), "{lang:?} {}", s.title);
                }
            });
        }
    }

    #[test]
    fn a_configured_digit_or_new_letter_wins_over_the_default() {
        let c = cfg(
            "[keys.leader]\n5 = \"undo\"\n8 = \"none\"\nw = \"checksum\"\nD = \"pack\"\n\
             [keys.leader.q]\na = \"undo\"\n",
        );
        let (l, w) = build(&c);
        assert!(w.is_empty(), "{w:?}");
        for (path, a) in [
            ("5", Action::Undo),
            ("w", Action::Checksum),
            ("D", Action::Pack),
            ("qa", Action::Undo),
        ] {
            assert_eq!(
                cmd_at(&l, Context::Panel, path),
                Some(Cmd::Action(a)),
                "{path}"
            );
        }
        assert_eq!(l.panel.get('8'), None);
    }

    /// The menu drawn on a screen of this size.
    fn screen(l: &Leader, ctx: Context, path: &str, w: u16, h: u16) -> String {
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        let nav = Nav {
            path: path.chars().collect(),
            ..Nav::default()
        };
        let theme = crate::theme::builtin("mdir").unwrap();
        term.draw(|f| render(f, &nav, l.menu_for(ctx).unwrap(), '\\', &theme, &|_| None))
            .unwrap();
        let buf = term.backend().buffer().clone();
        let mut out = String::new();
        for y in 0..h {
            let mut skip = 0;
            for x in 0..w {
                if skip > 0 {
                    skip -= 1;
                    continue;
                }
                let s = buf[(x, y)].symbol();
                skip = unicode_width::UnicodeWidthStr::width(s).saturating_sub(1);
                out.push_str(s);
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn every_entry_is_on_screen_at_80x24_and_60x18() {
        use crate::i18n::{Lang, with_lang};
        let defaults = Leader::default();
        for lang in [Lang::Ko, Lang::En] {
            with_lang(lang, || {
                for (w, h) in [(80, 24), (60, 18)] {
                    for (l, (ctx, _)) in MENUS.map(|m| (&defaults, m)) {
                        let root = l.menu_for(ctx).unwrap();
                        let mut paths = vec![String::new()];
                        paths.extend(
                            root.items
                                .iter()
                                .filter(|i| matches!(i.node, Node::Group(_)))
                                .map(|i| i.key.to_string()),
                        );
                        for path in paths {
                            let text = squeeze(&screen(l, ctx, &path, w, h));
                            let chars: Vec<char> = path.chars().collect();
                            for it in &root.at(&chars).unwrap().items {
                                let want = format!("{} {}", it.key, it.text());
                                assert!(
                                    text.contains(&want),
                                    "{lang:?} {w}x{h} {ctx:?} '{path}': {want}\n{text}"
                                );
                            }
                        }
                    }
                }
            });
        }
    }

    #[test]
    fn the_digits_are_a_block_labelled_as_the_f_keys() {
        use crate::i18n::{Lang, with_lang};
        let l = Leader::default();
        for (lang, tag) in [(Lang::Ko, "F키"), (Lang::En, "F keys")] {
            with_lang(lang, || {
                let text = squeeze(&screen(&l, Context::Panel, "", 80, 24));
                // the digits stand under the tag, up to the next band's line
                let (_, below) = text.split_once(tag).unwrap();
                let (band, _) = below.split_once('\u{251c}').unwrap();
                for digit in "1234567890".chars() {
                    assert!(band.contains(&format!("\u{2502} {digit} ")), "{text}");
                }
                // in a group the digits are not F keys
                assert!(!screen(&l, Context::Panel, "g", 80, 24).contains(tag));
            });
        }
    }

    #[test]
    fn the_help_says_the_digits_are_the_f_keys() {
        use crate::i18n::{Lang, with_lang};
        for lang in [Lang::Ko, Lang::En] {
            with_lang(lang, || {
                let sections = help_sections(&Leader::default(), Context::Panel, &|_| false);
                let lines = crate::help_table::to_lines(&sections);
                assert!(lines.iter().any(|s| s.contains("F1~F10")), "{lines:?}");
            });
        }
    }

    /// The README's tables of the menus name every key there is: an entry
    /// that is added has to be added there too.
    #[test]
    fn the_readme_names_every_key_of_the_menus() {
        let readme = crate::BUNDLED_README;
        let named = |place: &str, text: &str, g: &Group| {
            // (the panel's digits stand there as ranges: F1~F10, `1`~`9`)
            let digits = place != "panel" && !place.contains('▸');
            for i in (g.items.iter()).filter(|i| digits || !i.key.is_ascii_digit()) {
                let key = format!("`{}`", i.key);
                assert!(text.contains(&key), "{place}: README does not name {key}");
            }
        };
        let row = |start: &str| {
            let found = readme.lines().find(|l| l.starts_with(start));
            found.unwrap_or_else(|| panic!("README has no line {start}"))
        };
        for (ctx, start) in [
            (Context::Search, "| 파일 찾기 결과 |"),
            (Context::Cleanup, "| 다운로드 정리 |"),
            (Context::Docker, "| Docker 창 |"),
            (Context::Services, "| 서비스 창 |"),
            (Context::Packages, "| 패키지 창 |"),
            (Context::Companion, "| 동반 도구 창 |"),
            (Context::Plugin, "| 플러그인 창 |"),
            (Context::Cron, "| 예약 작업 창 |"),
            (Context::Git, "| Git 창 |"),
            (Context::Env, "| `.env` 창 |"),
            (Context::Wiki, "| 위키 창 |"),
            (Context::Shell, "| 패널 셸 |"),
            (Context::Favorites, "| 즐겨찾기 목록 |"),
            (Context::Aliases, "| 별칭 목록 |"),
            (Context::Locations, "| 드라이브·서버 목록 "),
        ] {
            let menu = Leader::default_menu(ctx).expect("a menu");
            named(start, row(start), &menu);
        }
        let (trash, viewer) = row("휴지통 보기: `5`").split_once("뷰어:").unwrap();
        named(
            "trash",
            trash,
            &Leader::default_menu(Context::Trash).unwrap(),
        );
        named(
            "viewer",
            viewer,
            &Leader::default_menu(Context::Viewer).unwrap(),
        );

        let panel = Leader::default_menu(Context::Panel).unwrap();
        let table = readme.split_once("패널 메뉴의 기본값:").unwrap().1;
        let table: Vec<&str> = (table.lines().skip(2))
            .take_while(|l| l.starts_with('|'))
            .collect();
        named("panel", &table.join("\n"), &panel);
        for i in &panel.items {
            let Node::Group(g) = &i.node else { continue };
            let start = format!("| `{}` ▸ ", i.key);
            let cell = table.iter().find_map(|l| l.split_once(&start));
            let cell = cell.unwrap_or_else(|| panic!("README has no {start}")).1;
            named(&start, cell.split(" | ").nth(1).unwrap(), g);
        }
    }
}
