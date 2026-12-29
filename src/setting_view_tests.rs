use super::*;
use ratatui::Terminal;
use ratatui::backend::TestBackend;

fn pane(threads: &Arc<AtomicUsize>) -> (tempfile::TempDir, SettingsPane) {
    let dir = tempfile::tempdir().unwrap();
    let pane = SettingsPane::new(Some(dir.path().to_path_buf()), Arc::clone(threads));
    (dir, pane)
}

fn text(pane: &mut SettingsPane, w: u16, h: u16, at: Instant) -> String {
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    let now = vec![None; table::rows().count()];
    let theme = crate::theme::builtin("mdir").unwrap();
    t.draw(|f| render(f, f.area(), pane, &theme, "", &now, at))
        .unwrap();
    let cells = t.backend().buffer().content().iter();
    cells
        .map(|c| c.symbol())
        .collect::<String>()
        .replace(' ', "")
}

const SLOW: &str = "doesnotanswer";

#[test]
fn a_read_that_hangs_is_told_once_and_can_be_done_again() {
    crate::i18n::with_lang(crate::i18n::Lang::En, || {
        let (_dir, mut p) = pane(&Arc::default());
        let began = Instant::now();
        let hung = p.work(None, Vec::new(), began).unwrap();
        assert!(p.loading() && !p.saving());
        assert!(p.work(None, Vec::new(), began).is_none(), "one at a time");
        assert!(!p.turned_slow(began));
        assert!(!text(&mut p, 80, 24, began).contains(SLOW));
        let later = began + SLOW_AFTER;
        assert!(p.turned_slow(later) && !p.turned_slow(later), "once");
        assert!(text(&mut p, 80, 24, later).contains(SLOW));
        p.work(None, Vec::new(), later).unwrap()();
        assert!(p.tick().is_some() && p.report().is_some());
        // the answer of the first one is nobody's
        hung();
        assert!(p.tick().is_none() && !p.loading());
        assert!(!text(&mut p, 80, 24, later).contains(SLOW));
    });
}

#[test]
fn a_write_that_hangs_is_not_given_up() {
    let (dir, mut p) = pane(&Arc::default());
    let change = Change {
        key: Key::top("mouse"),
        shown: None,
        value: Some(Value::Boolean(false)),
    };
    let began = Instant::now();
    let work = p.work(Some(change), Vec::new(), began).unwrap();
    assert!(p.saving());
    let later = began + SLOW_AFTER * 2;
    assert!(p.work(None, Vec::new(), later).is_none());
    work();
    let (_, saved) = p.tick().unwrap().change.unwrap();
    assert_eq!(saved, Ok(()));
    let file = std::fs::read_to_string(dir.path().join("config.toml")).unwrap();
    assert_eq!(file, "mouse = false\n");
    // the read that was asked for meanwhile
    assert!(p.take_stale() && !p.take_stale());
}

#[test]
fn no_more_than_three_workers_hang_and_the_next_window_says_so() {
    crate::i18n::with_lang(crate::i18n::Lang::En, || {
        let threads = Arc::default();
        let now = Instant::now();
        let mut hung = Vec::new();
        for _ in 0..MAX_THREADS {
            let (_dir, mut p) = pane(&threads);
            hung.push(p.work(None, Vec::new(), now).unwrap());
        }
        let (_dir, mut p) = pane(&threads);
        assert!(p.work(None, Vec::new(), now).is_none());
        assert!(p.turned_slow(now));
        assert!(text(&mut p, 80, 24, now).contains(SLOW));
        assert!(!p.take_stale());
        hung.pop();
        assert!(p.take_stale(), "there is room again");
        p.work(None, Vec::new(), now).unwrap()();
        assert!(p.tick().is_some());
        assert!(!text(&mut p, 80, 24, now).contains(SLOW));
    });
}

#[test]
fn it_is_drawn_in_every_size_with_and_without_a_match() {
    let now = Instant::now();
    for filter in ["", "zzz"] {
        let (_dir, mut p) = pane(&Arc::default());
        p.work(None, Vec::new(), now).unwrap()();
        p.tick().unwrap();
        p.set_filter(|f| f.push_str(filter));
        for w in 1..30 {
            for h in 1..16 {
                p.go(isize::MAX);
                text(&mut p, w, h, now);
                p.go(isize::MIN);
                text(&mut p, w, h, now);
            }
        }
    }
}
