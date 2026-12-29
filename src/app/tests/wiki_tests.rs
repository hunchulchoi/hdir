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
        let scanning = app
            .wiki
            .scopes
            .values()
            .any(|s| matches!(s, crate::app::wiki_glue::ScopeState::Scanning { .. }));
        // Run one more tick after scan finishes so any newly queued doc read
        // also starts and finishes.
        if !scanning {
            let _ = app.tick();
            // Wait briefly if a doc read is in flight for the active panel.
            if let Some((scope, resolved)) = app.resolved_panel_wiki(app.active) {
                let ready = app.active_third_wiki().is_some();
                if ready {
                    break;
                }
                let _ = (scope, resolved);
            } else {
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
