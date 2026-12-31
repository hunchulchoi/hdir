//! The F9 menu and the lists opened from it.

use super::*;

/// Main menu entries (label prefixes are matched by tests).
pub(super) const MENU_THEME: usize = 0;

const MENU_HIDDEN: usize = 1;

const MENU_KEYS: usize = 2;

const MENU_RELOAD: usize = 3;

const MENU_EDIT_CONFIG: usize = 4;

const MENU_WARNINGS: usize = 5;

const MENU_OPEN_WITH: usize = 6;

pub(super) const MENU_FAVORITES: usize = 7;

pub(super) const MENU_HISTORY: usize = 8;

pub(super) const MENU_TREE: usize = 9;

pub(super) const MENU_SORT: usize = 10;

pub(super) const MENU_FIND: usize = 11;

pub(super) const MENU_RENAME: usize = 12;

pub(super) const MENU_COMPARE: usize = 13;

pub(super) const MENU_DIRCMP: usize = 14;

pub(super) const MENU_QUICK: usize = 15;

pub(super) const MENU_FOLLOW: usize = 16;

pub(super) const MENU_COLUMNS: usize = 17;

pub(super) const MENU_JUMP: usize = 18;

pub(super) const MENU_DIRJUMP: usize = 19;

pub(super) const MENU_JOBS: usize = 20;

pub(super) const MENU_FAILURES: usize = 21;

pub(super) const MENU_ALIASES: usize = 22;

pub(super) const MENU_PALETTE: usize = 23;

pub(super) const MENU_PURGE: usize = 24;

pub(super) const MENU_COMPANION: usize = 25;

pub(super) const MENU_PLUGINS: usize = 26;

pub(super) const MENU_PLACES: usize = 27;

pub(super) const MENU_SUBSHELL: usize = 28;

pub(super) const MENU_REFRESH: usize = 29;

pub(super) const MENU_LEAVE: usize = 30;

pub(super) const MENU_RECIPES: usize = 31;

pub(super) const MENU_JOURNAL: usize = 32;

/// Kept last.
pub(super) const MENU_SETTINGS: usize = 33;

/// The panel action a row of the F9 menu runs; `None` for the rows that open
/// something of the menu's own.
fn main_menu_action(row: usize) -> Option<Action> {
    Some(match row {
        MENU_HIDDEN => Action::ToggleHidden,
        MENU_EDIT_CONFIG => Action::EditConfig,
        MENU_OPEN_WITH => Action::OpenWith,
        MENU_FAVORITES => Action::Favorites,
        MENU_HISTORY => Action::History,
        MENU_TREE => Action::Tree,
        MENU_SORT => Action::Sort,
        MENU_FIND => Action::FindFiles,
        MENU_RENAME => Action::MultiRename,
        MENU_COMPARE => Action::CompareFiles,
        MENU_DIRCMP => Action::CompareDirs,
        MENU_QUICK => Action::QuickView,
        MENU_FOLLOW => Action::FollowLog,
        MENU_COLUMNS => Action::CycleColumns,
        MENU_JUMP => Action::FileJump,
        MENU_DIRJUMP => Action::DirJump,
        MENU_ALIASES => Action::Aliases,
        MENU_FAILURES => Action::FailureLog,
        MENU_JOURNAL => Action::Journal,
        MENU_PALETTE => Action::CommandPalette,
        MENU_PURGE => Action::DeletePermanent,
        MENU_PLACES => Action::Locations,
        MENU_SUBSHELL => Action::Subshell,
        MENU_REFRESH => Action::Reload,
        MENU_LEAVE => Action::LeaveServer,
        MENU_SETTINGS => Action::Settings,
        MENU_COMPANION => Action::CompanionTools,
        MENU_PLUGINS => Action::Plugins,
        MENU_RECIPES => Action::Recipes,
        _ => return None,
    })
}

/// The lines of the sort menu and their letters, as in the leader's menu.
const SORT_LETTERS: [(char, crate::panel::SortKey); 4] = {
    use crate::panel::SortKey as K;
    [
        ('n', K::Name),
        ('e', K::Ext),
        ('s', K::Size),
        ('d', K::Time),
    ]
};

#[cfg(test)]
pub(super) fn main_menu_action_for_tests(row: usize) -> Option<Action> {
    main_menu_action(row)
}

impl App {
    /// What does nothing now in an open F9 menu, looked up at every drawing:
    /// a job may end while it is open.
    pub(super) fn renew_main_menu(&mut self) {
        let rows = match &self.menu {
            Some(open) if matches!(open.kind, MenuKind::Main) => open.menu.items.len(),
            _ => return,
        };
        let off = (0..rows)
            .map(|i| self.why_not(Context::Panel, main_menu_action(i)?))
            .collect();
        if let Some(open) = self.menu.as_mut() {
            open.menu.off = off;
        }
    }

    pub fn open_main_menu(&mut self) {
        use crate::i18n::t;
        // (the help lists them too)
        let [theme, keys, reload, warnings] = crate::screen::menu_only();
        let mut warnings = warnings.to_string();
        if !self.settings.warnings.is_empty() {
            warnings.push_str(&format!(" ({})", self.settings.warnings.len()));
        }
        let mut items: Vec<String> = [
            theme,
            crate::i18n::t("숨김 파일 보기 토글", "Toggle hidden files"),
            keys,
            reload,
            crate::i18n::t("설정 파일 편집", "Edit config file"),
        ]
        .map(String::from)
        .to_vec();
        items.push(warnings);
        items.push(choose_program_title().to_string());
        let of = |action| self.label_for(Context::Panel, action);
        items.extend(
            [
                (t("즐겨찾기", "Favorites"), of(Action::Favorites)),
                (t("최근 경로", "History"), of(Action::History)),
                (t("디렉터리 트리", "Directory tree"), of(Action::Tree)),
                (t("정렬", "Sort"), of(Action::Sort)),
                (t("파일 찾기", "Find files"), of(Action::FindFiles)),
                (t("이름 일괄 변경", "Rename many"), of(Action::MultiRename)),
                (
                    t("파일 내용 비교", "Compare files"),
                    of(Action::CompareFiles),
                ),
                (t("폴더 비교", "Compare folders"), of(Action::CompareDirs)),
                (t("빠른 보기", "Quick view"), of(Action::QuickView)),
                (t("로그 따라가기", "Follow log"), of(Action::FollowLog)),
                (
                    t("열 구성 전환", "Next column set"),
                    of(Action::CycleColumns),
                ),
                (t("파일 점프", "Jump to file"), of(Action::FileJump)),
                (t("폴더 점프", "Jump to folder"), of(Action::DirJump)),
                (t("작업 목록", "Job list"), of(Action::JobList)),
                (t("실패 기록", "Failure log"), of(Action::FailureLog)),
                (t("별칭 관리", "Aliases"), of(Action::Aliases)),
                (
                    t("명령 팔레트", "Command palette"),
                    of(Action::CommandPalette),
                ),
                (
                    t("영구 삭제", "Delete permanently"),
                    of(Action::DeletePermanent),
                ),
                (
                    t("동반 도구", "Companion tools"),
                    of(Action::CompanionTools),
                ),
                (t("플러그인", "Plugins"), of(Action::Plugins)),
                (
                    t("드라이브·서버", "Drives & servers"),
                    of(Action::Locations),
                ),
                (t("셸 열기", "Open a shell here"), of(Action::Subshell)),
                (t("패널 새로 고침", "Reload the panel"), of(Action::Reload)),
                (
                    t("서버에서 나오기", "Leave the server"),
                    of(Action::LeaveServer),
                ),
                (t("배포 레시피", "Deploy recipes"), of(Action::Recipes)),
                (t("작업 저널", "Journal"), of(Action::Journal)),
                (t("설정", "Settings"), of(Action::Settings)),
            ]
            .map(|(label, keys)| crate::leader::with_keys(label, keys)),
        );
        self.status = None;
        self.menu = Some(OpenMenu {
            menu: Menu::new(crate::i18n::t("메뉴", "Menu"), items, 0),
            kind: MenuKind::Main,
        });
    }

    /// Ctrl+S: the sort keys, the cursor on the current one (choosing it
    /// again turns the order round).
    pub(super) fn open_sort(&mut self) {
        let now = self.active_panel().sort;
        // (a letter the config gave to the menus does that)
        let free = |c: char| {
            let key = KeyEvent::from(KeyCode::Char(c));
            (self.settings.keymap.lookup(Context::Menu, &key)).is_none()
        };
        let mut items: Vec<String> = SORT_LETTERS
            .iter()
            .map(|&(c, k)| {
                let name = if k == now.key {
                    format!("✓ {}", now.label())
                } else {
                    format!("  {}", k.label())
                };
                let up = c.to_ascii_uppercase();
                match (free(c), free(up)) {
                    (true, true) => {
                        crate::tr!("{name} ({c}, 반대로 {up})", "{name} ({c}, reversed {up})")
                    }
                    (true, false) => format!("{name} ({c})"),
                    (false, true) => crate::tr!("{name} (반대로 {up})", "{name} (reversed {up})"),
                    (false, false) => name,
                }
            })
            .collect();
        if now != crate::panel::Sort::default() {
            let key = if free('x') { " (x)" } else { "" };
            items.push(format!(
                "  {}{key}",
                crate::i18n::t("기본으로", "Default order")
            ));
        }
        let at = crate::panel::SortKey::ALL
            .iter()
            .position(|&k| k == now.key)
            .unwrap_or(0);
        self.status = None;
        self.menu = Some(OpenMenu {
            menu: Menu::new(crate::i18n::t("정렬", "Sort"), items, at),
            kind: MenuKind::Sort,
        });
    }

    /// A letter in the sort menu, as in the leader's: a capital is the other
    /// way round, `x` the order a panel starts with.
    fn sort_menu_letter(&mut self, key: &KeyEvent) -> bool {
        let KeyCode::Char(c) = key.code else {
            return false;
        };
        let chord = KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER;
        let sorting = matches!(self.menu.as_ref().map(|m| &m.kind), Some(MenuKind::Sort));
        // (a letter the config gave to the menus stays that)
        let bound = self.settings.keymap.lookup(Context::Menu, key).is_some();
        if !sorting || bound || key.modifiers.intersects(chord) {
            return false;
        }
        let named = SORT_LETTERS
            .iter()
            .find(|(l, _)| *l == c.to_ascii_lowercase());
        match named {
            Some(&(_, key)) if c.is_ascii_uppercase() => {
                self.apply_sort(crate::panel::Sort { key, reverse: true });
            }
            Some(&(_, key)) => self.sort_by(key),
            // (Caps Lock may be on)
            None if c.eq_ignore_ascii_case(&'x') => self.apply_sort(Default::default()),
            None => return false,
        }
        self.menu = None;
        true
    }

    pub(super) fn handle_menu_key(&mut self, key: KeyEvent) {
        if self.theme_list_key(key) {
            return;
        }
        if self.sort_menu_letter(&key) {
            return;
        }
        if self.server_actions_left(&key) {
            return;
        }
        if self.server_list_key(&key) || self.location_menu_typed(&key) {
            return;
        }
        let in_favorites = matches!(
            self.menu.as_ref().map(|m| &m.kind),
            Some(MenuKind::Favorites)
        );
        if in_favorites
            && let KeyCode::Char(c @ '1'..='9') = key.code
            && !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            self.favorites_digit(c as usize - '0' as usize);
            return;
        }
        let of_server = matches!(
            self.menu.as_ref().map(|m| &m.kind),
            Some(MenuKind::ServerPlaces(_))
        );
        if of_server
            && let KeyCode::Char(c @ '1'..='9') = key.code
            && !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            self.server_places_digit(c as usize - '0' as usize);
            return;
        }
        match self.settings.keymap.lookup(Context::Menu, &key) {
            Some(action) => self.menu_action(action),
            None if in_favorites => {
                self.open_leader(&key, Context::Favorites);
            }
            None => {}
        }
    }

    /// A menu-context action on the open menu (also from the favorites'
    /// leader menu).
    pub(super) fn menu_action(&mut self, action: Action) {
        let in_favorites = matches!(
            self.menu.as_ref().map(|m| &m.kind),
            Some(MenuKind::Favorites)
        );
        if in_favorites {
            let row = self.menu.as_ref().map_or(0, |m| m.menu.cursor);
            if self.favorites_menu_action(action, row) {
                return;
            }
        }
        let Some(open) = self.menu.as_mut() else {
            return;
        };
        let before = open.menu.cursor;
        let event = open.menu.apply(action);
        let theme_names = match &open.kind {
            MenuKind::Theme(names) => Some(names.clone()),
            MenuKind::Main => None,
            MenuKind::Favorites => {
                match event {
                    MenuEvent::Chosen(0) => {
                        self.menu = None;
                        self.add_favorite();
                    }
                    MenuEvent::Chosen(i) => {
                        let entry = self.favorites.entries().get(i - 1).cloned();
                        self.menu = None;
                        if let Some(e) = entry {
                            self.go_to_entry(e);
                        }
                    }
                    MenuEvent::Delete(i) if i > 0 => self.delete_favorite(i),
                    MenuEvent::Cancelled => self.menu = None,
                    _ => {}
                }
                return;
            }
            MenuKind::Setting(key, values) => {
                let key = *key;
                let picked = match event {
                    MenuEvent::Chosen(i) => values.get(i).cloned(),
                    MenuEvent::Cancelled => None,
                    _ => return,
                };
                self.menu = None;
                if let Some(value) = picked {
                    self.pick_setting(key, value);
                }
                return;
            }
            MenuKind::Sort => {
                match event {
                    MenuEvent::Chosen(i) => {
                        self.menu = None;
                        match SORT_LETTERS.get(i) {
                            Some(&(_, key)) => self.sort_by(key),
                            None => self.apply_sort(Default::default()),
                        }
                    }
                    MenuEvent::Cancelled => self.menu = None,
                    _ => {}
                }
                return;
            }
            MenuKind::ServerPlaces(_) => {
                match event {
                    MenuEvent::Chosen(row) => self.choose_server_place(row),
                    MenuEvent::Cancelled => self.menu = None,
                    MenuEvent::Moved => {}
                    MenuEvent::Delete(_) => self.say_server_places_stay(),
                    MenuEvent::None => {
                        let changes = matches!(
                            action,
                            Action::Rename
                                | Action::AddLabeled
                                | Action::AddPair
                                | Action::AddPairLabeled
                                | Action::ItemUp
                                | Action::ItemDown
                                | Action::Separator
                        );
                        if changes {
                            self.say_server_places_stay();
                        }
                    }
                }
                return;
            }
            MenuKind::DockerPlaces(places) => {
                let chosen = match event {
                    MenuEvent::Chosen(i) => places.get(i).map(|p| p.path.clone()),
                    MenuEvent::Cancelled => None,
                    _ => return,
                };
                self.menu = None;
                if let Some(path) = chosen {
                    self.go_docker_place(&path);
                }
                return;
            }
            MenuKind::CopyPath(choices) => {
                let choices = choices.clone();
                match event {
                    MenuEvent::Chosen(i) => {
                        self.menu = None;
                        if let Some(&(format, sep)) = choices.get(i) {
                            self.copy_paths_as(format, sep);
                        }
                    }
                    MenuEvent::Cancelled => self.menu = None,
                    _ => {}
                }
                return;
            }
            MenuKind::History(paths) => {
                let paths = paths.clone();
                match event {
                    MenuEvent::Chosen(i) => {
                        self.menu = None;
                        if let Some(p) = paths.get(i) {
                            self.go_to_place(p.clone());
                        }
                    }
                    MenuEvent::Cancelled => self.menu = None,
                    _ => {}
                }
                return;
            }
            MenuKind::Context(_) => {
                self.context_menu_event(event, before);
                return;
            }
            MenuKind::ServerActions { .. } => {
                self.server_actions_event(event);
                return;
            }
            MenuKind::Location { panel, rows, .. } => {
                use crate::locations::Row;
                let panel = *panel;
                match event {
                    MenuEvent::Chosen(i) => {
                        let row = rows.get(i).cloned();
                        self.menu = None;
                        match row {
                            Some(Row::Local) => self.switch_local(panel),
                            Some(Row::Drive(d)) => self.go_to_drive(panel, d.root),
                            Some(Row::Host { server, .. } | Row::Server { server, .. }) => {
                                self.connect_server(panel, server, None)
                            }
                            Some(Row::Rule) | None => {}
                        }
                    }
                    MenuEvent::Cancelled => self.menu = None,
                    _ => self.step_over_rule(before),
                }
                return;
            }
            MenuKind::TreeDrives { rows, .. } => {
                let chosen = match event {
                    MenuEvent::Chosen(i) => rows.get(i).cloned(),
                    _ => None,
                };
                match event {
                    MenuEvent::Chosen(_) => {
                        self.menu = None;
                        if let Some(crate::locations::Row::Drive(d)) = chosen {
                            self.tree_switch_drive(d.root);
                        }
                    }
                    MenuEvent::Cancelled => self.menu = None,
                    _ => {}
                }
                return;
            }
            MenuKind::OpenWith {
                path,
                choices,
                session,
            } => {
                let (path, choices, session) = (path.clone(), choices.clone(), session.clone());
                match event {
                    MenuEvent::Chosen(i) => {
                        self.menu = None;
                        if let Some(c) = choices.get(i) {
                            self.run_choice(c, path, session);
                        }
                    }
                    MenuEvent::Cancelled => self.menu = None,
                    _ => {}
                }
                return;
            }
        };
        match (event, theme_names) {
            (MenuEvent::Moved, Some(names)) => {
                let cursor = self.menu.as_ref().map_or(0, |m| m.menu.cursor);
                if let Some(n) = names.get(cursor) {
                    self.preview_theme(n);
                } else {
                    self.apply_theme();
                }
            }
            (MenuEvent::Cancelled, kind) => {
                self.menu = None;
                if kind.is_some() {
                    self.apply_theme();
                }
            }
            (MenuEvent::Chosen(i), Some(names)) => {
                self.menu = None;
                if let Some(n) = names.get(i) {
                    self.commit_theme(n);
                    self.theme_chosen = Some((self.mono)());
                } else if i == names.len() {
                    self.import_theme_from_clipboard();
                }
            }
            (MenuEvent::Chosen(i), None) => {
                self.menu = None;
                match i {
                    MENU_THEME => self.open_theme_menu(),
                    MENU_KEYS => self.open_key_settings(),
                    MENU_RELOAD => self.reload_config(),
                    MENU_WARNINGS => self.open_warnings(),
                    MENU_JOBS => self.open_job_list(),
                    _ => {
                        if let Some(action) = main_menu_action(i) {
                            self.panel_action(action);
                        }
                        if i == MENU_PALETTE {
                            // the Enter that chose it may be held: it must
                            // not run the first row
                            self.palette_guard_until = Some(Instant::now() + self.palette_settle);
                        }
                    }
                }
            }
            _ => {}
        }
    }
}
