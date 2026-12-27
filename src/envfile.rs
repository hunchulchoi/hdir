//! Pure `.env` parser, lossless round-trip serializer, and fail-closed
//! value masking.
//!
//! No IO or rendering lives here.
//!
//! Masking fails closed:
//! - Active assignments (`KEY=val`, `export KEY=val`): value is replaced with
//!   [`MASK`]; empty values (`KEY=`, `KEY=""`, `KEY=''`, `KEY= # note`) stay
//!   empty (`KEY=`).
//! - Commented-out assignments (`# KEY=val`, `# export KEY=val`, only when the
//!   key is a valid identifier): value is replaced with [`MASK`].
//! - All other non-empty `#` comment lines (which may hold pasted URLs,
//!   credentials, or passwords) are masked in full as [`MASK`].
//! - Base64 / PEM padding tails (`MIIEow...==`, long mixed-case `...=`) and
//!   unquoted `-----BEGIN ...-----` ... `-----END ...-----` blocks are masked
//!   in full as [`MASK`].
//! - Multiline values (single/double quoted PEM keys, backslash continuations)
//!   and unclosed quotes mask every subsequent line until cleanly closed (or EOF).
//! - Unparseable / unknown non-empty lines are masked in full as [`MASK`].
//! - Mid-file windows (`from_middle = true`, e.g. big files opened at a far line)
//!   mask non-blank lines that do not start with a valid `KEY=` assignment,
//!   including `#` lines that might sit inside an earlier unclosed multiline value.

/// Fixed-length mask so secret length cannot be inferred.
pub const MASK: &str = "••••••••";

/// Quote style of a parsed `.env` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quote {
    None,
    Single,
    Double,
}

/// One logical item of a `.env` file, retaining raw lines and per-line endings
/// for lossless round-trip even on files with mixed CRLF/LF endings.
#[derive(Clone, PartialEq, Eq)]
pub enum LineKind {
    Blank {
        raw: String,
        eol: &'static str,
    },
    Comment {
        raw: String,
        eol: &'static str,
    },
    /// Commented-out variable (`# KEY=VALUE` or `# export KEY=VALUE`).
    Disabled {
        key: String,
        value: String,
        exported: bool,
        quote: Quote,
        inline_comment: Option<String>,
        raw: String,
        eol: &'static str,
    },
    /// Active assignment (`KEY=VALUE` or `export KEY=VALUE`), possibly spanning
    /// multiple physical lines (multiline quoted value or backslash continuation).
    Entry {
        key: String,
        value: String,
        exported: bool,
        quote: Quote,
        inline_comment: Option<String>,
        raw_lines: Vec<String>,
        line_eols: Vec<&'static str>,
        /// True when a quoted value reached EOF without a closing quote.
        unclosed: bool,
    },
    /// Line that could not be parsed as blank, comment, or assignment.
    Invalid {
        raw: String,
        eol: &'static str,
    },
}

/// Names the kind and the key only: values, comments and unparsed lines may
/// all hold secrets.
impl std::fmt::Debug for LineKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LineKind::Blank { .. } => f.write_str("Blank"),
            LineKind::Comment { .. } => f.write_str("Comment"),
            LineKind::Disabled { key, .. } => write!(f, "Disabled({key})"),
            LineKind::Entry { key, .. } => write!(f, "Entry({key})"),
            LineKind::Invalid { .. } => f.write_str("Invalid"),
        }
    }
}

/// A parsed `.env` document that preserves original BOM, per-line endings, and formatting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvDoc {
    pub items: Vec<LineKind>,
    /// Whether the source began with a UTF-8 BOM (`\u{FEFF}`).
    pub has_bom: bool,
    /// Default line ending for newly inserted lines (`"\r\n"` or `"\n"`).
    pub eol: &'static str,
    /// The end lies inside an unquoted key (`-----BEGIN …`).
    in_key: bool,
}

/// Split `text` into `(line_without_eol, eol)` pairs, preserving mixed `\r\n`,
/// `\n`, bare `\r`, and a missing trailing newline at EOF.
fn split_lines_with_eol(text: &str) -> Vec<(&str, &'static str)> {
    if text.is_empty() {
        return Vec::new();
    }
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                out.push((&text[start..i], "\r\n"));
                i += 2;
            } else {
                out.push((&text[start..i], "\r"));
                i += 1;
            }
            start = i;
        } else if bytes[i] == b'\n' {
            out.push((&text[start..i], "\n"));
            i += 1;
            start = i;
        } else {
            i += 1;
        }
    }
    if start < text.len() {
        out.push((&text[start..], ""));
    }
    out
}

impl EnvDoc {
    /// Parse raw `.env` text into a lossless [`EnvDoc`].
    pub fn parse(text: &str) -> Self {
        let (has_bom, body) = match text.strip_prefix('\u{FEFF}') {
            Some(rest) => (true, rest),
            None => (false, text),
        };
        let raw_lines = split_lines_with_eol(body);
        let default_eol = raw_lines
            .iter()
            .map(|(_, e)| *e)
            .find(|e| !e.is_empty())
            .unwrap_or("\n");
        let mut items = Vec::new();
        // inside an unquoted key; `Some(true)`: one that is commented out
        let mut pem = None;
        let mut i = 0;
        while i < raw_lines.len() {
            let (line, eol) = raw_lines[i];
            let trimmed = line.trim();
            let hash = trimmed.starts_with('#');
            if pem == Some(true) && !hash && !trimmed.is_empty() {
                pem = None;
            }
            if trimmed.is_empty() {
                items.push(LineKind::Blank {
                    raw: line.to_string(),
                    eol,
                });
                i += 1;
                continue;
            }
            // (its last line reads like a variable: `ABCd12==`)
            let bare = trimmed.trim_start_matches(['#', ' ', '\t']);
            if pem.is_some() || is_pem_begin(bare) {
                let raw = line.to_string();
                items.push(match hash {
                    true => LineKind::Comment { raw, eol },
                    false => LineKind::Invalid { raw, eol },
                });
                pem = (!is_pem_end(bare)).then(|| pem.unwrap_or(hash));
                i += 1;
                continue;
            }
            if let Some(after_hash) = trimmed.strip_prefix('#') {
                if let Some((exported, key, rhs)) = split_variable(after_hash) {
                    let (value, quote, inline_comment, _) = parse_single_line_value(rhs);
                    if quote == Quote::None && is_pem_begin(&value) {
                        pem = Some(true);
                    }
                    items.push(LineKind::Disabled {
                        key: key.to_string(),
                        value,
                        exported,
                        quote,
                        inline_comment,
                        raw: line.to_string(),
                        eol,
                    });
                } else {
                    items.push(LineKind::Comment {
                        raw: line.to_string(),
                        eol,
                    });
                }
                i += 1;
                continue;
            }
            if let Some((exported, key, rhs)) = split_variable(line) {
                let (item, consumed) = parse_entry(exported, key, rhs, &raw_lines[i..]);
                if item.begins_key() {
                    pem = Some(false);
                }
                items.push(item);
                i += consumed;
            } else {
                items.push(LineKind::Invalid {
                    raw: line.to_string(),
                    eol,
                });
                i += 1;
            }
        }
        let mut doc = Self {
            items,
            has_bom,
            eol: default_eol,
            in_key: pem == Some(false),
        };
        doc.in_key |= doc.hide_key_body();
        doc.hide_stray_key_ends();
        doc
    }

    /// Whether item `i`, read as a variable, has the form of the last line of
    /// a key (`abc=`) and stands where one may: `EMPTY=` has that form too, so
    /// what looks like the name of a variable is one, unless a whole line of
    /// a key comes before it.
    fn may_be_key_end(&self, i: usize) -> bool {
        let raw = match &self.items[i] {
            LineKind::Entry { raw_lines, .. } if raw_lines.len() == 1 => &raw_lines[0],
            LineKind::Disabled { raw, .. } => raw,
            _ => return false,
        };
        let before = match i.checked_sub(1).map(|b| &self.items[b]) {
            Some(LineKind::Invalid { raw, .. } | LineKind::Comment { raw, .. }) => raw,
            _ => "",
        };
        let whole_line = is_base64_line(before) && bare_line(before).len() >= 60;
        is_key_end(raw) && (whole_line || !has_usual_name(raw))
    }

    /// The last line of a key (`abc=`) where nothing told that a key is here
    /// (no BEGIN, or a commented one without END): right after the header or a
    /// line of base64 letters alone it is no name. A comment before it counts
    /// only for a commented line, so that a heading does not take the variable
    /// below it.
    fn hide_stray_key_ends(&mut self) {
        for i in 1..self.items.len() {
            let before = &self.items[i - 1];
            let body_before = match before {
                _ if before.opens_key() && before.is_commented() => Some((true, false)),
                LineKind::Invalid { raw, .. } => Some((is_base64_line(raw), false)),
                LineKind::Comment { raw, .. } => Some((is_base64_line(raw), true)),
                _ => None,
            };
            let Some((true, a_comment)) = body_before else {
                continue;
            };
            if !self.may_be_key_end(i) {
                continue;
            }
            let item = &mut self.items[i];
            match item {
                LineKind::Entry {
                    raw_lines,
                    line_eols,
                    ..
                } if !a_comment => {
                    *item = LineKind::Invalid {
                        raw: raw_lines.remove(0),
                        eol: line_eols[0],
                    };
                }
                LineKind::Disabled { raw, eol, .. } => {
                    *item = LineKind::Comment {
                        raw: std::mem::take(raw),
                        eol,
                    };
                }
                _ => {}
            }
        }
    }

    /// Which items are lines of the body of a key: all that follows a line
    /// that opens `-----BEGIN …` without quotes (commented out or not, with or
    /// without more behind it), up to and including the `-----END` line, or to
    /// the end. A commented-out one may just stand in a note: it takes in
    /// other lines only where its end line does follow, and of these no
    /// variable (see [`may_be_key_end`](Self::may_be_key_end)). The flag says
    /// that the last key has no end.
    pub fn key_body(&self) -> (Vec<bool>, bool) {
        let (mut open, mut noted) = (false, false);
        let ends = |from: usize| {
            let mut rest = self.items[from..].iter();
            let next = rest.find(|i| i.ends_key() || i.opens_key());
            next.is_some_and(LineKind::ends_key)
        };
        let body = self
            .items
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let inside = open;
                open = match inside {
                    true => !item.ends_key(),
                    false => {
                        noted = item.is_commented();
                        item.opens_key() && (!noted || ends(i + 1))
                    }
                };
                inside && (!noted || !item.is_variable() || self.may_be_key_end(i))
            })
            .collect();
        (body, open)
    }

    /// No line of a key is a variable, whatever it reads like: its letters
    /// would be shown, and copied, as a name. Gives whether a key has no end.
    fn hide_key_body(&mut self) -> bool {
        let (body, open) = self.key_body();
        let items = std::mem::take(&mut self.items);
        for (item, inside) in items.into_iter().zip(body) {
            match item {
                LineKind::Entry {
                    raw_lines,
                    line_eols,
                    ..
                } if inside => self.items.extend(
                    raw_lines
                        .into_iter()
                        .zip(line_eols)
                        .map(|(raw, eol)| LineKind::Invalid { raw, eol }),
                ),
                LineKind::Disabled { raw, eol, .. } if inside => {
                    self.items.push(LineKind::Comment { raw, eol });
                }
                item => self.items.push(item),
            }
        }
        open
    }

    /// Reconstruct the exact text (including original BOM and per-line endings).
    pub fn serialize(&self) -> String {
        let mut out = String::new();
        if self.has_bom {
            out.push('\u{FEFF}');
        }
        for item in &self.items {
            match item {
                LineKind::Blank { raw, eol }
                | LineKind::Comment { raw, eol }
                | LineKind::Disabled { raw, eol, .. }
                | LineKind::Invalid { raw, eol } => {
                    out.push_str(raw);
                    out.push_str(eol);
                }
                LineKind::Entry {
                    raw_lines,
                    line_eols,
                    ..
                } => {
                    for (l, eol) in raw_lines.iter().zip(line_eols.iter()) {
                        out.push_str(l);
                        out.push_str(eol);
                    }
                }
            }
        }
        out
    }

    /// Whether what is shown as the value of item `idx` may not be all of it:
    /// a quote that is not closed (or closed by what is likely the quote of
    /// another line), text behind the closing quote, or the first line of a
    /// key without quotes.
    pub fn end_unknown(&self, idx: usize) -> bool {
        let Some(item @ LineKind::Entry { quote, .. }) = self.items.get(idx) else {
            return false;
        };
        match item.shape() {
            _ if item.opens_key() => true,
            Shape::Key | Shape::Mixed => true,
            // (a `\` at the end of the file has the whole value)
            Shape::Open => *quote != Quote::None,
            _ => false,
        }
    }

    /// Why item `idx` cannot be edited here. Changing it would rewrite all of
    /// its lines as one.
    pub fn edit_refusal(&self, idx: usize) -> Option<String> {
        let item = self.items.get(idx)?;
        let shape = match item {
            // (a commented-out line ends where it ends)
            LineKind::Disabled { raw, .. } => match commented_in(raw)?.shape() {
                Shape::Mixed => Shape::Mixed,
                _ => Shape::Line,
            },
            _ => item.shape(),
        };
        match shape {
            Shape::Line => None,
            Shape::Mixed => Some(mixed_msg()),
            Shape::Lines => Some(over_lines_msg()),
            Shape::Key => Some(key_msg()),
            Shape::Open => Some(open_msg()),
        }
    }

    /// Why item `idx` cannot be deleted here: where it ends is not known, or
    /// it is one line of a key.
    pub fn delete_refusal(&self, idx: usize) -> Option<String> {
        match self.items.get(idx)?.shape() {
            Shape::Open => Some(open_msg()),
            Shape::Key => Some(key_msg()),
            _ => self.is_in_key(idx).then(key_msg),
        }
    }

    /// Whether item `idx` is a line of a key without quotes.
    fn is_in_key(&self, idx: usize) -> bool {
        if self.key_body().0.get(idx) == Some(&true) {
            return true;
        }
        let Some(LineKind::Invalid { raw, .. }) = self.items.get(idx) else {
            return false;
        };
        if is_pem_begin(raw.trim()) {
            return true;
        }
        for item in self.items[..idx].iter().rev() {
            match item {
                LineKind::Blank { .. } | LineKind::Comment { .. } => {}
                LineKind::Invalid { raw, .. } if is_pem_end(raw.trim()) => return false,
                LineKind::Invalid { raw, .. } if is_pem_begin(raw.trim()) => return true,
                LineKind::Invalid { .. } => {}
                LineKind::Entry { .. } => return item.begins_key(),
                LineKind::Disabled { .. } => return false,
            }
        }
        false
    }

    /// Why item `idx` cannot be commented out or in here.
    pub fn toggle_refusal(&self, idx: usize) -> Option<String> {
        let item = self.items.get(idx)?;
        let shape = match item {
            // (an open line that comes back would swallow those below it)
            LineKind::Disabled { raw, .. } => commented_in(raw)?.shape(),
            _ => item.shape(),
        };
        match shape {
            Shape::Line | Shape::Mixed => None,
            Shape::Lines => Some(over_lines_msg()),
            Shape::Key => Some(key_msg()),
            Shape::Open => Some(open_msg()),
        }
    }

    /// Why nothing can be added: the new line would become part of the last one.
    pub fn add_refusal(&self) -> Option<String> {
        if self.in_key {
            return Some(key_msg());
        }
        (self.items.last()?.shape() == Shape::Open).then(open_msg)
    }

    /// Add a new active `KEY=VALUE` entry at the end of the document,
    /// returning its index in [`Self::items`].
    pub fn add_entry(&mut self, key: &str, value: &str) -> Result<usize, String> {
        let key = key.trim();
        if !is_valid_key(key) {
            return Err(invalid_key_msg(key));
        }
        if let Some(why) = self.add_refusal() {
            return Err(why);
        }
        let default_eol = self.eol;
        self.end_last_line();
        let (quote, formatted) = format_value(value, Quote::None);
        let raw = format!("{key}={formatted}");
        let idx = self.items.len();
        self.items.push(LineKind::Entry {
            key: key.to_string(),
            value: value.to_string(),
            exported: false,
            quote,
            inline_comment: None,
            raw_lines: vec![raw],
            line_eols: vec![default_eol],
            unclosed: false,
        });
        Ok(idx)
    }

    /// Give the active variable `at` the value of the active `from` of
    /// `source`, written as it is there (its quotes and all, or with quotes
    /// where it lacks them): what a shell makes of it stays the same. `export`, the comment and the line end of
    /// `at` stay. `None`: nothing changed, one of the two is no line that can
    /// be taken apart.
    pub fn take_value(&mut self, at: usize, source: &EnvDoc, from: usize) -> Option<()> {
        let LineKind::Entry {
            value: new,
            quote: new_quote,
            raw_lines: written,
            ..
        } = source.items.get(from)?
        else {
            return None;
        };
        let [line] = written.as_slice() else {
            return None;
        };
        let (_, _, rhs) = split_assignment(line)?;
        // one without quotes that a shell would not take gets them, but none
        // round what a shell makes something of: that would end it
        let live = new.contains(['$', '`']) || new.starts_with('~');
        let (new_quote, written) = match new_quote {
            Quote::None if !live => format_value(new, Quote::None),
            as_is => (*as_is, written_value(rhs, *as_is)?.to_string()),
        };
        let LineKind::Entry {
            key,
            value,
            exported,
            quote,
            inline_comment,
            raw_lines,
            ..
        } = self.items.get_mut(at)?
        else {
            return None;
        };
        *raw_lines = vec![format_assignment(
            *exported,
            key,
            &written,
            inline_comment.as_deref(),
        )];
        *value = new.clone();
        *quote = new_quote;
        Some(())
    }

    /// Update an existing active (`Entry`) or commented (`Disabled`) variable
    /// at `item_idx`, preserving `export`, quote preference, inline comments,
    /// and line ending. With neither key nor value new, nothing changes.
    pub fn update_entry(&mut self, item_idx: usize, key: &str, value: &str) -> Result<(), String> {
        let key = key.trim();
        if !is_valid_key(key) {
            return Err(invalid_key_msg(key));
        }
        if let Some(why) = self.edit_refusal(item_idx) {
            return Err(why);
        }
        let Some(slot) = self.items.get_mut(item_idx) else {
            return Err(crate::i18n::t("항목이 없음", "Entry not found").to_string());
        };
        match slot {
            LineKind::Entry {
                key: cur_key,
                value: cur_val,
                exported,
                quote,
                inline_comment,
                raw_lines,
                ..
            } => {
                if cur_key == key && cur_val == value {
                    return Ok(());
                }
                let expands = raw_lines.first().is_some_and(|l| expands(l, *quote));
                let (new_quote, formatted) = format_new(value, *quote, cur_val, expands)?;
                *raw_lines = vec![format_assignment(
                    *exported,
                    key,
                    &formatted,
                    inline_comment.as_deref(),
                )];
                *cur_key = key.to_string();
                *cur_val = value.to_string();
                *quote = new_quote;
                Ok(())
            }
            LineKind::Disabled {
                key: cur_key,
                value: cur_val,
                exported,
                quote,
                inline_comment,
                raw,
                ..
            } => {
                if cur_key == key && cur_val == value {
                    return Ok(());
                }
                let expands = uncommented(raw).is_some_and(|l| expands(&l, *quote));
                let (new_quote, formatted) = format_new(value, *quote, cur_val, expands)?;
                let line = format_assignment(*exported, key, &formatted, inline_comment.as_deref());
                *raw = format!("# {line}");
                *cur_key = key.to_string();
                *cur_val = value.to_string();
                *quote = new_quote;
                Ok(())
            }
            _ => {
                Err(crate::i18n::t("편집할 수 없는 줄임", "This line cannot be edited").to_string())
            }
        }
    }

    /// The last item gets a line end, so that what comes is a line of its own.
    fn end_last_line(&mut self) {
        let default_eol = self.eol;
        let end = match self.items.last_mut() {
            Some(
                LineKind::Blank { eol, .. }
                | LineKind::Comment { eol, .. }
                | LineKind::Disabled { eol, .. }
                | LineKind::Invalid { eol, .. },
            ) => Some(eol),
            Some(LineKind::Entry { line_eols, .. }) => line_eols.last_mut(),
            None => None,
        };
        if let Some(eol) = end.filter(|e| e.is_empty()) {
            *eol = default_eol;
        }
    }

    /// Append the lines of the entries `idx` of `other` as they are there
    /// (value, quotes, comment), with this document's line ends. Those over
    /// several lines or not closed are left out. Gives how many were added.
    pub fn add_from(&mut self, other: &EnvDoc, idx: &[usize]) -> Result<usize, String> {
        if let Some(why) = self.add_refusal() {
            return Err(why);
        }
        let mut added = 0;
        for item in idx.iter().filter_map(|&i| other.items.get(i)) {
            if !matches!(item.shape(), Shape::Line | Shape::Mixed) {
                continue;
            }
            let mut item = item.clone();
            let LineKind::Entry { line_eols, .. } = &mut item else {
                continue;
            };
            line_eols.fill(self.eol);
            self.end_last_line();
            self.items.push(item);
            added += 1;
        }
        Ok(added)
    }

    /// Append `KEY=` (with `export` where `other` has it) for the entries
    /// `idx` of `other`: never a value nor a comment of it, which may be
    /// secrets. Gives how many were added.
    pub fn add_names(&mut self, other: &EnvDoc, idx: &[usize]) -> Result<usize, String> {
        if let Some(why) = self.add_refusal() {
            return Err(why);
        }
        let mut added = 0;
        for item in idx.iter().filter_map(|&i| other.items.get(i)) {
            let LineKind::Entry { key, exported, .. } = item else {
                continue;
            };
            let export = if *exported { "export " } else { "" };
            self.end_last_line();
            self.items.push(LineKind::Entry {
                key: key.clone(),
                value: String::new(),
                exported: *exported,
                quote: Quote::None,
                inline_comment: None,
                raw_lines: vec![format!("{export}{key}=")],
                line_eols: vec![self.eol],
                unclosed: false,
            });
            added += 1;
        }
        Ok(added)
    }

    /// Remove item at `item_idx`.
    pub fn remove_item(&mut self, item_idx: usize) -> Result<LineKind, String> {
        if let Some(why) = self.delete_refusal(item_idx) {
            return Err(why);
        }
        if item_idx < self.items.len() {
            Ok(self.items.remove(item_idx))
        } else {
            Err(crate::i18n::t("항목이 없음", "Entry not found").to_string())
        }
    }

    /// Toggle an entry between active (`KEY=VALUE`) and commented (`# KEY=VALUE`).
    /// Returns `Ok(true)` if now active, `Ok(false)` if now commented.
    pub fn toggle_comment(&mut self, item_idx: usize) -> Result<bool, String> {
        if let Some(why) = self.toggle_refusal(item_idx) {
            return Err(why);
        }
        let default_eol = self.eol;
        let Some(slot) = self.items.get_mut(item_idx) else {
            return Err(crate::i18n::t("항목이 없음", "Entry not found").to_string());
        };
        match slot {
            LineKind::Entry {
                key,
                value,
                exported,
                quote,
                inline_comment,
                raw_lines,
                line_eols,
                ..
            } => {
                *slot = LineKind::Disabled {
                    key: key.clone(),
                    value: value.clone(),
                    exported: *exported,
                    quote: *quote,
                    inline_comment: inline_comment.clone(),
                    raw: format!("# {}", raw_lines.concat()),
                    eol: line_eols.last().copied().unwrap_or(default_eol),
                };
                Ok(false)
            }
            LineKind::Disabled {
                key,
                value,
                exported,
                quote,
                inline_comment,
                raw,
                eol,
            } => {
                let Some(line) = uncommented(raw) else {
                    return Err(cannot_toggle_msg());
                };
                *slot = LineKind::Entry {
                    key: key.clone(),
                    value: value.clone(),
                    exported: *exported,
                    quote: *quote,
                    inline_comment: inline_comment.clone(),
                    raw_lines: vec![line],
                    line_eols: vec![*eol],
                    unclosed: false,
                };
                Ok(true)
            }
            _ => Err(cannot_toggle_msg()),
        }
    }

    /// Active keys that appear more than once in this document.
    pub fn duplicate_keys(&self) -> std::collections::HashSet<String> {
        let mut seen = std::collections::HashSet::new();
        let mut dups = std::collections::HashSet::new();
        for item in &self.items {
            if let LineKind::Entry { key, .. } = item
                && !seen.insert(key.as_str())
            {
                dups.insert(key.clone());
            }
        }
        dups
    }
}

/// Active entries of `want` whose key stands in `have` neither active nor
/// commented out: each key once, by its last line (which is the one that
/// counts for a shell), in the order of those lines.
pub fn missing_keys(have: &EnvDoc, want: &EnvDoc) -> Vec<usize> {
    let mut seen: std::collections::HashSet<&str> = have
        .items
        .iter()
        .filter_map(|item| match item {
            LineKind::Entry { key, .. } | LineKind::Disabled { key, .. } => Some(key.as_str()),
            _ => None,
        })
        .collect();
    let mut missing: Vec<usize> = want
        .items
        .iter()
        .enumerate()
        .rev()
        .filter_map(|(i, item)| match item {
            LineKind::Entry { key, .. } => seen.insert(key).then_some(i),
            _ => None,
        })
        .collect();
    missing.reverse();
    missing
}

/// How far an item reaches.
#[derive(Debug, PartialEq, Eq)]
enum Shape {
    Line,
    /// One line, with more behind the closing quote (`"x"y`): that is no part
    /// of the value that is shown.
    Mixed,
    /// A quoted value over several lines, closed.
    Lines,
    /// The beginning of a key without quotes.
    Key,
    /// A quote that is not closed, or a `\` at the end of the line.
    Open,
}

impl LineKind {
    fn shape(&self) -> Shape {
        let LineKind::Entry {
            quote,
            raw_lines,
            unclosed,
            ..
        } = self
        else {
            return Shape::Line;
        };
        let (Some(first), Some(last)) = (raw_lines.first(), raw_lines.last()) else {
            return Shape::Line;
        };
        let one = raw_lines.len() == 1;
        let quote = match quote {
            _ if self.begins_key() => return Shape::Key,
            _ if *unclosed => return Shape::Open,
            Quote::None if trailing_backslash_odd(first) => return Shape::Open,
            Quote::None => return Shape::Line,
            Quote::Single => '\'',
            Quote::Double => '"',
        };
        let rest = match split_assignment(first) {
            Some((.., rhs)) if one => rhs.trim_start_matches([' ', '\t']).get(1..).unwrap_or(""),
            _ => last,
        };
        let clean = find_closing_quote(rest, quote).is_some_and(|end| {
            let after = rest[end + 1..].trim();
            after.is_empty() || after.starts_with('#')
        });
        match (one, clean) {
            (true, true) => Shape::Line,
            (true, false) => Shape::Mixed,
            (false, true) => Shape::Lines,
            // (it was likely the quote of another line)
            (false, false) => Shape::Open,
        }
    }

    fn is_commented(&self) -> bool {
        match self {
            LineKind::Comment { .. } | LineKind::Disabled { .. } => true,
            LineKind::Invalid { raw, .. } => raw.trim_start().starts_with('#'),
            _ => false,
        }
    }

    /// Read as a variable, commented out or not.
    fn is_variable(&self) -> bool {
        matches!(self, LineKind::Entry { .. } | LineKind::Disabled { .. })
    }

    /// A key without quotes starts here and goes on below.
    fn opens_key(&self) -> bool {
        let text = match self {
            LineKind::Entry {
                value,
                quote: Quote::None,
                ..
            }
            | LineKind::Disabled {
                value,
                quote: Quote::None,
                ..
            } => value,
            LineKind::Comment { raw, .. } | LineKind::Invalid { raw, .. } => {
                raw.trim().trim_start_matches(['#', ' ', '\t'])
            }
            _ => return false,
        };
        text.starts_with("-----BEGIN ") && !text.contains("-----END ")
    }

    /// The line that ends such a key.
    fn ends_key(&self) -> bool {
        let end = |line: &String| line.contains("-----END ");
        match self {
            LineKind::Entry { raw_lines, .. } => raw_lines.iter().any(end),
            LineKind::Blank { raw, .. }
            | LineKind::Comment { raw, .. }
            | LineKind::Disabled { raw, .. }
            | LineKind::Invalid { raw, .. } => end(raw),
        }
    }

    /// `KEY=-----BEGIN …` without quotes: the lines below belong to it.
    fn begins_key(&self) -> bool {
        matches!(self, LineKind::Entry { value, quote: Quote::None, .. } if is_pem_begin(value))
    }
}

/// The line that commenting in `raw` gives.
fn uncommented(raw: &str) -> Option<String> {
    let rest = raw.trim_start_matches([' ', '\t']).strip_prefix('#')?;
    let line = rest.strip_prefix(' ').unwrap_or(rest);
    (!line.trim().is_empty()).then(|| line.to_string())
}

/// What commenting in `raw` gives.
fn commented_in(raw: &str) -> Option<LineKind> {
    EnvDoc::parse(&uncommented(raw)?).items.into_iter().next()
}

/// Whether a shell would expand a `$` in the value of the assignment `line`.
fn expands(line: &str, quote: Quote) -> bool {
    let Some((_, _, rhs)) = split_assignment(line) else {
        return false;
    };
    let rhs = rhs.trim_start_matches([' ', '\t']);
    let value = match quote {
        Quote::Single => return false,
        Quote::None => split_inline_comment(rhs).0,
        Quote::Double => {
            let inner = rhs.strip_prefix('"').unwrap_or(rhs);
            find_closing_quote(inner, '"').map_or(inner, |end| &inner[..end])
        }
    };
    let mut escaped = false;
    value.chars().any(|c| {
        let live = c == '$' && !escaped;
        escaped = c == '\\' && !escaped;
        live
    })
}

/// The way out of what the window will not change. (F4 inside it edits here.)
pub fn way_out() -> &'static str {
    crate::i18n::t("q로 닫고 패널에서 F4", "press q, then F4 on the file")
}

fn open_msg() -> String {
    let out = way_out();
    crate::tr!(
        "닫히지 않은 따옴표나 끝의 \\: {out}",
        "Unclosed quote or trailing \\: {out}"
    )
}

fn key_msg() -> String {
    let out = way_out();
    crate::tr!("따옴표 없는 여러 줄 키: {out}", "Key without quotes: {out}")
}

fn mixed_msg() -> String {
    let out = way_out();
    crate::tr!(
        "따옴표 뒤에 글자가 더 있음: {out}",
        "Text behind the closing quote: {out}"
    )
}

/// In quotes `~` is no folder any more.
fn home_msg() -> String {
    let out = way_out();
    crate::tr!(
        "~ 경로에는 공백과 기호를 쓸 수 없음: {out}",
        "No spaces or signs in a ~ path: {out}"
    )
}

fn over_lines_msg() -> String {
    let out = way_out();
    crate::tr!("여러 줄 값: {out}", "Value over several lines: {out}")
}

fn cannot_toggle_msg() -> String {
    crate::i18n::t("주석 전환할 수 없는 줄임", "Cannot toggle comment here").to_string()
}

fn invalid_key_msg(key: &str) -> String {
    if key.is_empty() {
        crate::i18n::t("키 이름을 입력하세요", "Enter a key name").to_string()
    } else {
        crate::i18n::t(
            "키 이름은 영문·숫자·밑줄만 가능하며 숫자로 시작할 수 없음",
            "Key must use ASCII letters, digits, or _ and not start with a digit",
        )
        .to_string()
    }
}

/// Whether the `$` before `rest` only stands for a variable: `$NAME`,
/// `${NAME}`, or one with a text for when it is not set (`${NAME:-text}`).
/// Everything else runs or computes something: `$(…)`, `${NAME[…]}`.
fn names_variable(rest: &str) -> bool {
    let (braced, rest) = match rest.strip_prefix('{') {
        Some(inner) => (true, inner),
        None => (false, rest),
    };
    let end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(rest.len());
    let (name, after) = rest.split_at(end);
    if name.is_empty() || name.starts_with(|c: char| c.is_ascii_digit()) {
        return false;
    }
    let otherwise = |s: &str| s.starts_with(['-', '+']) && s.contains('}');
    !braced || after.starts_with('}') || otherwise(after.strip_prefix(':').unwrap_or(after))
}

fn escape_double(value: &str, expands: bool) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for (at, c) in value.char_indices() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '`' => out.push_str("\\`"),
            '$' if !(expands && names_variable(&value[at + 1..])) => out.push_str("\\$"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// Whether a shell that sources the file would not take `c` as it stands.
fn special(c: char) -> bool {
    c.is_whitespace() || c.is_control() || "#\"'\\$`;&|()<>*?[]{}~!".contains(c)
}

/// Format `value` safely for a `.env` assignment, respecting `preferred` when
/// safe. Nothing in it is run or expanded by a shell.
pub fn format_value(value: &str, preferred: Quote) -> (Quote, String) {
    if value.is_empty() {
        return (Quote::None, String::new());
    }
    if preferred == Quote::None && !value.chars().any(special) {
        return (Quote::None, value.to_string());
    }
    let can_single = !value.chars().any(|c| c.is_control() || c == '\'');
    if preferred != Quote::Double && can_single {
        return (Quote::Single, format!("'{value}'"));
    }
    (Quote::Double, escape_double(value, false))
}

/// [`format_value`] for a value that replaces `old`: where that `expands`
/// variables or begins with the home folder, the new one does too.
fn format_new(
    value: &str,
    preferred: Quote,
    old: &str,
    expands: bool,
) -> Result<(Quote, String), String> {
    let plain = match value.strip_prefix('~') {
        Some(rest) if old.starts_with('~') => rest,
        _ => value,
    };
    let quoted = |(at, c): (usize, char)| match c {
        '$' => !(expands && names_variable(&plain[at + 1..])),
        _ => special(c),
    };
    if preferred == Quote::None && !plain.char_indices().any(quoted) {
        return Ok((Quote::None, value.to_string()));
    }
    let home = |v: &str| v == "~" || v.starts_with("~/");
    if preferred == Quote::None && home(old) && home(value) {
        return Err(home_msg());
    }
    if !expands || value.is_empty() {
        return Ok(format_value(value, preferred));
    }
    Ok((Quote::Double, escape_double(value, true)))
}

fn format_assignment(
    exported: bool,
    key: &str,
    formatted_val: &str,
    comment: Option<&str>,
) -> String {
    let prefix = if exported {
        format!("export {key}=")
    } else {
        format!("{key}=")
    };
    match comment {
        Some(c) if !c.is_empty() => format!("{prefix}{formatted_val} {c}"),
        _ => format!("{prefix}{formatted_val}"),
    }
}

/// Whether `key` is a valid `.env` identifier (`[A-Za-z_][A-Za-z0-9_]*`).
pub fn is_valid_key(key: &str) -> bool {
    let mut chars = key.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Split `[export ]KEY=RHS` when `KEY` is a valid env identifier, also
/// reporting whether whitespace appeared immediately before `=`.
fn split_assignment_raw(s: &str) -> Option<(bool, &str, &str, bool)> {
    let s = s.trim_start_matches([' ', '\t']);
    let (exported, rest) = match s.strip_prefix("export") {
        Some(after) if after.starts_with([' ', '\t']) => {
            (true, after.trim_start_matches([' ', '\t']))
        }
        _ => (false, s),
    };
    let (left, rhs) = rest.split_once('=')?;
    let space_before_eq = left.ends_with([' ', '\t']);
    let key = left.trim_end_matches([' ', '\t']);
    is_valid_key(key).then_some((exported, key, rhs, space_before_eq))
}

fn split_assignment(s: &str) -> Option<(bool, &str, &str)> {
    let (exported, key, rhs, _) = split_assignment_raw(s)?;
    Some((exported, key, rhs))
}

/// [`split_assignment`], but not of what is the end of a key (`ABCd12==`): its
/// letters would be shown as a name.
fn split_variable(s: &str) -> Option<(bool, &str, &str)> {
    let (exported, key, rhs, space_before_eq) = split_assignment_raw(s)?;
    let tail =
        rhs.trim_end() == "=" && looks_like_base64_tail(exported, key, rhs, space_before_eq, false);
    (!tail).then_some((exported, key, rhs))
}

/// The value of an assignment as its line has it, quotes and all.
fn written_value(rhs: &str, quote: Quote) -> Option<&str> {
    let rhs = rhs.trim_start_matches([' ', '\t']);
    let mark = match quote {
        Quote::None => return Some(split_inline_comment(rhs).0),
        Quote::Single => '\'',
        Quote::Double => '"',
    };
    let end = find_closing_quote(rhs.strip_prefix(mark)?, mark)?;
    rhs.get(..end + 2)
}

fn trailing_backslash_odd(s: &str) -> bool {
    s.bytes().rev().take_while(|&b| b == b'\\').count() % 2 == 1
}

/// Find the byte index of the closing quote in `s` (which begins *after* the
/// opening quote). For `"`, backslash escapes the next character; for `'`,
/// every character is literal.
fn find_closing_quote(s: &str, quote: char) -> Option<usize> {
    if quote == '\'' {
        return s.find('\'');
    }
    let mut escaped = false;
    for (idx, ch) in s.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            return Some(idx);
        }
    }
    None
}

fn unescape_double(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('$') => out.push('$'),
                Some('`') => out.push('`'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Split an unquoted value from an inline `# ...` comment (only when `#` is
/// preceded by whitespace).
fn split_inline_comment(s: &str) -> (&str, Option<String>) {
    let bytes = s.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b'#' && (i == 0 || matches!(bytes[i - 1], b' ' | b'\t')) {
            return (s[..i].trim_end(), Some(s[i..].trim_end().to_string()));
        }
    }
    (s.trim_end(), None)
}

fn trailing_comment(after_quote: &str) -> Option<String> {
    let t = after_quote.trim();
    t.starts_with('#').then(|| t.to_string())
}

fn parse_single_line_value(rhs: &str) -> (String, Quote, Option<String>, bool) {
    let trimmed = rhs.trim_start_matches([' ', '\t']);
    if let Some(rest) = trimmed.strip_prefix('"') {
        return match find_closing_quote(rest, '"') {
            Some(end) => (
                unescape_double(&rest[..end]),
                Quote::Double,
                trailing_comment(&rest[end + 1..]),
                false,
            ),
            None => (unescape_double(rest), Quote::Double, None, true),
        };
    }
    if let Some(rest) = trimmed.strip_prefix('\'') {
        return match find_closing_quote(rest, '\'') {
            Some(end) => (
                rest[..end].to_string(),
                Quote::Single,
                trailing_comment(&rest[end + 1..]),
                false,
            ),
            None => (rest.to_string(), Quote::Single, None, true),
        };
    }
    let (val, comment) = split_inline_comment(trimmed);
    (val.to_string(), Quote::None, comment, false)
}

fn parse_entry(
    exported: bool,
    key: &str,
    rhs: &str,
    rest_lines: &[(&str, &'static str)],
) -> (LineKind, usize) {
    let (first_line, first_eol) = rest_lines[0];
    let trimmed = rhs.trim_start_matches([' ', '\t']);
    if trimmed.starts_with('"') || trimmed.starts_with('\'') {
        let quote_ch = trimmed.chars().next().expect("checked");
        let quote = if quote_ch == '"' {
            Quote::Double
        } else {
            Quote::Single
        };
        let after_open = &trimmed[1..];
        if let Some(end) = find_closing_quote(after_open, quote_ch) {
            let raw_val = &after_open[..end];
            let value = if quote == Quote::Double {
                unescape_double(raw_val)
            } else {
                raw_val.to_string()
            };
            let inline_comment = trailing_comment(&after_open[end + 1..]);
            return (
                LineKind::Entry {
                    key: key.to_string(),
                    value,
                    exported,
                    quote,
                    inline_comment,
                    raw_lines: vec![first_line.to_string()],
                    line_eols: vec![first_eol],
                    unclosed: false,
                },
                1,
            );
        }
        // Multiline quoted value: consume until matching closing quote or EOF.
        let mut raw_lines = vec![first_line.to_string()];
        let mut line_eols = vec![first_eol];
        let mut acc = after_open.to_string();
        let mut consumed = 1;
        let mut inline_comment = None;
        let mut unclosed = true;
        while consumed < rest_lines.len() {
            let (next, next_eol) = rest_lines[consumed];
            raw_lines.push(next.to_string());
            line_eols.push(next_eol);
            consumed += 1;
            acc.push('\n');
            if let Some(end) = find_closing_quote(next, quote_ch) {
                acc.push_str(&next[..end]);
                inline_comment = trailing_comment(&next[end + 1..]);
                unclosed = false;
                break;
            }
            acc.push_str(next);
        }
        let value = if quote == Quote::Double {
            unescape_double(&acc)
        } else {
            acc
        };
        return (
            LineKind::Entry {
                key: key.to_string(),
                value,
                exported,
                quote,
                inline_comment,
                raw_lines,
                line_eols,
                unclosed,
            },
            consumed,
        );
    }

    // Unquoted value, possibly with backslash line continuations.
    let mut raw_lines = vec![first_line.to_string()];
    let mut line_eols = vec![first_eol];
    let mut consumed = 1;
    let mut cur = trimmed;
    let mut joined = String::new();
    while trailing_backslash_odd(cur) && consumed < rest_lines.len() {
        joined.push_str(&cur[..cur.len() - 1]);
        let (next, next_eol) = rest_lines[consumed];
        raw_lines.push(next.to_string());
        line_eols.push(next_eol);
        consumed += 1;
        cur = next;
    }
    let (tail, inline_comment) = split_inline_comment(cur);
    joined.push_str(tail);
    (
        LineKind::Entry {
            key: key.to_string(),
            value: joined,
            exported,
            quote: Quote::None,
            inline_comment,
            raw_lines,
            line_eols,
            unclosed: false,
        },
        consumed,
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MaskState {
    Normal,
    InQuote(char),
    InBackslash,
    InPem,
}

/// A line that opens a key: one that also holds its end opens nothing.
fn is_pem_begin(s: &str) -> bool {
    let t = s.trim();
    t.starts_with("-----BEGIN ") && t.ends_with("-----") && !t.contains("-----END ")
}

/// A line without its `#`, spaces aside.
fn bare_line(line: &str) -> &str {
    line.trim().trim_start_matches(['#', ' ', '\t'])
}

fn is_base64(s: &str) -> bool {
    s.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/'))
}

/// A line of the middle of a key: 16 or more base64 letters and nothing else
/// (a divider of `/` or `+` alone is none, nor is a checksum).
fn is_base64_line(line: &str) -> bool {
    let bare = bare_line(line);
    let hex = |b: u8| b.is_ascii_hexdigit() || matches!(b, b'/' | b'+');
    bare.len() >= 16 && is_base64(bare) && !bare.bytes().all(hex)
}

/// `NAME=`, as nearly all variables are written: capitals and digits, or a
/// word in small letters.
fn has_usual_name(line: &str) -> bool {
    let name = bare_line(line).strip_suffix('=').unwrap_or("=");
    let capitals = name.starts_with(|c: char| c.is_ascii_uppercase())
        && (name.bytes()).all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
    capitals || (!name.is_empty() && name.bytes().all(|b| b.is_ascii_lowercase()))
}

/// The form of the last line of a key: base64 letters, then `=` or `==`.
fn is_key_end(line: &str) -> bool {
    let bare = bare_line(line);
    let letters = bare.trim_end_matches('=');
    !letters.is_empty() && (1..=2).contains(&(bare.len() - letters.len())) && is_base64(letters)
}

fn is_pem_end(s: &str) -> bool {
    let t = s.trim();
    t.starts_with("-----END ") && t.ends_with("-----")
}

/// Whether `rhs` represents an empty value (`KEY=`, `KEY=""`, `KEY=''`,
/// `KEY= # comment`, `KEY="" # comment`). Fails closed on `KEY=#secret`
/// (no whitespace before `#`).
fn is_empty_rhs(rhs: &str) -> bool {
    let has_leading_ws = rhs.starts_with([' ', '\t']);
    let t = rhs.trim_start_matches([' ', '\t']);
    if t.is_empty() {
        return true;
    }
    if has_leading_ws && t.starts_with('#') {
        return true;
    }
    if let Some(rest) = t.strip_prefix('"')
        && let Some(end) = find_closing_quote(rest, '"')
    {
        let after = rest[end + 1..].trim();
        return rest[..end].is_empty() && (after.is_empty() || after.starts_with('#'));
    }
    if let Some(rest) = t.strip_prefix('\'')
        && let Some(end) = find_closing_quote(rest, '\'')
    {
        let after = rest[end + 1..].trim();
        return rest[..end].is_empty() && (after.is_empty() || after.starts_with('#'));
    }
    false
}

/// Detect base64 / PEM padding tails (`MIIEowIBAAKCAQEAabc123==`,
/// `QUJDREVGRzA=`, `ABCDEFGH12345678=`, etc.) that would otherwise look like a
/// `KEY=` assignment.
fn looks_like_base64_tail(
    exported: bool,
    key: &str,
    rhs: &str,
    space_before_eq: bool,
    from_middle: bool,
) -> bool {
    if exported || space_before_eq {
        return false;
    }
    let rhs_trimmed = rhs.trim_end();
    let has_lower = key.bytes().any(|b| b.is_ascii_lowercase());
    let has_upper = key.bytes().any(|b| b.is_ascii_uppercase());
    let has_digit = key.bytes().any(|b| b.is_ascii_digit());
    let has_underscore = key.contains('_');
    let all_upper = key.bytes().all(|b| b.is_ascii_uppercase());

    // (in the middle of a file any `...==` may be the end of a key's body)
    if from_middle && rhs.starts_with('=') {
        return true;
    }
    // `...==` base64 double-padding
    if rhs_trimmed == "=" {
        return key.len() >= 8
            || (has_lower && has_upper)
            || (has_lower && has_digit)
            || (has_upper && has_digit);
    }
    // Value starting with `=` on a long or mixed-case/digit "key"
    if rhs.starts_with('=') {
        return key.len() >= 40
            || (has_lower && has_digit)
            || (has_upper && has_lower && key.len() >= 12);
    }
    // `...=` base64 single-padding (empty rhs): fail closed when no `_`,
    // at least 8 chars, and not purely uppercase ASCII (so `HOSTNAME=` stays).
    if rhs_trimmed.is_empty() {
        if !has_underscore && key.len() >= 8 && !all_upper {
            return true;
        }
        if key.len() >= 40 && ((has_lower && has_digit) || (has_upper && has_lower)) {
            return true;
        }
    }
    false
}

fn mask_assignment(exported: bool, key: &str, rhs: &str) -> (String, MaskState) {
    let prefix = if exported {
        format!("export {key}=")
    } else {
        format!("{key}=")
    };
    let trimmed = rhs.trim_start_matches([' ', '\t']);
    if let Some(rest) = trimmed.strip_prefix('"') {
        return match find_closing_quote(rest, '"') {
            Some(end) => {
                let inner = &rest[..end];
                let after = rest[end + 1..].trim();
                let clean_after = after.is_empty() || after.starts_with('#');
                if inner.is_empty() && clean_after {
                    (prefix, MaskState::Normal)
                } else {
                    (format!("{prefix}{MASK}"), MaskState::Normal)
                }
            }
            None => (format!("{prefix}{MASK}"), MaskState::InQuote('"')),
        };
    }
    if let Some(rest) = trimmed.strip_prefix('\'') {
        return match find_closing_quote(rest, '\'') {
            Some(end) => {
                let inner = &rest[..end];
                let after = rest[end + 1..].trim();
                let clean_after = after.is_empty() || after.starts_with('#');
                if inner.is_empty() && clean_after {
                    (prefix, MaskState::Normal)
                } else {
                    (format!("{prefix}{MASK}"), MaskState::Normal)
                }
            }
            None => (format!("{prefix}{MASK}"), MaskState::InQuote('\'')),
        };
    }
    if is_pem_begin(trimmed) {
        return (format!("{prefix}{MASK}"), MaskState::InPem);
    }
    if trailing_backslash_odd(trimmed) {
        return (format!("{prefix}{MASK}"), MaskState::InBackslash);
    }
    if is_empty_rhs(rhs) {
        (prefix, MaskState::Normal)
    } else {
        (format!("{prefix}{MASK}"), MaskState::Normal)
    }
}

/// Stateful line-by-line `.env` masker (shared by whole-slice masking and
/// streaming content search).
#[derive(Debug, Clone)]
pub struct LineMasker {
    state: MaskState,
    from_middle: bool,
}

impl LineMasker {
    pub fn new(from_middle: bool) -> Self {
        Self {
            state: MaskState::Normal,
            from_middle,
        }
    }

    pub fn mask_line(&mut self, line: &str) -> String {
        match self.state {
            MaskState::InQuote(q) => {
                if let Some(end) = find_closing_quote(line, q) {
                    let after = line[end + 1..].trim();
                    if after.is_empty() || after.starts_with('#') {
                        self.state = MaskState::Normal;
                    }
                }
                MASK.to_string()
            }
            MaskState::InBackslash => {
                if !trailing_backslash_odd(line) {
                    self.state = MaskState::Normal;
                }
                MASK.to_string()
            }
            MaskState::InPem => {
                if is_pem_end(line) {
                    self.state = MaskState::Normal;
                }
                MASK.to_string()
            }
            MaskState::Normal => {
                let effective = line.strip_prefix('\u{FEFF}').unwrap_or(line);
                let trimmed = effective.trim();
                if trimmed.is_empty() {
                    return line.to_string();
                }
                if is_pem_begin(trimmed) {
                    self.state = MaskState::InPem;
                    return MASK.to_string();
                }
                if !self.from_middle
                    && let Some(after_hash) = trimmed.strip_prefix('#')
                {
                    if after_hash.trim().is_empty() {
                        return "#".to_string();
                    }
                    if let Some((exported, key, rhs, space_before_eq)) =
                        split_assignment_raw(after_hash)
                        && !looks_like_base64_tail(
                            exported,
                            key,
                            rhs,
                            space_before_eq,
                            self.from_middle,
                        )
                    {
                        let prefix = if exported {
                            format!("# export {key}=")
                        } else {
                            format!("# {key}=")
                        };
                        return if is_empty_rhs(rhs) {
                            prefix
                        } else {
                            format!("{prefix}{MASK}")
                        };
                    }
                    // Fail closed on all non-assignment comments (may hold
                    // pasted URLs, credentials, or secret notes).
                    return MASK.to_string();
                }
                if let Some((exported, key, rhs, space_before_eq)) = split_assignment_raw(effective)
                    && !looks_like_base64_tail(
                        exported,
                        key,
                        rhs,
                        space_before_eq,
                        self.from_middle,
                    )
                {
                    let (masked, next) = mask_assignment(exported, key, rhs);
                    self.state = next;
                    masked
                } else {
                    MASK.to_string()
                }
            }
        }
    }
}

/// Mask secret values in `.env` lines from the beginning of a file.
pub fn mask_lines(lines: &[String]) -> Vec<String> {
    mask_lines_from(lines, false)
}

/// Mask secret values in `.env` lines.
///
/// When `from_middle` is `true` (e.g. a window read starting past line 1 of a
/// large file), earlier lines may have left a multiline quote open, so any
/// non-blank line without a clear `KEY=` prefix (including `# ...` lines) is
/// masked in full.
pub fn mask_lines_from(lines: &[String], from_middle: bool) -> Vec<String> {
    let mut masker = LineMasker::new(from_middle);
    lines.iter().map(|line| masker.mask_line(line)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ss(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn a_short_base64_end_in_the_middle_shows_nothing() {
        for line in ["ABCDEF==", "abc==", "ABCDEF==  "] {
            assert_eq!(LineMasker::new(true).mask_line(line), MASK, "{line}");
        }
        // from the start of a file it is a name with an odd value
        assert_eq!(
            LineMasker::new(false).mask_line("ABCDEF=="),
            format!("ABCDEF={MASK}")
        );
    }

    #[test]
    fn valid_key_rules() {
        for ok in ["A", "_A", "API_KEY", "db_url_2", "a1_B2"] {
            assert!(is_valid_key(ok), "{ok}");
        }
        for bad in ["", "1ABC", "A-B", "A.B", "A B", "KEY=VAL", "한글"] {
            assert!(!is_valid_key(bad), "{bad}");
        }
    }

    #[test]
    fn parser_round_trips_losslessly_including_mixed_eol_and_bom() {
        let samples = [
            "",
            "\n",
            "\u{FEFF}",
            "\u{FEFF}FIRST=1\nSECOND=2\n",
            "\u{FEFF}FIRST=1\r\nSECOND=2",
            "A=1\r\nB=2\nC=3\n",
            "A=1\nB=2\r\nC=3",
            "A=1\rB=2\r",
            "A=1\rB=2",
            "A=\"x\ry\"\nNEXT=ok\n",
            "# Header comment\n\nAPI_KEY=secret123\nexport DB_PASS=\"p@ss#word\" # inline\n# OLD_KEY=old_secret\nEMPTY=\nSINGLE='hello world'\n",
            "A=1\r\nB=\"line1\r\nline2\"\r\n# comment",
            "PRIVATE_KEY=\"-----BEGIN KEY-----\nMIIEowIBAAK\n-----END KEY-----\"\nNEXT=ok\n",
            "UNCLOSED=\"started\nstill secret\nNEXT=hidden",
            "GARBAGE LINE WITHOUT EQUALS\n=NOKEY\nGOOD=val\n",
            "CONT=part1\\\npart2\nAFTER=ok\n",
        ];
        for src in samples {
            let doc = EnvDoc::parse(src);
            assert_eq!(doc.serialize(), src, "round-trip failed for:\n{src:?}");
        }
    }

    #[test]
    fn parser_finds_all_keys_with_mixed_eol_and_bom() {
        // M9: mixed CRLF and LF finds every key (A, B, C)
        let mixed = EnvDoc::parse("A=1\r\nB=2\nC=3\n");
        let keys: Vec<&str> = mixed
            .items
            .iter()
            .filter_map(|i| match i {
                LineKind::Entry { key, .. } => Some(key.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(keys, ["A", "B", "C"]);
        assert_eq!(mixed.serialize(), "A=1\r\nB=2\nC=3\n");

        // M10: UTF-8 BOM parses first key properly and preserves BOM on serialize
        let bom = EnvDoc::parse("\u{FEFF}FIRST_KEY=val1\nSECOND_KEY=val2\n");
        assert!(bom.has_bom);
        let bom_keys: Vec<&str> = bom
            .items
            .iter()
            .filter_map(|i| match i {
                LineKind::Entry { key, .. } => Some(key.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(bom_keys, ["FIRST_KEY", "SECOND_KEY"]);
        assert_eq!(bom.serialize(), "\u{FEFF}FIRST_KEY=val1\nSECOND_KEY=val2\n");

        // Bare CR (`\r`) line endings parse every key and round-trip losslessly
        let cr = EnvDoc::parse("A=1\rB=2\r");
        let cr_keys: Vec<&str> = cr
            .items
            .iter()
            .filter_map(|i| match i {
                LineKind::Entry { key, .. } => Some(key.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(cr_keys, ["A", "B"]);
        assert_eq!(cr.serialize(), "A=1\rB=2\r");
    }

    #[test]
    fn parser_extracts_entries_disabled_multiline_and_invalid() {
        let src = "\
# Plain comment
# DISABLED_KEY=old_secret
export API_KEY=\"my \\\"quoted\\\" val\" # note
SINGLE='raw \\' not escape'
MULTI=\"line1
line2\"
BAD LINE
";
        let doc = EnvDoc::parse(src);
        assert!(matches!(&doc.items[0], LineKind::Comment { .. }));
        assert!(matches!(
            &doc.items[1],
            LineKind::Disabled { key, value, exported: false, .. }
            if key == "DISABLED_KEY" && value == "old_secret"
        ));
        assert!(matches!(
            &doc.items[2],
            LineKind::Entry { key, value, exported: true, quote: Quote::Double, inline_comment: Some(c), unclosed: false, .. }
            if key == "API_KEY" && value == "my \"quoted\" val" && c == "# note"
        ));
        assert!(matches!(
            &doc.items[3],
            LineKind::Entry { key, quote: Quote::Single, .. } if key == "SINGLE"
        ));
        assert!(matches!(
            &doc.items[4],
            LineKind::Entry { key, value, raw_lines, unclosed: false, .. }
            if key == "MULTI" && value == "line1\nline2" && raw_lines.len() == 2
        ));
        assert!(matches!(&doc.items[5], LineKind::Invalid { raw, .. } if raw == "BAD LINE"));
    }

    #[test]
    fn masks_active_values_preserves_keys_and_empty_values_including_inline_comments() {
        let input = ss(&[
            "#",
            "",
            "API_KEY=supersecret",
            "export DB_PASS=\"s3cr3t!\" # comment",
            "EMPTY=",
            "EMPTY_WITH_COMMENT= # 설명",
            "HASH_VALUE=#not_a_comment_secret",
            "EMPTY_DQ=\"\"",
            "EMPTY_DQ_COMMENT=\"\" # note",
            "EMPTY_SQ=''",
            "SPACED = secret_val",
        ]);
        let got = mask_lines(&input);
        assert_eq!(
            got,
            ss(&[
                "#",
                "",
                &format!("API_KEY={MASK}"),
                &format!("export DB_PASS={MASK}"),
                "EMPTY=",
                "EMPTY_WITH_COMMENT=",
                &format!("HASH_VALUE={MASK}"),
                "EMPTY_DQ=",
                "EMPTY_DQ_COMMENT=",
                "EMPTY_SQ=",
                &format!("SPACED={MASK}"),
            ])
        );
    }

    #[test]
    fn masks_commented_out_variables_and_fails_closed_on_other_comments() {
        // H2: only valid `# [export ]KEY=...` reveals the key name; all other
        // comments (including URLs, credentials, query strings, or plain notes)
        // are masked in full.
        let input = ss(&[
            "# Database settings",
            "# db: postgres://app:hunter2@h/x",
            "# see postgres://app:hunter2@h/x?a=b",
            "# OLD_TOKEN=ghp_1234567890",
            "# export OLD_PASS=\"hunter2\"",
            "# note: fallback_secret=xyz",
            "# EMPTY_COMMENTED=",
            "# EMPTY_COMMENTED_NOTE= # note",
        ]);
        let got = mask_lines(&input);
        assert_eq!(
            got,
            ss(&[
                MASK,
                MASK,
                MASK,
                &format!("# OLD_TOKEN={MASK}"),
                &format!("# export OLD_PASS={MASK}"),
                MASK,
                "# EMPTY_COMMENTED=",
                "# EMPTY_COMMENTED_NOTE=",
            ])
        );
    }

    #[test]
    fn masks_base64_padding_tails_and_unquoted_pem_blocks_in_full() {
        // H3: base64 padding tails (`==`, short/long single `=`) and unquoted
        // PEM blocks must never be misread as KEY= assignments, while normal
        // uppercase empty keys like `HOSTNAME=` stay visible.
        let input = ss(&[
            "MIIEowIBAAKCAQEAabc123==",
            "MIIEowIBAAKCAQEAabc1234567890abcdefGHIJKL=",
            "abcd1234efgh5678ijkl9012mnop3456qrst7890=",
            "QUJDREVGRzA=",
            "QUJDREVGRzAbcdefgh=",
            "abcdefgh1234=",
            "ABCDEFGH12345678=",
            "HOSTNAME=",
            "-----BEGIN RSA PRIVATE KEY-----",
            "MIIEowIBAAKCAQEA1234567890==",
            "EVEN_LOOKS_LIKE_KEY=inside_pem",
            "-----END RSA PRIVATE KEY-----",
            "AFTER_PEM=secret",
            "RAW_PEM=-----BEGIN PRIVATE KEY-----",
            "MIIEowIBAAKCAQEAxyz987==",
            "-----END PRIVATE KEY-----",
            "AFTER_RAW_PEM=secret2",
        ]);
        let got = mask_lines(&input);
        assert_eq!(
            got,
            ss(&[
                MASK,
                MASK,
                MASK,
                MASK,
                MASK,
                MASK,
                MASK,
                "HOSTNAME=",
                MASK,
                MASK,
                MASK,
                MASK,
                &format!("AFTER_PEM={MASK}"),
                &format!("RAW_PEM={MASK}"),
                MASK,
                MASK,
                &format!("AFTER_RAW_PEM={MASK}"),
            ])
        );
        // Same short base64 lines in mid-file windows are also masked in full.
        let mid = ss(&[
            "QUJDREVGRzA=",
            "QUJDREVGRzAbcdefgh=",
            "abcdefgh1234=",
            "ABCDEFGH12345678=",
            "HOSTNAME=",
        ]);
        assert_eq!(
            mask_lines_from(&mid, true),
            ss(&[MASK, MASK, MASK, MASK, "HOSTNAME="])
        );
    }

    #[test]
    fn masks_multiline_pem_and_backslash_continuations() {
        let input = ss(&[
            "PRIVATE_KEY=\"-----BEGIN RSA PRIVATE KEY-----",
            "MIIEowIBAAKCAQEA1234567890",
            "escaped \\\"quote\\\" still inside",
            "-----END RSA PRIVATE KEY-----\"",
            "AFTER=visible_key_hidden_val",
            "MULTI_SQ='line one",
            "line two'",
            "CONT=first_part\\",
            "second_part\\",
            "third_part",
            "DONE=secret",
        ]);
        let got = mask_lines(&input);
        assert_eq!(
            got,
            ss(&[
                &format!("PRIVATE_KEY={MASK}"),
                MASK,
                MASK,
                MASK,
                &format!("AFTER={MASK}"),
                &format!("MULTI_SQ={MASK}"),
                MASK,
                &format!("CONT={MASK}"),
                MASK,
                MASK,
                &format!("DONE={MASK}"),
            ])
        );
    }

    #[test]
    fn masks_unclosed_quote_and_truncated_file_through_end() {
        let input = ss(&[
            "OPEN=\"secret start",
            "NEXT_LOOKS_LIKE_KEY=still_inside_quote",
            "# comment inside quote",
            "last line cut off",
        ]);
        let got = mask_lines(&input);
        assert_eq!(got, ss(&[&format!("OPEN={MASK}"), MASK, MASK, MASK]));
    }

    #[test]
    fn masks_escaped_backslash_before_closing_quote_accurately() {
        // `\\"` ends the double-quoted value, so the next line is a normal entry.
        let input = ss(&["PATH_VAL=\"ends_with_slash\\\\\"", "NEXT=secret"]);
        let got = mask_lines(&input);
        assert_eq!(
            got,
            ss(&[&format!("PATH_VAL={MASK}"), &format!("NEXT={MASK}")])
        );
    }

    #[test]
    fn masks_unknown_and_unparseable_lines_in_full() {
        let long_truncated = format!("LONG_KEY={}", "s".repeat(20_000));
        let input = vec![
            "raw-bearer-token-without-equals".to_string(),
            "=orphan_secret_value".to_string(),
            "123INVALID=secret".to_string(),
            "   indented garbage".to_string(),
            "KEY secret_without_equals".to_string(),
            "KEY: yaml_style_secret".to_string(),
            "export  BARE_EXPORT".to_string(),
            "export  DOUBLE_SPACE_KEY=secret_ds".to_string(),
            "\tTAB_KEY=secret_tab".to_string(),
            long_truncated,
        ];
        let got = mask_lines(&input);
        assert_eq!(
            got,
            ss(&[
                MASK,
                MASK,
                MASK,
                MASK,
                MASK,
                MASK,
                MASK,
                &format!("export DOUBLE_SPACE_KEY={MASK}"),
                &format!("TAB_KEY={MASK}"),
                &format!("LONG_KEY={MASK}"),
            ])
        );
    }

    #[test]
    fn closing_quote_with_suspicious_trailing_stays_masked_and_bom_handled() {
        // Suspicious trailing text after closing quote stays fail-closed.
        let input = ss(&[
            "A=\"line1",
            "end\" B=\"second_unclosed",
            "still_secret_line",
        ]);
        let got = mask_lines(&input);
        assert_eq!(got, ss(&[&format!("A={MASK}"), MASK, MASK]));

        // Leading UTF-8 BOM on Windows `.env` still reveals key and masks value.
        let bom = ss(&["\u{FEFF}API_KEY=win_secret"]);
        assert_eq!(mask_lines(&bom), ss(&[&format!("API_KEY={MASK}")]));
    }

    #[test]
    fn mutations_preserve_comments_bom_and_mixed_eol_cleanly() {
        let src = "\u{FEFF}# Header\r\n\nexport API_KEY=\"old\" # keep note\n# DISABLED=off_val\r\nPLAIN=1";
        let mut doc = EnvDoc::parse(src);

        // Update preserves export, double quotes, inline comment, and per-line EOL
        doc.update_entry(2, "API_KEY", "new val #1").unwrap();
        assert_eq!(
            doc.serialize(),
            "\u{FEFF}# Header\r\n\nexport API_KEY=\"new val #1\" # keep note\n# DISABLED=off_val\r\nPLAIN=1"
        );

        // Toggle disabled -> active -> disabled preserves CRLF
        assert!(doc.toggle_comment(3).unwrap());
        assert!(doc.serialize().contains("\nDISABLED=off_val\r\n"));
        assert!(!doc.toggle_comment(3).unwrap());
        assert!(doc.serialize().contains("\n# DISABLED=off_val\r\n"));

        // Add new entry appends newline after previous no-EOL line and detects duplicates
        let idx = doc.add_entry("PLAIN", "2").unwrap();
        assert!(doc.duplicate_keys().contains("PLAIN"));
        assert!(doc.serialize().ends_with("PLAIN=1\r\nPLAIN=2\r\n"));
        assert!(doc.remove_item(idx).is_ok());
        assert!(doc.duplicate_keys().is_empty());

        // Invalid key is rejected
        assert!(doc.add_entry("1BAD", "x").is_err());
        assert!(doc.update_entry(0, "OK", "x").is_err());

        // Editing one key leaves untouched lines (including quoted bare `\r`
        // and bare `\r` line endings) byte-for-byte identical.
        let cr_src = "\u{FEFF}A=\"x\ry\"\nB=old\rC=keep\r\n";
        let mut cr_doc = EnvDoc::parse(cr_src);
        cr_doc.update_entry(1, "B", "new").unwrap();
        assert_eq!(cr_doc.serialize(), "\u{FEFF}A=\"x\ry\"\nB=new\rC=keep\r\n");
    }

    #[test]
    fn masks_mid_file_window_fail_closed() {
        // Window starting inside a PEM key: continuation lines, base64 padding,
        // closing quote, and even `#` lines are masked; valid `KEY=` lines
        // still reveal only the key name.
        let input = ss(&[
            "MIIEowIBAAKCAQEA_middle_of_pem",
            "MIIEowIBAAKCAQEAabc123==",
            "aBcDeFg1=",
            "# maybe inside multiline string",
            "-----END RSA PRIVATE KEY-----\"",
            "",
            "DB_HOST=prod.internal",
            "DB_PASS=\"secret",
            "line2_of_new_secret",
        ]);
        let got = mask_lines_from(&input, true);
        assert_eq!(
            got,
            ss(&[
                MASK,
                MASK,
                MASK,
                MASK,
                MASK,
                "",
                &format!("DB_HOST={MASK}"),
                &format!("DB_PASS={MASK}"),
                MASK,
            ])
        );
    }

    /// Every change there is to make to item `idx`, each on a fresh document.
    fn refused_changes(src: &str, idx: usize) -> [bool; 3] {
        let same = |change: &dyn Fn(&mut EnvDoc)| {
            let mut doc = EnvDoc::parse(src);
            change(&mut doc);
            doc.serialize() == src
        };
        [
            same(&|d| assert!(d.update_entry(idx, "NEW", "new").is_err())),
            same(&|d| assert!(d.toggle_comment(idx).is_err())),
            same(&|d| {
                let _ = d.remove_item(idx);
            }),
        ]
    }

    #[test]
    fn unclosed_and_continued_entries_are_left_as_they_are() {
        for src in [
            "DIR=C:\\foo\\\nB=1\n",
            "DIR=C:\\foo\\",
            "A=\"open\nB=1\n",
            "A='open\nB=1\n",
            // (closed by the quote of another line, with junk behind it)
            "A=\"open\nB=\"x\"\n",
        ] {
            assert_eq!(refused_changes(src, 0), [true; 3], "{src:?}");
        }
    }

    #[test]
    fn nothing_is_added_behind_an_unclosed_or_continued_entry() {
        for src in ["DIR=C:\\foo\\\n", "A=1\nB=\"open\nC=1\n"] {
            let mut doc = EnvDoc::parse(src);
            assert!(doc.add_entry("NEW", "v").is_err(), "{src:?}");
            assert_eq!(doc.serialize(), src);
        }
    }

    #[test]
    fn a_closed_value_over_lines_can_only_be_deleted() {
        let src = "A=\"one\ntwo\" # note\nB=1\n";
        let mut doc = EnvDoc::parse(src);
        assert!(doc.update_entry(0, "A", "x").is_err());
        assert!(doc.toggle_comment(0).is_err());
        assert_eq!(doc.serialize(), src);
        let _ = doc.remove_item(0);
        assert_eq!(doc.serialize(), "B=1\n");
    }

    #[test]
    fn commenting_in_never_swallows_the_next_line() {
        for src in ["# A=x\\\nB=1\n", "# A=\"open\nB=1\n"] {
            let mut doc = EnvDoc::parse(src);
            assert!(doc.toggle_comment(0).is_err(), "{src:?}");
            assert_eq!(doc.serialize(), src);
        }
    }

    #[test]
    fn an_edit_that_changes_nothing_leaves_every_byte() {
        for src in [
            "A=a;b\n",
            "export  A = \"x\"   #c\r\n",
            "A='x'#c",
            "  # A=1 # prod\n",
        ] {
            let mut doc = EnvDoc::parse(src);
            let (key, value) = match &doc.items[0] {
                LineKind::Entry { key, value, .. } | LineKind::Disabled { key, value, .. } => {
                    (key.clone(), value.clone())
                }
                other => panic!("{other:?}"),
            };
            doc.update_entry(0, &key, &value).unwrap();
            assert_eq!(doc.serialize(), src);
        }
    }

    const NASTY: &[&str] = &[
        "$(echo x)",
        "x;echo id",
        "`echo y`",
        "a&b",
        "a|b",
        "(p)",
        "<in>",
        "a*b?",
        "[x]{y}",
        "~/z",
        "wow!",
        "it's $HOME `echo z` \\ \"q\"",
        "sp ace",
        "#hash",
        "pa$$word",
        "back\\slash",
        "end\\",
        "한글 값",
        "'",
        "\"",
        "a=b,c:d@e%f+g",
    ];

    fn value_of(doc: &EnvDoc, idx: usize) -> String {
        match &doc.items[idx] {
            LineKind::Entry { value, .. } => value.clone(),
            other => panic!("{other:?}"),
        }
    }

    /// The text written for each nasty value, added and edited in.
    fn written() -> Vec<(&'static str, String)> {
        let mut out = Vec::new();
        for &value in NASTY {
            let mut doc = EnvDoc::parse("");
            doc.add_entry("K", value).unwrap();
            out.push((value, doc.serialize()));
            for old in ["K=old\n", "K=\"old\"\n", "K='old'\n"] {
                let mut doc = EnvDoc::parse(old);
                doc.update_entry(0, "K", value).unwrap();
                out.push((value, doc.serialize()));
            }
        }
        out
    }

    #[test]
    fn nasty_values_are_read_back_as_written() {
        for (value, text) in written() {
            let doc = EnvDoc::parse(&text);
            assert_eq!(value_of(&doc, 0), value, "{text:?}");
            let lines = [text.trim_end().to_string(), "NEXT=1".to_string()];
            assert_eq!(
                mask_lines(&lines),
                [format!("K={MASK}"), format!("NEXT={MASK}")],
                "{text:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_shell_that_sources_the_file_gets_the_value_and_runs_nothing() {
        let t = tempfile::tempdir().unwrap();
        for (value, text) in written() {
            std::fs::write(t.path().join("f"), &text).unwrap();
            let out = std::process::Command::new("/bin/sh")
                .args(["-c", ". ./f; printf %s \"$K\""])
                .current_dir(t.path())
                .env_clear()
                .output()
                .unwrap();
            assert_eq!(String::from_utf8_lossy(&out.stdout), value, "{text:?}");
        }
    }

    #[test]
    fn a_value_that_expands_keeps_its_kind_of_quoting() {
        for (old, new, want) in [
            ("K=$HOME/a\n", "$HOME/b", "K=$HOME/b\n"),
            ("K=$HOME\n", "$HOME/my dir", "K=\"$HOME/my dir\"\n"),
            ("K=\"$A x\"\n", "$A y", "K=\"$A y\"\n"),
            ("K='$lit'\n", "$lit2", "K='$lit2'\n"),
            ("K=$A\n", "$A`x`", "K=\"$A\\`x\\`\"\n"),
            // only a variable is one: nothing that runs or computes
            ("K=$A\n", "$(id)$A", "K=\"\\$(id)$A\"\n"),
            ("K=\"$A\"\n", "$((1+1)) $1", "K=\"\\$((1+1)) \\$1\"\n"),
            ("K=$A\n", "a$", "K=\"a\\$\"\n"),
            ("K=$A\n", "${A}/b", "K=\"${A}/b\"\n"),
            ("K=$A\n", "${A:-/b}", "K=\"${A:-/b}\"\n"),
            ("K=$A\n", "${A:-$(id)}", "K=\"${A:-\\$(id)}\"\n"),
            ("K=$A\n", "${A[$(id)]}", "K=\"\\${A[\\$(id)]}\"\n"),
            ("K=$A\n", "${A@P}", "K=\"\\${A@P}\"\n"),
            ("K=$A\n", "${A", "K=\"\\${A\"\n"),
            // (an escaped `$` was never expanded)
            ("K=\"pa\\$w\"\n", "pa$w2", "K=\"pa\\$w2\"\n"),
        ] {
            let mut doc = EnvDoc::parse(old);
            doc.update_entry(0, "K", new).unwrap();
            assert_eq!(doc.serialize(), want, "{old:?}");
        }
        assert_eq!(value_of(&EnvDoc::parse("K=\"a\\$b\\`c\"\n"), 0), "a$b`c");
    }

    /// What was typed over an expanding value is sourced by a real shell.
    #[cfg(unix)]
    #[test]
    fn no_edit_of_a_value_that_expands_makes_a_shell_run_something() {
        let t = tempfile::tempdir().unwrap();
        for (new, want) in [
            ("$(echo ran)", "$(echo ran)"),
            ("`echo ran`", "`echo ran`"),
            ("${NO:-$(echo ran)}", "$(echo ran)"),
            ("${NO:-`echo ran`}", "`echo ran`"),
            ("${NO:-${A}}$A", "aa"),
            ("$((1+1))", "$((1+1))"),
        ] {
            let mut doc = EnvDoc::parse("A=a\nK=$A\n");
            doc.update_entry(1, "K", new).unwrap();
            let text = doc.serialize();
            assert_eq!(value_of(&EnvDoc::parse(&text), 1), new, "{text:?}");
            std::fs::write(t.path().join("f"), &text).unwrap();
            let out = std::process::Command::new("/bin/sh")
                .args(["-c", ". ./f; printf %s \"$K\""])
                .current_dir(t.path())
                .env_clear()
                .output()
                .unwrap();
            assert_eq!(String::from_utf8_lossy(&out.stdout), want, "{text:?}");
        }
    }

    #[test]
    fn a_line_in_the_middle_of_a_key_cannot_be_deleted() {
        let pem = "-----BEGIN FAKE KEY-----\nabc\n\n# x\ndef=\n-----END FAKE KEY-----\n";
        for (src, of_key) in [(format!("K={pem}"), 6), (pem.to_string(), 6)] {
            let mut doc = EnvDoc::parse(&format!("{src}not a line\nB=1\n"));
            for at in [0, 1, 4, 5] {
                assert!(doc.delete_refusal(at).is_some(), "{at} of {src}");
                assert!(doc.remove_item(at).is_err());
            }
            // what stands behind the key is no part of it
            assert!(matches!(doc.items[of_key], LineKind::Invalid { .. }));
            assert!(doc.delete_refusal(of_key).is_none() && doc.remove_item(of_key).is_ok());
            assert_eq!(doc.serialize(), format!("{src}B=1\n"));
        }
    }

    #[test]
    fn a_blank_line_does_not_end_a_key_that_is_commented_out() {
        let src = "# K=-----BEGIN FAKE KEY-----\n# Info: x\n\n# ABCdef=\n\
                   # -----END FAKE KEY-----\n# A=1\nB=2\n";
        let doc = EnvDoc::parse(src);
        assert_eq!(doc.serialize(), src);
        assert!(matches!(doc.items[3], LineKind::Comment { .. }));
        assert!(matches!(&doc.items[5], LineKind::Disabled { key, .. } if key == "A"));
        // a variable does, also when the key has no end
        let open = EnvDoc::parse("# -----BEGIN FAKE KEY-----\n\nB=2\n# A=1\n");
        assert!(matches!(&open.items[2], LineKind::Entry { key, .. } if key == "B"));
        assert!(matches!(&open.items[3], LineKind::Disabled { .. }));
    }

    #[test]
    fn a_value_that_begins_with_an_equals_sign_is_a_variable() {
        let mut doc = EnvDoc::parse("Pass1==secret\nABCd12==\n");
        assert_eq!(value_of(&doc, 0), "=secret");
        assert!(matches!(doc.items[1], LineKind::Invalid { .. }));
        doc.update_entry(0, "Pass1", "x").unwrap();
        assert_eq!(doc.serialize(), "Pass1=x\nABCd12==\n");
    }

    /// Names are shown: nothing of a key may be taken for one.
    #[test]
    fn the_lines_of_an_unquoted_key_are_no_variables() {
        let pem =
            "-----BEGIN FAKE KEY-----\nMIIEabc=\nABCDEF==\n# abc=1\n\n-----END FAKE KEY-----\n";
        let names = |doc: &EnvDoc| -> Vec<String> {
            let of = |i: &LineKind| match i {
                LineKind::Entry { key, .. } | LineKind::Disabled { key, .. } => Some(key.clone()),
                _ => None,
            };
            doc.items.iter().filter_map(of).collect()
        };
        let src = format!("A=1\n{pem}B=2\nKEY={pem}hostname=\nABCdef12==\nC=3\n");
        let mut doc = EnvDoc::parse(&src);
        assert_eq!(doc.serialize(), src);
        assert_eq!(names(&doc), ["A", "B", "KEY", "hostname", "C"]);
        // the variable goes on over lines that would be left behind
        let key = |i: &LineKind| matches!(i, LineKind::Entry { key, .. } if key == "KEY");
        let at = doc.items.iter().position(key).unwrap();
        assert!(doc.update_entry(at, "KEY", "x").is_err());
        assert!(doc.toggle_comment(at).is_err() && doc.remove_item(at).is_err());
        assert_eq!(doc.serialize(), src);
        // one that never ends takes what is added
        assert!(
            EnvDoc::parse("-----BEGIN FAKE KEY-----\nabc=\n")
                .add_refusal()
                .is_some()
        );
        assert!(EnvDoc::parse(pem).add_refusal().is_none());
    }

    #[test]
    fn what_stands_behind_a_quote_is_not_dropped_by_an_edit() {
        for src in ["A=\"x\"y\n", "A='x'$B\n", "# A=\"x\"y\n"] {
            let mut doc = EnvDoc::parse(src);
            assert!(doc.edit_refusal(0).is_some(), "{src}");
            assert!(doc.update_entry(0, "A", "z").is_err());
            assert_eq!(doc.serialize(), src);
            // the line as it is can be commented out or in, and deleted
            assert!(doc.toggle_refusal(0).is_none() && doc.delete_refusal(0).is_none());
        }
        assert!(EnvDoc::parse("A=\"x\" # note\n").edit_refusal(0).is_none());
    }

    #[test]
    fn a_home_folder_stays_one() {
        for (old, new, want) in [
            ("P=~/bin\n", "~/sbin", "P=~/sbin\n"),
            ("P=~/bin\n", "/x~y", "P='/x~y'\n"),
            ("P='~/bin'\n", "~/sbin", "P='~/sbin'\n"),
            ("P=x\n", "~/bin", "P='~/bin'\n"),
        ] {
            let mut doc = EnvDoc::parse(old);
            doc.update_entry(0, "P", new).unwrap();
            assert_eq!(doc.serialize(), want, "{old:?}");
        }
        // in quotes it would be none any more
        let mut doc = EnvDoc::parse("P=~/bin\n");
        let why = doc.update_entry(0, "P", "~/a b").unwrap_err();
        assert!(why.contains('~'), "{why}");
        assert_eq!(doc.serialize(), "P=~/bin\n");
        // (a value that only begins with the sign is no folder)
        let mut doc = EnvDoc::parse("P=~x\n");
        doc.update_entry(0, "P", "~x y").unwrap();
        assert_eq!(doc.serialize(), "P='~x y'\n");
    }

    #[test]
    fn a_commented_variable_keeps_its_inline_comment() {
        let mut doc = EnvDoc::parse("API_KEY=x # prod\n");
        doc.toggle_comment(0).unwrap();
        assert_eq!(doc.serialize(), "# API_KEY=x # prod\n");
        doc.update_entry(0, "API_KEY", "y").unwrap();
        assert_eq!(doc.serialize(), "# API_KEY=y # prod\n");
        doc.toggle_comment(0).unwrap();
        assert_eq!(doc.serialize(), "API_KEY=y # prod\n");
        doc.update_entry(0, "API_KEY", "z").unwrap();
        assert_eq!(doc.serialize(), "API_KEY=z # prod\n");
    }

    #[test]
    fn debug_of_a_document_prints_no_value() {
        let doc = EnvDoc::parse(
            "# note sec1\nA=sec2 # sec3\n# B=sec4\nbad sec5\nC=\"sec6\nsec7\"\n\nD=sec8\\\nsec9\n",
        );
        let shown = format!("{doc:?}");
        assert!(!shown.contains("sec"), "{shown}");
        assert!(shown.contains('A') && shown.contains('B'), "{shown}");
    }
}

#[cfg(test)]
mod sync_tests {
    use super::*;

    fn names(doc: &EnvDoc, idx: &[usize]) -> Vec<String> {
        idx.iter()
            .map(|&i| match &doc.items[i] {
                LineKind::Entry { key, .. } => key.clone(),
                other => panic!("{other:?}"),
            })
            .collect()
    }

    #[test]
    fn missing_keys_are_those_neither_active_nor_commented_once_each() {
        let have = EnvDoc::parse("\u{FEFF}A=1\r\n# B=old\r\nexport C=3\r\n");
        let want = EnvDoc::parse(
            "A=x\nB=x\nC=x\nD=1\n# E=commented\nexport F=2\nD=2\nnot a key *=1\nG H=1\n",
        );
        let missing = missing_keys(&have, &want);
        assert_eq!(names(&want, &missing), ["F", "D"]);
        // of two lines for one key the last one counts, as for a shell
        assert!(matches!(&want.items[missing[1]], LineKind::Entry { value, .. } if value == "2"));
        assert!(missing_keys(&want, &want).is_empty());
    }

    #[test]
    fn filled_lines_keep_the_bytes_of_the_example_with_our_line_ends() {
        let mut have = EnvDoc::parse("\u{FEFF}A=1\r\nZ=9");
        let want = EnvDoc::parse("A=x\n  export B=\"two words\"  # the note\nC='q'\n");
        let idx = missing_keys(&have, &want);
        assert_eq!(have.add_from(&want, &idx), Ok(2));
        assert_eq!(
            have.serialize(),
            "\u{FEFF}A=1\r\nZ=9\r\n  export B=\"two words\"  # the note\r\nC='q'\r\n"
        );
    }

    #[test]
    fn lines_over_several_or_open_ones_are_not_copied() {
        let mut have = EnvDoc::parse("");
        let want = EnvDoc::parse(
            "A=\"one\ntwo\"\nB=1\nK=-----BEGIN KEY-----\nabc\n-----END KEY-----\nC=\"open\n",
        );
        let idx = missing_keys(&have, &want);
        assert_eq!(idx.len(), 4);
        assert_eq!(have.add_from(&want, &idx), Ok(1));
        assert_eq!(have.serialize(), "B=1\n");
    }

    #[test]
    fn nothing_is_added_behind_an_open_quote() {
        let want = EnvDoc::parse("B=2\n");
        let idx = missing_keys(&EnvDoc::parse(""), &want);
        let mut have = EnvDoc::parse("A=\"open\n");
        assert!(have.add_from(&want, &idx).is_err());
        assert!(have.add_names(&want, &idx).is_err());
        assert_eq!(have.serialize(), "A=\"open\n");
    }

    #[test]
    fn names_are_added_without_value_or_comment() {
        let mut example = EnvDoc::parse("# head\nA=1\n");
        let secret =
            EnvDoc::parse("A=sec0\n# password is sec1\nexport B=sec2 # sec3\nC=\"sec4\nsec5\"\n");
        let idx = missing_keys(&example, &secret);
        assert_eq!(example.add_names(&secret, &idx), Ok(2));
        assert_eq!(example.serialize(), "# head\nA=1\nexport B=\nC=\n");
        let mut new = EnvDoc::parse("");
        let all = missing_keys(&new, &secret);
        assert_eq!(new.add_names(&secret, &all), Ok(3));
        assert_eq!(new.serialize(), "A=\nexport B=\nC=\n");
    }

    fn active(doc: &EnvDoc) -> Vec<&str> {
        doc.items
            .iter()
            .filter_map(|i| match i {
                LineKind::Entry { key, .. } => Some(key.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_line_of_a_key_body_is_never_a_variable() {
        const BEGIN: &str = "-----BEGIN PRIVATE KEY-----";
        const END: &str = "-----END PRIVATE KEY-----";
        for head in [
            format!("K={BEGIN}"),
            format!("# K={BEGIN}"),
            format!("#{BEGIN}"),
            format!("K={BEGIN} x"),
            format!("K={BEGIN}MIIE"),
            format!("export K={BEGIN}\\n"),
        ] {
            for body in ["Q0lHS0EzQ=", "Q0lHS0EzQ==", "Q0lHS0EzQ", "A=Q0lHS0EzQ"] {
                if head.starts_with('#') && body.starts_with("A=") {
                    continue; // no line of a key: `a_commented_header_takes_no_variable`
                }
                let text = format!("{head}\n{body}\n\n{body}\n{END}\nREAL=1\n");
                let doc = EnvDoc::parse(&text);
                let want: &[&str] = if head.starts_with('#') {
                    &["REAL"]
                } else {
                    &["K", "REAL"]
                };
                assert_eq!(active(&doc), want, "{text:?}");
                assert_eq!(doc.serialize(), text);
            }
        }
    }

    #[test]
    fn a_key_without_an_end_takes_the_rest_of_the_file() {
        for head in ["K=-----BEGIN KEY----- x", "K=-----BEGIN KEY-----"] {
            let text = format!("{head}\nQ0lHS0EzQ=\nREAL=1\n");
            let doc = EnvDoc::parse(&text);
            assert!(!active(&doc).contains(&"REAL"), "{text:?}");
            assert!(!active(&doc).contains(&"Q0lHS0EzQ"), "{text:?}");
            // what is added would be a line of the key
            assert!(doc.add_refusal().is_some(), "{text:?}");
            assert_eq!(doc.serialize(), text);
        }
    }

    #[test]
    fn the_last_line_of_a_key_after_a_line_of_its_body_is_no_name() {
        let long = "MIIEvQIBADANBgkqhkiG9w0BAQ";
        for head in ["# -----BEGIN KEY-----\n", "# K=-----BEGIN KEY-----\n", ""] {
            for (body, last) in [
                (long.to_string(), "Q0lHS0EzQ="),
                (long.to_string(), "abcdefgh=="),
                (format!("# {long}"), "# Q0lHS0EzQ="),
            ] {
                let end = if head.is_empty() {
                    "-----END KEY-----\n"
                } else {
                    ""
                };
                let text = format!("{head}{body}\n{last}\n{end}REAL=\n");
                let doc = EnvDoc::parse(&text);
                assert_eq!(active(&doc), ["REAL"], "{text:?}");
                assert!(
                    !format!("{:?}", doc.items).contains("Q0lHS0EzQ"),
                    "{text:?}"
                );
                assert_eq!(doc.serialize(), text);
            }
        }
        // an empty value stays a variable: what stands before it decides
        for before in [
            "",
            "A=1\n",
            "a short line\n",
            "MIIEshort\n",
            "words that are not base64 at all\n",
            "# a note about the next one\n",
            "MIIEvQIBADANBgkqhkiG9w0BAQ\n\n",
            "# DatabaseSettings\n",
            "#////////////////////\n",
        ] {
            let text = format!("{before}NAME=\n");
            assert!(active(&EnvDoc::parse(&text)).contains(&"NAME"), "{text:?}");
        }
        // and a name with a value is one, whatever stands before it
        let text = format!("{long}\nNAME=x\n");
        assert_eq!(active(&EnvDoc::parse(&text)), ["NAME"]);
    }

    /// A header that is commented out may stand in a note: what cannot be a
    /// line of a key stays what it is.
    #[test]
    fn a_commented_header_takes_no_variable() {
        for (text, on, off) in [
            (
                "# -----BEGIN CERT-----\nDB_PASSWORD=real\n# -----END CERT-----\n",
                &["DB_PASSWORD"][..],
                &[][..],
            ),
            (
                "# -----BEGIN CERT-----\n# a note\nHOST=\n# PORT=\n# -----END CERT-----\n",
                &["HOST"],
                &["PORT"],
            ),
            // without END: the one line of its body is no name
            (
                "# K=-----BEGIN KEY-----\nQ0lHS0EzQ=\nREAL=1\n",
                &["REAL"],
                &["K"],
            ),
        ] {
            let doc = EnvDoc::parse(text);
            assert_eq!(active(&doc), on, "{text:?}");
            let found: Vec<&str> = (doc.items.iter())
                .filter_map(|i| match i {
                    LineKind::Disabled { key, .. } => Some(key.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(found, off, "{text:?}");
            assert_eq!(doc.serialize(), text);
        }
    }

    /// `EMPTY=` has the form of a key's last line too: only a whole line of a
    /// key (64 letters) before it makes it one.
    #[test]
    fn an_empty_variable_below_a_token_stays() {
        let hash = "0123456789abcdef".repeat(4);
        for before in ["abcdefgh12345678", hash.as_str()] {
            for name in ["EMPTY", "token"] {
                let doc = EnvDoc::parse(&format!("{before}\n{name}=\n"));
                assert_eq!(active(&doc), [name], "{before}");
            }
            let doc = EnvDoc::parse(&format!("# {before}\n# DEBUG=\n"));
            assert!(
                matches!(&doc.items[1], LineKind::Disabled { key, .. } if key == "DEBUG"),
                "{before}"
            );
        }
        let line = "MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQC7VJTUt9Us8cKj";
        assert_eq!(line.len(), 64);
        let doc = EnvDoc::parse(&format!("{line}\nQUJD=\nREAL=\n"));
        assert_eq!(active(&doc), ["REAL"]);
    }

    #[test]
    fn a_key_that_ends_on_its_own_line_takes_nothing_below() {
        let one = "-----BEGIN KEY-----\\nabc\\n-----END KEY-----";
        for head in [
            format!("K={one}"),
            format!("K={one}\\n"),
            format!("# K={one}"),
            one.to_string(),
        ] {
            let text = format!("{head}\nB=1\nC=2\n");
            let doc = EnvDoc::parse(&text);
            let names = active(&doc);
            assert!(names.ends_with(&["B", "C"]), "{text:?}: {names:?}");
            assert!(doc.add_refusal().is_none(), "{text:?}");
        }
    }
}
