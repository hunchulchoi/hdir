use super::*;
use crate::i18n::Lang;
use crate::preview::{Preview, preview_path};
use crate::ui::{PreviewBody, PreviewView, draw_preview};
use image::{ImageEncoder, Rgba, RgbaImage};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use std::fs;
use std::path::Path;
use std::sync::Arc;

const RED: [u8; 4] = [255, 0, 0, 255];
const GREEN: [u8; 4] = [0, 255, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];
const WHITE: [u8; 4] = [255, 255, 255, 255];
const CLEAR: [u8; 4] = [9, 9, 9, 0];

fn image(w: u32, h: u32, pixel: impl Fn(u32, u32) -> [u8; 4]) -> RgbaImage {
    RgbaImage::from_fn(w, h, |x, y| Rgba(pixel(x, y)))
}

fn encoded(img: &RgbaImage, format: image::ImageFormat) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    let img = image::DynamicImage::ImageRgba8(img.clone());
    match format {
        image::ImageFormat::Jpeg => image::DynamicImage::ImageRgb8(img.to_rgb8())
            .write_to(&mut out, format)
            .unwrap(),
        _ => img.write_to(&mut out, format).unwrap(),
    }
    out.into_inner()
}

/// A file that must not be read.
struct Never;
impl std::io::Read for Never {
    fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
        panic!("read")
    }
}

/// `read` with pictures wanted, and waited for to the end.
fn asked<R>(read: impl FnOnce() -> R) -> R {
    asked_if(true, &Arc::default(), read)
}

fn png(w: u32, h: u32) -> Vec<u8> {
    encoded(&image(w, h, |_, _| RED), image::ImageFormat::Png)
}

fn chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut crc = flate2::Crc::new();
    crc.update(kind);
    crc.update(data);
    let mut out = (data.len() as u32).to_be_bytes().to_vec();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    out.extend_from_slice(&crc.sum().to_be_bytes());
    out
}

/// A PNG whose header claims `w` × `h` and whose picture data is rubbish:
/// decoding it can only fail.
fn claiming(w: u32, h: u32) -> Vec<u8> {
    let mut head = w.to_be_bytes().to_vec();
    head.extend_from_slice(&h.to_be_bytes());
    head.extend_from_slice(&[8, 6, 0, 0, 0]);
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    out.extend(chunk(b"IHDR", &head));
    out.extend(chunk(b"IDAT", b"rubbish"));
    out.extend(chunk(b"IEND", b""));
    out
}

/// A temp file with `bytes`, read as a preview worker reads it.
fn shown(name: &str, bytes: &[u8]) -> Preview {
    let d = tempfile::tempdir().unwrap();
    let f = d.path().join(name);
    fs::write(&f, bytes).unwrap();
    asked(|| preview_path(&f))
}

fn picture(p: Preview) -> Arc<Picture> {
    match p {
        Preview::Picture(p) => p,
        other => panic!("not a picture: {other:?}"),
    }
}

fn said(p: Preview) -> String {
    match p {
        Preview::Info(s) => s,
        other => panic!("not a note: {other:?}"),
    }
}

fn pixel(p: &Picture, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * p.thumb_width + x) * 4) as usize;
    p.rgba[i..i + 4].try_into().unwrap()
}

#[test]
fn each_format_is_known_by_its_bytes_under_a_wrong_name() {
    use image::ImageFormat as F;
    for (format, want) in [
        (F::Png, Format::Png),
        (F::Jpeg, Format::Jpeg),
        (F::Gif, Format::Gif),
        (F::WebP, Format::Webp),
        (F::Bmp, Format::Bmp),
    ] {
        let bytes = encoded(&image(4, 2, |_, _| RED), format);
        assert_eq!(sniff(&bytes), Some(want));
        // (Windows has no `"` in a name)
        let name = if cfg!(windows) {
            "그림 it's q.txt"
        } else {
            "그림 it's \"q\".txt"
        };
        let p = picture(shown(name, &bytes));
        assert_eq!((p.format, p.width, p.height), (want, 4, 2), "{format:?}");
        assert_eq!(p.size, bytes.len() as u64);
        let [r, g, b, a] = pixel(&p, 0, 0);
        assert!(r > 240 && g < 20 && b < 20 && a == 255, "{format:?}");
    }
}

#[test]
fn text_that_starts_like_a_picture_stays_text() {
    for text in [
        "plain\n",
        "BMW sales report for the year, and more\n",
        "RIFF is a container format, see below\n",
    ] {
        assert!(
            matches!(shown("a.png", text.as_bytes()), Preview::Text { .. }),
            "{text}"
        );
        assert_eq!(sniff(text.as_bytes()), None, "{text}");
    }
}

#[test]
fn without_being_asked_a_picture_is_the_binary_line_of_today() {
    let d = tempfile::tempdir().unwrap();
    let f = d.path().join("a.png");
    fs::write(&f, png(2, 2)).unwrap();
    assert!(matches!(preview_path(&f), Preview::Binary { .. }));
    assert!(matches!(asked(|| preview_path(&f)), Preview::Picture(_)));
    // and the asking is over
    assert!(matches!(preview_path(&f), Preview::Binary { .. }));
    assert!(matches!(
        crate::preview::preview_path_with(&f, crate::preview::Limits::VIEWER),
        Preview::Binary { .. }
    ));
}

#[test]
fn a_broken_picture_gets_the_note() {
    let whole = encoded(
        &image(64, 64, |x, y| [(x * 4) as u8, (y * 4) as u8, 7, 255]),
        image::ImageFormat::Png,
    );
    let mut flipped = whole.clone();
    flipped[whole.len() / 2] ^= 0xFF;
    for bytes in [&whole[..whole.len() / 2], &flipped[..]] {
        let s = said(shown("a.png", bytes));
        assert!(s.contains("읽을 수 없는 그림") && s.contains("PNG"), "{s}");
    }
    crate::i18n::set_lang(Lang::En);
    let s = said(shown("a.png", &whole[..40]));
    crate::i18n::set_lang(Lang::Ko);
    assert!(s.contains("the picture cannot be read"), "{s}");
}

#[test]
fn a_header_over_the_caps_is_refused_before_decoding() {
    // decoding the rubbish would say "unreadable": "too big" is the header
    let small = Caps {
        max_pixels: 100,
        ..Caps::DEFAULT
    };
    let bytes = claiming(20, 20);
    assert_eq!(
        decode(&bytes, Format::Png, 1, &small, &AtomicBool::new(false)),
        Err(Refused::TooBig)
    );
    assert_eq!(
        decode(
            &bytes,
            Format::Png,
            1,
            &Caps::DEFAULT,
            &AtomicBool::new(false)
        ),
        Err(Refused::Unreadable)
    );
    for caps in [
        Caps {
            max_side: 19,
            ..Caps::DEFAULT
        },
        Caps {
            max_alloc: 1000,
            ..Caps::DEFAULT
        },
    ] {
        assert_eq!(
            decode(&bytes, Format::Png, 1, &caps, &AtomicBool::new(false)),
            Err(Refused::TooBig)
        );
    }
}

#[test]
fn the_default_caps_refuse_huge_claims() {
    let c = Caps::DEFAULT;
    assert!(!c.admits(60000, 60000, 60000 * 60000 * 4));
    assert!(!c.admits(32769, 1, 32769 * 4));
    assert!(!c.admits(8193, 8192, 8193 * 8192 * 3));
    assert!(!c.admits(8192, 8192, 8192 * 8192 * 8));
    assert!(c.admits(8192, 8192, 8192 * 8192 * 4));
    assert!(c.admits(1920, 1080, 1920 * 1080 * 4));
}

#[test]
fn a_gif_frame_far_bigger_than_its_canvas_is_refused() {
    // a 2×2 canvas, two colours, one frame of 1000×1000
    let mut gif = b"GIF89a".to_vec();
    gif.extend_from_slice(&[2, 0, 2, 0, 0x80, 0, 0, 0, 0, 0, 255, 255, 255]);
    gif.extend_from_slice(&[0x2C, 0, 0, 0, 0, 0xE8, 3, 0xE8, 3, 0]);
    gif.extend_from_slice(&[2, 2, 0x4C, 0x01, 0, 0x3B]);
    let caps = Caps {
        max_alloc: 100_000,
        ..Caps::DEFAULT
    };
    assert_eq!(
        decode(&gif, Format::Gif, 1, &caps, &AtomicBool::new(false)),
        Err(Refused::TooBig)
    );
}

#[test]
fn a_file_over_the_limit_is_refused() {
    let d = tempfile::tempdir().unwrap();
    let f = d.path().join("a.png");
    fs::write(&f, png(2, 2)).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&f)
        .unwrap()
        .set_len(MAX_FILE + 1)
        .unwrap();
    let s = said(asked(|| preview_path(&f)));
    assert!(s.contains("그림이 너무 커서 보여 주지 않음"), "{s}");
}

#[test]
fn the_rest_of_a_file_over_the_limit_is_not_read() {
    let p = load(
        png(2, 2),
        Never,
        Format::Png,
        MAX_FILE + 1,
        &Caps::DEFAULT,
        &AtomicBool::new(false),
    );
    assert!(said(p).contains("너무 커서"));
}

#[test]
fn a_file_that_grew_past_the_limit_is_refused() {
    let bytes = png(8, 8);
    let caps = Caps {
        max_file: 20,
        ..Caps::DEFAULT
    };
    let p = load(
        bytes[..8].to_vec(),
        &bytes[8..],
        Format::Png,
        8,
        &caps,
        &AtomicBool::new(false),
    );
    assert!(said(p).contains("너무 커서"));
}

#[test]
fn a_big_picture_is_shrunk_to_the_thumbnail() {
    let p = picture(shown("a.png", &png(1600, 400)));
    assert_eq!((p.width, p.height), (1600, 400));
    assert_eq!((p.thumb_width, p.thumb_height), (640, 160));
    assert_eq!(p.rgba.len(), 640 * 160 * 4);
    assert_eq!(pixel(&p, 639, 159), RED);
}

#[test]
fn shrinking_weighs_the_colour_by_the_alpha() {
    // one opaque red pixel among three clear ones of another colour
    let img = image(
        1280,
        2,
        |x, y| {
            if x % 2 == 0 && y == 0 { RED } else { CLEAR }
        },
    );
    let p = picture(shown("a.png", &encoded(&img, image::ImageFormat::Png)));
    assert_eq!((p.thumb_width, p.thumb_height), (640, 1));
    assert_eq!(pixel(&p, 0, 0), [255, 0, 0, 64]);
}

/// A JPEG with an EXIF block that says the orientation.
fn turned(img: &RgbaImage, orientation: u8) -> Vec<u8> {
    let mut jpeg = Vec::new();
    let rgb = image::DynamicImage::ImageRgba8(img.clone()).to_rgb8();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 100)
        .write_image(
            &rgb,
            rgb.width(),
            rgb.height(),
            image::ExtendedColorType::Rgb8,
        )
        .unwrap();
    let mut exif = b"Exif\0\0II*\0\x08\0\0\0\x01\0".to_vec();
    // tag 0x0112, SHORT, one value
    exif.extend_from_slice(&[0x12, 0x01, 3, 0, 1, 0, 0, 0, orientation, 0, 0, 0]);
    exif.extend_from_slice(&[0, 0, 0, 0]);
    let mut out = vec![0xFF, 0xD8, 0xFF, 0xE1];
    out.extend_from_slice(&((exif.len() + 2) as u16).to_be_bytes());
    out.extend(exif);
    out.extend_from_slice(&jpeg[2..]);
    out
}

#[test]
fn the_orientation_of_a_photo_is_applied() {
    // red in the top left corner of a wide picture
    let img = image(32, 16, |x, y| if x < 8 && y < 8 { RED } else { WHITE });
    let p = picture(shown("a.jpg", &turned(&img, 6)));
    assert_eq!((p.width, p.height), (16, 32));
    assert_eq!((p.thumb_width, p.thumb_height), (16, 32));
    let red = |x, y| {
        let [r, g, ..] = pixel(&p, x, y);
        r > 200 && g < 60
    };
    // turned right: the top left corner is at the top right
    assert!(red(12, 3), "{:?}", pixel(&p, 12, 3));
    assert!(!red(3, 3) && !red(12, 28));
}

#[test]
fn the_line_says_format_size_and_bytes() {
    let p = Picture {
        format: Format::Png,
        width: 1920,
        height: 1080,
        size: 1_258_291,
        thumb_width: 1,
        thumb_height: 1,
        rgba: RED.to_vec(),
    };
    for lang in [Lang::Ko, Lang::En] {
        crate::i18n::set_lang(lang);
        assert_eq!(p.line(), "PNG · 1920×1080 · 1.2M");
    }
    crate::i18n::set_lang(Lang::Ko);
}

fn placed(width: u32, height: u32, left: u16, top: u16) -> Fit {
    Fit {
        width,
        height,
        left,
        top,
    }
}

#[test]
fn a_picture_fits_the_cells_and_is_centred() {
    // 40 × 10 cells are 40 × 20 pixels
    assert_eq!(fit(400, 100, 40, 10), placed(40, 10, 0, 2));
    assert_eq!(fit(100, 400, 40, 10), placed(5, 20, 17, 0));
    // not enlarged
    assert_eq!(fit(4, 4, 40, 10), placed(4, 4, 18, 4));
    assert_eq!(fit(1, 1, 40, 10), placed(1, 1, 19, 4));
    // never nothing
    assert_eq!(fit(1, 100_000, 40, 10), placed(1, 20, 19, 0));
    assert_eq!(fit(100_000, 1, 40, 10), placed(40, 1, 0, 4));
    assert_eq!(fit(u32::MAX, u32::MAX, 40, 10), placed(20, 20, 10, 0));
}

fn small(width: u32, height: u32, pixels: &[[u8; 4]]) -> Picture {
    Picture {
        format: Format::Png,
        width,
        height,
        size: 10,
        thumb_width: width,
        thumb_height: height,
        rgba: pixels.concat(),
    }
}

/// `(symbol, fg, bg)` of the cells of one drawn line.
fn drawn(line: &ratatui::text::Line) -> Vec<(String, Option<Color>, Option<Color>)> {
    line.spans
        .iter()
        .flat_map(|s| {
            s.content
                .chars()
                .map(move |c| (c.to_string(), s.style.fg, s.style.bg))
        })
        .collect()
}

#[test]
fn two_pixels_make_one_cell() {
    let p = small(2, 2, &[RED, GREEN, BLUE, WHITE]);
    let lines = cells(&p, 2, 1, true, Color::Black);
    assert_eq!(lines.len(), 1);
    assert_eq!(
        drawn(&lines[0]),
        [
            (
                "▀".to_string(),
                Some(Color::Rgb(255, 0, 0)),
                Some(Color::Rgb(0, 0, 255))
            ),
            (
                "▀".to_string(),
                Some(Color::Rgb(0, 255, 0)),
                Some(Color::Rgb(255, 255, 255))
            ),
        ]
    );
    let lines = cells(&p, 2, 1, false, Color::Indexed(17));
    assert_eq!(drawn(&lines[0])[0].1, Some(Color::Indexed(196)));
    assert_eq!(drawn(&lines[0])[0].2, Some(Color::Indexed(21)));
}

#[test]
fn what_is_transparent_has_no_colour_of_its_own() {
    let p = small(3, 2, &[CLEAR, RED, CLEAR, CLEAR, CLEAR, BLUE]);
    let lines = cells(&p, 3, 1, true, Color::Black);
    let got = drawn(&lines[0]);
    assert_eq!(got[0], (" ".to_string(), None, None));
    assert_eq!(
        got[1],
        (
            "▀".to_string(),
            Some(Color::Rgb(255, 0, 0)),
            Some(Color::Black)
        )
    );
    assert_eq!(
        got[2],
        (
            "▄".to_string(),
            Some(Color::Rgb(0, 0, 255)),
            Some(Color::Black)
        )
    );
}

#[test]
fn an_odd_height_leaves_the_last_lower_half_clear_and_centring_pads() {
    let p = small(1, 3, &[RED, RED, RED]);
    let lines = cells(&p, 5, 4, true, Color::Black);
    // one row above, two of the picture
    assert_eq!(lines.len(), 3);
    assert!(drawn(&lines[0]).is_empty());
    let last = drawn(&lines[2]);
    assert_eq!(
        last[..2],
        [(" ".to_string(), None, None), (" ".to_string(), None, None)]
    );
    assert_eq!(last[2].0, "▀");
    assert_eq!(last[2].2, Some(Color::Black));
}

#[test]
fn a_thin_line_does_not_vanish_when_shrunk() {
    let p = small(4, 2, &[WHITE, RED, WHITE, WHITE, WHITE, RED, WHITE, WHITE]);
    let lines = cells(&p, 2, 1, true, Color::Black);
    assert_eq!(drawn(&lines[0])[0].1, Some(Color::Rgb(255, 128, 128)));
}

#[test]
fn a_panicking_decoder_gives_the_note_and_the_next_one_goes_on() {
    let wanted = AtomicBool::new(false);
    let said: Result<(), Refused> = one_at_a_time(&wanted, || {
        assert!(crate::term::panic_is_expected(), "kept out of the report");
        panic!("decoder")
    });
    assert_eq!(said, Err(Refused::Unreadable));
    assert_eq!(one_at_a_time(&wanted, || Ok(1)), Ok(1));
    assert!(!crate::term::panic_is_expected());
}

// ---- in the preview area ----

fn preview_buffer(p: &Preview, w: u16, h: u16, truecolor: bool) -> Buffer {
    let theme = crate::theme::builtin("mdir").unwrap();
    let theme = if truecolor { theme } else { theme.to_256() };
    let pv = PreviewView {
        title: "a.png".into(),
        body: PreviewBody::Ready(p),
        truecolor,
    };
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| draw_preview(f, f.area(), Some(&pv), &theme))
        .unwrap();
    t.backend().buffer().clone()
}

fn rows(buf: &Buffer) -> Vec<String> {
    (0..buf.area.height)
        .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect())
        .collect()
}

fn red_square() -> Preview {
    Preview::Picture(Arc::new(small(4, 4, &[RED; 16])))
}

#[test]
fn the_preview_area_shows_the_line_and_the_picture_below() {
    let buf = preview_buffer(&red_square(), 14, 7, true);
    let r = rows(&buf);
    assert!(r[1].contains("PNG · 4×4"), "{r:?}");
    // 12 × 4 cells for the picture: 4 × 2, centred
    assert_eq!(r[2], "│            │");
    assert_eq!(r[3], "│    ▀▀▀▀    │");
    assert_eq!(r[4], "│    ▀▀▀▀    │");
    assert_eq!(r[5], "│            │");
    assert_eq!(buf[(5, 3)].fg, Color::Rgb(255, 0, 0));
    assert_eq!(buf[(5, 3)].bg, Color::Rgb(255, 0, 0));
}

#[test]
fn a_narrow_or_low_area_shows_the_line_only() {
    for (w, h) in [(9, 9), (20, 4)] {
        let r = rows(&preview_buffer(&red_square(), w, h, true));
        assert!(r[1].contains("PNG"), "{r:?}");
        assert!(!r.concat().contains('▀'), "{w}x{h}: {r:?}");
    }
    for (w, h) in [(10, 9), (20, 5)] {
        let r = rows(&preview_buffer(&red_square(), w, h, true));
        assert!(r.concat().contains('▀'), "{w}x{h}: {r:?}");
    }
    for (w, h) in [(1, 1), (2, 2), (3, 3)] {
        preview_buffer(&red_square(), w, h, true);
    }
}

#[test]
fn without_truecolor_no_rgb_reaches_the_screen() {
    let p = Preview::Picture(Arc::new(small(2, 2, &[RED, CLEAR, BLUE, WHITE])));
    let buf = preview_buffer(&p, 20, 8, false);
    assert!(rows(&buf).concat().contains('▀'));
    for cell in buf.content() {
        assert!(
            !matches!(cell.fg, Color::Rgb(..)) && !matches!(cell.bg, Color::Rgb(..)),
            "{cell:?}"
        );
    }
}

#[test]
fn a_picture_as_text_is_its_line() {
    let p = red_square();
    let line = "PNG · 4×4 · 10B".to_string();
    assert_eq!(p.clone().into_plain(), Preview::Info(line.clone()));
    assert_eq!(
        crate::preview::mask_env_preview_if(true, p.clone()),
        Preview::Info(line.clone())
    );
    assert_eq!(crate::preview::mask_env_preview_if(false, p.clone()), p);
    assert_eq!(
        crate::preview::mask_env_preview(Path::new("/x/.env.png"), p, true),
        Preview::Info(line)
    );
}

/// Run by hand in a release build: `cargo test --release draw_time -- --ignored --nocapture`.
#[test]
#[ignore]
fn draw_time() {
    let mut p = small(1, 1, &[RED]);
    (p.width, p.height, p.thumb_width, p.thumb_height) = (640, 480, 640, 480);
    p.rgba = (0..640 * 480 * 4).map(|i| (i % 251) as u8).collect();
    for truecolor in [true, false] {
        let began = std::time::Instant::now();
        for _ in 0..1000 {
            std::hint::black_box(cells(
                std::hint::black_box(&p),
                100,
                40,
                truecolor,
                Color::Black,
            ));
        }
        eprintln!(
            "truecolor {truecolor}: {:?} per draw",
            began.elapsed() / 1000
        );
    }
}

#[test]
fn a_picture_is_not_decoded_into_the_last_of_the_free_memory() {
    // 100×100: 40 000 bytes of pixels, up to 60 000 next to them, the file
    let mut bytes = png(100, 100);
    bytes.resize(1_000, 0);
    let with = |free: fn() -> Option<u64>| {
        let caps = Caps {
            free,
            ..Caps::DEFAULT
        };
        load(
            bytes.clone(),
            std::io::empty(),
            Format::Png,
            1,
            &caps,
            &AtomicBool::new(false),
        )
    };
    let short = with(|| Some(201_999));
    let Preview::Error(e) = &short else {
        panic!("{short:?}");
    };
    assert!(e.contains("메모리") && e.contains("PNG"), "{e}");
    assert!(matches!(with(|| Some(202_000)), Preview::Picture(_)));
    assert!(matches!(with(|| None), Preview::Picture(_)));
}

#[test]
fn free_memory_is_asked_for_on_linux_only() {
    assert_eq!(free_memory().is_some(), cfg!(target_os = "linux"));
    assert!(free_memory().is_none_or(|b| b > 0));
}

#[test]
fn a_container_leaves_its_limit_less_what_its_programs_hold() {
    assert_eq!(left(900, None), 900);
    assert_eq!(left(900, Some((500, 100))), 400);
    assert_eq!(left(300, Some((500, 100))), 300);
    assert_eq!(left(900, Some((500, 600))), 0);
}

#[test]
fn a_picture_nobody_waits_for_leaves_the_line() {
    let bytes = png(4, 4);
    let gone = AtomicBool::new(false);
    let decode = |dropped: &AtomicBool| decode(&bytes, Format::Png, 1, &Caps::DEFAULT, dropped);
    std::thread::scope(|s| {
        let held = hold();
        let (tell, told) = std::sync::mpsc::channel();
        let (decode, gone) = (&decode, &gone);
        s.spawn(move || tell.send(decode(gone)));
        gone.store(true, std::sync::atomic::Ordering::SeqCst);
        // the answer comes while the place is still taken
        let got = told.recv_timeout(std::time::Duration::from_secs(20));
        drop(held);
        assert_eq!(got, Ok(Err(Refused::Dropped)));
    });
    assert!(decode(&AtomicBool::new(false)).is_ok());
}

#[test]
fn one_already_in_the_line_leaves_it() {
    let held = hold();
    let gone = AtomicBool::new(false);
    let mut waited = 0;
    let got = in_line_with(&gone, || {
        waited += 1;
        assert_eq!(waited, 1, "still in the line");
        gone.store(true, std::sync::atomic::Ordering::SeqCst);
    });
    assert!(matches!(got, Err(Refused::Dropped)));
    assert_eq!(waited, 1);
    drop(held);
}

/// Nobody waits any more once the first piece of the rest has been read.
struct Gone<'a>(&'a AtomicBool);
impl std::io::Read for Gone<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        assert!(
            !self.0.swap(true, std::sync::atomic::Ordering::SeqCst),
            "read on"
        );
        buf[0] = 0;
        Ok(1)
    }
}

#[test]
fn a_file_dropped_while_it_is_read_is_not_read_on() {
    let gone = AtomicBool::new(false);
    let p = load(
        png(2, 2),
        Gone(&gone),
        Format::Png,
        1_000,
        &Caps::DEFAULT,
        &gone,
    );
    assert_eq!(
        p,
        Preview::Error(note(Format::Png, 1_000, Refused::Dropped))
    );
}

#[test]
fn a_file_nobody_waits_for_is_not_read_on() {
    let gone = AtomicBool::new(true);
    let p = load(png(2, 2), Never, Format::Png, 100, &Caps::DEFAULT, &gone);
    assert!(matches!(p, Preview::Error(_)), "{p:?}");
}

#[test]
fn a_file_that_went_to_the_cloud_is_not_read_as_a_picture() {
    let t = tempfile::tempdir().unwrap();
    let f = t.path().join("a.png");
    fs::write(&f, png(4, 4)).unwrap();
    let p = asked(|| crate::preview::preview_unbidden(&f, &|_| true));
    assert_eq!(p, Preview::Info(crate::cloud::not_downloaded_note(false)));
}
