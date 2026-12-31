use super::*;
use unicode_width::UnicodeWidthStr;

fn text(top: &TopLoad, style: LoadStyle, form: Form) -> String {
    let pieces = top.pieces(style, form);
    pieces.into_iter().map(|(t, _)| t).collect()
}

fn hot(top: &TopLoad) -> Vec<bool> {
    let pieces = top.pieces(LoadStyle::Spinner, Form::Full);
    pieces.into_iter().map(|(_, hot)| hot).collect()
}

fn fed() -> (std::sync::mpsc::Sender<Load>, TopLoad) {
    let (tx, rx) = channel();
    (tx, TopLoad::fed(rx))
}

#[test]
fn a_cell_keeps_its_width_whatever_is_measured() {
    let (tx, mut top) = fed();
    let t0 = Instant::now();
    let styles = [LoadStyle::Spinner, LoadStyle::Numbers];
    let widths =
        |top: &TopLoad| styles.map(|s| [Form::Full, Form::Small].map(|f| text(top, s, f).width()));
    assert_eq!(widths(&top), [[25, 7], [19, 11]]);
    for (i, cpu) in [0.0, 9.9, 55.5, 99.7, 100.0].into_iter().enumerate() {
        tx.send(Load { cpu, mem: 100.0 }).unwrap();
        for n in 0..5 {
            top.tick(
                t0 + Duration::from_secs((i * 5 + n) as u64),
                LoadStyle::Spinner,
                false,
            );
            assert_eq!(widths(&top), [[25, 7], [19, 11]], "{cpu}");
        }
    }
    assert!(top.pieces(LoadStyle::Off, Form::Full).is_empty());
}

#[test]
fn the_numbers_are_dashes_until_something_is_measured() {
    let (tx, mut top) = fed();
    assert_eq!(
        text(&top, LoadStyle::Numbers, Form::Full),
        " CPU  --% RAM  --% "
    );
    tx.send(Load {
        cpu: 7.4,
        mem: 71.6,
    })
    .unwrap();
    assert!(top.tick(Instant::now(), LoadStyle::Numbers, false));
    assert_eq!(
        text(&top, LoadStyle::Numbers, Form::Full),
        " CPU   7% RAM  72% "
    );
    assert_eq!(text(&top, LoadStyle::Numbers, Form::Small), "   7%  72% ");
    assert_eq!(text(&top, LoadStyle::Spinner, Form::Small), " [ ⣷ ] ");
    assert_eq!(
        text(&top, LoadStyle::Spinner, Form::Full),
        " [ ⣷ ] CPU   7% RAM  72% "
    );
}

#[test]
fn the_dots_stand_without_work_and_turn_faster_with_more() {
    let (tx, mut top) = fed();
    let t0 = Instant::now();
    // steps in ten seconds, looked at as often as the main loop does
    let mut run = |from: u64, cpu: f32| {
        tx.send(Load { cpu, mem: 50.0 }).unwrap();
        let at = |i: u64| t0 + Duration::from_secs(from) + Duration::from_millis(i * 50);
        top.tick(at(0), LoadStyle::Spinner, false);
        (1..200)
            .filter(|&i| top.tick(at(i), LoadStyle::Spinner, false))
            .count()
    };
    assert_eq!(run(0, 5.0), 0, "nothing is drawn while they stand");
    let (slow, half, full) = (run(100, 12.0), run(200, 50.0), run(300, 100.0));
    assert!(
        slow >= 15 && slow < half && half < full,
        "{slow} {half} {full}"
    );
    assert!(full <= 100, "no more than ten a second: {full}");
    // they stop later than they start
    assert!(run(400, 8.0) > 0);
    assert_eq!(run(500, 5.0), 0);
    assert_eq!(run(600, 8.0), 0);
}

/// One dot less than all, and the gap goes round.
#[test]
fn the_gap_in_the_dots_goes_round() {
    let (tx, mut top) = fed();
    let t0 = Instant::now();
    tx.send(Load {
        cpu: 100.0,
        mem: 50.0,
    })
    .unwrap();
    let turn: String = (0..9)
        .map(|i| {
            top.tick(t0 + Duration::from_secs(i), LoadStyle::Spinner, false);
            let cell = text(&top, LoadStyle::Spinner, Form::Small);
            cell.chars().nth(3).unwrap()
        })
        .collect();
    assert_eq!(turn, "⣯⣟⡿⢿⣻⣽⣾⣷⣯");
}

#[test]
fn without_the_dots_only_new_numbers_are_drawn() {
    let (tx, mut top) = fed();
    let t0 = Instant::now();
    let mut tick = |s: u64| top.tick(t0 + Duration::from_secs(s), LoadStyle::Numbers, false);
    tx.send(Load {
        cpu: 80.0,
        mem: 50.0,
    })
    .unwrap();
    assert!(tick(0));
    assert!(!tick(1));
    tx.send(Load {
        cpu: 80.2,
        mem: 50.1,
    })
    .unwrap();
    assert!(!tick(2), "the same numbers");
    tx.send(Load {
        cpu: 81.0,
        mem: 50.1,
    })
    .unwrap();
    assert!(tick(3));
}

#[test]
fn a_high_use_is_an_alarm_that_does_not_flicker() {
    let (tx, mut top) = fed();
    let mut after = |cpu: f32, mem: f32| {
        tx.send(Load { cpu, mem }).unwrap();
        top.tick(Instant::now(), LoadStyle::Spinner, false);
        hot(&top)
    };
    assert_eq!(after(84.0, 89.0), [false, false]);
    assert_eq!(after(85.0, 89.0), [true, false]);
    assert_eq!(after(76.0, 90.0), [true, true]);
    assert_eq!(after(74.0, 86.0), [false, true]);
    assert_eq!(after(84.0, 84.0), [false, false]);
}

#[test]
fn a_cell_that_is_not_seen_or_stands_still_draws_nothing() {
    let (tx, mut top) = fed();
    let t0 = Instant::now();
    tx.send(Load {
        cpu: 90.0,
        mem: 50.0,
    })
    .unwrap();
    assert!(
        !top.tick(t0, LoadStyle::Spinner, true),
        "a question is open"
    );
    assert!(!top.tick(t0, LoadStyle::Off, false));
    top.end_picture();
    assert!(
        !top.tick(t0, LoadStyle::Spinner, false),
        "the viewer is open"
    );
    top.note_seen();
    top.end_picture();
    assert!(top.tick(t0, LoadStyle::Spinner, false));
}

/// The clock and a job draw the cell again and again while it rests.
#[test]
fn a_rest_ends_the_measuring_also_when_a_picture_is_drawn() {
    let (tx, mut top) = fed();
    let t0 = Instant::now();
    let drawn = |top: &mut TopLoad| {
        top.note_seen();
        top.end_picture();
    };
    let load = |cpu| Load { cpu, mem: 50.0 };
    drawn(&mut top);
    tx.send(load(90.0)).unwrap();
    assert!(top.tick(t0, LoadStyle::Numbers, false));
    top.rest(true);
    assert!(!top.measures());
    drawn(&mut top);
    assert!(!top.measures(), "a picture does not end it");
    top.rest(false);
    assert!(top.measures(), "without another picture");
    // out of sight it is not measured after a rest either
    top.end_picture();
    top.rest(true);
    top.rest(false);
    assert!(!top.measures());
}

/// The number of a busy minute would stand there for hours, on a computer that
/// has long had nothing to do.
#[test]
fn a_rest_shows_no_old_numbers() {
    let (tx, mut top) = fed();
    let t0 = Instant::now();
    let numbers = |top: &TopLoad| text(top, LoadStyle::Numbers, Form::Small);
    let tick = |top: &mut TopLoad| top.tick(t0, LoadStyle::Numbers, false);
    let load = |cpu| Load { cpu, mem: 95.0 };
    tx.send(load(100.0)).unwrap();
    assert!(tick(&mut top));
    assert_eq!(numbers(&top), " 100%  95% ");
    top.rest(true);
    assert!(tick(&mut top), "one picture without them");
    assert_eq!(numbers(&top), "  --%  --% ");
    assert_eq!(hot(&top), [false, false], "and without an alarm");
    // what was being measured when it began
    tx.send(load(99.0)).unwrap();
    assert!(!tick(&mut top) && !tick(&mut top), "and then none");
    // somebody is back
    top.rest(false);
    assert!(!tick(&mut top));
    assert_eq!(numbers(&top), "  --%  --% ");
    tx.send(load(4.0)).unwrap();
    assert!(tick(&mut top));
    assert_eq!(numbers(&top), "   4%  95% ");
    // under a question they go without a picture, and the dots stand
    top.rest(true);
    assert!(!top.tick(t0, LoadStyle::Spinner, true));
    assert_eq!(numbers(&top), "  --%  --% ");
    assert!(!top.tick(t0, LoadStyle::Spinner, false));
}

#[test]
fn nothing_is_measured_while_nobody_looks_and_the_thread_ends() {
    let seen = Arc::new(AtomicBool::new(false));
    let weak = Arc::downgrade(&seen);
    let (tx, rx) = channel();
    let every = Duration::from_millis(1);
    let worker = std::thread::spawn(move || {
        let load = Load { cpu: 1.0, mem: 1.0 };
        keep_measuring(|| load, &weak, every, |l| tx.send(l).is_ok());
    });
    let long = Duration::from_secs(20);
    assert!(rx.recv_timeout(Duration::from_millis(60)).is_err());
    seen.store(true, Ordering::Relaxed);
    assert!(rx.recv_timeout(long).is_ok());
    drop(seen);
    let start = Instant::now();
    while !worker.is_finished() {
        assert!(start.elapsed() < long, "still measuring");
        std::thread::sleep(every);
    }
}

/// What is measured first after a time out of sight is an average over all of
/// that time: not told, and the next look comes soon.
#[test]
fn the_first_look_after_a_time_out_of_sight_is_not_told() {
    let ms = Duration::from_millis;
    let mut begun = false;
    let looks = [false, true, true, true, false, true, true];
    let plans = looks.map(|seen| {
        let plan = plan(seen, begun, EVERY);
        begun = seen;
        plan
    });
    let (hidden, first, told) = ((false, ms(500)), (false, ms(500)), (true, EVERY));
    assert_eq!(plans, [hidden, first, told, told, hidden, first, told]);
}

/// Nobody takes the answers any more.
#[test]
fn measuring_ends_with_who_asked_for_it() {
    let seen = Arc::new(AtomicBool::new(true));
    let mut told = 0;
    let load = Load { cpu: 1.0, mem: 1.0 };
    keep_measuring(
        || load,
        &Arc::downgrade(&seen),
        Duration::ZERO,
        |_| {
            told += 1;
            told < 3
        },
    );
    assert_eq!(told, 3);
}

#[test]
fn a_use_that_is_no_number_is_none() {
    assert_eq!(
        [f32::NAN, -1.0, 40.0, 180.0].map(percent),
        [0.0, 0.0, 40.0, 100.0]
    );
}

#[test]
fn this_computer_can_be_measured() {
    let top = TopLoad::this_computer();
    let rx = top.news.as_ref().unwrap();
    let load = rx.recv_timeout(Duration::from_secs(20)).unwrap();
    assert!((0.0..=100.5).contains(&load.cpu), "{load:?}");
    assert!(load.mem > 0.0 && load.mem <= 100.0, "{load:?}");
}
