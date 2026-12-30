//! Files that come from another program: pasted paths (a drop onto a
//! terminal) and files dropped onto the window. Both ask whether to copy or
//! move them into the active panel's folder.

use super::gather_glue::Gathered;
use super::*;
use crate::burst::{Filter, Step};
use crate::dragout::Source;
use crate::dropin::{self, Blocked};
use ratatui::crossterm::event::Event;
use std::cell::RefCell;

/// What the worker found, when all the paths are there.
type Found = Option<There>;

struct There {
    /// Each path with what it is.
    files: Vec<(PathBuf, SrcKind)>,
    /// Why the active folder cannot take them.
    blocked: Option<Blocked>,
}

/// What is at a path, if anything.
type KindOf = Arc<dyn Fn(&Path) -> Option<SrcKind> + Send + Sync>;

pub(super) struct Incoming {
    /// How the worker asks the disk (a test stands in a slow one).
    pub(super) kind_of: KindOf,
    check: Option<Check>,
    /// The terminal gives a paste as single keys and does not say so.
    pub(super) bare: bool,
    pub(super) gathered: Option<Gathered>,
    /// An event was handled since the last tick.
    mid_burst: bool,
    /// A worker has not come back: there is one at a time.
    out: Arc<AtomicBool>,
    /// When the last one was sent.
    sent: Option<Instant>,
    /// Keys a paste turned out to be, for the loop to feed back.
    pub(super) replay: Vec<Event>,
}

/// What a key met: no check of dropped paths, or one.
pub(super) enum Waited {
    No,
    /// The key came with the paste and waits with it.
    Kept,
    /// The check is given up.
    LetGo,
}

/// Do the paths exist? Asked on a worker: a mount may hang.
struct Check {
    rx: Receiver<Found>,
    /// The panels when it was asked.
    at: PanelsAt,
    /// The keys the paste is after all if they do not; `None` for a drop.
    typed: Option<Vec<Event>>,
    /// Keys that came along with the paste: no answers to the question, and
    /// typed after it when it is none.
    held: Vec<Event>,
    since: Instant,
    /// "Checking" has been said.
    said: bool,
}

/// A check this long says so.
const SAY_AFTER: Duration = Duration::from_secs(1);
/// And this long is given up: the paste is not typed either, which would
/// press keys on a panel long after it.
const GIVE_UP_AFTER: Duration = Duration::from_secs(5);

/// Said while a check is waited for.
fn checking() -> &'static str {
    crate::i18n::t("경로 확인 중…", "Checking the paths…")
}

/// The worker is back when this goes.
struct Out(Arc<AtomicBool>);

impl Drop for Out {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl Default for Incoming {
    fn default() -> Self {
        Incoming {
            kind_of: Arc::new(SrcKind::now),
            check: None,
            bare: cfg!(windows),
            gathered: None,
            mid_burst: false,
            out: Arc::default(),
            sent: None,
            replay: Vec::new(),
        }
    }
}

/// Why a panel of this kind takes no drop.
fn no_drop(source: Source) -> Option<&'static str> {
    let t = crate::i18n::t;
    Some(match source {
        Source::Local => return None,
        Source::Remote => t(
            "원격(SSH) 패널에는 끌어다 놓을 수 없습니다",
            "Nothing can be dropped onto a remote (SSH) panel",
        ),
        Source::Archive => t(
            "압축 파일 안에는 끌어다 놓을 수 없습니다",
            "Nothing can be dropped into an archive",
        ),
        Source::List => t(
            "찾기 결과 목록에는 끌어다 놓을 수 없습니다",
            "Nothing can be dropped onto a list of found files",
        ),
        Source::Trash => t(
            "휴지통 보기에는 끌어다 놓을 수 없습니다",
            "Nothing can be dropped into the trash view",
        ),
    })
}

/// `path` with the links above it resolved; the path itself stays a link if
/// it is one. Worker only.
fn real(path: &Path) -> PathBuf {
    let parent = path.parent().map(crate::platform::canonicalize);
    match (parent, path.file_name()) {
        (Some(Ok(parent)), Some(name)) => parent.join(name),
        _ => path.to_path_buf(),
    }
}

pub(super) fn not_now() -> String {
    crate::i18n::t(
        "끌어다 놓기: 먼저 열린 창이나 입력을 닫으세요",
        "Drop: close what is open first",
    )
    .into()
}

impl App {
    /// The keys are on a file panel: a paste may be a drop onto the terminal.
    pub fn takes_drop(&self) -> bool {
        !self.box_is_open()
            && self.cleanup.is_none()
            && matches!(
                self.dispatch_context(),
                Some(Context::Panel | Context::Trash)
            )
            && self.files_take_presses()
    }

    /// A paste that came in one piece.
    pub(super) fn take_paste(&mut self, text: &str) -> bool {
        if self.takes_theme() {
            self.paste_theme(text);
            return true;
        }
        if self.plugin_form_has_keys() {
            return self.paste_into_plugin_form(text);
        }
        if self.wants_paste() {
            return self.shell_paste(text);
        }
        // nothing may go before the one that is waited for
        if self.drop_is_checked() && self.takes_drop() {
            self.say_still_checking();
            return true;
        }
        let readings = match self.takes_drop() {
            true => dropin::readings(text, cfg!(windows)),
            false => Vec::new(),
        };
        if readings.is_empty() {
            self.type_paste(dropin::keys(text));
            return false;
        }
        self.check_paths(readings, Some(dropin::keys(text)))
    }

    /// Files dropped onto the window.
    pub fn dropped_files(&mut self, paths: Vec<PathBuf>) {
        if !self.takes_drop() {
            self.status = Some(not_now());
            return;
        }
        self.check_paths(vec![paths], None);
    }

    /// `true`: there is something to draw.
    pub(super) fn check_paths(
        &mut self,
        readings: Vec<Vec<PathBuf>>,
        typed: Option<Vec<Event>>,
    ) -> bool {
        if self.drop_is_checked() || !self.takes_new_check() {
            self.say_still_checking();
            return true;
        }
        self.incoming.out.store(true, Ordering::SeqCst);
        let out = Out(Arc::clone(&self.incoming.out));
        let (tx, rx) = mpsc::channel();
        // (a panel that takes nothing has no folder to ask the disk about)
        let dest = (no_drop(self.source_of(self.active)).is_none())
            .then(|| self.active_panel().cwd.clone());
        let kind_of = Arc::clone(&self.incoming.kind_of);
        let started = std::thread::Builder::new()
            .name("drop-check".into())
            .spawn(move || {
                let files: Option<Vec<_>> = readings.into_iter().find_map(|paths| {
                    paths
                        .into_iter()
                        .map(|p| kind_of(&p).map(|kind| (p, kind)))
                        .collect()
                });
                let found: Found = files.map(|files| {
                    let blocked = dest.and_then(|dest| {
                        let dest = crate::platform::canonicalize(&dest).unwrap_or(dest);
                        let sources: Vec<_> = (files.iter())
                            .map(|(p, kind)| (real(p), *kind == SrcKind::Dir))
                            .collect();
                        dropin::blocked(&dest, &sources)
                    });
                    There { files, blocked }
                });
                // (before the answer: the next one may come with it)
                drop(out);
                drop(tx.send(found));
            });
        match started {
            Ok(_) => {
                let at = self.panels_at();
                self.incoming.sent = Some((self.mono)());
                self.incoming.check = Some(Check {
                    rx,
                    at,
                    typed,
                    held: Vec::new(),
                    since: (self.mono)(),
                    said: false,
                });
                false
            }
            Err(e) => {
                self.status = Some(e.to_string());
                true
            }
        }
    }

    /// No worker is out looking for paths (one that was given up on may
    /// still be).
    pub(super) fn takes_new_check(&self) -> bool {
        !self.incoming.out.load(Ordering::SeqCst)
    }

    /// Why nothing more is taken: a worker is still out. Longer than a
    /// check is waited for, it is stuck.
    fn say_still_checking(&mut self) {
        let now = (self.mono)();
        let stuck = (self.incoming.sent)
            .is_some_and(|sent| now.saturating_duration_since(sent) >= GIVE_UP_AFTER);
        let why = match stuck {
            true => crate::i18n::t(
                "이전 경로 확인이 멈춰 있어 받지 않음 (응답 없는 드라이브)",
                "Not taken: an earlier path check is stuck (a drive that does not answer)",
            ),
            false => crate::i18n::t(
                "앞의 경로를 아직 확인하는 중이라 받지 않았습니다",
                "Not taken: earlier paths are still being checked",
            ),
        };
        self.status = Some(why.into());
    }

    pub(super) fn drop_is_checked(&self) -> bool {
        self.incoming.check.is_some()
    }

    /// A key while the paths are being looked for. One that came along with
    /// the paste is kept: it is not handled now. The user's own means that
    /// the wait has been too long: the question is let go.
    pub(super) fn key_while_checked(&mut self, key: KeyEvent) -> Waited {
        let pasted = self.key_is_pasted();
        let Some(check) = &mut self.incoming.check else {
            return Waited::No;
        };
        if pasted {
            check.held.push(Event::Key(key));
            return Waited::Kept;
        }
        self.incoming.check = None;
        Waited::LetGo
    }

    /// Said once that key has done its work, unless it had something to say.
    pub(super) fn say_paste_let_go(&mut self) {
        self.status.get_or_insert_with(|| {
            crate::i18n::t(
                "끌어다 놓은 경로를 아직 확인하지 못해 그만둡니다",
                "The dropped paths could not be checked yet: let go",
            )
            .into()
        });
    }

    /// One event of a burst, as the terminal's loop handles it; what a
    /// paste turned out to be is read next.
    pub fn handle_burst_event(
        &mut self,
        event: Event,
        burst: bool,
        filter: &RefCell<Filter<Event>>,
    ) -> Step {
        // (a click comes with its release)
        let (again, more) = {
            let filter = filter.borrow();
            (filter.was_replayed(), filter.has_more())
        };
        // one that was there before the last draw may still be alone
        let more = std::mem::replace(&mut self.incoming.mid_burst, true) || more;
        self.burst = (burst || again) && !matches!(event, Event::Mouse(_));
        let dirty = match !again && self.gathers(&event, more) {
            true => false,
            false => self.handle_event(event),
        };
        filter.borrow_mut().replay(self.take_replay());
        Step {
            dirty,
            stop: !self.running
                || self.has_pending_edit()
                || self.has_pending_shell()
                || self.has_pending_monitor()
                || self.has_pending_master()
                || self.has_pending_run(),
        }
    }

    /// [`App::tick`] as the terminal's loop does it.
    pub fn tick_for(&mut self, filter: &RefCell<Filter<Event>>) -> bool {
        self.incoming.mid_burst = false;
        let dirty = self.tick();
        filter.borrow_mut().replay(self.take_replay());
        dirty
    }

    /// Keys to be handled as typed now.
    pub fn take_replay(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.incoming.replay)
    }

    /// No answer yet: say so after a while, and give up after a longer one.
    fn wait_on(&mut self) -> bool {
        let now = (self.mono)();
        let Some(check) = &mut self.incoming.check else {
            return false;
        };
        let waited = now.saturating_duration_since(check.since);
        let why = if waited >= GIVE_UP_AFTER {
            self.incoming.check = None;
            crate::i18n::t(
                "경로를 확인하지 못해 붙여넣기(끌어다 놓기)를 무시합니다",
                "The paste or drop is ignored: its paths could not be checked",
            )
        } else if waited >= SAY_AFTER && !check.said {
            check.said = true;
            checking()
        } else {
            return false;
        };
        self.status = Some(why.into());
        true
    }

    pub(super) fn tick_drop(&mut self) -> bool {
        let Some(check) = &self.incoming.check else {
            return self.tick_gathered();
        };
        let found = match check.rx.try_recv() {
            Err(TryRecvError::Empty) => return self.wait_on(),
            Err(TryRecvError::Disconnected) => None,
            Ok(found) => found,
        };
        let Some(Check {
            at,
            typed,
            held,
            said,
            ..
        }) = self.incoming.check.take()
        else {
            return false;
        };
        // (the word about waiting is out of date)
        if said && self.status.as_deref() == Some(checking()) {
            self.status = None;
        }
        let same = self.takes_drop() && at == self.panels_at();
        match (found, typed) {
            (None, Some(mut keys)) if same => {
                keys.extend(held);
                self.type_paste(keys);
                false
            }
            (None, Some(_)) => {
                self.status = Some(not_now());
                true
            }
            (None, None) => {
                self.status = Some(
                    crate::i18n::t(
                        "끌어다 놓은 파일을 찾을 수 없습니다",
                        "The dropped files cannot be found",
                    )
                    .into(),
                );
                true
            }
            (Some(_), _) if !same => {
                self.status = Some(not_now());
                true
            }
            (Some(there), _) => {
                self.ask_drop(there);
                true
            }
        }
    }

    /// What the panel at `side` shows.
    pub(super) fn source_of(&self, side: usize) -> Source {
        if self.trash_views[side].is_some() {
            return Source::Trash;
        }
        match self.panels[side].location {
            Location::Local => Source::Local,
            Location::Remote(_) => Source::Remote,
            Location::Archive(_) => Source::Archive,
            Location::List(_) => Source::List,
        }
    }

    fn ask_drop(&mut self, There { files, blocked }: There) {
        if let Some(why) = no_drop(self.source_of(self.active)) {
            self.status = Some(why.into());
            return;
        }
        match blocked {
            Some(Blocked::Here) => {
                self.status = Some(
                    crate::i18n::t(
                        "이미 이 폴더에 있는 항목입니다",
                        "These are in this folder already",
                    )
                    .into(),
                );
                return;
            }
            Some(Blocked::IntoItself(folder)) => {
                let name = folder.file_name().unwrap_or(folder.as_os_str());
                let name = crate::search_view::clean(&name.to_string_lossy());
                self.status = Some(crate::tr!(
                    "폴더를 자신 안으로 넣을 수 없습니다: {name}",
                    "A folder cannot go into itself: {name}"
                ));
                return;
            }
            None => {}
        }
        // a folder and what is in it go once
        let kept = crate::feed::drop_nested(files.iter().map(|(p, _)| p.clone()).collect());
        if let Some(name) = crate::feed::same_name_clash(&kept) {
            let name = crate::search_view::clean(&name.to_string_lossy());
            self.status = Some(crate::tr!(
                "이름이 같은 항목이 둘 이상이라 한 폴더로 보낼 수 없음: {name} (하나씩 보내세요)",
                "Two items are named {name} and would land on each other: send them one at a time"
            ));
            return;
        }
        let files: Vec<_> = (files.into_iter())
            .filter(|(p, _)| kept.contains(p))
            .collect();
        const NAMED: usize = 5;
        let n = files.len();
        let folder = crate::search_view::escaped(&crate::platform::shown(&self.active_panel().cwd));
        let mut message = vec![
            crate::tr!("{n}개를 다음 폴더로:", "{n} item(s) into:"),
            folder,
        ];
        let first = message.len();
        message.extend(files.iter().take(NAMED).map(|(p, _)| {
            let name = p.file_name().unwrap_or(p.as_os_str());
            crate::search_view::clean(&name.to_string_lossy())
        }));
        if n > NAMED {
            message.push(crate::tr!("외 {}개", "and {} more", n - NAMED));
        }
        let lines = (1..first + n.min(NAMED)).collect();
        let options = vec![
            crate::i18n::t("복사(c)", "Copy (c)").to_string(),
            crate::i18n::t("이동(m)", "Move (m)").to_string(),
            crate::i18n::t("취소(n)", "Cancel (n)").to_string(),
        ];
        let dialog = Dialog::choice(
            crate::i18n::t("끌어다 놓기", "Dropped files"),
            message,
            options,
        )
        .cut_lines(lines);
        self.status = None;
        let at = self.panels_at();
        let ready = (self.mono)() + self.ask_guard;
        self.dialog = Some((dialog, PendingAction::Dropped { files, at, ready }));
    }

    pub(super) fn put_dropped(
        &mut self,
        kind: JobKind,
        files: Vec<(PathBuf, SrcKind)>,
        at: &PanelsAt,
    ) {
        if *at != self.panels_at() {
            self.status = Some(panels_changed_msg().into());
            return;
        }
        let dest = self.active_panel().cwd.clone();
        let sources = files.iter().map(|(p, _)| p.clone()).collect();
        self.put_local(kind, sources, dest, files);
    }
}
