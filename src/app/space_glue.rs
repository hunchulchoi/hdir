//! The window that tells that Downloads or the trash has grown, or that the
//! disk is nearly full (HDIR-528). What is looked at, and when, is
//! [`crate::space`]; it runs on a worker. The window comes by itself, so it
//! waits for a quiet moment as the one about a new version does, and only one
//! of the hdir that run shows it.

use super::*;
use crate::cleanup_view::CleanupView;
use crate::space::{self, Env, Found, Over, SpaceConfig, What, Why};
use std::sync::mpsc::TryRecvError;

/// Not while hdir is just starting.
const BEGIN_AFTER: Duration = Duration::from_secs(10);
/// So long may the counting take; what is counted until then is told.
const LOOK_MAX: Duration = Duration::from_secs(120);
/// And then so long until it is given up: a disk does not answer.
const GIVE_UP: Duration = Duration::from_secs(30);
/// So long without a key or the mouse, and the window comes between nothing.
const IDLE: Duration = Duration::from_secs(2);
/// So old may the sizes be that are told: it may have waited behind a job.
const FRESH: Duration = Duration::from_secs(300);
/// So long is it this hdir that tells, from when it asked for that.
const OURS: Duration = Duration::from_secs(space::CLAIM_SECS);

/// The letters of its buttons.
pub(super) const LETTERS: &str = "dtln";

pub(super) struct SpaceNotice {
    env: Arc<Env>,
    step: Step,
    /// Unix seconds of the next look; 0: now.
    next: u64,
    /// Why the next look, or the one under way, is made.
    why: Why,
    /// The settings of the last tick; `None`: there was none.
    config: Option<SpaceConfig>,
    /// There is a Downloads folder; its paths while nobody opened it yet.
    downloads: bool,
    unopened: Vec<PathBuf>,
    since: Instant,
    pub(super) begin_after: Duration,
    pub(super) idle_wait: Duration,
    /// What was turned off in the window, and config.toml may not say yet.
    never: Vec<What>,
    /// How the write of that went.
    saved: Option<mpsc::Receiver<Result<(), String>>>,
    /// It is in the file. The next settings may have been read before.
    written: bool,
    /// Each worker holds it: one that hangs is not joined by another.
    busy: Arc<()>,
}

/// What a look brought, when.
#[derive(Clone, Copy)]
struct Seen {
    found: Found,
    at: Instant,
}

enum Step {
    No,
    Looking(Look),
    /// To be told, once nothing is in the way.
    Wanted(Seen),
    /// A worker looks if another hdir tells it, since when.
    Asked(Seen, Instant, mpsc::Receiver<bool>),
    /// It is this one, since when.
    Ours(Seen, Instant),
}

struct Look {
    rx: mpsc::Receiver<space::Report>,
    cancel: Arc<AtomicBool>,
    since: Instant,
}

/// One that is not waited for any more stops.
impl Drop for Look {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Button {
    Downloads,
    Trash,
    Later,
    Never,
}

/// The window, as it was asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaceAsk {
    buttons: Vec<Button>,
    whats: Vec<What>,
    pub(super) guard: update_glue::Unasked,
}

impl App {
    /// For the real program; `new` leaves it off, so tests never look at the
    /// real trash.
    pub fn enable_space_notice(&mut self, env: Env) {
        self.space = Some(Box::new(SpaceNotice {
            env: Arc::new(env),
            step: Step::No,
            next: 0,
            why: Why::Due,
            config: None,
            downloads: false,
            unopened: Vec::new(),
            since: (self.mono)(),
            begin_after: BEGIN_AFTER,
            idle_wait: IDLE,
            never: Vec::new(),
            saved: None,
            written: false,
            busy: Arc::new(()),
        }));
    }

    /// A worker is at it.
    #[cfg(test)]
    pub(super) fn space_waits(&self) -> bool {
        (self.space.as_ref()).is_some_and(|s| {
            matches!(s.step, Step::Looking(_) | Step::Asked(..)) || s.saved.is_some()
        }) || !self.offline_mode_written()
    }

    pub(super) fn tick_space(&mut self) -> bool {
        self.take_space_saved() | self.look_at_space() | self.show_space()
    }

    /// Start a look, or take what one brought.
    fn look_at_space(&mut self) -> bool {
        let (mono, now) = ((self.mono)(), self.unix_now());
        let config = self.settings.space;
        let opened = self.downloads_opened();
        let (running, known) = (self.running, self.settings.space_known);
        let Some(s) = self.space.as_mut() else {
            return false;
        };
        if !known {
            // (nor is it compared with what is wanted once the file is mended)
            s.step = Step::No;
            return false;
        }
        if let Some(old) = s.config.replace(config)
            && config.asks_more(&old)
        {
            // the person wants to know now
            s.step = Step::No;
            (s.next, s.why) = (0, Why::Changed);
        }
        if !config.any() {
            s.step = Step::No;
            return false;
        }
        match &s.step {
            Step::Looking(look) => {
                let took = mono.saturating_duration_since(look.since);
                match look.rx.try_recv() {
                    Ok(report) => {
                        s.next = report.next;
                        s.downloads = report.downloads;
                        s.unopened = report.unopened;
                        s.step = match report.found {
                            Some(found) => Step::Wanted(Seen {
                                found,
                                at: look.since,
                            }),
                            None => {
                                s.why = Why::Due;
                                Step::No
                            }
                        };
                    }
                    Err(TryRecvError::Empty) if took < LOOK_MAX => {}
                    Err(TryRecvError::Empty) if took < LOOK_MAX + GIVE_UP => {
                        look.cancel.store(true, Ordering::Relaxed);
                    }
                    Err(_) => {
                        s.next = now.saturating_add(space::DAY);
                        s.why = Why::Due;
                        s.step = Step::No;
                    }
                }
            }
            Step::No => {
                if opened {
                    s.unopened.clear();
                    (s.next, s.why) = (0, Why::Opened);
                }
                let due = now >= s.next || space::clock_went_back(now, s.next);
                let begun = mono.saturating_duration_since(s.since) >= s.begin_after;
                let free = Arc::strong_count(&s.busy) == 1;
                if due && begun && running && free {
                    let (tx, rx) = mpsc::channel();
                    let cancel = Arc::new(AtomicBool::new(false));
                    let (env, flag, why) = (Arc::clone(&s.env), Arc::clone(&cancel), s.why);
                    let busy = Arc::clone(&s.busy);
                    // without a thread the receiver says so on the next tick
                    drop(
                        std::thread::Builder::new()
                            .name("hdir-space".into())
                            .spawn(move || {
                                let report = space::look(&env, &config, why, now, &flag);
                                drop(busy);
                                tx.send(report)
                            }),
                    );
                    let since = mono;
                    s.step = Step::Looking(Look { rx, cancel, since });
                }
            }
            _ => {}
        }
        false
    }

    /// Downloads, or a folder in it, is on the screen and was read.
    fn downloads_opened(&self) -> bool {
        let paths = self.space.as_ref().map_or(&[][..], |s| &s.unopened);
        if paths.is_empty() {
            return false;
        }
        let shown = |p: &Panel| {
            !p.location.is_remote()
                && p.loading.is_none()
                && p.error.is_none()
                && paths.iter().any(|f| p.cwd.starts_with(f))
        };
        self.panels.iter().any(shown)
            || (self.cleanup.as_ref().and_then(CleanupView::read))
                .is_some_and(|root| paths.iter().any(|f| root == f))
    }

    /// The window, once nothing else is open, runs or is being typed.
    fn show_space(&mut self) -> bool {
        let (mono, now) = ((self.mono)(), self.unix_now());
        let config = self.settings.space;
        let last = self.last_input.unwrap_or(self.mono_epoch);
        let quiet = mono.saturating_duration_since(last);
        let Some(s) = self.space.as_mut() else {
            return false;
        };
        if let Step::Asked(seen, since, rx) = &s.step {
            s.step = match rx.try_recv() {
                Ok(true) => Step::Ours(*seen, *since),
                Err(TryRecvError::Empty) => return false,
                // another one told it: it says until when, a look asks that
                _ => {
                    s.next = now.saturating_add(space::CLAIM_SECS);
                    s.why = Why::Due;
                    Step::No
                }
            };
        }
        let (seen, ours) = match &s.step {
            Step::Wanted(seen) => (*seen, false),
            Step::Ours(seen, since) => (*seen, mono.saturating_duration_since(*since) < OURS),
            _ => return false,
        };
        let over = space::over(&seen.found, &config);
        if over.is_empty() {
            s.step = Step::No;
            s.why = Why::Due;
            return false;
        }
        let (file, why) = (s.env.file.clone(), s.why);
        let folder = s.downloads;
        if quiet < s.idle_wait || !self.new_version_may_ask() {
            return false;
        }
        let Some(s) = self.space.as_mut() else {
            return false;
        };
        if mono.saturating_duration_since(seen.at) >= FRESH {
            // look again, for the same reason
            s.step = Step::No;
            s.next = 0;
            return false;
        }
        if !ours {
            let (tx, rx) = mpsc::channel();
            let busy = Arc::clone(&s.busy);
            // without a thread the receiver says so on the next tick
            drop(
                std::thread::Builder::new()
                    .name("hdir-space-claim".into())
                    .spawn(move || {
                        let ours = space::claim(&file, now, why);
                        drop(busy);
                        tx.send(ours)
                    }),
            );
            s.step = Step::Asked(seen, mono, rx);
            return false;
        }
        s.step = Step::No;
        (s.next, s.why) = (now.saturating_add(space::WEEK), Why::Due);
        self.write_answer(move || space::told(&file, now));
        let ways = self
            .settings
            .leader
            .path_text(Context::Panel, Action::Settings);
        let guard = update_glue::Unasked::new(self.mono_ms());
        let (dialog, buttons) = question(&over, &config, folder, ways.as_deref());
        let whats = over.iter().map(Over::what).collect();
        let ask = SpaceAsk {
            buttons,
            whats,
            guard,
        };
        self.dialog = Some((dialog, PendingAction::Space(ask)));
        true
    }

    pub(super) fn answer_space(&mut self, ask: SpaceAsk, answer: &DialogResult) {
        let button = match answer {
            DialogResult::Chosen(i) => ask.buttons.get(*i).copied(),
            _ => None,
        };
        match button.unwrap_or(Button::Later) {
            Button::Downloads => self.panel_action(Action::CleanDownloads),
            Button::Trash => self.panel_action(Action::TrashView),
            Button::Later => {
                self.status = Some(
                    crate::i18n::t(
                        "7일 뒤에 다시 알림 (설정: 용량 알림)",
                        "You will be told again in 7 days (Settings: Space notices)",
                    )
                    .into(),
                );
            }
            Button::Never => self.space_off(&ask.whats),
        }
    }

    /// Off for good, in the settings: the window for them turns it on again.
    fn space_off(&mut self, whats: &[What]) {
        for what in whats {
            self.settings.space.turn_off(*what);
        }
        let (tx, rx) = mpsc::channel();
        if let Some(s) = self.space.as_mut() {
            s.config = Some(self.settings.space);
            s.never.extend_from_slice(whats);
            s.saved = Some(rx);
            s.written = false;
        }
        let whats = whats.to_vec();
        match self.config_dir.clone() {
            Some(dir) => self.write_answer(move || {
                let _ = tx.send(config::save_space_off(&dir, &whats));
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

    /// Settings read again took the place of the ones that were.
    pub(super) fn keep_space_over_reload(&mut self) {
        let Some(s) = self.space.as_mut().filter(|s| !s.never.is_empty()) else {
            return;
        };
        let in_the_file = self.settings.space;
        for what in &s.never {
            self.settings.space.turn_off(*what);
        }
        if s.written {
            s.never.clear();
            // it may have been read before the write: the next one was not
            self.config_reread |= in_the_file != self.settings.space;
        }
    }

    /// `key` of `[space_notice]` was picked in the settings: for what it is
    /// about, the file says what counts.
    pub(super) fn space_as_set(&mut self, key: &str) {
        if let Some(s) = self.space.as_mut() {
            s.never.retain(|what| !key.starts_with(what.key()));
        }
    }

    /// What is off in this run only, whatever the file says.
    pub(super) fn space_off_for_now(&self, key: &str) -> bool {
        (self.space.as_ref()).is_some_and(|s| s.never.iter().any(|w| w.key() == key))
    }

    /// Why an answer could not be written, where nothing told so yet: for
    /// the end of the program, after [`Self::flush_offline_mode`].
    pub(crate) fn space_unsaved(&mut self) -> Option<String> {
        self.space_saved()?.err()
    }

    fn space_saved(&mut self) -> Option<Result<(), String>> {
        let s = self.space.as_mut()?;
        let saved = match s.saved.as_ref()?.try_recv() {
            Ok(saved) => saved,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err(crate::i18n::t(
                "저장하는 스레드가 끝나 버림",
                "the thread that saves it ended",
            )
            .into()),
        };
        s.saved = None;
        s.written = saved.is_ok();
        Some(saved)
    }

    fn take_space_saved(&mut self) -> bool {
        let Some(saved) = self.space_saved() else {
            return false;
        };
        self.status = Some(match saved {
            Ok(()) => crate::i18n::t(
                "다시 알리지 않음 (켜려면 설정: 용량 알림)",
                "It will not be told again (Settings: Space notices turns it on)",
            )
            .into(),
            Err(why) => {
                self.tell_failure(Failure::new(
                    crate::i18n::t("용량 알림 설정 저장 실패", "Space notices not saved"),
                    "[space_notice]",
                    vec![why],
                ));
                crate::i18n::t(
                    "저장 못 함: 이번 실행에서만 알리지 않음",
                    "Not saved: it is not told in this run only",
                )
                .into()
            }
        });
        self.read_setting_win();
        true
    }
}

/// `folder`: there is a Downloads folder. `settings`: the keys of the window
/// for the settings.
fn question(
    over: &[Over],
    config: &SpaceConfig,
    folder: bool,
    settings: Option<&str>,
) -> (Dialog, Vec<Button>) {
    use crate::ui::human_size as human;
    let t = crate::i18n::t;
    let size = |s: &space::Size| match s.whole {
        true => human(s.bytes),
        false => crate::tr!("{} 이상", "over {}", human(s.bytes)),
    };
    let mut lines: Vec<String> = (over.iter())
        .map(|o| match o {
            Over::Downloads(s) => crate::tr!(
                "다운로드 폴더: {} (기준 {}G)",
                "Downloads: {} (limit {}G)",
                size(s),
                config.downloads_gb
            ),
            Over::Trash(s) => crate::tr!(
                "휴지통: {} (기준 {}G)",
                "Trash: {} (limit {}G)",
                size(s),
                config.trash_gb
            ),
            Over::Disk { free, all } => crate::tr!(
                "디스크: {} 중 {} 남음 (기준 {}%)",
                "Disk: of {}, {} left (limit {}%)",
                human(*all),
                human(*free),
                config.disk_free_percent
            ),
        })
        .collect();
    lines.push(String::new());
    lines.push(
        t(
            "정리는 목록을 보고 직접 고릅니다. 저절로 지우지 않습니다.",
            "You pick from a list what goes. Nothing is deleted by itself.",
        )
        .into(),
    );
    let place = t("설정의 용량 알림", "Space notices in the settings");
    lines.push(match settings {
        Some(keys) => crate::tr!(
            "기준 바꾸기, 끄기: {place} ({keys})",
            "To change the limits or turn it off: {place} ({keys})"
        ),
        None => crate::tr!(
            "기준 바꾸기, 끄기: {place}",
            "To change the limits or turn it off: {place}"
        ),
    });
    let has = |what| over.iter().any(|o| o.what() == what);
    let full = has(What::Disk);
    let mut buttons = Vec::new();
    if has(What::Downloads) || full && folder {
        buttons.push(Button::Downloads);
    }
    if has(What::Trash) || full {
        buttons.push(Button::Trash);
    }
    let later = buttons.len();
    buttons.extend([Button::Later, Button::Never]);
    let label = |b: &Button| {
        match b {
            Button::Downloads => t("다운로드 정리(d)", "Downloads"),
            Button::Trash => t("휴지통 열기(t)", "Trash"),
            Button::Later => t("나중에(l)", "Later"),
            Button::Never => t("다시 알리지 않기(n)", "Never again"),
        }
        .to_string()
    };
    let options = buttons.iter().map(label).collect();
    let title = t("용량 알림", "Space");
    // it comes by itself: an Enter meant for something else is "later"
    let dialog = Dialog::choice_with_default(title, lines, options, later);
    (dialog, buttons)
}
