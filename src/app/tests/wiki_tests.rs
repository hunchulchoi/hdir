//! HDIR-496: app, UI, and config tests for the shared server/folder wiki
//! (TOC scan, path-bar `[W]`/`[w]` marks, info-column priority rules, disable
//! settings, and stale-session isolation). Uses tempdirs and fake SSH sessions
//! only; never touches `/var/lib`, `/etc`, or the user's real config folder.

use super::*;
use crate::config::LocalWikiDir;
use crate::remote::{RemoteOs, ScpMode, SshTarget};
use crate::servers::ServerConfig;
use crate::session::{Cmd, CmdOutput, RemoteSession};
use crate::vfs::Location;
use crate::wiki::folder_to_rel;
use std::ffi::OsString;

struct GatedRemote {
    calls: Mutex<Vec<String>>,
    read_gate: Option<Arc<Mutex<()>>>,
    toc: Vec<u8>,
    pages: std::collections::HashMap<String, Vec<u8>>,
}

impl Cmd for GatedRemote {
    fn run(&self, argv: &[OsString]) -> CmdOutput {
        let cmd = argv
            .last()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.calls.lock().unwrap().push(cmd.clone());
        if cmd.contains("-print0") {
            return CmdOutput {
                code: Some(0),
                stdout: self.toc.clone(),
                stderr: Vec::new(),
            };
        }
        if cmd.contains("head -c") {
            if let Some(g) = &self.read_gate {
                let _lock = g.lock().unwrap();
            }
            for (rel, body) in &self.pages {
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

    fn run_interactive(&self, argv: &[OsString]) -> CmdOutput {
        self.run(argv)
    }
}

fn make_remote_session(name: &str, host: &str, cmd: Arc<GatedRemote>) -> Arc<RemoteSession> {
    Arc::new(RemoteSession::new(
        name.into(),
        SshTarget {
            host: host.into(),
            port: None,
            control_path: PathBuf::new(),
        },
        RemoteOs::Linux,
        ScpMode::Legacy,
        cmd,
    ))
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
            // One more tick in case a scan just finished and needs to kick off a read.
            let _ = app.tick();
            let still_busy = app.wiki.live_local_scanners.load(Ordering::Acquire) > 0
                || app.wiki.live_remote_scanners.load(Ordering::Acquire) > 0
                || app.wiki.live_local_readers.load(Ordering::Acquire) > 0
                || app.wiki.live_remote_readers.load(Ordering::Acquire) > 0
                || !app.wiki.in_flight.is_empty();
            if !still_busy {
                break;
            }
        }
        assert!(Instant::now() < deadline, "wiki workers did not settle");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn settle_preview(app: &mut App) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while app.preview.shown_for_wanted().is_none() {
        assert!(Instant::now() < deadline, "preview worker did not settle");
        let _ = app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn local_wiki_badges_and_third_column_respect_cursor_preview_priority() {
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let wiki_dir = root.join("wiki");
    let proj = root.join("proj");
    let sub = proj.join("sub");
    let other = root.join("other");
    fs::create_dir_all(&sub).unwrap();
    fs::create_dir_all(&other).unwrap();
    fs::write(proj.join("readme.txt"), "파일미리보기본문\n").unwrap();
    fs::write(sub.join("sub.txt"), "하위파일본문\n").unwrap();
    fs::write(other.join("other.txt"), "다른파일본문\n").unwrap();

    // Populate root `index.md` and `proj`'s exact wiki page in tempdir.
    fs::create_dir_all(&wiki_dir).unwrap();
    fs::write(wiki_dir.join("index.md"), "# 루트개요\n\n전체공통안내\n").unwrap();
    let proj_rel = folder_to_rel(&proj, cfg!(windows)).expect("valid temp proj path");
    let proj_md = wiki_dir.join(&proj_rel);
    fs::create_dir_all(proj_md.parent().unwrap()).unwrap();
    fs::write(&proj_md, "# 프로젝트런북\n\n배포주의사항\n").unwrap();

    let mut app = App::new(proj.clone(), other.clone());
    app.enable_wiki();
    app.settings.wiki = true;
    app.settings.wiki_dir = LocalWikiDir::Custom(wiki_dir);
    app.third_override = Some(true);
    settle(&mut app);
    settle_wiki(&mut app);

    // 1. In `proj` (exact match), cursor on `..` (empty preview):
    // Left panel has `[W]`, right panel (`other`, inherits `index.md`) has `[w]`.
    let rows = draw_app(&mut app, 200, 30);
    assert!(
        rows[1].contains("[W] "),
        "exact folder must show [W] in path bar: {:?}",
        rows[1]
    );
    assert!(
        rows[1].contains("[w] "),
        "other panel inheriting index.md must show [w] in path bar: {:?}",
        rows[1]
    );
    let joined = rows.join("\n").replace(' ', "");
    assert!(joined.contains("프로젝트런북") && joined.contains("배포주의사항"));

    // Move cursor onto `readme.txt` in `proj`: exact wiki stays on top AND
    // `readme.txt` preview is ALSO shown below it!
    let file_idx = app.panels[0]
        .entries
        .iter()
        .position(|e| e.name == "readme.txt")
        .unwrap();
    app.panels[0].cursor = file_idx;
    app.preview_refresh();
    settle_preview(&mut app);
    let rows = draw_app(&mut app, 200, 30);
    let col: String = rows
        .iter()
        .map(|r| {
            let chs: Vec<char> = r.chars().collect();
            chs[chs.len().saturating_sub(50)..]
                .iter()
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
        .replace(' ', "");
    assert!(
        col.contains("프로젝트런북"),
        "exact folder wiki must appear on top: {col}"
    );
    assert!(
        col.contains("파일미리보기본문"),
        "cursor file preview must stay visible below exact folder wiki: {col}"
    );

    // Repeated draw at the same width does NOT re-run `markdown::render`!
    let count_before = app.active_third_wiki().unwrap().doc.render_count();
    let _ = draw_app(&mut app, 200, 30);
    let count_after = app.active_third_wiki().unwrap().doc.render_count();
    assert_eq!(
        count_before, count_after,
        "wiki markdown must render at most once per width"
    );

    // 2. Enter `proj/sub` (inherits `proj` wiki, no exact page of its own):
    app.go_local_dir(0, sub.clone());
    settle(&mut app);
    settle_wiki(&mut app);

    // Cursor starts on `..` (preview is empty) -> inherited wiki body IS shown!
    assert_eq!(app.panels[0].current().map(|e| e.name.as_str()), Some(".."));
    let rows = draw_app(&mut app, 200, 30);
    assert!(
        rows[1].contains("[w] "),
        "subfolder must show inherited [w] mark: {:?}",
        rows[1]
    );
    let joined = rows.join("\n").replace(' ', "");
    assert!(
        joined.contains("위키(상위:") || joined.contains("Wiki(from"),
        "inherited wiki box should show ancestor header when preview is empty: {joined}"
    );
    assert!(joined.contains("배포주의사항"));

    // Move cursor onto `sub.txt` (file preview is NOT empty) -> inherited wiki
    // MUST NOT steal the info column from `sub.txt`'s preview!
    let sub_idx = app.panels[0]
        .entries
        .iter()
        .position(|e| e.name == "sub.txt")
        .unwrap();
    app.panels[0].cursor = sub_idx;
    app.preview_refresh();
    settle_preview(&mut app);
    let rows = draw_app(&mut app, 200, 30);
    assert!(
        rows[1].contains("[w] "),
        "[w] badge remains on path bar when file preview takes priority"
    );
    let joined = rows.join("\n").replace(' ', "");
    assert!(
        joined.contains("하위파일본문"),
        "cursor file preview must be shown: {joined}"
    );
    assert!(
        !joined.contains("배포주의사항"),
        "inherited wiki body must not steal space from cursor file preview: {joined}"
    );

    // Dev mode also shows `[W]` / `[w]` on the panel border title!
    app.mode = crate::config::Mode::Dev;
    let dev_rows = draw_app(&mut app, 120, 24);
    let dev_all = dev_rows.join("\n");
    assert!(
        dev_all.contains("[w] "),
        "Dev mode panel title should also carry wiki mark: {dev_all}"
    );
}

#[test]
fn remote_wiki_zero_commands_on_undocumented_cd_and_isolates_late_replies() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf(), tmp.path().to_path_buf());
    app.enable_wiki();
    app.third_override = Some(true);

    let gate = Arc::new(Mutex::new(()));
    let mut pages_a = std::collections::HashMap::new();
    pages_a.insert(
        "pages/srv/app.md".into(),
        b"# ServerA Secret Wiki\n\nOnly on A\n".to_vec(),
    );
    let cmd_a = Arc::new(GatedRemote {
        calls: Mutex::new(Vec::new()),
        read_gate: Some(Arc::clone(&gate)),
        toc: b"./pages/srv/app.md\0".to_vec(),
        pages: pages_a,
    });
    let sess_a = make_remote_session("prod-a", "ops@192.0.2.11", Arc::clone(&cmd_a));

    let cmd_b = Arc::new(GatedRemote {
        calls: Mutex::new(Vec::new()),
        read_gate: None,
        toc: Vec::new(), // Server B has no wiki pages
        pages: std::collections::HashMap::new(),
    });
    let sess_b = make_remote_session("prod-b", "ops@192.0.2.12", Arc::clone(&cmd_b));

    // Mount `prod-a` at `/var/log` (undocumented) on panel 0.
    app.panels[0].location = Location::Remote(Arc::clone(&sess_a));
    app.panels[0].cwd = PathBuf::from("/var/log");
    settle_wiki(&mut app);
    assert_eq!(
        cmd_a.calls.lock().unwrap().len(),
        1,
        "exactly 1 TOC scan on connect"
    );

    // Navigate across undocumented folders on `prod-a` -> 0 extra SSH commands!
    for dir in ["/tmp", "/etc", "/opt/bin"] {
        app.panels[0].cwd = PathBuf::from(dir);
        let _ = app.tick();
    }
    assert_eq!(
        cmd_a.calls.lock().unwrap().len(),
        1,
        "undocumented folder navigation must issue 0 SSH commands"
    );

    // Now hold `prod-a`'s page reader and enter `/srv/app` on `prod-a`.
    let held = gate.lock().unwrap();
    app.panels[0].cwd = PathBuf::from("/srv/app");
    let _ = app.tick();

    // UI drawing does not block while the worker is held!
    let rows_while_loading = draw_app(&mut app, 200, 30);
    assert!(
        rows_while_loading[1].contains("[W] "),
        "TOC badge [W] shows immediately even before page body finishes reading"
    );

    // Before `prod-a` answers, switch panel 0 to `prod-b` at the SAME path `/srv/app`!
    app.panels[0].location = Location::Remote(Arc::clone(&sess_b));
    app.panels[0].cwd = PathBuf::from("/srv/app");
    drop(held);
    std::thread::sleep(Duration::from_millis(30));
    settle_wiki(&mut app);

    let rows_b = draw_app(&mut app, 200, 30);
    assert!(
        !rows_b[1].contains("[W] "),
        "prod-b has no wiki; stale reply from prod-a must not attach: {:?}",
        rows_b[1]
    );
    assert!(
        !rows_b.join("\n").contains("ServerA"),
        "prod-a wiki body must never appear on prod-b"
    );
}

#[test]
fn wiki_can_be_disabled_globally_or_per_server() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_dir = tmp.path().join("cfg");
    fs::create_dir_all(&cfg_dir).unwrap();

    // 1. Config parsing: `wiki = false`, `wiki_dir = ""`, relative path warning.
    fs::write(
        crate::config::config_file(&cfg_dir),
        "wiki = false\nwiki_dir = \"\"\n",
    )
    .unwrap();
    let s = crate::config::load_settings(Some(&cfg_dir));
    assert!(!s.wiki);
    assert_eq!(s.wiki_dir, LocalWikiDir::Disabled);
    assert!(s.warnings.is_empty(), "{:?}", s.warnings);

    fs::write(
        crate::config::config_file(&cfg_dir),
        "wiki_dir = \"relative/wiki\"\n[[servers]]\nhost = \"bad\"\nwiki_dir = \"rel/path\"\n",
    )
    .unwrap();
    let s_warn = crate::config::load_settings(Some(&cfg_dir));
    assert!(!s_warn.warnings.is_empty(), "relative wiki_dir must warn");
    let (_, srv_warns) = crate::servers::merge(&[], &s_warn.config.servers);
    assert!(!srv_warns.is_empty(), "relative server wiki_dir must warn");

    // 2. Per-server empty `wiki_dir = ""` disables SSH scan on that server only.
    let cmd_off = Arc::new(GatedRemote {
        calls: Mutex::new(Vec::new()),
        read_gate: None,
        toc: b"./index.md\0".to_vec(),
        pages: std::collections::HashMap::new(),
    });
    let cmd_custom = Arc::new(GatedRemote {
        calls: Mutex::new(Vec::new()),
        read_gate: None,
        toc: b"./index.md\0".to_vec(),
        pages: std::collections::HashMap::new(),
    });
    let sess_off = make_remote_session("quiet", "ops@192.0.2.31", Arc::clone(&cmd_off));
    let sess_custom = make_remote_session("team", "ops@192.0.2.32", Arc::clone(&cmd_custom));

    let mut app = App::new(tmp.path().to_path_buf(), tmp.path().to_path_buf());
    app.enable_wiki();
    app.settings.config.servers = vec![
        ServerConfig {
            name: Some("quiet".into()),
            host: Some("ops@192.0.2.31".into()),
            wiki_dir: Some(String::new()),
            ..Default::default()
        },
        ServerConfig {
            match_glob: Some("team*".into()),
            wiki_dir: Some("/srv/team-wiki".into()),
            ..Default::default()
        },
    ];
    app.panels[0].location = Location::Remote(sess_off);
    app.panels[1].location = Location::Remote(sess_custom);
    settle_wiki(&mut app);

    assert_eq!(
        cmd_off.calls.lock().unwrap().len(),
        0,
        "wiki_dir = \"\" must disable remote TOC scan completely"
    );
    let custom_calls = cmd_custom.calls.lock().unwrap();
    assert_eq!(custom_calls.len(), 1);
    assert!(
        custom_calls[0].contains("/srv/team-wiki"),
        "match glob wiki_dir must be used: {}",
        custom_calls[0]
    );
}

#[test]
fn wiki_dir_config_resolving_turns_off_on_invalid_or_relative_and_handles_tilde_and_match() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_dir = tmp.path().join("cfg");
    fs::create_dir_all(&cfg_dir).unwrap();

    // 1. Relative local `wiki_dir` warns AND disables local wiki (never falls back to default).
    fs::write(
        crate::config::config_file(&cfg_dir),
        "wiki_dir = \"relative/path\"\n",
    )
    .unwrap();
    let s = crate::config::load_settings(Some(&cfg_dir));
    assert_eq!(s.wiki_dir, LocalWikiDir::Disabled);
    assert!(!s.warnings.is_empty());

    // 2. Control characters in local `wiki_dir` warn AND disable.
    fs::write(
        crate::config::config_file(&cfg_dir),
        "wiki_dir = \"/tmp/bad\\u0007wiki\"\n",
    )
    .unwrap();
    let s = crate::config::load_settings(Some(&cfg_dir));
    assert_eq!(s.wiki_dir, LocalWikiDir::Disabled);
    assert!(!s.warnings.is_empty());

    // 3. Empty string `""` disables cleanly with NO warning.
    fs::write(crate::config::config_file(&cfg_dir), "wiki_dir = \"\"\n").unwrap();
    let s = crate::config::load_settings(Some(&cfg_dir));
    assert_eq!(s.wiki_dir, LocalWikiDir::Disabled);
    assert!(s.warnings.is_empty(), "{:?}", s.warnings);

    // 4. `~` and `~/...` expand to home dir when home is known.
    if let Some(home) = dirs::home_dir() {
        fs::write(
            crate::config::config_file(&cfg_dir),
            "wiki_dir = \"~/my-wiki\"\n",
        )
        .unwrap();
        let s = crate::config::load_settings(Some(&cfg_dir));
        assert_eq!(s.wiki_dir, LocalWikiDir::Custom(home.join("my-wiki")));
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
    }

    // 5. Server `wiki_dir_for`: invalid/relative on exact or `match` disables
    // (returns `None`), never falls back to `/var/lib/hdir/wiki`!
    let cfgs = vec![
        ServerConfig {
            name: Some("bad-exact".into()),
            host: Some("ops@192.0.2.41".into()),
            wiki_dir: Some("relative/wiki".into()),
            ..Default::default()
        },
        ServerConfig {
            match_glob: Some("bad-match-*".into()),
            wiki_dir: Some("rel/match".into()),
            ..Default::default()
        },
        ServerConfig {
            match_glob: Some("tilde-*".into()),
            wiki_dir: Some("~/team-wiki".into()),
            ..Default::default()
        },
    ];
    assert_eq!(
        crate::servers::wiki_dir_for("bad-exact", "ops@192.0.2.41", None, &cfgs, &[]),
        None
    );
    assert_eq!(
        crate::servers::wiki_dir_for("bad-match-1", "ops@192.0.2.42", None, &cfgs, &[]),
        None
    );
    assert_eq!(
        crate::servers::wiki_dir_for("tilde-1", "ops@192.0.2.43", None, &cfgs, &[]),
        Some(PathBuf::from("~/team-wiki"))
    );
    assert_eq!(
        crate::servers::wiki_dir_for("other", "ops@192.0.2.44", None, &cfgs, &[]),
        Some(PathBuf::from(crate::servers::DEFAULT_REMOTE_WIKI_DIR))
    );
}

#[test]
fn hanging_remote_read_cancels_when_panel_moves_and_uses_short_timeout() {
    struct CancellableTimeoutCmd {
        limits: Mutex<Vec<Duration>>,
        hang_rel: String,
        hang_entered: Arc<std::sync::atomic::AtomicBool>,
        cancelled_seen: Arc<std::sync::atomic::AtomicBool>,
        toc: Vec<u8>,
        pages: std::collections::HashMap<String, Vec<u8>>,
    }

    impl Cmd for CancellableTimeoutCmd {
        fn run(&self, _argv: &[OsString]) -> CmdOutput {
            CmdOutput::default()
        }
        fn run_interactive(&self, argv: &[OsString]) -> CmdOutput {
            self.run(argv)
        }
        fn run_cancellable_within(
            &self,
            argv: &[OsString],
            limit: Duration,
            cancel: &std::sync::atomic::AtomicBool,
        ) -> CmdOutput {
            self.limits.lock().unwrap().push(limit);
            let cmd = argv
                .last()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            if cmd.contains("-print0") {
                return CmdOutput {
                    code: Some(0),
                    stdout: self.toc.clone(),
                    stderr: Vec::new(),
                };
            }
            if cmd.contains(&self.hang_rel) {
                self.hang_entered.store(true, Ordering::SeqCst);
                let deadline = Instant::now() + Duration::from_secs(5);
                while !cancel.load(Ordering::Relaxed) && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(5));
                }
                if cancel.load(Ordering::Relaxed) {
                    self.cancelled_seen.store(true, Ordering::SeqCst);
                }
                return CmdOutput {
                    code: None,
                    stdout: Vec::new(),
                    stderr: b"Cancelled".to_vec(),
                };
            }
            for (rel, body) in &self.pages {
                if cmd.contains(rel) {
                    return CmdOutput {
                        code: Some(0),
                        stdout: body.clone(),
                        stderr: Vec::new(),
                    };
                }
            }
            CmdOutput {
                code: Some(23),
                stdout: Vec::new(),
                stderr: Vec::new(),
            }
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let mut pages = std::collections::HashMap::new();
    pages.insert("pages/srv/fast.md".into(), b"# Fast Page\n".to_vec());
    let hang_entered = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cancelled_seen = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cmd = Arc::new(CancellableTimeoutCmd {
        limits: Mutex::new(Vec::new()),
        hang_rel: "pages/srv/hang.md".into(),
        hang_entered: Arc::clone(&hang_entered),
        cancelled_seen: Arc::clone(&cancelled_seen),
        toc: b"./pages/srv/hang.md\0./pages/srv/fast.md\0".to_vec(),
        pages,
    });
    let sess = Arc::new(RemoteSession::new(
        "prod".into(),
        SshTarget {
            host: "ops@192.0.2.50".into(),
            port: None,
            control_path: PathBuf::new(),
        },
        RemoteOs::Linux,
        ScpMode::Legacy,
        Arc::clone(&cmd) as Arc<dyn Cmd>,
    ));

    let mut app = App::new(tmp.path().to_path_buf(), tmp.path().to_path_buf());
    app.enable_wiki();
    app.panels[0].location = Location::Remote(sess);
    app.panels[0].cwd = PathBuf::from("/srv/hang");

    // Wait for TOC scan to complete and `/srv/hang` read worker to enter.
    let deadline = Instant::now() + Duration::from_secs(10);
    while !hang_entered.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline, "hang read never started");
        let _ = app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }

    // Move to `/srv/fast`: the hanging read is immediately cancelled and freed,
    // and `/srv/fast` loads cleanly!
    app.panels[0].cwd = PathBuf::from("/srv/fast");
    settle_wiki(&mut app);
    let cancel_deadline = Instant::now() + Duration::from_secs(5);
    while !cancelled_seen.load(Ordering::SeqCst) {
        assert!(
            Instant::now() < cancel_deadline,
            "leaving /srv/hang must cancel its in-flight read"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        app.active_third_wiki()
            .and_then(|w| w.doc.title.clone())
            .as_deref(),
        Some("Fast Page")
    );
    let limits = cmd.limits.lock().unwrap();
    assert!(!limits.is_empty());
    assert!(
        limits.iter().all(|&l| l <= crate::session::CMD_TIMEOUT),
        "remote wiki commands must use a short timeout <= CMD_TIMEOUT: {limits:?}"
    );
}

#[test]
fn local_scan_completing_while_in_trash_does_not_stick_on_scanning() {
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let wiki_dir = root.join("wiki");
    let proj = root.join("proj");
    fs::create_dir_all(&proj).unwrap();
    let rel = folder_to_rel(&proj, cfg!(windows)).unwrap();
    fs::create_dir_all(wiki_dir.join(rel.parent().unwrap())).unwrap();
    fs::write(wiki_dir.join(&rel), "# Recovered\n").unwrap();

    let gate = Arc::new(Mutex::new(()));
    let gate_worker = Arc::clone(&gate);

    let mut app = App::new(proj.clone(), proj.clone());
    app.enable_wiki();
    app.settings.wiki_dir = LocalWikiDir::Custom(wiki_dir);
    app.wiki.local_scanner = Arc::new(move |dir| {
        let _lock = gate_worker.lock().unwrap();
        crate::wiki_io::scan_local(dir)
    });

    // Hold local TOC scan, start it via tick, then switch BOTH panels to Trash
    // so no panel currently shows the Local scope when the scan finishes!
    let held = gate.lock().unwrap();
    let _ = app.tick();
    assert!(
        app.wiki
            .scopes
            .values()
            .any(|s| matches!(s, crate::app::wiki_glue::ScopeState::Scanning { .. }))
    );
    app.trash_views[0] = Some(crate::trash::TrashView::new(proj.clone()));
    app.trash_views[1] = Some(crate::trash::TrashView::new(proj.clone()));
    drop(held);

    let deadline = Instant::now() + Duration::from_secs(10);
    while app
        .wiki
        .scopes
        .values()
        .any(|s| matches!(s, crate::app::wiki_glue::ScopeState::Scanning { .. }))
    {
        assert!(
            Instant::now() < deadline,
            "local scan must not stay stuck in Scanning when panels are in Trash"
        );
        let _ = app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }

    // Leave Trash: the finished Local TOC is ready immediately!
    app.trash_views[0] = None;
    settle_wiki(&mut app);
    assert_eq!(
        app.active_third_wiki()
            .and_then(|w| w.doc.title.clone())
            .as_deref(),
        Some("Recovered")
    );
}

#[test]
fn partial_index_notice_refresh_ttl_ctrl_r_and_failed_read_retry() {
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let wiki_dir = root.join("wiki");
    let proj = root.join("proj");
    let other = root.join("other");
    fs::create_dir_all(&proj).unwrap();
    fs::create_dir_all(&other).unwrap();
    let rel = folder_to_rel(&proj, cfg!(windows)).unwrap();
    fs::create_dir_all(wiki_dir.join(rel.parent().unwrap())).unwrap();
    fs::write(wiki_dir.join(&rel), "# FirstVersion\n").unwrap();

    // Deterministic monotonic clock for TTL testing.
    static WIKI_ORIGIN: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    thread_local! {
        static WIKI_SECS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }
    let _ = WIKI_ORIGIN.get_or_init(Instant::now);
    WIKI_SECS.with(|c| c.set(0));

    let fail_once = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let fail_worker = Arc::clone(&fail_once);

    let mut app = App::new(proj.clone(), other.clone());
    app.enable_wiki();
    app.mono = || *WIKI_ORIGIN.get().unwrap() + Duration::from_secs(WIKI_SECS.with(|c| c.get()));
    app.settings.wiki_dir = LocalWikiDir::Custom(wiki_dir.clone());
    app.third_override = Some(true);
    // Simulate a partial TOC (`truncated = true`) and a transient first read failure.
    app.wiki.local_scanner = Arc::new(|dir| match crate::wiki_io::scan_local(dir) {
        crate::wiki_io::ScanOutcome::Ready(mut idx) => {
            idx.truncated = true;
            crate::wiki_io::ScanOutcome::Ready(idx)
        }
        other => other,
    });
    app.wiki.local_reader = Arc::new(move |dir, rel_f| {
        if fail_worker.swap(false, Ordering::SeqCst) {
            return crate::wiki_io::ReadOutcome::Error("temporary I/O error".into());
        }
        crate::wiki_io::read_local(dir, rel_f)
    });

    // 1. First read fails -> NOT cached permanently; moving out and back retries and succeeds!
    let deadline = Instant::now() + Duration::from_secs(10);
    while fail_once.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline, "first failing read never ran");
        let _ = app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    let _ = app.tick();
    assert!(app.active_third_wiki().is_none());

    app.go_local_dir(0, other.clone());
    settle(&mut app);
    let _ = app.tick();
    WIKI_SECS.with(|c| c.set(c.get() + 11));
    app.go_local_dir(0, proj.clone());
    settle(&mut app);
    settle_wiki(&mut app);
    assert_eq!(
        app.active_third_wiki()
            .and_then(|w| w.doc.title.clone())
            .as_deref(),
        Some("FirstVersion")
    );

    // 2. Partial/truncated index notice is shown on the wiki box!
    let rows = draw_app(&mut app, 200, 30);
    let joined = rows.join("\n").replace(' ', "");
    assert!(
        joined.contains("목차일부만읽음") || joined.contains("someoftheindex"),
        "truncated index must show partial notice on wiki box: {joined}"
    );

    // 3. Edit the page on disk, advance clock past DOC_TTL (60s), re-enter `proj`:
    // old copy stays visible until new copy finishes, then updates to SecondVersion!
    fs::write(wiki_dir.join(&rel), "# SecondVersion\n").unwrap();
    app.go_local_dir(0, other.clone());
    settle(&mut app);
    let _ = app.tick();
    WIKI_SECS.with(|c| c.set(c.get() + 70));
    app.go_local_dir(0, proj.clone());
    settle(&mut app);
    let deadline = Instant::now() + Duration::from_secs(10);
    while app
        .active_third_wiki()
        .and_then(|w| w.doc.title.clone())
        .as_deref()
        != Some("SecondVersion")
    {
        assert!(
            Instant::now() < deadline,
            "stale page was not re-read after DOC_TTL"
        );
        let _ = app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }

    // 4. Add a brand-new wiki page for `other`, press Ctrl+R (`Action::Reload`) in `other`:
    // TOC refreshes and picks up the newly added page immediately!
    let other_rel = folder_to_rel(&other, cfg!(windows)).unwrap();
    fs::create_dir_all(wiki_dir.join(other_rel.parent().unwrap())).unwrap();
    fs::write(wiki_dir.join(&other_rel), "# BrandNewOther\n").unwrap();
    app.go_local_dir(0, other.clone());
    settle(&mut app);
    app.panel_action(crate::keymap::Action::Reload);
    let deadline = Instant::now() + Duration::from_secs(10);
    while app
        .active_third_wiki()
        .and_then(|w| w.doc.title.clone())
        .as_deref()
        != Some("BrandNewOther")
    {
        assert!(Instant::now() < deadline, "Ctrl+R did not refresh wiki TOC");
        let _ = app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn narrow_width_one_panel_and_commands_only_with_inherited_page() {
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let wiki_dir = root.join("wiki");
    let proj = root.join("proj");
    let sub = proj.join("sub");
    fs::create_dir_all(&sub).unwrap();
    fs::write(sub.join("a.txt"), "file body\n").unwrap();
    let proj_rel = folder_to_rel(&proj, cfg!(windows)).unwrap();
    fs::create_dir_all(wiki_dir.join(proj_rel.parent().unwrap())).unwrap();
    fs::write(wiki_dir.join(&proj_rel), "# InheritedGuide\n\n상속본문\n").unwrap();

    let mut app = App::new(sub.clone(), sub.clone());
    app.enable_wiki();
    app.settings.wiki_dir = LocalWikiDir::Custom(wiki_dir);
    settle(&mut app);
    settle_wiki(&mut app);

    // 1. Narrow width (80 cols, no 3rd column): `[w]` badge still appears in path bar!
    let narrow = draw_app(&mut app, 80, 24);
    assert!(
        narrow[1].contains("[w] "),
        "narrow screen must keep [w] badge: {:?}",
        narrow[1]
    );

    // 2. Single-panel mode (`panel_count = One`): `[w]` badge still appears!
    app.panel_count = crate::panels_layout::Override::One;
    let one = draw_app(&mut app, 100, 24);
    assert!(
        one[1].contains("[w] "),
        "single-panel mode must keep [w] badge: {:?}",
        one[1]
    );
    app.panel_count = crate::panels_layout::Override::Auto;

    // 3. `commands_only` (Quick View open) + inherited page at 200 cols:
    // preview is in the other half, so the 3rd column shows inherited wiki above commands!
    app.third_override = Some(true);
    app.quick_view = true;
    let quick_rows = draw_app(&mut app, 200, 30);
    let col: String = quick_rows
        .iter()
        .map(|r| {
            let chs: Vec<char> = r.chars().collect();
            chs[chs.len().saturating_sub(50)..]
                .iter()
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
        .replace(' ', "");
    assert!(
        col.contains("InheritedGuide") && col.contains("상속본문"),
        "commands_only (Quick View) should show inherited wiki in 3rd column: {col}"
    );
}

#[test]
fn failed_toc_refresh_keeps_good_index_and_shows_partial_note() {
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let wiki_dir = root.join("wiki");
    let proj = root.join("proj");
    fs::create_dir_all(&proj).unwrap();
    let rel = folder_to_rel(&proj, cfg!(windows)).unwrap();
    fs::create_dir_all(wiki_dir.join(rel.parent().unwrap())).unwrap();
    fs::write(wiki_dir.join(&rel), "# KeepMe\n\nStill visible.\n").unwrap();

    static ORIGIN1: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    thread_local! {
        static CLOCK1: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }
    let _ = ORIGIN1.get_or_init(Instant::now);
    CLOCK1.with(|c| c.set(0));

    let fail_scan = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let fail_worker = Arc::clone(&fail_scan);
    let cut_scan = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cut_worker = Arc::clone(&cut_scan);
    let scans = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let scans_worker = Arc::clone(&scans);

    let mut app = App::new(proj.clone(), proj.clone());
    app.enable_wiki();
    app.mono = || *ORIGIN1.get().unwrap() + Duration::from_secs(CLOCK1.with(|c| c.get()));
    app.settings.wiki_dir = LocalWikiDir::Custom(wiki_dir);
    app.wiki.local_scanner = Arc::new(move |dir| {
        scans_worker.fetch_add(1, Ordering::SeqCst);
        if cut_worker.load(Ordering::SeqCst) {
            let rule = crate::dircmp::NameRule::EXACT;
            let mut index = crate::wiki::WikiIndex::new(false, rule);
            index.late = true;
            return crate::wiki_io::ScanOutcome::Ready(index);
        }
        if fail_worker.load(Ordering::SeqCst) {
            return crate::wiki_io::ScanOutcome::Denied("timed out".into());
        }
        crate::wiki_io::scan_local(dir)
    });
    settle_wiki(&mut app);
    assert_eq!(
        app.panel_wiki_marks()[0],
        Some(crate::wiki::MatchKind::Exact)
    );
    assert_eq!(
        app.active_third_wiki()
            .and_then(|w| w.doc.title.clone())
            .as_deref(),
        Some("KeepMe")
    );
    assert!(app.active_third_wiki().unwrap().partial_note.is_none());

    // Advance past TOC_TTL (300s) and fail the refresh: badge & page MUST stay,
    // and partial_note indicates the refresh failure.
    fail_scan.store(true, Ordering::SeqCst);
    CLOCK1.with(|c| c.set(305));
    let deadline = Instant::now() + Duration::from_secs(10);
    while scans.load(Ordering::SeqCst) < 2 {
        assert!(Instant::now() < deadline, "refresh scan never ran");
        let _ = app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    settle_wiki(&mut app);
    assert_eq!(
        app.panel_wiki_marks()[0],
        Some(crate::wiki::MatchKind::Exact)
    );
    let third = app.active_third_wiki().expect("page must remain visible");
    assert_eq!(third.doc.title.as_deref(), Some("KeepMe"));
    let note = third
        .partial_note
        .as_deref()
        .expect("failed refresh must set status note");
    assert!(
        note.contains("다시 읽지 못함") || note.contains("could not be read again"),
        "failed refresh must use its own wording, got {note:?}"
    );

    // So does one that the time cut short with less than what is held.
    cut_scan.store(true, Ordering::SeqCst);
    CLOCK1.with(|c| c.set(610));
    let deadline = Instant::now() + Duration::from_secs(10);
    while scans.load(Ordering::SeqCst) < 3 {
        assert!(Instant::now() < deadline, "cut scan never ran");
        let _ = app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    settle_wiki(&mut app);
    let third = app.active_third_wiki().expect("page must remain visible");
    assert!(third.partial_note.is_some());

    // Next refresh succeeds -> partial_note clears!
    cut_scan.store(false, Ordering::SeqCst);
    fail_scan.store(false, Ordering::SeqCst);
    CLOCK1.with(|c| c.set(915));
    let deadline = Instant::now() + Duration::from_secs(10);
    while scans.load(Ordering::SeqCst) < 4 {
        assert!(Instant::now() < deadline, "recovery scan never ran");
        let _ = app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    settle_wiki(&mut app);
    assert!(app.active_third_wiki().unwrap().partial_note.is_none());
}

/// An index that the time cut short is shown where there is nothing better,
/// and the next one takes its place also with less in it.
#[test]
fn an_index_cut_short_is_shown_until_the_next_one() {
    thread_local! {
        static NOW: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }
    static BEGUN: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    BEGUN.get_or_init(Instant::now);
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let scans = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = Arc::clone(&scans);
    let mut app = App::new(root.clone(), root.clone());
    app.enable_wiki();
    app.mono = || *BEGUN.get().unwrap() + Duration::from_secs(NOW.with(|c| c.get()));
    app.settings.wiki_dir = LocalWikiDir::Custom(root.join("wiki"));
    app.wiki.local_scanner = Arc::new(move |_| {
        let step = counted.fetch_add(1, Ordering::SeqCst);
        let pages = ["index.md", "pages/C/a.md", "pages/C/b.md"];
        let pages = pages[..[2, 1, 3][step.min(2)]].iter().map(Into::into);
        let rule = crate::dircmp::NameRule::EXACT;
        let mut index = crate::wiki::WikiIndex::from_rel_files(pages, true, rule);
        index.late = true;
        crate::wiki_io::ScanOutcome::Ready(index)
    });
    for (step, pages) in [2, 1, 3].into_iter().enumerate() {
        NOW.with(|c| c.set(305 * step as u64));
        let deadline = Instant::now() + Duration::from_secs(30);
        while scans.load(Ordering::SeqCst) <= step {
            assert!(Instant::now() < deadline, "scan {step} never ran");
            let _ = app.tick();
            std::thread::sleep(Duration::from_millis(5));
        }
        settle_wiki(&mut app);
        let held: Vec<usize> = (app.wiki.scopes.values())
            .filter_map(|s| s.index().map(|i| i.len()))
            .collect();
        assert_eq!(held, [pages], "{step}");
    }
}

#[test]
fn hourly_command_counts_for_healthy_failed_missing_and_denied() {
    use std::sync::atomic::AtomicUsize;

    #[derive(Clone, Copy)]
    enum Mode {
        Healthy,
        FailedRead,
        MissingRead,
        DeniedScan,
    }

    fn simulate_hour(mode: Mode) -> (usize, usize) {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let wiki_dir = root.join("wiki");
        let proj = root.join("proj");
        fs::create_dir_all(&proj).unwrap();
        let rel = folder_to_rel(&proj, cfg!(windows)).unwrap();
        fs::create_dir_all(wiki_dir.join(rel.parent().unwrap())).unwrap();
        fs::write(wiki_dir.join(&rel), "# Hourly\n").unwrap();

        static ORIGIN_HR: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        thread_local! {
            static CLK: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
        }
        let _ = ORIGIN_HR.get_or_init(Instant::now);
        CLK.with(|c| c.set(0));

        let scan_count = Arc::new(AtomicUsize::new(0));
        let read_count = Arc::new(AtomicUsize::new(0));
        let sc = Arc::clone(&scan_count);
        let rc = Arc::clone(&read_count);

        let mut app = App::new(proj.clone(), proj.clone());
        app.enable_wiki();
        app.mono = || *ORIGIN_HR.get().unwrap() + Duration::from_secs(CLK.with(|c| c.get()));
        app.settings.wiki_dir = LocalWikiDir::Custom(wiki_dir);
        app.wiki.local_scanner = Arc::new(move |dir| {
            sc.fetch_add(1, Ordering::SeqCst);
            match mode {
                Mode::DeniedScan => crate::wiki_io::ScanOutcome::Denied("denied".into()),
                _ => crate::wiki_io::scan_local(dir),
            }
        });
        app.wiki.local_reader = Arc::new(move |dir, rel_f| {
            rc.fetch_add(1, Ordering::SeqCst);
            match mode {
                Mode::Healthy => crate::wiki_io::read_local(dir, rel_f),
                Mode::FailedRead => crate::wiki_io::ReadOutcome::Error("chmod 000".into()),
                Mode::MissingRead => crate::wiki_io::ReadOutcome::Missing,
                Mode::DeniedScan => crate::wiki_io::ReadOutcome::Missing,
            }
        });

        // Simulate 1 full hour: 0..3600s in 5s steps (open folder, no user action).
        for secs in (0..3600).step_by(5) {
            CLK.with(|c| c.set(secs));
            settle_wiki(&mut app);
        }
        (
            scan_count.load(Ordering::SeqCst),
            read_count.load(Ordering::SeqCst),
        )
    }

    let (healthy_scans, healthy_reads) = simulate_hour(Mode::Healthy);
    assert_eq!(healthy_scans, 12, "healthy folder: 12 TOC scans/hour");
    assert_eq!(
        healthy_reads, 1,
        "healthy folder staying open: 1 initial read, 0 re-reads"
    );

    let (failed_scans, failed_reads) = simulate_hour(Mode::FailedRead);
    assert_eq!(failed_scans, 12);
    // t=0 (#1, +10s), t=10 (#2, +60s), t=70 (#3, +300s), t=370..3370 (#4..#14) = 14 reads/hour!
    assert_eq!(
        failed_reads, 14,
        "failed read must back off 10s -> 60s -> 300s (14/hr, not 360/hr)"
    );

    let (missing_scans, missing_reads) = simulate_hour(Mode::MissingRead);
    assert_eq!(missing_scans, 12);
    assert_eq!(
        missing_reads, 14,
        "missing read must back off 10s -> 60s -> 300s (14/hr)"
    );

    let (denied_scans, denied_reads) = simulate_hour(Mode::DeniedScan);
    assert_eq!(denied_scans, 12);
    assert_eq!(denied_reads, 0, "denied scan must issue 0 page reads");
}

#[test]
fn folder_reentry_does_not_reset_backoff_under_60s_and_ctrl_r_30_presses_runs_once() {
    use std::sync::atomic::AtomicUsize;

    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let wiki_dir = root.join("wiki");
    let proj = root.join("proj");
    let other = root.join("other");
    fs::create_dir_all(&proj).unwrap();
    fs::create_dir_all(&other).unwrap();
    let rel = folder_to_rel(&proj, cfg!(windows)).unwrap();
    fs::create_dir_all(wiki_dir.join(rel.parent().unwrap())).unwrap();
    fs::write(wiki_dir.join(&rel), "# Doc\n").unwrap();

    static ORIGIN2: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    thread_local! {
        static CLK2: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }
    let _ = ORIGIN2.get_or_init(Instant::now);
    CLK2.with(|c| c.set(0));

    let scan_gate = Arc::new(Mutex::new(()));
    let read_gate = Arc::new(Mutex::new(()));
    let sg = Arc::clone(&scan_gate);
    let rg = Arc::clone(&read_gate);
    let scans = Arc::new(AtomicUsize::new(0));
    let reads = Arc::new(AtomicUsize::new(0));
    let sc = Arc::clone(&scans);
    let rc = Arc::clone(&reads);
    let fail_reads = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let fr = Arc::clone(&fail_reads);

    let mut app = App::new(proj.clone(), other.clone());
    app.enable_wiki();
    app.mono = || *ORIGIN2.get().unwrap() + Duration::from_secs(CLK2.with(|c| c.get()));
    app.settings.wiki_dir = LocalWikiDir::Custom(wiki_dir);
    app.wiki.local_scanner = Arc::new(move |dir| {
        let _g = sg.lock().unwrap();
        sc.fetch_add(1, Ordering::SeqCst);
        crate::wiki_io::scan_local(dir)
    });
    app.wiki.local_reader = Arc::new(move |dir, rel_f| {
        let _g = rg.lock().unwrap();
        rc.fetch_add(1, Ordering::SeqCst);
        if fr.load(Ordering::SeqCst) {
            crate::wiki_io::ReadOutcome::Error("chmod 000".into())
        } else {
            crate::wiki_io::read_local(dir, rel_f)
        }
    });

    // Fail 3 times so backoff reaches 300s (t=0, t=10, t=70).
    settle_wiki(&mut app);
    CLK2.with(|c| c.set(10));
    settle_wiki(&mut app);
    CLK2.with(|c| c.set(70));
    settle_wiki(&mut app);
    assert_eq!(reads.load(Ordering::SeqCst), 3);

    // Re-entering the folder after 20s (< 60s) must NOT retry!
    app.go_local_dir(0, other.clone());
    settle(&mut app);
    let _ = app.tick();
    CLK2.with(|c| c.set(90));
    app.go_local_dir(0, proj.clone());
    settle(&mut app);
    settle_wiki(&mut app);
    assert_eq!(
        reads.load(Ordering::SeqCst),
        3,
        "re-entering within 60s must not bypass backoff"
    );

    // Re-entering after >= 60s (t=135, elapsed=65s) retries once!
    app.go_local_dir(0, other.clone());
    settle(&mut app);
    let _ = app.tick();
    CLK2.with(|c| c.set(135));
    app.go_local_dir(0, proj.clone());
    settle(&mut app);
    settle_wiki(&mut app);
    assert_eq!(reads.load(Ordering::SeqCst), 4);

    // Now hold both scan & read gates and press Ctrl+R 30 times:
    // at most 1 scan and at most 1 read start!
    let prev_scans = scans.load(Ordering::SeqCst);
    let prev_reads = reads.load(Ordering::SeqCst);
    fail_reads.store(false, Ordering::SeqCst);
    let held_s = scan_gate.lock().unwrap();
    let held_r = read_gate.lock().unwrap();
    for _ in 0..30 {
        app.refresh_active_wiki();
        let _ = app.tick();
    }
    drop(held_s);
    drop(held_r);
    settle_wiki(&mut app);
    assert_eq!(
        scans.load(Ordering::SeqCst) - prev_scans,
        1,
        "30 Ctrl+R presses must start only 1 scan"
    );
    assert_eq!(
        reads.load(Ordering::SeqCst) - prev_reads,
        1,
        "30 Ctrl+R presses must start at most 1 read"
    );
}

#[test]
fn dead_local_drive_bounds_live_threads_and_stuck_first_scan_does_not_stack() {
    use std::sync::atomic::AtomicUsize;

    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let wiki_dir = root.join("wiki");
    let mut folders = Vec::new();
    for i in 0..50 {
        let f = root.join(format!("dir_{i:02}"));
        fs::create_dir_all(&f).unwrap();
        let rel = folder_to_rel(&f, cfg!(windows)).unwrap();
        fs::create_dir_all(wiki_dir.join(rel.parent().unwrap())).unwrap();
        fs::write(wiki_dir.join(&rel), format!("# Page {i}\n")).unwrap();
        folders.push(f);
    }

    // Part A: walking 50 folders while local_reader hangs must never spawn more
    // than MAX_DOC_READERS live threads!
    let reader_release = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let rr = Arc::clone(&reader_release);
    let spawned_readers = Arc::new(AtomicUsize::new(0));
    let sr = Arc::clone(&spawned_readers);

    let mut app = App::new(folders[0].clone(), folders[0].clone());
    app.enable_wiki();
    app.settings.wiki_dir = LocalWikiDir::Custom(wiki_dir.clone());
    app.wiki.local_reader = Arc::new(move |dir, rel_f| {
        sr.fetch_add(1, Ordering::SeqCst);
        let (lock, cv) = &*rr;
        let mut done = lock.lock().unwrap();
        while !*done {
            done = cv.wait(done).unwrap();
        }
        crate::wiki_io::read_local(dir, rel_f)
    });

    // Wait for TOC scan to complete first.
    let deadline = Instant::now() + Duration::from_secs(10);
    while app
        .wiki
        .scopes
        .values()
        .all(|s| !matches!(s, crate::app::wiki_glue::ScopeState::Ready { .. }))
    {
        assert!(Instant::now() < deadline, "TOC scan never finished");
        let _ = app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }

    for f in &folders {
        app.panels[0].cwd = f.clone();
        let _ = app.tick();
    }
    assert!(
        spawned_readers.load(Ordering::SeqCst) <= crate::app::wiki_glue::MAX_LOCAL_READERS,
        "dead drive must cap live local reader threads at MAX_LOCAL_READERS ({}), got {}",
        crate::app::wiki_glue::MAX_LOCAL_READERS,
        spawned_readers.load(Ordering::SeqCst)
    );
    {
        let (lock, cv) = &*reader_release;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
    // Wait for worker threads to drop their WorkerSlot cleanly.
    let deadline = Instant::now() + Duration::from_secs(10);
    while app.wiki.live_local_readers.load(Ordering::Acquire) > 0 {
        assert!(
            Instant::now() < deadline,
            "live_readers did not return to 0"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    // Part B: a stuck first local scan must NEVER start another one every 5 minutes!
    static ORIGIN3: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    thread_local! {
        static CLK3: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }
    let _ = ORIGIN3.get_or_init(Instant::now);
    CLK3.with(|c| c.set(0));
    let scan_release = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let sc_rel = Arc::clone(&scan_release);
    let spawned_scans = Arc::new(AtomicUsize::new(0));
    let ss = Arc::clone(&spawned_scans);

    let mut app2 = App::new(folders[0].clone(), folders[0].clone());
    app2.enable_wiki();
    app2.mono = || *ORIGIN3.get().unwrap() + Duration::from_secs(CLK3.with(|c| c.get()));
    app2.settings.wiki_dir = LocalWikiDir::Custom(wiki_dir);
    app2.wiki.local_scanner = Arc::new(move |dir| {
        ss.fetch_add(1, Ordering::SeqCst);
        let (lock, cv) = &*sc_rel;
        let mut done = lock.lock().unwrap();
        while !*done {
            done = cv.wait(done).unwrap();
        }
        crate::wiki_io::scan_local(dir)
    });

    for secs in (0..=3600).step_by(300) {
        CLK3.with(|c| c.set(secs));
        let _ = app2.tick();
        app2.refresh_active_wiki();
        // (a slot is taken before its thread runs: this does not wait for one)
        let live = app2.wiki.live_local_scanners.load(Ordering::Acquire);
        assert_eq!(live, 1, "the first scan hangs, at {secs} s");
    }
    {
        let (lock, cv) = &*scan_release;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while app2.wiki.live_local_scanners.load(Ordering::Acquire) > 0 {
        assert!(
            Instant::now() < deadline,
            "live_scanners did not return to 0"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    // counted once every thread has ended
    assert_eq!(
        spawned_scans.load(Ordering::SeqCst),
        1,
        "stuck first local scan must never stack additional scans"
    );
}

#[test]
fn late_read_answer_does_not_clear_newer_in_flight_read() {
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let wiki_dir = root.join("wiki");
    let proj = root.join("proj");
    let other = root.join("other");
    fs::create_dir_all(&proj).unwrap();
    fs::create_dir_all(&other).unwrap();
    let rel = folder_to_rel(&proj, cfg!(windows)).unwrap();
    fs::create_dir_all(wiki_dir.join(rel.parent().unwrap())).unwrap();
    fs::write(wiki_dir.join(&rel), "# Fresh\n").unwrap();

    // First read finishes and sends its message just before being cancelled,
    // then a second read starts for the same page while still held: draining
    // the first read's late message must NOT remove the second read's in_flight!
    let first_entered = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let fe = Arc::clone(&first_entered);
    // (held until no `tick()` runs any more: one that ran just after the read
    // began took its message at once, and nothing was late)
    let first_gate = Arc::new(Mutex::new(()));
    let fg = Arc::clone(&first_gate);
    let held_first = first_gate.lock().unwrap();
    let second_gate = Arc::new(Mutex::new(()));
    let sg = Arc::clone(&second_gate);
    let call_num = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let cn = Arc::clone(&call_num);

    let mut app = App::new(proj.clone(), other.clone());
    app.enable_wiki();
    app.settings.wiki_dir = LocalWikiDir::Custom(wiki_dir);
    app.wiki.local_reader = Arc::new(move |dir, rel_f| {
        let n = cn.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            fe.store(true, Ordering::SeqCst);
            let _g = fg.lock().unwrap();
            crate::wiki_io::ReadOutcome::Doc(Arc::new(crate::wiki::WikiDoc::parse(
                "# StaleFirst\n",
                false,
            )))
        } else {
            let _g = sg.lock().unwrap();
            crate::wiki_io::read_local(dir, rel_f)
        }
    });

    // Wait for TOC scan to finish, then trigger read #1 (do NOT drain its reply yet).
    let deadline = Instant::now() + Duration::from_secs(10);
    while !first_entered.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline, "first read never ran");
        let _ = app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    // Let read #1 send its WikiMsg::Read into `rx`, where it stays.
    drop(held_first);
    let deadline = Instant::now() + Duration::from_secs(5);
    while app.wiki.live_local_readers.load(Ordering::Acquire) > 0 {
        assert!(Instant::now() < deadline, "first read never finished");
        std::thread::sleep(Duration::from_millis(5));
    }

    // Hold read #2 behind `second_gate`, drop read #1's in_flight entry by
    // clearing and starting read #2 via `refresh_active_wiki` after moving out/in:
    let held = second_gate.lock().unwrap();
    app.wiki.in_flight.clear();
    app.refresh_active_wiki();
    assert_eq!(app.wiki.in_flight.len(), 1);
    // Now tick drains read #1's stale message from `rx`: it MUST NOT clear
    // read #2's in_flight entry or store `# StaleFirst`!
    let _ = app.tick();
    assert_eq!(
        app.wiki.in_flight.len(),
        1,
        "stale read #1 reply must not remove newer read #2 from in_flight"
    );
    assert!(
        app.active_third_wiki().is_none(),
        "stale read #1 reply must not overwrite while newer read #2 is in flight"
    );

    drop(held);
    settle_wiki(&mut app);
    assert_eq!(
        app.active_third_wiki()
            .and_then(|w| w.doc.title.clone())
            .as_deref(),
        Some("Fresh")
    );
}

#[test]
fn stuck_local_wiki_slots_do_not_starve_remote_wiki_scan_or_read() {
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let wiki_dir = root.join("wiki");
    let d1 = root.join("d1");
    let d2 = root.join("d2");
    fs::create_dir_all(&d1).unwrap();
    fs::create_dir_all(&d2).unwrap();
    for (f, title) in [(&d1, "Local1"), (&d2, "Local2")] {
        let rel = folder_to_rel(f, cfg!(windows)).unwrap();
        fs::create_dir_all(wiki_dir.join(rel.parent().unwrap())).unwrap();
        fs::write(wiki_dir.join(&rel), format!("# {title}\n")).unwrap();
    }

    // Hold BOTH local read slots forever on a dead local mount.
    let release = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let rel_r = Arc::clone(&release);

    let mut app = App::new(d1.clone(), d2.clone());
    app.enable_wiki();
    app.settings.wiki_dir = LocalWikiDir::Custom(wiki_dir);
    app.wiki.local_reader = Arc::new(move |dir, rel_f| {
        let (lock, cv) = &*rel_r;
        let mut done = lock.lock().unwrap();
        while !*done {
            done = cv.wait(done).unwrap();
        }
        crate::wiki_io::read_local(dir, rel_f)
    });

    // Wait for local TOC scan to complete, then occupy BOTH local read slots!
    let deadline = Instant::now() + Duration::from_secs(10);
    while app
        .wiki
        .scopes
        .values()
        .all(|s| !matches!(s, crate::app::wiki_glue::ScopeState::Ready { .. }))
    {
        assert!(Instant::now() < deadline, "local TOC scan never finished");
        let _ = app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    app.panels[0].cwd = d1.clone();
    let _ = app.tick();
    app.panels[0].cwd = d2.clone();
    let _ = app.tick();
    let deadline = Instant::now() + Duration::from_secs(10);
    while app.wiki.live_local_readers.load(Ordering::Acquire)
        < crate::app::wiki_glue::MAX_LOCAL_READERS
    {
        assert!(Instant::now() < deadline, "local read slots never filled");
        let _ = app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }

    // Now switch active panel to a healthy remote server: BOTH local read slots
    // are still stuck, yet the remote server MUST still scan its TOC and read its page!
    let mut pages = std::collections::HashMap::new();
    pages.insert("pages/srv/api.md".into(), b"# RemoteStillWorks\n".to_vec());
    let cmd = Arc::new(GatedRemote {
        calls: Mutex::new(Vec::new()),
        toc: b"./pages/srv/api.md\0".to_vec(),
        pages,
        read_gate: None,
    });
    let sess = make_remote_session("prod", "ops@192.0.2.88", cmd);
    app.panels[0].location = Location::Remote(sess);
    app.panels[0].cwd = PathBuf::from("/srv/api");
    let deadline = Instant::now() + Duration::from_secs(10);
    while app
        .active_third_wiki()
        .and_then(|w| w.doc.title.clone())
        .as_deref()
        != Some("RemoteStillWorks")
    {
        assert!(
            Instant::now() < deadline,
            "stuck local read slots starved healthy remote wiki"
        );
        let _ = app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }

    // Release stuck local reader threads cleanly.
    {
        let (lock, cv) = &*release;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while app.wiki.live_local_readers.load(Ordering::Acquire) > 0 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn ctrl_r_throttles_fast_repeated_refreshes_within_2_seconds() {
    use std::sync::atomic::AtomicUsize;

    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let wiki_dir = root.join("wiki");
    let proj = root.join("proj");
    fs::create_dir_all(&proj).unwrap();
    let rel = folder_to_rel(&proj, cfg!(windows)).unwrap();
    fs::create_dir_all(wiki_dir.join(rel.parent().unwrap())).unwrap();
    fs::write(wiki_dir.join(&rel), "# Fast\n").unwrap();

    static ORIGIN_THR: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    thread_local! {
        static CLK_THR: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }
    let _ = ORIGIN_THR.get_or_init(Instant::now);
    CLK_THR.with(|c| c.set(10));

    let scans = Arc::new(AtomicUsize::new(0));
    let reads = Arc::new(AtomicUsize::new(0));
    let sc = Arc::clone(&scans);
    let rc = Arc::clone(&reads);

    let mut app = App::new(proj.clone(), proj.clone());
    app.enable_wiki();
    app.mono = || *ORIGIN_THR.get().unwrap() + Duration::from_secs(CLK_THR.with(|c| c.get()));
    app.settings.wiki_dir = LocalWikiDir::Custom(wiki_dir);
    app.wiki.local_scanner = Arc::new(move |dir| {
        sc.fetch_add(1, Ordering::SeqCst);
        crate::wiki_io::scan_local(dir)
    });
    app.wiki.local_reader = Arc::new(move |dir, rel_f| {
        rc.fetch_add(1, Ordering::SeqCst);
        crate::wiki_io::read_local(dir, rel_f)
    });
    settle_wiki(&mut app);
    let base_scans = scans.load(Ordering::SeqCst);
    let base_reads = reads.load(Ordering::SeqCst);

    // 10 rapid Ctrl+R presses with gates OPEN within 1 second -> only 1 scan & 1 read!
    for i in 0..10 {
        if i == 5 {
            CLK_THR.with(|c| c.set(11));
        }
        app.refresh_active_wiki();
        settle_wiki(&mut app);
    }
    assert_eq!(scans.load(Ordering::SeqCst) - base_scans, 1);
    assert_eq!(reads.load(Ordering::SeqCst) - base_reads, 1);

    // Advance 2s (t=12): next Ctrl+R is allowed!
    CLK_THR.with(|c| c.set(12));
    app.refresh_active_wiki();
    settle_wiki(&mut app);
    assert_eq!(scans.load(Ordering::SeqCst) - base_scans, 2);
    assert_eq!(reads.load(Ordering::SeqCst) - base_reads, 2);
}

fn draw_wiki_settled(app: &mut App, w: u16, h: u16) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let lines = draw_app(app, w, h);
        let pending = app
            .wiki_win
            .as_ref()
            .and_then(|p| p.wanted_render)
            .is_some();
        if !pending {
            return lines.join("\n");
        }
        assert!(
            Instant::now() < deadline,
            "wiki background render worker never finished"
        );
        let _ = app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn wiki_window_beside_panel_toc_open_pin_jump_and_esc_order() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);

    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let wiki_dir = root.join("wiki");
    let proj_a = root.join("alpha");
    let proj_b = root.join("beta");
    let gone = root.join("deleted_dir");
    fs::create_dir_all(&proj_a).unwrap();
    fs::create_dir_all(&proj_b).unwrap();
    for (f, body) in [
        (&proj_a, "# AlphaDoc\n\nAlpha body\n"),
        (&proj_b, "# BetaDoc\n\nBeta body\n"),
        (&gone, "# GoneDoc\n\nFolder removed\n"),
    ] {
        let rel = folder_to_rel(f, cfg!(windows)).unwrap();
        fs::create_dir_all(wiki_dir.join(rel.parent().unwrap())).unwrap();
        fs::write(wiki_dir.join(&rel), body).unwrap();
    }

    let mut app = App::new(proj_a.clone(), proj_a.clone());
    app.enable_wiki();
    app.settings.wiki_dir = LocalWikiDir::Custom(wiki_dir);
    settle_wiki(&mut app);
    let _ = draw_app(&mut app, 120, 40);

    // Open beside the files via Action::Wiki
    app.panel_action(crate::keymap::Action::Wiki);
    assert_eq!(app.tool_window(), Some(crate::toolwin::Kind::Wiki));
    assert_eq!(app.tool_beside(), Some(crate::toolwin::Kind::Wiki));
    let screen = draw_wiki_settled(&mut app, 120, 40);
    assert!(
        screen.contains("AlphaDoc"),
        "Body shows current folder page:\n{screen}"
    );

    // Switch to TOC tab, filter for "beta", press Enter -> pins BetaDoc & reads on demand
    app.handle_key(key(KeyCode::Char(']')));
    app.handle_key(key(KeyCode::Char('/')));
    for c in "beta".chars() {
        app.handle_key(key(KeyCode::Char(c)));
    }
    app.handle_key(key(KeyCode::Enter));
    app.handle_key(key(KeyCode::Enter));
    settle_wiki(&mut app);
    assert!(
        app.wiki_win.as_ref().unwrap().pinned.is_some(),
        "opening from TOC must pin the page"
    );
    let pinned_screen = draw_wiki_settled(&mut app, 120, 40).replace(' ', "");
    assert!(pinned_screen.contains("BetaDoc"));
    assert!(pinned_screen.contains("고정") || pinned_screen.contains("pinned"));

    // Move file panel while pinned -> BetaDoc stays pinned!
    app.go_local_dir(0, proj_a.clone());
    settle(&mut app);
    settle_wiki(&mut app);
    let still_pinned = draw_wiki_settled(&mut app, 120, 40);
    assert!(still_pinned.contains("BetaDoc"));

    // Esc unpins (does NOT close the window yet!) and returns to AlphaDoc
    app.handle_key(key(KeyCode::Esc));
    assert_eq!(app.tool_window(), Some(crate::toolwin::Kind::Wiki));
    assert!(app.wiki_win.as_ref().unwrap().pinned.is_none());
    let unpinned_screen = draw_wiki_settled(&mut app, 120, 40);
    assert!(unpinned_screen.contains("AlphaDoc"));

    // TOC `o` on existing folder jumps panel; `o` on missing folder keeps panel & sets status
    app.handle_key(key(KeyCode::Char(']')));
    app.handle_key(key(KeyCode::Char('o')));
    settle(&mut app);
    assert!(
        crate::platform::same_dir(&app.panels[0].cwd, &proj_b),
        "expected {:?} to match {:?}",
        app.panels[0].cwd,
        proj_b
    );

    // Filter to "deleted_dir" and press `o` -> listing worker reports error, panel stays on proj_b
    app.handle_key(key(KeyCode::Esc)); // clear old filter "beta"
    app.handle_key(key(KeyCode::Char('/')));
    for c in "deleted_dir".chars() {
        app.handle_key(key(KeyCode::Char(c)));
    }
    app.handle_key(key(KeyCode::Enter));
    app.handle_key(key(KeyCode::Char('o')));
    // Low I: verify `o` dispatched to the listing worker (not synchronous is_dir() on UI thread).
    assert!(
        app.panels[0].loading.is_some(),
        "TOC `o` must dispatch to listing worker instead of checking is_dir() on UI thread"
    );
    settle(&mut app);
    assert!(
        crate::platform::same_dir(&app.panels[0].cwd, &proj_b),
        "missing folder must leave panel unchanged: got {:?}, expected {:?}",
        app.panels[0].cwd,
        proj_b
    );
    assert!(
        app.status.is_some(),
        "missing folder must report in status line via listing worker"
    );
}

#[test]
fn wiki_window_stuck_local_scan_ticks_once_per_sec_only_when_open_and_r_warns() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::sync::atomic::AtomicUsize;

    struct ReleaseOnDrop(Arc<(Mutex<bool>, std::sync::Condvar)>);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            let (lock, cv) = &*self.0;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let wiki_dir = root.join("wiki");
    let proj = root.join("proj");
    fs::create_dir_all(&proj).unwrap();

    static ORIGIN_STUCK: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    thread_local! {
        static CLK_STUCK: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }
    let _ = ORIGIN_STUCK.get_or_init(Instant::now);
    CLK_STUCK.with(|c| c.set(0));

    let release = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let _release_guard = ReleaseOnDrop(Arc::clone(&release));
    let rel_w = Arc::clone(&release);
    let scans = Arc::new(AtomicUsize::new(0));
    let sc = Arc::clone(&scans);

    let mut app = App::new(proj.clone(), proj.clone());
    app.enable_wiki();
    app.mono = || *ORIGIN_STUCK.get().unwrap() + Duration::from_secs(CLK_STUCK.with(|c| c.get()));
    app.settings.wiki_dir = LocalWikiDir::Custom(wiki_dir);
    app.wiki.local_scanner = Arc::new(move |dir| {
        sc.fetch_add(1, Ordering::SeqCst);
        let (lock, cv) = &*rel_w;
        let mut done = lock.lock().unwrap();
        while !*done {
            done = cv.wait(done).unwrap();
        }
        crate::wiki_io::scan_local(dir)
    });

    // Start stuck first scan with window CLOSED: advancing clock must NOT tick!
    let _ = app.tick();
    let deadline = Instant::now() + Duration::from_secs(10);
    while scans.load(Ordering::SeqCst) < 1 {
        assert!(Instant::now() < deadline, "stuck scanner never entered");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(scans.load(Ordering::SeqCst), 1);
    CLK_STUCK.with(|c| c.set(3));
    assert!(
        !app.tick(),
        "closed wiki window must not redraw on stuck scan"
    );

    // Open Wiki window: first tick updates elapsed_secs (true), same second tick is false!
    let _ = draw_app(&mut app, 120, 40);
    app.panel_action(crate::keymap::Action::Wiki);
    assert!(app.tick());
    assert!(
        !app.tick(),
        "same second must not redraw again (idle at rest)"
    );

    // Advance to 6s (>= SCAN_SLOW_AFTER_SECS): screen notes drive is not answering
    CLK_STUCK.with(|c| c.set(6));
    assert!(app.tick());
    let screen = draw_app(&mut app, 120, 40).join("\n").replace(' ', "");
    assert!(
        screen.contains("응답하지") || screen.contains("notanswering"),
        "slow scan must tell user drive is not answering: {screen}"
    );

    // Press `r` while stuck: tells user earlier scan is running and starts NO second thread!
    app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
    assert_eq!(scans.load(Ordering::SeqCst), 1);
    let note = app.wiki_win.as_ref().unwrap().note.as_deref().unwrap_or("");
    assert!(
        note.contains("진행 중") || note.contains("still running"),
        "r on stuck scan must explain why: {note:?}"
    );

    // Closing and reopening starts NO second scan either!
    app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
    assert_eq!(app.tool_window(), None);
    app.panel_action(crate::keymap::Action::Wiki);
    let _ = app.tick();
    assert_eq!(scans.load(Ordering::SeqCst), 1);

    // Release stuck scanner cleanly.
    {
        let (lock, cv) = &*release;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while app.wiki.live_local_scanners.load(Ordering::Acquire) > 0 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn wiki_window_shows_disabled_diagnostics_when_wiki_is_off() {
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let mut app = App::new(root.clone(), root);
    app.enable_wiki();
    app.settings.wiki = false;
    let _ = draw_app(&mut app, 120, 40);
    app.panel_action(crate::keymap::Action::Wiki);
    assert_eq!(app.tool_window(), Some(crate::toolwin::Kind::Wiki));
    let screen = draw_app(&mut app, 120, 40).join("\n").replace(' ', "");
    assert!(
        screen.contains("wiki=false"),
        "disabled window must explain config: {screen}"
    );
}

#[test]
fn pinned_remote_page_keeps_its_scope_across_tab_and_reports_disconnect() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);

    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let local_wiki = root.join("local_wiki");
    let local_dir = root.join("local_dir");
    fs::create_dir_all(&local_dir).unwrap();
    // Create a local wiki page with the EXACT SAME rel_file as the remote server's page!
    let shared_rel = PathBuf::from("pages/etc/nginx.md");
    fs::create_dir_all(local_wiki.join("pages/etc")).unwrap();
    fs::write(local_wiki.join(&shared_rel), "# LocalImpostor\n").unwrap();

    let mut pages = std::collections::HashMap::new();
    pages.insert("pages/etc/nginx.md".into(), b"# RemoteServerS\n".to_vec());
    let cmd = Arc::new(GatedRemote {
        calls: Mutex::new(Vec::new()),
        toc: b"./pages/etc/nginx.md\0".to_vec(),
        pages,
        read_gate: None,
    });
    let sess = make_remote_session("server-s", "ops@192.0.2.55", cmd);

    let mut app = App::new(local_dir.clone(), local_dir.clone());
    app.enable_wiki();
    app.settings.wiki_dir = LocalWikiDir::Custom(local_wiki);
    app.panels[0].location = Location::Remote(Arc::clone(&sess));
    app.panels[0].cwd = PathBuf::from("/etc/nginx");
    settle_wiki(&mut app);
    let _ = draw_app(&mut app, 120, 40);

    // Open wiki window on server-s, switch to TOC, pin /etc/nginx
    app.panel_action(crate::keymap::Action::Wiki);
    app.handle_key(key(KeyCode::Char(']')));
    app.handle_key(key(KeyCode::Enter));
    settle_wiki(&mut app);
    let _ = draw_app(&mut app, 120, 40);
    settle_wiki(&mut app);

    // Switch active panel to panel 1 (Local)!
    app.active = 1;
    settle_wiki(&mut app);
    let screen = draw_wiki_settled(&mut app, 120, 40);
    assert!(
        screen.contains("RemoteServerS"),
        "pinned remote page must keep its own wiki when switching to local panel:\n{screen}"
    );
    assert!(
        !screen.contains("LocalImpostor"),
        "must never read local wiki file with same rel_file under remote pin:\n{screen}"
    );

    // Now disconnect server-s -> must report that the pinned page's server is gone!
    sess.set_alive(false);
    let _ = app.tick();
    let dead_screen = draw_app(&mut app, 120, 40).join("\n").replace(' ', "");
    assert!(
        dead_screen.contains("끊어") || dead_screen.contains("disconnected"),
        "disconnected pinned server must say so:\n{dead_screen}"
    );
}

#[test]
fn wiki_window_renders_formatted_and_raw_off_ui_thread() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let wiki_dir = root.join("wiki");
    let proj = root.join("proj");
    fs::create_dir_all(&proj).unwrap();
    let rel = folder_to_rel(&proj, cfg!(windows)).unwrap();
    fs::create_dir_all(wiki_dir.join(rel.parent().unwrap())).unwrap();
    fs::write(wiki_dir.join(&rel), "# WorkerRendered\n\nBody text\n").unwrap();

    let mut app = App::new(proj.clone(), proj);
    app.enable_wiki();
    app.settings.wiki_dir = LocalWikiDir::Custom(wiki_dir);
    settle_wiki(&mut app);
    let _ = draw_app(&mut app, 120, 40);
    app.panel_action(crate::keymap::Action::Wiki);

    // First draw must NOT block on markdown::render; it shows "preparing" and requests worker!
    let first = draw_app(&mut app, 120, 40).join("\n").replace(' ', "");
    assert!(
        first.contains("준비중") || first.contains("Preparing"),
        "first draw before worker completes must show preparing:\n{first}"
    );
    let ready = draw_wiki_settled(&mut app, 120, 40);
    assert!(ready.contains("WorkerRendered"));

    // Toggle `m` raw mode -> also prepares on worker, then shows raw `# WorkerRendered`!
    app.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
    let raw_first = draw_app(&mut app, 120, 40).join("\n").replace(' ', "");
    assert!(
        raw_first.contains("준비중") || raw_first.contains("Preparing"),
        "first raw draw before worker completes must show preparing:\n{raw_first}"
    );
    let raw_ready = draw_wiki_settled(&mut app, 120, 40);
    assert!(raw_ready.contains("# WorkerRendered"));
}

#[test]
fn wiki_window_in_search_list_and_trash_says_no_folder_here() {
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let mut app = App::new(root.clone(), root.clone());
    app.enable_wiki();
    let _ = draw_app(&mut app, 120, 40);

    // Search list location
    app.panels[0].location = Location::List(Arc::new(crate::feed::ListSession::new(
        root.clone(),
        "*.txt".into(),
        false,
        None,
    )));
    app.panel_action(crate::keymap::Action::Wiki);
    let screen = draw_app(&mut app, 120, 40).join("\n").replace(' ', "");
    assert!(
        !screen.contains("wiki_dir"),
        "search list must NOT blame wiki_dir:\n{screen}"
    );
    assert!(
        screen.contains("폴더가없") || screen.contains("nofolder"),
        "search list must say there is no folder here:\n{screen}"
    );

    // Trash view branch (Low I)
    app.panels[0].location = Location::Local;
    app.trash_views[0] = Some(crate::trash::TrashView::new(root));
    let trash_screen = draw_app(&mut app, 120, 40).join("\n").replace(' ', "");
    assert!(
        !trash_screen.contains("wiki_dir"),
        "trash view must NOT blame wiki_dir:\n{trash_screen}"
    );
    assert!(
        trash_screen.contains("폴더가없") || trash_screen.contains("nofolder"),
        "trash view must say there is no folder here:\n{trash_screen}"
    );
}

#[test]
fn toc_o_on_remote_server_enters_folder_and_root_via_go_server_dir() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);

    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let mut pages = std::collections::HashMap::new();
    pages.insert("pages/etc/nginx.md".into(), b"# Nginx\n".to_vec());
    pages.insert("index.md".into(), b"# Root\n".to_vec());
    let cmd = Arc::new(GatedRemote {
        calls: Mutex::new(Vec::new()),
        toc: b"./index.md\0./pages/etc/nginx.md\0".to_vec(),
        pages,
        read_gate: None,
    });
    let sess = make_remote_session("prod", "ops@192.0.2.77", cmd);

    let mut app = App::new(root.clone(), root);
    app.enable_wiki();
    app.panels[0].location = Location::Remote(sess);
    app.panels[0].cwd = PathBuf::from("/var/log");
    settle_wiki(&mut app);
    let _ = draw_app(&mut app, 120, 40);

    app.panel_action(crate::keymap::Action::Wiki);
    app.handle_key(key(KeyCode::Char(']')));

    // Row 0 is `/` (`_root.md`), Row 1 is `/etc/nginx`
    // Press `o` on `/` -> must dispatch begin_change_dir to `/` (not no-op!)
    app.handle_key(key(KeyCode::Char('o')));
    let loading_root = app.panels[0]
        .loading
        .as_ref()
        .map(|r| (r.dir.clone(), r.focus.clone()));
    assert_eq!(
        loading_root,
        Some((PathBuf::from("/"), None)),
        "remote TOC `o` on root `/` must enter `/` via go_server_dir"
    );

    // Move cursor to `/etc/nginx` and press `o` -> must enter `/etc/nginx` (NOT `/etc` with focus `nginx`)!
    app.handle_key(key(KeyCode::Down));
    app.handle_key(key(KeyCode::Char('o')));
    let loading_nginx = app.panels[0]
        .loading
        .as_ref()
        .map(|r| (r.dir.clone(), r.focus.clone()));
    assert_eq!(
        loading_nginx,
        Some((PathBuf::from("/etc/nginx"), None)),
        "remote TOC `o` on folder must enter `/etc/nginx`, not parent `/etc`"
    );
}

#[test]
fn pinned_remote_page_rebinds_after_reconnect_and_reports_when_no_panel_is_on_server() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);

    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let mut pages = std::collections::HashMap::new();
    pages.insert("pages/etc/nginx.md".into(), b"# ServerV1\n".to_vec());
    let cmd1 = Arc::new(GatedRemote {
        calls: Mutex::new(Vec::new()),
        toc: b"./pages/etc/nginx.md\0".to_vec(),
        pages,
        read_gate: None,
    });
    let sess1 = make_remote_session("server-r", "ops@192.0.2.88", cmd1);

    let mut app = App::new(root.clone(), root);
    app.enable_wiki();
    app.panels[0].location = Location::Remote(sess1);
    app.panels[0].cwd = PathBuf::from("/etc/nginx");
    settle_wiki(&mut app);
    let _ = draw_app(&mut app, 120, 40);

    // Pin /etc/nginx on server-r
    app.panel_action(crate::keymap::Action::Wiki);
    app.handle_key(key(KeyCode::Char(']')));
    app.handle_key(key(KeyCode::Enter));
    settle_wiki(&mut app);
    let _ = draw_wiki_settled(&mut app, 120, 40);

    // Simulate reconnect: new RemoteSession with a new session_id for the SAME server!
    let mut pages2 = std::collections::HashMap::new();
    pages2.insert("pages/etc/nginx.md".into(), b"# ServerV2\n".to_vec());
    let cmd2 = Arc::new(GatedRemote {
        calls: Mutex::new(Vec::new()),
        toc: b"./pages/etc/nginx.md\0".to_vec(),
        pages: pages2,
        read_gate: None,
    });
    let sess2 = make_remote_session("server-r", "ops@192.0.2.88", cmd2);
    app.panels[0].location = Location::Remote(sess2);
    settle_wiki(&mut app);
    let reconnected_screen = draw_wiki_settled(&mut app, 120, 40);
    assert!(
        reconnected_screen.contains("ServerV2"),
        "pinned page must rebind to reconnected session of same server:\n{reconnected_screen}"
    );

    // The wiki of that server is turned off: its old folder is not read on.
    app.settings.config.servers = vec![ServerConfig {
        name: Some("server-r".into()),
        host: Some("192.0.2.88".into()),
        wiki_dir: Some(String::new()),
        ..Default::default()
    }];
    let _ = app.tick();
    let off = draw_app(&mut app, 120, 40).join("\n").replace(' ', "");
    assert!(
        off.contains("위키가꺼져") && !off.contains("ServerV2"),
        "{off}"
    );
    app.settings.config.servers.clear();

    // Now switch panel 0 away to Local so NO panel is on server-r -> must NOT say disconnected!
    app.panels[0].location = Location::Local;
    let _ = app.tick();
    let gone_screen = draw_app(&mut app, 120, 40).join("\n").replace(' ', "");
    assert!(
        gone_screen.contains("연패널이없") || gone_screen.contains("Nopanel"),
        "when no panel is on that server, must say so instead of disconnected:\n{gone_screen}"
    );
}

#[test]
fn r_on_pinned_page_reads_page_even_while_toc_scan_is_running() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::sync::atomic::AtomicUsize;

    struct ReleaseOnDrop(Arc<(Mutex<bool>, std::sync::Condvar)>);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            let (lock, cv) = &*self.0;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let wiki_dir = root.join("wiki");
    let proj = root.join("proj");
    fs::create_dir_all(&proj).unwrap();
    let rel = folder_to_rel(&proj, cfg!(windows)).unwrap();
    fs::create_dir_all(wiki_dir.join(rel.parent().unwrap())).unwrap();
    fs::write(wiki_dir.join(&rel), "# PinnedV1\n").unwrap();

    let scan_calls = Arc::new(AtomicUsize::new(0));
    let sc = Arc::clone(&scan_calls);
    let release = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let _guard = ReleaseOnDrop(Arc::clone(&release));
    let rel_w = Arc::clone(&release);
    let read_calls = Arc::new(AtomicUsize::new(0));
    let rc = Arc::clone(&read_calls);

    let mut app = App::new(proj.clone(), proj);
    app.enable_wiki();
    app.settings.wiki_dir = LocalWikiDir::Custom(wiki_dir.clone());
    app.wiki.local_scanner = Arc::new(move |dir| {
        let n = sc.fetch_add(1, Ordering::SeqCst);
        if n >= 1 {
            // Second scan (refresh) blocks!
            let (lock, cv) = &*rel_w;
            let mut done = lock.lock().unwrap();
            while !*done {
                done = cv.wait(done).unwrap();
            }
        }
        crate::wiki_io::scan_local(dir)
    });
    app.wiki.local_reader = Arc::new(move |dir, rel_f| {
        rc.fetch_add(1, Ordering::SeqCst);
        crate::wiki_io::read_local(dir, rel_f)
    });
    settle_wiki(&mut app);
    let _ = draw_app(&mut app, 120, 40);

    // Pin the page
    app.panel_action(crate::keymap::Action::Wiki);
    app.handle_key(KeyEvent::new(KeyCode::Char(']'), KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    settle_wiki(&mut app);

    // Start a blocking TOC refresh in the background and let its initial read settle.
    app.refresh_active_wiki();
    let deadline = Instant::now() + Duration::from_secs(10);
    while scan_calls.load(Ordering::SeqCst) < 2 || !app.wiki.in_flight.is_empty() {
        assert!(Instant::now() < deadline, "second scan never started");
        let _ = app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }

    // Update the file on disk and press `r` on the pinned page -> MUST still re-read it!
    let prev_reads = read_calls.load(Ordering::SeqCst);
    fs::write(wiki_dir.join(&rel), "# PinnedV2\n").unwrap();
    app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
    let deadline = Instant::now() + Duration::from_secs(10);
    while read_calls.load(Ordering::SeqCst) <= prev_reads {
        assert!(
            Instant::now() < deadline,
            "r on pinned page must re-read even while TOC scan is running"
        );
        let _ = app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn render_done_wakes_wanted_render_after_slots_were_full_and_drops_stale_results() {
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let wiki_dir = root.join("wiki");
    let proj = root.join("proj");
    fs::create_dir_all(&proj).unwrap();
    let rel = folder_to_rel(&proj, cfg!(windows)).unwrap();
    fs::create_dir_all(wiki_dir.join(rel.parent().unwrap())).unwrap();
    fs::write(wiki_dir.join(&rel), "# RealPage\n\nExpected body.\n").unwrap();

    let mut app = App::new(proj.clone(), proj);
    app.enable_wiki();
    app.settings.wiki_dir = LocalWikiDir::Custom(wiki_dir);
    settle_wiki(&mut app);
    let _ = draw_app(&mut app, 120, 40);
    app.panel_action(crate::keymap::Action::Wiki);

    // Medium A: occupy both render slots so initial `draw_app` cannot spawn a worker.
    app.wiki.live_renderers.store(2, Ordering::SeqCst);
    let first = draw_app(&mut app, 120, 40).join("\n").replace(' ', "");
    assert!(first.contains("준비중") || first.contains("Preparing"));
    let (wanted_id, wanted_target) = app
        .wiki_win
        .as_ref()
        .unwrap()
        .wanted_render
        .expect("wanted_render set");

    // Low I: send a stale Rendered result for a DIFFERENT doc_id and a DIFFERENT width ->
    // BOTH must be dropped (not stored, wanted_render stays intact)!
    let bogus = crate::wiki::WikiDoc::build_full_layout("# StaleWrong\n", false, 40);
    let _ = app.wiki.tx.send(crate::app::wiki_glue::WikiMsg::Rendered {
        generation: app.wiki.generation,
        doc_id: wanted_id + 999,
        width: match wanted_target {
            crate::wiki_view::RenderTarget::Formatted(w) => w,
            crate::wiki_view::RenderTarget::Raw => 58,
        },
        layout: Arc::clone(&bogus),
    });
    let _ = app.wiki.tx.send(crate::app::wiki_glue::WikiMsg::Rendered {
        generation: app.wiki.generation,
        doc_id: wanted_id,
        width: 17,
        layout: bogus,
    });
    let _ = app.tick();
    assert_eq!(
        app.wiki_win.as_ref().unwrap().wanted_render,
        Some((wanted_id, wanted_target)),
        "stale render for another doc or width must be dropped"
    );

    // Now simulate one cancelled worker finishing: it releases its slot and sends RenderDone ->
    // `tick()` must wake up and start the wanted render without any user key!
    app.wiki.live_renderers.store(0, Ordering::SeqCst);
    let _ = app
        .wiki
        .tx
        .send(crate::app::wiki_glue::WikiMsg::RenderDone {
            generation: app.wiki.generation,
            mark: Arc::default(),
            broken: None,
        });
    assert!(
        app.tick(),
        "RenderDone must wake and re-trigger wanted render"
    );
    let ready = draw_wiki_settled(&mut app, 120, 40);
    assert!(
        ready.contains("RealPage"),
        "re-triggered worker must render the real page:\n{ready}"
    );
    assert!(!ready.contains("StaleWrong"));
}

/// The wiki window on a page that no worker lays out yet: both slots are taken.
fn page_waiting_for_its_layout() -> (
    tempfile::TempDir,
    App,
    (u64, crate::wiki_view::RenderTarget),
) {
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let wiki_dir = root.join("wiki");
    let proj = root.join("proj");
    fs::create_dir_all(&proj).unwrap();
    let rel = folder_to_rel(&proj, cfg!(windows)).unwrap();
    fs::create_dir_all(wiki_dir.join(rel.parent().unwrap())).unwrap();
    fs::write(wiki_dir.join(&rel), "# RealPage\n\nExpected body.\n").unwrap();
    let mut app = App::new(proj.clone(), proj);
    app.enable_wiki();
    app.settings.wiki_dir = LocalWikiDir::Custom(wiki_dir);
    settle_wiki(&mut app);
    let _ = draw_app(&mut app, 120, 40);
    app.panel_action(crate::keymap::Action::Wiki);
    app.wiki.live_renderers.store(2, Ordering::SeqCst);
    let _ = draw_app(&mut app, 120, 40);
    let wanted = app.wiki_win.as_ref().unwrap().wanted_render;
    app.wiki.live_renderers.store(0, Ordering::SeqCst);
    (tmp, app, wanted.expect("wanted_render set"))
}

#[test]
fn a_worker_that_panics_frees_its_slot_and_says_what_it_could_not_lay_out() {
    use crate::app::wiki_glue::{RenderDropGuard, WikiMsg};
    let (tx, rx) = std::sync::mpsc::channel();
    for panics in [true, false] {
        let what = (7, crate::wiki_view::RenderTarget::Formatted(40));
        let guard = RenderDropGuard {
            slot: None,
            tx: tx.clone(),
            generation: 3,
            mark: Arc::default(),
            what,
        };
        let ended = std::thread::spawn(move || {
            let _guard = guard;
            assert!(!panics, "a page that cannot be laid out (this test's own)");
        });
        assert_eq!(ended.join().is_err(), panics);
        let WikiMsg::RenderDone { broken, .. } = rx.recv().unwrap() else {
            panic!("another message");
        };
        assert_eq!(broken, panics.then_some(what));
    }
}

#[test]
fn a_page_that_cannot_be_laid_out_is_shown_as_its_source_and_not_tried_for_ever() {
    let (_tmp, mut app, wanted) = page_waiting_for_its_layout();
    let end = |app: &App, broken| {
        let _ = app
            .wiki
            .tx
            .send(crate::app::wiki_glue::WikiMsg::RenderDone {
                generation: app.wiki.generation,
                mark: Arc::default(),
                broken: Some(broken),
            });
    };
    end(&app, wanted);
    assert!(app.tick());
    assert!(app.wiki.render_in_flight.is_none(), "it is not tried again");
    let said = app.status.clone().unwrap_or_default();
    assert!(said.contains("원문"), "{said}");
    let shown = draw_wiki_settled(&mut app, 120, 40);
    assert!(shown.contains("# RealPage"), "{shown}");
    // and when its source cannot be split either: nothing goes on by itself
    let raw = (wanted.0, crate::wiki_view::RenderTarget::Raw);
    app.wiki_win.as_mut().unwrap().wanted_render = Some(raw);
    end(&app, raw);
    let _ = app.tick();
    assert!(app.wiki.render_in_flight.is_none());
    assert!(app.wiki_win.as_ref().unwrap().wanted_render.is_none());
}

#[test]
fn a_late_end_of_an_older_render_leaves_the_mark_of_the_newer_one() {
    let (_tmp, mut app, (doc_id, target)) = page_waiting_for_its_layout();
    let newer: Arc<std::sync::atomic::AtomicBool> = Arc::default();
    app.wiki.render_in_flight = Some((doc_id, target, Arc::clone(&newer)));
    let _ = app
        .wiki
        .tx
        .send(crate::app::wiki_glue::WikiMsg::RenderDone {
            generation: app.wiki.generation,
            mark: Arc::default(),
            broken: None,
        });
    let _ = app.tick();
    let kept = app.wiki.render_in_flight.as_ref();
    assert!(kept.is_some_and(|(_, _, mark)| Arc::ptr_eq(mark, &newer)));
}

#[test]
fn wiki_leader_open_is_dimmed_in_body_tab_and_enabled_in_toc_tab() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let mut app = App::new(root.clone(), root);
    app.enable_wiki();
    let _ = draw_app(&mut app, 120, 40);
    app.panel_action(crate::keymap::Action::Wiki);

    // Body tab: `e` (Action::Enter) must be dimmed with a reason!
    assert!(
        app.why_not_cmd(
            crate::keymap::Context::Wiki,
            crate::leader::Cmd::Action(crate::keymap::Action::Enter)
        )
        .is_some(),
        "e (Open) must be dimmed in Body tab"
    );

    // TOC tab: `e` (Action::Enter) must be enabled!
    app.handle_key(KeyEvent::new(KeyCode::Char(']'), KeyModifiers::NONE));
    assert_eq!(
        app.why_not_cmd(
            crate::keymap::Context::Wiki,
            crate::leader::Cmd::Action(crate::keymap::Action::Enter)
        ),
        None,
        "e (Open) must be enabled in TOC tab"
    );
}

#[test]
fn wiki_window_stuck_local_readers_show_unresponsive_notice_after_5s() {
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let wiki_dir = root.join("wiki");
    let proj = root.join("proj");
    fs::create_dir_all(&proj).unwrap();
    let rel = folder_to_rel(&proj, cfg!(windows)).unwrap();
    fs::create_dir_all(wiki_dir.join(rel.parent().unwrap())).unwrap();
    fs::write(wiki_dir.join(&rel), "# Stuck\n").unwrap();

    static ORIGIN_R: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    thread_local! {
        static CLK_R: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }
    let _ = ORIGIN_R.get_or_init(Instant::now);
    CLK_R.with(|c| c.set(0));

    struct ReleaseOnDrop(Arc<(Mutex<bool>, std::sync::Condvar)>);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            let (lock, cv) = &*self.0;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
    }

    let release = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let _guard = ReleaseOnDrop(Arc::clone(&release));
    let rel_w = Arc::clone(&release);

    let mut app = App::new(proj.clone(), proj.clone());
    app.enable_wiki();
    app.mono = || *ORIGIN_R.get().unwrap() + Duration::from_secs(CLK_R.with(|c| c.get()));
    app.settings.wiki_dir = LocalWikiDir::Custom(wiki_dir);
    app.wiki.local_reader = Arc::new(move |dir, rel_f| {
        let (lock, cv) = &*rel_w;
        let mut done = lock.lock().unwrap();
        while !*done {
            done = cv.wait(done).unwrap();
        }
        crate::wiki_io::read_local(dir, rel_f)
    });

    // Wait for TOC scan to finish and reader to start.
    let deadline = Instant::now() + Duration::from_secs(10);
    while app.wiki.live_local_readers.load(Ordering::Acquire) < 1 {
        assert!(Instant::now() < deadline, "stuck reader never started");
        let _ = app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }

    let _ = draw_app(&mut app, 120, 40);
    app.panel_action(crate::keymap::Action::Wiki);
    CLK_R.with(|c| c.set(6));
    assert!(app.tick());
    let screen = draw_app(&mut app, 120, 40).join("\n").replace(' ', "");
    assert!(
        screen.contains("응답하지") || screen.contains("notanswering"),
        "stuck local reader after 5s must say drive is not answering:\n{screen}"
    );
}
