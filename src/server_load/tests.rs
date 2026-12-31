use super::*;
use crate::session::CmdOutput;
use crate::testutil::{FakeCmd, fail, ok, session, session_mode};
use crate::top_load::Form;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// `/proc/stat` and `/proc/meminfo` in short: `busy` of `total`, and a memory
/// that is filled to 40 percent.
fn answer(busy: u64, total: u64) -> CmdOutput {
    ok(&format!(
        "@@hdir:cpu\ncpu  {busy} 0 0 {} 0 0 0 0 0 0\n\
         @@hdir:mem\nMemTotal:       1000 kB\nMemFree:         100 kB\nMemAvailable:    600 kB\n",
        total - busy
    ))
}

/// Whether an argv only asks this computer's ssh for the shared connection.
fn checks(argv: &[String]) -> bool {
    argv.iter().any(|a| a == "-O")
}

/// A server that gives these answers one after the other, the last for ever.
fn saying(answers: Vec<CmdOutput>) -> Arc<FakeCmd> {
    saying_while(answers, Arc::new(AtomicBool::new(true)))
}

/// The same, with a shared connection that is there while `up`.
fn saying_while(answers: Vec<CmdOutput>, up: Arc<AtomicBool>) -> Arc<FakeCmd> {
    let (at, answers) = (AtomicUsize::new(0), Mutex::new(answers));
    FakeCmd::new(move |argv| {
        if checks(argv) {
            return if up.load(Ordering::SeqCst) {
                ok("")
            } else {
                fail(255, "Control socket connect: No such file or directory")
            };
        }
        let all = answers.lock().unwrap();
        let i = at.fetch_add(1, Ordering::SeqCst).min(all.len() - 1);
        all[i].clone()
    })
}

struct Trial {
    load: ServerLoad,
    cmd: Arc<FakeCmd>,
    now: Instant,
    alive: Arc<()>,
    session: Arc<RemoteSession>,
}

fn trial(answers: Vec<CmdOutput>) -> Trial {
    trial_with(saying(answers))
}

fn trial_with(cmd: Arc<FakeCmd>) -> Trial {
    let session = session(cmd.clone());
    let mut t = Trial {
        load: ServerLoad::of(&session).expect("it can be asked"),
        cmd,
        now: Instant::now(),
        alive: Arc::default(),
        session,
    };
    // nothing is asked for a cell that found no room
    t.tick();
    t.load.end_picture();
    t.tick();
    assert_eq!(t.asked(), 0);
    seen(&mut t.load);
    t
}

/// A picture with the cell.
fn seen(load: &mut ServerLoad) {
    if let Some((top, _)) = load.cell(LoadStyle::Numbers) {
        top.note_seen();
    }
    load.end_picture();
}

impl Trial {
    fn asked(&self) -> usize {
        self.cmd.remote_cmds().len()
    }

    /// A tick, and what was asked in it answered; true: draw again.
    fn tick(&mut self) -> bool {
        let numbers = LoadStyle::Numbers;
        let mut news = self.load.tick(self.now, numbers, false, &self.alive);
        let start = Instant::now();
        while self.load.asked.is_some() {
            assert!(start.elapsed() < Duration::from_secs(30), "no answer");
            std::thread::sleep(Duration::from_millis(1));
            news |= self.load.tick(self.now, numbers, false, &self.alive);
        }
        news
    }

    fn later(&mut self, secs: u64) -> bool {
        self.now += Duration::from_secs(secs);
        self.tick()
    }

    fn shown(&self) -> Option<String> {
        let (top, style) = self.load.cell(LoadStyle::Spinner)?;
        let pieces = top.pieces(style, Form::Full);
        Some(pieces.into_iter().map(|(text, _)| text).collect())
    }
}

#[test]
fn the_first_number_comes_after_a_moment_and_then_one_a_minute() {
    let mut answers = vec![answer(100, 1000), answer(150, 1100), answer(150, 1200)];
    answers.extend((1..20).map(|n| answer(150 + n, 1200 + 100 * n)));
    let mut t = trial(answers);
    // (as wide as with numbers: nothing moves when they come)
    assert_eq!(t.shown().unwrap(), " CPU  --% RAM  --% ");
    t.tick();
    assert_eq!(
        (t.asked(), t.shown().unwrap()),
        (1, " CPU  --% RAM  --% ".into())
    );
    assert!(!t.later(1) && t.asked() == 1);
    assert!(t.later(2));
    // what lies between the two answers
    assert_eq!(
        (t.asked(), t.shown().unwrap()),
        (2, " CPU  50% RAM  40% ".into())
    );
    for _ in 0..59 {
        assert!(!t.later(1), "nothing turns");
    }
    assert_eq!(t.asked(), 2);
    assert!(t.later(1));
    assert_eq!(
        (t.asked(), t.shown().unwrap()),
        (3, " CPU   0% RAM  40% ".into())
    );
    for _ in 0..600 {
        t.later(1);
    }
    assert_eq!(t.asked(), 13, "ten in ten minutes");
}

#[test]
fn it_is_asked_only_while_its_cell_is_on_the_screen_and_somebody_is_there() {
    let mut t = trial(vec![
        answer(100, 1000),
        answer(150, 1100),
        answer(200, 1200),
    ]);
    t.tick();
    t.later(3);
    assert_eq!(t.asked(), 2);
    // a picture without the cell: another panel, a window over it
    t.load.end_picture();
    t.later(70);
    assert_eq!(t.asked(), 2);
    seen(&mut t.load);
    // back within two minutes: the old answer still counts
    assert!(t.shown().unwrap().contains("50%"));
    t.tick();
    assert_eq!(t.asked(), 3);
    assert!(t.shown().unwrap().contains("50%"));
    // nobody touches hdir: no question, and no old numbers either
    t.load.rest(true);
    assert!(t.later(1), "one picture without them");
    assert_eq!(t.shown().unwrap(), " CPU  --% RAM  --% ");
    assert!(!t.later(1) && !t.later(3600), "and then none");
    assert_eq!(t.asked(), 3);
    // somebody is back
    t.load.rest(false);
    t.tick();
    assert_eq!(
        (t.asked(), t.shown().unwrap()),
        (4, " CPU  --% RAM  --% ".into())
    );
    t.later(3);
    assert_eq!(t.asked(), 5);
    // no numbers wanted, nothing asked
    let off = |t: &mut Trial| t.load.tick(t.now, LoadStyle::Off, false, &t.alive);
    t.now += Duration::from_secs(120);
    assert!(!off(&mut t));
    assert_eq!(t.asked(), 5);
    assert!(t.load.cell(LoadStyle::Off).is_none());
}

#[test]
fn an_answer_that_did_not_come_takes_the_numbers_away_until_the_next() {
    let lost = fail(255, "Connection closed");
    let mut t = trial(vec![
        answer(100, 1000),
        answer(150, 1100),
        lost,
        answer(300, 2000),
        answer(400, 2100),
    ]);
    t.tick();
    t.later(3);
    assert!(t.later(60), "the numbers go");
    assert_eq!(t.shown().unwrap(), " CPU  --% RAM  --% ");
    assert!(!t.later(59) && t.asked() == 3, "not at once again");
    t.later(1);
    t.later(3);
    assert_eq!(
        (t.asked(), t.shown().unwrap()),
        (5, " CPU 100% RAM  40% ".into())
    );
}

#[test]
fn a_server_whose_counters_stand_still_is_asked_no_more_often() {
    let mut t = trial(vec![answer(100, 1000)]);
    t.tick();
    t.later(3);
    assert_eq!(t.asked(), 2);
    for _ in 0..600 {
        t.later(1);
    }
    assert_eq!(
        (t.asked(), t.shown().unwrap()),
        (12, " CPU  --% RAM  --% ".into())
    );
}

/// A server that was started anew counts from nothing.
#[test]
fn counters_that_went_back_begin_again() {
    let mut t = trial(vec![
        answer(100, 1000),
        answer(150, 1100),
        answer(5, 10),
        answer(10, 20),
    ]);
    t.tick();
    t.later(3);
    t.later(60);
    assert!(t.shown().unwrap().contains("50%"), "{:?}", t.shown());
    t.later(3);
    assert_eq!(
        (t.asked(), t.shown().unwrap()),
        (4, " CPU  50% RAM  40% ".into())
    );
}

#[test]
fn a_server_that_does_not_tell_is_not_asked_again_and_shows_nothing() {
    for bad in [
        ok("This account is only for backups.\n"),
        ok("@@hdir:cpu\n@@hdir:mem\nMemTotal: 1000 kB\nMemFree: 10 kB\n"),
        ok("@@hdir:cpu\ncpu 1 0 0 1 0\n@@hdir:mem\n"),
        fail(127, "sh: not found"),
    ] {
        let said = String::from_utf8_lossy(&bad.stdout).into_owned();
        let mut t = trial(vec![bad]);
        t.tick();
        t.later(3);
        t.later(600);
        assert_eq!((t.asked(), t.shown()), (1, None), "{said}");
    }
    // another connection may be another server's answer
    let mut t = trial(vec![fail(1, "no"), answer(100, 1000), answer(150, 1100)]);
    t.tick();
    assert_eq!(t.shown(), None);
    t.session.set_alive(false);
    t.later(1);
    t.session.set_alive(true);
    t.later(1);
    seen(&mut t.load);
    t.later(1);
    t.later(3);
    assert_eq!(t.shown().unwrap(), " CPU  50% RAM  40% ");
    // one that has told before is only too busy
    let mut t = trial(vec![
        answer(100, 1000),
        answer(150, 1100),
        fail(254, "sh: cannot fork"),
        answer(200, 1200),
    ]);
    t.tick();
    t.later(3);
    t.later(60);
    assert_eq!(t.shown().unwrap(), " CPU  --% RAM  --% ");
    t.later(60);
    assert_eq!(t.asked(), 4);
}

/// Without the shared connection the command would be a login of its own: one
/// a minute, and for a server with a password one that fails.
#[test]
fn a_shared_connection_that_is_gone_is_no_reason_to_log_in() {
    let up = Arc::new(AtomicBool::new(true));
    let answers = vec![answer(100, 1000), answer(150, 1100), answer(200, 1200)];
    let mut t = trial_with(saying_while(answers, Arc::clone(&up)));
    t.tick();
    t.later(3);
    up.store(false, Ordering::SeqCst);
    assert!(t.later(60), "the numbers go");
    assert_eq!(t.shown().unwrap(), " CPU  --% RAM  --% ");
    for _ in 0..10 {
        t.later(60);
    }
    assert_eq!(t.asked(), 2, "nothing was sent");
    let all = t.cmd.log.lock().unwrap().clone();
    assert_eq!(all.iter().filter(|a| !checks(a)).count(), 2);
    up.store(true, Ordering::SeqCst);
    t.later(60);
    assert_eq!(t.asked(), 3);
}

/// The first picture after a time on another panel has no old numbers.
#[test]
fn numbers_that_are_out_of_sight_go_when_they_are_old() {
    let mut t = trial(vec![answer(100, 1000), answer(150, 1100)]);
    t.tick();
    t.later(3);
    t.load.end_picture();
    t.later(100);
    assert!(t.shown().unwrap().contains("50%"));
    assert!(!t.later(30), "nothing to draw");
    assert_eq!(t.shown().unwrap(), " CPU  --% RAM  --% ");
    assert_eq!(t.asked(), 2);
}

/// An answer that comes while nobody is there is old when somebody is back.
#[test]
fn an_answer_from_before_a_long_rest_is_not_shown_after_it() {
    let mut t = trial(vec![
        answer(100, 1000),
        answer(150, 1100),
        answer(200, 1200),
    ]);
    t.tick();
    t.now += SECOND;
    // (asked, and the answer taken in the rest)
    t.load.tick(t.now, LoadStyle::Numbers, false, &t.alive);
    assert!(t.load.asked.is_some());
    t.load.rest(true);
    t.tick();
    t.later(3600);
    t.load.rest(false);
    t.tick();
    assert_eq!(t.shown().unwrap(), " CPU  --% RAM  --% ");
}

/// Who comes back does not wait for the end of the minute.
#[test]
fn after_a_short_rest_it_is_asked_at_once() {
    let mut t = trial(vec![
        answer(100, 1000),
        answer(150, 1100),
        answer(200, 1200),
        answer(230, 1300),
    ]);
    t.tick();
    t.later(3);
    assert_eq!(t.asked(), 2);
    t.load.rest(true);
    t.later(1);
    t.load.rest(false);
    t.later(1);
    assert_eq!(t.asked(), 3);
    assert_eq!(t.shown().unwrap(), " CPU  --% RAM  --% ");
    assert!(t.later(3));
    assert!(t.shown().unwrap().contains("30%"), "{:?}", t.shown());
}

#[test]
fn a_connection_that_is_gone_shows_no_numbers_and_is_asked_at_once_when_it_is_back() {
    let mut t = trial(vec![
        answer(100, 1000),
        answer(150, 1100),
        answer(200, 1200),
        answer(230, 1300),
    ]);
    t.tick();
    t.later(3);
    t.session.set_alive(false);
    assert!(t.later(1), "the numbers go");
    assert_eq!(t.shown().unwrap(), " CPU  --% RAM  --% ");
    assert!(!t.later(600) && t.asked() == 2);
    t.session.set_alive(true);
    t.later(1);
    assert_eq!(t.asked(), 3);
    t.later(3);
    assert_eq!(t.shown().unwrap(), " CPU  30% RAM  40% ");
}

#[test]
fn a_mac_needs_one_answer_only() {
    let mac = "@@hdir:ncpu\n4\n@@hdir:memsize\n1048576\n\
        @@hdir:vmstat\nMach Virtual Memory Statistics: (page size of 4096 bytes)\n\
        Pages active:                               64.\nPages wired down:                           64.\n\
        @@hdir:ps\n1 100.0 10 root launchd\n2 100.0 10 me hdir\n";
    let mut t = trial(vec![ok(mac)]);
    t.tick();
    assert_eq!(
        (t.asked(), t.shown().unwrap()),
        (1, " CPU  50% RAM  50% ".into())
    );
    t.later(59);
    assert_eq!(t.asked(), 1);
}

#[test]
fn the_next_look_waits_for_an_answer_that_is_not_there_yet() {
    let gate = Arc::new(Mutex::new(()));
    let held = gate.lock().unwrap();
    let g = Arc::clone(&gate);
    let cmd = FakeCmd::new(move |argv| {
        if !checks(argv) {
            drop(g.lock());
        }
        answer(1, 2)
    });
    let session = session(cmd.clone());
    let mut load = ServerLoad::of(&session).unwrap();
    seen(&mut load);
    let alive = Arc::default();
    let start = Instant::now();
    for secs in [0, 3, 60, 200] {
        load.tick(
            start + Duration::from_secs(secs),
            LoadStyle::Numbers,
            false,
            &alive,
        );
    }
    assert!(cmd.remote_cmds().len() <= 1);
    assert_eq!(Arc::strong_count(&alive), 2, "one thread");
    // gone with its panel: the thread ends, also without an answer
    drop(load);
    let since = Instant::now();
    while Arc::strong_count(&alive) > 1 {
        assert!(since.elapsed() < LIMIT, "it is told to stop");
        std::thread::sleep(Duration::from_millis(1));
    }
    drop(held);
}

#[test]
fn only_a_server_with_a_shell_and_a_shared_connection_is_asked() {
    use crate::remote::{RemoteOs, ScpMode, SshTarget};
    let cmd = saying(vec![answer(1, 2)]);
    assert!(ServerLoad::of(&session_mode(cmd.clone(), ScpMode::Sftp)).is_some());
    let own = SshTarget {
        host: "prod-web".into(),
        port: None,
        control_path: std::path::PathBuf::new(),
    };
    for target in [own.clone(), own.without_sharing()] {
        let each = RemoteSession::new(
            "prod".into(),
            target,
            RemoteOs::Linux,
            ScpMode::Sftp,
            cmd.clone(),
        );
        assert!(
            ServerLoad::of(&Arc::new(each)).is_none(),
            "a login a minute"
        );
    }
    assert!(cmd.remote_cmds().is_empty());
}
