//! Where a row's text may stand in a command. Not a fence: it keeps out the
//! common mistakes, by which text from outside would choose what runs
//! (docs/plugins.md 5).

use super::args::{Part, Template};
use super::drawable;

/// Why the placeholders of `words` (the program first) are refused.
pub fn check(words: &[Template]) -> Result<(), String> {
    let Some((first, args)) = words.split_first() else {
        return Ok(());
    };
    let name = name_of(first.literal().unwrap_or(""));
    match name.as_str() {
        "ssh" => again(
            args,
            &name,
            crate::tr!(
                "인자를 서버의 셸이 다시 읽음",
                "the server's shell reads them again"
            ),
        ),
        "cmd" => again(
            args,
            &name,
            crate::tr!(
                "인자를 다시 명령줄로 읽음",
                "it reads them again as a command line"
            ),
        ),
        "powershell" | "pwsh" => powershell(args, &name),
        "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish" | "node" | "bun" | "deno" | "perl"
        | "ruby" | "php" | "lua" | "osascript" | "awk" => interpreter(args, &name),
        n if n.starts_with("python") => interpreter(args, &name),
        "env" | "sudo" | "doas" | "nohup" | "nice" | "time" | "timeout" | "xargs" | "command"
        | "exec" => wrapper(args, &name),
        _ => Ok(()),
    }
}

/// Without the folders and `.exe`, in lower case.
fn name_of(program: &str) -> String {
    let name = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let name = name.to_lowercase();
    name.strip_suffix(".exe")
        .map_or(name.clone(), str::to_string)
}

fn placeholder(word: &Template) -> bool {
    word.0.iter().any(|p| !matches!(p, Part::Literal(_)))
}

/// What a word starts with before any placeholder.
fn start(word: &Template) -> &str {
    match word.0.first() {
        Some(Part::Literal(s)) => s,
        _ => "",
    }
}

fn again(args: &[Template], name: &str, why: String) -> Result<(), String> {
    if !args.iter().any(placeholder) {
        return Ok(());
    }
    let name = drawable(name);
    Err(crate::tr!(
        "{name}에는 자리표시자를 쓸 수 없음 ({why}): 플러그인 폴더의 스크립트에서 형식을 확인하고 넘길 것",
        "no placeholder for {name} ({why}): check the form in a script of the plugin's folder and pass it on from there"
    ))
}

fn interpreter(args: &[Template], name: &str) -> Result<(), String> {
    for word in args {
        if placeholder(word) {
            return Err(crate::tr!(
                "{name}의 자리표시자는 스크립트나 -c의 코드 뒤에만 올 수 있음 (행의 글자가 실행할 것을 고르게 됨)",
                "a placeholder for {name} may only come after its script or -c code (a row's text would choose what runs)"
            ));
        }
        let text = word.literal().unwrap_or("");
        // (`deno run x`: the script is still to come)
        let verb = matches!(name, "bun" | "deno") && matches!(text, "run" | "eval" | "x" | "exec");
        if !text.is_empty() && !text.starts_with('-') && !verb {
            break;
        }
    }
    Ok(())
}

/// The options of `wrapper` whose value is the next word: letters, and long
/// names written without `=`.
fn valued(wrapper: &str) -> (&'static str, &'static [&'static str]) {
    match wrapper {
        "env" => ("uCS", &["--unset", "--chdir", "--split-string"]),
        "sudo" => (
            "ughpCDrtTUR",
            &[
                "--user", "--group", "--host", "--prompt", "--chdir", "--role", "--type",
            ],
        ),
        "doas" => ("uCa", &[]),
        "nice" => ("n", &["--adjustment"]),
        "timeout" => ("sk", &["--signal", "--kill-after"]),
        "xargs" => (
            "nILPsdEa",
            &["--max-args", "--max-procs", "--delimiter", "--arg-file"],
        ),
        "time" => ("of", &["--output", "--format"]),
        "exec" => ("a", &[]),
        _ => ("", &[]),
    }
}

/// The rule again from the first word that is not the wrapper's own.
fn wrapper(args: &[Template], name: &str) -> Result<(), String> {
    let (letters, long) = valued(name);
    // `timeout 5 x`: the time first
    let mut before = usize::from(name == "timeout");
    let mut i = 0;
    while let Some(word) = args.get(i) {
        i += 1;
        let text = start(word);
        if text == "--" && !placeholder(word) {
            continue;
        }
        if name == "env" && (text.starts_with("-S") || text.starts_with("--split-string")) {
            // env splits that text into a command line
            let why = crate::tr!("-S의 글을 다시 나눠 읽음", "-S splits its text again");
            return again(args, name, why);
        }
        if text.starts_with("--") {
            i += usize::from(long.contains(&text));
        } else if let Some(cluster) = text.strip_prefix('-') {
            let value = cluster.char_indices().find(|(_, c)| letters.contains(*c));
            i += usize::from(value.is_some_and(|(at, _)| at + 1 == cluster.len()));
        } else if name == "env" && text.contains('=') {
        } else if before > 0 {
            before -= 1;
        } else if placeholder(word) {
            return Err(crate::tr!(
                "{name} 뒤의 프로그램 이름에는 자리표시자를 쓸 수 없음",
                "the program after {name} must have no placeholder"
            ));
        } else {
            return check(&args[i - 1..]);
        }
    }
    Ok(())
}

/// Only after `-File script` is a word just a value.
fn powershell(args: &[Template], name: &str) -> Result<(), String> {
    let switch = |word: &Template| {
        let text = word.literal()?;
        let rest = text.strip_prefix(['-', '/'])?;
        Some(rest.to_lowercase())
    };
    let prefix = |s: &str, of: &str| !s.is_empty() && of.starts_with(s);
    let file = args
        .iter()
        .position(|w| switch(w).is_some_and(|s| prefix(&s, "file")));
    let as_code = |s: String| {
        prefix(&s, "command")
            || prefix(&s, "encodedcommand")
            || s == "ec"
            || s == "cwa"
            || s == "commandwithargs"
    };
    let script = file.filter(|at| {
        let before = &args[..*at];
        !before.iter().any(placeholder)
            && !before.iter().filter_map(switch).any(as_code)
            && args.get(at + 1).is_some_and(|w| !placeholder(w))
    });
    if script.is_some() {
        return Ok(());
    }
    let why = crate::tr!(
        "-File 스크립트가 앞에 없으면 인자를 명령으로 읽음",
        "without -File script before them they are read as commands"
    );
    again(args, name, why)
}

#[cfg(test)]
mod tests;
