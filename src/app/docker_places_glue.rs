//! `o` in the Docker window (HDIR-444): the files panel goes to the folder of
//! the compose project, one of its files or a folder that is mounted. More
//! than one place: a list to choose from.

use super::*;
use crate::docker_places::{Place, What, can_be_on};
use crate::docker_view::DockerPane;
use crate::i18n::t;
use crate::toolwin::Kind;

impl App {
    /// Something `o` asked for is still on its way.
    pub(super) fn docker_place_waits(&self) -> bool {
        self.docker_goes || (self.docker.as_ref()).is_some_and(DockerPane::places_asked)
    }

    /// The answer to `o`; true when something changed. (Any key gave the
    /// question up: see [`App::cancel_cd_on_input`].)
    pub(super) fn tick_docker_places(&mut self) -> bool {
        let Some((name, found)) = self.docker.as_mut().and_then(DockerPane::take_places) else {
            return false;
        };
        self.status = None;
        // something else has come up since (a job that ended asks)
        if !self.docker_takes_keys() || !self.tool_has_the_keys() || self.menu.is_some() {
            return true;
        }
        let clean = crate::compare_view::sanitize;
        match found.as_deref() {
            Err(why) => self.status = Some(clean(why)),
            Ok([]) => {
                self.status = Some(
                    t(
                        "알려진 폴더 없음: compose로 만들지 않았고 연결한 폴더도 없음",
                        "No folder known: not made by compose, and none is mounted",
                    )
                    .into(),
                )
            }
            // (a label may name any computer: a share is only gone to by choice)
            Ok([one]) if !one.path.starts_with(r"\\") => self.go_docker_place(&one.path),
            Ok(places) => self.open_docker_places(&clean(&name), places.to_vec()),
        }
        true
    }

    fn open_docker_places(&mut self, name: &str, places: Vec<Place>) {
        let items = places.iter().map(|p| {
            let path = crate::compare_view::sanitize(&p.path);
            format!("{} {path}", label(p.what))
        });
        let title = crate::tr!("{name}: 갈 곳", "{name}: go to");
        let mut menu = Menu::new(&title, items.collect(), 0);
        menu.keep_end = true;
        menu.lead = label(What::Folder).chars().count() + 1;
        menu.off = places.iter().map(|p| self.not_a_place(&p.path)).collect();
        self.menu = Some(OpenMenu {
            menu,
            kind: MenuKind::DockerPlaces(places),
        });
    }

    fn docker_on_windows(&self) -> bool {
        cfg!(windows) && self.docker.as_ref().is_some_and(|p| p.host().is_none())
    }

    /// Why the computer of this docker cannot have such a path: compose ran
    /// on another one (or in WSL).
    fn not_a_place(&self, path: &str) -> Option<String> {
        (!can_be_on(path, self.docker_on_windows()))
            .then(|| t("이 컴퓨터의 경로가 아님", "Not a path of this computer").into())
    }

    /// The active panel goes there, over the session of the window when it is
    /// about a server. The path is taken as it is: nothing in it is expanded.
    pub(super) fn go_docker_place(&mut self, path: &str) {
        let Some(transport) = self.docker.as_ref().map(DockerPane::transport) else {
            return;
        };
        if let Some(why) = self.not_a_place(path) {
            let path = crate::compare_view::sanitize(path);
            self.status = Some(format!("{why}: {path}"));
            return;
        }
        self.docker_goes = true;
        if let Some(session) = transport.session() {
            self.spawn_remote_goto(session, PathBuf::from("/"), vec![path.into()], false);
        } else {
            let path = PathBuf::from(path);
            self.spawn_local_goto(move || {
                let found = match crate::goto::land(&path, &path) {
                    // (its folder alone is not what was asked for)
                    Ok(crate::goto::Landing::Missing { err, .. }) => Err(err),
                    found => found,
                };
                found.map_err(|why| crate::compare_view::sanitize(&why))
            });
        }
        // refused, or answered already
        self.docker_goes &= self.goto_waits();
    }

    /// The panel found the place. The files get the keys once it is listed,
    /// or now when the panel is there already; `before`: its load until then.
    pub(super) fn docker_went(&mut self, idx: usize, before: Option<u64>) {
        let load = self.panels[idx].loading.as_ref().map(|r| r.id);
        match load.filter(|_| load != before) {
            Some(id) => {
                self.trash_views[idx] = None;
                self.window_jump = Some((Kind::Docker, id));
            }
            None => {
                self.tool_hands_over(Kind::Docker, idx);
                self.close_trash_view(idx);
            }
        }
    }
}

/// All of one length: a long path is cut after it.
fn label(what: What) -> &'static str {
    match what {
        What::Folder => t("폴더", "folder"),
        What::Config => t("설정", "config"),
        What::Env => t("환경", "env   "),
        What::Mount => t("연결", "mount "),
    }
}
