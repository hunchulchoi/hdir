//! HDIR-35: servers of the ssh config; connecting on Windows.

use super::*;

#[test]
fn configure_reads_ssh_config_hosts_for_the_picker() {
    let (t, mut app) = fixture();
    let cfg = t.path().join("ssh_config");
    fs::write(&cfg, "Host web\n  HostName web.example.com\n  User choi\n").unwrap();
    app.ssh_config_path = Some(cfg);
    app.configure(None, Some("truecolor"));
    assert_eq!(app.ssh_hosts.len(), 1);
    assert_eq!(app.ssh_hosts[0].alias, "web");
}

/// Connect the left panel to a fake server on Windows, whose ssh cannot
/// keep a connection: each command logs in by itself.
#[cfg(windows)]
fn connect_on_windows(
    respond: impl Fn(&[String], &str) -> crate::session::CmdOutput + Send + Sync + 'static,
) -> (TempDir, App, Arc<crate::testutil::FakeCmd>) {
    let (t, mut app) = fixture();
    let fake = crate::testutil::FakeCmd::new(move |a| {
        respond(a, crate::testutil::remote_cmd(a).unwrap_or_default())
    });
    app.cmd = fake.clone();
    app.drives.clear(); // the server is then item 1
    assert!(
        app.control_path.as_os_str().is_empty(),
        "no ControlMaster here"
    );
    app.settings.config.servers = vec![crate::servers::ServerConfig {
        name: Some("prod".into()),
        host: Some("prod-web".into()),
        path: Some("/srv/data".into()),
        ..Default::default()
    }];
    press_mods(&mut app, KeyCode::F(2), KeyModifiers::ALT);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    let start = Instant::now();
    while app.is_connecting() || app.panels.iter().any(|p| p.loading.is_some()) {
        assert!(start.elapsed() < Duration::from_secs(30), "remote timeout");
        app.tick();
        if app.has_pending_master() {
            app.run_master(|f| Ok(f()));
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    app.tick();
    (t, app, fake)
}

#[cfg(windows)]
#[test]
fn ssh_connects_on_windows_without_a_master() {
    use crate::testutil::ok;
    let (_t, app, fake) = connect_on_windows(|_, c| {
        if c == "uname -s" {
            ok("Linux\n")
        } else if c.contains("$PWD") {
            ok("/srv/data\0")
        } else if c.starts_with("cd -- ") {
            ok("f\t5\t1700000000.0\t644\t\t한글 a.txt\0")
        } else {
            ok("")
        }
    });
    let p = app.panels.iter().find(|p| p.location.session().is_some());
    let p = p.unwrap_or_else(|| panic!("not connected: {:?}", app.status));
    assert_eq!(p.cwd, PathBuf::from("/srv/data"));
    assert!(p.entries.iter().any(|e| e.name == "한글 a.txt"));
    let log = fake.log.lock().unwrap();
    assert!(log.iter().any(|a| a[0] == "ssh"), "{log:?}");
    for a in log.iter() {
        let master = a
            .iter()
            .any(|x| x.contains("Control") || x == "-O" || x == "-M");
        assert!(!master, "{a:?}");
    }
}

/// A password typed on the terminal lets one command in, not the ones
/// after it: the message says what is needed.
#[cfg(windows)]
#[test]
fn a_password_login_on_windows_asks_for_a_key() {
    let (_t, app, fake) = connect_on_windows(|a, _| {
        if a.iter().any(|x| x == "BatchMode=yes") {
            crate::testutil::fail(255, "Permission denied (password).\n")
        } else {
            crate::testutil::ok("")
        }
    });
    assert!(app.panels.iter().all(|p| p.location.session().is_none()));
    let s = app.status.clone().unwrap_or_default();
    assert!(
        s.contains("Permission denied") && s.contains("ssh-agent"),
        "{s}"
    );
    let log = fake.log.lock().unwrap();
    let typed = |a: &&Vec<String>| !a.iter().any(|x| x == "BatchMode=yes");
    assert_eq!(log.iter().filter(typed).count(), 1, "asked once: {log:?}");
}
