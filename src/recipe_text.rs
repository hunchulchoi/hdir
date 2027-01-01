//! What a recipe is shown as (HDIR-571, docs/recipes.md §3 and §6): the steps
//! in a line each, and all of the preview. No drawing.

use crate::compare_view::{sanitize, sanitize_upto};
use crate::i18n::t;
use crate::recipe_plan::{Found, Look, Values};
use crate::recipe_run::{Do, Planned};
use crate::recipe_sync::Counts;
use crate::recipes::{Check, Log, Part, Place, Recipe, Step, Template, Var, time_text};
use crate::services::Scope;

/// Why nothing is run on a server: nobody can tell where it is.
pub fn no_address() -> &'static str {
    t(
        "서버의 주소를 확인하지 못함",
        "the address of the server could not be found out",
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Plain,
    /// A step, or a name.
    Head,
    Dim,
    /// Why it cannot run, a production server.
    Red,
}

pub type Row = (Tone, String);

/// What the example in [`starter`] stands behind.
const COMMENT: &str = "#  ";

const EXAMPLE: &str = r#"[[recipes]]
name = "app"
server = "web-1"
base = "~/work/app"
ask = { version = "version" }

[[recipes.steps]]
run = "./gradlew bootJar"
where = "local"
timeout = "5m"

[[recipes.steps]]
copy = "build/libs/app-*.jar"
to = "/opt/app/releases"

[[recipes.steps]]
run = 'ln -sfn "/opt/app/releases/$HDIR_FILE" /opt/app/app.jar'
where = "remote"
timeout = "30s"

[[recipes.steps]]
service = "app.service"
action = "restart"

[[recipes.steps]]
check = { url = "http://127.0.0.1:8080/health" }
timeout = "60s"

[[recipes.steps]]
log = { unit = "app.service" }
"#;

/// The recipe's file before there is one: an example, all of it a comment.
pub fn starter() -> String {
    let head = t(
        "# hdir 배포 레시피. 아래 예에서 쓸 줄의 맨 앞 \"#  \"를 지우고 고쳐 쓰세요.\n\
         # server는 ~/.ssh/config의 별칭이나 [[servers]]의 name입니다.\n\
         # 명령에서 값은 \"$HDIR_VERSION\", \"$HDIR_FILE\", \"$HDIR_DATE\"로 읽습니다.\n#\n",
        "# hdir deploy recipes. Take the \"#  \" off the lines you want to use, and change them.\n\
         # server is an alias of ~/.ssh/config or the name of a [[servers]] entry.\n\
         # A command reads the values as \"$HDIR_VERSION\", \"$HDIR_FILE\", \"$HDIR_DATE\".\n#\n",
    );
    let mut out = head.to_string();
    for line in EXAMPLE.lines() {
        out.push_str(format!("{COMMENT}{line}").trim_end());
        out.push('\n');
    }
    out
}

/// Where the recipe runs, as the preview says it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// `user@host:port`, as ssh says it.
    /// Empty: ssh did not say.
    pub address: String,
    pub prod: bool,
}

/// `text` as it is written in the file.
fn written(text: &Template) -> String {
    let part = |p: &Part| match p {
        Part::Text(text) => text.clone(),
        Part::Var(Var::File) => "{file}".into(),
        Part::Var(Var::Date) => "{date}".into(),
        Part::Var(Var::Ask(name)) => format!("{{{name}}}"),
    };
    text.0.iter().map(part).collect()
}

/// The first line of a command.
fn first_line(command: &str) -> String {
    let mut lines = command.lines().map(str::trim).filter(|l| !l.is_empty());
    let first = lines.next().unwrap_or_default();
    match lines.next() {
        Some(_) => format!("{first} …"),
        None => first.into(),
    }
}

fn place(place: Place) -> &'static str {
    match place {
        Place::Local => t("이 컴퓨터에서 실행", "run here"),
        Place::Remote => t("서버에서 실행", "run on the server"),
    }
}

/// The names of `files`, a few of them.
fn names(files: &[Found]) -> String {
    const NAMED: usize = 3;
    let name = |f: &Found| f.path.file_name().map(|n| n.to_string_lossy().into_owned());
    let some: Vec<String> = files.iter().take(NAMED).filter_map(name).collect();
    match files.len().saturating_sub(NAMED) {
        0 => some.join(", "),
        more => crate::tr!("{} 외 {more}개", "{} and {more} more", some.join(", ")),
    }
}

/// What kind of step it is: nothing of what is written in it.
pub fn step_word(step: &Step) -> &'static str {
    key_word(step_key(step)).unwrap_or_default()
}

/// The same as it is written into the journal.
pub fn step_key(step: &Step) -> &'static str {
    match step {
        Step::Copy { .. } => "copy",
        Step::Sync { .. } => "sync",
        Step::Run { place, .. } => match place {
            Place::Local => "run_here",
            Place::Remote => "run",
        },
        Step::Service { .. } => "service",
        Step::Docker { .. } => "docker",
        Step::Check { .. } => "check",
        Step::Confirm(_) => "confirm",
        Step::Log(..) => "log",
    }
}

/// The word for a [`step_key`].
pub fn key_word(key: &str) -> Option<&'static str> {
    Some(match key {
        "copy" => t("올리기", "send"),
        "sync" => t("맞추기", "sync"),
        "run_here" => place(Place::Local),
        "run" => place(Place::Remote),
        "service" => t("서비스", "service"),
        "docker" => t("컨테이너", "container"),
        "check" => t("확인", "check"),
        "confirm" => t("묻기", "ask"),
        "log" => t("로그", "log"),
        _ => return None,
    })
}

/// What a recipe calls an action on a container.
fn docker_word(op: crate::docker::Op) -> &'static str {
    let words = crate::recipes::DOCKER_OPS;
    words
        .iter()
        .find(|(_, o)| *o == op)
        .map_or("", |(word, _)| word)
}

/// `step` in one line, with the values where they are known.
pub fn step_line(step: &Step, planned: Option<&Planned>) -> String {
    let known = planned.and_then(|p| p.what.as_ref().ok());
    let text = match step {
        Step::Copy { from, to, .. } => {
            let (from, to) = match known {
                Some(Do::Copy { to, shown, .. }) => {
                    let files = shown.as_deref().map(names);
                    let to = to.to_string_lossy().into_owned();
                    (files.unwrap_or_else(|| written(from)), to)
                }
                _ => (written(from), written(to)),
            };
            format!("{} {from} → {to}", t("올리기", "send"))
        }
        Step::Sync { from, to, .. } => {
            let (from, to) = match known {
                Some(Do::Sync { sync, .. }) => (
                    sync.from.to_string_lossy().into_owned(),
                    sync.to.to_string_lossy().into_owned(),
                ),
                _ => (written(from), written(to)),
            };
            format!("{} {from} → {to}", t("맞추기", "sync"))
        }
        Step::Run {
            command, place: at, ..
        } => format!("{}: {}", place(*at), first_line(command)),
        Step::Service { unit, op, .. } => {
            let unit = match known {
                Some(Do::Service { unit, .. }) => unit.clone(),
                _ => written(unit),
            };
            format!("{} {unit} {}", t("서비스", "service"), op.word())
        }
        Step::Docker { name, op } => {
            let name = match known {
                Some(Do::Docker { name, .. }) => name.clone(),
                _ => written(name),
            };
            format!("{} {name} {}", t("컨테이너", "container"), docker_word(*op))
        }
        Step::Confirm(text) => {
            let text = match known {
                Some(Do::Confirm(text)) => text.clone(),
                _ => written(text),
            };
            format!("{}: {text}", t("묻기", "ask"))
        }
        Step::Check { check, .. } => {
            let what = match (check, known) {
                (_, Some(Do::CheckUrl { url, .. })) => url.clone(),
                (Check::Url(url), _) => written(url),
                (Check::Port(port), _) => crate::tr!("포트 {port}", "port {port}"),
                (Check::Command(command), _) => first_line(command),
            };
            format!("{} {what}", t("확인", "check"))
        }
        Step::Log(log) => {
            let what = match (log, known) {
                (_, Some(Do::LogUnit { unit, .. })) => unit.clone(),
                (_, Some(Do::LogPath(path))) => path.to_string_lossy().into_owned(),
                (Log::Unit { unit, .. }, _) => written(unit),
                (Log::Path(path), _) => written(path),
            };
            format!("{} {what}", t("로그 따라가기", "follow the log"))
        }
    };
    sanitize(&text)
}

/// A file with what tells it from another of the same name.
fn file_row(f: &Found) -> String {
    let name = f.path.file_name().unwrap_or_default().to_string_lossy();
    let size = crate::ui::human_size(f.len);
    let when = (f.modified)
        .and_then(|m| crate::clock::local(crate::clock::unix_secs(m)))
        .map(|at| format!(" · {} {}", at.short_date(), at.short_time()));
    format!("{name} · {}{}", size.trim(), when.unwrap_or_default())
}

/// How many files of a copy are named.
const FILES: usize = 20;

fn files_rows(look: &Look, out: &mut Vec<Row>) {
    for f in look.files.iter().take(FILES) {
        out.push((Tone::Plain, sanitize(&format!("     {}", file_row(f)))));
    }
    if let more @ 1.. = look.files.len().saturating_sub(FILES) {
        out.push((
            Tone::Dim,
            crate::tr!("     외 {more}개", "     and {more} more"),
        ));
    }
    if let (n @ 1.., false) = (look.outside, look.files.is_empty()) {
        out.push((
            Tone::Red,
            crate::tr!(
                "     폴더 밖으로 나가는 링크 {n}개는 따라가지 않음",
                "     {n} links that lead out of the folder are not followed"
            ),
        ));
    }
}

/// What a `sync` would do.
fn sync_rows(counts: &Counts, out: &mut Vec<Row>) {
    let named = |names: &[Vec<u8>], tone: Tone, out: &mut Vec<Row>| {
        let name = |n: &Vec<u8>| {
            (
                tone,
                sanitize(&format!("       {}", String::from_utf8_lossy(n))),
            )
        };
        out.extend(names.iter().take(FILES).map(name));
    };
    let more = |n: usize, tone: Tone, out: &mut Vec<Row>| {
        if n > 0 {
            let text = crate::tr!("       외 {n}개", "       and {n} more");
            out.push((tone, text));
        }
    };
    let (new, changed, gone) = (counts.new, counts.changed, counts.gone.len());
    let replaced = counts.replaced.len();
    if new + changed + gone == 0 {
        let text = t("바뀔 것이 없음", "nothing would change");
        out.push((Tone::Plain, format!("     {text}")));
        return;
    }
    if new + changed > 0 {
        let size = crate::ui::human_size(counts.bytes);
        let size = size.trim();
        let text = crate::tr!(
            "     새로 {new}개 · 바뀜 {changed}개 · {size}",
            "     {new} new · {changed} changed · {size}"
        );
        out.push((Tone::Plain, text));
    }
    named(&counts.some, Tone::Plain, out);
    more(new + changed - counts.some.len(), Tone::Dim, out);
    if gone > 0 {
        let text = crate::tr!(
            "     서버에서 지움: {gone}개",
            "     Deleted on the server: {gone}"
        );
        out.push((Tone::Red, text));
        named(&counts.gone, Tone::Red, out);
        more(gone.saturating_sub(FILES), Tone::Red, out);
    }
    if replaced > 0 {
        let text = crate::tr!(
            "     같은 이름의 다른 것(링크, 파일)이 있어 지우고 바꿈: {replaced}개",
            "     Deleted for something else of that name (a link, a file): {replaced}"
        );
        out.push((Tone::Red, text));
        named(&counts.replaced, Tone::Red, out);
        more(replaced.saturating_sub(FILES), Tone::Red, out);
    }
}

/// What stands below the line of a step.
fn step_rows(step: &Step, planned: Option<&Planned>, out: &mut Vec<Row>) {
    let whole = |command: &str, out: &mut Vec<Row>| {
        // (a command of one line stands in the line of the step)
        let lines: Vec<&str> = command.lines().collect();
        if lines.len() > 1 {
            let row = |l: &&str| (Tone::Plain, sanitize(&format!("     {l}")));
            out.extend(lines.iter().map(row));
        }
    };
    let limit = |text: String, out: &mut Vec<Row>| out.push((Tone::Dim, format!("     {text}")));
    match step {
        Step::Copy { .. } => {
            let what = planned.and_then(|p| p.what.as_ref().ok());
            if matches!(what, Some(Do::Copy { shown: None, .. }))
                && planned.is_some_and(|p| p.stop.is_none())
            {
                let later = t("실행할 때 찾음", "looked for when it runs");
                let now = t("지금 있는 것", "there now");
                let is_any = planned
                    .and_then(|p| p.found.as_ref())
                    .is_some_and(|l| !l.files.is_empty());
                let text = match is_any {
                    true => format!("{later} · {now}:"),
                    false => later.to_string(),
                };
                limit(text, out);
            }
            if let Some(look) = planned.and_then(|p| p.found.as_ref()) {
                files_rows(look, out);
            }
        }
        Step::Sync { delete, .. } => {
            let later = t("실행할 때 셈", "counted when it runs");
            match planned {
                Some(p) if p.stop.is_some() => return,
                Some(Planned {
                    counted: Some(Ok(counts)),
                    ..
                }) => sync_rows(counts, out),
                Some(Planned {
                    counted: Some(Err(why)),
                    ..
                }) => limit(format!("{later} ({})", sanitize(why)), out),
                Some(Planned { what: Err(_), .. }) => limit(later.into(), out),
                _ => {
                    let text = t(
                        "서버에 연결한 뒤에 셈",
                        "counted when the server is connected",
                    );
                    limit(text.into(), out);
                }
            }
            let text = match delete {
                true => t(
                    "실행할 때 다시 셈 · 미리보기에 없던 것을 지우게 되면 먼저 물음",
                    "counted again when it runs · asks before it deletes what is not shown here",
                ),
                false => t(
                    "실행할 때 다시 셈 · 서버에만 있는 것은 그대로 둠",
                    "counted again when it runs · what only the server has stays",
                ),
            };
            limit(text.into(), out);
        }
        Step::Run {
            command,
            timeout,
            secret,
            ..
        } => {
            whole(command, out);
            let time = time_text(*timeout);
            limit(crate::tr!("길어도 {time}", "{time} at most"), out);
            let known = planned.and_then(|p| p.what.as_ref().ok());
            for name in secret {
                if matches!(known, Some(Do::Run { secrets, .. }) if secrets.is_short(name)) {
                    let text = crate::tr!(
                        "     비밀 값 {name}: 너무 짧아 출력에 나오면 가리지 못함",
                        "     secret {name}: too short to be hidden where a command writes it"
                    );
                    out.push((Tone::Red, text));
                } else {
                    let text = crate::tr!(
                        "비밀 값 {name}: 화면과 기록에 나오지 않음",
                        "secret {name}: never shown nor recorded"
                    );
                    limit(text, out);
                }
            }
        }
        Step::Service { scope, .. } => {
            if *scope == Scope::User {
                limit(t("사용자 서비스", "a user service").into(), out);
            }
        }
        Step::Check {
            check,
            timeout,
            every,
        } => {
            if let Check::Command(command) = check {
                whole(command, out);
            }
            let (time, every) = (time_text(*timeout), time_text(*every));
            let text = crate::tr!(
                "{every}마다, 길어도 {time}",
                "every {every}, {time} at most"
            );
            limit(text, out);
        }
        Step::Docker { .. } | Step::Confirm(_) | Step::Log(_) => {}
    }
}

/// All that is shown before the run. `target`: `None` when the server is not
/// connected.
pub fn preview_rows(
    recipe: &Recipe,
    target: Option<&Target>,
    values: &Values,
    plan: &[Planned],
) -> Vec<Row> {
    let mut out = Vec::new();
    let named = |name: &str, text: &str| sanitize(&format!(" {name}: {text}"));
    let server = match target {
        Some(at) if at.address.is_empty() => format!("{} ({})", recipe.server, no_address()),
        Some(at) => format!("{} ({})", recipe.server, at.address),
        None => {
            let not = t("연결되어 있지 않음", "not connected");
            format!("{} ({not})", recipe.server)
        }
    };
    out.push((Tone::Head, named(t("서버", "Server"), &server)));
    if target.is_some_and(|at| at.prod) {
        let text = t(
            " 운영 서버 (prod = true)",
            " A production server (prod = true)",
        );
        out.push((Tone::Red, text.into()));
    }
    let base = crate::ui::tilde_path(&recipe.base);
    out.push((Tone::Plain, named(t("폴더", "Folder"), &base)));
    for (i, step) in recipe.steps.iter().enumerate() {
        let planned = plan.get(i);
        let line = step_line(step, planned);
        out.push((Tone::Head, format!(" {}. {line}", i + 1)));
        step_rows(step, planned, &mut out);
        if let Some(why) = planned.and_then(|p| p.stop.as_ref()) {
            out.push((Tone::Red, format!("     {}", sanitize(why))));
        }
    }
    let head = t(
        " 명령이 읽는 값 (환경 변수)",
        " What the commands read (environment)",
    );
    out.push((Tone::Head, head.into()));
    for (name, value) in values.env() {
        if name != Var::File.env() {
            let value = sanitize_upto(&value.to_string_lossy(), 200);
            out.push((Tone::Plain, format!("     {name} = {value}")));
        }
    }
    if recipe
        .steps
        .iter()
        .any(|s| matches!(s, Step::Copy { many: false, .. }))
    {
        let what = t("올린 파일의 이름", "the name of the file sent");
        let text = format!("     {} = {what}", Var::File.env());
        out.push((Tone::Dim, text));
    }
    out
}

#[cfg(test)]
#[path = "recipe_text_tests.rs"]
mod tests;
