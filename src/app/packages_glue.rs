//! The packages window in the app (HDIR-340): opening it for the active
//! panel's host, the keys it takes and its menu. The window is
//! `packages_view`, the commands `packages`, running them `packages_run`.

use super::docker_glue::no_docker_by_env;
use super::*;
use crate::packages_run::{LocalRunner, RemoteRunner, Runner, Unavailable};
use crate::packages_view::Outcome;
use crate::toolwin::Kind;

/// What a new app uses for this computer's package manager: the real one,
/// except in a test build, where nothing may start it.
///
/// `cfg!(test)` is the unit tests of this crate only. The integration tests
/// in `tests/` and anything else that must not reach brew, apt or dnf set
/// `HDIR_NO_PACKAGES` (any non-empty value).
pub(super) fn default_local() -> Option<Arc<dyn Runner>> {
    if cfg!(test) || no_docker_by_env(std::env::var_os("HDIR_NO_PACKAGES").as_deref()) {
        Some(Arc::new(Unavailable))
    } else {
        None
    }
}

/// The longest quitting waits for the readers to stop.
const READER_STOP: Duration = Duration::from_millis(500);

impl App {
    /// The window over the panels (on the active panel's host), or close it.
    pub(super) fn toggle_packages(&mut self) {
        // its reader stops as it is dropped
        if self.packages.take().is_some() {
            return;
        }
        let runner: Arc<dyn Runner> = match &self.panels[self.active].location {
            Location::Remote(session) => {
                if !session.is_alive() {
                    self.status = Some(disconnected_msg().into());
                    return;
                }
                Arc::new(RemoteRunner::new(Arc::clone(session)))
            }
            _ => self
                .packages_local
                .clone()
                .unwrap_or_else(|| Arc::new(LocalRunner::system())),
        };
        self.status = None;
        self.follow = None;
        self.du = None;
        self.monitor = None;
        self.docker = None;
        self.services = None;
        self.close_cron();
        self.git = None;
        let mut pane = PackagesPane::open_counted(runner, &self.packages_readers);
        pane.full = self.tool_sizes.full(Kind::Packages);
        self.packages = Some(pane);
    }

    pub(super) fn handle_packages_key(&mut self, key: KeyEvent) {
        // `\` is text only in the filter being typed
        if self.settings.keymap.lookup(Context::Panel, &key).is_none()
            && !self.packages.as_ref().is_some_and(PackagesPane::typing)
            && self.open_leader(&key, Context::Packages)
        {
            return;
        }
        let Some(pane) = self.packages.as_mut() else {
            return;
        };
        let out = pane.key(key, &self.settings.keymap);
        self.packages_outcome(out);
    }

    /// An entry of the window's leader menu: its action, or its letter.
    pub(super) fn packages_command(&mut self, cmd: crate::leader::Cmd) {
        use crate::leader::Cmd;
        let Some(pane) = self.packages.as_mut() else {
            return;
        };
        let out = match cmd {
            Cmd::Action(a) => pane.act(a),
            Cmd::Letter(c) => pane.key(
                KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE),
                &self.settings.keymap,
            ),
            _ => return,
        };
        self.packages_outcome(out);
    }

    fn packages_outcome(&mut self, out: Outcome) {
        match out {
            Outcome::Close => self.packages = None,
            Outcome::Notice(msg) => self.status = Some(msg),
            Outcome::Copy(name) => {
                let done = crate::tr!("복사함: {name}", "Copied: {name}");
                self.copy_raw_text(&name, done);
            }
            Outcome::None => {}
        }
    }

    /// Quitting: stop every reader and wait, briefly, until it has killed
    /// its command (a `dnf check-update` would go on for minutes).
    pub(super) fn stop_package_readers(&mut self) {
        self.packages = None;
        let end = Instant::now() + READER_STOP;
        while Arc::strong_count(&self.packages_readers) > 1 && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Take what the window's reader sent; true when something changed.
    pub(super) fn tick_packages(&mut self) -> bool {
        self.packages.as_mut().is_some_and(PackagesPane::tick)
    }
}
