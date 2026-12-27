//! The `.env` comparison (`HDIR-441`) in the app: opening it, its keys and
//! taking what its worker read.

use super::compare_glue::CompareTarget;
use super::*;
use crate::env_compare_view::{EnvCompareView, Outcome, Source};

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
        let Some(view) = self.env_compare.as_mut() else {
            return;
        };
        match view.key(key, &self.settings.keymap) {
            Outcome::None => {}
            // closing drops the texts, and the receiver of a read under way
            Outcome::Close => self.env_compare = None,
            Outcome::Help => self.open_help(),
        }
    }
}
