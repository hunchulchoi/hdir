//! One setting in the text of a `config.toml` (HDIR-492): where it stands,
//! and the text with it changed or taken out. Everything else in the text
//! stays as it is, to the byte. Pure; `config::save_*` reads and writes.

use std::ops::Range;

use toml_edit::{Document, Item, TableLike};

/// `name` at the top of the file, or in `[table]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Key {
    pub table: Option<&'static str>,
    pub name: &'static str,
}

impl Key {
    pub const fn top(name: &'static str) -> Self {
        Key { table: None, name }
    }

    pub const fn of(table: &'static str, name: &'static str) -> Self {
        Key {
            table: Some(table),
            name,
        }
    }
}

/// `table.name`, as it could be written in the file.
impl std::fmt::Display for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(table) = self.table {
            write!(f, "{table}.")?;
        }
        f.write_str(self.name)
    }
}

/// The text is no TOML.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Broken {
    /// Counted from 1.
    pub line: Option<usize>,
    pub why: String,
}

impl std::fmt::Display for Broken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let why = &self.why;
        f.write_str(&match self.line {
            Some(line) => crate::tr!(
                "config.toml {line}번째 줄을 해석할 수 없음: {why}",
                "config.toml cannot be parsed, line {line}: {why}"
            ),
            None => crate::tr!(
                "config.toml을 해석할 수 없음: {why}",
                "config.toml cannot be parsed: {why}"
            ),
        })
    }
}

/// The line `at` is in, counted from 1.
fn line_of(text: &str, at: usize) -> usize {
    1 + text.as_bytes()[..at.min(text.len())]
        .iter()
        .filter(|b| **b == b'\n')
        .count()
}

/// The start of the line `at` is in.
fn line_start(text: &str, at: usize) -> usize {
    text[..at].rfind('\n').map_or(0, |i| i + 1)
}

/// The start of the line after the one `at` is in, or the end of the text.
fn next_line(text: &str, at: usize) -> usize {
    text[at..].find('\n').map_or(text.len(), |i| at + i + 1)
}

/// The end of the last value of `table`, those below its dotted keys included.
fn last_value(table: &dyn TableLike) -> Option<usize> {
    let ends = table.iter().filter_map(|(_, item)| match item {
        Item::Value(v) => v.span().map(|s| s.end),
        Item::Table(t) if t.is_dotted() => last_value(t),
        _ => None,
    });
    ends.max()
}

fn not_alone(key: Key) -> String {
    crate::tr!(
        "{key}만 바꿀 수 없음, 편집기로 고치세요",
        "{key} cannot be changed alone, use the editor"
    )
}

/// What stands between two parts of a line, or of several, says something.
fn has_comment(between: Option<&toml_edit::RawString>) -> bool {
    between.is_some_and(|raw| raw.as_str().is_none_or(|s| s.contains('#')))
}

/// What `value` is written as.
fn written(value: &toml::Value) -> String {
    match value {
        // (`"…"`, whatever is in it: a `'…'` beside the others looks strange)
        toml::Value::String(s) => toml_edit::Value::from(s.as_str()).to_string(),
        other => other.to_string(),
    }
}

/// A `config.toml` that could be parsed.
pub struct Text<'a> {
    /// Without the byte order mark.
    bare: &'a str,
    bom: &'a str,
    doc: Document<&'a str>,
    table: toml::Table,
}

impl<'a> Text<'a> {
    pub fn parse(text: &'a str) -> Result<Self, Broken> {
        let bare = text.strip_prefix('\u{FEFF}').unwrap_or(text);
        let broken = |span: Option<Range<usize>>, why: &str| Broken {
            line: span.map(|s| line_of(bare, s.start)),
            why: why.to_string(),
        };
        let doc = Document::parse(bare).map_err(|e| broken(e.span(), e.message()))?;
        let table = bare
            .parse()
            .map_err(|e: toml::de::Error| broken(e.span(), e.message()))?;
        Ok(Text {
            bare,
            bom: &text[..text.len() - bare.len()],
            doc,
            table,
        })
    }

    /// Everything the file says.
    pub fn table(&self) -> &toml::Table {
        &self.table
    }

    /// What the file says of `key`.
    pub fn value(&self, key: Key) -> Option<&toml::Value> {
        match key.table {
            None => self.table.get(key.name),
            Some(table) => self.table.get(table)?.as_table()?.get(key.name),
        }
    }

    fn parent(&self, key: Key) -> Option<&Item> {
        match key.table {
            None => Some(self.doc.as_item()),
            Some(table) => self.doc.get(table),
        }
    }

    /// The line `key` stands on, counted from 1.
    pub fn line(&self, key: Key) -> Option<usize> {
        let (at, item) = self.parent(key)?.as_table_like()?.get_key_value(key.name)?;
        let at = at.span().or_else(|| item.span())?;
        Some(line_of(self.bare, at.start))
    }

    /// The text with `key` set to `value`, or without it (`None`). An error
    /// says why nothing is to be written.
    pub fn with(&self, key: Key, value: Option<&toml::Value>) -> Result<String, String> {
        if self.value(key) == value {
            return Ok(format!("{}{}", self.bom, self.bare));
        }
        let new = match value {
            Some(value) => self.set(key, &written(value))?,
            None => self.without(key)?,
        };
        // whatever the text was like: nothing else in it may have changed
        let mut want = self.table.clone();
        put(&mut want, key, value.cloned());
        let is = new.parse::<toml::Table>().map(|mut is| {
            let same = is.get(key.table.unwrap_or(key.name)).cloned();
            put(&mut is, key, same.and_then(|v| within(v, key)));
            is
        });
        if is.ok() != Some(want) {
            return Err(not_alone(key));
        }
        Ok(format!("{}{new}", self.bom))
    }

    fn set(&self, key: Key, value: &str) -> Result<String, String> {
        let bare = self.bare;
        let Some(parent) = self.parent(key) else {
            return Ok(self.with_new_table(key, value));
        };
        let Some(table) = parent.as_table_like() else {
            let table = key.table.unwrap_or_default();
            return Err(crate::tr!(
                "config.toml의 {table}이(가) 표가 아님",
                "{table} in config.toml is not a table"
            ));
        };
        if let Some(old) = table.get(key.name) {
            let Some(at) = old.as_value().and_then(|v| v.span()) else {
                return Err(crate::tr!(
                    "config.toml의 {key}이(가) 값이 아님",
                    "{key} in config.toml is not a value"
                ));
            };
            return Ok(format!("{}{value}{}", &bare[..at.start], &bare[at.end..]));
        }
        let Some(of) = key.table else {
            return Ok(self.on_top(key, value));
        };
        if parent.is_inline_table() {
            return self.edited(key, Some(value));
        }
        let dotted = parent.as_table().is_some_and(|t| t.is_dotted());
        // under its last value, or under its header
        let header = || parent.as_table().and_then(|t| t.span()).map(|s| s.start);
        let implicit = parent.as_table().is_some_and(|t| t.is_implicit());
        let Some(at) = last_value(table).or_else(|| header().filter(|_| !implicit)) else {
            return Ok(self.with_new_table(key, value));
        };
        let of = if dotted {
            format!("{of}.")
        } else {
            String::new()
        };
        let at = next_line(bare, at);
        let end = self.line_end();
        let gap = if bare[..at].ends_with('\n') { "" } else { end };
        Ok(format!(
            "{}{gap}{of}{} = {value}{end}{}",
            &bare[..at],
            key.name,
            &bare[at..]
        ))
    }

    fn line_end(&self) -> &'static str {
        if self.bare.contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        }
    }

    /// Above everything, so that it is in no table.
    fn on_top(&self, key: Key, value: &str) -> String {
        let end = self.line_end();
        let gap = if self.bare.is_empty() { "" } else { end };
        format!("{} = {value}{end}{gap}{}", key.name, self.bare)
    }

    fn with_new_table(&self, key: Key, value: &str) -> String {
        let end = self.line_end();
        let mut out = self.bare.to_string();
        if !out.is_empty() && !out.ends_with('\n') {
            out.push_str(end);
        }
        if !out.is_empty() && !out.ends_with(&end.repeat(2)) {
            out.push_str(end);
        }
        let table = key.table.unwrap_or_default();
        out + &format!("[{table}]{end}{} = {value}{end}", key.name)
    }

    /// Its lines go, with the comment behind it; one above it stays.
    fn without(&self, key: Key) -> Result<String, String> {
        let bare = self.bare;
        let inline = self.parent(key).is_some_and(Item::is_inline_table);
        let spans = || {
            let table = self.parent(key)?.as_table_like()?;
            let (name, item) = table.get_key_value(key.name)?;
            Some((name.span()?, item.as_value()?.span()?))
        };
        if inline {
            return self.edited(key, None);
        }
        let Some((name, value)) = spans() else {
            return Err(crate::tr!(
                "config.toml의 {key}이(가) 값이 아님",
                "{key} in config.toml is not a value"
            ));
        };
        Ok(format!(
            "{}{}",
            &bare[..line_start(bare, name.start)],
            &bare[next_line(bare, value.end)..]
        ))
    }

    /// A change inside `ui = { … }`, which has its commas. Nothing outside of
    /// the braces is touched. Refused where a comment would go with the key,
    /// or come to stand beside another one.
    fn edited(&self, key: Key, value: Option<&str>) -> Result<String, String> {
        let parse = |text: &str| -> Result<toml_edit::Value, String> {
            text.parse()
                .map_err(|e: toml_edit::TomlError| e.message().to_string())
        };
        let at = self.parent(key).and_then(Item::span);
        let at = at.ok_or_else(|| crate::tr!("{key}의 자리를 모름", "{key} is not found"))?;
        let old = &self.bare[at.clone()];
        let mut braces = parse(old)?;
        if let Some(table) = braces.as_inline_table_mut() {
            match value {
                Some(value) => {
                    let mut value = parse(value)?;
                    // (the space before the `}` stays there)
                    if let Some((_, last)) = table.iter_mut().last() {
                        let decor = last.decor_mut();
                        if has_comment(decor.suffix()) {
                            return Err(not_alone(key));
                        }
                        let end = decor.suffix().and_then(|s| s.as_str());
                        value.decor_mut().set_suffix(end.unwrap_or_default());
                        value.decor_mut().set_prefix(" ");
                        decor.set_suffix("");
                    }
                    table.insert(key.name, value);
                }
                None => {
                    let before = table.key(key.name).map(|k| k.leaf_decor().prefix());
                    let behind = table.get(key.name).map(|v| v.decor().suffix());
                    if has_comment(before.flatten()) || has_comment(behind.flatten()) {
                        return Err(not_alone(key));
                    }
                    table.remove(key.name);
                }
            }
        }
        let mut new = braces.to_string().trim().to_string();
        if old.contains("\r\n") {
            new = new.replace("\r\n", "\n").replace('\n', "\r\n");
        }
        Ok(format!(
            "{}{new}{}",
            &self.bare[..at.start],
            &self.bare[at.end..]
        ))
    }
}

/// The value of `key`, `top` being what its first part says.
fn within(top: toml::Value, key: Key) -> Option<toml::Value> {
    match key.table {
        None => Some(top),
        Some(_) => top.as_table()?.get(key.name).cloned(),
    }
}

/// Set or remove `key` in `all`; a table that is empty then does not count.
fn put(all: &mut toml::Table, key: Key, value: Option<toml::Value>) {
    let Some(of) = key.table else {
        match value {
            Some(value) => all.insert(key.name.into(), value),
            None => all.remove(key.name),
        };
        return;
    };
    let table = all
        .entry(of)
        .or_insert_with(|| toml::Value::Table(toml::Table::new()));
    if let toml::Value::Table(table) = table {
        put(table, Key::top(key.name), value);
        if table.is_empty() {
            all.remove(of);
        }
    }
}

/// [`Text::with`] of a text that need not parse.
pub fn changed(text: &str, key: Key, value: Option<&toml::Value>) -> Result<String, String> {
    Text::parse(text)
        .map_err(|e| e.to_string())?
        .with(key, value)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST: Key = Key::of("ui", "show_host");
    const SPLASH: Key = Key::top("splash");

    fn no() -> toml::Value {
        toml::Value::Boolean(false)
    }

    #[test]
    fn a_value_is_changed_where_it_stands_and_nothing_else() {
        for (before, key, after) in [
            // the comment, the spaces, the line ends and the mark stay
            (
                "\u{FEFF}# 내 것\r\nsplash   =  true  # 집\r\nx = 1\n",
                SPLASH,
                "\u{FEFF}# 내 것\r\nsplash   =  false  # 집\r\nx = 1\n",
            ),
            (
                "[ui]\n  show_host = true # so\n\n[keys]\n",
                HOST,
                "[ui]\n  show_host = false # so\n\n[keys]\n",
            ),
            ("ui.show_host = true\n", HOST, "ui.show_host = false\n"),
            (
                "ui = { show_host = true, git_status = true }\n",
                HOST,
                "ui = { show_host = false, git_status = true }\n",
            ),
            // a value of a wrong type, over some lines
            ("splash = [\n 1,\n]\nx = 1", SPLASH, "splash = false\nx = 1"),
            ("\"splash\" = true\n", SPLASH, "\"splash\" = false\n"),
            // a string that looks like the setting is none
            (
                "x = \"\"\"\nsplash = true\n\"\"\"\nsplash = true\n",
                SPLASH,
                "x = \"\"\"\nsplash = true\n\"\"\"\nsplash = false\n",
            ),
        ] {
            assert_eq!(changed(before, key, Some(&no())).unwrap(), after);
            let same = changed(after, key, Some(&no())).unwrap();
            assert_eq!(same, after, "nothing to do");
        }
    }

    #[test]
    fn a_new_value_goes_where_it_counts() {
        for (before, key, after) in [
            ("", SPLASH, "splash = false\n"),
            // under the header it would be a key of [ui]
            (
                "# mine\n[ui]\nx = 1\n",
                SPLASH,
                "splash = false\n\n# mine\n[ui]\nx = 1\n",
            ),
            // a comment is not the setting
            (
                "# splash = true\n",
                SPLASH,
                "splash = false\n\n# splash = true\n",
            ),
            (
                "\u{FEFF}a = 1\r\n",
                SPLASH,
                "\u{FEFF}splash = false\r\n\r\na = 1\r\n",
            ),
            ("", HOST, "[ui]\nshow_host = false\n"),
            ("a = 1", HOST, "a = 1\n\n[ui]\nshow_host = false\n"),
            (
                "a = 1\r\n\r\n",
                HOST,
                "a = 1\r\n\r\n[ui]\r\nshow_host = false\r\n",
            ),
            (
                "[ui] # mine\n\n[keys]\n",
                HOST,
                "[ui] # mine\nshow_host = false\n\n[keys]\n",
            ),
            (
                "[ui]\ngit_status = true # so\n# next\n\n[keys]\n",
                HOST,
                "[ui]\ngit_status = true # so\nshow_host = false\n# next\n\n[keys]\n",
            ),
            (
                "[ui]\ngit_status = true",
                HOST,
                "[ui]\ngit_status = true\nshow_host = false\n",
            ),
            (
                "ui.git_status = true\na = 1\n",
                HOST,
                "ui.git_status = true\nui.show_host = false\na = 1\n",
            ),
            (
                "ui = { git_status = true }\n",
                HOST,
                "ui = { git_status = true, show_host = false }\n",
            ),
            // only a table below it is there
            (
                "[ui.x]\na = 1\n",
                HOST,
                "[ui.x]\na = 1\n\n[ui]\nshow_host = false\n",
            ),
        ] {
            let new = changed(before, key, Some(&no())).unwrap();
            assert_eq!(new, after);
            assert_eq!(Text::parse(&new).unwrap().value(key), Some(&no()));
        }
    }

    #[test]
    fn taken_out_the_comment_above_it_stays() {
        for (before, key, after) in [
            (
                "# why\nsplash = true # so\n\nx = 1\n",
                SPLASH,
                "# why\n\nx = 1\n",
            ),
            ("a = 1\r\nsplash = true", SPLASH, "a = 1\r\n"),
            ("splash = [\n 1,\n]\nx = 1\n", SPLASH, "x = 1\n"),
            ("[ui]\nshow_host = true\n", HOST, "[ui]\n"),
            ("ui.show_host = true\nx = 1\n", HOST, "x = 1\n"),
            ("ui = { show_host = true }\n", HOST, "ui = {}\n"),
            // (line ends of both kinds stay as they are)
            (
                "a = 1\nui = { show_host = true, b = 1 } # x\r\nc = 1\n",
                HOST,
                "a = 1\nui = { b = 1 } # x\r\nc = 1\n",
            ),
            ("# splash = true\n", SPLASH, "# splash = true\n"),
        ] {
            assert_eq!(changed(before, key, None).unwrap(), after);
        }
    }

    #[test]
    fn what_cannot_be_changed_alone_is_refused() {
        for (text, key) in [
            ("ui = 3\n", HOST),
            ("[ui.show_host]\na = 1\n", HOST),
            ("[[ui]]\na = 1\n", HOST),
            ("[splash]\na = 1\n", SPLASH),
        ] {
            assert!(changed(text, key, Some(&no())).is_err(), "{text}");
        }
        assert!(changed("[splash]\na = 1\n", SPLASH, None).is_err());
    }

    /// The comment behind a comma belongs to the line before, and would go
    /// with the key after it.
    #[test]
    fn no_comment_in_braces_is_lost() {
        let text = "ui = {\n  git_status = true, # keep this\n  show_host = true\n}\n";
        assert!(changed(text, HOST, None).is_err());
        assert_eq!(
            changed(text, HOST, Some(&no())).unwrap(),
            text.replace("show_host = true", "show_host = false")
        );
        let text = "ui = {\n  git_status = true # keep this\n}\n";
        assert!(changed(text, HOST, Some(&no())).is_err());
        let text = "ui = {\n  # about it\n  show_host = true,\n  git_status = true\n}\n";
        assert!(changed(text, HOST, None).is_err());
        // without one it is only the key
        let text = "ui = {\n  git_status = true,\n  show_host = true\n}\n";
        let new = changed(text, HOST, None).unwrap();
        assert!(new.contains("git_status = true") && !new.contains("show_host"));
    }

    #[test]
    fn a_broken_text_says_the_line() {
        for (text, line) in [
            ("a = 1\nsplash = true\nsplash = false\n", 3),
            ("\u{FEFF}a = 1\r\n[ui\r\n", 2),
            ("[ui]\na = 1\n\n[ui]\nb = 1\n", 4),
        ] {
            let Err(broken) = Text::parse(text) else {
                panic!("{text}");
            };
            assert_eq!(broken.line, Some(line), "{text} {broken}");
            assert!(changed(text, SPLASH, Some(&no())).is_err());
        }
    }

    #[test]
    fn a_setting_knows_its_line() {
        let text = "# one\nsplash = true\n\n[ui]\nshow_host = 1\n";
        let text = Text::parse(text).unwrap();
        assert_eq!((text.line(SPLASH), text.line(HOST)), (Some(2), Some(5)));
        assert_eq!(text.line(Key::of("ui", "git_status")), None);
        assert_eq!(text.line(Key::of("rsync", "enabled")), None);
        assert_eq!(text.value(HOST), Some(&toml::Value::Integer(1)));
        assert_eq!(HOST.to_string(), "ui.show_host");
    }

    #[test]
    fn a_string_is_written_in_double_quotes() {
        for (s, want) in [
            ("dark", "splash = \"dark\"\n"),
            ("한글 테마", "splash = \"한글 테마\"\n"),
        ] {
            let value = toml::Value::String(s.into());
            assert_eq!(changed("", SPLASH, Some(&value)).unwrap(), want);
        }
        let odd = toml::Value::String("a\"b\\c\n'".into());
        let text = changed("", SPLASH, Some(&odd)).unwrap();
        assert_eq!(Text::parse(&text).unwrap().value(SPLASH), Some(&odd));
    }
}
