//! Makes coding fonts fit the renderer's one-glyph-per-character cells: turns
//! ligatures off, and fixes fonts that call double-width glyphs one cell wide.
//!
//! "Nerd Font Mono" builds of D2Coding set every advance to one cell, Hangul
//! included, while the outlines stay two cells wide. Terminals ignore that,
//! but the renderer scales a glyph by `cells / advance`, so Hangul came out
//! twice as large and mostly cut off. The advances are corrected in the copy
//! of the font held in memory; the file on disk is not touched.

use std::collections::BTreeSet;

fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(data.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(data: &[u8], at: usize) -> Option<usize> {
    let v = u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?);
    usize::try_from(v).ok()
}

/// Where the (first) face's table directory starts.
fn face_offset(data: &[u8]) -> Option<usize> {
    if data.starts_with(b"ttcf") {
        u32_at(data, 12)
    } else {
        Some(0)
    }
}

/// The directory record of a table: its file offset is at +8, length at +12.
fn record(data: &[u8], face: usize, tag: &[u8; 4]) -> Option<usize> {
    let count = usize::from(u16_at(data, face.checked_add(4)?)?);
    (0..count)
        .map(|i| face + 12 + 16 * i)
        .find(|&r| data.get(r..r + 4) == Some(tag))
}

/// Whether a glyph's advance is wrong: its character takes two cells but the
/// font says it is no wider than `cell`, the advance of `m`.
pub fn is_too_narrow(char_cells: usize, advance: u16, cell: u16) -> bool {
    char_cells == 2 && advance > 0 && advance <= cell
}

/// `data` with the advance of every glyph in `glyphs` set to `advance`, or
/// `None` when the font cannot be read. Only the first face of a collection.
///
/// Fixed-pitch fonts store one advance for all the glyphs at the end, so the
/// `hmtx` table is written again with one entry per glyph and appended.
pub fn with_advance(data: &[u8], glyphs: &BTreeSet<u16>, advance: u16) -> Option<Vec<u8>> {
    let face = face_offset(data)?;
    let record = |tag| record(data, face, tag);
    let hmtx_record = record(b"hmtx")?;
    let hmtx = u32_at(data, hmtx_record + 8)?;
    let long_count_at = u32_at(data, record(b"hhea")? + 8)?.checked_add(34)?;
    let long = usize::from(u16_at(data, long_count_at)?);
    let total = u16_at(data, u32_at(data, record(b"maxp")? + 8)?.checked_add(4)?)?;
    let last_long = long.checked_sub(1)?;

    let mut table = Vec::with_capacity(4 * usize::from(total));
    for glyph in 0..total {
        let g = usize::from(glyph);
        let own = u16_at(data, hmtx.checked_add(4 * g.min(last_long))?)?;
        let bearing = if g < long {
            4 * g + 2
        } else {
            4 * long + 2 * (g - long)
        };
        let bearing = u16_at(data, hmtx.checked_add(bearing)?)?;
        let new = if glyphs.contains(&glyph) {
            advance
        } else {
            own
        };
        table.extend(new.to_be_bytes());
        table.extend(bearing.to_be_bytes());
    }

    let mut out = data.to_vec();
    out.resize(out.len().next_multiple_of(4), 0);
    let at = u32::try_from(out.len()).ok()?;
    let len = u32::try_from(table.len()).ok()?;
    out.extend(table);
    out[hmtx_record + 8..hmtx_record + 12].copy_from_slice(&at.to_be_bytes());
    out[hmtx_record + 12..hmtx_record + 16].copy_from_slice(&len.to_be_bytes());
    out[long_count_at..long_count_at + 2].copy_from_slice(&total.to_be_bytes());
    Some(out)
}

/// `data` without its glyph substitutions, i.e. without ligatures: programming
/// fonts draw `..` or `->` as one glyph across cells, which the renderer cuts
/// off at the cell edge. The table is hidden by renaming it in the directory.
pub fn without_ligatures(mut data: Vec<u8>) -> Vec<u8> {
    if let Some(at) = face_offset(&data).and_then(|face| record(&data, face, b"GSUB")) {
        // sorts where GSUB did, for readers that search the directory
        data[at..at + 4].copy_from_slice(b"GSUX");
    }
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    const HHEA: usize = 12 + 3 * 16;
    const MAXP: usize = HHEA + 36;
    const HMTX: usize = MAXP + 8;

    /// The three tables that matter: 5 glyphs, of which 2 have their own
    /// advance and the last 3 share glyph 1's, as fixed-pitch fonts do.
    fn font(base: usize) -> Vec<u8> {
        let mut d = vec![0, 1, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0];
        for (tag, at, len) in [(b"hhea", HHEA, 36), (b"hmtx", HMTX, 14), (b"maxp", MAXP, 6)] {
            d.extend(tag);
            d.extend([0; 4]);
            d.extend(u32::try_from(base + at).unwrap().to_be_bytes());
            d.extend(u32::try_from(len).unwrap().to_be_bytes());
        }
        d.extend([0; 34]);
        d.extend(2u16.to_be_bytes()); // numberOfHMetrics
        d.extend([0, 1, 0, 0, 0, 5, 0, 0]); // maxp: 5 glyphs
        for v in [400u16, 1, 500, 2, 3, 4, 5] {
            d.extend(v.to_be_bytes());
        }
        d
    }

    /// (advance, left side bearing) of every glyph.
    fn metrics(d: &[u8], base: usize) -> Vec<(u16, u16)> {
        let table = |tag: &[u8]| {
            let r = (0..3)
                .map(|i| base + 12 + i * 16)
                .find(|&r| &d[r..r + 4] == tag);
            u32_at(d, r.unwrap() + 8).unwrap()
        };
        let long = usize::from(u16_at(d, table(b"hhea") + 34).unwrap());
        let hmtx = table(b"hmtx");
        (0..5)
            .map(|g| {
                let adv = u16_at(d, hmtx + 4 * g.min(long - 1)).unwrap();
                let lsb = if g < long {
                    hmtx + 4 * g + 2
                } else {
                    hmtx + 4 * long + 2 * (g - long)
                };
                (adv, u16_at(d, lsb).unwrap())
            })
            .collect()
    }

    #[test]
    fn only_the_named_glyphs_change_even_when_they_share_an_advance() {
        let d = font(0);
        assert_eq!(
            metrics(&d, 0),
            [(400, 1), (500, 2), (500, 3), (500, 4), (500, 5)]
        );
        let fixed = with_advance(&d, &BTreeSet::from([3]), 1000).unwrap();
        assert_eq!(
            metrics(&fixed, 0),
            [(400, 1), (500, 2), (500, 3), (1000, 4), (500, 5)]
        );
    }

    #[test]
    fn the_first_face_of_a_collection_is_fixed() {
        let mut d = b"ttcf\0\x01\0\0\0\0\0\x01\0\0\0\x10".to_vec();
        d.extend(font(16));
        let fixed = with_advance(&d, &BTreeSet::from([4]), 1000).unwrap();
        assert_eq!(metrics(&fixed, 16)[3..], [(500, 4), (1000, 5)]);
    }

    #[test]
    fn only_wide_characters_with_a_one_cell_advance_are_too_narrow() {
        assert!(is_too_narrow(2, 500, 500), "Hangul in a Nerd Font Mono");
        assert!(!is_too_narrow(2, 1000, 500), "D2Coding itself is right");
        assert!(!is_too_narrow(2, 2048, 1802), "proportional: Malgun Gothic");
        assert!(!is_too_narrow(1, 500, 500));
        assert!(!is_too_narrow(0, 500, 500));
        assert!(!is_too_narrow(2, 0, 500), "a combining glyph stays at 0");
    }

    #[test]
    fn ligatures_are_hidden_and_nothing_else_changes() {
        let mut d = font(0);
        d[12..16].copy_from_slice(b"GSUB"); // stands in for the hhea record
        let out = without_ligatures(d.clone());
        assert_ne!(&out[12..16], b"GSUB");
        assert!(out[12..16] < b"OS/2"[..], "the directory stays sorted");
        assert!(out[12..16] > b"GPOS"[..]);
        assert_eq!(out[16..], d[16..]);
        assert_eq!(without_ligatures(font(0)), font(0), "no such table");
        assert_eq!(without_ligatures(vec![1, 2]), [1, 2]);
    }

    #[test]
    fn a_broken_font_is_refused_without_a_panic() {
        let d = font(0);
        for len in 0..d.len() {
            assert!(
                with_advance(&d[..len], &BTreeSet::from([3]), 1000).is_none(),
                "{len}"
            );
        }
        let mut none = d.clone();
        none[HHEA + 35] = 0; // numberOfHMetrics = 0
        assert!(with_advance(&none, &BTreeSet::from([3]), 1000).is_none());
    }
}
