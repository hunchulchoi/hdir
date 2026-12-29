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

    // Bare Enter must cancel (Cancel is selected by default!).
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.dialog.is_none(), "bare Enter must cancel");
    assert!(page_path.exists(), "cancelled delete must keep page");
    assert!(trash.trashed.lock().unwrap().is_empty());

    // Press `d` again, move selection to confirm (Left), verify settle time ignores
    // immediate Enter, then wait past settle time and press Enter.
    app.handle_key(key_char('d'));
    tick_until(&mut app, "delete dialog opens again", |a| {
        a.dialog.is_some()
    });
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
    use crate::wiki_io::wiki_heir_for;
    // Root (euid 0) inside a non-root user's folder (uid 501, gid 20): inherits user.
    assert_eq!(wiki_heir_for(0, 501, 20), Some((501, 20)));
    // Root inside a root-owned folder (/tmp, uid 0): stays root (None).
    assert_eq!(wiki_heir_for(0, 0, 0), None);
    // Normal user (euid 501) inside any folder: never attempts chown (None).
    assert_eq!(wiki_heir_for(501, 501, 20), None);
    assert_eq!(wiki_heir_for(501, 502, 20), None);
}
