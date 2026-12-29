//! The question whether this computer is to be in the offline mode, after the
//! internet was not reached twice in a row (HDIR-491). The counter is
//! [`crate::net_fails`]; a worker that recorded a failure there hands
//! [`App::offer_offline_mode`] what `should_offer` said.

use super::*;
use crate::net_fails::{Answer, NetFails};
use crate::update::Notify;
use std::sync::mpsc::TryRecvError;

/// So long may the shared file keep the question waiting.
const CLAIM_WAIT: Duration = Duration::from_secs(5);

/// The letters of its buttons.
pub(super) const LETTERS: &str = "ynd";

#[derive(Default)]
pub(super) struct OfflineOffer {
    step: Step,
    /// Said yes to: to be written once no other task runs.
    save: bool,
}

#[derive(Default)]
enum Step {
    #[default]
    No,
    /// To be asked, once nothing is in the way.
    Wanted,
    /// A worker looks if another hdir asks, since when.
    Asked(Instant, mpsc::Receiver<bool>),
    Ours,
}

impl App {
    /// The file of the counter; `None` where nothing is asked of the internet
    /// by itself (tests, a start whose settings are not known).
    pub(super) fn net_fails_file(&self) -> Option<PathBuf> {
        let state = self.update.as_ref()?.env.state.as_deref()?;
        Some(NetFails::file_beside(state))
    }

    /// A request that hdir made by itself reached nobody, and `offer` is what
    /// [`NetFails::should_offer`] said then. Not for one the person asked
    /// for: that tells of its own failure.
    pub(super) fn offer_offline_mode(&mut self, offer: bool) {
        if offer && matches!(self.offline_offer.step, Step::No) {
            self.offline_offer.step = Step::Wanted;
        }
    }

    /// Something was reached again, or nothing is asked any more.
    pub(super) fn withdraw_offline_offer(&mut self) {
        self.offline_offer.step = Step::No;
    }

    /// The offline mode as it is now: turned on, there is nothing to ask.
    pub(super) fn settle_offline_offer(&mut self, offline: bool) {
        if !offline {
            return;
        }
        self.withdraw_offline_offer();
        if matches!(&self.dialog, Some((_, PendingAction::OfflineMode(_)))) {
            self.dialog = None;
            self.status = Some(crate::i18n::t("오프라인 모드가 켜짐", "Offline mode is on").into());
        }
    }

    /// It is being looked up if another hdir asks.
    #[cfg(test)]
    pub(super) fn offline_offer_waits(&self) -> bool {
        matches!(self.offline_offer.step, Step::Asked(..))
    }

    pub(super) fn tick_offline_offer(&mut self) -> bool {
        self.save_offline_mode() | self.ask_offline_mode()
    }

    fn ask_offline_mode(&mut self) -> bool {
        let mono = (self.mono)();
        if let Step::Asked(since, rx) = &self.offline_offer.step {
            self.offline_offer.step = match rx.try_recv() {
                Ok(true) => Step::Ours,
                Err(TryRecvError::Empty) if mono.saturating_duration_since(*since) < CLAIM_WAIT => {
                    return false;
                }
                // another one asks, or it cannot be kept that this one does
                _ => Step::No,
            };
        }
        if matches!(self.offline_offer.step, Step::No) {
            return false;
        }
        if self.settings.offline {
            self.withdraw_offline_offer();
            return false;
        }
        let window = self.settings.update.notify == Notify::Window;
        let last = self.last_input.unwrap_or(self.mono_epoch);
        let idle = (self.update.as_ref())
            .is_some_and(|u| mono.saturating_duration_since(last) >= u.idle_wait);
        if !idle || !self.new_version_may_ask() || !window && self.status.is_some() {
            return false;
        }
        if matches!(self.offline_offer.step, Step::Wanted) {
            let Some(file) = self.net_fails_file() else {
                self.withdraw_offline_offer();
                return false;
            };
            let now = self.unix_now();
            let (tx, rx) = mpsc::channel();
            // without a thread the receiver says so on the next tick
            drop(
                std::thread::Builder::new()
                    .name("hdir-offline-offer".into())
                    .spawn(move || tx.send(NetFails::new(Some(file), false).take_offer(now))),
            );
            self.offline_offer.step = Step::Asked(mono, rx);
            return false;
        }
        self.withdraw_offline_offer();
        if window {
            let guard = update_glue::Unasked::new(self.mono_ms());
            self.dialog = Some((offline_question(), PendingAction::OfflineMode(guard)));
        } else {
            self.status = Some(
                crate::i18n::t(
                    "인터넷 연결 안 됨. 없는 곳이면 config.toml 맨 위에 offline_mode = true",
                    "No internet. If there is none here: offline_mode = true at the top of config.toml",
                )
                .into(),
            );
        }
        true
    }

    pub(super) fn answer_offline_mode(&mut self, answer: &DialogResult) {
        let answer = match answer {
            DialogResult::Chosen(0) => Answer::Yes,
            DialogResult::Chosen(2) => Answer::Never,
            _ => Answer::No,
        };
        // (that it is a no was written before it was asked)
        if answer != Answer::No {
            let (file, now) = (self.net_fails_file(), self.unix_now());
            drop(
                std::thread::Builder::new()
                    .name("hdir-offline-answer".into())
                    .spawn(move || NetFails::new(file, false).answered(answer, now)),
            );
        }
        let t = crate::i18n::t;
        self.status = Some(
            match answer {
                Answer::Yes => {
                    self.settings.offline = true;
                    self.settle_offline();
                    self.offline_offer.save = true;
                    t(
                        "오프라인 모드를 켬, 저장 중…",
                        "Offline mode is on, saving it…",
                    )
                }
                Answer::No => t(
                    "오프라인 모드를 켜지 않음 (켜려면 config.toml 맨 위에 offline_mode = true)",
                    "Offline mode stays off (to turn it on: offline_mode = true at the top of config.toml)",
                ),
                Answer::Never => t(
                    "오프라인 모드를 다시 묻지 않음 (켜려면 config.toml 맨 위에 offline_mode = true)",
                    "Not asked again (to turn it on: offline_mode = true at the top of config.toml)",
                ),
            }
            .into(),
        );
    }

    fn save_offline_mode(&mut self) -> bool {
        if !self.offline_offer.save || self.task.is_some() {
            return false;
        }
        self.offline_offer.save = false;
        let Some(dir) = self.config_dir.clone() else {
            let why = crate::i18n::t(
                "설정 디렉터리를 알 수 없음",
                "the config directory is not known",
            );
            self.offline_mode_saved(Err(why.into()));
            return true;
        };
        self.task = Some(BgTask::spawn(BgKind::OfflineSave, move || {
            BgResult::OfflineSaved(config::save_offline(&dir))
        }));
        false
    }

    pub(super) fn offline_mode_saved(&mut self, saved: Result<(), String>) {
        // (a reload may have read the file as it was before)
        if !self.settings.offline {
            self.settings.offline = true;
            self.settle_offline();
        }
        self.status = Some(match saved {
            Ok(()) => crate::i18n::t(
                "오프라인 모드를 켬 (끄려면 config.toml에서 offline_mode = false)",
                "Offline mode is on (to turn it off: offline_mode = false in config.toml)",
            )
            .into(),
            Err(e) => crate::tr!(
                "저장 못 함, 이번 실행에만 오프라인. config.toml 맨 위에 직접: offline_mode = true ({e})",
                "Not saved, offline for this run. At the top of config.toml: offline_mode = true ({e})"
            ),
        });
    }
}

fn offline_question() -> Dialog {
    let t = crate::i18n::t;
    let lines = [
        t(
            "인터넷에 연달아 2번 연결하지 못했습니다.",
            "The internet could not be reached twice in a row.",
        ),
        t(
            "인터넷이 없는 곳이면 오프라인 모드를 켤까요?",
            "If there is none here, turn the offline mode on?",
        ),
        "",
        t(
            "켜면 새 버전 확인처럼 hdir이 인터넷에 묻는 일을 하지 않습니다. SSH 서버와 git은 그대로 됩니다.",
            "hdir then asks nothing of the internet, such as for new versions. SSH servers and git work as ever.",
        ),
        t(
            "나중에 바꾸기: config.toml 맨 위의 offline_mode = true 또는 false",
            "To change it later: offline_mode = true or false at the top of config.toml",
        ),
    ];
    let options = [
        t("예(y)", "Yes"),
        t("아니오(n)", "No"),
        t("다시 묻지 않기(d)", "Don't ask again"),
    ];
    // it comes by itself: an Enter meant for something else is "no"
    Dialog::choice_with_default(
        t("오프라인 모드", "Offline mode"),
        lines.map(String::from).to_vec(),
        options.map(String::from).to_vec(),
        1,
    )
    .cut_lines(vec![0])
}
