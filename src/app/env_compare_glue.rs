//! The `.env` comparison (`HDIR-441`) in the app: opening it, its keys and
//! taking what its worker read, and putting a variable into the other file.

use super::compare_glue::CompareTarget;
use super::*;
use crate::env_compare_view::{EnvCompareView, Outcome, Source};
use crate::env_run::{EnvRunner, LocalEnvRunner};
use crate::env_view::{self, Change};
use crate::i18n::t;

impl App {
    pub(super) fn open_env_compare(&mut self, pair: [CompareTarget; 2]) {
        let [left, right] = pair.map(|t| Source {
            session: self.panels[t.panel].location.session().cloned(),
            path: t.path,
        });
        let mask = self.settings.mask_env;
        self.env_compare = Some(EnvCompareView::open(left, right, mask));
    }

    pub(super) fn tick_env_compare(&mut self) -> bool {
        self.env_compare.as_mut().is_some_and(EnvCompareView::poll)
    }

    pub(super) fn handle_env_compare_key(&mut self, key: KeyEvent) {
        let writing = self.env_writing();
        let Some(view) = self.env_compare.as_mut() else {
            return;
        };
        match view.key(key, &self.settings.keymap) {
            Outcome::None => {}
            // closing drops the texts, and the receiver of a read under way
            Outcome::Close => self.env_compare = None,
            Outcome::Help => self.open_help(),
            Outcome::ReadAgain | Outcome::Move { .. } if writing => {
                self.status = Some(env_view::busy().into());
            }
            Outcome::ReadAgain => view.read_again(),
            Outcome::Move { right } => match view.question(right) {
                Ok(ask) => {
                    let mut dialog = Dialog::choice_with_default(
                        &ask.title,
                        ask.message,
                        vec![
                            t("쓰기(y)", "Write(y)").into(),
                            t("취소(n)", "Cancel(n)").into(),
                        ],
                        1,
                    )
                    .only_y()
                    .guarded(dialog::SETTLE_MS)
                    .cut_lines(ask.cut);
                    dialog.note_key(self.mono_ms());
                    self.status = None;
                    self.dialog = Some((dialog, PendingAction::EnvMove(Box::new(ask.change))));
                }
                Err(why) => self.status = Some(crate::compare_view::sanitize(&why)),
            },
        }
    }

    /// `y` on the question: write on a worker. Its end is told like that of a
    /// write whose `.env` window has closed, so quitting warns meanwhile and
    /// closing the comparison loses nothing.
    pub(super) fn run_env_move(&mut self, change: Change) {
        if !self.env_writing() {
            let runner: Arc<dyn EnvRunner> = self
                .env_local
                .clone()
                .unwrap_or_else(|| Arc::new(LocalEnvRunner));
            self.env_orphans.push(env_view::spawn_write(runner, change));
        }
        self.status = Some(env_view::busy().into());
    }
}
