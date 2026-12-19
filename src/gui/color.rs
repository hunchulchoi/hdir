//! Cell colors as 0RGB pixels (`0x00RRGGBB`, what softbuffer wants).

use ratatui::style::Color;

use super::palette::dos_palette;

pub const BLACK: u32 = 0;

/// The color of text and background when a cell says `Reset`.
pub const DEFAULT_FG: u32 = 0xAA_AA_AA;
pub const DEFAULT_BG: u32 = BLACK;

/// Pixel for a ratatui color. `Reset` is the default gray text on black.
pub fn resolve(color: Color, is_fg: bool) -> u32 {
    let pack = |[r, g, b]: [u8; 3]| u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b);
    let named = |i: usize| pack(dos_palette()[i]);
    match color {
        Color::Reset if is_fg => DEFAULT_FG,
        Color::Reset => DEFAULT_BG,
        Color::Black => named(0),
        Color::Red => named(1),
        Color::Green => named(2),
        Color::Yellow => named(3),
        Color::Blue => named(4),
        Color::Magenta => named(5),
        Color::Cyan => named(6),
        Color::Gray => named(7),
        Color::DarkGray => named(8),
        Color::LightRed => named(9),
        Color::LightGreen => named(10),
        Color::LightYellow => named(11),
        Color::LightBlue => named(12),
        Color::LightMagenta => named(13),
        Color::LightCyan => named(14),
        Color::White => named(15),
        Color::Rgb(r, g, b) => pack([r, g, b]),
        Color::Indexed(i @ 0..=15) => named(usize::from(i)),
        Color::Indexed(i @ 16..=231) => {
            // the xterm 6x6x6 cube: 0, then 95 + 40 per step
            let level = |n: u8| if n == 0 { 0 } else { 55 + 40 * n };
            let n = i - 16;
            pack([level(n / 36), level(n / 6 % 6), level(n % 6)])
        }
        Color::Indexed(i) => {
            let v = 8 + 10 * (i - 232);
            pack([v, v, v])
        }
    }
}

/// `fg` over `bg` with `cov` out of 255 covered.
#[inline]
pub fn blend(fg: u32, bg: u32, cov: u8) -> u32 {
    let c = u32::from(cov);
    let mix = |shift: u32| {
        let (f, b) = ((fg >> shift) & 0xFF, (bg >> shift) & 0xFF);
        ((f * c + b * (255 - c) + 127) / 255) << shift
    };
    mix(16) | mix(8) | mix(0)
}

/// Dim text: two thirds fg, one third bg.
pub fn dim(fg: u32, bg: u32) -> u32 {
    let mix = |shift: u32| {
        let (f, b) = ((fg >> shift) & 0xFF, (bg >> shift) & 0xFF);
        ((f * 2 + b) / 3) << shift
    };
    mix(16) | mix(8) | mix(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_is_gray_on_black() {
        assert_eq!(resolve(Color::Reset, true), 0xAAAAAA);
        assert_eq!(resolve(Color::Reset, false), 0x000000);
    }

    #[test]
    fn named_colors_are_the_dos_palette() {
        assert_eq!(resolve(Color::Blue, false), 0x0000AA);
        assert_eq!(resolve(Color::Yellow, true), 0xAA5500);
        assert_eq!(resolve(Color::LightYellow, true), 0xFFFF55);
        assert_eq!(resolve(Color::White, true), 0xFFFFFF);
        assert_eq!(resolve(Color::DarkGray, true), 0x555555);
        assert_eq!(resolve(Color::Gray, true), 0xAAAAAA);
        assert_eq!(resolve(Color::Cyan, true), 0x00AAAA);
    }

    #[test]
    fn indexed_colors_follow_the_xterm_table() {
        assert_eq!(
            resolve(Color::Indexed(1), true),
            0xAA0000,
            "0-15 are the palette"
        );
        assert_eq!(resolve(Color::Indexed(15), true), 0xFFFFFF);
        assert_eq!(resolve(Color::Indexed(16), true), 0x000000, "cube origin");
        assert_eq!(resolve(Color::Indexed(21), true), 0x0000FF, "cube blue");
        assert_eq!(resolve(Color::Indexed(196), true), 0xFF0000, "cube red");
        assert_eq!(resolve(Color::Indexed(67), true), 0x5F87AF);
        assert_eq!(resolve(Color::Indexed(231), true), 0xFFFFFF, "cube end");
        assert_eq!(resolve(Color::Indexed(232), true), 0x080808, "gray ramp");
        assert_eq!(resolve(Color::Indexed(255), true), 0xEEEEEE);
    }

    #[test]
    fn rgb_is_taken_as_it_is() {
        assert_eq!(resolve(Color::Rgb(0x12, 0x34, 0x56), true), 0x123456);
    }

    #[test]
    fn blending_is_exact_at_the_ends_and_mixes_in_between() {
        assert_eq!(blend(0xFFFFFF, 0x0000AA, 0), 0x0000AA);
        assert_eq!(blend(0xFFFFFF, 0x0000AA, 255), 0xFFFFFF);
        assert_eq!(blend(0xFF0000, 0x000000, 128), 0x800000);
        let mid = blend(0xFFFFFF, 0x000000, 100);
        assert_eq!(mid, 0x646464);
    }

    #[test]
    fn dim_moves_a_third_of_the_way_to_the_background() {
        assert_eq!(dim(0xFFFFFF, 0x000000), 0xAAAAAA);
        assert_eq!(dim(0x303030, 0x303030), 0x303030);
    }
}
