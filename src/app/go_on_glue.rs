//! HDIR-508: a new version is installed, but the program that runs is still
//! the old one. hdir restarts with the new one by itself, there and then, or,
//! where that would lose something, leaves it to the person. It does not wait
//! for a better moment: that would come in the middle of something else.

use super::*;
use crate::update::Version;

/// The new version, on the disk.
pub(super) struct NewProgram {
    pub(super) version: Version,
    pub(super) path: PathBuf,
    /// Where it was unpacked, beside the old one (HDIR-506).
    pub(super) folder: Option<PathBuf>,
}

impl App {
    /// Why hdir does not restart by itself now: what a person has begun or
    /// opened and the new process does not get back.
    pub(super) fn restart_loses(&self) -> Option<&'static str> {
        let t = crate::i18n::t;
        if self.jobs_run() {
            return Some(t("작업이 돌고 있어", "a job is running"));
        }
        if self.quit_cuts_short() {
            return Some(t(
                "패널 셸에서 프로그램이 돌고 있어",
                "a program runs in the panel shell",
            ));
        }
        // (the box of `hdir-gui` also ends its work while hdir is leaving)
        if !self.terminal_free() || !self.calm() || self.leader.is_some() {
            return Some(t("열린 창이 있어", "a window is open"));
        }
        for (panel, trash) in self.panels.iter().zip(&self.trash_views) {
            let shown = match &panel.location {
                _ if trash.is_some() => t("휴지통이 열려 있어", "the trash is open"),
                Location::Local if panel.selected.is_empty() => continue,
                Location::Local => t("표시해 둔 파일이 있어", "files are marked"),
                Location::Remote(_) => t("서버 패널이 열려 있어", "a server is open"),
                Location::Archive(_) => t("압축 파일이 열려 있어", "an archive is open"),
                Location::List(_) => t("찾은 목록이 열려 있어", "a found list is open"),
            };
            return Some(shown);
        }
        if (self.packages.as_ref()).is_some_and(|p| p.selected_count() > 0) {
            return Some(t("고른 패키지가 있어", "packages are selected"));
        }
        self.update_was_in_vain().then(|| {
            t(
                "지난 업데이트 뒤에도 버전이 그대로여서",
                "the last update left the version as it was",
            )
        })
    }

    /// `new` is there; `stay`: what was in the way of a restart already.
    pub(super) fn go_on_with(&mut self, new: NewProgram, stay: Option<&'static str>) {
        let version = new.version;
        let Some(u) = self.update.as_mut() else {
            return;
        };
        let folder = new.folder.clone();
        u.installed = Some(new);
        let Some(why) = stay.or_else(|| self.restart_loses()) else {
            self.quit(Leaving::Restart);
            return;
        };
        // (the key before the reason: a narrow screen cuts the end)
        let said = self.with_restart_key(crate::tr!(
            "{version} 설치함 · 다시 시작",
            "{version} installed · restart"
        ));
        let mut said = crate::tr!(
            "{said} · {why} 바로 바꾸지 않음",
            "{said} · not done by itself: {why}"
        );
        if let Some(folder) = folder {
            said = format!("{said} · {}", crate::platform::shown(&folder));
        }
        self.status = Some(said);
    }

    /// The Update action once the new version is there: what is left of it is
    /// the restart, and what is in its way is asked about as at any other.
    pub(super) fn go_on_now(&mut self) {
        if self.restart_loses().is_none() {
            self.quit(Leaving::Restart);
        } else {
            self.quit_or_ask(Leaving::Restart, Context::Panel);
        }
    }

    /// The program a restart goes on with, and the version it leaves, where a
    /// new one was installed.
    pub(crate) fn new_program(&self) -> Option<(PathBuf, Version)> {
        let u = self.update.as_ref()?;
        let new = u.installed.as_ref()?;
        Some((new.path.clone(), u.env.current))
    }

    /// This process was started by an update of `from`.
    pub(crate) fn came_from(&mut self, from: Version) {
        self.updated_from = Some(from);
    }

    /// An update started this process, and it is no newer version. It could
    /// go on like that for ever: no restart by itself from here on.
    fn update_was_in_vain(&self) -> bool {
        let now = Version::parse(crate::VERSION);
        self.updated_from.is_some_and(|from| now <= Some(from))
    }

    /// Say once that this is the new version, when the status line is free: not
    /// before the panels are back in their folders, which may have more to say.
    pub(super) fn tell_arrival(&mut self) -> bool {
        if self.updated_from.is_none()
            || self.update_was_in_vain()
            || self.restore.pending.is_some()
            || self.status.is_some()
            || !self.calm()
        {
            return false;
        }
        self.updated_from = None;
        self.status = Some(crate::tr!(
            "{}로 업데이트함",
            "Updated to {}",
            crate::VERSION
        ));
        true
    }
}
