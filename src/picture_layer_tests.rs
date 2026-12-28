use super::*;
use crate::picture::{Format, Picture};
use ratatui::style::Style;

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

#[test]
fn every_pair_of_the_state_machine() {
    let (a, b) = (picture(), picture());
    let first = at(&a, AREA);
    let other = at(&b, AREA);
    let moved = at(&a, Rect::new(3, 1, 4, 2));
    let mut recoloured = first.clone();
    recoloured.cells[0].set_char('x');

    let mut layer = Layer::default();
    // nothing, nothing
    assert_eq!(layer.step(None, SCREEN), Step::Nothing);
    // nothing, a picture
    assert_eq!(layer.step(Some(&first), SCREEN), Step::Place(first.clone()));
    // the same one
    assert_eq!(layer.step(Some(&first), SCREEN), Step::Nothing);
    assert_eq!(layer.step(Some(&first.clone()), SCREEN), Step::Nothing);
    // another picture at the same area
    assert_eq!(
        layer.step(Some(&other), SCREEN),
        Step::Replace(AREA, other.clone())
    );
    // the same picture at another area
    layer.step(Some(&first), SCREEN);
    assert_eq!(
        layer.step(Some(&moved), SCREEN),
        Step::Replace(AREA, moved.clone())
    );
    // the same place, other cells under it
    layer.step(Some(&first), SCREEN);
    assert_eq!(
        layer.step(Some(&recoloured), SCREEN),
        Step::Replace(AREA, recoloured.clone())
    );
    // a picture, nothing
    assert_eq!(layer.step(None, SCREEN), Step::Remove(AREA));
    assert_eq!(layer.step(None, SCREEN), Step::Nothing);
}

#[test]
fn a_forgotten_or_resized_screen_has_no_picture() {
    let a = picture();
    let first = at(&a, AREA);
    let mut layer = Layer::default();
    layer.step(Some(&first), SCREEN);
    layer.forget();
    assert_eq!(layer.step(Some(&first), SCREEN), Step::Place(first.clone()));
    layer.forget();
    assert_eq!(layer.step(None, SCREEN), Step::Nothing);
    layer.step(Some(&first), SCREEN);
    let wider = Rect::new(0, 0, 30, 10);
    assert_eq!(layer.step(Some(&first), wider), Step::Place(first.clone()));
    assert_eq!(layer.step(None, SCREEN), Step::Nothing);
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
