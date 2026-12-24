//! One panel or two (HDIR-323): below a width only the active panel shows,
//! full width. This module is pure: it decides the mode from the terminal
//! width and says where the panels and the "other panel" view go. It holds no
//! state, so widening the window again needs nothing restored.
//! Design: `docs/single-panel.md`.

use crate::config::Mode;
use crate::ui::QUICK_VIEW_MIN_WIDTH;
use ratatui::layout::{Constraint, Direction, Layout, Position, Rect};

/// Narrower than this shows one panel; 0 always shows two.
pub const DEFAULT_SINGLE_WIDTH: u16 = 80;

/// What the user asked for from the menu; `Auto` follows the width.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Override {
    #[default]
    Auto,
    One,
    Two,
}

impl Override {
    /// The next value of the one/two toggle: the opposite of what shows now,
    /// as `Auto` when that is what the width gives anyway.
    pub fn toggled(self, term_width: u16, threshold: u16) -> Override {
        let want_one = !is_single(term_width, threshold, self);
        if want_one == is_single(term_width, threshold, Override::Auto) {
            Override::Auto
        } else if want_one {
            Override::One
        } else {
            Override::Two
        }
    }
}

/// One panel only? An override wins over the width, also with `threshold` 0.
pub fn is_single(term_width: u16, threshold: u16, user: Override) -> bool {
    match user {
        Override::Auto => term_width < threshold,
        Override::One => true,
        Override::Two => false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelMode {
    Two,
    /// Only this side (0 left, 1 right): the active one. A quick view may
    /// still stand beside it.
    One(usize),
}

/// A view that stands in the other panel's place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OtherView {
    QuickView,
    Follow,
    DiskUsage,
    Monitor,
    Docker,
    Services,
    Cron,
    Git,
}

/// Where the [`OtherView`] is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// No view is open.
    Closed,
    /// In the inactive half.
    Side(Rect),
    /// The whole screen: no panel shows.
    Full,
    /// Open but not drawn now.
    Hidden,
}

/// What decides one panel or two, besides the width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rule {
    /// `[ui] single_panel_width`; 0: no switch by width.
    pub threshold: u16,
    pub user: Override,
}

impl Rule {
    /// Two panels at every width.
    pub const TWO: Rule = Rule {
        threshold: 0,
        user: Override::Auto,
    };
}

#[derive(Debug, Clone, Copy)]
pub struct Input {
    /// The whole terminal's width: what the thresholds are about.
    pub term_width: u16,
    pub threshold: u16,
    pub user: Override,
    pub screen: Mode,
    /// The panels' area (or one row across it, such as Classic's path row).
    /// The info column may have made it narrower than the terminal.
    pub body: Rect,
    pub active: usize,
    pub view: Option<OtherView>,
    /// The command line or the quick filter is open (a full screen view
    /// makes way for it). A view the user made full screen is the caller's.
    pub input_open: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PanelsLayout {
    pub mode: PanelMode,
    /// Left and right; `None` when that panel is not drawn.
    pub panels: [Option<Rect>; 2],
    pub other: Place,
}

impl PanelsLayout {
    /// What the path line says about the side shown: `1/2`, `2/2`, or
    /// nothing with both sides or no panel on screen.
    pub fn label(&self) -> Option<&'static str> {
        match self.mode {
            PanelMode::One(side) if self.other != Place::Full => {
                Some(if side == 0 { "1/2" } else { "2/2" })
            }
            _ => None,
        }
    }

    /// The panel drawn at this cell.
    pub fn panel_at(&self, col: u16, row: u16) -> Option<usize> {
        let at = Position::new(col, row);
        self.panels
            .iter()
            .position(|p| p.is_some_and(|r| r.contains(at)))
    }
}

/// Where the panels and the view go for this frame.
pub fn compute(input: &Input) -> PanelsLayout {
    let active = input.active.min(1);
    let single = is_single(input.term_width, input.threshold, input.user);
    // no room to put a view beside a panel
    let cramped = input.term_width < QUICK_VIEW_MIN_WIDTH;
    let no_side = single || cramped;
    let halves = split(input.screen, input.body);
    let other = match input.view {
        None => Place::Closed,
        // Dev has its own preview area and no quick view. The user turned
        // it on: one panel or not, it keeps its half while there is room
        Some(OtherView::QuickView) if cramped || input.screen == Mode::Dev => Place::Hidden,
        Some(OtherView::QuickView) => Place::Side(halves[1 - active]),
        Some(_) if !no_side => Place::Side(halves[1 - active]),
        Some(_) if input.input_open => Place::Hidden,
        Some(_) => Place::Full,
    };
    let mut panels = if single {
        [None, None]
    } else {
        halves.map(Some)
    };
    match other {
        Place::Full => panels = [None, None],
        Place::Side(_) => {
            panels = [None, None];
            panels[active] = Some(halves[active]);
        }
        Place::Closed | Place::Hidden if single => panels[active] = Some(input.body),
        Place::Closed | Place::Hidden => {}
    }
    PanelsLayout {
        mode: if single {
            PanelMode::One(active)
        } else {
            PanelMode::Two
        },
        panels,
        other,
    }
}

/// The two halves as `ui` cuts them: Classic gives the odd cell to the right,
/// Dev leaves it to the layout solver.
fn split(screen: Mode, body: Rect) -> [Rect; 2] {
    match screen {
        Mode::Classic => {
            let left = body.width / 2;
            [
                Rect {
                    width: left,
                    ..body
                },
                Rect {
                    x: body.x.saturating_add(left),
                    width: body.width - left,
                    ..body
                },
            ]
        }
        Mode::Dev => {
            let cols = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
                .split(body);
            [cols[0], cols[1]]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIEWS: [OtherView; 8] = [
        OtherView::QuickView,
        OtherView::Follow,
        OtherView::DiskUsage,
        OtherView::Monitor,
        OtherView::Docker,
        OtherView::Services,
        OtherView::Cron,
        OtherView::Git,
    ];
    const PANES: [OtherView; 7] = [
        OtherView::Follow,
        OtherView::DiskUsage,
        OtherView::Monitor,
        OtherView::Docker,
        OtherView::Services,
        OtherView::Cron,
        OtherView::Git,
    ];

    fn body(width: u16) -> Rect {
        Rect::new(0, 3, width, 20)
    }

    fn input(width: u16) -> Input {
        Input {
            term_width: width,
            threshold: DEFAULT_SINGLE_WIDTH,
            user: Override::Auto,
            screen: Mode::Classic,
            body: body(width),
            active: 0,
            view: None,
            input_open: false,
        }
    }

    fn widths(l: &PanelsLayout) -> [Option<u16>; 2] {
        l.panels.map(|p| p.map(|r| r.width))
    }

    #[test]
    fn narrower_than_the_threshold_shows_only_the_active_panel() {
        for active in 0..2 {
            let l = compute(&Input {
                active,
                ..input(79)
            });
            assert_eq!(l.mode, PanelMode::One(active));
            assert_eq!(l.panels[active], Some(body(79)));
            assert_eq!(l.panels[1 - active], None);
            assert_eq!(l.other, Place::Closed);
        }
    }

    #[test]
    fn at_and_above_the_threshold_both_panels_show() {
        for (w, halves) in [(80, [40, 40]), (81, [40, 41])] {
            let l = compute(&input(w));
            assert_eq!(l.mode, PanelMode::Two, "{w}");
            assert_eq!(widths(&l), halves.map(Some), "{w}");
            assert_eq!(l.panels[1].unwrap().x, halves[0], "{w}");
        }
    }

    #[test]
    fn threshold_zero_always_shows_two_and_another_value_moves_the_edge() {
        for w in [0, 1, 20, 79, 500] {
            assert!(!is_single(w, 0, Override::Auto), "{w}");
        }
        assert!(is_single(99, 100, Override::Auto));
        assert!(!is_single(100, 100, Override::Auto));
    }

    #[test]
    fn an_override_wins_over_the_width_and_the_threshold() {
        for threshold in [0, 80] {
            for w in [20, 79, 80, 300] {
                assert!(is_single(w, threshold, Override::One), "{w}");
                assert!(!is_single(w, threshold, Override::Two), "{w}");
            }
        }
        let one = compute(&Input {
            user: Override::One,
            active: 1,
            ..input(200)
        });
        assert_eq!(one.mode, PanelMode::One(1));
        assert_eq!(widths(&one), [None, Some(200)]);
        let two = compute(&Input {
            user: Override::Two,
            ..input(21)
        });
        assert_eq!(widths(&two), [Some(10), Some(11)]);
    }

    #[test]
    fn the_toggle_shows_the_other_count_and_returns_to_auto() {
        use Override as O;
        // wide: Auto gives two
        assert_eq!(O::Auto.toggled(100, 80), O::One);
        assert_eq!(O::One.toggled(100, 80), O::Auto);
        // narrow: Auto gives one
        assert_eq!(O::Auto.toggled(60, 80), O::Two);
        assert_eq!(O::Two.toggled(60, 80), O::Auto);
        // an override the width has caught up with
        assert_eq!(O::Two.toggled(100, 80), O::One);
        assert_eq!(O::One.toggled(60, 80), O::Two);
        for user in [O::Auto, O::One, O::Two] {
            for w in [60, 100] {
                let next = user.toggled(w, 80);
                assert_ne!(is_single(w, 80, next), is_single(w, 80, user));
            }
        }
    }

    #[test]
    fn the_label_names_the_side_shown() {
        assert_eq!(compute(&input(79)).label(), Some("1/2"));
        let right = Input {
            active: 1,
            ..input(79)
        };
        assert_eq!(compute(&right).label(), Some("2/2"));
        assert_eq!(compute(&input(80)).label(), None);
    }

    #[test]
    fn a_pane_takes_the_whole_screen_in_single_mode() {
        for view in PANES {
            let l = compute(&Input {
                view: Some(view),
                ..input(79)
            });
            assert_eq!(l.other, Place::Full, "{view:?}");
            assert_eq!(l.panels, [None, None], "{view:?}");
            assert_eq!(l.label(), None, "{view:?}");
            let forced = compute(&Input {
                view: Some(view),
                user: Override::One,
                ..input(200)
            });
            assert_eq!(forced.other, Place::Full, "{view:?}");
        }
    }

    #[test]
    fn a_pane_in_single_mode_makes_way_for_an_input_line() {
        for view in PANES {
            let l = compute(&Input {
                view: Some(view),
                input_open: true,
                active: 1,
                ..input(79)
            });
            assert_eq!(l.other, Place::Hidden, "{view:?}");
            assert_eq!(widths(&l), [None, Some(79)], "{view:?}");
            assert_eq!(l.label(), Some("2/2"), "{view:?}");
        }
    }

    /// The user asked for it: it keeps its half down to 60 columns, also
    /// where one panel is the rule.
    #[test]
    fn quick_view_keeps_its_half_beside_the_one_panel() {
        let halves = |w: u16| {
            let left = w / 2;
            [Rect::new(0, 3, left, 20), Rect::new(left, 3, w - left, 20)]
        };
        let cases = [
            (60, DEFAULT_SINGLE_WIDTH, Override::Auto),
            (79, DEFAULT_SINGLE_WIDTH, Override::Auto),
            (200, DEFAULT_SINGLE_WIDTH, Override::One),
            (200, 0, Override::One),
        ];
        for (w, threshold, user) in cases {
            for active in 0..2 {
                for input_open in [false, true] {
                    let l = compute(&Input {
                        view: Some(OtherView::QuickView),
                        threshold,
                        user,
                        active,
                        input_open,
                        ..input(w)
                    });
                    assert_eq!(l.mode, PanelMode::One(active), "{w}");
                    assert_eq!(l.other, Place::Side(halves(w)[1 - active]), "{w}");
                    assert_eq!(l.panels[active], Some(halves(w)[active]), "{w}");
                    assert_eq!(l.panels[1 - active], None, "{w}");
                    assert_eq!(l.label(), Some(["1/2", "2/2"][active]), "{w}");
                }
            }
        }
    }

    #[test]
    fn under_60_columns_quick_view_is_hidden_and_the_panel_is_whole() {
        for w in [20, 59] {
            let l = compute(&Input {
                view: Some(OtherView::QuickView),
                ..input(w)
            });
            assert_eq!(l.other, Place::Hidden, "{w}");
            assert_eq!(widths(&l), [Some(w), None], "{w}");
        }
    }

    #[test]
    fn with_two_panels_a_view_takes_the_inactive_half() {
        for view in VIEWS {
            for active in 0..2 {
                let l = compute(&Input {
                    view: Some(view),
                    active,
                    // an input line does not move a side view
                    input_open: true,
                    ..input(81)
                });
                let half = if active == 0 {
                    Rect::new(40, 3, 41, 20)
                } else {
                    Rect::new(0, 3, 40, 20)
                };
                assert_eq!(l.other, Place::Side(half), "{view:?}");
                assert!(l.panels[active].is_some());
                assert_eq!(l.panels[1 - active], None);
                assert_eq!(l.label(), None);
            }
        }
    }

    #[test]
    fn two_forced_on_a_tiny_screen_keeps_the_quick_view_floor() {
        for view in VIEWS {
            for (threshold, user) in [(0, Override::Auto), (80, Override::Two)] {
                let at = |w| {
                    compute(&Input {
                        view: Some(view),
                        threshold,
                        user,
                        ..input(w)
                    })
                };
                assert!(matches!(at(60).other, Place::Side(_)), "{view:?}");
                let want = if view == OtherView::QuickView {
                    Place::Hidden
                } else {
                    Place::Full
                };
                assert_eq!(at(59).other, want, "{view:?}");
                assert_eq!(at(59).mode, PanelMode::Two);
            }
        }
    }

    #[test]
    fn dev_mode_has_no_quick_view() {
        let l = compute(&Input {
            screen: Mode::Dev,
            view: Some(OtherView::QuickView),
            ..input(120)
        });
        assert_eq!(l.other, Place::Hidden);
        assert_eq!(widths(&l), [Some(60), Some(60)]);
    }

    #[test]
    fn very_narrow_screens_do_not_panic() {
        for w in [0, 1, 2, 20] {
            let l = compute(&input(w));
            assert_eq!(widths(&l), [Some(w), None], "{w}");
            for view in VIEWS {
                for user in [Override::One, Override::Two] {
                    compute(&Input {
                        view: Some(view),
                        user,
                        ..input(w)
                    });
                }
            }
        }
    }

    #[test]
    fn an_out_of_range_active_side_counts_as_the_right_one() {
        let l = compute(&Input {
            active: 7,
            ..input(40)
        });
        assert_eq!(l.mode, PanelMode::One(1));
    }

    #[test]
    fn a_narrowed_body_is_filled_not_the_terminal() {
        // the info column: the terminal decides, the body is what is filled
        let l = compute(&Input {
            user: Override::One,
            body: body(150),
            ..input(200)
        });
        assert_eq!(l.panels[0], Some(body(150)));
    }

    #[test]
    fn clicks_land_in_the_panel_drawn_there() {
        let one = compute(&Input {
            active: 1,
            ..input(79)
        });
        for col in [0, 39, 78] {
            assert_eq!(one.panel_at(col, 3), Some(1), "{col}");
        }
        assert_eq!(one.panel_at(79, 3), None);
        assert_eq!(one.panel_at(0, 2), None);
        let two = compute(&input(81));
        assert_eq!(two.panel_at(39, 5), Some(0));
        assert_eq!(two.panel_at(40, 5), Some(1));
        let side = compute(&Input {
            view: Some(OtherView::Monitor),
            ..input(81)
        });
        assert_eq!(side.panel_at(40, 5), None);
    }

    /// Two panels must be drawn exactly where they are today.
    #[test]
    fn two_panels_match_the_screen_as_it_is() {
        for screen in [Mode::Classic, Mode::Dev] {
            for w in 60..=203u16 {
                let area = Rect::new(0, 0, w, 24);
                let body = match screen {
                    Mode::Classic => crate::ui::classic_areas(area).body,
                    Mode::Dev => crate::ui::layout(screen, area).panels,
                };
                for active in 0..2 {
                    let l = compute(&Input {
                        screen,
                        body,
                        active,
                        threshold: 0,
                        view: Some(OtherView::Follow),
                        ..input(w)
                    });
                    let today = crate::ui::follow_area(screen, area, active);
                    assert_eq!(l.other, Place::Side(today), "{screen:?} {w}");
                    let mine = l.panels[active].unwrap();
                    assert_eq!(mine.width + today.width, body.width, "{screen:?} {w}");
                    if screen == Mode::Classic {
                        let hit = crate::ui::panel_at(area, 0, mine.x, mine.y);
                        assert_eq!(hit, Some(active), "{w}");
                    }
                }
            }
        }
    }
}
