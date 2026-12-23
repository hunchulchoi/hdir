//! Editing one `Host` block of an ssh config (HDIR-307). Pure: text in, text
//! out. Only the lines of that block change; every other byte stays.
//!
//! Which lines are a block's own: the `Host` line, everything up to the last
//! setting before the next `Host` or `Match`, and the comments indented below
//! that setting with no blank line between. Any other comment above the next
//! header belongs to that one. Deleting a block also removes the blank lines
//! after it.

/// What the form edits. An empty value is a setting that is not written.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Fields {
    pub name: String,
    pub address: String,
    pub user: String,
    pub port: String,
    pub key: String,
}

/// Why a block is left to the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refuse {
    /// Several names, or a pattern beside the name.
    Several,
    Include,
    Repeated,
    Duplicate,
    Unclear,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    /// The `Host` line, from 1.
    pub line: usize,
    pub fields: Fields,
    pub refuse: Option<Refuse>,
}

const BOM: &str = "\u{feff}";

/// The keywords of the form, in the order of [`Fields`] after the name.
const KEYS: [&str; 4] = ["HostName", "User", "Port", "IdentityFile"];

/// One line, without its ending, split as OpenSSH's `argv_split` does.
#[derive(Debug, Default)]
struct Parsed {
    indent: usize,
    /// Lower case; empty for a blank or comment line.
    keyword: String,
    /// Each value and the bytes it was written in.
    args: Vec<(String, usize, usize)>,
    comment: bool,
    /// A quote that is never closed, or a keyword in quotes.
    unclear: bool,
}

fn parse(line: &str) -> Parsed {
    let blanks = [' ', '\t'];
    let start = line.len() - line.trim_start_matches(blanks).len();
    let mut p = Parsed {
        indent: start,
        ..Parsed::default()
    };
    let rest = &line[start..];
    if rest.is_empty() {
        return p;
    }
    if rest.starts_with('#') {
        p.comment = true;
        return p;
    }
    let end = rest.find([' ', '\t', '=']).unwrap_or(rest.len());
    p.keyword = rest[..end].to_ascii_lowercase();
    p.unclear = p.keyword.contains(['"', '\'']);
    let after = rest[end..].trim_start_matches(blanks);
    let after = after
        .strip_prefix('=')
        .unwrap_or(after)
        .trim_start_matches(blanks);
    let base = line.len() - after.len();
    let mut chars = after.char_indices().peekable();
    while let Some(&(from, c)) = chars.peek() {
        if c == ' ' || c == '\t' {
            chars.next();
            continue;
        }
        if c == '#' {
            break;
        }
        let (mut value, mut quote, mut to) = (String::new(), None, after.len());
        while let Some(&(at, c)) = chars.peek() {
            if quote.is_none() && (c == ' ' || c == '\t') {
                to = at;
                break;
            }
            chars.next();
            if c == '\\' {
                match chars.peek() {
                    Some(&(_, n @ ('"' | '\'' | '\\'))) => {
                        value.push(n);
                        chars.next();
                    }
                    Some(&(_, ' ')) if quote.is_none() => {
                        value.push(' ');
                        chars.next();
                    }
                    _ => value.push('\\'),
                }
            } else if quote == Some(c) {
                quote = None;
            } else if quote.is_none() && (c == '"' || c == '\'') {
                quote = Some(c);
            } else {
                value.push(c);
            }
        }
        p.unclear |= quote.is_some();
        p.args.push((value, base + from, base + to));
    }
    p
}

/// `value` as it is written after a keyword.
fn quoted(value: &str) -> String {
    // (a `=` first would be taken for the one after the keyword)
    let quote =
        value.is_empty() || value.starts_with('=') || value.contains([' ', '\t', '#', '"', '\'']);
    let mut out = String::new();
    let mut chars = value.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => out.push_str("\\\""),
            // only a backslash that would be read as an escape is doubled
            '\\' => match chars.peek() {
                Some('\\' | '"' | '\'') => out.push_str("\\\\"),
                None if quote => out.push_str("\\\\"),
                _ => out.push('\\'),
            },
            c => out.push(c),
        }
    }
    if quote { format!("\"{out}\"") } else { out }
}

fn body(line: &str) -> &str {
    line.trim_end_matches(['\n', '\r'])
}

/// The BOM, and the lines with their endings.
fn split(text: &str) -> (&'static str, Vec<String>) {
    let (bom, text) = match text.strip_prefix(BOM) {
        Some(rest) => (BOM, rest),
        None => ("", text),
    };
    (
        bom,
        text.split_inclusive('\n').map(str::to_string).collect(),
    )
}

fn parsed(lines: &[String]) -> Vec<Parsed> {
    lines.iter().map(|l| parse(body(l))).collect()
}

fn header(p: &Parsed) -> bool {
    p.keyword == "host" || p.keyword == "match"
}

fn blank(p: &Parsed) -> bool {
    p.keyword.is_empty() && !p.comment
}

fn wildcard(s: &str) -> bool {
    s.contains(['*', '?', '!'])
}

/// The first `Host` block that names `name`: its header and its end.
fn span(p: &[Parsed], name: &str) -> Option<(usize, usize)> {
    let head = p
        .iter()
        .position(|l| l.keyword == "host" && l.args.iter().any(|a| a.0 == name))?;
    let next = (head + 1..p.len()).find(|&i| header(&p[i]));
    let next = next.unwrap_or(p.len());
    let mut end = (head..next)
        .rfind(|&i| !p[i].keyword.is_empty())
        .unwrap_or(head)
        + 1;
    while end < next && p[end].comment && p[end].indent > p[head].indent {
        end += 1;
    }
    Some((head, end))
}

fn read_block(p: &[Parsed], name: &str, head: usize, end: usize) -> Block {
    let mut fields = Fields {
        name: name.to_string(),
        ..Fields::default()
    };
    let mut refuse = (p[head].args.len() > 1).then_some(Refuse::Several);
    let mut note = |why| refuse = refuse.or(Some(why));
    let mut seen = [false; 4];
    if p[head..end].iter().any(|l| l.unclear) {
        note(Refuse::Unclear);
    }
    for line in &p[head + 1..end] {
        if line.keyword == "include" {
            note(Refuse::Include);
        }
        let Some(i) = KEYS
            .iter()
            .position(|k| k.eq_ignore_ascii_case(&line.keyword))
        else {
            continue;
        };
        if std::mem::replace(&mut seen[i], true) {
            note(Refuse::Repeated);
            continue;
        }
        let [(value, ..)] = &line.args[..] else {
            note(Refuse::Unclear);
            continue;
        };
        if i == 2 && value.parse::<u16>().is_err() {
            note(Refuse::Unclear);
        }
        let slot = [
            &mut fields.address,
            &mut fields.user,
            &mut fields.port,
            &mut fields.key,
        ];
        slot.into_iter().nth(i).unwrap().clone_from(value);
    }
    if p[end..]
        .iter()
        .any(|l| l.keyword == "host" && l.args.iter().any(|a| a.0 == name))
    {
        note(Refuse::Duplicate);
    }
    Block {
        line: head + 1,
        fields,
        refuse,
    }
}

/// The block ssh reads first for `name`.
pub fn find(text: &str, name: &str) -> Option<Block> {
    let p = parsed(&split(text).1);
    let (head, end) = span(&p, name)?;
    Some(read_block(&p, name, head, end))
}

/// The block of `name` when the form may change it.
fn plain(p: &[Parsed], name: &str) -> Result<(usize, usize, Block), String> {
    let (head, end) = span(p, name).ok_or_else(|| gone(name))?;
    let block = read_block(p, name, head, end);
    match block.refuse {
        None => Ok((head, end, block)),
        Some(why) => Err(why.text().to_string()),
    }
}

fn gone(name: &str) -> String {
    crate::tr!(
        "Host {name}이(가) 이제 없음",
        "Host {name} is not there any more"
    )
}

impl Refuse {
    pub fn text(self) -> &'static str {
        let t = crate::i18n::t;
        match self {
            Refuse::Several => t("Host 줄에 이름이 여럿", "the Host line has several names"),
            Refuse::Include => t("블록 안에 Include가 있음", "the block has an Include"),
            Refuse::Repeated => t("같은 설정이 두 번 이상", "a setting is there twice"),
            Refuse::Duplicate => t(
                "같은 이름의 Host 블록이 둘 이상 (뒤의 것도 적용됨)",
                "several Host blocks name it (the later ones count too)",
            ),
            Refuse::Unclear => t("해석하기 어려운 줄이 있음", "a line is not clear"),
        }
    }
}

fn eol(lines: &[String]) -> &'static str {
    if lines.first().is_some_and(|l| l.ends_with("\r\n")) {
        "\r\n"
    } else {
        "\n"
    }
}

/// Give the line before `at` an ending, when it is the last one without.
fn end_line(lines: &mut [String], at: usize, eol: &str) {
    if let Some(line) = at.checked_sub(1).and_then(|i| lines.get_mut(i))
        && !line.ends_with('\n')
    {
        line.push_str(eol);
    }
}

/// The indent of the first indented setting, else four spaces.
fn indent_of(lines: &[String], p: &[Parsed]) -> String {
    lines
        .iter()
        .zip(p)
        .find(|(_, p)| !p.keyword.is_empty() && !header(p) && p.indent > 0)
        .map_or_else(|| "    ".into(), |(l, p)| l[..p.indent].to_string())
}

fn settings(fields: &Fields) -> [&str; 4] {
    [&fields.address, &fields.user, &fields.port, &fields.key]
}

/// `text` with a new block, above the first wildcard block or `Match` (ssh
/// takes the first value it finds).
pub fn add(text: &str, fields: &Fields) -> Result<String, String> {
    validate(fields).map_err(|e| e.1)?;
    let (bom, mut lines) = split(text);
    let p = parsed(&lines);
    if span(&p, &fields.name).is_some() {
        return Err(exists(&fields.name));
    }
    let eol = eol(&lines);
    let mut at = p
        .iter()
        .position(|l| {
            l.keyword == "match" || l.keyword == "host" && l.args.iter().any(|a| wildcard(&a.0))
        })
        .unwrap_or(lines.len());
    if let Some(indent) = p.get(at).map(|l| l.indent) {
        while at > 0 && p[at - 1].comment && p[at - 1].indent <= indent {
            at -= 1;
        }
    }
    let indent = indent_of(&lines, &p);
    let mut new = Vec::new();
    if at > 0 && !blank(&p[at - 1]) {
        new.push(eol.to_string());
    }
    new.push(format!("Host {}{eol}", fields.name));
    for (key, value) in KEYS.iter().zip(settings(fields)) {
        if !value.is_empty() {
            new.push(format!("{indent}{key} {}{eol}", quoted(value)));
        }
    }
    if at < lines.len() && !blank(&p[at]) {
        new.push(eol.to_string());
    }
    end_line(&mut lines, at, eol);
    lines.splice(at..at, new);
    Ok(format!("{bom}{}", lines.concat()))
}

pub fn exists(name: &str) -> String {
    crate::tr!(
        "Host {name}이(가) 이미 있음",
        "Host {name} is there already"
    )
}

/// `text` with the block of `name` saying what `new` says.
pub fn edit(text: &str, name: &str, new: &Fields) -> Result<String, String> {
    validate(new).map_err(|e| e.1)?;
    let (bom, mut lines) = split(text);
    let p = parsed(&lines);
    let (head, end, old) = plain(&p, name)?;
    let eol = eol(&lines);
    let indent = (head + 1..end)
        .find(|&i| !p[i].keyword.is_empty())
        .map_or_else(
            || format!("{}    ", &lines[head][..p[head].indent]),
            |i| lines[i][..p[i].indent].to_string(),
        );
    let (mut removed, mut added) = (Vec::new(), Vec::new());
    let replace = |line: &mut String, p: &Parsed, value: &str| {
        line.replace_range(p.args[0].1..p.args[0].2, value);
    };
    for ((key, value), before) in KEYS.iter().zip(settings(new)).zip(settings(&old.fields)) {
        if value == before {
            continue;
        }
        let at = (head + 1..end).find(|&i| key.eq_ignore_ascii_case(&p[i].keyword));
        match at {
            Some(i) if value.is_empty() => removed.push(i),
            Some(i) => replace(&mut lines[i], &p[i], &quoted(value)),
            None if value.is_empty() => {}
            None => added.push(format!("{indent}{key} {}{eol}", quoted(value))),
        }
    }
    if new.name != name {
        if span(&p, &new.name).is_some() {
            return Err(exists(&new.name));
        }
        replace(&mut lines[head], &p[head], &new.name);
    }
    if !added.is_empty() {
        let after = (head..end)
            .rfind(|&i| !p[i].keyword.is_empty())
            .unwrap_or(head)
            + 1;
        end_line(&mut lines, after, eol);
        lines.splice(after..after, added);
    }
    // (all above `after`, so their places did not move)
    for i in removed.into_iter().rev() {
        lines.remove(i);
    }
    Ok(format!("{bom}{}", lines.concat()))
}

/// `text` without the block of `name`.
pub fn delete(text: &str, name: &str) -> Result<String, String> {
    let (bom, mut lines) = split(text);
    let p = parsed(&lines);
    let (mut head, mut end, _) = plain(&p, name)?;
    while end < p.len() && blank(&p[end]) {
        end += 1;
    }
    if end == p.len() {
        while head > 0 && blank(&p[head - 1]) {
            head -= 1;
        }
    }
    lines.drain(head..end);
    Ok(format!("{bom}{}", lines.concat()))
}

/// What is wrong with the form: the field (from 0) and why.
pub fn validate(f: &Fields) -> Result<(), (usize, String)> {
    let t = crate::i18n::t;
    let all = [&f.name, &f.address, &f.user, &f.port, &f.key];
    if let Some(i) = all.iter().position(|v| v.chars().any(char::is_control)) {
        return Err((i, t("제어 문자는 못 씀", "No control characters").into()));
    }
    let odd = |v: &str| v.contains(|c: char| c.is_whitespace() || "\"'#\\".contains(c));
    if f.name.is_empty() {
        return Err((0, t("이름이 필요함", "A name is needed").into()));
    }
    if odd(&f.name) || wildcard(&f.name) || f.name.contains([',', '=']) {
        return Err((
            0,
            t(
                "이름에 공백·따옴표·와일드카드 등은 못 씀",
                "A name has no spaces, quotes, wildcards or the like",
            )
            .into(),
        ));
    }
    let shell = |v: &str| v.contains(|c: char| "$;&|<>(){}`@".contains(c));
    if let Some(i) = [&f.name, &f.address].iter().position(|v| shell(v)) {
        return Err((
            i,
            t(
                "이름·주소에 $ ; & | < > ( ) { } ` @는 못 씀",
                "A name or address cannot have $ ; & | < > ( ) { } ` @",
            )
            .into(),
        ));
    }
    let dash = || t("-로 시작할 수 없음", "Cannot start with -").to_string();
    for (i, v) in [(0, &f.name), (1, &f.address), (2, &f.user)] {
        if v.starts_with('-') {
            return Err((i, dash()));
        }
    }
    if odd(&f.address) {
        return Err((
            1,
            t(
                "주소에 공백·따옴표·#·\\는 못 씀",
                "An address has no spaces, quotes, # or \\",
            )
            .into(),
        ));
    }
    let digits = f.port.bytes().all(|b| b.is_ascii_digit());
    if !f.port.is_empty() && !(digits && f.port.parse::<u16>().is_ok_and(|p| p > 0)) {
        return Err((3, t("포트는 1-65535", "A port is 1-65535").into()));
    }
    Ok(())
}

/// One target of an `Include`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Include {
    /// From 1.
    pub line: usize,
    pub target: String,
    /// Read only for some hosts (inside a `Match`, or a `Host` other than
    /// `*`).
    pub inside: bool,
}

/// The `Include` targets of `text` in order.
pub fn includes(text: &str) -> Vec<Include> {
    let mut inside = false;
    let mut out = Vec::new();
    for (n, p) in parsed(&split(text).1).into_iter().enumerate() {
        match p.keyword.as_str() {
            "host" => inside = !(p.args.len() == 1 && p.args[0].0 == "*"),
            "match" => inside = true,
            "include" => out.extend(p.args.into_iter().map(|a| Include {
                line: n + 1,
                target: a.0,
                inside,
            })),
            _ => {}
        }
    }
    out
}

/// A `Match exec` runs a command whenever the file is read, `ssh -G` too.
pub fn has_match_exec(text: &str) -> bool {
    parsed(&split(text).1).iter().any(|p| {
        p.keyword == "match"
            && p.args.iter().any(|a| {
                let word = a.0.trim_start_matches('!');
                let word = word.split('=').next().unwrap_or(word);
                word.eq_ignore_ascii_case("exec")
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(name: &str, address: &str, user: &str, port: &str, key: &str) -> Fields {
        Fields {
            name: name.into(),
            address: address.into(),
            user: user.into(),
            port: port.into(),
            key: key.into(),
        }
    }

    fn fields(text: &str, name: &str) -> Fields {
        find(text, name).expect("the block").fields
    }

    const CRLF: &str = "# top\r\nHost web\r\n    HostName a.example\r\n    # why\r\n    ForwardAgent yes\r\n    User me\r\n\r\n# next one\r\nHost db\r\n    HostName b\r\n";

    #[test]
    fn saving_what_was_read_changes_no_byte() {
        for text in [
            CRLF,
            "Host web\n\tHostName=a\r\n  port = 22 # c\nUser \"a b\"",
            "\u{feff}Host web\nHostName a\n",
        ] {
            let same = fields(text, "web");
            assert_eq!(edit(text, "web", &same).unwrap(), text);
        }
    }

    #[test]
    fn only_the_changed_value_is_rewritten_and_the_rest_stays() {
        let mut new = fields(CRLF, "web");
        new.address = "c.example".into();
        assert_eq!(
            edit(CRLF, "web", &new).unwrap(),
            CRLF.replace("a.example", "c.example")
        );
    }

    #[test]
    fn keys_keep_their_case_indent_separator_and_comment() {
        let text = "Host web\n\thostNAME=a # primary\n  USER = me\n Port 22\n";
        assert_eq!(fields(text, "web"), f("web", "a", "me", "22", ""));
        assert_eq!(
            edit(text, "web", &f("web2", "b", "you", "23", "")).unwrap(),
            "Host web2\n\thostNAME=b # primary\n  USER = you\n Port 23\n"
        );
    }

    #[test]
    fn a_new_setting_follows_the_last_one_and_an_emptied_one_goes() {
        let text = "Host web\n  HostName a\n  User me\n  # about\n\nHost db\n";
        assert_eq!(
            edit(text, "web", &f("web", "a", "", "2222", "~/.ssh/id")).unwrap(),
            "Host web\n  HostName a\n  Port 2222\n  IdentityFile ~/.ssh/id\n  # about\n\nHost db\n"
        );
        assert_eq!(
            edit("Host web", "web", &f("web", "a", "", "", "")).unwrap(),
            "Host web\n    HostName a\n"
        );
        assert_eq!(
            edit("Host web\r\n  User me", "web", &f("web", "", "me", "1", "")).unwrap(),
            "Host web\r\n  User me\r\n  Port 1\r\n"
        );
    }

    #[test]
    fn values_with_spaces_and_quotes_come_back_as_typed() {
        for value in [
            "/a b/키 '1'",
            "say \"x\"",
            r"C:\Users\me\id",
            r"C:\my keys\",
            r"\\share\k",
            "a#b",
            r#"\""#,
            "=x",
            "= y",
        ] {
            let text = edit("Host w\n", "w", &f("w", "", "", "", value)).unwrap();
            assert_eq!(fields(&text, "w").key, value, "{text:?}");
        }
        let text = "Host w\n IdentityFile \"/a b/id\" # mine\n";
        assert_eq!(fields(text, "w").key, "/a b/id");
        assert_eq!(
            edit(text, "w", &f("w", "", "", "", "/c d/id")).unwrap(),
            "Host w\n IdentityFile \"/c d/id\" # mine\n"
        );
    }

    #[test]
    fn blocks_the_form_must_not_touch_are_named() {
        let why = |text: &str| find(text, "a").expect("found").refuse;
        assert_eq!(why("Host a b\n"), Some(Refuse::Several));
        assert_eq!(why("Host a *.x\n"), Some(Refuse::Several));
        assert_eq!(why("Host a\n Include x\n"), Some(Refuse::Include));
        assert_eq!(
            why("Host a\n IdentityFile x\n IdentityFile y\n"),
            Some(Refuse::Repeated)
        );
        assert_eq!(why("Host a\n User \"x\n"), Some(Refuse::Unclear));
        assert_eq!(why("Host a\n User x y\n"), Some(Refuse::Unclear));
        assert_eq!(why("Host a\n Port x\n"), Some(Refuse::Unclear));
        assert_eq!(why("Host a\n HostName\n"), Some(Refuse::Unclear));
        assert_eq!(why("Host a\nMatch host a\n User \"x\n"), None);
        assert!(find("Host *\nMatch host a\n", "a").is_none());
        assert_eq!(why("Host *.a a\n"), Some(Refuse::Several));
        assert!(edit("Host a b\n", "a", &f("a", "", "", "", "")).is_err());
        assert!(delete("Host a b\n", "a").is_err());
    }

    #[test]
    fn a_new_host_goes_before_wildcards_and_match_with_their_comments() {
        let new = f("n", "h", "", "", "");
        let block = "Host n\n    HostName h\n";
        assert_eq!(add("", &new).unwrap(), block);
        assert_eq!(
            add("Host a\n    User x", &new).unwrap(),
            format!("Host a\n    User x\n\n{block}")
        );
        assert_eq!(
            add("# defaults\nHost *\n    User x\n", &new).unwrap(),
            format!("{block}\n# defaults\nHost *\n    User x\n")
        );
        // Include stays global: never below the new Host line
        assert_eq!(
            add("Include d/*\n\nMatch all\n    User x\n", &new).unwrap(),
            format!("Include d/*\n\n{block}\nMatch all\n    User x\n")
        );
        // an indented comment is the block's above, and its indent is followed
        assert_eq!(
            add("Host a\n  User x\n  # mine\nHost web-*\n", &new).unwrap(),
            "Host a\n  User x\n  # mine\n\nHost n\n  HostName h\n\nHost web-*\n"
        );
        assert_eq!(
            add("Host *\r\n", &new).unwrap(),
            "Host n\r\n    HostName h\r\n\r\nHost *\r\n"
        );
        assert!(add("Host n\n", &new).is_err(), "there already");
    }

    #[test]
    fn deleting_takes_the_block_and_its_blank_lines_only() {
        assert_eq!(
            delete(CRLF, "web").unwrap(),
            "# top\r\n# next one\r\nHost db\r\n    HostName b\r\n"
        );
        assert_eq!(
            delete(CRLF, "db").unwrap(),
            "# top\r\nHost web\r\n    HostName a.example\r\n    # why\r\n    ForwardAgent yes\r\n    User me\r\n\r\n# next one\r\n"
        );
        assert_eq!(
            delete(
                "Host a\n\n\nHost b\n  User x\n  # b's\n\n# c's\nHost c",
                "b"
            )
            .unwrap(),
            "Host a\n\n\n# c's\nHost c"
        );
        assert_eq!(delete("Host a\n\nHost b", "b").unwrap(), "Host a\n");
        assert_eq!(
            delete("Host a\n# about b\nHost b\n", "a").unwrap(),
            "# about b\nHost b\n"
        );
    }

    #[test]
    fn bad_values_are_refused_at_their_field() {
        let bad = |fields: Fields| validate(&fields).err().map(|e| e.0);
        assert_eq!(bad(f("a", "h.example", "me", "22", "/k y")), None);
        for name in ["", "-a", "a b", "a*", "a?", "!a", "a\"", "a#", "a\n"] {
            assert_eq!(bad(f(name, "", "", "", "")), Some(0), "{name:?}");
        }
        for address in ["-oProxyCommand=x", "a b", "a\nb", "a\"", "#a"] {
            assert_eq!(bad(f("a", address, "", "", "")), Some(1), "{address:?}");
        }
        for user in ["-x", "a\rb", "a\u{0}"] {
            assert_eq!(bad(f("a", "", user, "", "")), Some(2), "{user:?}");
        }
        for port in ["0", "65536", "x", "+1", "-1"] {
            assert_eq!(bad(f("a", "", "", port, "")), Some(3), "{port:?}");
        }
        assert_eq!(bad(f("a", "", "", "", "a\nProxyCommand x")), Some(4));
        assert!(add("", &f("a", "-x", "", "", "")).is_err());
        assert!(edit("Host a\n", "a", &f("a", "", "u\nx", "", "")).is_err());
    }

    #[test]
    fn includes_and_match_exec_are_seen() {
        let text =
            "Include a \"b c\"\nHost *\n Include d\nHost x\n include=e\nMatch all\n Include f\n";
        let got: Vec<(usize, String, bool)> = includes(text)
            .into_iter()
            .map(|i| (i.line, i.target, i.inside))
            .collect();
        let want = [
            (1, "a", false),
            (1, "b c", false),
            (3, "d", false),
            (5, "e", true),
            (7, "f", true),
        ];
        assert_eq!(got, want.map(|(n, a, b)| (n, a.to_string(), b)));
        assert!(has_match_exec("match host x !exec \"true\"\n"));
        assert!(has_match_exec("Match=Exec true\n"));
        assert!(!has_match_exec("# Match exec\nMatch host exec.example\n"));
        assert!(!has_match_exec("Host exec\n"));
    }

    #[test]
    fn a_name_with_two_blocks_is_left_to_the_editor() {
        let text = "Host web\n HostName a\n\nHost web\n User b\n";
        assert_eq!(find(text, "web").unwrap().refuse, Some(Refuse::Duplicate));
        assert!(delete(text, "web").is_err());
    }

    #[test]
    fn names_and_addresses_have_no_shell_characters() {
        for c in ['$', ';', '&', '|', '<', '>', '(', ')', '{', '}', '`', '@'] {
            let v = format!("a{c}b");
            for (at, fields) in [(0, f(&v, "", "", "", "")), (1, f("a", &v, "", "", ""))] {
                assert_eq!(validate(&fields).err().map(|e| e.0), Some(at), "{v}");
            }
        }
        assert!(validate(&f("a", "%h.lan", "me@corp", "", "${HOME}/k")).is_ok());
    }
}
