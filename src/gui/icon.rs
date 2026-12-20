//! Decode the embedded multi-resolution ICO into top-down RGBA pixels for the
//! native window icon. Pure code with no external image crate so the default
//! test gate exercises it directly.

/// Decoded top-down RGBA bitmap ready for `winit::window::Icon::from_rgba`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaIcon {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Embedded multi-resolution app icon (`16/32/48/64` DIB + `256` PNG).
/// Excluded from the default TUI-only release build to keep `hdir` small.
#[cfg(any(feature = "gui", test))]
const APP_ICON_ICO: &[u8] = include_bytes!("../../assets/hdir.ico");

/// Decode the embedded `hdir` icon at the entry closest to `preferred_size`.
#[cfg(any(feature = "gui", test))]
pub fn app_icon(preferred_size: u32) -> Option<RgbaIcon> {
    decode_ico_rgba(APP_ICON_ICO, preferred_size)
}

/// Parse a Windows `.ico` buffer and decode the 32-bit uncompressed DIB entry
/// whose width is closest to `preferred_size` into top-down RGBA bytes.
pub fn decode_ico_rgba(bytes: &[u8], preferred_size: u32) -> Option<RgbaIcon> {
    if bytes.len() < 6 {
        return None;
    }
    let reserved = u16::from_le_bytes([bytes[0], bytes[1]]);
    let ico_type = u16::from_le_bytes([bytes[2], bytes[3]]);
    let count = usize::from(u16::from_le_bytes([bytes[4], bytes[5]]));
    if reserved != 0 || ico_type != 1 || count == 0 {
        return None;
    }

    let dir_end = 6usize.checked_add(count.checked_mul(16)?)?;
    if bytes.len() < dir_end {
        return None;
    }

    // Collect valid 32-bit uncompressed BMP/DIB entries (skip PNG entries).
    let mut best: Option<(u32, &[u8])> = None;
    for i in 0..count {
        let entry = &bytes[6 + i * 16..6 + (i + 1) * 16];
        let size = u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]) as usize;
        let offset = u32::from_le_bytes([entry[12], entry[13], entry[14], entry[15]]) as usize;
        let end = offset.checked_add(size)?;
        let payload = bytes.get(offset..end)?;

        let Some((w, _h)) = dib_32bpp_dimensions(payload) else {
            continue;
        };

        let is_better = match best {
            None => true,
            Some((cur_w, _)) => prefer_width(w, cur_w, preferred_size),
        };
        if is_better {
            best = Some((w, payload));
        }
    }

    let (_, payload) = best?;
    decode_dib_32bpp(payload)
}

/// Prefer the smallest width `>= preferred_size`; if none are large enough,
/// prefer the largest available width.
fn prefer_width(candidate: u32, current: u32, preferred: u32) -> bool {
    match (candidate >= preferred, current >= preferred) {
        (true, false) => true,
        (false, true) => false,
        (true, true) => candidate < current,
        (false, false) => candidate > current,
    }
}

/// Validate a 32-bit uncompressed `BITMAPINFOHEADER` inside an ICO entry and
/// return `(width, height)`. PNG-encoded entries fail the `biSize` check.
fn dib_32bpp_dimensions(payload: &[u8]) -> Option<(u32, u32)> {
    if payload.len() < 40 {
        return None;
    }
    let bi_size = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]) as usize;
    if bi_size < 40 || bi_size > payload.len() {
        return None;
    }
    let raw_w = i32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
    let raw_h = i32::from_le_bytes([payload[8], payload[9], payload[10], payload[11]]);
    let bit_count = u16::from_le_bytes([payload[14], payload[15]]);
    let compression = u32::from_le_bytes([payload[16], payload[17], payload[18], payload[19]]);
    if raw_w <= 0 || raw_h <= 0 || raw_h % 2 != 0 || bit_count != 32 || compression != 0 {
        return None;
    }
    let width = raw_w as u32;
    let height = (raw_h / 2) as u32;
    let pixel_bytes = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    if payload.len() < bi_size.checked_add(pixel_bytes)? {
        return None;
    }
    Some((width, height))
}

fn decode_dib_32bpp(payload: &[u8]) -> Option<RgbaIcon> {
    let (width, height) = dib_32bpp_dimensions(payload)?;
    let bi_size = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]) as usize;
    let row_bytes = (width as usize).checked_mul(4)?;
    let pixel_bytes = row_bytes.checked_mul(height as usize)?;
    let bgra = payload.get(bi_size..bi_size.checked_add(pixel_bytes)?)?;

    let mut rgba = Vec::with_capacity(pixel_bytes);
    for y in (0..height as usize).rev() {
        let row = &bgra[y * row_bytes..(y + 1) * row_bytes];
        for px in row.as_chunks::<4>().0 {
            rgba.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
        }
    }
    Some(RgbaIcon {
        width,
        height,
        rgba,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a minimal valid `.ico` containing the given `(size, payload)` entries.
    fn build_test_ico(entries: &[(u32, Vec<u8>)]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&0u16.to_le_bytes()); // reserved
        out.extend_from_slice(&1u16.to_le_bytes()); // type = ICO
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());

        let mut offset = 6u32 + 16u32 * (entries.len() as u32);
        for (size, data) in entries {
            let dim = if *size >= 256 { 0u8 } else { *size as u8 };
            out.push(dim);
            out.push(dim);
            out.push(0); // color count
            out.push(0); // reserved
            out.extend_from_slice(&1u16.to_le_bytes()); // planes
            out.extend_from_slice(&32u16.to_le_bytes()); // bpp
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&offset.to_le_bytes());
            offset += data.len() as u32;
        }
        for (_, data) in entries {
            out.extend_from_slice(data);
        }
        out
    }

    /// Build a 32-bit BI_RGB DIB payload from top-down RGBA pixels.
    fn build_dib_from_rgba(size: u32, top_down_rgba: &[[u8; 4]]) -> Vec<u8> {
        assert_eq!(top_down_rgba.len(), (size * size) as usize);
        let and_stride = size.div_ceil(32) * 4;
        let and_size = and_stride * size;
        let xor_size = size * size * 4;

        let mut dib = Vec::with_capacity(40 + (xor_size + and_size) as usize);
        dib.extend_from_slice(&40u32.to_le_bytes()); // biSize
        dib.extend_from_slice(&(size as i32).to_le_bytes()); // biWidth
        dib.extend_from_slice(&((size * 2) as i32).to_le_bytes()); // biHeight (XOR+AND)
        dib.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
        dib.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
        dib.extend_from_slice(&0u32.to_le_bytes()); // biCompression = BI_RGB
        dib.extend_from_slice(&(xor_size + and_size).to_le_bytes());
        dib.extend_from_slice(&0i32.to_le_bytes());
        dib.extend_from_slice(&0i32.to_le_bytes());
        dib.extend_from_slice(&0u32.to_le_bytes());
        dib.extend_from_slice(&0u32.to_le_bytes());

        // Bottom-up BGRA
        for y in (0..size).rev() {
            for x in 0..size {
                let [r, g, b, a] = top_down_rgba[(y * size + x) as usize];
                dib.extend_from_slice(&[b, g, r, a]);
            }
        }
        dib.resize(dib.len() + and_size as usize, 0);
        dib
    }

    #[test]
    fn embedded_app_icon_decodes_32_and_64() {
        for size in [32u32, 64u32] {
            let icon = app_icon(size).expect("embedded hdir.ico should decode");
            assert_eq!(icon.width, size);
            assert_eq!(icon.height, size);
            assert_eq!(icon.rgba.len(), (size * size * 4) as usize);
            // Squircle corner is transparent, center is opaque
            assert_eq!(icon.rgba[3], 0, "top-left corner should be transparent");
            let center = (((size / 2) * size + (size / 2)) * 4) as usize;
            assert_eq!(icon.rgba[center + 3], 255, "center pixel should be opaque");
        }
    }

    #[test]
    fn decode_ico_flips_rows_and_swaps_bgra_to_rgba() {
        let pixels = [
            [10, 20, 30, 255],  // top-left
            [40, 50, 60, 128],  // top-right
            [70, 80, 90, 64],   // bottom-left
            [100, 110, 120, 0], // bottom-right
        ];
        let ico = build_test_ico(&[(2, build_dib_from_rgba(2, &pixels))]);
        let decoded = decode_ico_rgba(&ico, 32).expect("valid 2x2 ICO");
        assert_eq!(decoded.width, 2);
        assert_eq!(decoded.height, 2);
        let expected: Vec<u8> = pixels.into_iter().flatten().collect();
        assert_eq!(decoded.rgba, expected);
    }

    #[test]
    fn decode_ico_picks_closest_dib_and_skips_png() {
        let p16 = vec![[1, 2, 3, 255]; 16 * 16];
        let p32 = vec![[4, 5, 6, 255]; 32 * 32];
        let fake_png = b"\x89PNG\r\n\x1a\nfake-png-payload".to_vec();
        let ico = build_test_ico(&[
            (16, build_dib_from_rgba(16, &p16)),
            (32, build_dib_from_rgba(32, &p32)),
            (256, fake_png),
        ]);

        assert_eq!(decode_ico_rgba(&ico, 16).unwrap().width, 16);
        assert_eq!(decode_ico_rgba(&ico, 24).unwrap().width, 32);
        assert_eq!(decode_ico_rgba(&ico, 64).unwrap().width, 32);
    }

    #[test]
    fn decode_ico_rejects_invalid_and_truncated_inputs() {
        assert!(decode_ico_rgba(&[], 32).is_none());
        assert!(decode_ico_rgba(&[0, 0, 2, 0, 1, 0], 32).is_none()); // type=CUR, not ICO
        assert!(decode_ico_rgba(&[0, 0, 1, 0, 0, 0], 32).is_none()); // 0 entries
        assert!(decode_ico_rgba(&[0, 0, 1, 0, 1, 0, 16, 16], 32).is_none()); // truncated dir

        // Entry pointing past EOF
        let mut bad = build_test_ico(&[(2, vec![0u8; 4])]);
        bad.truncate(22);
        assert!(decode_ico_rgba(&bad, 32).is_none());
    }
}
