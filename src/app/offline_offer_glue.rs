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
/// So long is it this hdir that asks, once the file says so.
const OURS: Duration = Duration::from_secs(crate::net_fails::TAKEN_SECS);

/// The letters of its buttons.
pub(super) const LETTERS: &str = "ynd";

#[derive(Default)]
pub(super) struct OfflineOffer {
    step: Step,
    held: Held,
    /// How the write of config.toml went.
    saved: Option<mpsc::Receiver<Result<(), String>>>,
    /// The thread that writes what was answered; each waits for the one
    /// before it.
    writing: Option<std::thread::JoinHandle<()>>,
}

/// The offline mode was said yes to here: a reload that does not find it in
/// the file does not turn it off.
#[derive(Default, Clone, Copy)]
enum Held {
    /// Nothing was said, or the file has it.
    #[default]
    No,
    Saving,
    /// Written, but a reload that is under way may have read the file before.
    Saved,
    /// It could not be written: for this run.
    Unsaved,
}

/// What the status line says about it. It fits in 80 columns.
#[derive(Clone, Copy)]
enum Told {
    HowTo,
    Saving,
    On,
    Unsaved,
    No,
    Never,
}

impl Told {
    fn text(self) -> &'static str {
        let t = crate::i18n::t;
        match self {
            Told::HowTo => t(
                "인터넷 연결 안 됨. 없는 곳이면 config.toml 맨 위에 offline_mode = true",
                "No internet. If there is none here: offline_mode = true atop config.toml",
            ),
            Told::Saving => t(
                "오프라인 모드를 켬, 저장 중…",
                "Offline mode is on, saving it…",
            ),
            Told::On => t(
                "오프라인 모드를 켬 (끄려면 config.toml에서 offline_mode = false)",
                "Offline mode is on (offline_mode = false in config.toml turns it off)",
            ),
            Told::Unsaved => t(
                "저장 못 함, 이번만 오프라인. config.toml 맨 위에 offline_mode = true",
                "Not saved, offline for now. Put offline_mode = true atop config.toml",
            ),
            Told::No => t(
                "오프라인 모드를 켜지 않음 (켜려면 config.toml 맨 위에 offline_mode = true)",
                "Offline mode stays off (offline_mode = true atop config.toml turns it on)",
            ),
            Told::Never => t(
                "다시 묻지 않음 (켜려면 config.toml 맨 위에 offline_mode = true)",
                "Not asked again (offline_mode = true atop config.toml turns it on)",
            ),
        }
    }
}

#[derive(Default)]
enum Step {
    #[default]
    No,
    /// To be asked, once nothing is in the way.
    Wanted,
    /// A worker looks if another hdir asks, since when.
    Asked(Instant, mpsc::Receiver<bool>),
    /// It is this one, since when.
    Ours(Instant),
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

    /// It is being looked up if another hdir asks, or an answer is written.
    #[cfg(test)]
    pub(super) fn offline_offer_waits(&self) -> bool {
        matches!(self.offline_offer.step, Step::Asked(..))
            || self.offline_offer.saved.is_some()
            || !self.offline_mode_written()
    }

    /// Settings read again took the place of the ones that were.
    pub(super) fn keep_offline_over_reload(&mut self) {
        let in_the_file = self.settings.offline;
        let held = &mut self.offline_offer.held;
        match *held {
            Held::No => {}
            Held::Unsaved if in_the_file => *held = Held::No,
            Held::Saved => {
                *held = Held::No;
                self.settings.offline = true;
            }
            Held::Saving | Held::Unsaved => self.settings.offline = true,
        }
    }

    /// Do `work`, which writes a file, on a thread of its own: no other task
    /// is to keep an answer waiting.
    pub(super) fn write_answer(&mut self, work: impl FnOnce() + Send + 'static) {
        let before = self.offline_offer.writing.take();
        self.offline_offer.writing = std::thread::Builder::new()
            .name("hdir-offline-answer".into())
            .spawn(move || {
                if let Some(before) = before {
                    let _ = before.join();
                }
                work();
            })
            .ok();
    }

    /// Nothing of what was answered is still to be written.
    pub(crate) fn offline_mode_written(&self) -> bool {
        (self.offline_offer.writing.as_ref()).is_none_or(|w| w.is_finished())
    }

    /// Wait (at most `max`) for that, before the program ends. `false` when
    /// it did not finish.
    pub(crate) fn flush_offline_mode(&mut self, max: Duration) -> bool {
        let start = Instant::now();
        while !self.offline_mode_written() {
            if start.elapsed() >= max {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }

    /// It is being written, or nobody has looked how that went.
    pub(crate) fn offline_mode_saving(&self) -> bool {
        self.offline_offer.saved.is_some()
    }

    /// Why the offline mode could not be written, where nothing told so yet:
    /// for the end of the program, after [`Self::flush_offline_mode`].
    pub(crate) fn offline_mode_unsaved(&mut self) -> Option<String> {
        self.offline_saved()?.err()
    }

    pub(super) fn tick_offline_offer(&mut self) -> bool {
        self.take_offline_saved() | self.ask_offline_mode()
    }

    fn ask_offline_mode(&mut self) -> bool {
        let mono = (self.mono)();
        if let Step::Asked(since, rx) = &self.offline_offer.step {
            self.offline_offer.step = match rx.try_recv() {
                Ok(true) => Step::Ours(mono),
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
        // (not over a check the person asked for, which tells how it went)
        let idle = self.update.as_ref().is_some_and(|u| {
            u.asked.is_none() && mono.saturating_duration_since(last) >= u.idle_wait
        });
        if !idle || !self.new_version_may_ask() || !window && self.status.is_some() {
            return false;
        }
        let ours = matches!(&self.offline_offer.step,
            Step::Ours(since) if mono.saturating_duration_since(*since) < OURS);
        if !ours {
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
        let (file, now) = (self.net_fails_file(), self.unix_now());
        self.write_answer(move || NetFails::new(file, false).asked(now));
        if window {
            let guard = update_glue::Unasked::new(self.mono_ms());
            self.dialog = Some((offline_question(), PendingAction::OfflineMode(guard)));
        } else {
            self.status = Some(Told::HowTo.text().into());
        }
        true
    }

    pub(super) fn answer_offline_mode(&mut self, answer: &DialogResult) {
        let answer = match answer {
            DialogResult::Chosen(0) => Answer::Yes,
            DialogResult::Chosen(2) => Answer::Never,
            _ => Answer::No,
        };
        if answer == Answer::Yes {
            self.offline_mode_chosen();
            return;
        }
        // (that it is a no was written as it was asked)
        if answer != Answer::No {
            let (file, now) = (self.net_fails_file(), self.unix_now());
            self.write_answer(move || NetFails::new(file, false).answered(answer, now));
        }
        let told = match answer {
            Answer::Never => Told::Never,
            _ => Told::No,
        };
        self.status = Some(told.text().into());
    }

    /// The person wants the offline mode on, in the question or in the
    /// settings window: nothing goes out from now on, whether it can be saved
    /// or not.
    pub(super) fn offline_mode_chosen(&mut self) {
        let (file, now) = (self.net_fails_file(), self.unix_now());
        self.write_answer(move || NetFails::new(file, false).answered(Answer::Yes, now));
        self.settings.offline = true;
        self.settle_offline();
        self.save_offline_mode();
        self.status = Some(Told::Saving.text().into());
    }

    /// The settings window has written it: the file is right again.
    pub(super) fn offline_mode_let_go(&mut self) {
        self.offline_offer.held = Held::No;
    }

    pub(crate) fn save_offline_mode(&mut self) {
        let (tx, rx) = mpsc::channel();
        self.offline_offer.held = Held::Saving;
        self.offline_offer.saved = Some(rx);
        match self.config_dir.clone() {
            Some(dir) => self.write_answer(move || {
                let _ = tx.send(config::save_offline(&dir));
            }),
            None => {
                let why = crate::i18n::t(
                    "설정 디렉터리를 알 수 없음",
                    "the config directory is not known",
                );
                let _ = tx.send(Err(why.into()));
            }
        }
    }

    /// How the write went, once: `None` while it runs, or where there is none.
    fn offline_saved(&mut self) -> Option<Result<(), String>> {
        let saved = match self.offline_offer.saved.as_ref()?.try_recv() {
            Ok(saved) => saved,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err(crate::i18n::t(
                "저장하는 스레드가 끝나 버림",
                "the thread that saves it ended",
            )
            .into()),
        };
        self.offline_offer.saved = None;
        Some(saved)
    }

    fn take_offline_saved(&mut self) -> bool {
        let Some(saved) = self.offline_saved() else {
            return false;
        };
        let told = match saved {
            Ok(()) => {
                let reloads = (self.task.as_ref())
                    .is_some_and(|task| matches!(task.kind, BgKind::ConfigReload));
                self.offline_offer.held = if reloads { Held::Saved } else { Held::No };
                Told::On
            }
            Err(why) => {
                self.offline_offer.held = Held::Unsaved;
                self.tell_failure(Failure::new(
                    crate::i18n::t("오프라인 모드 저장 실패", "Offline mode not saved"),
                    "offline_mode = true",
                    vec![why],
                ));
                Told::Unsaved
            }
        };
        self.status = Some(told.text().into());
        self.read_setting_win();
        true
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{Lang, with_lang};

    #[test]
    fn what_the_status_line_says_fits_in_80_columns() {
        for lang in [Lang::Ko, Lang::En] {
            with_lang(lang, || {
                for told in [
                    Told::HowTo,
                    Told::Saving,
                    Told::On,
                    Told::Unsaved,
                    Told::No,
                    Told::Never,
                ] {
                    let width = unicode_width::UnicodeWidthStr::width(told.text());
                    assert!(width < 79, "{width}: {}", told.text());
                }
            });
        }
    }
}
