//! A crontab as lines (HDIR-326): every byte is kept, and an edit touches
//! only its own line. Pure; see `docs/cron.md`.

use crate::cron_schedule::{Schedule, ScheduleError};

/// Before a job line that hdir switched off. Only at the very start of a
/// line and only before something that reads as a job; any other comment is
/// the user's own.
pub const OFF_MARK: &[u8] = b"#hdir-off# ";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Job,
    Disabled,
    Env,
    Comment,
    Blank,
    Unknown,
}

/// The words of a job line.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Parts<'a> {
    /// Blanks before the schedule.
    pub indent: &'a [u8],
    /// The schedule as written.
    pub schedule: &'a str,
    /// Blanks after the schedule (and the user field, when there is one).
    pub sep: &'a [u8],
    /// The user field of a system crontab.
    pub user: Option<&'a str>,
    /// The rest of the line, `%` and all.
    pub command: &'a [u8],
}

/// A job of the crontab, for the list.
#[derive(Clone, PartialEq, Eq)]
pub struct Entry {
    /// The line's index.
    pub line: usize,
    pub schedule: String,
    pub command: Vec<u8>,
    pub enabled: bool,
    /// The words of the comment line naming the job
    /// ([`Crontab::name_comment`]).
    pub comment: Option<String>,
    /// The `CRON_TZ` in force at this line.
    pub cron_tz: Option<String>,
}

impl std::fmt::Debug for Entry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Entry")
            .field("line", &self.line)
            .field("schedule", &self.schedule)
            .field("enabled", &self.enabled)
            .finish_non_exhaustive()
    }
}

/// What the add and edit form holds.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Draft {
    pub schedule: String,
    pub command: Vec<u8>,
    /// Written above a new job; empty for none. An edit changes it with
    /// [`Crontab::set_comment`].
    pub comment: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditError {
    NotAJob,
    Schedule(ScheduleError),
    EmptyCommand,
    BadCommand,
    BadComment,
    /// The comment would be taken for a job or a setting switched off.
    CommentReadsAsJob,
    /// The comment is the column header, which names no job.
    CommentIsHeader,
    /// The line would not read back as this job (`@daily =x` is a setting).
    NotReadAsJob,
}

/// The next blank-separated word of `b` from `i`: (start, end).
fn word(b: &[u8], i: usize) -> (usize, usize) {
    let start = i + blanks(&b[i..]);
    let end = start
        + b[start..]
            .iter()
            .position(|c| is_blank(*c))
            .unwrap_or(b.len() - start);
    (start, end)
}

fn is_blank(c: u8) -> bool {
    c == b' ' || c == b'\t'
}

/// How many blanks `b` begins with.
fn blanks(b: &[u8]) -> usize {
    b.iter().take_while(|c| is_blank(**c)).count()
}

/// Whether `body` (a line without its ending) is a job line.
pub fn split_job(body: &[u8], with_user: bool) -> Option<Parts<'_>> {
    let (start, mut end) = word(body, 0);
    if matches!(body.get(start), None | Some(b'#')) || env_setting(body).is_some() {
        return None;
    }
    if body[start] != b'@' {
        for _ in 0..4 {
            end = word(body, end).1;
        }
    }
    let schedule = std::str::from_utf8(&body[start..end]).ok()?;
    Schedule::parse(schedule).ok()?;
    let mut rest = end;
    let mut user = None;
    let mut sep_from = end;
    if with_user {
        let (a, b) = word(body, end);
        user = Some(
            std::str::from_utf8(&body[a..b])
                .ok()
                .filter(|u| !u.is_empty())?,
        );
        sep_from = b;
        rest = b;
    }
    let command = rest + blanks(&body[rest..]);
    if command == rest || command == body.len() {
        return None;
    }
    Some(Parts {
        indent: &body[..start],
        schedule,
        sep: &body[sep_from..command],
        user,
        command: &body[command..],
    })
}

pub fn kind(body: &[u8]) -> Kind {
    if let Some(off) = body.strip_prefix(OFF_MARK)
        && split_job(off, false).is_some()
    {
        return Kind::Disabled;
    }
    match body.get(blanks(body)) {
        None => Kind::Blank,
        Some(b'#') => Kind::Comment,
        _ if env_setting(body).is_some() => Kind::Env,
        _ if split_job(body, false).is_some() => Kind::Job,
        _ => Kind::Unknown,
    }
}

/// `NAME=value` as cron reads it.
pub fn env_setting(body: &[u8]) -> Option<(String, String)> {
    let b = &body[blanks(body)..];
    let (name, after) = match *b.first()? {
        b'#' => return None,
        q @ (b'"' | b'\'') => {
            let end = 1 + b[1..].iter().position(|c| *c == q)?;
            (&b[1..end], end + 1)
        }
        _ => {
            let end = b.iter().position(|c| is_blank(*c) || *c == b'=')?;
            (&b[..end], end)
        }
    };
    let eq = after + blanks(&b[after..]);
    if name.is_empty() || b.get(eq) != Some(&b'=') {
        return None;
    }
    let mut value = &b[eq + 1..];
    value = &value[blanks(value)..];
    while value.last().is_some_and(|c| is_blank(*c)) {
        value = &value[..value.len() - 1];
    }
    if let [q @ (b'"' | b'\''), inner @ .., last] = value
        && q == last
    {
        value = inner;
    }
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    Some((text(name), text(value)))
}

impl EditError {
    pub fn message(&self) -> String {
        match self {
            EditError::NotAJob => crate::tr!("작업 줄이 아님", "That line is not a job"),
            EditError::Schedule(e) => e.message(),
            EditError::EmptyCommand => crate::tr!("명령이 비어 있음", "The command is empty"),
            EditError::BadCommand => crate::tr!(
                "명령에 줄바꿈이나 NUL을 넣을 수 없음",
                "A command cannot hold a line break or NUL"
            ),
            EditError::NotReadAsJob => crate::tr!(
                "cron이 이 줄을 작업으로 읽지 않음 (명령이 '='로 시작하면 설정으로 읽힘)",
                "cron would not read this line as the job (a command starting with '=' makes it a setting)"
            ),
            EditError::CommentReadsAsJob => crate::tr!(
                "이 글은 꺼 둔 작업(또는 설정)으로 읽힘. 앞에 글자를 붙이세요",
                "This reads as a disabled job (or a setting); put some text in front"
            ),
            EditError::CommentIsHeader => crate::tr!(
                "crontab의 열 제목 줄은 작업의 주석으로 보지 않음. 다른 글을 쓰세요",
                "A crontab's column header is never a job's comment; write something else"
            ),
            EditError::BadComment => {
                crate::tr!(
                    "주석은 한 줄이어야 하고 제어·보이지 않는 문자를 넣을 수 없음",
                    "A comment is a single line without control or invisible characters"
                )
            }
        }
    }
}

/// How a status line or a failure names a job: by its schedule only. A
/// command may hold a password, and so may a comment (a URL, a note).
pub fn job_label(e: &Entry) -> String {
    e.schedule.clone()
}

/// A comment that is a job or a setting switched off by hand (or a mark of
/// hdir's under another `#`): it may hold a password, so it names nothing.
fn is_commented_out(comment: &str) -> bool {
    let mut text = comment;
    loop {
        let bare = text.trim_start_matches(|c: char| c == '#' || c.is_whitespace());
        let bare = bare.strip_prefix("hdir-off#").unwrap_or(bare);
        if bare.len() == text.len() {
            break;
        }
        text = bare;
    }
    split_job(text.as_bytes(), false).is_some()
        || env_setting(text.as_bytes()).is_some()
        || looks_like_a_job(text)
}

/// By shape, for the schedules hdir cannot read but cron runs (`1~5`, `5-1`,
/// `-5`): an `@word` cron knows, or five words that are each a schedule
/// field, and a sixth.
fn looks_like_a_job(text: &str) -> bool {
    let words: Vec<&str> = text.split_whitespace().take(6).collect();
    let Some(&first) = words.first() else {
        return false;
    };
    // cronie: a `-` before the schedule keeps the job out of the log
    let first = first.strip_prefix('-').unwrap_or(first);
    if first.starts_with('@') {
        // a lone `@word` parses only when it is one of cron's
        return Schedule::parse(first).is_ok();
    }
    words.len() == 6 && is_schedule_field(first) && words[1..5].iter().all(|w| is_schedule_field(w))
}

/// Numbers, `*` and month or day names, joined by `,` `-` `/` `~`. Only `~`
/// may have nothing beside it (cronie's random `~`, `~30`, `10~`).
fn is_schedule_field(word: &str) -> bool {
    const NAMES: [&str; 19] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec", "sun",
        "mon", "tue", "wed", "thu", "fri", "sat",
    ];
    let value = |part: &str| {
        part == "*"
            || !part.is_empty() && part.chars().all(|c| c.is_ascii_digit())
            || NAMES.iter().any(|n| part.eq_ignore_ascii_case(n))
    };
    word.split([',', '/']).all(|range| {
        !range.is_empty()
            && range
                .split('~')
                .all(|side| side.is_empty() || side.split('-').all(value))
    })
}

/// The command split where cron splits it, as written: what is before the
/// first bare `%`, and what is after it. A backslash takes the next
/// character with it, so the `%` of `\\%` is bare and that of `\\\%` is not.
/// Ubuntu's cron and cronie split at the same place.
pub fn percent_raw_split(command: &[u8]) -> (&[u8], Option<&[u8]>) {
    let mut escaped = false;
    for (i, &c) in command.iter().enumerate() {
        if escaped {
            escaped = false;
        } else if c == b'\\' {
            escaped = true;
        } else if c == b'%' {
            return (&command[..i], Some(&command[i + 1..]));
        }
    }
    (command, None)
}

/// A command as cron will run it: what goes to the shell, and what it gets
/// on stdin (`\%` is a percent sign, each bare `%` after the first a newline;
/// cron adds one more at the end). For showing only: nothing is written from
/// this. A `\\` is kept as both characters, which is what cronie does;
/// Ubuntu's cron passes one, so what has a `\\` is shown as written instead.
pub fn percent_split(command: &[u8]) -> (Vec<u8>, Option<Vec<u8>>) {
    let (before, after) = percent_raw_split(command);
    let mut shell = Vec::new();
    let mut escaped = false;
    for &c in before {
        if escaped && c == b'%' {
            shell.pop();
        }
        escaped = !escaped && c == b'\\';
        shell.push(c);
    }
    (shell, after.map(cron_stdin))
}

fn cron_stdin(rest: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut escaped = false;
    for &c in rest {
        let mut c = c;
        if escaped {
            if c != b'%' {
                out.push(b'\\');
            }
        } else if c == b'%' {
            c = b'\n';
        }
        escaped = c == b'\\';
        if !escaped {
            out.push(c);
        }
    }
    if escaped {
        out.push(b'\\');
    }
    out
}

/// A line without its `\n` or `\r\n`.
fn without_ending(line: &[u8]) -> &[u8] {
    match line.strip_suffix(b"\n") {
        Some(l) => l.strip_suffix(b"\r").unwrap_or(l),
        None => line,
    }
}

/// The text of a comment line.
fn comment_text(body: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(&body[blanks(body)..]);
    let text = text.trim_start_matches('#').trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// Whether cron reads `body` as a job of kind `want` with this command.
fn reads_back(body: &[u8], want: Kind, command: &[u8]) -> Result<(), EditError> {
    let job = match want {
        Kind::Disabled => body.strip_prefix(OFF_MARK).unwrap_or(body),
        _ => body,
    };
    if kind(body) == want && split_job(job, false).is_some_and(|p| p.command == command) {
        Ok(())
    } else {
        Err(EditError::NotReadAsJob)
    }
}

/// A draft's schedule with single spaces, after checking all of it.
fn checked(draft: &Draft) -> Result<String, EditError> {
    Schedule::parse(&draft.schedule).map_err(EditError::Schedule)?;
    let c = &draft.command;
    if c.iter().all(|c| is_blank(*c)) {
        return Err(EditError::EmptyCommand);
    }
    if c.iter().any(|c| matches!(c, b'\n' | b'\r' | 0)) {
        return Err(EditError::BadCommand);
    }
    comment_line(&draft.comment)?;
    let words: Vec<&str> = draft.schedule.split_whitespace().collect();
    Ok(words.join(" "))
}

/// The `# text` of what was typed, without an ending; `None` when it is
/// empty. One that would not be read back above a job as its comment (the
/// column header, a job or a setting switched off) is refused.
fn comment_line(typed: &str) -> Result<Option<Vec<u8>>, EditError> {
    if typed.chars().any(crate::search_view::is_unsafe) {
        return Err(EditError::BadComment);
    }
    let text = typed.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let line = format!("# {text}").into_bytes();
    if comment_text(&line).is_some_and(|c| is_column_header(&c)) {
        return Err(EditError::CommentIsHeader);
    }
    let probe = Crontab {
        lines: vec![[&line[..], b"\n"].concat(), b"@daily x\n".to_vec()],
    };
    match probe.name_comment(1) {
        Some(_) => Ok(Some(line)),
        None => Err(EditError::CommentReadsAsJob),
    }
}

/// The lines, each with its own ending.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Crontab {
    lines: Vec<Vec<u8>>,
}

impl std::fmt::Debug for Crontab {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Crontab({} lines)", self.lines.len())
    }
}

impl Crontab {
    pub fn parse(bytes: &[u8]) -> Crontab {
        Crontab {
            lines: bytes
                .split_inclusive(|c| *c == b'\n')
                .map(<[u8]>::to_vec)
                .collect(),
        }
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        self.lines.concat()
    }

    /// [`to_bytes`](Self::to_bytes) with a last newline: `crontab` takes a
    /// file without one, but a line added after it later must not join it.
    pub fn install_bytes(&self) -> Vec<u8> {
        let mut out = self.to_bytes();
        if out.last().is_some_and(|c| *c != b'\n') {
            out.push(b'\n');
        }
        out
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// The line without its ending.
    pub fn body(&self, i: usize) -> Option<&[u8]> {
        self.lines.get(i).map(|l| without_ending(l))
    }

    pub fn entries(&self) -> Vec<Entry> {
        let mut out = Vec::new();
        let mut cron_tz = None;
        for line in 0..self.lines.len() {
            let Some(body) = self.body(line) else {
                continue;
            };
            let kind = kind(body);
            let job = match kind {
                Kind::Job => split_job(body, false),
                Kind::Disabled => split_job(&body[OFF_MARK.len()..], false),
                _ => None,
            };
            if let Some(p) = job {
                out.push(Entry {
                    line,
                    schedule: p.schedule.to_string(),
                    command: p.command.to_vec(),
                    enabled: kind == Kind::Job,
                    comment: self.name_comment(line).map(|(_, text)| text),
                    cron_tz: cron_tz.clone(),
                });
            }
            if kind == Kind::Env
                && let Some((name, value)) = env_setting(body)
                && name == "CRON_TZ"
            {
                cron_tz = (!value.is_empty()).then_some(value);
            }
        }
        out
    }

    /// Append the job (and its comment); the job's line.
    pub fn add(&mut self, draft: &Draft) -> Result<usize, EditError> {
        let schedule = checked(draft)?;
        let command = &draft.command[blanks(&draft.command)..];
        let job = [schedule.as_bytes(), b" ", command].concat();
        reads_back(&job, Kind::Job, command)?;
        let comment = comment_line(&draft.comment)?;
        if let Some(last) = self.lines.last_mut()
            && !last.ends_with(b"\n")
        {
            last.push(b'\n');
        }
        if let Some(text) = comment {
            self.lines.push([&text[..], b"\n"].concat());
        }
        self.lines.push([&job[..], b"\n"].concat());
        Ok(self.lines.len() - 1)
    }

    /// The mark's length and the words of job line `line`.
    fn job(&self, line: usize) -> Result<(usize, Parts<'_>), EditError> {
        let body = self.body(line).ok_or(EditError::NotAJob)?;
        let mark = match kind(body) {
            Kind::Job => 0,
            Kind::Disabled => OFF_MARK.len(),
            _ => return Err(EditError::NotAJob),
        };
        let parts = split_job(&body[mark..], false).ok_or(EditError::NotAJob)?;
        Ok((mark, parts))
    }

    /// Change the schedule and command of a job line. What is unchanged keeps
    /// its bytes; `draft.comment` is not used.
    pub fn replace(&mut self, line: usize, draft: &Draft) -> Result<(), EditError> {
        let (mark, p) = self.job(line)?;
        let schedule = checked(draft)?;
        let same = draft
            .schedule
            .split_whitespace()
            .eq(p.schedule.split_whitespace());
        let command = if draft.command == p.command {
            p.command
        } else {
            &draft.command[blanks(&draft.command)..]
        };
        let old = &self.lines[line];
        let end = &old[without_ending(old).len()..];
        let new = [
            &old[..mark],
            p.indent,
            if same { p.schedule } else { &schedule }.as_bytes(),
            p.sep,
            command,
            end,
        ]
        .concat();
        let want = if mark == 0 { Kind::Job } else { Kind::Disabled };
        reads_back(without_ending(&new), want, command)?;
        self.lines[line] = new;
        Ok(())
    }

    /// Make `typed` the comment of job `line`: only the line naming it is
    /// rewritten or removed, or one is put just above the job. The same words
    /// leave the bytes as they are. The job's line afterwards.
    pub fn set_comment(&mut self, line: usize, typed: &str) -> Result<usize, EditError> {
        self.job(line)?;
        let name = self.name_comment(line);
        if typed == name.as_ref().map_or("", |(_, text)| text) {
            return Ok(line);
        }
        let new = comment_line(typed)?;
        // nor does a stray blank around the same words
        if name.as_ref().is_some_and(|(_, text)| typed.trim() == text) {
            return Ok(line);
        }
        match (name, new) {
            (Some((above, _)), Some(text)) => {
                let old = &self.lines[above];
                let end = &old[without_ending(old).len()..];
                self.lines[above] = [&text[..], end].concat();
            }
            (Some((above, _)), None) => {
                self.lines.remove(above);
                return Ok(above);
            }
            (None, Some(text)) => {
                let end: &[u8] = if self.lines[line].ends_with(b"\r\n") {
                    b"\r\n"
                } else {
                    b"\n"
                };
                self.lines.insert(line, [&text[..], end].concat());
                return Ok(line + 1);
            }
            (None, None) => {}
        }
        Ok(line)
    }

    /// Switch a job off (the mark) or on.
    pub fn toggle(&mut self, line: usize) -> Result<(), EditError> {
        let (mark, _) = self.job(line)?;
        if mark == 0 {
            self.lines[line].splice(0..0, OFF_MARK.iter().copied());
        } else {
            self.lines[line].drain(..mark);
        }
        Ok(())
    }

    pub fn delete(&mut self, line: usize) -> Result<(), EditError> {
        self.job(line)?;
        let name = self.name_comment(line);
        self.lines.remove(line);
        // left behind, it would name the next job
        if let Some((above, _)) = name {
            self.lines.remove(above);
        }
        Ok(())
    }
}

impl Crontab {
    /// The comment line that names job `line`: its line and words.
    /// Not a job or a setting commented out, and not a column header.
    pub fn name_comment(&self, line: usize) -> Option<(usize, String)> {
        let above = line.checked_sub(1)?;
        let body = self.body(above)?;
        if kind(body) != Kind::Comment {
            return None;
        }
        comment_text(body)
            .filter(|c| !is_column_header(c) && !is_commented_out(c))
            .map(|c| (above, c))
    }

    /// The `CRON_TZ` in force after the last line: a job added gets it.
    pub fn cron_tz_at_end(&self) -> Option<String> {
        (0..self.len())
            .filter_map(|i| self.body(i))
            .filter(|b| kind(b) == Kind::Env)
            .filter_map(env_setting)
            .rfind(|(name, _)| name == "CRON_TZ")
            .and_then(|(_, value)| (!value.is_empty()).then_some(value))
    }

    /// The lines hdir cannot read (cron may still run them), for read-only
    /// rows.
    pub fn unreadable(&self) -> Vec<(usize, &[u8])> {
        (0..self.len())
            .filter_map(|i| self.body(i).map(|b| (i, b)))
            .filter(|(_, b)| kind(b) == Kind::Unknown)
            .collect()
    }
}

/// Whether this comment text is the column header Debian puts in a new
/// crontab (or in `/etc/crontab`): it names no job.
pub fn is_column_header(text: &str) -> bool {
    let words: Vec<&str> = text.split_whitespace().collect();
    matches!(
        words[..],
        ["m", "h", "dom", "mon", "dow", "command"]
            | ["m", "h", "dom", "mon", "dow", "user", "command"]
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{Lang, with_lang};

    const SAMPLE: &[u8] = b"# m h  dom mon dow command\n\
MAILTO=\"\"\n\
PATH = /usr/bin:/bin\n\
\n\
# nightly backup\n\
30 2 * * *\t/usr/local/bin/backup '\xed\x95\x9c\xea\xb8\x80 \xed\x8c\x8c\xec\x9d\xbc' \"a b\"  \n\
\x20 @reboot   start-thing\n\
#hdir-off# 0 9 * * 1-5 report\n\
# 0 5 * * * my own commented line\n\
CRON_TZ=Asia/Seoul\n\
*/5 * * * * mail joe%hello\\%\n\
~ * * * * random\n\
junk line\n";

    fn tab(b: &[u8]) -> Crontab {
        Crontab::parse(b)
    }

    fn draft(schedule: &str, command: &str) -> Draft {
        Draft {
            schedule: schedule.into(),
            command: command.into(),
            comment: String::new(),
        }
    }

    fn line_of(c: &Crontab, needle: &str) -> usize {
        (0..c.len())
            .find(|&i| {
                c.body(i)
                    .is_some_and(|b| String::from_utf8_lossy(b).contains(needle))
            })
            .unwrap_or_else(|| panic!("no line with {needle}"))
    }

    /// Every line but `skip` is as before.
    fn others_unchanged(before: &Crontab, after: &Crontab, skip: usize) {
        assert_eq!(before.len(), after.len());
        for i in (0..before.len()).filter(|&i| i != skip) {
            assert_eq!(before.lines[i], after.lines[i], "line {i}");
        }
    }

    #[test]
    fn lines_are_told_apart() {
        use Kind::*;
        let c = tab(SAMPLE);
        let got: Vec<Kind> = (0..c.len()).map(|i| kind(c.body(i).unwrap())).collect();
        assert_eq!(
            got,
            [
                Comment, Env, Env, Blank, Comment, Job, Job, Disabled, Comment, Env, Job, Unknown,
                Unknown
            ]
        );
    }

    #[test]
    fn env_lines_in_their_spellings() {
        for (line, name, value) in [
            ("A=1", "A", "1"),
            ("  A = 1 2 ", "A", "1 2"),
            ("\"A B\"='x y'", "A B", "x y"),
            ("MAILTO=\"\"", "MAILTO", ""),
        ] {
            assert_eq!(
                env_setting(line.as_bytes()),
                Some((name.into(), value.into())),
                "{line}"
            );
        }
        for line in [
            "* * * * * A=1",
            "@daily A=1 cmd",
            "# A=1",
            "",
            "=1",
            "A B=1",
        ] {
            assert_eq!(env_setting(line.as_bytes()), None, "{line}");
        }
    }

    #[test]
    fn a_job_line_is_split_without_losing_a_byte() {
        let p = split_job(b"  */5  *\t* * *  \techo  a  ", false).unwrap();
        assert_eq!(p.indent, b"  ");
        assert_eq!(p.schedule, "*/5  *\t* * *");
        assert_eq!(p.sep, b"  \t");
        assert_eq!(p.command, b"echo  a  ");
        assert_eq!(p.user, None);
        let p = split_job(b"17 * * * * root cd / && run-parts", true).unwrap();
        assert_eq!(
            (p.user, p.command),
            (Some("root"), &b"cd / && run-parts"[..])
        );
        let p = split_job(b"@daily\troot\tx", true).unwrap();
        assert_eq!(
            (p.schedule, p.user, p.command),
            ("@daily", Some("root"), &b"x"[..])
        );
        for bad in [
            "* * * * *",
            "* * * * *   ",
            "@reboot",
            "61 * * * * x",
            "a b c d e f",
        ] {
            assert!(split_job(bad.as_bytes(), false).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn only_the_exact_mark_before_a_job_is_disabled() {
        assert_eq!(kind(b"#hdir-off# 0 5 * * * x"), Kind::Disabled);
        for user in [
            "# 0 5 * * * x",
            "#0 5 * * * x",
            "#hdir-off#0 5 * * * x",
            " #hdir-off# 0 5 * * * x",
            "# hdir-off# 0 5 * * * x",
            "#hdir-off# not a job",
            "#hdir-off# #hdir-off# 0 5 * * * x",
            "##hdir-off# 0 5 * * * x",
        ] {
            assert_eq!(kind(user.as_bytes()), Kind::Comment, "{user}");
        }
    }

    #[test]
    fn entries_carry_comment_state_and_zone() {
        let e = tab(SAMPLE).entries();
        let got: Vec<(&str, bool, Option<&str>, Option<&str>)> = e
            .iter()
            .map(|e| {
                (
                    e.schedule.as_str(),
                    e.enabled,
                    e.comment.as_deref(),
                    e.cron_tz.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                ("30 2 * * *", true, Some("nightly backup"), None),
                ("@reboot", true, None, None),
                ("0 9 * * 1-5", false, None, None),
                ("*/5 * * * *", true, None, Some("Asia/Seoul")),
            ]
        );
        assert_eq!(e[2].command, b"report");
        assert!(e[0].command.ends_with(b"\"a b\"  "));
    }

    #[test]
    fn a_disabled_line_above_is_not_a_comment() {
        let e = tab(b"#hdir-off# 1 * * * * a\n2 * * * * b\n").entries();
        assert_eq!(e[1].comment, None);
    }

    // ---- round trip

    /// A small seeded generator: there is no property-test crate here.
    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }
    }

    fn random_crontab(r: &mut Rng) -> Vec<u8> {
        const PIECES: [&[u8]; 18] = [
            b"* * * * *",
            b"@daily",
            b" ",
            b"\t",
            b"#",
            b"#hdir-off# ",
            b"=",
            b"\"",
            b"'",
            b"%",
            b"\\",
            b"\n",
            b"\r\n",
            b"\r",
            b"cmd",
            "한글".as_bytes(),
            b"\xff\x00",
            b"5",
        ];
        (0..r.below(60))
            .flat_map(|_| PIECES[r.below(PIECES.len())].to_vec())
            .collect()
    }

    #[test]
    fn any_bytes_come_back_as_they_were() {
        let mut r = Rng(0x9e37_79b9_7f4a_7c15);
        for case in 0..3000 {
            let b = random_crontab(&mut r);
            let c = tab(&b);
            assert_eq!(
                c.to_bytes(),
                b,
                "case {case}: {:?}",
                String::from_utf8_lossy(&b)
            );
            c.entries();
        }
        for b in [&b""[..], b"\n", b"\r\n", b"x", b"a\r\nb", b"a\n\n\n"] {
            assert_eq!(tab(b).to_bytes(), b);
        }
    }

    #[test]
    fn switching_twice_gives_the_same_bytes_and_touches_one_line() {
        let mut r = Rng(0x1234_5678_9abc_def1);
        let mut toggled = 0;
        for _ in 0..3000 {
            let before = tab(&random_crontab(&mut r));
            for e in before.entries() {
                let mut c = before.clone();
                c.toggle(e.line).unwrap();
                others_unchanged(&before, &c, e.line);
                assert_eq!(c.entries().len(), before.entries().len());
                c.toggle(e.line).unwrap();
                assert_eq!(c.to_bytes(), before.to_bytes());
                toggled += 1;
            }
        }
        assert!(toggled > 100, "{toggled}");
    }

    // ---- edits

    #[test]
    fn toggle_marks_and_unmarks_the_line_only() {
        let before = tab(SAMPLE);
        let i = line_of(&before, "start-thing");
        let mut c = before.clone();
        c.toggle(i).unwrap();
        assert_eq!(c.body(i).unwrap(), b"#hdir-off#   @reboot   start-thing");
        others_unchanged(&before, &c, i);
        c.toggle(i).unwrap();
        assert_eq!(c.to_bytes(), SAMPLE);
        let j = line_of(&before, "report");
        c.toggle(j).unwrap();
        assert_eq!(c.body(j).unwrap(), b"0 9 * * 1-5 report");
    }

    #[test]
    fn edits_refuse_lines_that_are_not_jobs() {
        let before = tab(SAMPLE);
        for needle in ["MAILTO", "my own", "junk", "~"] {
            let i = line_of(&before, needle);
            let mut c = before.clone();
            assert_eq!(c.toggle(i), Err(EditError::NotAJob), "{needle}");
            assert_eq!(c.delete(i), Err(EditError::NotAJob), "{needle}");
            assert_eq!(c.replace(i, &draft("@daily", "x")), Err(EditError::NotAJob));
            assert_eq!(c, before);
        }
        assert_eq!(tab(b"").toggle(0), Err(EditError::NotAJob));
    }

    #[test]
    fn replacing_with_the_same_values_changes_nothing() {
        let before = tab(SAMPLE);
        assert_eq!(before.entries().len(), 4);
        for e in before.entries() {
            let mut c = before.clone();
            let d = Draft {
                schedule: e.schedule.clone(),
                command: e.command.clone(),
                comment: String::new(),
            };
            c.replace(e.line, &d).unwrap();
            assert_eq!(c.to_bytes(), SAMPLE, "line {}", e.line);
        }
    }

    #[test]
    fn replace_keeps_the_spacing_of_what_did_not_change() {
        let before = tab(b"  1 * * * *\t\told cmd\r\nnext\r\n");
        let mut c = before.clone();
        c.replace(0, &draft("1 * * * *", "new cmd")).unwrap();
        assert_eq!(c.to_bytes(), b"  1 * * * *\t\tnew cmd\r\nnext\r\n");
        c.replace(0, &draft(" 2  * * * * ", "new cmd")).unwrap();
        assert_eq!(c.to_bytes(), b"  2 * * * *\t\tnew cmd\r\nnext\r\n");
    }

    #[test]
    fn replacing_a_disabled_job_leaves_it_disabled() {
        let mut c = tab(b"#hdir-off# 1 * * * * a\n");
        c.replace(0, &draft("@daily", "b")).unwrap();
        assert_eq!(c.to_bytes(), b"#hdir-off# @daily b\n");
    }

    #[test]
    fn new_lines_end_with_lf_and_others_keep_their_bytes() {
        let mut d = draft(" 0  9 * * 1-5 ", "say '안녕 하세요' \"x y\" 100\\%");
        d.comment = "아침 인사".into();
        let want = "# 아침 인사\n0 9 * * 1-5 say '안녕 하세요' \"x y\" 100\\%\n";
        let mut c = tab(b"");
        assert_eq!(c.add(&d), Ok(1));
        assert_eq!(c.to_bytes(), want.as_bytes());
        // an unterminated last line is ended first
        let mut c = tab(b"A=1\r\nB=2");
        c.add(&draft("@daily", "x")).unwrap();
        assert_eq!(c.to_bytes(), b"A=1\r\nB=2\n@daily x\n");
    }

    #[test]
    fn a_draft_that_would_break_the_file_is_refused() {
        let mut c = tab(SAMPLE);
        for (d, want) in [
            (draft("@daily", ""), EditError::EmptyCommand),
            (draft("@daily", "  \t"), EditError::EmptyCommand),
            (draft("@daily", "a\nb"), EditError::BadCommand),
            (draft("@daily", "a\rb"), EditError::BadCommand),
            (draft("@daily", "a\0b"), EditError::BadCommand),
            (
                Draft {
                    comment: "a\n* * * * * evil".into(),
                    ..draft("@daily", "a")
                },
                EditError::BadComment,
            ),
        ] {
            assert_eq!(c.add(&d), Err(want));
        }
        assert!(matches!(
            c.add(&draft("99 * * * *", "a")),
            Err(EditError::Schedule(_))
        ));
        // five more words in the schedule must not spill into the command
        assert!(matches!(
            c.add(&draft("* * * * * rm", "a")),
            Err(EditError::Schedule(_))
        ));
        assert_eq!(c.to_bytes(), SAMPLE);
    }

    #[test]
    fn a_line_cron_would_read_as_something_else_is_refused() {
        // `@daily =x` is the setting `@daily` = `x`
        let mut c = tab(b"1 * * * * a\n");
        let d = draft("@daily", "=x");
        assert_eq!(c.add(&d), Err(EditError::NotReadAsJob));
        assert_eq!(c.replace(0, &d), Err(EditError::NotReadAsJob));
        assert_eq!(c.to_bytes(), b"1 * * * * a\n");
        // after five fields it is just a command
        assert!(c.add(&draft("* * * * *", "=x")).is_ok());
    }

    #[test]
    fn delete_removes_one_line() {
        let mut c = tab(b"# c\n1 * * * * a\n2 * * * * b");
        // with the comment that names it
        c.delete(1).unwrap();
        assert_eq!(c.to_bytes(), b"2 * * * * b");
        c.delete(0).unwrap();
        assert_eq!(c.to_bytes(), b"");
    }

    #[test]
    fn install_bytes_end_with_a_newline() {
        assert_eq!(tab(b"A=1").install_bytes(), b"A=1\n");
        assert_eq!(tab(b"A=1\r\nB=2").install_bytes(), b"A=1\r\nB=2\n");
        assert_eq!(tab(b"A=1\n").install_bytes(), b"A=1\n");
        assert_eq!(tab(b"").install_bytes(), b"");
    }

    #[test]
    fn percent_is_a_newline_unless_escaped() {
        assert_eq!(percent_split(b"a b"), (b"a b".to_vec(), None));
        assert_eq!(
            percent_split(b"mail joe%Hi,%%bye"),
            (b"mail joe".to_vec(), Some(b"Hi,\n\nbye".to_vec()))
        );
        assert_eq!(percent_split(br"date +\%F"), (b"date +%F".to_vec(), None));
    }

    #[test]
    fn a_job_is_never_named_by_its_command() {
        let c = tab(b"# db dump\n0 1 * * * mysqldump -pSECRET\n\n0 2 * * * curl -H tokenSECRET\n");
        let e = c.entries();
        assert_eq!(job_label(&e[0]), "0 1 * * *");
        assert_eq!(job_label(&e[1]), "0 2 * * *");
        assert!(!format!("{e:?}{c:?}").contains("SECRET"));
    }

    #[test]
    fn edit_errors_have_words() {
        let e = EditError::EmptyCommand;
        assert_eq!(with_lang(Lang::Ko, || e.message()), "명령이 비어 있음");
        assert_eq!(with_lang(Lang::En, || e.message()), "The command is empty");
    }

    #[test]
    fn what_hdir_cannot_read_is_listed_for_a_read_only_row() {
        let c = tab(b"# c\nA=1\n\n1~5 * * * * r\n5-1 * * * * x\n-5 * * * * y\njunk\n1 * * * * ok\n#hdir-off# 1~5 * * * * z\n");
        let got: Vec<usize> = c.unreadable().iter().map(|u| u.0).collect();
        assert_eq!(got, [3, 4, 5, 6]);
        assert_eq!(c.unreadable()[0].1, b"1~5 * * * * r");
    }

    #[test]
    fn debians_column_header_is_not_a_job_name() {
        let c = tab(b"# m h  dom mon dow   command\n1 * * * * a\n# real\n2 * * * * b\n");
        let e = c.entries();
        assert_eq!(e[0].comment, None);
        assert_eq!(job_label(&e[0]), "1 * * * *");
        assert_eq!(e[1].comment.as_deref(), Some("real"));
        assert!(is_column_header("m h dom mon dow user\tcommand"));
        assert!(!is_column_header("m h command"));
    }

    #[test]
    fn a_commented_out_line_never_names_the_job_below_it() {
        for (above, secret) in [
            ("# 0 1 * * * mysqldump -pSECRET", "* * * * mysql"),
            ("#0 1 * * * mysqldump -pSECRET", "mysql"),
            ("## @daily curl -H SECRET", "SECRET"),
            ("# # 0 1 * * * x SECRET", "SECRET"),
            ("# #hdir-off# 0 1 * * * x SECRET", "SECRET"),
            ("# MYSQL_PWD=SECRET", "SECRET"),
            // schedules hdir cannot read but cron runs
            ("# 1~5 * * * * mysql -pSECRET", "SECRET"),
            ("#5-1 * * * * x SECRET", "SECRET"),
            ("# -5 9 * * mon x SECRET", "SECRET"),
            ("#hdir-off# 1~5 * * * * x SECRET", "SECRET"),
            ("# @midnight x SECRET", "SECRET"),
            ("# */5 9-17 1,15 jan,feb mon-fri x SECRET", "SECRET"),
            ("#   export_me = 'SECRET'", "SECRET"),
        ] {
            let text = format!("{above}\n5 * * * * new\n");
            let e = tab(text.as_bytes()).entries();
            let label = job_label(&e[0]);
            assert_eq!(label, "5 * * * *", "{above}");
            assert!(!label.contains(secret));
        }
        // words about a job are still its name
        let e = tab("# backup at 3: 모든 DB\n5 * * * * a\n".as_bytes()).entries();
        assert_eq!(job_label(&e[0]), "5 * * * *");
    }

    #[test]
    fn only_the_at_words_cron_knows_read_as_a_job() {
        for name in [
            "reboot", "hourly", "daily", "midnight", "weekly", "monthly", "yearly", "annually",
        ] {
            let text = format!("# @{name} x\n1 * * * * a\n");
            assert_eq!(tab(text.as_bytes()).name_comment(1), None, "{name}");
        }
        for prose in ["@home backup", "@nightly run", "@Daily notes", "@ 3am"] {
            let text = format!("# {prose}\n1 * * * * a\n");
            let got = tab(text.as_bytes()).name_comment(1);
            assert_eq!(got, Some((0, prose.to_string())));
            assert!(
                tab(b"1 * * * * a\n").set_comment(0, prose).is_ok(),
                "{prose}"
            );
        }
    }

    #[test]
    fn a_schedule_field_has_no_empty_part() {
        for prose in [
            "- - - - - ok",
            "1, 2, 3, 4, 5, done",
            "* * * * -- note",
            "* * */ * * x",
            "* * 1- * * x",
            "* * * * mon,,tue x",
            "-- * * * * x",
        ] {
            let text = format!("# {prose}\n1 * * * * a\n");
            let got = tab(text.as_bytes()).name_comment(1);
            assert_eq!(got, Some((0, prose.to_string())));
        }
        // what cron takes, the empty sides of `~` and the `-` of cronie included
        for off in [
            "*/5 1-5 1,2 jan mon x",
            "0-30/5 * * JAN-mar mon-fri x",
            "~ * * * * x",
            "~30 10~ * * * x",
            "0~30/5 * * * * x",
            "-* * * * * x",
            "-*/5 * * * * x",
            "-5 * * * * x",
            "-@reboot /usr/bin/x",
        ] {
            let text = format!("# {off}\n1 * * * * a\n");
            assert_eq!(tab(text.as_bytes()).name_comment(1), None, "{off}");
        }
        // the fields themselves, not only lines hdir reads as a whole job
        for field in [
            "*/5", "0-59/15", "1,2", "JAN-mar", "mon-FRI", "~", "~30", "0~30/5",
        ] {
            assert!(is_schedule_field(field), "{field}");
        }
        for field in ["", "-", "1,", "*/", "1-", "mon,,tue", "--"] {
            assert!(!is_schedule_field(field), "{field:?}");
        }
        assert!(looks_like_a_job("1~5 */5 1-5 JAN mon-FRI x"));
        assert!(looks_like_a_job("-0-59/15 * * * * x"));
    }

    #[test]
    fn the_column_header_as_a_comment_is_refused_for_its_own_reason() {
        let text = b"5 * * * * a\n";
        for typed in ["m h  dom mon dow   command", "m h dom mon dow user command"] {
            let mut c = tab(text);
            let want = Err(EditError::CommentIsHeader);
            assert_eq!(c.set_comment(0, typed), want, "{typed}");
            let d = Draft {
                comment: typed.into(),
                ..draft("@daily", "b")
            };
            assert_eq!(c.add(&d), Err(EditError::CommentIsHeader), "{typed}");
            assert_eq!(c.to_bytes(), text, "{typed}");
        }
        let e = EditError::CommentIsHeader;
        assert!(with_lang(Lang::Ko, || e.message()).contains("열 제목"));
        assert!(with_lang(Lang::En, || e.message()).contains("column header"));
    }

    #[test]
    fn the_cron_tz_a_new_line_would_get() {
        assert_eq!(tab(b"1 * * * * a\n").cron_tz_at_end(), None);
        let c = tab(b"CRON_TZ=Asia/Seoul\n1 * * * * a\n");
        assert_eq!(c.cron_tz_at_end().as_deref(), Some("Asia/Seoul"));
        assert_eq!(tab(b"CRON_TZ=UTC\nCRON_TZ=\n").cron_tz_at_end(), None);
    }

    /// Measured on Ubuntu 24.04 cron and Rocky 9 cronie: where the command
    /// ends and which lines stdin gets are the same on both. (What the shell
    /// gets of a `\\` is not: Ubuntu passes one, Rocky two.)
    #[test]
    fn percent_splits_where_both_crons_split() {
        type Row = (
            &'static [u8],
            &'static [u8],
            Option<&'static [&'static [u8]]>,
        );
        let table: [Row; 7] = [
            (br"a\%b", br"a\%b", None),
            (br"a\\%b", br"a\\", Some(&[b"b"])),
            (br"a\\\%b", br"a\\\%b", None),
            (b"a%b%c", b"a", Some(&[b"b", b"c"])),
            (br"a%b\%c%d", b"a", Some(&[b"b%c", b"d"])),
            (br"a\nb \x", br"a\nb \x", None),
            (br"a\b\\%x\%y", br"a\b\\", Some(&[b"x%y"])),
        ];
        for (command, before, lines) in table {
            let shown = String::from_utf8_lossy(command);
            assert_eq!(percent_raw_split(command).0, before, "{shown}");
            let (shell, stdin) = percent_split(command);
            let got: Option<Vec<&[u8]>> =
                stdin.as_ref().map(|s| s.split(|c| *c == b'\n').collect());
            assert_eq!(got, lines.map(<[_]>::to_vec), "{shown}");
            assert_eq!(percent_raw_split(command).1.is_some(), lines.is_some());
            // without a `\\` both pass the same command
            if !command.windows(2).any(|w| w == br"\\") && lines.is_none() {
                let want: &[u8] = if command == br"a\%b" { b"a%b" } else { command };
                assert_eq!(shell, want, "{shown}");
            }
        }
    }

    #[test]
    fn no_change_rewrites_a_command() {
        let text: &[u8] = b"1 * * * * a\\\\%b\\%c%d \xff\n2 * * * * a\\\\\\%b\n";
        let mut c = tab(text);
        let e = c.entries();
        // the schedule alone, with the command as the draft has it
        let draft = Draft {
            schedule: "5 * * * *".into(),
            command: e[0].command.clone(),
            comment: String::new(),
        };
        c.replace(0, &draft).unwrap();
        c.toggle(1).unwrap();
        let want: &[u8] = b"5 * * * * a\\\\%b\\%c%d \xff\n#hdir-off# 2 * * * * a\\\\\\%b\n";
        assert_eq!(c.to_bytes(), want);
        c.toggle(1).unwrap();
        c.delete(0).unwrap();
        assert_eq!(c.install_bytes(), b"2 * * * * a\\\\\\%b\n");
    }

    #[test]
    fn a_comment_never_names_a_job() {
        let e = tab(b"# https://u:SECRET@host/hook\n1 * * * * a\n").entries();
        assert_eq!(job_label(&e[0]), "1 * * * *");
        assert!(e[0].comment.is_some(), "the list still shows it");
    }

    #[test]
    fn only_the_comment_that_names_a_job_goes_with_it() {
        for (above, goes) in [
            ("# backup", true),
            ("# 0 1 * * * old job", false),
            ("# A=1", false),
            ("# m h  dom mon dow   command", false),
            ("#hdir-off# 1 * * * * off", false),
            ("B=2", false),
            ("", false),
        ] {
            let text = format!("# keep\n\n{above}\n5 * * * * x\n9 * * * * y\n");
            let mut c = tab(text.as_bytes());
            let found = c.name_comment(3);
            assert_eq!(found.is_some(), goes, "{above}");
            c.delete(3).unwrap();
            let kept = if goes {
                "# keep\n\n9 * * * * y\n".to_string()
            } else {
                format!("# keep\n\n{above}\n9 * * * * y\n")
            };
            assert_eq!(c.to_bytes(), kept.as_bytes(), "{above}");
        }
    }

    fn commented(text: &[u8], line: usize, comment: &str) -> (Vec<u8>, usize) {
        let mut c = tab(text);
        let at = c.set_comment(line, comment).unwrap();
        (c.to_bytes(), at)
    }

    #[test]
    fn set_comment_adds_changes_and_removes_only_the_line_above() {
        // added above the first line; the job moves down
        let got = commented(b"1 * * * * a", 0, "  백업 'x' \"y\" ");
        assert_eq!(got, ("# 백업 'x' \"y\"\n1 * * * * a".into(), 1));
        let two = b"# keep\n# old\n1 * * * * a%b \xff\n";
        let got = commented(two, 2, "new");
        assert_eq!(got, (b"# keep\n# new\n1 * * * * a%b \xff\n".to_vec(), 2));
        // the lines further up are not touched
        let got = commented(two, 2, "  ");
        assert_eq!(got, (b"# keep\n1 * * * * a%b \xff\n".to_vec(), 1));
        // the line keeps its ending, and a disabled job takes one too
        let got = commented(b"# old\r\n#hdir-off# 1 * * * * a\n", 1, "new");
        assert_eq!(got.0, b"# new\r\n#hdir-off# 1 * * * * a\n");
        assert_eq!(tab(b"A=1\n").set_comment(0, "x"), Err(EditError::NotAJob));
    }

    #[test]
    fn a_new_comment_goes_between_the_job_and_a_line_that_is_not_its_comment() {
        for above in [
            "# 0 * * * * cmd",
            "# @daily rm x",
            "# A=1",
            "B=2",
            "#hdir-off# 1 * * * * off",
            "# m h  dom mon dow   command",
            "#",
            "",
            "# about the file\n",
        ] {
            let text = format!("{above}\n5 * * * * x\n");
            let line = tab(text.as_bytes()).len() - 1;
            let got = commented(text.as_bytes(), line, "new");
            let want = format!("{above}\n# new\n5 * * * * x\n");
            assert_eq!(got, (want.into_bytes(), line + 1), "{above:?}");
            // emptied: there was none, so nothing goes
            let got = commented(text.as_bytes(), line, "");
            assert_eq!(got, (text.clone().into_bytes(), line), "{above:?}");
        }
    }

    #[test]
    fn an_unchanged_comment_keeps_its_bytes() {
        for text in [
            &b"##no space  \n1 * * * * a\n"[..],
            b"   #\tindented\n1 * * * * a\n",
            b"# a\tb \x1b[31m\n1 * * * * a\n",
            b"# \xff\xfe\n1 * * * * a\n",
        ] {
            let name = tab(text).name_comment(1).unwrap().1;
            assert_eq!(commented(text, 1, &name), (text.to_vec(), 1));
            // a stray blank in the field changes nothing
            if !name.contains(char::is_control) {
                let spaced = format!(" {name} ");
                assert_eq!(commented(text, 1, &spaced), (text.to_vec(), 1));
            }
        }
    }

    #[test]
    fn a_comment_with_a_line_break_or_control_character_is_refused() {
        let text = b"# old\n1 * * * * a\n";
        for bad in ["a\n* * * * * evil", "a\r", "a\0", "a\x1b[2J", "a\tb", "x\n"] {
            let mut c = tab(text);
            assert_eq!(c.set_comment(1, bad), Err(EditError::BadComment), "{bad:?}");
            assert_eq!(c.to_bytes(), text);
            let d = Draft {
                comment: bad.into(),
                ..draft("@daily", "a")
            };
            assert_eq!(c.add(&d), Err(EditError::BadComment), "{bad:?}");
        }
    }

    #[test]
    fn a_comment_that_would_read_as_a_job_or_a_setting_is_refused() {
        let text = b"# old\n5 * * * * a\n";
        for typed in [
            "0 * * * * rm x",
            "  @reboot rm x",
            "hdir-off# 1 * * * * rm x",
            "#hdir-off# 1 * * * * rm x",
            "## @daily x",
            "PATH=/tmp",
            "1~5 * * * * x",
        ] {
            let mut c = tab(text);
            let want = Err(EditError::CommentReadsAsJob);
            assert_eq!(c.set_comment(1, typed), want, "{typed}");
            let d = Draft {
                comment: typed.into(),
                ..draft("@daily", "b")
            };
            assert_eq!(c.add(&d), Err(EditError::CommentReadsAsJob), "{typed}");
            assert_eq!(c.to_bytes(), text, "{typed}");
        }
        for typed in ["backup at 3", "run: 0 * * * *", "- PATH=/tmp", ""] {
            assert!(tab(text).set_comment(1, typed).is_ok(), "{typed}");
        }
    }

    #[test]
    fn prose_that_starts_with_a_number_is_a_comment() {
        for prose in [
            "5 apples and 3 pears today",
            "3 times a day sync all mailboxes",
            "2 * 3 is six, see the note",
        ] {
            let text = format!("# {prose}\n1 * * * * a\n");
            let got = tab(text.as_bytes()).name_comment(1);
            assert_eq!(got, Some((0, prose.to_string())));
            // and can be typed
            assert!(
                tab(b"1 * * * * a\n").set_comment(0, prose).is_ok(),
                "{prose}"
            );
        }
    }

    #[test]
    fn a_job_switched_off_by_hand_is_still_no_comment() {
        for off in [
            "@reboot x",
            "0 9 * * mon-fri x",
            "0 0 1 jan,feb sun x",
            "*/5 9-17 1,15 JAN-MAR MON x",
            // cron may run these; hdir cannot read them
            "1~5 * * * * x",
            "5-1 * * * * x",
            "-5 9 * * mon x",
            "5/10 * * * * x",
        ] {
            let text = format!("# {off}\n1 * * * * a\n");
            assert_eq!(tab(text.as_bytes()).name_comment(1), None, "{off}");
        }
        // hdir's own mark: a row of the list, to be switched on
        let e = tab(b"#hdir-off# @reboot x\n#hdir-off# 0 9 * jan mon-fri y\n").entries();
        assert_eq!(e.iter().filter(|e| !e.enabled).count(), 2);
    }

    #[test]
    fn a_new_comment_ends_as_its_job_s_line_does() {
        let got = commented(b"A=1\r\n1 * * * * a\r\n", 1, "new");
        assert_eq!(got.0, b"A=1\r\n# new\r\n1 * * * * a\r\n");
    }

    #[test]
    fn a_comment_with_a_character_that_hides_or_reorders_text_is_refused() {
        for bad in [
            "a\u{2028}b",
            "a\u{2029}b",
            "\u{202e}x",
            "x\u{2066}",
            "\u{feff}x",
            "a\u{200d}b",
        ] {
            let mut c = tab(b"1 * * * * a\n");
            assert_eq!(c.set_comment(0, bad), Err(EditError::BadComment), "{bad:?}");
        }
    }

    #[test]
    fn only_a_comment_that_names_a_job_is_its_entry_s_comment() {
        let text =
            b"# 0 1 * * * x SECRET\n1 * * * * a\n# A=SECRET\n2 * * * * b\n# real\n\n3 * * * * c\n";
        let comments: Vec<_> = tab(text).entries().into_iter().map(|e| e.comment).collect();
        assert_eq!(comments, [None, None, None]);
    }
}
