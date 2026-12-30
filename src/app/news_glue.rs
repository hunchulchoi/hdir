//! What is new, shown once after an update and by the Update action when
//! there is no newer version (HDIR-535). The texts and the file that says
//! what was shown are in [`crate::changes`].

use super::*;
use crate::changes::{self, Before};
use crate::update::{Notify, Version};
use std::sync::mpsc::TryRecvError;

/// The letters of the buttons of the window after an update.
pub(super) const LETTERS: &str = "o";

/// How far the window after an update has come in this run.
pub(super) enum News {
    /// Not looked yet.
    New,
    /// A worker is at the file.
    Asked {
        take: bool,
        rx: mpsc::Receiver<Option<Before>>,
    },
    /// This version runs for the first time: told once nothing is in the way.
    Due,
    /// No other hdir tells it.
    Ours(Before),
    Done,
}

impl App {
    #[cfg(test)]
    pub(super) fn news_waits(&self) -> bool {
        let news = self.update.as_ref().map(|u| &u.news);
        matches!(news, Some(News::Asked { .. }))
    }

    pub(super) fn tick_news(&mut self) -> bool {
        let Some(u) = self.update.as_mut().filter(|u| !u.env.off) else {
            return false;
        };
        if let News::Asked { take, rx } = &u.news {
            u.news = match rx.try_recv() {
                Ok(Some(before)) if *take => News::Ours(before),
                Ok(Some(_)) => News::Due,
                Err(TryRecvError::Empty) => return false,
                // (no update, another hdir tells it, or it cannot be kept)
                Ok(None) | Err(TryRecvError::Disconnected) => News::Done,
            };
        }
        let ours = match u.news {
            News::New => {
                self.ask_news(false);
                return false;
            }
            News::Due => None,
            News::Ours(before) => Some(before),
            _ => return false,
        };
        if !self.news_may_show() {
            return false;
        }
        match ours {
            Some(before) => self.show_news(before),
            None => {
                self.ask_news(true);
                false
            }
        }
    }

    /// A worker looks into the file of what was shown, or takes it.
    fn ask_news(&mut self, take: bool) {
        let Some(u) = self.update.as_mut() else {
            return;
        };
        let Some(state) = u.env.state.clone() else {
            u.news = News::Done;
            return;
        };
        let (tx, rx) = mpsc::channel();
        let (env, began) = (Arc::clone(&u.env), u.began);
        // without a thread the receiver says so on the next tick
        drop(
            std::thread::Builder::new()
                .name("hdir-news".into())
                .spawn(move || {
                    let before = (!crate::update::is_dev(&env))
                        .then(|| crate::changes::after_update(&state, env.current, began, take))
                        .flatten();
                    tx.send(before)
                }),
        );
        u.news = News::Asked { take, rx };
    }

    /// As the window about a new version: nothing else is open, runs or is
    /// being typed. On the status line: it is free.
    fn news_may_show(&self) -> bool {
        let last = self.last_input.unwrap_or(self.mono_epoch);
        let idle = (self.mono)().saturating_duration_since(last);
        let wait = self.update.as_ref().map(|u| u.idle_wait);
        let free = match self.settings.update.notify {
            Notify::Window => wait.is_some_and(|w| idle >= w) && self.new_version_may_ask(),
            Notify::Status => self.status.is_none() && self.calm(),
        };
        free && self.restore.pending.is_none()
    }

    fn show_news(&mut self, before: Before) -> bool {
        let Some(u) = self.update.as_mut() else {
            return false;
        };
        u.news = News::Done;
        let current = u.env.current;
        let after = match before {
            Before::Version(v) => Some(v),
            Before::Unknown => None,
        };
        let changes = changes::lines(&changes::parse(u.env.own_changes), after, current);
        if changes.is_empty() {
            return false;
        }
        let versions = match after {
            Some(v) => format!("{v} → {current}"),
            None => current.to_string(),
        };
        let mut said = crate::tr!("업데이트함: {versions}", "Updated: {versions}");
        if self.settings.update.notify == Notify::Status {
            // (the action asks a server, which the offline mode does not)
            if !self.settings.offline {
                let way = self.update_way();
                said = crate::tr!("{said} · 바뀐 점: {way}", "{said} · what is new: {way}");
            }
            self.status = Some(said);
            return true;
        }
        let guard = update_glue::Unasked::new(self.mono_ms());
        let dialog = listed(said, changes, crate::i18n::t("확인(o)", "OK"));
        self.dialog = Some((dialog, PendingAction::News(guard)));
        true
    }

    /// What is new in the running version, for the Update action when there is
    /// no newer one; `false`: nothing is known of it.
    pub(super) fn show_own_changes(&mut self, current: Version) -> bool {
        let own = self.update.as_ref().map_or("", |u| u.env.own_changes);
        let changes = changes::lines(&changes::parse(own), None, current);
        if changes.is_empty() {
            return false;
        }
        self.status = None;
        let said = crate::tr!("hdir {current}: 최신 버전", "hdir {current} is up to date");
        let dialog = listed(said, changes, crate::i18n::t("닫기(c)", "Close"));
        self.dialog = Some((dialog, PendingAction::Notice));
        self.guard_answer_of_check();
        true
    }
}

/// A window to read, with one button.
fn listed(said: String, changes: Vec<String>, button: &str) -> Dialog {
    let title = crate::i18n::t("바뀐 점", "What is new");
    Dialog::choice(title, vec![said], vec![button.into()])
        .cut_lines(vec![0])
        .with_list(changes)
}
