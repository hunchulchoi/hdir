//! What a list command printed. It is not trusted: capped, cleaned for
//! drawing, and only the id is kept as it came.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::manifest::Format;
use super::{MAX_COLUMNS, drawable};
use crate::i18n::t;
use crate::preview_hook::Caps;

pub const MAX_OUTPUT_BYTES: usize = 1024 * 1024;
pub const MAX_ROWS: usize = 5000;
/// For [`crate::preview_hook::run_argv`]; rows are counted here, as a JSON
/// document may have any number of lines.
pub const CAPS: Caps = Caps {
    max_bytes: MAX_OUTPUT_BYTES,
    max_lines: usize::MAX,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Ok,
    Warn,
    Error,
    Off,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// Exactly as printed: it goes into commands. Draw a cell, not this.
    pub id: String,
    pub cells: Vec<String>,
    pub state: Option<State>,
    /// Absolute.
    pub path: Option<PathBuf>,
    /// What `y` copies instead of the place and the id, as it was given.
    pub copy: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listing {
    pub rows: Vec<Row>,
    pub note: Option<String>,
    pub malformed: usize,
    pub cut_bytes: bool,
    pub cut_rows: bool,
    pub cut_columns: bool,
}

impl Listing {
    /// What the window says about rows left out.
    pub fn notices(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.cut_bytes {
            out.push(crate::tr!(
                "출력이 1 MiB를 넘어 뒤를 잘랐음",
                "output over 1 MiB, the rest was cut"
            ));
        }
        if self.cut_rows {
            out.push(crate::tr!(
                "{MAX_ROWS}행까지만 보임",
                "only {MAX_ROWS} rows are shown"
            ));
        }
        if self.cut_columns {
            out.push(crate::tr!(
                "열은 {MAX_COLUMNS}개까지만 보임",
                "only {MAX_COLUMNS} columns are shown"
            ));
        }
        if self.malformed > 0 {
            out.push(crate::tr!(
                "형식이 틀린 행 {}개를 뺐음",
                "{} malformed rows left out",
                self.malformed
            ));
        }
        out
    }
}

/// `truncated`: the run already cut the output.
pub fn parse(bytes: &[u8], truncated: bool, format: Format) -> Result<Listing, String> {
    let mut listing = Listing {
        cut_bytes: truncated || bytes.len() > MAX_OUTPUT_BYTES,
        ..Listing::default()
    };
    let bytes = &bytes[..bytes.len().min(MAX_OUTPUT_BYTES)];
    // PowerShell may start with a byte order mark
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    match format {
        Format::Tsv => tsv(bytes, &mut listing),
        Format::Json => json(bytes, &mut listing)?,
    }
    Ok(listing)
}

fn usable(id: &str) -> bool {
    !id.is_empty() && !id.chars().any(char::is_control)
}

fn tsv(mut bytes: &[u8], listing: &mut Listing) {
    if listing.cut_bytes {
        // the last line may be cut inside its id
        let whole = bytes.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        bytes = &bytes[..whole];
    }
    for line in bytes.split(|&b| b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.is_empty() {
            continue;
        }
        if listing.rows.len() == MAX_ROWS {
            listing.cut_rows = true;
            return;
        }
        let mut fields = line.split(|&b| b == b'\t');
        let id = fields.next().and_then(|f| std::str::from_utf8(f).ok());
        let Some(id) = id.filter(|id| usable(id)) else {
            listing.malformed += 1;
            continue;
        };
        let mut cells = vec![drawable(id)];
        cells.extend(
            fields
                .by_ref()
                .take(MAX_COLUMNS - 1)
                .map(|f| drawable(&String::from_utf8_lossy(f))),
        );
        listing.cut_columns |= fields.next().is_some();
        listing.rows.push(Row {
            id: id.to_string(),
            cells,
            state: None,
            path: None,
            copy: None,
        });
    }
}

fn json(bytes: &[u8], listing: &mut Listing) -> Result<(), String> {
    let shape = || {
        t(
            "JSON 출력에 \"rows\" 배열이 없음",
            "the JSON output has no \"rows\" array",
        )
        .to_string()
    };
    let document: Value = serde_json::from_slice(bytes).map_err(|e| {
        if listing.cut_bytes {
            return t(
                "출력이 1 MiB를 넘어 잘려 JSON을 읽을 수 없음",
                "output over 1 MiB was cut, the JSON cannot be read",
            )
            .to_string();
        }
        let why = drawable(&e.to_string());
        crate::tr!("JSON 형식 오류: {why}", "malformed JSON: {why}")
    })?;
    listing.note = document.get("note").and_then(Value::as_str).map(drawable);
    let rows = document.get("rows").and_then(Value::as_array);
    for item in rows.ok_or_else(shape)? {
        if listing.rows.len() == MAX_ROWS {
            listing.cut_rows = true;
            break;
        }
        match row(item) {
            Some(mut row) => {
                listing.cut_columns |= row.cells.len() > MAX_COLUMNS;
                row.cells.truncate(MAX_COLUMNS);
                listing.rows.push(row);
            }
            None => listing.malformed += 1,
        }
    }
    Ok(())
}

fn row(item: &Value) -> Option<Row> {
    let id = item.get("id")?.as_str().filter(|id| usable(id))?;
    let cell = |v: &Value| match v {
        Value::String(s) => Some(drawable(s)),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Null => Some(String::new()),
        _ => None,
    };
    let mut cells = match item.get("cells") {
        None => Vec::new(),
        Some(v) => v.as_array()?.iter().map(cell).collect::<Option<_>>()?,
    };
    if cells.is_empty() {
        cells.push(drawable(id));
    }
    let state = match item.get("state").and_then(Value::as_str) {
        Some("ok") => Some(State::Ok),
        Some("warn") => Some(State::Warn),
        Some("error") => Some(State::Error),
        Some("off") => Some(State::Off),
        _ => None,
    };
    let path = item
        .get("path")
        .and_then(Value::as_str)
        .filter(|p| !p.contains('\0') && Path::new(p).is_absolute())
        .map(PathBuf::from);
    let copy = item
        .get("copy")
        .and_then(Value::as_str)
        .filter(|c| usable(c))
        .map(str::to_string);
    Some(Row {
        copy,
        id: id.to_string(),
        cells,
        state,
        path,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tsv(text: &str) -> Listing {
        parse(text.as_bytes(), false, Format::Tsv).unwrap()
    }

    fn json(text: &str) -> Listing {
        parse(text.as_bytes(), false, Format::Json).unwrap()
    }

    fn ids(l: &Listing) -> Vec<&str> {
        l.rows.iter().map(|r| r.id.as_str()).collect()
    }

    #[test]
    fn tab_lines_give_the_id_as_the_first_cell() {
        let l = tsv("\u{feff}web 1\tRunning\r\n\n한글's \"x\"\t\ta\n");
        assert_eq!(ids(&l), ["web 1", "한글's \"x\""]);
        assert_eq!(l.rows[0].cells, ["web 1", "Running"]);
        assert_eq!(l.rows[1].cells, ["한글's \"x\"", "", "a"]);
        assert_eq!(
            (l.malformed, l.rows[0].state, &l.rows[0].path),
            (0, None, &None)
        );
        assert!(l.notices().is_empty());
    }

    #[test]
    fn json_rows_with_state_note_and_path() {
        let here = std::env::temp_dir().join("a b");
        let path = serde_json::to_string(here.to_str().unwrap()).unwrap();
        let l = json(&format!(
            r#"{{"note":"ns","rows":[
              {{"id":"a","cells":["a",3,true,null],"state":"ok","path":{path}}},
              {{"id":"b","state":"warn","path":"rel/x"}},
              {{"id":"c","state":"error","path":null}},
              {{"id":"d","state":"off"}},
              {{"id":"e","state":"purple","path":7}}]}}"#
        ));
        assert_eq!(l.note.as_deref(), Some("ns"));
        assert_eq!(l.rows[0].cells, ["a", "3", "true", ""]);
        assert_eq!(l.rows[0].path, Some(here));
        assert_eq!(l.rows[1].path, None);
        assert_eq!(l.rows[1].cells, ["b"]);
        let states: Vec<_> = l.rows.iter().map(|r| r.state).collect();
        use State::*;
        assert_eq!(states, [Some(Ok), Some(Warn), Some(Error), Some(Off), None]);
        assert_eq!(l.malformed, 0);
    }

    #[test]
    fn controls_never_reach_a_cell_and_the_id_stays() {
        let l = tsv("a\u{202e}b\t\u{1b}[31mred\u{1b}[0m\u{7}\u{1b}]0;title\u{7}!\u{2028}\n");
        assert_eq!(l.rows[0].id, "a\u{202e}b");
        assert_eq!(l.rows[0].cells, ["ab", "red!?"]);
        let l = json(r#"{"note":"n\u001b[1mo\n","rows":[{"id":"a","cells":["x\ny\u0000z"]}]}"#);
        assert_eq!(l.rows[0].cells, ["x yz"]);
        assert_eq!(l.note.as_deref(), Some("no "));
    }

    #[test]
    fn rows_without_a_usable_id_are_counted() {
        let l = tsv("\tx\na\u{0}b\nc\u{1b}d\ne\rf\nok\n");
        assert_eq!((ids(&l), l.malformed), (vec!["ok"], 4));
        assert_eq!(l.notices().len(), 1);
        let l = json(
            r#"{"rows":[{"id":""},{"id":"a\nb"},{"id":"a\u0000"},{"id":1},{},3,
                        {"id":"x","cells":"x"},{"id":"y","cells":[{}]},{"id":"ok"}]}"#,
        );
        assert_eq!((ids(&l), l.malformed), (vec!["ok"], 8));
    }

    #[test]
    fn invalid_utf8_does_not_panic_or_change_an_id() {
        let l = parse(b"a\xff\tx\nb\ty\xff\n", false, Format::Tsv).unwrap();
        assert_eq!((ids(&l), l.malformed), (vec!["b"], 1));
        assert_eq!(l.rows[0].cells, ["b", "y\u{fffd}"]);
        assert!(parse(b"{\"rows\":[{\"id\":\"\xff\"}]}", false, Format::Json).is_err());
    }

    #[test]
    fn rows_and_columns_are_capped_and_it_is_said() {
        let text: String = (0..MAX_ROWS + 1).map(|i| format!("r{i}\n")).collect();
        let l = tsv(&text);
        assert_eq!(l.rows.len(), MAX_ROWS);
        assert!(l.cut_rows && !l.cut_bytes && !l.cut_columns);
        assert_eq!(l.notices().len(), 1);
        assert!(!tsv(&text[..text.len() - "r5000\n".len()]).cut_rows);

        let l = tsv(&"c\t".repeat(13));
        assert_eq!(l.rows[0].cells.len(), 12);
        assert!(l.cut_columns && l.notices().len() == 1);
        let cells = vec!["\"c\""; 13].join(",");
        let l = json(&format!(r#"{{"rows":[{{"id":"a","cells":[{cells}]}}]}}"#));
        assert_eq!((l.rows[0].cells.len(), l.cut_columns), (12, true));
    }

    #[test]
    fn a_cut_output_loses_its_broken_last_line() {
        // half an id must not go into a command
        let l = parse(b"web-1\nweb-1", true, Format::Tsv).unwrap();
        assert_eq!((ids(&l), l.cut_bytes), (vec!["web-1"], true));
        assert_eq!(l.notices().len(), 1);
        let long = format!("a\n{}", "b".repeat(MAX_OUTPUT_BYTES));
        let l = tsv(&long);
        assert_eq!((ids(&l), l.cut_bytes), (vec!["a"], true));
        assert!(parse(br#"{"rows":["#, true, Format::Json).is_err());
    }

    #[test]
    fn a_json_document_of_another_shape_is_an_error() {
        for bad in ["", "[", "[]", "{}", r#"{"rows":1}"#] {
            assert!(
                parse(bad.as_bytes(), false, Format::Json).is_err(),
                "{bad:?}"
            );
        }
        assert!(json(r#"{"rows":[]}"#).rows.is_empty());
        assert!(tsv("").rows.is_empty());
    }

    #[test]
    fn copy_is_taken_as_it_is_or_not_at_all() {
        let l = json(
            r#"{"rows":[{"id":"a","copy":"s3://b/a\u200bb c"},{"id":"b","copy":""},
                        {"id":"c","copy":"a\u001b[31mb"},{"id":"d","copy":7},{"id":"e"}]}"#,
        );
        let copies: Vec<_> = l.rows.iter().map(|r| r.copy.as_deref()).collect();
        assert_eq!(
            copies,
            [Some("s3://b/a\u{200b}b c"), None, None, None, None]
        );
        assert_eq!(tsv("a\tb").rows[0].copy, None);
    }
}
