//! The lines of the monitor's overview that are not sampled every second: OS
//! updates ([`crate::os_updates`]) and the sizes of the trash and Downloads
//! ([`crate::folder_sizes`]). Each is asked once on a worker; what it asks
//! stops when the window closes.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};

use unicode_width::UnicodeWidthStr;

use crate::folder_sizes::{self, Folder, Sizes};
use crate::i18n::t;
use crate::os_updates::{self, Found, Os};
use crate::packages_run::{LocalRunner, RemoteRunner, Runner};
use crate::session::RemoteSession;
use crate::ui::human_size;

/// An answer and when it came (seconds since 1970).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub found: Result<Found, String>,
    pub at: i64,
}

/// The last answer for each computer, for this run of hdir: a window opened
/// again does not ask again. Nothing of it is written to disk.
pub type Memory = Arc<Mutex<HashMap<String, Answer>>>;

pub type UpdateJob = Arc<dyn Fn(&AtomicBool) -> Result<Found, String> + Send + Sync>;
pub type SizeJob = Arc<dyn Fn(&AtomicBool) -> Sizes + Send + Sync>;

/// How the updates are learnt.
pub enum Updates {
    /// From what is on the machine: asked when the overview opens.
    Auto(UpdateJob),
    /// From the vendor's server: asked on a key only, never offline.
    Asked(UpdateJob),
    /// Cannot be learnt, and why.
    Never(String),
}

/// A job on its worker; dropping it tells the worker to stop.
struct Run<T> {
    rx: Receiver<T>,
    cancel: Arc<AtomicBool>,
}

impl<T> Drop for Run<T> {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
}

/// `readers` counts the workers still alive: quitting waits for them.
fn start<T: Send + 'static>(
    readers: &Arc<()>,
    job: impl FnOnce(&AtomicBool) -> T + Send + 'static,
) -> Run<T> {
    let (tx, rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let (stop, reader) = (Arc::clone(&cancel), Arc::clone(readers));
    std::thread::spawn(move || {
        let _reader = reader;
        let _ = tx.send(job(&stop));
    });
    Run { rx, cancel }
}

/// What a run sent; `Some(None)`: it ended without a word.
fn poll<T>(run: &mut Option<Run<T>>) -> Option<Option<T>> {
    let got = match run.as_ref()?.rx.try_recv() {
        Ok(v) => Some(v),
        Err(TryRecvError::Disconnected) => None,
        Err(TryRecvError::Empty) => return None,
    };
    *run = None;
    Some(got)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    NotAsked,
    Offline,
    Known(Answer),
}

pub struct Extra {
    updates: Updates,
    sizes: SizeJob,
    memory: Memory,
    /// Which computer the answers in `memory` are about.
    key: String,
    offline: bool,
    /// The settings are not known: no vendor is asked.
    blind: bool,
    readers: Arc<()>,
    /// The overview has been shown.
    entered: bool,
    state: State,
    asking: Option<Run<Result<Found, String>>>,
    seen: Option<Sizes>,
    counting: Option<Run<Sizes>>,
}

impl Extra {
    pub fn new(updates: Updates, sizes: SizeJob) -> Self {
        Extra {
            updates,
            sizes,
            memory: Memory::default(),
            key: String::new(),
            offline: false,
            blind: false,
            readers: Arc::default(),
            entered: false,
            state: State::NotAsked,
            asking: None,
            seen: None,
            counting: None,
        }
    }

    /// Keep the answers in `memory`, under `key`.
    pub fn remembering(mut self, memory: &Memory, key: impl Into<String>) -> Self {
        self.memory = Arc::clone(memory);
        self.key = key.into();
        self
    }

    pub fn offline(mut self, offline: bool) -> Self {
        self.offline = offline;
        self
    }

    /// The settings have not been read: what they allow is not known.
    pub fn blind(mut self, blind: bool) -> Self {
        self.blind = blind;
        self
    }

    /// The settings came (their `offline_mode` comes by
    /// [`set_offline`](Self::set_offline)).
    pub fn set_blind(&mut self, blind: bool) {
        self.blind = blind;
    }

    pub fn counted(mut self, readers: &Arc<()>) -> Self {
        self.readers = Arc::clone(readers);
        self
    }

    /// Those of this computer (nothing runs until [`enter`](Self::enter)).
    pub fn local() -> Self {
        let os = Os::current();
        let runner: Arc<dyn Runner> = Arc::new(LocalRunner::system());
        Self::new(
            local_updates(os, runner),
            Arc::new(folder_sizes::check_local),
        )
    }

    /// Those of a server.
    pub fn server(session: &Arc<RemoteSession>) -> Self {
        // no `sh`: a Windows server, or one that has SFTP only
        if session.is_sftp() {
            let why = t("sh가 없는 서버", "the server has no sh");
            let no = Folder::Unknown(why.into());
            let sizes = Sizes {
                trash: no.clone(),
                downloads: no,
            };
            return Self::new(
                Updates::Never(why.into()),
                Arc::new(move |_: &AtomicBool| sizes.clone()),
            );
        }
        let runner: Arc<dyn Runner> = Arc::new(RemoteRunner::new(Arc::clone(session)));
        let r = Arc::clone(&runner);
        Self::new(
            Updates::Auto(Arc::new(move |c: &AtomicBool| {
                os_updates::check_linux(&*r, c)
            })),
            Arc::new(move |c: &AtomicBool| folder_sizes::check_server(&*runner, c)),
        )
    }

    /// The overview shows: ask what has not been asked.
    pub fn enter(&mut self) {
        if std::mem::replace(&mut self.entered, true) {
            return;
        }
        self.count();
        self.state = self.resting();
        if matches!(self.updates, Updates::Auto(_)) && self.state == State::NotAsked {
            self.start_asking();
        }
    }

    /// What shows while nothing is asked.
    fn resting(&self) -> State {
        if self.offline && matches!(self.updates, Updates::Asked(_)) {
            return State::Offline;
        }
        let memory = self.memory.lock().unwrap_or_else(|e| e.into_inner());
        memory
            .get(&self.key)
            .cloned()
            .map_or(State::NotAsked, State::Known)
    }

    fn start_asking(&mut self) {
        let (Updates::Auto(job) | Updates::Asked(job)) = &self.updates else {
            return;
        };
        let job = Arc::clone(job);
        self.asking = Some(start(&self.readers, move |c| job(c)));
    }

    /// The update key. Why nothing is asked, when so.
    pub fn ask(&mut self) -> Option<String> {
        match &self.updates {
            Updates::Never(why) => Some(why.clone()),
            Updates::Asked(_) if self.blind => Some(
                t(
                    "설정을 읽는 중이라 업데이트를 확인하지 않음",
                    "still reading the settings: updates are not checked",
                )
                .into(),
            ),
            Updates::Asked(_) if self.offline => Some(crate::config::offline_msg(t(
                "업데이트를 확인하지 않음",
                "updates are not checked",
            ))),
            _ => {
                if self.asking.is_none() {
                    self.start_asking();
                }
                None
            }
        }
    }

    /// Count the folders again (one still counting is stopped).
    pub fn count(&mut self) {
        let job = Arc::clone(&self.sizes);
        self.seen = None;
        self.counting = Some(start(&self.readers, move |c| job(c)));
    }

    /// `offline_mode` was changed while the window is open.
    pub fn set_offline(&mut self, offline: bool) {
        if self.offline == offline {
            return;
        }
        self.offline = offline;
        if matches!(self.updates, Updates::Asked(_)) && self.entered {
            self.asking = None;
            self.state = self.resting();
        }
    }

    /// Take what the workers sent; true when something changed.
    pub fn tick(&mut self) -> bool {
        let mut changed = false;
        if let Some(got) = poll(&mut self.asking) {
            let found = got.unwrap_or_else(|| Err(stopped()));
            let answer = Answer {
                found,
                at: crate::trash::now_secs(),
            };
            // a failure to read this machine is tried again next time
            if answer.found.is_ok() || matches!(self.updates, Updates::Asked(_)) {
                let mut memory = self.memory.lock().unwrap_or_else(|e| e.into_inner());
                memory.insert(self.key.clone(), answer.clone());
            }
            self.state = State::Known(answer);
            changed = true;
        }
        if let Some(got) = poll(&mut self.counting) {
            self.seen = Some(got.unwrap_or_else(|| {
                let no = Folder::Unknown(stopped());
                Sizes {
                    trash: no.clone(),
                    downloads: no,
                }
            }));
            changed = true;
        }
        changed
    }

    /// The lines for a width of `w` columns (one too long for it is cut by
    /// the caller).
    pub fn lines(&self, w: usize) -> Vec<String> {
        if !self.entered {
            return Vec::new();
        }
        let label = t("OS 업데이트", "OS updates");
        let (main, mut rest) = self.update_text();
        let head = format!("{label}: {main}");
        let mut out = Vec::new();
        if rest.is_empty() {
            out.push(head);
        } else {
            let tail = std::mem::take(&mut rest).join(" · ");
            let whole = format!("{head} · {tail}");
            if whole.width() <= w {
                out.push(whole);
            } else {
                out.push(head);
                out.push(format!("  {tail}"));
            }
        }
        let folder = |label: &str, f: Option<&Folder>, unit: (&str, &str)| {
            let text = f.map_or_else(
                || t("계산 중…", "counting…").to_string(),
                |f| folder_text(f, unit),
            );
            format!("{label}: {text}")
        };
        out.push(folder(
            t("휴지통", "Trash"),
            self.seen.as_ref().map(|s| &s.trash),
            ("개", "items"),
        ));
        out.push(folder(
            t("다운로드", "Downloads"),
            self.seen.as_ref().map(|s| &s.downloads),
            ("개", "files"),
        ));
        out
    }

    /// What is said of the updates, and what goes with it.
    fn update_text(&self) -> (String, Vec<String>) {
        let unknown = |why: &str| crate::tr!("알 수 없음 ({why})", "unknown ({why})");
        if let Updates::Never(why) = &self.updates {
            return (unknown(why), Vec::new());
        }
        if self.asking.is_some() {
            return (t("확인 중…", "checking…").into(), Vec::new());
        }
        let answer = match &self.state {
            State::NotAsked if self.blind && matches!(self.updates, Updates::Asked(_)) => {
                let wait = t("설정을 읽는 중", "still reading the settings");
                return (wait.into(), Vec::new());
            }
            State::NotAsked => {
                let ask = t("u를 눌러 확인", "press u to check");
                return (ask.into(), Vec::new());
            }
            State::Offline => {
                let off = t(
                    "오프라인 모드라 확인하지 않음",
                    "not checked in the offline mode",
                );
                return (off.into(), Vec::new());
            }
            State::Known(answer) => answer,
        };
        let when = crate::trash::format_local(answer.at);
        let checked = crate::tr!("확인 {when}", "checked {when}");
        let found = match &answer.found {
            Ok(found) => found,
            Err(why) => return (unknown(why), vec![checked]),
        };
        let n = found.count;
        let main = match (n, found.security) {
            (0, _) => t("없음", "none").to_string(),
            (_, Some(s)) => crate::tr!("{n}개 (보안 {s}개)", "{n} ({s} security)"),
            (_, None) => crate::tr!("{n}개 (보안 여부 모름)", "{n} (security ones not told)"),
        };
        let mut rest = Vec::new();
        match found.index {
            Some(Some(0)) => rest.push(t("색인: 오늘", "index of today").to_string()),
            Some(Some(d)) => rest.push(crate::tr!("색인: {d}일 전", "index {d} days old")),
            Some(None) => {
                rest.push(t("색인이 오래됐을 수 있음", "the index may be old").to_string())
            }
            None => {}
        }
        rest.push(checked);
        (main, rest)
    }
}

fn stopped() -> String {
    t("확인이 중단됨", "the check stopped").into()
}

/// `1.2G (340개)`; `≥` and a word when there is more.
fn folder_text(f: &Folder, unit: (&str, &str)) -> String {
    match f {
        Folder::Missing => t("없음", "none").into(),
        Folder::Unknown(why) => why.clone(),
        &Folder::Size {
            bytes,
            count,
            partial,
            away,
        } => {
            let more = if partial { "≥" } else { "" };
            let count = crate::props_count::grouped(count);
            let count = if crate::i18n::t("ko", "en") == "ko" {
                format!("{more}{count}{}", unit.0)
            } else {
                format!("{more}{count} {}", unit.1)
            };
            let text = format!("{more}{} ({count})", human_size(bytes));
            if away {
                let left = t(
                    "일부만 셈 (내려받지 않은 폴더 제외)",
                    "partial (folders not downloaded left out)",
                );
                format!("{text} · {left}")
            } else if partial {
                format!("{text} · {}", t("일부만 셈", "partial"))
            } else {
                text
            }
        }
    }
}

/// How the updates of this computer are learnt.
fn local_updates(os: Os, r: Arc<dyn Runner>) -> Updates {
    match os {
        Os::Linux => Updates::Auto(Arc::new(move |c: &AtomicBool| {
            os_updates::check_linux(&*r, c)
        })),
        Os::Mac => Updates::Asked(Arc::new(move |c: &AtomicBool| {
            os_updates::check_mac(&*r, c)
        })),
        Os::Windows => Updates::Asked(Arc::new(move |c: &AtomicBool| {
            os_updates::check_windows(&*r, c)
        })),
        Os::Other => Updates::Never(t("지원하지 않는 시스템", "not supported here").into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::time::{Duration, Instant};

    fn wait(what: &str, mut ok: impl FnMut() -> bool) {
        let until = Instant::now() + Duration::from_secs(10);
        while !ok() {
            assert!(Instant::now() < until, "{what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn found(count: usize, security: usize) -> Found {
        Found {
            count,
            security: Some(security),
            index: None,
        }
    }

    fn sizes() -> (SizeJob, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let c = Arc::clone(&calls);
        let job: SizeJob = Arc::new(move |_: &AtomicBool| {
            c.fetch_add(1, Ordering::SeqCst);
            Sizes {
                trash: Folder::Size {
                    bytes: 1 << 30,
                    count: 340,
                    partial: false,
                    away: false,
                },
                downloads: Folder::Size {
                    bytes: 5 << 30,
                    count: 1203,
                    partial: true,
                    away: false,
                },
            }
        });
        (job, calls)
    }

    fn job(answer: Result<Found, String>) -> (UpdateJob, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let c = Arc::clone(&calls);
        let job: UpdateJob = Arc::new(move |_: &AtomicBool| {
            c.fetch_add(1, Ordering::SeqCst);
            answer.clone()
        });
        (job, calls)
    }

    fn settle(x: &mut Extra) {
        wait("answers", || {
            x.tick();
            x.asking.is_none() && x.counting.is_none()
        });
    }

    fn text(x: &Extra) -> String {
        x.lines(200).join("\n")
    }

    #[test]
    fn what_is_on_the_machine_is_asked_on_entering_once() {
        let (u, asked) = job(Ok(found(12, 3)));
        let (s, counted) = sizes();
        let mut x = Extra::new(Updates::Auto(u), s);
        assert!(x.lines(80).is_empty(), "not before the overview shows");
        x.enter();
        x.enter();
        settle(&mut x);
        let out = text(&x);
        assert!(out.contains("12") && out.contains('3'), "{out}");
        assert!(
            out.contains(&human_size(1 << 30)) && out.contains("340"),
            "{out}"
        );
        assert!(out.contains("1,203") && out.contains('≥'), "{out}");
        assert_eq!(
            (asked.load(Ordering::SeqCst), counted.load(Ordering::SeqCst)),
            (1, 1)
        );
        x.count();
        assert!(text(&x).contains("counting") || text(&x).contains("계산 중"));
        settle(&mut x);
        assert_eq!(counted.load(Ordering::SeqCst), 2);
        assert_eq!(x.ask(), None, "the key reads the index again");
        settle(&mut x);
        assert_eq!(asked.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_vendor_is_asked_on_the_key_only_and_the_answer_is_remembered() {
        let memory = Memory::default();
        let (u, asked) = job(Ok(found(2, 0)));
        let make = |u: &UpdateJob| {
            Extra::new(Updates::Asked(Arc::clone(u)), sizes().0).remembering(&memory, "here")
        };
        let mut x = make(&u);
        x.enter();
        settle(&mut x);
        assert_eq!(asked.load(Ordering::SeqCst), 0);
        assert!(text(&x).contains("u"), "{}", text(&x));
        assert_eq!(x.ask(), None);
        assert!(text(&x).contains("checking") || text(&x).contains("확인 중"));
        settle(&mut x);
        let first = text(&x);
        let mut again = make(&u);
        again.enter();
        settle(&mut again);
        assert_eq!(text(&again), first);
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        // another computer has its own
        let mut other = Extra::new(Updates::Asked(u), sizes().0).remembering(&memory, "there");
        other.enter();
        assert!(!text(&other).contains("checked") && !text(&other).contains("확인 20"));
    }

    #[test]
    fn a_failed_read_of_the_machine_is_not_remembered_but_a_vendor_s_is() {
        for (auto, again) in [(true, 2), (false, 1)] {
            let memory = Memory::default();
            let (u, asked) = job(Err("까닭 why".into()));
            for _ in 0..2 {
                let how = if auto {
                    Updates::Auto(Arc::clone(&u))
                } else {
                    Updates::Asked(Arc::clone(&u))
                };
                let mut x = Extra::new(how, sizes().0).remembering(&memory, "");
                x.enter();
                if !auto && asked.load(Ordering::SeqCst) == 0 {
                    x.ask();
                }
                settle(&mut x);
                assert!(text(&x).contains("까닭 why"), "{}", text(&x));
            }
            assert_eq!(asked.load(Ordering::SeqCst), again, "{auto}");
        }
    }

    #[test]
    fn offline_no_vendor_is_asked_but_the_machine_is_still_read() {
        let (u, asked) = job(Ok(found(1, 0)));
        let mut x = Extra::new(Updates::Asked(Arc::clone(&u)), sizes().0).offline(true);
        x.enter();
        let why = x.ask().expect("why not");
        assert!(why.contains("offline_mode"), "{why}");
        settle(&mut x);
        assert_eq!(asked.load(Ordering::SeqCst), 0);
        let out = text(&x);
        assert!(out.contains("offline") || out.contains("오프라인"), "{out}");
        x.set_offline(false);
        assert_eq!(x.ask(), None);
        settle(&mut x);
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        let mut local = Extra::new(Updates::Auto(u), sizes().0).offline(true);
        local.enter();
        settle(&mut local);
        assert_eq!(asked.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn closing_stops_what_runs_and_so_does_the_offline_mode() {
        let stopped = Arc::new(AtomicUsize::new(0));
        let s = Arc::clone(&stopped);
        let slow: UpdateJob = Arc::new(move |c: &AtomicBool| {
            while !c.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(2));
            }
            s.fetch_add(1, Ordering::SeqCst);
            Err("stopped".into())
        });
        let readers = Arc::new(());
        let mut x = Extra::new(Updates::Asked(Arc::clone(&slow)), sizes().0).counted(&readers);
        x.enter();
        x.ask();
        x.set_offline(true);
        wait("stopped by the offline mode", || {
            stopped.load(Ordering::SeqCst) == 1
        });
        x.set_offline(false);
        x.ask();
        drop(x);
        wait("stopped by closing", || stopped.load(Ordering::SeqCst) == 2);
        wait("readers gone", || Arc::strong_count(&readers) == 1);
    }

    #[test]
    fn a_long_line_goes_on_below_and_the_index_is_said_to_be_old() {
        let mut f = found(12, 3);
        f.index = Some(Some(9));
        let mut x = Extra::new(Updates::Auto(job(Ok(f)).0), sizes().0);
        x.enter();
        settle(&mut x);
        assert_eq!(x.lines(200).len(), 3);
        let narrow = x.lines(30);
        assert_eq!(narrow.len(), 4, "{narrow:?}");
        assert!(narrow[1].contains('9'), "{narrow:?}");
    }

    #[test]
    fn nothing_pending_and_no_way_to_know_are_said() {
        let mut x = Extra::new(Updates::Auto(job(Ok(found(0, 0))).0), sizes().0);
        x.enter();
        settle(&mut x);
        assert!(x.lines(200)[0].contains("none") || x.lines(200)[0].contains("없음"));
        let mut x = Extra::new(Updates::Never("왜 because".into()), sizes().0);
        x.enter();
        assert!(x.lines(200)[0].contains("왜 because"));
        assert_eq!(x.ask().as_deref(), Some("왜 because"));
    }

    #[test]
    fn while_the_settings_are_not_read_no_vendor_is_asked() {
        let (u, asked) = job(Ok(found(1, 0)));
        let mut x = Extra::new(Updates::Asked(u), sizes().0).blind(true);
        x.enter();
        let why = x.ask().expect("why not");
        assert!(why.contains("설정") || why.contains("settings"), "{why}");
        assert!(text(&x).contains("설정") || text(&x).contains("settings"));
        settle(&mut x);
        assert_eq!(asked.load(Ordering::SeqCst), 0);
        x.set_blind(false);
        assert_eq!(x.ask(), None);
        settle(&mut x);
        assert_eq!(asked.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn folders_left_out_are_said() {
        let size = Folder::Size {
            bytes: 1,
            count: 2,
            partial: true,
            away: true,
        };
        let out = folder_text(&size, ("개", "files"));
        assert!(
            out.contains("내려받지") || out.contains("downloaded"),
            "{out}"
        );
    }

    #[test]
    fn only_linux_is_read_without_being_asked() {
        let kind = |os| match local_updates(os, Arc::new(crate::packages_run::Unavailable)) {
            Updates::Auto(_) => "auto",
            Updates::Asked(_) => "asked",
            Updates::Never(_) => "never",
        };
        assert_eq!(kind(Os::Linux), "auto");
        assert_eq!(kind(Os::Mac), "asked");
        assert_eq!(kind(Os::Windows), "asked");
        assert_eq!(kind(Os::Other), "never");
    }
}
