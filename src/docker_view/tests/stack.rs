//! The containers under their stacks (HDIR-436).

use super::*;

fn of(stack: &str, line: String) -> String {
    line.replace(
        "\"State\"",
        &format!("\"Labels\":\"a=b,com.docker.compose.project={stack}\",\"State\""),
    )
}

/// shop: web and db run. blog: app runs, cache has stopped. No stack: job.
fn stacks() -> String {
    [
        line('a', "job", "alpine", "running", "Up 1 minute", ""),
        of(
            "shop",
            line(
                'b',
                "shop-web-1",
                "nginx",
                "running",
                "Up 2 hours",
                "80/tcp",
            ),
        ),
        of(
            "shop",
            line('c', "shop-db-1", "postgres", "running", "Up 2 hours", ""),
        ),
        of(
            "blog",
            line('d', "blog-app-1", "node", "running", "Up 3 hours", ""),
        ),
        of(
            "blog",
            line('e', "blog-cache-1", "redis", "exited", "Exited (0)", ""),
        ),
    ]
    .concat()
}

fn stacked() -> (Arc<Fake>, DockerPane) {
    let f = Fake::listing(&stacks());
    let p = pane_over(&f);
    (f, p)
}

/// The lines of the list as they are drawn, without the marks and columns.
fn lines(p: &DockerPane) -> Vec<String> {
    let one = |l: &Line| match l {
        Line::One(i) => p.rows[*i].name.clone(),
        Line::Stack(h) => stack_text(h, 60).trim().to_string(),
    };
    p.lines.iter().map(one).collect()
}

fn on(p: &DockerPane) -> String {
    lines(p)[p.cursor].clone()
}

fn ko(f: impl FnOnce()) {
    crate::i18n::with_lang(crate::i18n::Lang::Ko, f);
}

#[test]
fn each_stack_has_a_line_that_counts_what_runs() {
    ko(|| {
        let (_f, p) = stacked();
        assert_eq!(
            lines(&p),
            [
                "[-] blog  실행 1/2",
                "blog-app-1",
                "blog-cache-1",
                "[-] shop  실행 2/2",
                "shop-db-1",
                "shop-web-1",
                "[-] (스택 없음)  실행 1/1",
                "job",
            ]
        );
        assert_eq!(on(&p), "blog-app-1", "Enter shows a log at once");
        let theme = th();
        let colour = |at: usize| match &p.lines[at] {
            Line::Stack(h) => h.colour(&theme),
            Line::One(_) => panic!("no stack in line {at}"),
        };
        assert_eq!((colour(0), colour(3)), (theme.symlink, theme.exec));
    });
}

#[test]
fn a_stack_with_a_sick_container_and_one_that_stands_still_look_so() {
    let list = [
        of("ill", line('a', "x", "i", "running", "Up (unhealthy)", "")),
        of("off", line('b', "y", "i", "exited", "Exited (1)", "")),
        of("loop", line('c', "z", "i", "restarting", "Restarting", "")),
    ]
    .concat();
    let p = pane_over(&Fake::listing(&list));
    let theme = th();
    let colours: Vec<(String, Color)> = (p.lines.iter())
        .filter_map(|l| match l {
            Line::Stack(h) => Some((h.name.clone().unwrap(), h.colour(&theme))),
            Line::One(_) => None,
        })
        .collect();
    assert_eq!(
        colours,
        [
            ("ill".to_string(), theme.error),
            ("loop".to_string(), theme.error),
            ("off".to_string(), theme.hidden),
        ]
    );
}

#[test]
fn without_a_stack_it_is_the_one_list_and_s_says_why() {
    let (_f, mut p) = pane();
    assert!(!p.grouped());
    assert_eq!(lines(&p), names(&p));
    match press(&mut p, ch('s')) {
        Outcome::Notice(why) => assert!(why.contains("compose"), "{why}"),
        out => panic!("{out:?}"),
    }
    assert!(p.by_stack, "the next list with stacks is under them");
}

#[test]
fn the_cursor_comes_back_to_its_place_after_a_list_with_nothing_in_it() {
    let (_f, mut p) = stacked();
    cursor_to(&mut p, "shop-web-1");
    for c in "/~".chars() {
        press(&mut p, ch(c));
    }
    assert!(lines(&p).is_empty());
    press(&mut p, key(KeyCode::Esc));
    assert_eq!(on(&p), "shop-web-1");
}

#[test]
fn a_fold_leaves_no_empty_room_below_the_list() {
    ko(|| {
        let (_f, mut p) = stacked();
        // five rows for eight lines, at the end of them
        press(&mut p, key(KeyCode::End));
        draw(&mut p, 80, 9);
        assert_eq!(p.top, 3);
        cursor_to(&mut p, "shop-db-1");
        press(&mut p, key(KeyCode::Up));
        press(&mut p, key(KeyCode::Enter));
        let (text, _) = draw(&mut p, 80, 9);
        assert_eq!((lines(&p).len(), p.top), (6, 1), "{text}");
    });
}

#[test]
fn thousands_of_stacks_are_laid_out_at_once() {
    let list: String = (0..5000)
        .map(|i| {
            let one = line('a', "x", "i", "running", "Up", "");
            of(
                &format!("s{i:04}"),
                one.replace(&id('a'), &format!("{i:064x}")),
            )
        })
        .collect();
    let mut p = pane_over(&Fake::listing(&list));
    assert_eq!(p.lines.len(), 10_000);
    let start = Instant::now();
    p.lay_out(None);
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "{:?}",
        start.elapsed()
    );
}

#[test]
fn s_goes_between_the_stacks_and_one_list_with_the_cursor_on_its_container() {
    let (_f, mut p) = stacked();
    cursor_to(&mut p, "shop-web-1");
    assert_eq!(press(&mut p, ch('s')), Outcome::None);
    assert_eq!(lines(&p), names(&p));
    assert_eq!(on(&p), "shop-web-1");
    press(&mut p, ch('s'));
    assert_eq!(lines(&p).len(), 8);
    assert_eq!(on(&p), "shop-web-1");
    // from the line of a stack: on one of its containers
    press(&mut p, key(KeyCode::Home));
    press(&mut p, ch('s'));
    assert!(on(&p).starts_with("blog-"), "{}", on(&p));
}

#[test]
fn enter_folds_a_stack_and_opens_it_again() {
    ko(|| {
        let (_f, mut p) = stacked();
        press(&mut p, key(KeyCode::Home));
        assert_eq!(press(&mut p, key(KeyCode::Enter)), Outcome::None);
        assert_eq!(lines(&p)[..2], ["[+] blog  실행 1/2", "[-] shop  실행 2/2"]);
        assert_eq!(p.cursor, 0);
        // the next list leaves it folded
        p.refresh();
        wait(&mut p, "the list", |p| !p.loading());
        assert_eq!(lines(&p).len(), 6);
        press(&mut p, key(KeyCode::Enter));
        assert_eq!(lines(&p).len(), 8);
        assert_eq!(on(&p), "[-] blog  실행 1/2");
        // on a container Enter is its log, as before
        press(&mut p, key(KeyCode::Down));
        assert!(matches!(
            press(&mut p, key(KeyCode::Enter)),
            Outcome::Logs { name, .. } if name == "blog-app-1"
        ));
    });
}

#[test]
fn a_filter_finds_the_name_of_a_stack_and_what_is_folded() {
    ko(|| {
        let (_f, mut p) = stacked();
        press(&mut p, key(KeyCode::Home));
        press(&mut p, key(KeyCode::Enter));
        for c in "/blog".chars() {
            press(&mut p, ch(c));
        }
        press(&mut p, key(KeyCode::Enter));
        assert_eq!(
            lines(&p),
            ["[-] blog  실행 1/2", "blog-app-1", "blog-cache-1"]
        );
        press(&mut p, key(KeyCode::Home));
        assert!(matches!(
            press(&mut p, key(KeyCode::Enter)),
            Outcome::Notice(_)
        ));
        // gone again with the filter: the cursor is on the stack of what it was on
        cursor_to(&mut p, "blog-cache-1");
        press(&mut p, key(KeyCode::Esc));
        assert_eq!(on(&p), "[+] blog  실행 1/2");
        // a filter that leaves some of a stack counts those
        for c in "/web".chars() {
            press(&mut p, ch(c));
        }
        assert_eq!(lines(&p), ["[-] shop  실행 1/1", "shop-web-1"]);
    });
}

#[test]
fn a_key_for_one_container_does_nothing_on_the_line_of_a_stack() {
    let (f, mut p) = stacked();
    press(&mut p, key(KeyCode::Home));
    let before = f.calls.lock().unwrap().len();
    for k in [
        KeyCode::Char('t'),
        KeyCode::Char(' '),
        KeyCode::Char('R'),
        KeyCode::Char('d'),
        KeyCode::Delete,
        KeyCode::F(2),
        KeyCode::F(4),
        KeyCode::F(5),
        KeyCode::F(6),
        KeyCode::F(8),
    ] {
        let out = press(&mut p, key(k));
        assert!(matches!(out, Outcome::Notice(_)), "{k:?}: {out:?}");
    }
    assert_eq!(f.calls.lock().unwrap().len(), before);
}

#[test]
fn the_sort_is_for_the_containers_of_a_stack() {
    let (_f, mut p) = stacked();
    for (keys, blog) in [
        // by name, then the other way round
        (">", ["blog-app-1", "blog-cache-1"]),
        ("=", ["blog-cache-1", "blog-app-1"]),
    ] {
        keys.chars().for_each(|c| {
            press(&mut p, ch(c));
        });
        assert!(lines(&p)[0].contains("blog"), "{:?}", lines(&p));
        assert_eq!(lines(&p)[1..3], blog);
    }
}

#[test]
fn a_stack_that_goes_leaves_the_cursor_inside_the_list() {
    let list = Arc::new(std::sync::Mutex::new(stacks()));
    let l2 = Arc::clone(&list);
    let f = Fake::new(move |_| testutil::ok(&l2.lock().unwrap()));
    let mut p = pane_over(&f);
    press(&mut p, key(KeyCode::End));
    *list.lock().unwrap() = line('c', "alone", "i", "running", "Up", "");
    p.refresh();
    wait(&mut p, "one row", |p| p.shown().len() == 1);
    assert_eq!(lines(&p), ["alone"]);
    assert_eq!(p.selected().unwrap().name, "alone");
}

#[test]
fn it_is_drawn_with_the_names_in_sight_at_every_width() {
    ko(|| {
        let (_f, mut p) = stacked();
        for w in [40, 60, 80, 120, 160] {
            let (text, _) = draw(&mut p, w, 14);
            for want in [
                "[-] shop  실행 2/2",
                "shop-web-1",
                "blog-cache-1",
                "Up 2 hours",
            ] {
                assert!(text.contains(want), "{w}: {want}\n{text}");
            }
            assert_eq!(text.contains("bbbbbbbbbbbb"), w >= 120, "{w}\n{text}");
            assert_eq!(text.contains("postgres"), w >= 80, "{w}\n{text}");
        }
        let (_, buf) = draw(&mut p, 80, 14);
        let bold = |y: u16| buf[(3, y)].modifier.contains(Modifier::BOLD);
        assert!(bold(2) && !bold(3), "the line of a stack stands out");
    });
}

#[test]
fn hostile_stack_names_and_tiny_places_are_safe() {
    let list = [
        of(
            "e\\u001b[31mvil\\u0007",
            line('a', "x", "i", "running", "Up", ""),
        ),
        of(
            &"긴이름".repeat(60),
            line('b', "y", "i", "running", "Up", ""),
        ),
    ]
    .concat();
    let mut p = pane_over(&Fake::listing(&list));
    for (w, h) in [(1, 1), (5, 3), (12, 6), (40, 10), (100, 10)] {
        let (text, _) = draw(&mut p, w, h);
        assert!(
            !text.contains('\u{1b}') && !text.contains('\u{7}'),
            "{text}"
        );
        for l in text.lines() {
            assert!(l.width() <= usize::from(w), "{l}");
        }
    }
}
