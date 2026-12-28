use super::*;
use crate::picture::{Format, Picture};
use ratatui::style::Style;
use std::time::{Duration, Instant};

fn picture() -> Arc<Picture> {
    Arc::new(Picture {
        format: Format::Png,
        width: 2,
        height: 2,
        size: 9,
        thumb_width: 1,
        thumb_height: 1,
        rgba: vec![0; 4],
        pixels: None,
    })
}

const SCREEN: Rect = Rect::new(0, 0, 20, 10);
const AREA: Rect = Rect::new(2, 1, 4, 2);

fn at(picture: &Arc<Picture>, area: Rect) -> Shown {
    Shown {
        area,
        picture: Arc::clone(picture),
        background: ratatui::style::Color::Reset,
        cells: vec![Cell::default(); area.area() as usize],
    }
}

fn ms(t0: Instant, n: u64) -> Instant {
    t0 + Duration::from_millis(n)
}

/// `picture` wanted long enough to be placed.
fn placed(layer: &mut Layer, wanted: &Shown, screen: Rect, t0: Instant) {
    layer.step(Some(wanted), screen, t0);
    assert_eq!(
        layer.ripen(t0 + SETTLE, screen),
        Step::Place(wanted.clone())
    );
}

#[test]
fn a_picture_is_placed_once_it_has_been_wanted_for_a_while() {
    let a = picture();
    let first = at(&a, AREA);
    let t = Instant::now();
    let mut layer = Layer::default();
    assert_eq!(layer.step(None, SCREEN, t), Step::Nothing);
    assert_eq!(layer.due(), None);
    assert_eq!(layer.step(Some(&first), SCREEN, t), Step::Nothing);
    assert_eq!(layer.due(), Some(t + SETTLE));
    // drawn again: the wait does not begin again
    assert_eq!(layer.step(Some(&first), SCREEN, ms(t, 100)), Step::Nothing);
    assert_eq!(layer.due(), Some(t + SETTLE));
    assert_eq!(layer.ripen(ms(t, 149), SCREEN), Step::Nothing);
    assert_eq!(layer.ripen(ms(t, 150), SCREEN), Step::Place(first.clone()));
    assert_eq!(layer.due(), None);
    assert_eq!(layer.ripen(ms(t, 400), SCREEN), Step::Nothing);
    assert_eq!(layer.step(Some(&first), SCREEN, ms(t, 500)), Step::Nothing);
    // a frame that comes late places it too
    let mut layer = Layer::default();
    layer.step(Some(&first), SCREEN, t);
    assert_eq!(
        layer.step(Some(&first), SCREEN, ms(t, 200)),
        Step::Place(first.clone())
    );
}

#[test]
fn pictures_passed_by_are_never_placed() {
    let t = Instant::now();
    let mut layer = Layer::default();
    let pictures: Vec<Shown> = (0..6).map(|_| at(&picture(), AREA)).collect();
    // a held arrow key: another picture every 100 ms
    for (i, p) in pictures.iter().enumerate() {
        let now = ms(t, 100 * i as u64);
        assert_eq!(layer.step(Some(p), SCREEN, now), Step::Nothing);
        assert_eq!(layer.due(), Some(now + SETTLE));
        assert_eq!(
            layer.ripen(ms(t, 100 * i as u64 + 99), SCREEN),
            Step::Nothing
        );
    }
    assert_eq!(
        layer.ripen(ms(t, 650), SCREEN),
        Step::Place(pictures[5].clone())
    );
}

#[test]
fn a_picture_no_longer_wanted_goes_at_once() {
    let (a, b) = (picture(), picture());
    let first = at(&a, AREA);
    let t = Instant::now();
    let later = ms(t, 1000);
    let mut recoloured = first.clone();
    recoloured.cells[0].set_char('x');
    for other in [at(&b, AREA), at(&a, Rect::new(3, 1, 4, 2)), recoloured] {
        let mut layer = Layer::default();
        placed(&mut layer, &first, SCREEN, t);
        assert_eq!(layer.step(Some(&other), SCREEN, later), Step::Remove(AREA));
        assert_eq!(layer.due(), Some(later + SETTLE));
        assert_eq!(
            layer.ripen(later + SETTLE, SCREEN),
            Step::Place(other.clone())
        );
    }
    let mut layer = Layer::default();
    placed(&mut layer, &first, SCREEN, t);
    assert_eq!(layer.step(None, SCREEN, later), Step::Remove(AREA));
    assert_eq!(layer.step(None, SCREEN, later), Step::Nothing);
    // and one that was waiting is waited for no more
    layer.step(Some(&first), SCREEN, later);
    layer.step(None, SCREEN, later);
    assert_eq!(layer.due(), None);
    assert_eq!(layer.ripen(later + SETTLE, SCREEN), Step::Nothing);
}

#[test]
fn a_forgotten_or_resized_screen_has_no_picture() {
    let a = picture();
    let first = at(&a, AREA);
    let t = Instant::now();
    let mut layer = Layer::default();
    placed(&mut layer, &first, SCREEN, t);
    layer.forget();
    assert_eq!(layer.due(), None);
    placed(&mut layer, &first, SCREEN, t);
    layer.forget();
    assert_eq!(layer.step(None, SCREEN, t), Step::Nothing);
    placed(&mut layer, &first, SCREEN, t);
    let wider = Rect::new(0, 0, 30, 10);
    assert_eq!(layer.step(Some(&first), wider, ms(t, 1000)), Step::Cleared);
    assert_eq!(
        layer.ripen(ms(t, 1000) + SETTLE, wider),
        Step::Place(first.clone())
    );
    assert_eq!(layer.step(None, SCREEN, ms(t, 2000)), Step::Cleared);
    assert_eq!(layer.step(None, SCREEN, ms(t, 2000)), Step::Nothing);
}

#[test]
fn the_wait_for_input_ends_when_a_picture_is_due() {
    let t = Instant::now();
    let look = Duration::from_millis(50);
    assert_eq!(wait_for(look, None, t), look);
    assert_eq!(wait_for(look, Some(ms(t, 200)), t), look);
    assert_eq!(
        wait_for(look, Some(ms(t, 20)), t),
        Duration::from_millis(20)
    );
    assert_eq!(wait_for(look, Some(t), ms(t, 5)), Duration::ZERO);
}

#[test]
fn a_frame_gives_the_picture_only_when_it_is_whole() {
    let a = picture();
    let mut buffer = Buffer::empty(SCREEN);
    buffer.set_string(2, 1, "▀▀▀▀", Style::default());
    begin((3, 7));
    assert_eq!(cell(), (3, 7));
    note(AREA, &a, ratatui::style::Color::Reset, &buffer);
    let got = finish(&buffer).expect("whole");
    assert_eq!((got.area, got.cells.len()), (AREA, 8));
    assert!(Arc::ptr_eq(&got.picture, &a));
    // taken: the next frame has nothing
    begin((1, 2));
    assert_eq!(finish(&buffer), None);
    // one cell written over
    for p in AREA.positions() {
        begin((1, 2));
        note(AREA, &a, ratatui::style::Color::Reset, &buffer);
        let mut over = buffer.clone();
        over[p].set_char('│');
        assert_eq!(finish(&over), None, "{p:?}");
    }
    // a smaller screen than what was noted
    begin((1, 2));
    note(AREA, &a, ratatui::style::Color::Reset, &buffer);
    assert_eq!(finish(&Buffer::empty(Rect::new(0, 0, 3, 3))), None);
}

#[test]
fn of_two_notes_the_later_whole_one_counts() {
    let (a, b) = (picture(), picture());
    let mut buffer = Buffer::empty(SCREEN);
    let below = Rect::new(2, 5, 4, 2);
    begin((1, 2));
    note(AREA, &a, ratatui::style::Color::Reset, &buffer);
    note(below, &b, ratatui::style::Color::Reset, &buffer);
    assert!(Arc::ptr_eq(&finish(&buffer).unwrap().picture, &b));
    begin((1, 2));
    note(AREA, &a, ratatui::style::Color::Reset, &buffer);
    note(below, &b, ratatui::style::Color::Reset, &buffer);
    buffer[(2, 5)].set_char('x');
    assert!(Arc::ptr_eq(&finish(&buffer).unwrap().picture, &a));
}
