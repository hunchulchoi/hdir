//! The favorites, the recent folders and the theme that the person keeps for
//! hdir on a server, in the panel that shows it (HDIR-500). The reading is
//! [`crate::server_home`]; what was read belongs to the connection, so it is
//! never another panel's.

use super::*;
use crate::i18n::t;
use crate::search_view::clean;
use crate::server_home::{self, Place, ServerHome};

/// A list of a server on screen. Nothing in it can be changed from here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ServerPlaces {
    session: Arc<RemoteSession>,
    places: Vec<Place>,
    recent: bool,
}

fn connected_note(session: &RemoteSession) -> String {
    crate::tr!("{} 연결됨", "{} connected", session.name)
}

/// What the status line adds once the files of the server are read: what is
/// wrong, and what there is.
fn told(home: &ServerHome, theme: Option<&Theme>) -> Option<String> {
    let mut has = Vec::new();
    let mut count = |what: &str, n: usize| {
        if n > 0 {
            has.push(format!("{what} {n}"));
        }
    };
    count(t("즐겨찾기", "favorites"), home.favorites.len());
    count(t("최근 폴더", "recent folders"), home.recent.len());
    if let Some(theme) = theme {
        has.push(format!("{} {}", t("테마", "theme"), label_of(&theme.name)));
    }
    let mut lines = home.notes.clone();
    if !has.is_empty() {
        let has = has.join(", ");
        lines.push(crate::tr!(
            "서버의 hdir 설정: {has}",
            "hdir settings of the server: {has}"
        ));
    }
    (!lines.is_empty()).then(|| lines.join(" · "))
}

/// So wide is a label at most: the path beside it is what opens.
const LABEL_WIDTH: usize = 24;

fn label_of(text: &str) -> String {
    use unicode_width::UnicodeWidthStr;
    // (marks without a width of their own have no end by the width)
    let text: String = clean(text).chars().take(LABEL_WIDTH * 4).collect();
    if text.width() <= LABEL_WIDTH {
        return text;
    }
    crate::ui::fit_width(&text, LABEL_WIDTH).trim_end().into()
}

impl App {
    /// Look, on a worker, at what hdir has on the server just reached.
    /// `false`: it is not asked for.
    pub(super) fn read_server_home(&self, session: &Arc<RemoteSession>) -> bool {
        if !self.reads_server_home
            || !self.settings.server_config
            // (it has no `sh` to answer)
            || session.is_sftp()
            || session.server_home().is_some()
        {
            return false;
        }
        if !session.start_server_home_read() {
            return false;
        }
        let session_bg = Arc::clone(session);
        // (without a thread the panel is as it was before)
        let spawned = std::thread::Builder::new()
            .name("hdir-server-home".into())
            .spawn(move || {
                struct ReadGuard(Arc<RemoteSession>);
                impl Drop for ReadGuard {
                    fn drop(&mut self) {
                        self.0.finish_server_home_read();
                    }
                }
                let _guard = ReadGuard(Arc::clone(&session_bg));
                match server_home::read(&session_bg) {
                    Ok(home) => session_bg.keep_server_home(home),
                    Err(why) => session_bg.no_server_home(why),
                }
            })
            .is_ok();
        if !spawned {
            session.finish_server_home_read();
        }
        spawned
    }

    /// What hdir has on the server that panel `idx` shows.
    pub(super) fn server_home(&self, idx: usize) -> Option<&ServerHome> {
        let session = self.panels[idx].location.session()?;
        session
            .server_home()
            .filter(|_| self.settings.server_config)
    }

    /// The files of a server arrived: its panel is drawn anew.
    pub(super) fn tick_server_home(&mut self) -> bool {
        let mut changed = false;
        for idx in 0..2 {
            let seen = self.server_home(idx).is_some();
            if seen == self.server_home_seen[idx] {
                continue;
            }
            self.server_home_seen[idx] = seen;
            changed = true;
            let Some(session) = self.panels[idx].location.session().filter(|_| seen) else {
                continue;
            };
            // a login that may run no commands is no fault to be told at
            // every connection: it is only written down
            if let Some(why) = session.take_server_home_failure() {
                let title = t(
                    "서버의 hdir 설정을 읽지 못함",
                    "The hdir settings of the server could not be read",
                );
                let failure = crate::fail_box::Failure::new(title, clean(&why), Vec::new());
                let failure = failure.on(Some(clean(&session.name)));
                self.record_failure(&failure);
                continue;
            }
            let connected = connected_note(session);
            let name = clean(&session.name);
            let Some(told) =
                (self.server_home(idx)).and_then(|h| told(h, self.theme_of_server(idx)))
            else {
                continue;
            };
            // (what else the line says by now stays)
            match &self.status {
                None => self.status = Some(format!("{name}: {told}")),
                Some(so_far) if so_far.starts_with(&connected) => {
                    self.status = Some(format!("{so_far} · {told}"));
                }
                Some(_) => {}
            }
        }
        changed
    }

    /// F11: the favorites of the server the active panel shows, or the
    /// person's own.
    pub(super) fn open_favorites_here(&mut self) {
        if !self.open_server_places(false) {
            self.open_favorites(0);
            self.check_favorites();
        }
        self.say_what_is_left_out();
    }

    /// Why a list of the server is not there, or not all of its settings.
    fn say_what_is_left_out(&mut self) {
        let notes = self.server_home(self.active).map(|h| h.notes.join(" · "));
        if let Some(notes) = notes.filter(|n| !n.is_empty()) {
            self.status = Some(notes);
        }
    }

    /// F12, the same for the recent folders.
    pub(super) fn open_history_here(&mut self) {
        if !self.open_server_places(true) {
            self.open_history();
        }
        self.say_what_is_left_out();
    }

    /// `false` where the server has none.
    fn open_server_places(&mut self, recent: bool) -> bool {
        let Some(session) = self.active_panel().location.session().cloned() else {
            return false;
        };
        let Some(home) = self.server_home(self.active) else {
            return false;
        };
        let places = if recent {
            home.recent.clone()
        } else {
            home.favorites.clone()
        };
        if places.is_empty() {
            return false;
        }
        let (mut items, mut notes, mut off) = (Vec::new(), Vec::new(), Vec::new());
        let mut number = 0;
        for place in &places {
            let path = match &place.beside {
                Some(beside) => format!("{} ⇄ {}", clean(&place.path), clean(beside)),
                None => clean(&place.path),
            };
            let digit = if recent {
                String::new()
            } else if place.opens() && number < 9 {
                number += 1;
                format!("{number} ")
            } else {
                "  ".into()
            };
            match &place.label {
                Some(label) => {
                    items.push(format!("{digit}{}", label_of(label)));
                    notes.push(path);
                }
                None => {
                    items.push(format!("{digit}{path}"));
                    notes.push(String::new());
                }
            }
            off.push(why_not(place).map(String::from));
        }
        // the last rows: a line, and the way to the person's own list
        items.push(String::new());
        items.push(
            if recent {
                t("이 컴퓨터의 최근 경로…", "History of this computer…")
            } else {
                t("내 즐겨찾기…", "My favorites…")
            }
            .into(),
        );
        notes.resize(items.len(), String::new());
        off.resize(items.len(), None);
        let mut rules = vec![false; items.len()];
        rules[places.len()] = true;
        let name = clean(&session.name);
        let title = if recent {
            crate::tr!("{name}의 최근 경로", "History of {name}")
        } else {
            crate::tr!("{name}의 즐겨찾기", "Favorites of {name}")
        };
        self.status = None;
        let mut menu = Menu::new(&title, items, 0)
            .keeping_end_after(if recent { 0 } else { 2 })
            .with_notes(notes)
            .with_rules(rules);
        menu.off = off;
        self.menu = Some(OpenMenu {
            menu,
            kind: MenuKind::ServerPlaces(ServerPlaces {
                session,
                places,
                recent,
            }),
        });
        true
    }

    /// Row `row` of that list was chosen.
    pub(super) fn choose_server_place(&mut self, row: usize) {
        let Some(MenuKind::ServerPlaces(list)) = self.menu.as_ref().map(|m| &m.kind) else {
            return;
        };
        let list = list.clone();
        let Some(place) = list.places.get(row) else {
            self.menu = None;
            if list.recent {
                self.open_history();
            } else {
                self.open_favorites(0);
                self.check_favorites();
            }
            return;
        };
        if let Some(why) = why_not(place) {
            self.status = Some(why.into());
            return;
        }
        self.menu = None;
        // the panel may have left the server meanwhile
        let here = self.active_panel().location.session();
        if !here.is_some_and(|s| Arc::ptr_eq(s, &list.session)) {
            self.status = Some(
                t(
                    "패널이 그 서버를 떠남",
                    "The panel is not on that server any more",
                )
                .into(),
            );
            return;
        }
        let forms = vec![place.path.clone()];
        self.spawn_remote_goto(list.session, PathBuf::from("/"), forms, false);
    }

    /// A digit in the favorites of a server.
    pub(super) fn server_places_digit(&mut self, n: usize) {
        let Some(MenuKind::ServerPlaces(list)) = self.menu.as_ref().map(|m| &m.kind) else {
            return;
        };
        let nth = |(row, place): (usize, &Place)| place.opens().then_some(row);
        let row = (list.places.iter().enumerate())
            .filter_map(nth)
            .nth(n.saturating_sub(1))
            .filter(|_| !list.recent);
        if let Some(row) = row {
            self.choose_server_place(row);
        }
    }

    /// The keys that change the person's own favorites change none here.
    pub(super) fn say_server_places_stay(&mut self) {
        self.status = Some(
            t(
                "서버의 목록은 여기서 고칠 수 없음",
                "The list of the server cannot be changed here",
            )
            .into(),
        );
    }
}

/// Why this list does not go there.
fn why_not(place: &Place) -> Option<&'static str> {
    if place.opens() {
        None
    } else if place.beside.is_some() {
        Some(t(
            "두 패널 묶음은 서버 패널에서 열 수 없음",
            "A pair of folders cannot be opened in the panel of a server",
        ))
    } else {
        Some(t("이 서버의 폴더가 아님", "Not a folder of this server"))
    }
}
