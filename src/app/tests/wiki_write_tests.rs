//! HDIR-498 part 2: app & window tests for shared wiki write (`a`), edit (`e`),
//! and delete (`d`).
//!
//! All tests use tempdirs, `FakeTrash`, fake `editor_runner`, `editor_vars`,
//! `draft_base_dir`, and fake SSH sessions; no test touches real trash, real
//! home, real clipboard, real servers, or system temp.

use super::*;
use crate::config::LocalWikiDir;
use crate::remote::{RemoteOs, ScpMode, SshTarget};
use crate::servers::ServerConfig;
use crate::session::{Cmd, CmdOutput, RemoteSession};
use crate::vfs::Location;
use crate::wiki::folder_to_rel;
use std::ffi::OsString;

fn key_char(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
}

fn settle_wiki(app: &mut App) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let _ = app.tick();
        let busy = app.wiki.live_local_scanners.load(Ordering::Acquire) > 0
            || app.wiki.live_remote_scanners.load(Ordering::Acquire) > 0
            || app.wiki.live_local_readers.load(Ordering::Acquire) > 0
            || app.wiki.live_remote_readers.load(Ordering::Acquire) > 0
            || !app.wiki.in_flight.is_empty()
            || app.wiki.scopes.values().any(|s| {
                matches!(
                    s,
                    crate::app::wiki_glue::ScopeState::Scanning { .. }
                        | crate::app::wiki_glue::ScopeState::Ready {
                            refreshing: Some(_),
                            ..
                        }
                        | crate::app::wiki_glue::ScopeState::Denied {
                            refreshing: Some(_),
                            ..
                        }
                )
            });
        if !busy {
            break;
        }
        assert!(Instant::now() < deadline, "wiki settle timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn tick_until(app: &mut App, msg: &str, mut pred: impl FnMut(&App) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !pred(app) {
        let _ = app.tick();
        assert!(
            Instant::now() < deadline,
            "{msg} (status={:?}, note={:?})",
            app.status,
            app.wiki_win.as_ref().and_then(|p| p.note.as_ref())
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn setup_local_wiki_app(
    folder: &Path,
    wiki_dir: &Path,
    draft_dir: &Path,
    fake_trash: Arc<FakeTrash>,
) -> App {
    let mut app = App::with_trash(folder.to_path_buf(), folder.to_path_buf(), fake_trash);
    app.enable_wiki();
    app.settings.wiki = true;
    app.settings.wiki_dir = LocalWikiDir::Custom(wiki_dir.to_path_buf());
    app.wiki.draft_base_dir = Some(draft_dir.to_path_buf());
    app.editor_vars = (None, Some("fake-editor".into()));
    app.toggle_wiki();
    settle_wiki(&mut app);
    app
}

fn find_draft_files(draft_dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(draft_dir) else {
        return out;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            if let Ok(inner) = fs::read_dir(&p) {
                for f in inner.flatten() {
                    out.push(f.path());
                }
            }
        } else {
            out.push(p);
        }
    }
    out
}

fn write_local_page(wiki_dir: &Path, folder: &Path, body: &str) -> PathBuf {
    let canon = fs::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf());
    let rel = folder_to_rel(&canon, cfg!(windows)).unwrap();
    let full = wiki_dir.join(&rel);
    fs::create_dir_all(full.parent().unwrap()).unwrap();
    fs::write(&full, body).unwrap();
    full
}

#[test]
fn local_add_creates_draft_before_editor_and_deletes_draft_only_after_saved() {
    let tmp = TempDir::new().unwrap();
    let folder = tmp.path().join("project");
    let wiki_dir = tmp.path().join("wiki");
    let draft_dir = tmp.path().join("drafts");
    fs::create_dir_all(&folder).unwrap();
    fs::create_dir_all(&wiki_dir).unwrap();
    fs::create_dir_all(&draft_dir).unwrap();

    let trash = Arc::new(FakeTrash::new());
    let mut app = setup_local_wiki_app(&folder, &wiki_dir, &draft_dir, trash);

    let seen_draft: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
    let seen_clone = Arc::clone(&seen_draft);
    app.editor_runner = Arc::new(move |argv| {
        let path = PathBuf::from(argv.last().unwrap());
        assert!(path.exists(), "draft must exist before editor runs");
        *seen_clone.lock().unwrap() = Some(path.clone());
        fs::write(&path, "# Project Notes\n\nSaved from editor.\n").unwrap();
        Ok(())
    });

    app.handle_key(key_char('a'));
    tick_until(&mut app, "add should prepare editor", App::has_pending_edit);

    // Draft must ALREADY exist on disk before run_edit starts.
    let drafts_before = find_draft_files(&draft_dir);
    assert_eq!(
        drafts_before.len(),
        1,
        "draft must exist before editor opens"
    );

    app.run_edit(|f| Ok(f()));
    tick_until(&mut app, "wiki save should finish", |a| {
        !a.has_wiki_writes()
    });

    let canon_folder = fs::canonicalize(&folder).unwrap();
    let rel = folder_to_rel(&canon_folder, cfg!(windows)).unwrap();
    let saved = fs::read_to_string(wiki_dir.join(&rel)).unwrap();
    assert!(
        saved.contains("Saved from editor."),
        "saved content: {saved}"
    );

    // Draft file and dir must be removed ONLY after saved.
    let draft_path = seen_draft.lock().unwrap().clone().unwrap();
    assert!(!draft_path.exists(), "draft should be deleted after save");
    assert!(
        find_draft_files(&draft_dir).is_empty(),
        "draft dir should be cleaned after save"
    );
}

/// Where everybody may do everything, nobody can put a folder of theirs in the
/// place of the draft's while the editor is open. What was edited is saved.
#[cfg(windows)]
#[test]
fn a_draft_is_held_in_its_place_while_it_is_edited() {
    let (tmp, drafts) = crate::temp_copy::tests::open_temp();
    let (folder, wiki_dir) = (tmp.path().join("app"), tmp.path().join("wiki"));
    fs::create_dir_all(&folder).unwrap();
    let page = write_local_page(&wiki_dir, &folder, "# Original\n");
    let mut app = setup_local_wiki_app(&folder, &wiki_dir, &drafts, Arc::new(FakeTrash::new()));
    let seen = Arc::new(Mutex::new(None));
    let to = Arc::clone(&seen);
    app.editor_runner = Arc::new(move |argv| {
        let file = PathBuf::from(argv.last().unwrap());
        let dir = file.parent().unwrap();
        let moved = fs::rename(dir, dir.with_file_name("away")).is_ok();
        let open = crate::platform::test_lets_everyone_in(&file);
        // (as an editor saves that writes a new file)
        let new = dir.join("new");
        fs::write(&new, "# Edited\n").unwrap();
        fs::rename(&new, &file).unwrap();
        *to.lock().unwrap() = Some((moved, open, dir.to_path_buf()));
        Ok(())
    });
    app.handle_key(key_char('e'));
    tick_until(&mut app, "edit prepares", App::has_pending_edit);
    app.run_edit(|f| Ok(f()));
    tick_until(&mut app, "saved", |a| !a.has_wiki_writes());
    let (moved, open, dir) = seen.lock().unwrap().take().unwrap();
    assert!(!moved && !open);
    assert_eq!(fs::read_to_string(&page).unwrap(), "# Edited\n");
    assert!(!dir.exists());
}

/// A draft that could not be closed to others (FAT) is told of, however the
/// edit ends.
#[test]
fn an_open_draft_is_told_of() {
    type Ends = fn(&[OsString]) -> Result<(), String>;
    let changed: Ends = |a| {
        fs::write(a.last().unwrap(), "# New\n").unwrap();
        Ok(())
    };
    let bad: Ends = |a| {
        fs::write(a.last().unwrap(), b"\xff\xfe").unwrap();
        Ok(())
    };
    let ends = [
        changed,
        bad,
        |_| Ok(()),
        |_| Err("편집기 실행 실패: missing-ed".into()),
    ];
    for (n, end) in ends.into_iter().enumerate() {
        for open in [true, false] {
            let tmp = TempDir::new().unwrap();
            let [folder, wiki_dir, drafts] = ["app", "wiki", "drafts"].map(|d| tmp.path().join(d));
            fs::create_dir_all(&folder).unwrap();
            fs::create_dir_all(&drafts).unwrap();
            write_local_page(&wiki_dir, &folder, "# Page\n");
            let trash = Arc::new(FakeTrash::new());
            let mut app = setup_local_wiki_app(&folder, &wiki_dir, &drafts, trash);
            app.editor_runner = Arc::new(end);
            app.handle_key(key_char('e'));
            tick_until(&mut app, "edit prepares", App::has_pending_edit);
            app.waiting_wiki_edit.as_mut().unwrap().held.set_open(open);
            app.run_edit(|f| Ok(f()));
            tick_until(&mut app, "ends", |a| !a.has_wiki_writes());
            let status = app.status.clone().unwrap_or_default();
            assert!(!status.is_empty(), "{n}");
            let told = status.contains(crate::temp_copy::open_msg());
            assert_eq!(told, open, "{n}: {status}");
        }
    }
}

#[test]
fn local_edit_unchanged_deletes_draft_without_writing() {
    let tmp = TempDir::new().unwrap();
    let folder = tmp.path().join("app");
    let wiki_dir = tmp.path().join("wiki");
    let draft_dir = tmp.path().join("drafts");
    fs::create_dir_all(&folder).unwrap();
    fs::create_dir_all(&draft_dir).unwrap();
    let page_path = write_local_page(&wiki_dir, &folder, "# Original\n\nBody.\n");

    let trash = Arc::new(FakeTrash::new());
    let mut app = setup_local_wiki_app(&folder, &wiki_dir, &draft_dir, trash);

    app.editor_runner = Arc::new(|_argv| Ok(()));
    app.handle_key(key_char('e'));
    tick_until(&mut app, "edit should prepare", App::has_pending_edit);
    app.run_edit(|f| Ok(f()));
    tick_until(&mut app, "save worker should finish", |a| {
        !a.has_wiki_writes()
    });

    assert_eq!(
        fs::read_to_string(&page_path).unwrap(),
        "# Original\n\nBody.\n"
    );
    assert!(
        find_draft_files(&draft_dir).is_empty(),
        "unchanged draft should be deleted"
    );
}

#[test]
fn local_edit_invalid_utf8_and_too_large_keep_draft_and_report_path() {
    let tmp = TempDir::new().unwrap();
    let folder = tmp.path().join("app");
    let wiki_dir = tmp.path().join("wiki");
    let draft_dir = tmp.path().join("drafts");
    fs::create_dir_all(&folder).unwrap();
    fs::create_dir_all(&draft_dir).unwrap();
    let page_path = write_local_page(&wiki_dir, &folder, "# Original\n");

    let trash = Arc::new(FakeTrash::new());
    let mut app = setup_local_wiki_app(&folder, &wiki_dir, &draft_dir, trash);

    // 1. Invalid UTF-8
    let bad_draft: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
    let bad_clone = Arc::clone(&bad_draft);
    app.editor_runner = Arc::new(move |argv| {
        let p = PathBuf::from(argv.last().unwrap());
        *bad_clone.lock().unwrap() = Some(p.clone());
        fs::write(&p, [0xFF, 0xFE, 0x00]).unwrap();
        Ok(())
    });

    app.handle_key(key_char('e'));
    tick_until(&mut app, "edit prepares", App::has_pending_edit);
    app.run_edit(|f| Ok(f()));
    tick_until(&mut app, "save finishes", |a| !a.has_wiki_writes());

    let kept = bad_draft.lock().unwrap().clone().unwrap();
    assert!(kept.exists(), "invalid UTF-8 draft must be kept on disk");
    assert_eq!(fs::read_to_string(&page_path).unwrap(), "# Original\n");
    let status = app.status.clone().unwrap_or_default();
    assert!(
        status.contains(&kept.display().to_string()),
        "status must report kept draft path: {status}"
    );

    // Draw one frame so `fail_box` becomes visible, then wait settle and dismiss with Esc.
    let backend = TestBackend::new(100, 30);
    let mut term = Terminal::new(backend).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    std::thread::sleep(Duration::from_millis(crate::dialog::SETTLE_MS + 30));
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

    // 2. Over 256 KiB
    let big_draft: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
    let big_clone = Arc::clone(&big_draft);
    app.editor_runner = Arc::new(move |argv| {
        let p = PathBuf::from(argv.last().unwrap());
        *big_clone.lock().unwrap() = Some(p.clone());
        fs::write(&p, vec![b'a'; crate::wiki::MAX_WIKI_BYTES + 1]).unwrap();
        Ok(())
    });

    app.handle_key(key_char('e'));
    tick_until(&mut app, "edit prepares", App::has_pending_edit);
    app.run_edit(|f| Ok(f()));
    tick_until(&mut app, "save finishes", |a| !a.has_wiki_writes());

    let kept_big = big_draft.lock().unwrap().clone().unwrap();
    assert!(kept_big.exists(), "oversized draft must be kept on disk");
    let status = app.status.clone().unwrap_or_default();
    assert!(
        status.contains(&kept_big.display().to_string()),
        "status must report oversized draft path: {status}"
    );
}

#[test]
fn local_edit_conflict_keeps_draft_reports_path_and_reloads_latest() {
    let tmp = TempDir::new().unwrap();
    let folder = tmp.path().join("shared");
    let wiki_dir = tmp.path().join("wiki");
    let draft_dir = tmp.path().join("drafts");
    fs::create_dir_all(&folder).unwrap();
    fs::create_dir_all(&draft_dir).unwrap();
    let page_path = write_local_page(&wiki_dir, &folder, "# V1\n");

    let trash = Arc::new(FakeTrash::new());
    let mut app = setup_local_wiki_app(&folder, &wiki_dir, &draft_dir, trash);

    let page_for_other = page_path.clone();
    let draft_seen: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
    let draft_clone = Arc::clone(&draft_seen);
    app.editor_runner = Arc::new(move |argv| {
        // Another user updates the page while our editor is open.
        fs::write(&page_for_other, "# V2 by Bob\n").unwrap();
        let p = PathBuf::from(argv.last().unwrap());
        *draft_clone.lock().unwrap() = Some(p.clone());
        fs::write(&p, "# V2 by Alice\n").unwrap();
        Ok(())
    });

    app.handle_key(key_char('e'));
    tick_until(&mut app, "edit prepares", App::has_pending_edit);
    app.run_edit(|f| Ok(f()));
    tick_until(&mut app, "conflict save finishes", |a| !a.has_wiki_writes());
    settle_wiki(&mut app);

    // Other user's file is NOT overwritten.
    assert_eq!(fs::read_to_string(&page_path).unwrap(), "# V2 by Bob\n");
    // Alice's draft survives on disk and its path is reported.
    let kept = draft_seen.lock().unwrap().clone().unwrap();
    assert!(kept.exists(), "conflicted draft must survive on disk");
    assert_eq!(fs::read_to_string(&kept).unwrap(), "# V2 by Alice\n");
    let status = app.status.clone().unwrap_or_default();
    assert!(
        status.contains(&kept.display().to_string()),
        "conflict status must report draft path: {status}"
    );
}

#[test]
fn editor_not_started_keeps_draft_and_reports_path() {
    let tmp = TempDir::new().unwrap();
    let folder = tmp.path().join("app");
    let wiki_dir = tmp.path().join("wiki");
    let draft_dir = tmp.path().join("drafts");
    fs::create_dir_all(&folder).unwrap();
    fs::create_dir_all(&draft_dir).unwrap();
    write_local_page(&wiki_dir, &folder, "# Page\n");

    let trash = Arc::new(FakeTrash::new());
    let mut app = setup_local_wiki_app(&folder, &wiki_dir, &draft_dir, trash);

    app.editor_runner = Arc::new(|_| Err("편집기 실행 실패: missing-ed".into()));
    app.handle_key(key_char('e'));
    tick_until(&mut app, "edit prepares", App::has_pending_edit);
    let drafts = find_draft_files(&draft_dir);
    assert_eq!(drafts.len(), 1);
    app.run_edit(|f| Ok(f()));

    assert!(
        drafts[0].exists(),
        "draft must survive when editor fails to start"
    );
    let status = app.status.clone().unwrap_or_default();
    assert!(
        status.contains(&drafts[0].display().to_string()),
        "status must report draft path on editor start failure: {status}"
    );
}

#[test]
fn inherited_page_e_edits_parent_and_names_it_while_a_adds_for_current_folder() {
    let tmp = TempDir::new().unwrap();
    let parent = tmp.path().join("parent");
    let child = parent.join("child");
    let wiki_dir = tmp.path().join("wiki");
    let draft_dir = tmp.path().join("drafts");
    fs::create_dir_all(&child).unwrap();
    fs::create_dir_all(&draft_dir).unwrap();
    let parent_page = write_local_page(&wiki_dir, &parent, "# Parent Wiki\n");

    let trash = Arc::new(FakeTrash::new());
    let mut app = setup_local_wiki_app(&child, &wiki_dir, &draft_dir, trash);

    // 1. Pressing `e` on inherited page edits the parent's page and names the parent folder.
    app.editor_runner = Arc::new(|argv| {
        let p = PathBuf::from(argv.last().unwrap());
        fs::write(&p, "# Parent Wiki Updated\n").unwrap();
        Ok(())
    });
    app.handle_key(key_char('e'));
    tick_until(&mut app, "inherited edit prepares", App::has_pending_edit);
    let work = app.edit_work().expect("wiki edit_work");
    let title = work.title().to_string();
    assert!(
        title.contains("parent"),
        "inherited edit title must name parent folder: {title}"
    );
    // Run the edit via normal path after re-triggering or directly completing:
    app.run_here(Some(work), |f| Ok(f()));
    tick_until(&mut app, "parent save finishes", |a| !a.has_wiki_writes());
    assert_eq!(
        fs::read_to_string(&parent_page).unwrap(),
        "# Parent Wiki Updated\n"
    );

    // 2. Pressing `a` on child creates a NEW page for child, not parent!
    app.editor_runner = Arc::new(|argv| {
        let p = PathBuf::from(argv.last().unwrap());
        fs::write(&p, "# Child Wiki\n").unwrap();
        Ok(())
    });
    app.handle_key(key_char('a'));
    tick_until(&mut app, "child add prepares", App::has_pending_edit);
    app.run_edit(|f| Ok(f()));
    tick_until(&mut app, "child save finishes", |a| !a.has_wiki_writes());

    let canon_child = fs::canonicalize(&child).unwrap();
    let child_rel = folder_to_rel(&canon_child, cfg!(windows)).unwrap();
    assert_eq!(
        fs::read_to_string(wiki_dir.join(&child_rel)).unwrap(),
        "# Child Wiki\n"
    );
    assert_eq!(
        fs::read_to_string(&parent_page).unwrap(),
        "# Parent Wiki Updated\n"
    );
}

#[test]
fn local_delete_uses_danger_choice_cancel_default_settle_time_and_trash_shim() {
    let tmp = TempDir::new().unwrap();
    let folder = tmp.path().join("delme");
    let wiki_dir = tmp.path().join("wiki");
    let draft_dir = tmp.path().join("drafts");
    fs::create_dir_all(&folder).unwrap();
    fs::create_dir_all(&draft_dir).unwrap();
    let page_path = write_local_page(&wiki_dir, &folder, "# Delete Me\n");
    let canon_page = fs::canonicalize(&page_path).unwrap();

    let trash = Arc::new(FakeTrash::new());
    let mut app = setup_local_wiki_app(&folder, &wiki_dir, &draft_dir, Arc::clone(&trash));

    // Press `d` -> worker reads stamp -> danger_choice dialog opens with Cancel selected.
    app.handle_key(key_char('d'));
    tick_until(&mut app, "delete dialog should open", |a| {
        a.dialog.is_some()
    });

    let note = |a: &App| a.wiki_win.as_ref().unwrap().note.clone();
    assert_eq!((note(&app), app.status.clone()), (None, None), "asked now");

    // Bare Enter must cancel (Cancel is selected by default!).
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.dialog.is_none(), "bare Enter must cancel");
    assert!(page_path.exists(), "cancelled delete must keep page");
    assert!(trash.trashed.lock().unwrap().is_empty());

    // Press `d` again, move selection to confirm (Left), verify settle time ignores
    // immediate Enter, then wait past settle time and press Enter.
    app.handle_key(key_char('d'));
    app.status = Some("of another job".into());
    tick_until(&mut app, "delete dialog opens again", |a| {
        a.dialog.is_some()
    });
    assert_eq!(app.status.as_deref(), Some("of another job"));
    app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(
        app.dialog.is_some(),
        "settle time must ignore immediate Enter"
    );
    std::thread::sleep(Duration::from_millis(crate::dialog::SETTLE_MS + 30));
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    tick_until(&mut app, "delete worker finishes", |a| !a.has_wiki_writes());

    let trashed = trash.trashed.lock().unwrap().clone();
    assert_eq!(trashed.len(), 1, "local delete must call FakeTrash shim");
    assert_eq!(
        trashed[0], canon_page,
        "trashed path {:?} != {:?}",
        trashed[0], canon_page
    );
}

struct RemoteWikiFake {
    calls: Mutex<Vec<String>>,
    write_gate: Option<Arc<Mutex<()>>>,
    toc: Vec<u8>,
    pages: Mutex<std::collections::HashMap<String, Vec<u8>>>,
}

impl RemoteWikiFake {
    fn handle_cmd(&self, argv: &[OsString], stdin: &[u8]) -> CmdOutput {
        let raw_last = argv
            .last()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let cmd = crate::remote::login_unwrap(raw_last.as_bytes())
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or(raw_last);
        self.calls.lock().unwrap().push(cmd.clone());
        if cmd.contains("-print0") {
            return CmdOutput {
                code: Some(0),
                stdout: self.toc.clone(),
                stderr: Vec::new(),
            };
        }
        // Read-for-edit (emits stamp + NUL + raw bytes)
        if cmd.contains("cat -- \"./$base\"") {
            let pages = self.pages.lock().unwrap();
            for (rel, body) in pages.iter() {
                let base = rel.rsplit('/').next().unwrap_or(rel);
                if cmd.contains(base) {
                    let mut out = format!(
                        "1 100 100 {} 664 1000 1000 12345 {}\0",
                        body.len(),
                        body.len()
                    )
                    .into_bytes();
                    out.extend_from_slice(body);
                    return CmdOutput {
                        code: Some(0),
                        stdout: out,
                        stderr: Vec::new(),
                    };
                }
            }
            return CmdOutput {
                code: Some(36),
                stdout: Vec::new(),
                stderr: Vec::new(),
            };
        }
        // Write script (contains mktemp -d)
        if cmd.contains("mktemp -d") {
            if let Some(g) = &self.write_gate {
                let _lock = g.lock().unwrap();
            }
            let _ = stdin;
            return CmdOutput {
                code: Some(0),
                stdout: Vec::new(),
                stderr: Vec::new(),
            };
        }
        // Delete script (contains rm --)
        if cmd.contains("rm -- ") {
            return CmdOutput {
                code: Some(0),
                stdout: Vec::new(),
                stderr: Vec::new(),
            };
        }
        // Normal read (head -c)
        if cmd.contains("head -c") {
            let pages = self.pages.lock().unwrap();
            for (rel, body) in pages.iter() {
                if cmd.contains(rel) {
                    return CmdOutput {
                        code: Some(0),
                        stdout: body.clone(),
                        stderr: Vec::new(),
                    };
                }
            }
            return CmdOutput {
                code: Some(23),
                stdout: Vec::new(),
                stderr: Vec::new(),
            };
        }
        CmdOutput {
            code: Some(0),
            stdout: Vec::new(),
            stderr: Vec::new(),
        }
    }
}

impl Cmd for RemoteWikiFake {
    fn run(&self, argv: &[OsString]) -> CmdOutput {
        self.handle_cmd(argv, &[])
    }

    fn run_with_stdin(
        &self,
        argv: &[OsString],
        stdin: &[u8],
        _limit: Duration,
        _cancel: &AtomicBool,
    ) -> Result<CmdOutput, String> {
        Ok(self.handle_cmd(argv, stdin))
    }

    fn run_interactive(&self, argv: &[OsString]) -> CmdOutput {
        self.run(argv)
    }
}

fn make_remote_wiki_app(cmd: Arc<RemoteWikiFake>, draft_dir: &Path) -> (App, Arc<RemoteSession>) {
    let tmp = TempDir::new().unwrap();
    let sess = Arc::new(RemoteSession::new(
        "srv".into(),
        SshTarget {
            host: "srv.example".into(),
            port: None,
            control_path: PathBuf::new(),
        },
        RemoteOs::Linux,
        ScpMode::Legacy,
        cmd,
    ));
    let mut app = App::with_trash(
        tmp.path().to_path_buf(),
        tmp.path().to_path_buf(),
        Arc::new(FakeTrash::new()),
    );
    app.enable_wiki();
    app.settings.wiki = true;
    app.wiki.draft_base_dir = Some(draft_dir.to_path_buf());
    app.editor_vars = (None, Some("fake-editor".into()));
    app.settings.config.servers.push(ServerConfig {
        name: Some("srv".into()),
        host: Some("srv.example".into()),
        port: None,
        path: None,
        theme: None,
        wiki_dir: Some("/srv/wiki".into()),
        match_glob: None,
        line: 0,
        ..ServerConfig::default()
    });
    app.panels[0].set_location(Location::Remote(Arc::clone(&sess)), PathBuf::from("/etc/a"));
    app.toggle_wiki();
    settle_wiki(&mut app);
    (app, sess)
}

#[test]
fn remote_delete_says_for_good_and_deletes_exact_dialog_target_even_if_panel_moves() {
    let draft_tmp = TempDir::new().unwrap();
    let mut pages = std::collections::HashMap::new();
    pages.insert("pages/etc/a.md".into(), b"# Page A\n".to_vec());
    pages.insert("pages/etc/b.md".into(), b"# Page B\n".to_vec());
    let cmd = Arc::new(RemoteWikiFake {
        calls: Mutex::new(Vec::new()),
        write_gate: None,
        toc: b"./pages/etc/a.md\0./pages/etc/b.md\0".to_vec(),
        pages: Mutex::new(pages),
    });
    let (mut app, _) = make_remote_wiki_app(Arc::clone(&cmd), draft_tmp.path());

    // Press `d` while viewing /etc/a.
    app.handle_key(key_char('d'));
    tick_until(&mut app, "remote delete dialog opens", |a| {
        a.dialog.is_some()
    });

    // Dialog must be red danger_choice mentioning permanent / for good.
    let dialog_text = format!("{:?}", app.dialog.as_ref().unwrap().0);
    assert!(
        dialog_text.contains("영구 삭제") || dialog_text.contains("for good"),
        "remote delete dialog must say permanent/for good: {dialog_text}"
    );

    // Move panel to /etc/b while the confirmation dialog is open!
    app.panels[0].cwd = PathBuf::from("/etc/b");

    // Move to confirm (Left), wait past settle time, and press Enter.
    app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
    std::thread::sleep(Duration::from_millis(crate::dialog::SETTLE_MS + 30));
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    tick_until(&mut app, "remote delete finishes", |a| !a.has_wiki_writes());

    let calls = cmd.calls.lock().unwrap();
    let del_call = calls
        .iter()
        .find(|c| c.contains("rm -- "))
        .expect("remote delete command must have run");
    assert!(
        del_call.contains("a.md") && !del_call.contains("b.md"),
        "must delete exact dialog target a.md, not moved panel b.md: {del_call}"
    );
}

#[test]
fn quit_f4_and_duplicate_blocked_while_wiki_save_runs_and_abandoned_quit_keeps_draft() {
    let draft_tmp = TempDir::new().unwrap();
    let gate = Arc::new(Mutex::new(()));
    let guard = gate.lock().unwrap();

    let mut pages = std::collections::HashMap::new();
    pages.insert("pages/etc/a.md".into(), b"# Page A\n".to_vec());
    let cmd = Arc::new(RemoteWikiFake {
        calls: Mutex::new(Vec::new()),
        write_gate: Some(Arc::clone(&gate)),
        toc: b"./pages/etc/a.md\0".to_vec(),
        pages: Mutex::new(pages),
    });
    let (mut app, sess) = make_remote_wiki_app(Arc::clone(&cmd), draft_tmp.path());

    let draft_seen: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
    let dc = Arc::clone(&draft_seen);
    app.editor_runner = Arc::new(move |argv| {
        let p = PathBuf::from(argv.last().unwrap());
        *dc.lock().unwrap() = Some(p.clone());
        fs::write(&p, "# Page A Edited\n").unwrap();
        Ok(())
    });

    app.handle_key(key_char('e'));
    tick_until(&mut app, "remote edit prepares", App::has_pending_edit);
    app.run_edit(|f| Ok(f()));

    // Save worker is now blocked on `gate`.
    assert!(app.has_wiki_writes(), "wiki save must be in flight");
    assert!(
        app.quit_refused(),
        "quitting must be refused while wiki save runs"
    );
    assert!(
        !app.cut_short_lines().is_empty(),
        "cut_short_lines must warn about running wiki save"
    );
    assert!(
        app.saving_in(&sess, &[PathBuf::from("/srv/wiki/pages/etc/a.md")])
            .is_some(),
        "saving_in must block F4/delete/rename on the same remote wiki file"
    );

    // Second edit or delete of the same page must be refused while save runs.
    app.handle_key(key_char('e'));
    assert!(!app.has_pending_edit());
    app.handle_key(key_char('d'));
    assert!(app.dialog.is_none());

    // Forced/timed-out quit_uploads must return false, print draft path, and keep draft!
    let mut err = Vec::new();
    let ok = app.quit_uploads(Duration::from_millis(30), &mut || None, &mut err);
    assert!(!ok, "abandoned wiki save must return false");
    let err_text = String::from_utf8_lossy(&err);
    let kept = draft_seen.lock().unwrap().clone().unwrap();
    assert!(
        err_text.contains(&kept.display().to_string()),
        "quit_uploads must report kept draft path: {err_text}"
    );

    // Release gate: abandoned save must STILL leave draft intact on disk!
    drop(guard);
    std::thread::sleep(Duration::from_millis(50));
    assert!(
        kept.exists(),
        "draft must survive quitting even after abandoned worker finishes"
    );
}

#[test]
fn hdir_gui_edit_work_runs_wiki_editor_in_box_and_leader_has_a_e_d() {
    let tmp = TempDir::new().unwrap();
    let folder = tmp.path().join("gui_proj");
    let wiki_dir = tmp.path().join("wiki");
    let draft_dir = tmp.path().join("drafts");
    fs::create_dir_all(&folder).unwrap();
    fs::create_dir_all(&draft_dir).unwrap();
    write_local_page(&wiki_dir, &folder, "# GUI Page\n");

    let mut app = setup_local_wiki_app(&folder, &wiki_dir, &draft_dir, Arc::new(FakeTrash::new()));

    // Leader wiki_menu must expose a (F7), e (F4), d (F8), and dim `a` when page already exists.
    let leader = crate::leader::Leader::default();
    let menu = leader.menu_for(Context::Wiki).expect("wiki leader menu");
    let keys: Vec<char> = menu.items.iter().map(|i| i.key).collect();
    assert!(
        keys.contains(&'a') && keys.contains(&'e') && keys.contains(&'d'),
        "{keys:?}"
    );
    assert!(
        app.wiki_why_not(crate::leader::Cmd::Key(7)).is_some(),
        "a (Add) must be dimmed when exact page already exists"
    );
    assert!(
        app.wiki_why_not(crate::leader::Cmd::Key(4)).is_none(),
        "e (Edit) must be enabled for existing page"
    );
    assert!(
        app.wiki_why_not(crate::leader::Cmd::Key(8)).is_none(),
        "d (Delete) must be enabled for existing page"
    );

    // Trigger edit and verify `App::edit_work()` produces a titled Work (hdir-gui box path).
    app.handle_key(key_char('e'));
    tick_until(&mut app, "gui edit prepares", App::has_pending_edit);
    let work = app
        .edit_work()
        .expect("edit_work must return Some for wiki edit");
    assert!(
        work.title().contains("gui_proj"),
        "gui work title must name folder: {}",
        work.title()
    );
}

#[cfg(unix)]
#[test]
fn wiki_heir_for_parameterized_uid_inherits_user_owner_only_when_root() {
    use crate::wiki_io::{local_page_owner_for, wiki_heir_for};
    // Root (euid 0) inside a non-root user's folder (uid 501, gid 20): inherits user.
    assert_eq!(wiki_heir_for(0, 501, 20), Some((501, 20)));
    // Root inside a root-owned folder (/tmp, uid 0): stays root (None).
    assert_eq!(wiki_heir_for(0, 0, 0), None);
    // Normal user (euid 501) inside any folder: never attempts chown (None).
    assert_eq!(wiki_heir_for(501, 501, 20), None);
    assert_eq!(wiki_heir_for(501, 502, 20), None);

    // Review point 10: root editing an EXISTING page preserves ITS owner/group,
    // not the folder's; root creating a NEW page inherits the folder's owner/group.
    assert_eq!(
        local_page_owner_for(0, Some((1001, 1002)), (501, 20)),
        Some((1001, 1002))
    );
    assert_eq!(local_page_owner_for(0, None, (501, 20)), Some((501, 20)));
    assert_eq!(local_page_owner_for(0, None, (0, 0)), None);
    assert_eq!(
        local_page_owner_for(501, Some((1001, 1002)), (501, 20)),
        None
    );
}

#[test]
fn review_1_delete_inherited_page_warns_about_parent_and_names_both_folders() {
    let tmp = TempDir::new().unwrap();
    let parent = tmp.path().join("parent_dir");
    let child = parent.join("child_dir");
    let wiki_dir = tmp.path().join("wiki");
    let draft_dir = tmp.path().join("drafts");
    fs::create_dir_all(&child).unwrap();
    fs::create_dir_all(&draft_dir).unwrap();
    write_local_page(&wiki_dir, &parent, "# Parent\n");

    let mut app = setup_local_wiki_app(&child, &wiki_dir, &draft_dir, Arc::new(FakeTrash::new()));
    app.handle_key(key_char('d'));
    tick_until(&mut app, "delete dialog opens", |a| a.dialog.is_some());

    let dialog_text = format!("{:?}", app.dialog.as_ref().unwrap().0);
    assert!(
        dialog_text.contains("상위 폴더의 문서") || dialog_text.contains("parent folder"),
        "inherited delete dialog must warn about parent folder: {dialog_text}"
    );
    assert!(
        dialog_text.contains("parent_dir") && dialog_text.contains("child_dir"),
        "inherited delete dialog must name both parent and child folders: {dialog_text}"
    );
}

#[test]
fn review_2_save_while_scanning_does_not_replace_index_with_single_page() {
    let tmp = TempDir::new().unwrap();
    let folder = tmp.path().join("cur");
    let other = tmp.path().join("other");
    let wiki_dir = tmp.path().join("wiki");
    let draft_dir = tmp.path().join("drafts");
    fs::create_dir_all(&folder).unwrap();
    fs::create_dir_all(&other).unwrap();
    fs::create_dir_all(&draft_dir).unwrap();
    write_local_page(&wiki_dir, &other, "# Other\n");

    let mut app = setup_local_wiki_app(&folder, &wiki_dir, &draft_dir, Arc::new(FakeTrash::new()));
    let (scope, _) = app.panel_wiki_scope(0).unwrap();

    app.editor_runner = Arc::new(|argv| {
        let p = PathBuf::from(argv.last().unwrap());
        fs::write(&p, "# New Cur\n").unwrap();
        Ok(())
    });
    app.handle_key(key_char('a'));
    tick_until(&mut app, "add prepares", App::has_pending_edit);

    // Simulate that the scope is currently Scanning when the save completes.
    app.wiki.scopes.insert(
        scope.clone(),
        crate::app::wiki_glue::ScopeState::Scanning {
            cancel: Arc::new(AtomicBool::new(false)),
            started: Instant::now(),
        },
    );
    app.run_edit(|f| Ok(f()));
    tick_until(&mut app, "save finishes", |a| !a.has_wiki_writes());

    // Must NOT have fabricated a 1-page Ready index overwriting Scanning!
    if let Some(crate::app::wiki_glue::ScopeState::Ready { index, .. }) =
        app.wiki.scopes.get(&scope)
    {
        assert!(
            index.len() >= 2,
            "must not replace Scanning with a 1-page Ready index (got len={})",
            index.len()
        );
    }
}

#[test]
fn review_3_edit_while_scanning_says_still_loading_and_does_not_start_new_page() {
    let tmp = TempDir::new().unwrap();
    let folder = tmp.path().join("proj");
    let wiki_dir = tmp.path().join("wiki");
    let draft_dir = tmp.path().join("drafts");
    fs::create_dir_all(&folder).unwrap();
    fs::create_dir_all(&wiki_dir).unwrap();
    fs::create_dir_all(&draft_dir).unwrap();

    let mut app = setup_local_wiki_app(&folder, &wiki_dir, &draft_dir, Arc::new(FakeTrash::new()));
    let (scope, _) = app.panel_wiki_scope(0).unwrap();
    app.wiki.scopes.insert(
        scope,
        crate::app::wiki_glue::ScopeState::Scanning {
            cancel: Arc::new(AtomicBool::new(false)),
            started: Instant::now(),
        },
    );

    app.handle_key(key_char('e'));
    std::thread::sleep(Duration::from_millis(40));
    let _ = app.tick();
    assert!(
        !app.has_pending_edit() && app.wiki.preparing.is_empty(),
        "e while Scanning must not start a new page"
    );
    let status = app.status.clone().unwrap_or_default();
    assert!(
        status.contains("불러오는 중") || status.contains("loading"),
        "e while Scanning must say still loading: {status}"
    );
}

#[test]
fn review_4_second_edit_refused_while_preparing_and_reset_drops_late_draft() {
    let tmp = TempDir::new().unwrap();
    let folder = tmp.path().join("proj");
    let wiki_dir = tmp.path().join("wiki");
    let draft_dir = tmp.path().join("drafts");
    fs::create_dir_all(&folder).unwrap();
    fs::create_dir_all(&draft_dir).unwrap();
    write_local_page(&wiki_dir, &folder, "# Page\n");

    let mut app = setup_local_wiki_app(&folder, &wiki_dir, &draft_dir, Arc::new(FakeTrash::new()));

    // Start edit, then immediately reset_wiki() before tick_wiki drains EditReady.
    app.handle_key(key_char('e'));
    app.reset_wiki();
    std::thread::sleep(Duration::from_millis(80));
    let _ = app.tick();

    assert!(
        !app.has_pending_edit(),
        "EditReady from before reset() must be dropped"
    );
    assert!(
        find_draft_files(&draft_dir).is_empty(),
        "untouched draft from stale generation must be cleaned up"
    );
}

#[test]
fn review_5_closing_wiki_while_preparing_cancels_edit_and_cleans_draft() {
    let tmp = TempDir::new().unwrap();
    let folder = tmp.path().join("proj");
    let wiki_dir = tmp.path().join("wiki");
    let draft_dir = tmp.path().join("drafts");
    fs::create_dir_all(&folder).unwrap();
    fs::create_dir_all(&draft_dir).unwrap();
    write_local_page(&wiki_dir, &folder, "# Page\n");

    let mut app = setup_local_wiki_app(&folder, &wiki_dir, &draft_dir, Arc::new(FakeTrash::new()));
    app.handle_key(key_char('e'));
    // Close wiki window while prepare worker runs.
    app.close_wiki();
    std::thread::sleep(Duration::from_millis(80));
    let _ = app.tick();

    assert!(
        !app.has_pending_edit(),
        "editor must not open after wiki window was closed"
    );
    assert!(
        find_draft_files(&draft_dir).is_empty(),
        "untouched draft must be cleaned when edit is cancelled on close"
    );
}

#[test]
fn review_7_quit_reports_waiting_and_active_edit_drafts() {
    let tmp = TempDir::new().unwrap();
    let folder = tmp.path().join("proj");
    let wiki_dir = tmp.path().join("wiki");
    let draft_dir = tmp.path().join("drafts");
    fs::create_dir_all(&folder).unwrap();
    fs::create_dir_all(&draft_dir).unwrap();
    write_local_page(&wiki_dir, &folder, "# Page\n");

    let mut app = setup_local_wiki_app(&folder, &wiki_dir, &draft_dir, Arc::new(FakeTrash::new()));
    app.handle_key(key_char('e'));
    tick_until(&mut app, "edit prepares", App::has_pending_edit);
    let drafts = find_draft_files(&draft_dir);
    assert_eq!(drafts.len(), 1);

    // Quit while edit is still waiting (never ran editor).
    let mut err = Vec::new();
    let ok = app.quit_uploads(Duration::from_millis(30), &mut || None, &mut err);
    let err_text = String::from_utf8_lossy(&err);
    assert!(!ok, "quitting with waiting wiki draft must report it");
    assert!(
        err_text.contains(&drafts[0].display().to_string()),
        "quit report must name waiting draft path: {err_text}"
    );
    assert!(drafts[0].exists(), "waiting draft must survive quit");
}

#[test]
fn review_8_wiki_target_busy_matches_across_reconnect_new_session_id() {
    let draft_tmp = TempDir::new().unwrap();
    let gate = Arc::new(Mutex::new(()));
    let _guard = gate.lock().unwrap();

    let mut pages = std::collections::HashMap::new();
    pages.insert("pages/etc/a.md".into(), b"# Page A\n".to_vec());
    let cmd = Arc::new(RemoteWikiFake {
        calls: Mutex::new(Vec::new()),
        write_gate: Some(Arc::clone(&gate)),
        toc: b"./pages/etc/a.md\0".to_vec(),
        pages: Mutex::new(pages),
    });
    let (mut app, _) = make_remote_wiki_app(Arc::clone(&cmd), draft_tmp.path());

    app.editor_runner = Arc::new(|argv| {
        let p = PathBuf::from(argv.last().unwrap());
        fs::write(&p, "# Edited\n").unwrap();
        Ok(())
    });
    app.handle_key(key_char('e'));
    tick_until(&mut app, "remote edit prepares", App::has_pending_edit);
    app.run_edit(|f| Ok(f()));
    assert!(app.has_wiki_writes());

    // Simulate reconnect: brand new RemoteSession with a different session_id for the same host!
    let sess2 = Arc::new(RemoteSession::new(
        "srv-alias".into(),
        SshTarget {
            host: "srv.example".into(),
            port: None,
            control_path: PathBuf::new(),
        },
        RemoteOs::Linux,
        ScpMode::Legacy,
        Arc::clone(&cmd) as Arc<dyn Cmd>,
    ));
    let new_scope = crate::app::wiki_glue::WikiScopeKey::Remote {
        session_id: sess2.id,
        server_name: "srv-alias".into(),
        wiki_dir: PathBuf::from("/srv/wiki"),
    };
    assert!(
        app.wiki_target_busy(&new_scope, Some(&sess2), Path::new("pages/etc/a.md")),
        "wiki_target_busy must match across reconnect (new session_id) for same host/port/wiki_dir"
    );
}

#[test]
fn review_9_delete_does_not_unpin_other_servers_same_rel_file() {
    let tmp = TempDir::new().unwrap();
    let folder = tmp.path().join("same");
    let wiki_dir = tmp.path().join("wiki");
    let draft_dir = tmp.path().join("drafts");
    fs::create_dir_all(&folder).unwrap();
    fs::create_dir_all(&draft_dir).unwrap();
    write_local_page(&wiki_dir, &folder, "# Local\n");

    let mut app = setup_local_wiki_app(&folder, &wiki_dir, &draft_dir, Arc::new(FakeTrash::new()));
    let canon = fs::canonicalize(&folder).unwrap();
    let rel = folder_to_rel(&canon, cfg!(windows)).unwrap();

    // Pin a page with the SAME rel_file belonging to ANOTHER scope (e.g. a remote server).
    let other_scope = crate::app::wiki_glue::WikiScopeKey::Remote {
        session_id: 9999,
        server_name: "other-srv".into(),
        wiki_dir: PathBuf::from("/srv/wiki"),
    };
    app.wiki_win
        .as_mut()
        .unwrap()
        .pin_page(crate::wiki::WikiEntry {
            folder: canon.clone(),
            rel_file: rel.clone(),
        });
    app.wiki.pinned_scope = Some(crate::app::wiki_glue::PinnedScope::new_for_test(
        other_scope,
        "other-srv".into(),
    ));

    // Now delete the LOCAL page with the same rel_file via TOC tab.
    let entry = crate::wiki::WikiEntry {
        folder: canon,
        rel_file: rel,
    };
    app.start_wiki_delete_entry(entry);
    tick_until(&mut app, "local delete dialog opens", |a| {
        a.dialog.is_some()
    });
    app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
    std::thread::sleep(Duration::from_millis(crate::dialog::SETTLE_MS + 30));
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    tick_until(&mut app, "local delete finishes", |a| !a.has_wiki_writes());

    // The pinned page from `other-srv` must STILL be pinned!
    assert!(
        app.wiki_win.as_ref().unwrap().pinned.is_some(),
        "deleting local page must NOT unpin another server's page with the same rel_file"
    );
}

#[test]
fn review_12_leader_wiki_menu_has_open_action_and_dims_e_on_no_page() {
    let tmp = TempDir::new().unwrap();
    let folder = tmp.path().join("empty_folder");
    let wiki_dir = tmp.path().join("wiki");
    let draft_dir = tmp.path().join("drafts");
    fs::create_dir_all(&folder).unwrap();
    fs::create_dir_all(&wiki_dir).unwrap();
    fs::create_dir_all(&draft_dir).unwrap();

    let app = setup_local_wiki_app(&folder, &wiki_dir, &draft_dir, Arc::new(FakeTrash::new()));
    let leader = crate::leader::Leader::default();
    let menu = leader.menu_for(Context::Wiki).expect("wiki leader menu");
    let has_open = menu.items.iter().any(|i| {
        matches!(
            i.node,
            crate::leader::Node::Cmd(crate::leader::Cmd::Action(Action::Enter))
        )
    });
    assert!(
        has_open,
        "wiki leader menu must include an Open (Enter) entry"
    );

    let why_e = app.wiki_why_not(crate::leader::Cmd::Key(4));
    assert!(
        why_e.is_some(),
        "e must be dimmed on NoPage with a hint to press a"
    );
}

/// A folder and its wiki with one other page; `a` was pressed for the folder
/// and the editor will write a page. The scanner that is put in gives what it
/// saw at once, but only when the gate opens, the first time it is asked.
fn new_page_beside_a_slow_scan(tmp: &TempDir, gate: &Arc<Mutex<()>>) -> (App, Arc<AtomicUsize>) {
    let folder = tmp.path().join("cur");
    let other = tmp.path().join("other");
    let wiki_dir = tmp.path().join("wiki");
    let draft_dir = tmp.path().join("drafts");
    for dir in [&folder, &other, &draft_dir] {
        fs::create_dir_all(dir).unwrap();
    }
    write_local_page(&wiki_dir, &other, "# Other\n");
    let mut app = setup_local_wiki_app(&folder, &wiki_dir, &draft_dir, Arc::new(FakeTrash::new()));
    app.editor_runner = Arc::new(|argv| {
        fs::write(PathBuf::from(argv.last().unwrap()), "# New Cur\n").unwrap();
        Ok(())
    });
    app.handle_key(key_char('a'));
    tick_until(&mut app, "add prepares", App::has_pending_edit);
    let asked = Arc::new(AtomicUsize::new(0));
    let (gate, count) = (Arc::clone(gate), Arc::clone(&asked));
    app.wiki.local_scanner = Arc::new(move |dir| {
        let seen = crate::wiki_io::scan_local(dir);
        if count.fetch_add(1, Ordering::SeqCst) == 0 {
            drop(gate.lock().unwrap());
        }
        seen
    });
    (app, asked)
}

fn pages_listed(app: &App) -> Option<usize> {
    let (scope, _) = app.panel_wiki_scope(0).unwrap();
    match app.wiki.scopes.get(&scope) {
        Some(crate::app::wiki_glue::ScopeState::Ready { index, .. }) => Some(index.len()),
        _ => None,
    }
}

#[test]
fn a_scan_older_than_a_save_does_not_take_the_page_out_again() {
    let tmp = TempDir::new().unwrap();
    let gate = Arc::new(Mutex::new(()));
    let shut = gate.lock().unwrap();
    let (mut app, asked) = new_page_beside_a_slow_scan(&tmp, &gate);
    let (scope, sess) = app.panel_wiki_scope(0).unwrap();
    app.start_wiki_scan(scope, sess);
    tick_until(&mut app, "scan begins", |_| {
        asked.load(Ordering::SeqCst) == 1
    });
    app.run_edit(|f| Ok(f()));
    tick_until(&mut app, "saved", |a| !a.has_wiki_writes());
    assert_eq!(pages_listed(&app), Some(2));
    drop(shut);
    tick_until(&mut app, "looked again", |a| {
        assert_eq!(pages_listed(a), Some(2), "the page is always there");
        asked.load(Ordering::SeqCst) == 2
    });
    settle_wiki(&mut app);
    assert_eq!(pages_listed(&app), Some(2));
    assert_eq!(asked.load(Ordering::SeqCst), 2, "once is enough");
}

#[test]
fn a_new_scan_is_asked_until_a_worker_is_free() {
    let tmp = TempDir::new().unwrap();
    let gate = Arc::new(Mutex::new(()));
    let shut = gate.lock().unwrap();
    let (mut app, asked) = new_page_beside_a_slow_scan(&tmp, &gate);
    let (scope, sess) = app.panel_wiki_scope(0).unwrap();
    app.wiki.scopes.remove(&scope);
    app.start_wiki_scan(scope, sess);
    tick_until(&mut app, "scan begins", |_| {
        asked.load(Ordering::SeqCst) == 1
    });
    app.run_edit(|f| Ok(f()));
    tick_until(&mut app, "saved", |a| !a.has_wiki_writes());
    // the finished worker holds its place a little longer than its answer
    app.wiki.live_local_scanners.fetch_add(1, Ordering::SeqCst);
    drop(shut);
    tick_until(&mut app, "first answer", |a| pages_listed(a).is_some());
    app.tick();
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    app.wiki.live_local_scanners.fetch_sub(1, Ordering::SeqCst);
    tick_until(&mut app, "the page is listed", |a| {
        pages_listed(a) == Some(2)
    });
}

#[test]
fn a_save_that_fails_as_hdir_ends_names_its_draft() {
    let tmp = TempDir::new().unwrap();
    let folder = tmp.path().join("cur");
    let wiki_dir = tmp.path().join("wiki");
    let draft_dir = tmp.path().join("drafts");
    fs::create_dir_all(&folder).unwrap();
    fs::create_dir_all(&draft_dir).unwrap();
    let page = write_local_page(&wiki_dir, &folder, "# Page\n");
    let mut app = setup_local_wiki_app(&folder, &wiki_dir, &draft_dir, Arc::new(FakeTrash::new()));
    app.editor_runner = Arc::new(move |argv| {
        fs::write(PathBuf::from(argv.last().unwrap()), "# Mine\n").unwrap();
        fs::write(&page, "# Of somebody else\n").unwrap();
        Ok(())
    });
    app.handle_key(key_char('e'));
    tick_until(&mut app, "edit prepares", App::has_pending_edit);
    app.run_edit(|f| Ok(f()));
    // (the answer is there, and no tick has seen it)
    std::thread::sleep(Duration::from_millis(300));
    let mut notes = Vec::new();
    app.finish_wiki_writes_notes(&mut notes);
    let drafts = find_draft_files(&draft_dir);
    assert_eq!(drafts.len(), 1);
    let name = drafts[0]
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(notes.iter().any(|n| n.contains(&name)), "{notes:?}");
}
