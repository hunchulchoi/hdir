//! A Windows directory listing (`FILE_ID_BOTH_DIR_INFO` entries in a buffer)
//! read as plain bytes: no alignment is assumed, which some filesystem
//! drivers do not keep (rust-lang/rust#104530), and nothing outside the
//! buffer is read. No system calls, so it is tested everywhere.

use std::io;

/// Where the fields are in an entry; `win.rs` checks these against the
/// system's struct.
pub(crate) const NEXT_ENTRY_OFFSET: usize = 0;
pub(crate) const FILE_ATTRIBUTES: usize = 56;
pub(crate) const FILE_NAME_LENGTH: usize = 60;
/// Holds the reparse tag of a reparse point.
pub(crate) const EA_SIZE: usize = 64;
/// The name starts here: the size of what comes before it.
pub(crate) const FILE_NAME: usize = 104;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) name: Vec<u16>,
    pub(crate) attributes: u32,
    pub(crate) tag: u32,
}

/// The entries of one listing, `.` and `..` among them.
pub(crate) fn parse(buffer: &[u8]) -> io::Result<Vec<Entry>> {
    let bad = |why: &str| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("bad directory listing: {why}"),
        )
    };
    let mut out = Vec::new();
    let mut at = 0;
    loop {
        // (every `at` is inside the buffer, so these sums cannot overflow)
        let entry = &buffer[at..];
        if entry.len() < FILE_NAME {
            return Err(bad("an entry is cut off"));
        }
        let field = |from: usize| {
            u32::from_le_bytes([
                entry[from],
                entry[from + 1],
                entry[from + 2],
                entry[from + 3],
            ])
        };
        let length = field(FILE_NAME_LENGTH) as usize;
        // an empty name would be taken for the folder itself
        if length == 0 || !length.is_multiple_of(2) {
            return Err(bad("a name of an impossible length"));
        }
        if length > entry.len() - FILE_NAME {
            return Err(bad("a name runs past the end"));
        }
        let (name, _) = entry[FILE_NAME..FILE_NAME + length].as_chunks::<2>();
        let name = name.iter().map(|&c| u16::from_le_bytes(c)).collect();
        out.push(Entry {
            name,
            attributes: field(FILE_ATTRIBUTES),
            tag: field(EA_SIZE),
        });
        match field(NEXT_ENTRY_OFFSET) as usize {
            0 => return Ok(out),
            next if next < entry.len() => at += next,
            _ => return Err(bad("the next entry is outside")),
        }
    }
}

/// Whether a listing that failed with `error` has simply ended. `restart`:
/// it was the first of its folder.
pub(crate) fn ended(error: u32, restart: bool) -> bool {
    const FILE_NOT_FOUND: u32 = 2;
    const NO_MORE_FILES: u32 = 18;
    error == NO_MORE_FILES || (restart && error == FILE_NOT_FOUND)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    /// Write one entry at `at`.
    fn put(buf: &mut [u8], at: usize, next: u32, name: &[u16], attributes: u32, tag: u32) {
        let mut set = |field: usize, v: u32| {
            buf[at + field..at + field + 4].copy_from_slice(&v.to_le_bytes());
        };
        set(NEXT_ENTRY_OFFSET, next);
        set(FILE_ATTRIBUTES, attributes);
        set(FILE_NAME_LENGTH, name.len() as u32 * 2);
        set(EA_SIZE, tag);
        for (i, c) in name.iter().enumerate() {
            let from = at + FILE_NAME + i * 2;
            buf[from..from + 2].copy_from_slice(&c.to_le_bytes());
        }
    }

    fn refused(buf: &[u8]) {
        let e = parse(buf).expect_err("a bad listing");
        assert_eq!(e.kind(), io::ErrorKind::InvalidData, "{e}");
    }

    #[test]
    fn entries_are_read_wherever_they_start() {
        let mut buf = vec![0u8; 600];
        put(&mut buf, 0, 111, &wide("."), 0x10, 0);
        // odd and unaligned offsets
        put(&mut buf, 111, 131, &wide("한글 '파일'"), 0x20, 0);
        put(&mut buf, 242, 0, &wide("d"), 0x410, 0xA000_0003);
        let got = parse(&buf).unwrap();
        let entry = |name, attributes, tag| Entry {
            name: wide(name),
            attributes,
            tag,
        };
        assert_eq!(
            got,
            [
                entry(".", 0x10, 0),
                entry("한글 '파일'", 0x20, 0),
                entry("d", 0x410, 0xA000_0003),
            ]
        );
        // and in a buffer that itself starts at an odd address
        let mut shifted = vec![0u8];
        shifted.extend_from_slice(&buf);
        assert_eq!(parse(&shifted[1..]).unwrap(), got);
    }

    #[test]
    fn a_next_entry_outside_the_buffer_is_refused() {
        for next in [200, 150, u32::MAX] {
            let mut buf = vec![0u8; 200];
            put(&mut buf, 0, next, &wide("a"), 0, 0);
            refused(&buf);
        }
    }

    #[test]
    fn a_name_past_the_end_is_refused() {
        let mut buf = vec![0u8; 120];
        put(&mut buf, 0, 0, &wide("abcd"), 0, 0);
        assert!(parse(&buf).is_ok());
        for length in [18u32, u32::MAX - 1] {
            buf[FILE_NAME_LENGTH..FILE_NAME_LENGTH + 4].copy_from_slice(&length.to_le_bytes());
            refused(&buf);
        }
        // shorter than the fixed part
        refused(&buf[..FILE_NAME - 1]);
    }

    #[test]
    fn a_name_that_cannot_be_one_is_refused() {
        let mut buf = vec![0u8; 200];
        // an empty name would mean the folder itself
        refused(&buf);
        put(&mut buf, 0, 0, &wide("ab"), 0, 0);
        buf[FILE_NAME_LENGTH..FILE_NAME_LENGTH + 4].copy_from_slice(&3u32.to_le_bytes());
        refused(&buf);
    }

    #[test]
    fn a_first_listing_that_finds_nothing_is_an_empty_folder() {
        const NOT_FOUND: u32 = 2;
        const NO_MORE_FILES: u32 = 18;
        assert!(ended(NO_MORE_FILES, true));
        assert!(ended(NO_MORE_FILES, false));
        assert!(ended(NOT_FOUND, true));
        assert!(!ended(NOT_FOUND, false));
        assert!(!ended(5, true));
    }
}
