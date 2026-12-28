//! A real picture over the half blocks of a window (HDIR-183).

use std::sync::Arc;

use ratatui::Terminal;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};

use super::super::fakefont::FakeFont;
use super::super::grid::CellSize;
use super::*;
use crate::picture::{Format, Picture};
use crate::picture_layer::Shown;

const CELL: CellSize = CellSize { w: 10, h: 20 };
const BG: Color = Color::Rgb(1, 2, 3);
const UNDER: u32 = 0x010203;
const AREA: Rect = Rect {
    x: 1,
    y: 1,
    width: 4,
    height: 2,
};

fn picture(width: u32, height: u32, rgba: Vec<u8>) -> Arc<Picture> {
    Arc::new(Picture {
        format: Format::Png,
        width,
        height,
        size: 9,
        thumb_width: width,
        thumb_height: height,
        rgba,
        pixels: None,
    })
}

fn red(width: u32, height: u32) -> Arc<Picture> {
    picture(
        width,
        height,
        [255, 0, 0, 255].repeat((width * height) as usize),
    )
}

fn terminal() -> Terminal<Raster> {
    let mut raster = Raster::new(Box::new(FakeFont::new(CELL.w, CELL.h)), CELL);
    raster.resize(8 * CELL.w, 4 * CELL.h);
    Terminal::new(raster).unwrap()
}

/// Text in every row, and `picture` over [`AREA`] when there is one; `block`
/// is the letter of the cells under it.
fn draw(t: &mut Terminal<Raster>, picture: Option<&Arc<Picture>>, block: &str) {
    draw_screen(t, |f| {
        let style = Style::new().fg(Color::White).bg(Color::Blue);
        for y in 0..4 {
            f.buffer_mut().set_string(0, y, "a한bcdef", style);
        }
        for p in AREA.positions() {
            f.buffer_mut()[p].set_symbol(block).set_style(style);
        }
        picture.map(|picture| shown(picture, f.buffer_mut()))
    });
}

fn shown(picture: &Arc<Picture>, buffer: &Buffer) -> Shown {
    Shown {
        area: AREA,
        picture: Arc::clone(picture),
        background: BG,
        cells: AREA.positions().map(|p| buffer[p].clone()).collect(),
    }
}

fn fresh(picture: Option<&Arc<Picture>>, block: &str) -> Vec<u32> {
    let mut t = terminal();
    draw(&mut t, picture, block);
    t.backend().pixels().to_vec()
}

/// The pixels of [`AREA`], row by row.
fn inside(t: &Terminal<Raster>) -> Vec<u32> {
    let r = t.backend();
    (CELL.h..3 * CELL.h)
        .flat_map(|y| (CELL.w..5 * CELL.w).map(move |x| (y * r.px_size().0 + x) as usize))
        .map(|i| r.pixels()[i])
        .collect()
}

/// Whether the damage covers every pixel of [`AREA`].
fn damaged(t: &Terminal<Raster>) -> bool {
    match t.backend().damage() {
        Damage::Full => true,
        Damage::None => false,
        Damage::Rects(rects) => (AREA.y..AREA.bottom()).all(|row| {
            rects
                .iter()
                .any(|r| r.y == u32::from(row) * CELL.h && r.x <= CELL.w && r.x + r.w >= 5 * CELL.w)
        }),
    }
}

#[test]
fn a_small_picture_is_not_made_larger_and_lies_on_the_background() {
    // red, clear, half blue, white
    let p = picture(
        2,
        2,
        vec![
            255, 0, 0, 255, 0, 255, 0, 0, 0, 0, 255, 128, 255, 255, 255, 255,
        ],
    );
    let mut t = terminal();
    draw(&mut t, Some(&p), "▀");
    let mut want = vec![UNDER; 40 * 40];
    // centred in 40×40
    let at = |x: usize, y: usize| y * 40 + x;
    want[at(19, 19)] = 0xFF0000;
    want[at(19, 20)] = super::super::color::blend(0x0000FF, UNDER, 128);
    want[at(20, 20)] = 0xFFFFFF;
    assert_eq!(inside(&t), want);
    // outside the area the cells are as without it
    let without = fresh(None, "▀");
    let (w, _) = t.backend().px_size();
    for (i, (a, b)) in t.backend().pixels().iter().zip(&without).enumerate() {
        let (x, y) = (i as u32 % w, i as u32 / w);
        if !((CELL.w..5 * CELL.w).contains(&x) && (CELL.h..3 * CELL.h).contains(&y)) {
            assert_eq!(a, b, "({x},{y})");
        }
    }
}

#[test]
fn a_big_picture_is_scaled_down_and_centred() {
    let mut t = terminal();
    draw(&mut t, Some(&red(80, 40)), "▀");
    // 40×20 in 40×40
    let mut want = vec![UNDER; 40 * 40];
    want[10 * 40..30 * 40].fill(0xFF0000);
    assert_eq!(inside(&t), want);
}

#[test]
fn a_picture_taken_away_leaves_the_screen_as_a_fresh_one() {
    let p = red(80, 80);
    let mut t = terminal();
    draw(&mut t, None, "▀");
    t.backend_mut().clear_damage();
    draw(&mut t, Some(&p), "▀");
    assert_eq!(inside(&t), [0xFF0000; 40 * 40]);
    assert!(damaged(&t), "{:?}", t.backend().damage());
    t.backend_mut().clear_damage();
    // nothing changed: nothing to show again
    draw(&mut t, Some(&p), "▀");
    assert_eq!(t.backend().damage(), Damage::None);
    draw(&mut t, None, "▀");
    assert!(damaged(&t), "{:?}", t.backend().damage());
    assert_eq!(t.backend().pixels(), fresh(None, "▀"));
    // and back: as on a fresh screen
    draw(&mut t, Some(&p), "▀");
    assert_eq!(t.backend().pixels(), fresh(Some(&p), "▀"));
}

#[test]
fn cells_drawn_again_under_a_picture_do_not_stay_over_it() {
    let p = red(80, 80);
    let mut t = terminal();
    draw(&mut t, Some(&p), "▀");
    draw(&mut t, Some(&p), "▄");
    assert_eq!(inside(&t), [0xFF0000; 40 * 40]);
    assert_eq!(t.backend().pixels(), fresh(Some(&p), "▄"));
    // the screen is cleared, or lost
    t.backend_mut().invalidate();
    draw(&mut t, Some(&p), "▄");
    assert_eq!(t.backend().pixels(), fresh(Some(&p), "▄"));
    t.clear().unwrap();
    draw(&mut t, Some(&p), "▄");
    assert_eq!(t.backend().pixels(), fresh(Some(&p), "▄"));
    t.clear().unwrap();
    draw(&mut t, None, "▄");
    assert_eq!(t.backend().pixels(), fresh(None, "▄"));
}

#[test]
fn a_cursor_on_the_picture_leaves_no_hole() {
    let p = red(80, 80);
    let mut t = terminal();
    let at = |t: &mut Terminal<Raster>, cursor: Option<(u16, u16)>| {
        draw_screen(t, |f| {
            if let Some(c) = cursor {
                f.set_cursor_position(c);
            }
            Some(shown(&p, f.buffer_mut()))
        });
    };
    at(&mut t, None);
    let without = inside(&t);
    assert_eq!(without, [0xFF0000; 40 * 40]);
    at(&mut t, Some((2, 1)));
    assert_ne!(inside(&t), without, "the cursor is over the picture");
    at(&mut t, None);
    assert_eq!(inside(&t), without);
}

#[test]
fn the_fitted_picture_is_kept_until_the_picture_or_the_size_changes() {
    let (a, b) = (red(80, 80), red(80, 80));
    let mut t = terminal();
    draw(&mut t, Some(&a), "▀");
    draw(&mut t, Some(&a), "▄");
    draw(&mut t, None, "▀");
    draw(&mut t, Some(&a), "▀");
    assert_eq!(t.backend().fits, 1);
    draw(&mut t, Some(&b), "▀");
    assert_eq!(t.backend().fits, 2);
    // other letters: the same cells are other pixels
    t.backend_mut().rescale(30).unwrap();
    t.backend_mut().resize(200, 200);
    t.clear().unwrap();
    draw(&mut t, Some(&b), "▀");
    assert_eq!(t.backend().fits, 3);
}
