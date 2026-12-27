//! Box-drawing lines (U+2500-257F) and block elements (U+2580-259F) drawn as
//! shapes instead of font glyphs, so neighbouring cells join without gaps or
//! seams at any cell size. Every cell of one size uses the same integer line
//! positions, so the ends of two neighbours always meet. Braille patterns
//! (U+2800-28FF) are drawn too: the cat of the top row is made of them, and
//! not every font has them.

use super::mask::Mask;

/// The coverage of `ch` in a `w` x `h` pixel cell box, or `None` when `ch` is
/// not one of the characters drawn here (the font draws those).
pub fn mask(ch: char, w: u32, h: u32) -> Option<Mask> {
    if w == 0 || h == 0 {
        return None;
    }
    let (wi, hi) = (w as i32, h as i32);
    let mut m = Mask::new(0, 0, w, h);
    if let Some(arms) = single_arms(ch) {
        lines(&mut m, arms, wi, hi);
    } else if let Some(rects) = double_rects(ch) {
        // x and y positions of the strokes: edge, outer stroke, gap, inner stroke, edge
        let t = stroke(h);
        let (cx, cy) = ((wi - t) / 2, (hi - t) / 2);
        let xs = [0, cx - t, cx, cx + t, cx + 2 * t, wi];
        let ys = [0, cy - t, cy, cy + t, cy + 2 * t, hi];
        for &(x0, y0, x1, y1) in rects {
            m.fill(xs[x0], ys[y0], xs[x1], ys[y1], 255);
        }
    } else if let 0x2800..=0x28FF = ch as u32 {
        braille(&mut m, ch as u32 - 0x2800, wi, hi);
    } else if !block(&mut m, ch, wi, hi) {
        return None;
    }
    Some(m)
}

/// The dots of a braille pattern, two by four, as evenly spread as whole
/// pixels allow: each a square in the middle of its part of the cell, with a
/// gap around it where the cell is large enough.
fn braille(m: &mut Mask, bits: u32, w: i32, h: i32) {
    // left column from the top: bits 0 1 2 6, right column: 3 4 5 7
    const DOTS: [[u32; 4]; 2] = [[0, 1, 2, 6], [3, 4, 5, 7]];
    let size = ((w / 2).min(h / 4) * 3 / 4).max(1);
    for (x, column) in (0..).zip(DOTS) {
        for (y, bit) in (0..).zip(column) {
            if bits & (1 << bit) != 0 {
                let x0 = (w * (2 * x + 1) / 2 - size) / 2;
                let y0 = (h * (2 * y + 1) / 4 - size) / 2;
                m.fill(x0.max(0), y0.max(0), x0 + size, y0 + size, 255);
            }
        }
    }
}

/// Thickness of a light line for a cell `h` pixels high.
fn stroke(h: u32) -> i32 {
    (h / 14).max(1) as i32
}

/// How one arm of a box character is drawn.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Arm {
    None,
    Light,
    Heavy,
}
use Arm::{Heavy as H, Light as L, None as N};

/// The (left, right, up, down) arms of the light and heavy line characters.
fn single_arms(ch: char) -> Option<[Arm; 4]> {
    Some(match ch {
        '─' => [L, L, N, N],
        '━' => [H, H, N, N],
        '│' => [N, N, L, L],
        '┃' => [N, N, H, H],
        '┌' | '╭' => [N, L, N, L],
        '┏' => [N, H, N, H],
        '┐' | '╮' => [L, N, N, L],
        '┓' => [H, N, N, H],
        '└' | '╰' => [N, L, L, N],
        '┗' => [N, H, H, N],
        '┘' | '╯' => [L, N, L, N],
        '┛' => [H, N, H, N],
        '├' => [N, L, L, L],
        '┣' => [N, H, H, H],
        '┤' => [L, N, L, L],
        '┫' => [H, N, H, H],
        '┬' => [L, L, N, L],
        '┳' => [H, H, N, H],
        '┴' => [L, L, L, N],
        '┻' => [H, H, H, N],
        '┼' => [L, L, L, L],
        '╋' => [H, H, H, H],
        '╴' => [L, N, N, N],
        '╵' => [N, N, L, N],
        '╶' => [N, L, N, N],
        '╷' => [N, N, N, L],
        '╸' => [H, N, N, N],
        '╹' => [N, N, H, N],
        '╺' => [N, H, N, N],
        '╻' => [N, N, N, H],
        _ => return None,
    })
}

/// Draw the arms of a light/heavy character. Every line is centred with the
/// same integer maths in every cell, so neighbours always meet.
fn lines(m: &mut Mask, [left, right, up, down]: [Arm; 4], w: i32, h: i32) {
    let light = stroke(h as u32);
    let thick = |a: Arm| match a {
        Arm::None => 0,
        Arm::Light => light,
        Arm::Heavy => 2 * light,
    };
    // the vertical stroke across the centre and the horizontal one
    let tv = thick(up).max(thick(down));
    let th = thick(left).max(thick(right));
    let vx = (w - tv) / 2;
    let hy = (h - th) / 2;
    // horizontal arms: a band as thick as the arm, ending where the vertical stroke ends
    for (arm, x0, x1) in [(left, 0, vx + tv), (right, vx, w)] {
        let t = thick(arm);
        let y = (h - t) / 2;
        m.fill(x0, y, x1, y + t, 255);
    }
    for (arm, y0, y1) in [(up, 0, hy + th), (down, hy, h)] {
        let t = thick(arm);
        let x = (w - t) / 2;
        m.fill(x, y0, x + t, y1, 255);
    }
}

/// Double-line characters as rectangles on a 6 x 6 lattice (see `mask`):
/// `(x0, y0, x1, y1)` are indexes into the stroke positions. Index 1..2 is the
/// first stroke, 2..3 the gap, 3..4 the second stroke.
#[allow(clippy::type_complexity)]
fn double_rects(ch: char) -> Option<&'static [(usize, usize, usize, usize)]> {
    Some(match ch {
        '═' => &[(0, 1, 5, 2), (0, 3, 5, 4)],
        '║' => &[(1, 0, 2, 5), (3, 0, 4, 5)],
        '╔' => &[(1, 1, 5, 2), (3, 3, 5, 4), (1, 1, 2, 5), (3, 3, 4, 5)],
        '╗' => &[(0, 1, 4, 2), (0, 3, 2, 4), (3, 1, 4, 5), (1, 3, 2, 5)],
        '╚' => &[(1, 3, 5, 4), (3, 1, 5, 2), (1, 0, 2, 4), (3, 0, 4, 2)],
        '╝' => &[(0, 3, 4, 4), (0, 1, 2, 2), (3, 0, 4, 4), (1, 0, 2, 2)],
        '╠' => &[
            (1, 0, 2, 5),
            (3, 0, 4, 2),
            (3, 3, 4, 5),
            (3, 1, 5, 2),
            (3, 3, 5, 4),
        ],
        '╣' => &[
            (3, 0, 4, 5),
            (1, 0, 2, 2),
            (1, 3, 2, 5),
            (0, 1, 2, 2),
            (0, 3, 2, 4),
        ],
        '╦' => &[
            (0, 1, 5, 2),
            (0, 3, 2, 4),
            (3, 3, 5, 4),
            (1, 1, 2, 5),
            (3, 1, 4, 5),
        ],
        '╩' => &[
            (0, 3, 5, 4),
            (0, 1, 2, 2),
            (3, 1, 5, 2),
            (1, 0, 2, 4),
            (3, 0, 4, 4),
        ],
        '╬' => &[
            (0, 1, 2, 2),
            (3, 1, 5, 2),
            (0, 3, 2, 4),
            (3, 3, 5, 4),
            (1, 0, 2, 2),
            (1, 3, 2, 5),
            (3, 0, 4, 2),
            (3, 3, 4, 5),
        ],
        _ => return None,
    })
}

/// Block elements. Halves and quarters are split at `w / 2` and `h / 2` so two
/// complementary blocks tile the cell exactly. Returns false for other chars.
fn block(m: &mut Mask, ch: char, w: i32, h: i32) -> bool {
    let (xm, ym) = (w / 2, h / 2);
    let eighths = |n: i32, total: i32| (total * n + 4) / 8;
    match ch {
        '\u{2580}' => m.fill(0, 0, w, ym, 255),
        '\u{2581}'..='\u{2587}' => {
            let n = ch as i32 - 0x2580;
            m.fill(0, h - eighths(n, h), w, h, 255);
        }
        '\u{2588}' => m.fill(0, 0, w, h, 255),
        '\u{2589}'..='\u{258F}' => {
            let n = 0x2590 - ch as i32;
            // the half is exactly the cell's left half, as the quadrants see it
            m.fill(0, 0, if n == 4 { xm } else { eighths(n, w) }, h, 255);
        }
        '\u{2590}' => m.fill(xm, 0, w, h, 255),
        '\u{2591}' => m.fill(0, 0, w, h, 64),
        '\u{2592}' => m.fill(0, 0, w, h, 128),
        '\u{2593}' => m.fill(0, 0, w, h, 191),
        '\u{2594}' => m.fill(0, 0, w, eighths(1, h).max(1), 255),
        '\u{2595}' => m.fill(w - eighths(1, w).max(1), 0, w, h, 255),
        '\u{2596}'..='\u{259F}' => {
            // bit 0 upper-left, 1 upper-right, 2 lower-left, 3 lower-right
            const QUADRANTS: [u8; 10] = [
                0b0100, 0b1000, 0b0001, 0b1101, 0b1001, 0b0111, 0b1011, 0b0010, 0b0110, 0b1110,
            ];
            let bits = QUADRANTS[(ch as u32 - 0x2596) as usize];
            for (bit, x0, y0, x1, y1) in [
                (1, 0, 0, xm, ym),
                (2, xm, 0, w, ym),
                (4, 0, ym, xm, h),
                (8, xm, ym, w, h),
            ] {
                if bits & bit != 0 {
                    m.fill(x0, y0, x1, y1, 255);
                }
            }
        }
        _ => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Cell sizes from tiny to large, odd and even.
    const SIZES: [(u32, u32); 8] = [
        (3, 5),
        (5, 8),
        (7, 14),
        (9, 19),
        (10, 20),
        (12, 24),
        (14, 29),
        (24, 48),
    ];

    fn m(ch: char, w: u32, h: u32) -> Mask {
        mask(ch, w, h).unwrap_or_else(|| panic!("{ch} at {w}x{h} is drawn"))
    }

    #[test]
    fn braille_dots_stand_apart_in_their_places() {
        for (w, h) in [(7, 14), (8, 17), (10, 20), (16, 34), (21, 44)] {
            // each dot alone is in its own eighth of the cell
            for (bit, (col, row)) in [
                (0, (0, 0)),
                (1, (0, 1)),
                (2, (0, 2)),
                (3, (1, 0)),
                (4, (1, 1)),
                (5, (1, 2)),
                (6, (0, 3)),
                (7, (1, 3)),
            ] {
                let one = m(char::from_u32(0x2800 + (1 << bit)).unwrap(), w, h);
                let inked: Vec<(i32, i32)> = (0..w as i32)
                    .flat_map(|x| (0..h as i32).map(move |y| (x, y)))
                    .filter(|&(x, y)| ink(&one, x, y))
                    .collect();
                let n = inked.len() as i32;
                assert!(n >= 4, "bit {bit} at {w}x{h}: {n}");
                // twice the middle of it
                let x = inked.iter().map(|p| 2 * p.0 + 1).sum::<i32>() / n;
                let y = inked.iter().map(|p| 2 * p.1 + 1).sum::<i32>() / n;
                let at = (x / w as i32, y * 2 / h as i32);
                assert_eq!(at, (col, row), "bit {bit} at {w}x{h}");
            }
            // all eight: lines without ink between them
            let all = m('\u{28FF}', w, h);
            let runs = |empty: Vec<bool>| empty.windows(2).filter(|p| p[0] && !p[1]).count();
            let column = |x: i32| (0..h as i32).all(|y| !ink(&all, x, y));
            let line = |y: i32| (0..w as i32).all(|x| !ink(&all, x, y));
            let columns = runs((-1..w as i32).map(|x| x < 0 || column(x)).collect());
            let lines = runs((-1..h as i32).map(|y| y < 0 || line(y)).collect());
            assert_eq!((columns, lines), (2, 4), "{w}x{h}");
        }
        let none = m('\u{2800}', 10, 20);
        assert!((0..10).all(|x| (0..20).all(|y| !ink(&none, x, y))));
    }

    fn ink(m: &Mask, x: i32, y: i32) -> bool {
        m.at(x, y) > 0
    }

    /// Rows with ink in the leftmost / rightmost column.
    fn left_rows(m: &Mask, h: u32) -> Vec<i32> {
        (0..h as i32).filter(|&y| ink(m, 0, y)).collect()
    }
    fn right_rows(m: &Mask, w: u32, h: u32) -> Vec<i32> {
        (0..h as i32).filter(|&y| ink(m, w as i32 - 1, y)).collect()
    }
    /// Columns with ink in the top / bottom row.
    fn top_cols(m: &Mask, w: u32) -> Vec<i32> {
        (0..w as i32).filter(|&x| ink(m, x, 0)).collect()
    }
    fn bottom_cols(m: &Mask, w: u32, h: u32) -> Vec<i32> {
        (0..w as i32).filter(|&x| ink(m, x, h as i32 - 1)).collect()
    }

    #[test]
    fn other_characters_are_left_to_the_font() {
        assert!(mask('a', 10, 20).is_none());
        assert!(mask('가', 10, 20).is_none());
        assert!(mask('═', 0, 20).is_none_or(|m| m.is_empty()));
    }

    #[test]
    fn a_horizontal_line_runs_edge_to_edge_and_is_centred() {
        for (w, h) in SIZES {
            let line = m('─', w, h);
            let rows = left_rows(&line, h);
            assert!(!rows.is_empty(), "{w}x{h}: has a line");
            assert_eq!(
                rows,
                right_rows(&line, w, h),
                "{w}x{h}: both ends at the same rows"
            );
            for x in 0..w as i32 {
                assert_eq!(
                    (0..h as i32).filter(|&y| ink(&line, x, y)).count(),
                    rows.len(),
                    "{w}x{h}: no gap at column {x}"
                );
            }
            let (first, last) = (rows[0], *rows.last().unwrap());
            assert!(
                (first as i64 - (h as i64 - 1 - last as i64)).abs() <= 1,
                "{w}x{h}: centred (rows {first}..={last})"
            );
        }
    }

    #[test]
    fn a_vertical_line_runs_edge_to_edge_and_is_centred() {
        for (w, h) in SIZES {
            let line = m('│', w, h);
            let cols = top_cols(&line, w);
            assert!(!cols.is_empty(), "{w}x{h}: has a line");
            assert_eq!(cols, bottom_cols(&line, w, h), "{w}x{h}");
            for y in 0..h as i32 {
                assert_eq!(
                    (0..w as i32).filter(|&x| ink(&line, x, y)).count(),
                    cols.len(),
                    "{w}x{h}: no gap at row {y}"
                );
            }
        }
    }

    #[test]
    fn light_corners_and_tees_meet_the_straight_lines() {
        for (w, h) in SIZES {
            let hor = m('─', w, h);
            let ver = m('│', w, h);
            let hrows = left_rows(&hor, h);
            let vcols = top_cols(&ver, w);
            // (char, left, right, up, down)
            for (ch, l, r, u, d) in [
                ('┌', false, true, false, true),
                ('┐', true, false, false, true),
                ('└', false, true, true, false),
                ('┘', true, false, true, false),
                ('├', false, true, true, true),
                ('┤', true, false, true, true),
                ('┬', true, true, false, true),
                ('┴', true, true, true, false),
                ('┼', true, true, true, true),
            ] {
                let c = m(ch, w, h);
                let what = format!("{ch} at {w}x{h}");
                assert_eq!(
                    left_rows(&c, h),
                    if l { hrows.clone() } else { vec![] },
                    "{what} left"
                );
                assert_eq!(
                    right_rows(&c, w, h),
                    if r { hrows.clone() } else { vec![] },
                    "{what} right"
                );
                assert_eq!(
                    top_cols(&c, w),
                    if u { vcols.clone() } else { vec![] },
                    "{what} up"
                );
                assert_eq!(
                    bottom_cols(&c, w, h),
                    if d { vcols.clone() } else { vec![] },
                    "{what} down"
                );
                // the arms meet in the middle: no hole where line and column cross
                if (l || r) && (u || d) {
                    let (cx, cy) = (vcols[0], hrows[0]);
                    assert!(ink(&c, cx, cy), "{what}: joined at the centre");
                }
            }
        }
    }

    #[test]
    fn double_lines_join_the_same_way() {
        for (w, h) in SIZES {
            if w < 5 || h < 7 {
                continue; // a double line needs room for two strokes and a gap
            }
            let hor = m('═', w, h);
            let ver = m('║', w, h);
            let hrows = left_rows(&hor, h);
            let vcols = top_cols(&ver, w);
            assert!(
                hrows.last().unwrap() - hrows[0] + 1 > hrows.len() as i32,
                "{w}x{h}: two strokes with a gap between"
            );
            assert_eq!(hrows, right_rows(&hor, w, h));
            assert_eq!(vcols, bottom_cols(&ver, w, h));
            for (ch, l, r, u, d) in [
                ('╔', false, true, false, true),
                ('╗', true, false, false, true),
                ('╚', false, true, true, false),
                ('╝', true, false, true, false),
                ('╠', false, true, true, true),
                ('╣', true, false, true, true),
                ('╦', true, true, false, true),
                ('╩', true, true, true, false),
                ('╬', true, true, true, true),
            ] {
                let c = m(ch, w, h);
                let what = format!("{ch} at {w}x{h}");
                assert_eq!(
                    left_rows(&c, h),
                    if l { hrows.clone() } else { vec![] },
                    "{what} left"
                );
                assert_eq!(
                    right_rows(&c, w, h),
                    if r { hrows.clone() } else { vec![] },
                    "{what} right"
                );
                assert_eq!(
                    top_cols(&c, w),
                    if u { vcols.clone() } else { vec![] },
                    "{what} up"
                );
                assert_eq!(
                    bottom_cols(&c, w, h),
                    if d { vcols.clone() } else { vec![] },
                    "{what} down"
                );
            }
        }
    }

    #[test]
    fn heavy_lines_are_thicker_and_join_like_light_ones() {
        for (w, h) in SIZES {
            let (light, heavy) = (m('─', w, h), m('━', w, h));
            let (lr, hr) = (left_rows(&light, h), left_rows(&heavy, h));
            assert!(hr.len() > lr.len(), "{w}x{h}: {hr:?} vs {lr:?}");
            assert_eq!(hr, right_rows(&heavy, w, h));
            let corner = m('┏', w, h);
            assert_eq!(right_rows(&corner, w, h), hr, "{w}x{h}: ┏ meets ━");
            assert_eq!(
                bottom_cols(&corner, w, h),
                top_cols(&m('┃', w, h), w),
                "{w}x{h}: ┏ meets ┃"
            );
            assert!(w < 7 || left_rows(&corner, h).is_empty());
            // rounded corners join like square ones
            assert_eq!(m('╭', w, h), m('┌', w, h));
        }
    }

    #[test]
    fn a_double_line_has_a_gap_between_its_strokes() {
        let (w, h) = (10, 20);
        let hor = m('═', w, h);
        let rows = left_rows(&hor, h);
        assert_eq!(rows.len(), 2, "two one-pixel strokes");
        assert!(rows[1] - rows[0] >= 2, "with a gap: {rows:?}");
    }

    #[test]
    fn full_block_covers_everything() {
        for (w, h) in SIZES {
            let b = m('█', w, h);
            assert_eq!((b.x, b.y, b.w, b.h), (0, 0, w, h));
            assert!(b.cov.iter().all(|&c| c == 255), "{w}x{h}");
        }
    }

    #[test]
    fn halves_tile_the_cell_exactly() {
        for (w, h) in SIZES {
            for (a, b) in [('▀', '▄'), ('▌', '▐')] {
                let (ma, mb) = (m(a, w, h), m(b, w, h));
                for y in 0..h as i32 {
                    for x in 0..w as i32 {
                        let sum = u32::from(ma.at(x, y)) + u32::from(mb.at(x, y));
                        assert_eq!(sum, 255, "{a}{b} at {w}x{h} ({x},{y}): no gap, no overlap");
                    }
                }
            }
        }
    }

    #[test]
    fn eighth_blocks_grow_from_the_edge() {
        let (w, h) = (10, 24);
        for n in 1..=7u32 {
            let low = m(char::from_u32(0x2580 + n).unwrap(), w, h);
            let rows = (0..h as i32).filter(|&y| ink(&low, 0, y)).count() as u32;
            assert_eq!(rows, (h * n + 4) / 8, "lower {n}/8");
            assert!(ink(&low, 0, h as i32 - 1), "anchored at the bottom");
            let left = m(char::from_u32(0x2590 - n).unwrap(), w, h);
            let cols = (0..w as i32).filter(|&x| ink(&left, x, 0)).count() as u32;
            assert_eq!(cols, (w * n + 4) / 8, "left {n}/8");
            assert!(ink(&left, 0, 0), "anchored at the left");
        }
    }

    #[test]
    fn shades_are_uniform_and_increasing() {
        let v = |ch| {
            let s = m(ch, 6, 12);
            assert!(s.cov.iter().all(|&c| c == s.cov[0]), "{ch} is uniform");
            s.cov[0]
        };
        let (a, b, c) = (v('░'), v('▒'), v('▓'));
        assert!(0 < a && a < b && b < c && c < 255, "{a} {b} {c}");
    }

    #[test]
    fn quadrants_tile_the_cell() {
        for (w, h) in SIZES {
            let ul = m('▘', w, h);
            let ur = m('▝', w, h);
            let ll = m('▖', w, h);
            let lr = m('▗', w, h);
            for y in 0..h as i32 {
                for x in 0..w as i32 {
                    let sum: u32 = [&ul, &ur, &ll, &lr]
                        .iter()
                        .map(|q| u32::from(q.at(x, y)))
                        .sum();
                    assert_eq!(sum, 255, "{w}x{h} ({x},{y})");
                }
            }
            // three-quarter blocks are the full block minus one quadrant
            let missing_ur = m('▙', w, h);
            for y in 0..h as i32 {
                for x in 0..w as i32 {
                    assert_eq!(
                        missing_ur.at(x, y),
                        255 - ur.at(x, y),
                        "▙ {w}x{h} ({x},{y})"
                    );
                }
            }
        }
    }
}
