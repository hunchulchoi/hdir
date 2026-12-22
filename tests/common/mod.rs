//! Shared by the integration tests (`testutil` is only in the unit tests).

/// Write a script that a test then runs. A child process writes it, because
/// a file this process has open for writing can't be run on Linux ("text
/// file busy"), and closing it first isn't enough: a program another test
/// starts at that moment gets a copy of the open file and keeps it until its
/// own `exec`. Renaming the file afterwards doesn't help either.
#[cfg(unix)]
pub fn write_script(path: &std::path::Path, text: &str) {
    use std::io::Write as _;
    let mut child = std::process::Command::new("/bin/sh")
        .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(path)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let written = stdin.write_all(text.as_bytes());
    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success(), "writing {}: {status}", path.display());
    written.unwrap();
}
