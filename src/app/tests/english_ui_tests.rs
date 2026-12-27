//! The English texts on whole screens.

use super::*;

// ---- English UI ----

#[test]
fn english_job_summary_and_conflict_dialog() {
    crate::i18n::with_lang(crate::i18n::Lang::En, || {
        let mut r = OpReport::failed("");
        r.outcome = OpOutcome::Done;
        r.copied = 3;
        r.skipped = 1;
        assert_eq!(job_summary(JobKind::Copy, &r), "Copied 3 items, 1 skipped");
        r.outcome = OpOutcome::Cancelled;
        assert_eq!(job_summary(JobKind::Move, &r), "Cancelled (3 done)");
        let d = conflict_dialog(std::path::Path::new("/x/a b.txt"), "");
        let text = format!("{d:?}");
        assert!(text.contains("Confirm overwrite"), "{text}");
        assert!(text.contains("Already exists: a b.txt"), "{text}");
    });
}

#[test]
fn english_screen_titles_and_messages() {
    crate::i18n::with_lang(crate::i18n::Lang::En, || {
        let (_t, mut app) = fixture();
        press(&mut app, KeyCode::F(1));
        assert_eq!(app.screen.as_ref().unwrap().title, "Help");
        app.screen = None;
        app.open_warnings();
        assert_eq!(app.screen.as_ref().unwrap().title, "Config warnings");
        assert!(page_text(&app).contains("No warnings"));
        app.screen = None;
        press(&mut app, KeyCode::F(7));
        let text = format!("{:?}", app.dialog.as_ref().unwrap().0);
        assert!(text.contains("New folder"), "{text}");
        assert!(text.contains("Folder name:"), "{text}");
    });
}

/// The whole screen without what differs between runs and machines: every
/// digit is `0` and the original path `<path>`.
fn stable_text(app: &mut App, w: u16, h: u16) -> String {
    // noon here, in any time zone, on 2001-09-12 (a Wednesday)
    app.clock = || {
        let utc = 1_000_296_000;
        let at = crate::clock::local(utc).unwrap();
        let hours = (i64::from(at.day) - 12) * 24 + i64::from(at.hour) - 12;
        let off = hours * 3600 + i64::from(at.minute) * 60;
        std::time::UNIX_EPOCH + Duration::from_secs((utc - off).unsigned_abs())
    };
    for v in app.trash_views.iter_mut().flatten() {
        v.prev_cwd = "/w".into();
    }
    for p in &mut app.panels {
        p.cwd = "/w".into();
        p.space = None;
        for e in &mut p.entries {
            e.modified = None;
        }
    }
    draw_text(app, w, h)
        .lines()
        .map(|row| {
            assert_eq!(unicode_width::UnicodeWidthStr::width(row), w as usize);
            let row: String = row
                .chars()
                .map(|c| if c.is_ascii_digit() { '0' } else { c })
                .collect();
            match row.split_once("Original: ") {
                Some((head, _)) => format!("{head}Original: <path>"),
                None => row.trim_end().to_string(),
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn english_full_screens_at_normal_and_narrow_sizes() {
    crate::i18n::with_lang(crate::i18n::Lang::En, || {
        let (_tmp, mut app, fake) = fixture_trash();
        let root = app.panels[0].cwd.clone();
        app.undo();
        let ver: String = format!("v{}", crate::VERSION)
            .chars()
            .map(|c| if c.is_ascii_digit() { '0' } else { c })
            .collect();
        let status_row = |width: usize| {
            let left = " Nothing to undo";
            let gap = width - 1 - left.len() - ver.len();
            format!("{left}{}{ver}", " ".repeat(gap))
        };
        let status_80 = status_row(80);
        let status_40 = status_row(40);
        assert_eq!(
            stable_text(&mut app, 80, 24),
            [
                "0Rename  │0View    │0Edit    │0Copy    │0Move    │0Mkdir   │0Del     │0Menu",
                " Path /w                                 Path /w",
                "────────────────────────────────────────────────────────────────────────────────",
                "..            [ UpDir ]                ▲..            [ UpDir ]                ▲",
                "adir         [ SubDir ]                 adir         [ SubDir ]",
                "f        txt         0B                 f        txt         0B",
                "g        txt         0B                 g        txt         0B",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                "                                       ▼                                       ▼",
                "────────────────────────────────────────────────────────────────────────────────",
                status_80.as_str(),
                " Parent │ 00-00-00 │ Wed │ 00:00pm │                           │F0=Help│F00=Quit",
            ]
            .join("\n")
        );
        // under 80 columns: the active panel alone, numbered (HDIR-323)
        assert_eq!(
            stable_text(&mut app, 40, 12),
            [
                "0Re…│0Vi…│0Ed…│0Co…│0Mo…│0Mk…│0Del│0Menu",
                " 0/0 Path /w",
                "────────────────────────────────────────",
                "..            [ UpDir ]                ▲",
                "adir         [ SubDir ]",
                "f        txt         0B",
                "g        txt         0B",
                "",
                "                                       ▼",
                "────────────────────────────────────────",
                status_40.as_str(),
                " Parent │ 00-00-00 │   │F0=Help│F00=Quit",
            ]
            .join("\n")
        );
        app.panels[0].cwd = root.clone();
        app.panels[1].cwd = root.clone();
        trash_files(&fake, &[root.join("f.txt")]);
        alt_f8(&mut app);
        wait_idle(&mut app);
        assert_eq!(
            stable_text(&mut app, 80, 24),
            [
                "0        │0        │0        │0Restore │0        │0Empty   │0Purge   │EscBack",
                " Path Trash · newest first · Esc ← w     Path /w",
                "────────────────────────────────────────────────────────────────────────────────",
                " f.txt         0000-00-00 00:00      0B▲..            [ UpDir ]                ▲",
                "                                        adir         [ SubDir ]",
                "                                        f        txt         0B",
                "                                        g        txt         0B",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                "                                       ▼                                       ▼",
                "────────────────────────────────────────────────────────────────────────────────",
                " Original: <path>",
                " 00-00-00 │ Wed │ 00:00pm │                                            │F00=Quit",
            ]
            .join("\n")
        );
        assert_eq!(
            stable_text(&mut app, 40, 12),
            [
                "0   │0   │0   │0Re…│0   │0Em…│0Pu…│EscB…",
                " 0/0 Path Trash · newest first · Esc ← w",
                "────────────────────────────────────────",
                " f.txt         0000-00-00 00:00      0B▲",
                "",
                "",
                "",
                "",
                "                                       ▼",
                "────────────────────────────────────────",
                " Original: <path>",
                " 00-00-00 │ Wed │ 00:00pm │    │F00=Quit",
            ]
            .join("\n")
        );
    });
}

#[test]
fn english_menu_and_nothing_to_undo_status() {
    crate::i18n::with_lang(crate::i18n::Lang::En, || {
        let (_t, mut app) = fixture();
        app.open_main_menu();
        let menu = format!("{:?}", app.menu.as_ref().unwrap().menu);
        assert!(menu.contains("Choose theme"), "{menu}");
        app.menu = None;
        app.undo();
        assert_eq!(app.status.as_deref(), Some("Nothing to undo"));
    });
}
