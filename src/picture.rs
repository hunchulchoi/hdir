//! Picture files in the preview, drawn with half blocks (HDIR-183).

use std::cell::{Cell, RefCell};
use std::io::{Cursor, Read};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError, Weak};
use std::time::Duration;

use image::codecs::jpeg::JpegEncoder;
use image::metadata::Orientation;
use image::{DynamicImage, GenericImageView, ImageDecoder, ImageReader, RgbaImage};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

use crate::clipboard::base64;
use crate::i18n::t;
use crate::picture_term::Protocol;
use crate::preview::Preview;
use crate::theme::to_256;
use crate::ui::human_size;

/// A bigger file is not read.
pub const MAX_FILE: u64 = 64 * 1024 * 1024;
/// The longer side of the picture that is kept.
pub const THUMB: u32 = 640;
/// The same for `hdir-gui`, which lays it over its own pixels.
pub const WINDOW_THUMB: u32 = 1280;

/// What a picture may cost before it is refused.
#[derive(Debug, Clone, Copy)]
pub struct Caps {
    pub max_file: u64,
    pub max_side: u32,
    pub max_pixels: u64,
    pub max_alloc: u64,
    /// Bytes of memory that are free, where running out of them ends programs.
    pub free: fn() -> Option<u64>,
}

impl Caps {
    pub const DEFAULT: Caps = Caps {
        max_file: MAX_FILE,
        max_side: 32768,
        max_pixels: 64 * 1024 * 1024,
        max_alloc: 256 * 1024 * 1024,
        free: free_memory,
    };

    /// Whether a header that claims `width` × `height`, decoded into `bytes`,
    /// may be decoded.
    pub fn admits(&self, width: u32, height: u32, bytes: u64) -> bool {
        width <= self.max_side
            && height <= self.max_side
            && u64::from(width) * u64::from(height) <= self.max_pixels
            && bytes <= self.max_alloc
    }
}

/// Free memory on Linux, the container's own limit counted in: there a program
/// that asks for more than there is gets killed. Elsewhere the system pages.
#[cfg(target_os = "linux")]
pub(crate) fn free_memory() -> Option<u64> {
    let mut sys = sysinfo::System::new().ok()?;
    sys.refresh_memory();
    let group = sys.cgroup_limits().map(|c| (c.total_memory, c.rss));
    Some(left(sys.available_memory(), group))
}

/// What is left of `available`, in a container of (its limit, what its programs
/// hold). The file cache of a container is not counted as taken, as it is not
/// in `available`: it goes when memory is asked for.
#[cfg(any(target_os = "linux", test))]
fn left(available: u64, group: Option<(u64, u64)>) -> u64 {
    group.map_or(available, |(limit, held)| {
        available.min(limit.saturating_sub(held))
    })
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn free_memory() -> Option<u64> {
    None
}

/// The formats shown, known by their first bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Png,
    Jpeg,
    Gif,
    Webp,
    Bmp,
}

impl Format {
    pub fn name(self) -> &'static str {
        match self {
            Format::Png => "PNG",
            Format::Jpeg => "JPEG",
            Format::Gif => "GIF",
            Format::Webp => "WebP",
            Format::Bmp => "BMP",
        }
    }

    fn codec(self) -> image::ImageFormat {
        match self {
            Format::Png => image::ImageFormat::Png,
            Format::Jpeg => image::ImageFormat::Jpeg,
            Format::Gif => image::ImageFormat::Gif,
            Format::Webp => image::ImageFormat::WebP,
            Format::Bmp => image::ImageFormat::Bmp,
        }
    }
}

/// The format of a file that starts with `head`, when it is one that is shown.
pub fn sniff(head: &[u8]) -> Option<Format> {
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(Format::Png)
    } else if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(Format::Jpeg)
    } else if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        Some(Format::Gif)
    } else if head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WEBP") {
        Some(Format::Webp)
    } else if is_bmp(head) {
        Some(Format::Bmp)
    } else {
        None
    }
}

/// "BM" alone is how text may start too: the reserved bytes are zero and the
/// header that follows has one of the known lengths.
fn is_bmp(head: &[u8]) -> bool {
    head.starts_with(b"BM")
        && head.get(6..10) == Some(&[0; 4])
        && head
            .get(14..18)
            .and_then(|b| b.try_into().ok())
            .is_some_and(|b| matches!(u32::from_le_bytes(b), 12 | 40 | 52 | 56 | 108 | 124))
}

/// The longer side of a picture sent as pixels.
pub const PIXELS_SIDE: u32 = 1280;
/// A bigger PNG is made smaller.
pub const PNG_MAX: usize = 500 * 1024;
/// iTerm2 takes one sequence below this; Kitty's commands together stay below
/// it too, so that the one write on the UI thread is bounded.
pub const SEQUENCE_MAX: usize = 1024 * 1024;

/// A picture file ready to be sent to a terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pixels {
    pub protocol: Protocol,
    /// Bytes of the PNG or JPEG.
    pub bytes: usize,
    pub base64: String,
}

/// What a picture is made ready for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wish {
    /// A terminal that shows pixels: the file to send it.
    pub protocol: Option<Protocol>,
    /// The longer side of the raster that is kept.
    pub side: u32,
    /// The sequence that places the picture stays below this many bytes.
    pub budget: usize,
}

impl From<Option<Protocol>> for Wish {
    fn from(protocol: Option<Protocol>) -> Wish {
        Wish {
            protocol,
            side: THUMB,
            budget: SEQUENCE_MAX,
        }
    }
}

thread_local! {
    static SENDING: Cell<Wish> = const {
        Cell::new(Wish {
            protocol: None,
            side: THUMB,
            budget: SEQUENCE_MAX,
        })
    };
}

/// Run `read` with its pictures made ready as `wish` says.
pub fn sending<R>(wish: impl Into<Wish>, read: impl FnOnce() -> R) -> R {
    struct Back(Wish);
    impl Drop for Back {
        fn drop(&mut self) {
            SENDING.set(self.0);
        }
    }
    let _back = Back(SENDING.replace(wish.into()));
    read()
}

/// The size of a cell from what the terminal says of itself (columns × rows
/// on `width` × `height` pixels); 1:2 when it says nothing, or something no
/// font is shaped like.
pub fn cell_size(columns: u16, rows: u16, width: u16, height: u16) -> (u32, u32) {
    // a cell is width / columns wide and height / rows high: both times
    // columns × rows, to stay whole
    let wide = u32::from(width) * u32::from(rows);
    let high = u32::from(height) * u32::from(columns);
    let shaped = wide > 0 && high / 4 <= wide && wide <= high;
    if shaped { (wide, high) } else { (1, 2) }
}

/// The sizes tried, longest side first.
const SIDES: [u32; 4] = [PIXELS_SIDE, 960, 640, 480];
/// One more where the budget is smaller than usual (ssh): as PNG a photo
/// rarely fits it at 480.
const SMALL_SIDE: u32 = 320;

/// The bytes that place a file of `len` bytes, at most.
fn sequence_len(protocol: Protocol, len: usize) -> usize {
    let base64 = len.div_ceil(3) * 4;
    // (the commands around it: less than 200 bytes, and for Kitty 16 more
    // around each 4096)
    let chunks = match protocol {
        Protocol::Kitty => base64.div_ceil(4096) * 16,
        Protocol::Iterm => 0,
    };
    base64 + chunks + 200
}

/// The picture of `from` pixels, given by `get`, as a file for `protocol`
/// that is placed in fewer than `budget` bytes. A PNG up to [`PNG_MAX`];
/// heavier, iTerm2 gets a JPEG and Kitty, which takes PNG only, a smaller
/// one, as large as fits. `None` when none does, or once `gone` says that
/// nobody waits for it.
///
/// `get` is read through once, down to [`PIXELS_SIDE`]; every smaller size is
/// made from that.
fn pixels_of(
    protocol: Protocol,
    from: (u32, u32),
    orientation: Orientation,
    budget: usize,
    gone: impl Fn() -> bool,
    get: impl Fn(u32, u32) -> [u8; 4],
) -> Option<Pixels> {
    if gone() {
        return None;
    }
    let sized = |from: (u32, u32), side: u32, get: &dyn Fn(u32, u32) -> [u8; 4]| {
        let longer = from.0.max(from.1);
        let side = side.min(longer);
        let to = (scaled(from.0, side, longer), scaled(from.1, side, longer));
        RgbaImage::from_raw(to.0, to.1, shrink(from, to, get)).map(DynamicImage::ImageRgba8)
    };
    let mut base = sized(from, PIXELS_SIDE, &get)?;
    base.apply_orientation(orientation);
    let base = base.into_rgba8();
    let longer = base.width().max(base.height());
    let fits = |len: usize| sequence_len(protocol, len) < budget;
    let ready = |bytes: Vec<u8>| Pixels {
        protocol,
        bytes: bytes.len(),
        base64: base64(&bytes),
    };
    let smallest = (budget < SEQUENCE_MAX).then_some(SMALL_SIDE);
    // a size that is no smaller than the picture gives the same file again
    let smaller_sides = SIDES[1..].iter().copied().chain(smallest);
    let sides: Vec<u32> = std::iter::once(SIDES[0])
        .chain(smaller_sides.filter(|&side| side < longer))
        .collect();
    for (i, &side) in sides.iter().enumerate() {
        if gone() {
            return None;
        }
        let smaller;
        let img = if side >= longer {
            &base
        } else {
            let read = |x, y| base.get_pixel(x, y).0;
            smaller = sized(base.dimensions(), side, &read)?.into_rgba8();
            &smaller
        };
        // as it is, when that is light; for Kitty there is no other way
        if i == 0 || protocol == Protocol::Kitty {
            let bytes = png(img)?;
            // a heavy first one gives way to a smaller one, where there is
            // one to make, and to the JPEG
            let last_png = protocol == Protocol::Kitty && sides.len() == 1;
            if (i > 0 || last_png || bytes.len() <= PNG_MAX) && fits(bytes.len()) {
                return Some(ready(bytes));
            }
        }
        if protocol == Protocol::Iterm {
            let bytes = jpeg(img)?;
            if fits(bytes.len()) {
                return Some(ready(bytes));
            }
        }
    }
    None
}

#[cfg(test)]
thread_local! {
    /// Test seam: how many files were encoded on this thread.
    static ENCODED: Cell<usize> = const { Cell::new(0) };
}

fn png(img: &RgbaImage) -> Option<Vec<u8>> {
    #[cfg(test)]
    ENCODED.set(ENCODED.get() + 1);
    let opaque = img.pixels().all(|p| p.0[3] == u8::MAX);
    let mut out = Cursor::new(Vec::new());
    let written = if opaque {
        let rgb = image::RgbImage::from_fn(img.width(), img.height(), |x, y| {
            let [r, g, b, _] = img.get_pixel(x, y).0;
            image::Rgb([r, g, b])
        });
        rgb.write_to(&mut out, image::ImageFormat::Png)
    } else {
        img.write_to(&mut out, image::ImageFormat::Png)
    };
    written.ok().map(|()| out.into_inner())
}

/// JPEG has no transparency: what is clear lies on white.
fn jpeg(rgba: &RgbaImage) -> Option<Vec<u8>> {
    #[cfg(test)]
    ENCODED.set(ENCODED.get() + 1);
    let flat = image::RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let [r, g, b, a] = rgba.get_pixel(x, y).0;
        let on_white = |c: u8| {
            let (c, a) = (u32::from(c), u32::from(a));
            ((c * a + 255 * (255 - a) + 127) / 255) as u8
        };
        image::Rgb([on_white(r), on_white(g), on_white(b)])
    });
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, 85)
        .encode_image(&flat)
        .ok()
        .map(|()| out)
}

/// A decoded picture, shrunk: what is kept and drawn from.
#[derive(Clone, PartialEq, Eq)]
pub struct Picture {
    pub format: Format,
    /// The picture's own size, as it is shown (after the orientation).
    pub width: u32,
    pub height: u32,
    /// Bytes of the file.
    pub size: u64,
    pub thumb_width: u32,
    pub thumb_height: u32,
    /// RGBA8, row by row, `thumb_width` × `thumb_height`.
    pub rgba: Vec<u8>,
    /// For a terminal that shows pixels, when the preview asked.
    pub pixels: Option<Pixels>,
}

impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Picture({:?} {}x{}, {} bytes, thumbnail {}x{})",
            self.format, self.width, self.height, self.size, self.thumb_width, self.thumb_height
        )
    }
}

impl Picture {
    /// The text line of the picture: `PNG · 1920×1080 · 1.2M`.
    pub fn line(&self) -> String {
        format!(
            "{} · {}×{} · {}",
            self.format.name(),
            self.width,
            self.height,
            human_size(self.size)
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    TooBig,
    Unreadable,
    /// Not now: too little memory is free.
    NoRoom,
    /// Nobody waits for it any more: the cursor went on.
    Dropped,
}

/// What the preview says of a picture that is not shown. The reason goes
/// first: a narrow view cuts the end.
pub fn note(format: Format, size: u64, why: Refused) -> String {
    let why = match why {
        Refused::TooBig => t(
            "그림이 너무 커서 보여 주지 않음",
            "the picture is too big to show",
        ),
        Refused::Unreadable => t("읽을 수 없는 그림", "the picture cannot be read"),
        Refused::NoRoom => t(
            "남은 메모리가 적어 그림을 보여 주지 않음",
            "too little free memory to show the picture",
        ),
        // (its answer is not looked at)
        Refused::Dropped => t("그만둠", "stopped"),
    };
    format!("{why} · {} · {}", format.name(), human_size(size))
}

static ONE: Mutex<()> = Mutex::new(());
/// How often one in the line looks whether it is still wanted.
const LOOK: Duration = Duration::from_millis(5);
/// The most read of a file between two such looks.
const PIECE: usize = 1024 * 1024;

/// Wait for the decoders' place, leaving the line once `dropped`.
fn in_line(dropped: &AtomicBool) -> Result<MutexGuard<'static, ()>, Refused> {
    in_line_with(dropped, || std::thread::sleep(LOOK))
}

/// [`in_line`], with `wait` run each time the place is found taken.
fn in_line_with(
    dropped: &AtomicBool,
    mut wait: impl FnMut(),
) -> Result<MutexGuard<'static, ()>, Refused> {
    loop {
        if dropped.load(Ordering::SeqCst) {
            return Err(Refused::Dropped);
        }
        match ONE.try_lock() {
            Ok(one) => return Ok(one),
            Err(TryLockError::Poisoned(e)) => return Ok(e.into_inner()),
            Err(TryLockError::WouldBlock) => wait(),
        }
    }
}

/// A reader that stops once nobody waits for what it reads.
struct WhileWanted<'a, R> {
    inner: R,
    dropped: &'a AtomicBool,
}

impl<R: Read> Read for WhileWanted<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.dropped.load(Ordering::SeqCst) {
            // (not `Interrupted`: that one is asked again)
            return Err(std::io::Error::other("dropped"));
        }
        let n = buf.len().min(PIECE);
        self.inner.read(&mut buf[..n])
    }
}

/// Take the decoders' place: no picture is decoded while it is held.
#[cfg(test)]
pub(crate) fn hold() -> std::sync::MutexGuard<'static, ()> {
    ONE.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Run one decoding: one at a time in the whole program, so that pictures do
/// not take their memory together. A panic of a decoder is its own: nothing is
/// printed or recorded, and the next one goes on. One that is `dropped` while
/// it waits for its turn does not run.
fn one_at_a_time<T>(
    dropped: &AtomicBool,
    decoding: impl FnOnce() -> Result<T, Refused>,
) -> Result<T, Refused> {
    let _one = in_line(dropped)?;
    catch_unwind(AssertUnwindSafe(|| crate::term::quiet_panic(decoding)))
        .unwrap_or(Err(Refused::Unreadable))
}

/// Decode the file in `bytes` (blocking: run it on a worker). One that is
/// `dropped` while others are decoded leaves the line.
pub fn decode(
    bytes: &[u8],
    format: Format,
    size: u64,
    caps: &Caps,
    dropped: &AtomicBool,
) -> Result<Picture, Refused> {
    one_at_a_time(dropped, || decode_now(bytes, format, size, caps, dropped))
}

fn refused(e: image::ImageError) -> Refused {
    match e {
        image::ImageError::Limits(_) => Refused::TooBig,
        _ => Refused::Unreadable,
    }
}

fn decode_now(
    bytes: &[u8],
    format: Format,
    size: u64,
    caps: &Caps,
    dropped: &AtomicBool,
) -> Result<Picture, Refused> {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(caps.max_side);
    limits.max_image_height = Some(caps.max_side);
    limits.max_alloc = Some(caps.max_alloc);
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format.codec());
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(refused)?;
    let (w, h) = decoder.dimensions();
    if !caps.admits(w, h, decoder.total_bytes()) {
        return Err(Refused::TooBig);
    }
    // next to its pixels a decoder may keep a second canvas (GIF, WebP) or the
    // coefficients of a progressive JPEG, six bytes a pixel, and there is the
    // file itself; half of what is free is left alone
    let mut need = decoder.total_bytes() + u64::from(w) * u64::from(h) * 6 + bytes.len() as u64;
    let Wish {
        protocol,
        side,
        budget,
    } = SENDING.get();
    if side > THUMB {
        // the bigger raster that is kept, and its turned copy
        need += u64::from(side) * u64::from(side) * 8;
    }
    if protocol.is_some() {
        // the copy that is sent: its pixels, flattened and encoded
        need += u64::from(PIXELS_SIDE) * u64::from(PIXELS_SIDE) * 16;
    }
    if (caps.free)().is_some_and(|free| need > free / 2) {
        return Err(Refused::NoRoom);
    }
    // a broken EXIF block does not take the picture with it
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let full = DynamicImage::from_decoder(decoder).map_err(refused)?;
    let longer = w.max(h);
    let (tw, th) = if longer <= side {
        (w, h)
    } else {
        let of = |length: u32| scaled(length, side, longer);
        (of(w), of(h))
    };
    // read pixel by pixel: no second copy of the whole picture
    let rgba = shrink((w, h), (tw, th), |x, y| full.get_pixel(x, y).0);
    let pixels = protocol.and_then(|p| {
        let gone = || dropped.load(Ordering::SeqCst);
        pixels_of(p, (w, h), orientation, budget, gone, |x, y| {
            full.get_pixel(x, y).0
        })
    });
    drop(full);
    // not a picture without its pixels: that one would be kept
    if protocol.is_some() && dropped.load(Ordering::SeqCst) {
        return Err(Refused::Dropped);
    }
    let mut thumb = RgbaImage::from_raw(tw, th, rgba)
        .map(DynamicImage::ImageRgba8)
        .ok_or(Refused::Unreadable)?;
    thumb.apply_orientation(orientation);
    let turned = matches!(
        orientation,
        Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH
    );
    let (width, height) = if turned { (h, w) } else { (w, h) };
    Ok(Picture {
        format,
        width,
        height,
        size,
        thumb_width: thumb.width(),
        thumb_height: thumb.height(),
        rgba: thumb.into_rgba8().into_raw(),
        pixels,
    })
}

/// `side` × `to` / `of`, rounded, and never nothing.
pub(crate) fn scaled(side: u32, to: u32, of: u32) -> u32 {
    let of = u64::from(of.max(1));
    ((u64::from(side) * u64::from(to) + of / 2) / of).max(1) as u32
}

/// `from` pixels as `to` pixels: each is the average of those it covers, the
/// colours weighted by their alpha, so that thin lines do not vanish.
pub(crate) fn shrink(
    from: (u32, u32),
    to: (u32, u32),
    get: impl Fn(u32, u32) -> [u8; 4],
) -> Vec<u8> {
    let span = |i: u32, from: u32, to: u32| {
        let at = |i: u64| (i * u64::from(from) / u64::from(to)) as u32;
        let start = at(u64::from(i));
        start..at(u64::from(i) + 1).max(start + 1)
    };
    let mut out = Vec::with_capacity(to.0 as usize * to.1 as usize * 4);
    for y in 0..to.1 {
        let ys = span(y, from.1, to.1);
        for x in 0..to.0 {
            let xs = span(x, from.0, to.0);
            let (mut colour, mut alpha, mut n) = ([0u64; 3], 0u64, 0u64);
            for sy in ys.clone() {
                for sx in xs.clone() {
                    let p = get(sx, sy);
                    let a = u64::from(p[3]);
                    for (sum, c) in colour.iter_mut().zip(p) {
                        *sum += u64::from(c) * a;
                    }
                    alpha += a;
                    n += 1;
                }
            }
            for sum in colour {
                out.push((sum + alpha / 2).checked_div(alpha).unwrap_or(0) as u8);
            }
            out.push(((alpha + n / 2) / n) as u8);
        }
    }
    out
}

/// The preview of a picture file: `head` is what was read of it, `rest` the
/// same handle, which goes on from there.
pub fn load(
    head: Vec<u8>,
    rest: impl Read,
    format: Format,
    size: u64,
    caps: &Caps,
    dropped: &AtomicBool,
) -> Preview {
    let too_big = || Preview::Info(note(format, size, Refused::TooBig));
    if size > caps.max_file {
        return too_big();
    }
    if dropped.load(Ordering::SeqCst) {
        return Preview::Error(note(format, size, Refused::Dropped));
    }
    let mut bytes = head;
    // one more than allowed tells a file that grew
    let room = (caps.max_file + 1).saturating_sub(bytes.len() as u64);
    // (as long as the file, not the double that growing would end with; one
    // byte more lets the reader see the end)
    let more = (size + 1).saturating_sub(bytes.len() as u64).min(room);
    bytes.reserve_exact(more as usize);
    let rest = WhileWanted {
        inner: rest,
        dropped,
    };
    if let Err(e) = rest.take(room).read_to_end(&mut bytes) {
        return Preview::Error(if dropped.load(Ordering::SeqCst) {
            note(format, size, Refused::Dropped)
        } else {
            e.to_string()
        });
    }
    if bytes.len() as u64 > caps.max_file {
        return too_big();
    }
    match decode(&bytes, format, size, caps, dropped) {
        Ok(p) => Preview::Picture(Arc::new(p)),
        // an error is not kept: the next look may do better
        Err(why @ (Refused::NoRoom | Refused::Dropped)) => Preview::Error(note(format, size, why)),
        Err(why) => Preview::Info(note(format, size, why)),
    }
}

thread_local! {
    static ASKED: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
}

/// Whether the read on this thread wants pictures (see [`asked_if`]), and the
/// flag that is set once nobody waits for the answer.
pub fn wanted() -> Option<Arc<AtomicBool>> {
    ASKED.with(|a| a.borrow().clone())
}

/// Run `read` with picture files shown as pictures when `on`, as `read` alone
/// when not. Only the preview workers ask: every other read of a file stays as
/// it is.
pub fn asked_if<R>(on: bool, dropped: &Arc<AtomicBool>, read: impl FnOnce() -> R) -> R {
    struct Back(Option<Arc<AtomicBool>>);
    impl Drop for Back {
        fn drop(&mut self) {
            ASKED.with(|a| a.replace(self.0.take()));
        }
    }
    let _back = Back(ASKED.with(|a| a.replace(on.then(|| Arc::clone(dropped)))));
    read()
}

/// Where a picture goes in `columns` × `rows` cells, in pixels (one cell is one
/// pixel wide and two high).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fit {
    pub width: u32,
    pub height: u32,
    /// Cells left of and above the picture, to centre it.
    pub left: u16,
    pub top: u16,
}

pub fn fit(width: u32, height: u32, columns: u16, rows: u16) -> Fit {
    let (bw, bh) = (u32::from(columns), u32::from(rows) * 2);
    let (w, h) = (width.max(1), height.max(1));
    let (dw, dh) = if bw == 0 || bh == 0 {
        (0, 0)
    } else if w <= bw && h <= bh {
        (w, h)
    } else if u64::from(w) * u64::from(bh) >= u64::from(h) * u64::from(bw) {
        (bw, scaled(h, bw, w))
    } else {
        (scaled(w, bh, h), bh)
    };
    Fit {
        width: dw,
        height: dh,
        left: ((bw - dw) / 2) as u16,
        top: ((u32::from(rows) - dh.div_ceil(2)) / 2) as u16,
    }
}

/// [`fit`] on a screen whose cells are `cell` wide and high.
pub fn fit_in(width: u32, height: u32, columns: u16, rows: u16, cell: (u32, u32)) -> Fit {
    // a half block is `cell.0` wide and `cell.1 / 2` high: the height in such
    // pixels
    let height = scaled(height.max(1), cell.0.saturating_mul(2), cell.1);
    fit(width, height, columns, rows)
}

/// The rows of cells that show `picture` in `columns` × `rows` cells. A cell
/// that is wholly transparent has no colour; half of one shows `background`.
pub fn cells(
    picture: &Picture,
    columns: u16,
    rows: u16,
    truecolor: bool,
    background: Color,
) -> Vec<Line<'static>> {
    let place = fit_in(picture.width, picture.height, columns, rows, (1, 2));
    cells_at(picture, place, truecolor, background)
}

#[cfg(test)]
thread_local! {
    /// Test seam: how many times half blocks were worked out on this thread.
    static WORKED_OUT: Cell<usize> = const { Cell::new(0) };
}

/// Half blocks already worked out, and what they were made of. (The `Weak`
/// keeps the address from being given to another picture.)
struct Worked {
    picture: Weak<Picture>,
    place: Fit,
    truecolor: bool,
    background: Color,
    lines: Vec<Line<'static>>,
}

thread_local! {
    static WORKED: RefCell<Vec<Worked>> = const { RefCell::new(Vec::new()) };
}

/// How many of them are kept.
const KEPT: usize = 2;

/// [`cells_at`], worked out once while nothing about it changes: a frame is
/// drawn far more often than its picture changes.
pub fn cells_cached(
    picture: &Arc<Picture>,
    place: Fit,
    truecolor: bool,
    background: Color,
) -> Vec<Line<'static>> {
    let now = Arc::as_ptr(picture);
    WORKED.with_borrow_mut(|kept| {
        let had = kept.iter().find(|w| {
            std::ptr::eq(w.picture.as_ptr(), now)
                && w.place == place
                && w.truecolor == truecolor
                && w.background == background
        });
        if let Some(had) = had {
            return had.lines.clone();
        }
        let lines = cells_at(picture, place, truecolor, background);
        kept.truncate(KEPT - 1);
        kept.insert(
            0,
            Worked {
                picture: Arc::downgrade(picture),
                place,
                truecolor,
                background,
                lines: lines.clone(),
            },
        );
        lines
    })
}

/// [`cells`] at a place already worked out ([`fit_in`]).
pub fn cells_at(
    picture: &Picture,
    place: Fit,
    truecolor: bool,
    background: Color,
) -> Vec<Line<'static>> {
    #[cfg(test)]
    WORKED_OUT.set(WORKED_OUT.get() + 1);
    let from = (picture.thumb_width, picture.thumb_height);
    let whole = from.0 as usize * from.1 as usize * 4;
    if place.width == 0 || whole == 0 || picture.rgba.len() < whole {
        return Vec::new();
    }
    let pixels = shrink(from, (place.width, place.height), |x, y| {
        let i = (y as usize * from.0 as usize + x as usize) * 4;
        picture.rgba[i..i + 4].try_into().unwrap_or_default()
    });
    let depth = |c: Color| if truecolor { c } else { to_256(c) };
    let background = depth(background);
    // half clear or more: no colour
    let colour = |x: u32, y: u32| {
        let i = (y as usize * place.width as usize + x as usize) * 4;
        pixels
            .get(i..i + 4)
            .filter(|p| p[3] >= 128)
            .map(|p| depth(Color::Rgb(p[0], p[1], p[2])))
    };
    let mut lines = vec![Line::default(); usize::from(place.top)];
    for row in 0..place.height.div_ceil(2) {
        let mut spans = vec![Span::raw(" ".repeat(usize::from(place.left)))];
        for x in 0..place.width {
            let half = |fg| Style::default().fg(fg).bg(background);
            let (symbol, style) = match (colour(x, row * 2), colour(x, row * 2 + 1)) {
                (Some(up), Some(down)) => ("▀", Style::default().fg(up).bg(down)),
                (Some(up), None) => ("▀", half(up)),
                (None, Some(down)) => ("▄", half(down)),
                (None, None) => (" ", Style::default()),
            };
            spans.push(Span::styled(symbol, style));
        }
        lines.push(Line::from(spans));
    }
    lines
}

#[cfg(test)]
#[path = "picture_tests.rs"]
mod tests;
