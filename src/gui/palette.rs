//! The 16 named colors as DOS (VGA) shows them. A terminal has its own idea of
//! what "blue" is; the GUI draws the classic palette so themes look like Mdir.

/// RGB for `Black, Red, Green, Yellow, Blue, Magenta, Cyan, Gray, DarkGray,
/// LightRed, LightGreen, LightYellow, LightBlue, LightMagenta, LightCyan,
/// White`, the order of ratatui's named colors.
pub fn dos_palette() -> [[u8; 3]; 16] {
    [
        [0x00, 0x00, 0x00],
        [0xAA, 0x00, 0x00],
        [0x00, 0xAA, 0x00],
        [0xAA, 0x55, 0x00],
        [0x00, 0x00, 0xAA],
        [0xAA, 0x00, 0xAA],
        [0x00, 0xAA, 0xAA],
        [0xAA, 0xAA, 0xAA],
        [0x55, 0x55, 0x55],
        [0xFF, 0x55, 0x55],
        [0x55, 0xFF, 0x55],
        [0xFF, 0xFF, 0x55],
        [0x55, 0x55, 0xFF],
        [0xFF, 0x55, 0xFF],
        [0x55, 0xFF, 0xFF],
        [0xFF, 0xFF, 0xFF],
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_vga_colors_in_ratatui_order() {
        let p = dos_palette();
        assert_eq!(p[0], [0x00, 0x00, 0x00], "black");
        assert_eq!(p[1], [0xAA, 0x00, 0x00], "red");
        assert_eq!(p[2], [0x00, 0xAA, 0x00], "green");
        assert_eq!(p[3], [0xAA, 0x55, 0x00], "yellow is brown on VGA");
        assert_eq!(p[4], [0x00, 0x00, 0xAA], "blue");
        assert_eq!(p[5], [0xAA, 0x00, 0xAA], "magenta");
        assert_eq!(p[6], [0x00, 0xAA, 0xAA], "cyan");
        assert_eq!(p[7], [0xAA, 0xAA, 0xAA], "gray");
        assert_eq!(p[8], [0x55, 0x55, 0x55], "dark gray");
        assert_eq!(p[9], [0xFF, 0x55, 0x55], "light red");
        assert_eq!(p[10], [0x55, 0xFF, 0x55], "light green");
        assert_eq!(p[11], [0xFF, 0xFF, 0x55], "light yellow");
        assert_eq!(p[12], [0x55, 0x55, 0xFF], "light blue");
        assert_eq!(p[13], [0xFF, 0x55, 0xFF], "light magenta");
        assert_eq!(p[14], [0x55, 0xFF, 0xFF], "light cyan");
        assert_eq!(p[15], [0xFF, 0xFF, 0xFF], "white");
    }
}
