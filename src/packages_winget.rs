//! winget's commands and its tables (HDIR-340, `docs/packages.md`). Pure.
//!
//! winget has no output for programs. Its tables are aligned by display
//! width, their headers are translated and hold blanks ("장치 ID"), so a
//! column is where the header has a word and the rows have their text, never
//! what the header says. A row that does not line up is counted, not guessed.

use std::collections::{HashMap, HashSet};

use unicode_width::UnicodeWidthChar;

use crate::i18n::t;
use crate::packages::{Kind, Package, PackagesError, classify, field, lines, words};

/// "No package found", for a list as for a search.
pub const NOTHING_FOUND: i32 = 0x8A15_0014_u32 as i32;
/// The installed version when winget does not know it (not translated).
pub const UNKNOWN_VERSION: &str = "Unknown";
/// winget's own end after Ctrl-C, that of a program Windows ended so, and
/// "Operation aborted" (a download that was stopped).
const CTRL_C: [i32; 3] = [
    0x8A15_0005_u32 as i32,
    0xC000_013A_u32 as i32,
    0x8000_4004_u32 as i32,
];
/// The terms of a source were not agreed to.
const NOT_AGREED: i32 = 0x8A15_0046_u32 as i32;

/// winget asks nothing while it is read, and only its own source is used:
/// what the others have is no `--source winget` of a command.
const READING: [&str; 3] = ["--source", "winget", "--disable-interactivity"];

/// The installed packages, with the newer versions.
pub fn list_args() -> Vec<String> {
    words(&[&["winget", "list"][..], &READING].concat())
}

pub fn pins_args() -> Vec<String> {
    words(&[&["winget", "pin", "list"][..], &READING].concat())
}

/// The search for `text`; `=`: a text like an option is none.
pub fn search_args(text: &str) -> Option<Vec<String>> {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let query = format!("--query={text}");
    (!text.is_empty()).then(|| words(&[&["winget", "search", &query][..], &READING].concat()))
}

/// Whether `id` may go into a command.
pub fn valid_id(id: &str) -> bool {
    id.len() <= 255
        && id.contains('.')
        && id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
}

/// `line` before and from the cell `at`; `None` when no column can begin
/// there: something else goes over it.
fn cut(line: &str, at: usize) -> Option<(&str, &str)> {
    let mut cell = 0;
    for (i, c) in line.char_indices() {
        let width = c.width().unwrap_or(0);
        if cell == at && width > 0 {
            let (before, from) = line.split_at(i);
            return (at == 0 || before.ends_with(' ')).then_some((before, from));
        }
        cell += width;
        if cell > at && width > 1 {
            return None;
        }
    }
    (cell <= at).then_some((line, ""))
}

/// The cells at which a word of the header begins.
fn word_starts(header: &str) -> Vec<usize> {
    let (mut cell, mut blank, mut starts) = (0, true, Vec::new());
    for c in header.chars() {
        if blank && c != ' ' {
            starts.push(cell);
        }
        blank = c == ' ';
        cell += c.width().unwrap_or(0);
    }
    starts
}

/// The first of `starts` after `after` at which the most rows have text.
fn column(rows: &[&str], starts: &[usize], after: usize) -> Option<usize> {
    let begins =
        |row: &str, at| cut(row, at).is_some_and(|(_, s)| !s.is_empty() && !s.starts_with(' '));
    let mut best = (0, None);
    for &at in starts.iter().filter(|&&at| at > after) {
        let n = rows.iter().filter(|row| begins(row, at)).count();
        if n > best.0 {
            best = (n, Some(at));
        }
    }
    best.1
}

/// The table of an output: its header and its rows. `None`: there is none.
fn table(lines: &[String]) -> Option<(&str, Vec<&str>)> {
    let rule = |l: &String| l.len() >= 10 && l.bytes().all(|b| b == b'-');
    let at = lines.iter().position(rule).filter(|&at| at > 0)?;
    // what a progress line left before the header
    let header = lines[at - 1].rsplit('\r').next()?;
    let rows = lines[at + 1..].iter().map(|l| l.trim_end());
    Some((header, rows.filter(|l| !l.is_empty()).collect()))
}

/// The name, the id and what is from the version on. Nothing but the id is
/// between the two columns.
fn row(line: &str, id_at: usize, version_at: Option<usize>) -> Option<(&str, &str, &str)> {
    let (line, after) = match version_at {
        Some(at) => cut(line, at)?,
        None => (line, ""),
    };
    let (name, id) = cut(line, id_at)?;
    let (name, id) = (name.trim(), id.trim());
    // what is not from winget's source goes by its place in the registry,
    // which can have blanks (winget 1.11 lists those too)
    let one = !id.is_empty() && (!id.contains(' ') || id.contains('\\'));
    one.then_some((if name.is_empty() { id } else { name }, id, after))
}

/// Each package's name and id, and how many rows were not understood.
/// `None`: there is no table.
pub fn names(out: &[u8]) -> Option<(Vec<(String, String)>, usize)> {
    let lines = lines(out);
    let (header, rows) = table(&lines)?;
    let starts = word_starts(header);
    let Some(id_at) = column(&rows, &starts, 0) else {
        return Some((Vec::new(), rows.len()));
    };
    let version_at = column(&rows, &starts, id_at);
    let found: Vec<_> = rows
        .iter()
        .filter_map(|line| row(line, id_at, version_at))
        .map(|(name, id, _)| (field(name), field(id)))
        .collect();
    let unread = rows.len() - found.len();
    Some((found, unread))
}

/// The packages of the answer to [`list_args`], and how many rows were not
/// (all) understood.
pub fn parse_installed(out: &[u8]) -> Result<(Vec<Package>, usize), PackagesError> {
    let lines = lines(out);
    let (header, rows) = table(&lines).ok_or(PackagesError::Unreadable)?;
    let starts = word_starts(header);
    let id_at = column(&rows, &starts, 0).ok_or(PackagesError::Unreadable)?;
    let version_at = column(&rows, &starts, id_at).ok_or(PackagesError::Unreadable)?;
    // the column is only there when something has a newer version
    let newer_at = column(&rows, &starts, version_at);
    let newer = |line: &&str| Some(cut(line, newer_at?)?.1.trim().to_string());
    // versions have numbers, but for some of them ("latest"): when none has
    // one it is another column
    let odd = !rows
        .iter()
        .filter_map(newer)
        .any(|v| v.contains(|c: char| c.is_ascii_digit()));
    let mut unread = 0;
    let mut packages = Vec::new();
    for line in &rows {
        let version_and_newer = |line| {
            let (name, id, after) = row(line, id_at, Some(version_at))?;
            let version = match newer_at {
                Some(at) => cut(after, at - version_at)?.0,
                None => after,
            };
            Some((name, id, version.trim())).filter(|r| !r.2.is_empty())
        };
        let Some((name, id, version)) = version_and_newer(line) else {
            unread += 1;
            continue;
        };
        let newer = newer(line).filter(|v| !v.is_empty());
        if odd && newer.is_some() {
            unread += 1;
        }
        packages.push(Package {
            name: field(name),
            id: field(id),
            kind: Kind::Winget,
            installed: field(version),
            available: newer.filter(|_| !odd).map(|v| field(&v)),
            description: String::new(),
            pinned: false,
            usable: valid_id(id),
            versions_of_id: 1,
            requested: true,
        });
    }
    let mut times: HashMap<String, usize> = HashMap::new();
    for p in &packages {
        *times.entry(p.id.clone()).or_default() += 1;
    }
    for p in &mut packages {
        p.versions_of_id = times[&p.id];
    }
    Ok((packages, unread))
}

/// Mark what the answer to [`pins_args`] names; `false` when that was not
/// all understood. Without a pin there is a sentence and no table. Only the
/// id counts: a pin may be of something that is not installed, without a
/// version.
pub fn mark_pins(packages: &mut [Package], out: &[u8]) -> bool {
    let lines = lines(out);
    let Some((header, rows)) = table(&lines) else {
        return true;
    };
    let id_at = column(&rows, &word_starts(header), 0);
    let id = |line: &&str| cut(line, id_at?)?.1.split(' ').next().map(str::to_string);
    let pins: Vec<String> = rows
        .iter()
        .filter_map(id)
        .filter(|id| valid_id(id))
        .collect();
    let unread = rows.len() - pins.len();
    let pinned: HashSet<String> = pins.into_iter().collect();
    for p in packages {
        p.pinned = pinned.contains(&p.id);
    }
    unread == 0
}

/// Whether a command that ended with `code` was stopped by the person.
pub fn stopped(code: i32) -> bool {
    CTRL_C.contains(&code)
}

/// What winget says about its exit code `code`.
pub fn error_args(code: i32) -> Vec<String> {
    let code = format!("{code:#X}");
    words(&["winget", "error", &code, "--disable-interactivity"])
}

/// The text of the answer to [`error_args`]: the line after the code.
pub fn parse_error(out: &[u8]) -> Option<String> {
    let lines = lines(out);
    let mut lines = lines.iter().map(|l| l.trim()).filter(|l| !l.is_empty());
    let first = lines.next()?;
    let text = lines.next().filter(|l| *l != "unknown error")?;
    first.starts_with("0x").then(|| field(text))
}

/// Why winget did not answer. It says so on stdout, and its exit codes are
/// known by their hex.
pub fn failure(code: Option<i32>, stdout: &[u8], stderr: &[u8]) -> PackagesError {
    if code == Some(NOT_AGREED) {
        return PackagesError::Other(
            t(
                "winget 원본의 약관에 아직 동의하지 않음: 터미널에서 winget list를 한 번 실행하세요",
                "The terms of winget's source are not agreed to yet: run winget list once in a terminal",
            )
            .into(),
        );
    }
    let printed = String::from_utf8_lossy(stdout);
    let first = printed.lines().map(str::trim).find(|l| !l.is_empty());
    match (code.filter(|&c| c < 0), first) {
        (Some(c), Some(l)) => PackagesError::Other(format!("{} ({c:#X})", field(l))),
        (Some(c), None) => {
            let c = format!("{c:#X}");
            PackagesError::Other(crate::tr!("종료 코드 {c}", "exit code {c}"))
        }
        _ => classify(code, &String::from_utf8_lossy(stderr)),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use unicode_width::UnicodeWidthStr;

    /// A table as winget 1.30 prints it where there is no terminal; no
    /// package in these tests is from a real list.
    pub(crate) fn made(header: &[&str], rows: &[&[&str]]) -> String {
        let width = |i: usize| {
            let cells = rows.iter().map(|r| r[i].width());
            cells.chain([header[i].width()]).max().unwrap()
        };
        let line = |r: &[&str]| {
            let cells = r.iter().enumerate();
            let padded = cells.map(|(i, s)| format!("{s}{}", " ".repeat(width(i) - s.width())));
            format!("{}\r\n", padded.collect::<Vec<_>>().join(" ").trim_end())
        };
        let all = (0..header.len()).map(|i| width(i) + 1).sum::<usize>() - 1;
        let rows: String = rows.iter().map(|r| line(r)).collect();
        format!("{}{}\r\n{rows}", line(header), "-".repeat(all))
    }

    pub(crate) const KO: [&str; 4] = ["이름", "장치 ID", "버전", "사용 가능"];
    const EN: [&str; 4] = ["Name", "Id", "Version", "Available"];

    fn read(out: &str) -> (Vec<[String; 4]>, usize) {
        let (packages, unread) = parse_installed(out.as_bytes()).unwrap();
        let row = |p: Package| [p.name, p.id, p.installed, p.available.unwrap_or_default()];
        (packages.into_iter().map(row).collect(), unread)
    }

    fn check(header: &[&str], rows: &[&[&str]]) {
        let want: Vec<[String; 4]> = rows
            .iter()
            .map(|r| std::array::from_fn(|i| r.get(i).copied().unwrap_or_default().to_string()))
            .collect();
        assert_eq!(read(&made(header, rows)), (want, 0), "{rows:?}");
    }

    #[test]
    fn a_table_is_read_by_where_its_columns_are() {
        let rows: &[&[&str]] = &[
            &["한글 편집기 2", "Made.Editor", "< 3.14.7", "3.15"],
            &["Tool (x64) 1.2 beta", "Made-Up.Tool.x64", "1.2", ""],
            &["ａ넓은", "A.B", "Unknown", "20.0.1-rc1"],
        ];
        check(&KO, rows);
        check(&EN, rows);
        // each alone: the header is wider than what is under it
        for row in rows {
            check(&KO, &[row]);
            check(&EN, &[row]);
        }
        // nothing newer: no such column
        let three: &[&[&str]] = &[&["가", "A.B", "1"], &["나 다", "Made.Up", "< 2"]];
        check(&KO[..3], three);
        check(&EN[..3], &three[..1]);
    }

    #[test]
    fn a_newer_version_may_be_words() {
        let rows: &[&[&str]] = &[
            &["One", "Made.One", "1.0", "1.1"],
            &["Two", "Made.Two", "2023 R2", "2024 R1 (beta)"],
            &["Three", "Made.Three", "3", "latest"],
        ];
        check(&KO, rows);
        // what a progress line left before the header
        let table = made(&KO, rows).replacen("이름", "  - \r   \r이름", 1);
        assert_eq!(read(&table).0.len(), 3);
    }

    #[test]
    fn a_table_as_it_was_printed() {
        let out = "이름        장치 ID     버전 사용 가능\r\n\
                   --------------------------------------\r\n\
                   가나 도구   Made.Tool   1.0  1.1\r\n\
                   Other       Made.Other  2\r\n";
        let row = |r: [&str; 4]| r.map(str::to_string);
        let want = vec![
            row(["가나 도구", "Made.Tool", "1.0", "1.1"]),
            row(["Other", "Made.Other", "2", ""]),
        ];
        assert_eq!(read(out), (want, 0));
    }

    /// winget 1.11 on a hosted runner: it cuts at 120 cells where there is no
    /// terminal, and lists what is not from its source.
    #[test]
    fn a_table_of_an_older_winget_is_read() {
        let out = "\r   - \r      \r\n\
Name                                        Id                                           Version         Available\r\n\
-----------------------------------------------------------------------------------------------------------------------\r\n\
Git                                         Git.Git                                      2.56.1.2        \r\n\
ImageMagick 7.1.2-25 Q16-HDRI (64-bit) (20… ImageMagick.ImageMagick                      7.1.2.25        7.1.2.38\r\n\
Mozilla Firefox (x64 en-US)                 ARP\\Machine\\X64\\Mozilla Firefox              162.0           \r\n\
Microsoft Windows Application Compatibilit… ARP\\Machine\\X64\\{22221111-1111-1111-1111-11… Unknown         \r\n\
Windows Security                            MSIX\\Microsoft.SecHealthUI_1000.29700.1004.… 1000.29700.100… \r\n";
        let (packages, unread) = parse_installed(out.as_bytes()).unwrap();
        assert_eq!((packages.len(), unread), (5, 0));
        assert_eq!(packages[1].available.as_deref(), Some("7.1.2.38"));
        assert_eq!(packages[2].id, r"ARP\Machine\X64\Mozilla Firefox");
        assert_eq!(packages[3].installed, "Unknown");
        // a cut id, or one of no source, is in no command
        let usable: Vec<_> = packages.iter().map(|p| p.usable).collect();
        assert_eq!(usable, [true, true, false, false, false]);
    }

    #[test]
    fn a_row_that_does_not_line_up_is_counted_and_not_guessed() {
        let good: &[&[&str]] = &[
            &["One", "Made.One", "1.0", "1.1"],
            &["Two", "Made.Two", "2.0", ""],
        ];
        let bad = "2 packages have a pin and are left out of it\r\nA very long line";
        let (rows, unread) = read(&format!("{}\r\n{bad}\r\n", made(&KO, good)));
        assert_eq!((rows.len(), unread), (2, 2), "{rows:?}");
        // a sentence with a word where the ids begin
        let table = made(&KO, good);
        let (found, unread) = names(format!("{table}abc and more words\r\n").as_bytes()).unwrap();
        assert_eq!((found.len(), unread), (2, 1), "{found:?}");
        // a fourth column that is something else is no newer version
        let other: &[&[&str]] = &[&["One", "Made.One", "1.0", "winget"]];
        let (rows, unread) = read(&made(&KO, other));
        assert_eq!((rows[0][3].as_str(), unread), ("", 1));
    }

    #[test]
    fn what_is_no_table_is_no_empty_list() {
        for out in ["", "아무 말\r\n", "----------------\r\n"] {
            let read = parse_installed(out.as_bytes());
            assert_eq!(read, Err(PackagesError::Unreadable), "{out:?}");
            assert_eq!(names(out.as_bytes()), None);
        }
    }

    #[test]
    fn an_id_on_two_rows_says_so_and_an_odd_one_is_not_usable() {
        let rows: &[&[&str]] = &[
            &["One", "Made.One", "1.0"],
            &["One", "Made.One", "2.0"],
            &["Two", r"ARP\User\X.Y", "1"],
        ];
        let (p, _) = parse_installed(made(&KO[..3], rows).as_bytes()).unwrap();
        let seen: Vec<_> = p.iter().map(|p| (p.versions_of_id, p.usable)).collect();
        assert_eq!(seen, [(2, true), (2, true), (1, false)]);
        for bad in [
            "", "nodot", "-a.b", "a.b c", "a.b…", "a.b&c", "a.%x%", "가.나",
        ] {
            assert!(!valid_id(bad), "{bad}");
        }
        assert!(valid_id("Made-Up.Tool++_2") && valid_id("7made.7up"));
    }

    #[test]
    fn a_search_gives_names_and_ids_whatever_is_after_them() {
        let header = ["이름", "장치 ID", "버전", "일치"];
        let rows: &[&[&str]] = &[
            &["UP", "a.UP", "0.4", "Tag: 한글"],
            &["Bad ge", "made.Badge", "1", ""],
        ];
        let (found, unread) = names(made(&header, rows).as_bytes()).unwrap();
        let want = [("UP", "a.UP"), ("Bad ge", "made.Badge")];
        assert_eq!(found, want.map(|(n, id)| (n.to_string(), id.to_string())));
        assert_eq!(unread, 0);
    }

    #[test]
    fn pins_are_marked() {
        let rows: &[&[&str]] = &[&["One", "Made.One", "1"], &["Two", "Made.Two", "1"]];
        let (mut p, _) = parse_installed(made(&EN[..3], rows).as_bytes()).unwrap();
        assert!(mark_pins(&mut p, "구성된 핀이 없습니다.\r\n".as_bytes()));
        assert!(p.iter().all(|p| !p.pinned));
        let header = ["Name", "Id", "Version", "Source", "Pin type"];
        let pins = made(&header, &[&["Two", "Made.Two", "1", "winget", "Pinning"]]);
        assert!(mark_pins(&mut p, pins.as_bytes()));
        assert_eq!(
            p.iter().map(|p| p.pinned).collect::<Vec<_>>(),
            [false, true]
        );
        // one that is not installed has no version
        let rows: &[&[&str]] = &[
            &["Gone", "Made.Gone", "", "winget", "Pinning"],
            &["Two", "Made.Two", "1", "winget", "Pinning"],
        ];
        assert!(mark_pins(&mut p, made(&header, rows).as_bytes()));
        assert!(p[1].pinned);
        assert!(!mark_pins(&mut p, format!("{pins}???\r\n").as_bytes()));
    }

    #[test]
    fn the_commands_only_read_and_agree_to_nothing() {
        let search = search_args(" --help  a\"b ").unwrap();
        assert_eq!(search[..3], ["winget", "search", "--query=--help a\"b"]);
        assert_eq!(search_args(" \t"), None);
        assert_eq!(
            list_args().join(" "),
            "winget list --source winget --disable-interactivity"
        );
        for argv in [search, list_args(), pins_args()] {
            assert_eq!(argv.last().unwrap(), "--disable-interactivity");
            assert!(!argv.iter().any(|a| a.contains("accept")), "{argv:?}");
        }
    }

    #[test]
    fn a_code_is_explained_by_winget() {
        assert_eq!(error_args(-1978335212)[2], "0x8A150014");
        let said = "0x8a15010c : APPINSTALLER_CLI_ERROR_X\n설치를 취소했습니다.\n";
        assert_eq!(
            parse_error(said.as_bytes()).unwrap(),
            "설치를 취소했습니다."
        );
        for none in [
            "",
            "0xc000013a\nunknown error\n",
            "Windows v1\nother\n",
            "0x1\n",
        ] {
            assert_eq!(parse_error(none.as_bytes()), None, "{none:?}");
        }
        assert!(stopped(0x8A15_0005_u32 as i32) && !stopped(NOTHING_FOUND) && !stopped(1));
    }

    #[test]
    fn a_failure_has_what_winget_said_and_its_code() {
        let said = |code, out: &str| failure(code, out.as_bytes(), b"").message();
        let hex = 0x8A15_0012_u32 as i32;
        assert_eq!(
            said(Some(hex), "\r\n없는 원본: x\r\n더\r\n"),
            "없는 원본: x (0x8A150012)"
        );
        assert!(said(Some(hex), "").contains("0x8A150012"));
        assert!(said(Some(NOT_AGREED), "The terms\r\n").contains("winget list"));
        let stopped = failure(None, b"half a table", b"stopped");
        assert_eq!(stopped.message(), "stopped");
        let missing = failure(Some(crate::services::MISSING_CODE), b"", b"");
        assert_eq!(missing, PackagesError::Missing);
    }
}
