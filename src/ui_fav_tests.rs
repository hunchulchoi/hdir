//! Favorite folders in the panel rows and on the path line.

use super::*;
use crate::keymap::{Context, Keymap};
use crate::places::{HotEntry, Hotlist};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use std::sync::atomic::Ordering;
use unicode_width::UnicodeWidthStr;

/// A folder that is nowhere on disk: nothing here may need it to exist.
const BASE: &str = "/no-such-hdir/base";

fn th() -> Theme {
    crate::theme::builtin("mdir").unwrap()
}

fn entry(name: &str, kind: EntryKind) -> Entry {
    Entry {
        name: name.into(),
        os_name: name.into(),
        kind,
        size: 5,
        modified: None,
        mode: 0o644,
        hidden: false,
        extra: Default::default(),
    }
}

fn panel(cwd: &str, names: &[(&str, EntryKind)]) -> Panel {
    let mut p = Panel::new(cwd);
    p.cwd = cwd.into();
    p.error = None;
    p.entries = std::iter::once(("..", EntryKind::Parent))
        .chain(names.iter().map(|(n, k)| (*n, k.clone())))
        .map(|(n, k)| entry(n, k))
        .collect();
    p
}

fn base_panel() -> Panel {
    panel(
        BASE,
        &[
            ("fav", EntryKind::Dir),
            ("plain", EntryKind::Dir),
            ("favfile", EntryKind::File),
        ],
    )
}

fn favs(paths: &[&str]) -> Hotlist {
    Hotlist::from_entries(paths.iter().map(|p| HotEntry::dir(*p, None)).collect())
}

fn render(mode: Mode, panels: [&Panel; 2], list: &Hotlist, rule: Rule, w: u16) -> Buffer {
    let marks = list.marks();
    let columns = Columns::default_set();
    let theme = th();
    let view = View {
        columns: [&columns, &columns],
        third: None,
        clear: Default::default(),
        favorites: Some(&marks),
        panels,
        active: 0,
        status: None,
        shell: "zsh",
        assoc: &AssocTable::default(),
        os: "macos",
        mode,
        preview: None,
        quick: false,
        rule,
        trash: [None, None],
        theme: &theme,
        panel_themes: [&theme, &theme],
        fkeys: &fkey_bar(&Keymap::preset("mdir").unwrap(), Context::Panel),
        fkeys_off: &[],
        cmdline: None,
        now: None,
        update: None,
        icons: false,
    };
    let mut t = Terminal::new(TestBackend::new(w, 14)).unwrap();
    t.draw(|f| draw(f, &view)).unwrap();
    t.backend().buffer().clone()
}

fn lines(b: &Buffer) -> Vec<String> {
    (0..b.area.height)
        .map(|y| {
            let mut row = String::new();
            let mut x = 0;
            while x < b.area.width {
                let sym = b[(x, y)].symbol();
                row.push_str(sym);
                x += sym.width().max(1) as u16;
            }
            row
        })
        .collect()
}

/// The first cell of `needle` (narrow characters only before it).
fn find(b: &Buffer, needle: &str) -> (u16, u16) {
    for (y, l) in lines(b).iter().enumerate() {
        if let Some(i) = l.find(needle) {
            return (l[..i].width() as u16, y as u16);
        }
    }
    panic!("{needle:?} not on screen:\n{}", lines(b).join("\n"));
}

fn text(b: &Buffer) -> String {
    lines(b).join("\n")
}

const MODES: [Mode; 2] = [Mode::Classic, Mode::Dev];

#[test]
fn favorite_folder_rows_get_a_star_and_the_favorite_color() {
    // the columns and the tests count on one cell
    assert_eq!(MARK.width(), 1);
    let list = favs(&[
        &format!("{BASE}/fav/"),
        &format!("{BASE}/favfile"),
        // the parent row is never marked
        "/no-such-hdir",
    ]);
    let (a, b) = (base_panel(), panel("/elsewhere", &[]));
    for mode in MODES {
        let buf = render(mode, [&a, &b], &list, Rule::TWO, 80);
        let (x, y) = find(&buf, "★fav ");
        assert_eq!(buf[(x, y)].fg, th().favorite, "{mode:?}");
        assert_eq!(buf[(x + 1, y)].fg, th().favorite, "{mode:?}");
        let (x, y) = find(&buf, "plain");
        assert_eq!(buf[(x, y)].fg, th().dir, "{mode:?}");
        assert_eq!(text(&buf).matches('★').count(), 1, "{}", text(&buf));
    }
}

#[test]
fn a_star_takes_no_cell_from_the_columns() {
    let (a, b) = (base_panel(), panel("/elsewhere", &[]));
    for mode in MODES {
        let none = render(mode, [&a, &b], &favs(&[]), Rule::TWO, 80);
        let some = render(
            mode,
            [&a, &b],
            &favs(&[&format!("{BASE}/fav")]),
            Rule::TWO,
            80,
        );
        let row = |buf: &Buffer| {
            let y = find(buf, "fav ").1;
            lines(buf)[y as usize].clone()
        };
        let (none, some) = (row(&none), row(&some));
        assert_eq!(none.width(), some.width());
        let end = if mode == Mode::Dev {
            "<DIR>"
        } else {
            "[ SubDir ]"
        };
        let at = |s: &str| s[..s.find(end).unwrap()].width();
        assert_eq!(at(&none), at(&some), "{none}\n{some}");
    }
}

#[test]
fn cursor_and_selection_colors_win_over_the_favorite_color() {
    let list = favs(&[&format!("{BASE}/fav")]);
    let b = panel("/elsewhere", &[]);
    for mode in MODES {
        let mut a = base_panel();
        a.cursor = 1;
        let buf = render(mode, [&a, &b], &list, Rule::TWO, 80);
        let (x, y) = find(&buf, "★fav");
        assert_eq!(buf[(x, y)].fg, th().cursor_fg, "{mode:?}");
        assert_eq!(buf[(x + 1, y)].bg, th().cursor_bg, "{mode:?}");

        a.cursor = 0;
        a.selected.insert("fav".into());
        let buf = render(mode, [&a, &b], &list, Rule::TWO, 80);
        let (x, y) = find(&buf, "*★fav");
        assert_eq!(buf[(x, y)].fg, th().error, "{mode:?}");
        assert_eq!(buf[(x + 1, y)].fg, th().selected, "{mode:?}");
        assert_eq!(buf[(x + 2, y)].fg, th().selected, "{mode:?}");
    }
}

#[test]
fn a_git_badge_keeps_its_column_and_color_beside_the_star() {
    use crate::fetcher::{FetchResult, Fetched};
    let list = favs(&[&format!("{BASE}/fav")]);
    let mut a = base_panel();
    let names: Vec<std::ffi::OsString> = a.entries.iter().map(|e| e.os_name.clone()).collect();
    a.marks.plan(&a.cwd, 1, &names);
    a.marks.apply(FetchResult {
        key: 0,
        dir: a.cwd.clone(),
        generation: 1,
        fetched: Fetched {
            notes: [("fav".into(), Badge::Contains)].into_iter().collect(),
            complete: true,
            active: true,
            label: Some("main".into()),
            pieces: Vec::new(),
            note: None,
        },
    });
    let b = panel("/elsewhere", &[]);
    let buf = render(Mode::Dev, [&a, &b], &list, Rule::TWO, 80);
    let (x, y) = find(&buf, "★fav");
    assert_eq!(buf[(x, y)].fg, th().favorite);
    // the last cell of the left panel, inside its border
    assert_eq!(buf[(38, y)].symbol(), "●");
    assert_eq!(buf[(38, y)].fg, th().assoc_file);
}

#[test]
fn a_remote_panel_is_never_marked() {
    use crate::remote::{RemoteOs, ScpMode, SshTarget};
    use crate::session::{RemoteSession, SystemCmd};
    let session = std::sync::Arc::new(RemoteSession::new(
        "web".into(),
        SshTarget {
            host: "h".into(),
            port: None,
            control_path: "/tmp/x".into(),
        },
        RemoteOs::Linux,
        ScpMode::Sftp,
        std::sync::Arc::new(SystemCmd),
    ));
    // the same texts as local favorites
    let list = favs(&["/etc", "/etc/ssh"]);
    let mut remote = panel("/etc", &[("ssh", EntryKind::Dir)]);
    remote.location = Location::Remote(session);
    let local = panel("/etc", &[("ssh", EntryKind::Dir)]);
    for mode in MODES {
        let buf = render(mode, [&remote, &local], &list, Rule::TWO, 80);
        let lines = lines(&buf);
        for l in &lines {
            assert!(!l.chars().take(40).any(|c| c == '★'), "{mode:?}: {l}");
        }
        // the local panel beside it: its path line and its row
        assert_eq!(text(&buf).matches('★').count(), 2, "{}", text(&buf));
    }
}

#[test]
fn an_archive_panel_is_not_marked() {
    use crate::archive::Kind;
    use crate::archive_io::ArchiveSession;
    let list = favs(&[&format!("{BASE}/fav"), BASE]);
    let b = panel("/elsewhere", &[]);
    let mut a = base_panel();
    a.location = Location::Archive(std::sync::Arc::new(ArchiveSession::new(
        BASE.into(),
        Kind::Zip,
    )));
    for mode in MODES {
        let buf = render(mode, [&a, &b], &list, Rule::TWO, 80);
        assert!(!text(&buf).contains('★'), "{}", text(&buf));
    }
}

#[test]
fn the_path_line_has_a_star_in_a_favorite_folder() {
    let list = favs(&[BASE]);
    let (a, b) = (base_panel(), panel("/elsewhere", &[]));
    let buf = render(Mode::Classic, [&a, &b], &list, Rule::TWO, 80);
    assert!(
        lines(&buf)[1].starts_with(&format!(" Path ★ {BASE}"))
            || lines(&buf)[1].starts_with(&format!(" 경로 ★ {BASE}")),
        "{}",
        text(&buf)
    );
    assert_eq!(text(&buf).matches('★').count(), 1, "{}", text(&buf));
    let buf = render(Mode::Dev, [&a, &b], &list, Rule::TWO, 80);
    assert!(
        lines(&buf)[1].starts_with(&format!("┌★ {BASE}")),
        "{}",
        text(&buf)
    );
    assert_eq!(text(&buf).matches('★').count(), 1, "{}", text(&buf));
}

#[test]
fn forty_columns_and_one_panel_keep_the_star_and_cut_the_long_name() {
    let long = "아주 긴 즐겨찾기 폴더 이름 it's a very long one indeed";
    let cwd = "/no-such-hdir/a-rather-long/path/that/never/fits/in/forty-columns";
    let a = panel(cwd, &[(long, EntryKind::Dir)]);
    let b = panel("/elsewhere", &[]);
    let list = favs(&[cwd, &format!("{cwd}/{long}")]);
    // one panel: below the threshold
    let one = Rule {
        threshold: 80,
        ..Rule::TWO
    };
    for mode in MODES {
        for (rule, w) in [(one, 40), (Rule::TWO, 40), (Rule::TWO, 24)] {
            let buf = render(mode, [&a, &b], &list, rule, w);
            let all = text(&buf);
            let path = &lines(&buf)[1];
            assert!(path.contains('★'), "path line {mode:?} {w}:\n{all}");
            assert!(path.contains('…'), "{mode:?} {w}:\n{all}");
            // the end of the path, however little of it fits
            assert!(path.contains("mns"), "{mode:?} {w}:\n{all}");
            // boxed panels 12 cells wide leave one cell for a name: with no
            // room for the star the row must not have the color either
            if mode == Mode::Dev && w == 24 {
                assert_eq!(buf[(1, 3)].symbol(), "…", "{all}");
                assert_eq!(buf[(1, 3)].fg, th().dir, "{all}");
            } else {
                assert!(lines(&buf).iter().skip(2).any(|l| l.contains('★')), "{all}");
            }
            assert!(lines(&buf).iter().all(|l| l.width() == w as usize), "{all}");
        }
        let buf = render(mode, [&a, &b], &list, one, 40);
        // the columns stay where they are without the mark
        let plain = render(mode, [&a, &b], &favs(&[]), one, 40);
        let end = if mode == Mode::Dev {
            "<DIR>"
        } else {
            "[ SubDir ]"
        };
        let at = |b: &Buffer| find(b, end);
        assert_eq!(at(&buf), at(&plain), "{}\n{}", text(&buf), text(&plain));
        assert_eq!(at(&buf).1, find(&buf, "★아").1, "{}", text(&buf));
    }
}

#[test]
fn drawing_reads_no_disk_and_looks_up_only_the_rows_on_screen() {
    let names: Vec<String> = (0..50_000).map(|i| format!("d{i:05}")).collect();
    let mut a = panel(BASE, &[]);
    a.entries
        .extend(names.iter().map(|n| entry(n, EntryKind::Dir)));
    a.cursor = 30_000;
    let b = panel("/elsewhere", &[]);
    // nothing below BASE exists, so only the text can have matched
    let list = favs(&[&format!("{BASE}/d29999")]);
    assert!(!std::path::Path::new(BASE).exists());
    let marks = list.marks();
    for mode in MODES {
        let before = marks.lookups.load(Ordering::Relaxed);
        let buf = render(mode, [&a, &b], &list, Rule::TWO, 80);
        assert!(text(&buf).contains("★d29999"), "{}", text(&buf));
        let used = marks.lookups.load(Ordering::Relaxed) - before;
        // two panels of at most 14 rows, and their two path lines
        assert!((1..=30).contains(&used), "{used}");
    }
    assert!(std::sync::Arc::ptr_eq(&marks, &list.marks()));
}
