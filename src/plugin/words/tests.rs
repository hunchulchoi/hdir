use super::super::args;
use super::*;

fn ok(words: &[&str]) -> Result<(), String> {
    let words: Vec<Template> = words.iter().map(|w| args::parse(w).unwrap()).collect();
    check(&words)
}

fn allowed(all: &[&[&str]]) {
    for words in all {
        assert_eq!(ok(words), Ok(()), "{words:?}");
    }
}

fn refused(all: &[&[&str]]) {
    for words in all {
        assert!(ok(words).is_err(), "{words:?}");
    }
}

#[test]
fn an_interpreter_takes_a_row_only_after_its_script_or_code() {
    allowed(&[
        &["sh", "./pod.sh", "--", "{id}"],
        &["sh", "-c", "echo \"$1\"", "x", "{id}"],
        &["/usr/bin/python3.12", "-u", "a.py", "{path}"],
        &["Node.EXE", "a.js", "{dir}/x"],
        &["awk", "{{print}}", "{path}"],
        &["deno", "run", "a.ts", "{id}"],
        &["./pod.sh", "{id}"],
        &["kubectl", "logs", "--", "{id}"],
    ]);
    refused(&[
        &["sh", "{path}"],
        &["sh", "-c", "{id}"],
        &["sh", "{dir}/build.sh"],
        &["bash", "--", "{path}"],
        &["sh", "-c", "echo {id}"],
        &["/bin/zsh", "-e", "{path}"],
        &["dash", "{path}"],
        &["ksh", "{path}"],
        &["fish", "-c", "{id}"],
        &["python", "{path}"],
        &["pythonw.exe", "-c", "{id}"],
        &["node", "-e", "{id}"],
        &["bun", "run", "{path}"],
        &["deno", "eval", "{id}"],
        &["perl", "-e", "{id}"],
        &["ruby", "{path}"],
        &["php", "{path}"],
        &["lua", "{path}"],
        &["osascript", "-e", "{id}"],
        &["awk", "-v", "x={id}", "{{print}}"],
        &["C:\\Git\\bin\\SH.EXE", "{path}"],
    ]);
}

#[test]
fn a_wrapper_is_looked_through() {
    allowed(&[
        &["env", "A=1", "sh", "a.sh", "{id}"],
        &["env", "NS={id}", "./x.sh"],
        &["sudo", "-u", "me", "kubectl", "--", "{id}"],
        &["timeout", "-s", "KILL", "5", "ls", "{path}"],
        &["nice", "-n", "5", "sh", "a.sh", "{id}"],
        &["xargs", "-I", "{{}}", "echo", "{{}}", "{id}"],
        &["nohup", "command", "exec", "time", "doas", "ls", "{id}"],
    ]);
    refused(&[
        &["env", "sh", "{path}"],
        &["env", "-i", "A=1", "sh", "-c", "{id}"],
        &["env", "{id}"],
        &["sudo", "-u", "me", "sh", "{path}"],
        &["sudo", "{path}"],
        &["doas", "bash", "{path}"],
        &["nohup", "python3", "{path}"],
        &["nice", "-n", "5", "sh", "{path}"],
        &["time", "sh", "{path}"],
        &["timeout", "5s", "sh", "{path}"],
        &["xargs", "-n", "1", "sh", "-c", "{id}"],
        &["command", "exec", "sh", "{path}"],
    ]);
}

#[test]
fn what_reads_its_arguments_again_takes_no_row() {
    allowed(&[
        &["ssh", "host", "uptime"],
        &["cmd", "/c", "ver"],
        &["powershell", "-NoProfile", "-File", "./a.ps1", "{id}"],
        &["pwsh", "-f", "a.ps1", "{path}"],
    ]);
    refused(&[
        &["ssh", "host", "rm", "--", "{id}"],
        &["ssh.exe", "{id}"],
        &["cmd", "/c", "echo", "{id}"],
        &["powershell", "{id}"],
        &["powershell", "-Command", "x", "{id}"],
        &["pwsh", "-c", "x", "-File", "a.ps1", "{id}"],
        &["powershell", "-File", "{path}"],
        &["powershell", "{id}", "-File", "a.ps1"],
        &["sudo", "ssh", "host", "{id}"],
    ]);
    let why = ok(&["ssh", "h", "{id}"]).unwrap_err();
    assert!(why.contains("서버의 셸이 다시 읽음"), "{why}");
    assert!(why.contains("스크립트") && !why.contains('\n'), "{why}");
}

#[test]
fn a_place_and_chosen_files_go_by_the_rules_of_a_row() {
    refused(&[
        &["sh", "{files}"],
        &["sh", "-c", "{at}"],
        &["ssh", "host", "{files}"],
        &["cmd", "/c", "{at}"],
        &["env", "{at}"],
    ]);
    allowed(&[
        &["sh", "./up.sh", "--", "{at}", "{files}"],
        &["aws", "s3", "cp", "{files}", "s3://{at}"],
    ]);
}
