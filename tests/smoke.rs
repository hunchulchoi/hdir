#[test]
fn app_metadata_is_exposed() {
    assert_eq!(hdir::APP_NAME, "hdir");
    assert_eq!(hdir::VERSION, env!("CARGO_PKG_VERSION"));
}

/// What an update asks the installed program, and Homebrew's test too. A
/// window would never end.
#[test]
fn both_programs_print_the_same_version_line() {
    let programs = [
        env!("CARGO_BIN_EXE_hdir"),
        #[cfg(feature = "gui")]
        env!("CARGO_BIN_EXE_hdir-gui"),
    ];
    for program in programs {
        let out = std::process::Command::new(program)
            .arg("--version")
            .env("HDIR_NO_PACKAGES", "1")
            .output()
            .unwrap();
        assert!(out.status.success(), "{program}");
        let line = String::from_utf8(out.stdout).unwrap();
        assert_eq!(line.trim_end(), format!("hdir {}", hdir::VERSION));
    }
}
