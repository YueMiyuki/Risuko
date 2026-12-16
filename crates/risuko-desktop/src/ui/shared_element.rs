use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::base::animation::cubic_bezier;
use gpui_kit::base::motion::{Interpolate as _, Transition, TransitionState};
use gpui_kit::{point, px, App, Bounds, Pixels, Point, Window};

use super::spacing::TITLEBAR_HEIGHT;

const FLIGHT: Duration = Duration::from_millis(400);
const INLINE_MIN_WINDOW: Pixels = px(1100.);
const INLINE_WIDTH: Pixels = px(380.);

fn flight_timing() -> Transition {
    Transition::new(FLIGHT).ease(cubic_bezier(0.2, 0., 0., 1.))
}

fn ramp(p: f32, from: f32, to: f32) -> f32 {
    ((p - from) / (to - from)).clamp(0., 1.)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetailMode {
    Inline,
    Sheet,
}

impl DetailMode {
    pub fn for_window(width: Pixels) -> Self {
        if width >= INLINE_MIN_WINDOW {
            Self::Inline
        } else {
            Self::Sheet
        }
    }

    pub fn slot_width(self, dock: f32) -> Pixels {
        match self {
            Self::Inline => INLINE_WIDTH * dock,
            Self::Sheet => px(0.),
        }
    }

    pub fn dock_bounds(self, root: Bounds<Pixels>, rtl: bool) -> Bounds<Pixels> {
        let (width, top) = match self {
            Self::Inline => (INLINE_WIDTH, TITLEBAR_HEIGHT),
            Self::Sheet => (
                (root.size.width * 0.75).clamp(px(320.), px(850.)),
                Pixels::ZERO,
            ),
        };
        let left = if rtl {
            root.left()
        } else {
            root.right() - width
        };
        Bounds::from_corners(
            point(left, root.top() + top),
            point(left + width, root.bottom()),
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SharedAnchor {
    pub frame: Bounds<Pixels>,
    pub visible: Bounds<Pixels>,
    pub title: Option<Bounds<Pixels>>,
}

impl SharedAnchor {
    fn without_slot(mut self, slot: Pixels, rtl: bool) -> Self {
        for bounds in [&mut self.frame, &mut self.visible] {
            bounds.size.width += slot;
            if rtl {
                bounds.origin.x -= slot;
            }
        }
        self
    }
}

pub fn start_inset(inner: Bounds<Pixels>, outer: Bounds<Pixels>, rtl: bool) -> Point<Pixels> {
    point(
        if rtl {
            outer.right() - inner.right()
        } else {
            inner.left() - outer.left()
        },
        inner.top() - outer.top(),
    )
}

#[derive(Default)]
struct RowSlot {
    frame: Option<Bounds<Pixels>>,
    title: Option<Bounds<Pixels>>,
}

#[derive(Clone, Default)]
pub struct RowGeometry {
    rows: Rc<RefCell<HashMap<String, RowSlot>>>,
    viewport: Rc<Cell<Option<Bounds<Pixels>>>>,
}

impl RowGeometry {
    pub fn reset(&self) {
        self.rows.borrow_mut().clear();
    }

    pub fn set_viewport(&self, bounds: Bounds<Pixels>) {
        self.viewport.set(Some(bounds));
    }

    pub fn set_frame(&self, gid: &str, bounds: Bounds<Pixels>) {
        self.rows
            .borrow_mut()
            .entry(gid.to_owned())
            .or_default()
            .frame = Some(bounds);
    }

    pub fn set_title(&self, gid: &str, bounds: Bounds<Pixels>) {
        self.rows
            .borrow_mut()
            .entry(gid.to_owned())
            .or_default()
            .title = Some(bounds);
    }

    pub fn touching(&self, rect: Bounds<Pixels>) -> Vec<String> {
        self.rows
            .borrow()
            .iter()
            .filter(|(_, row)| row.frame.is_some_and(|frame| frame.intersects(&rect)))
            .map(|(gid, _)| gid.clone())
            .collect()
    }

    pub fn anchor(&self, gid: &str) -> Option<SharedAnchor> {
        let rows = self.rows.borrow();
        let row = rows.get(gid)?;
        let frame = row.frame?;
        let visible = frame.intersect(&self.viewport.get()?);
        (visible.size.width >= px(1.) && visible.size.height >= px(1.)).then_some(SharedAnchor {
            frame,
            visible,
            title: row.title,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
enum Origin {
    #[default]
    Undecided,
    Row(SharedAnchor),
    Edge,
}

#[derive(Debug, Clone, Copy)]
pub struct DetailSample {
    pub flight: f32,
    pub dock: f32,
}

#[derive(Default)]
pub struct DetailMotion {
    flight: TransitionState<f32>,
    dock: TransitionState<f32>,
    origin: Origin,
    slot: Pixels,
    root: Rc<Cell<Option<Bounds<Pixels>>>>,
}

impl DetailMotion {
    pub fn launch(&mut self, window: &mut Window, cx: &mut App) {
        self.flight = TransitionState::default();
        self.flight.sample(0., flight_timing(), window, cx);
        self.origin = Origin::Undecided;
    }

    pub fn sample(&self, open: bool, window: &mut Window, cx: &mut App) -> DetailSample {
        let target = if open { 1. } else { 0. };
        DetailSample {
            flight: self
                .flight
                .sample(target, flight_timing(), window, cx)
                .value
                .clamp(0., 1.),
            dock: self
                .dock
                .sample(target, flight_timing(), window, cx)
                .value
                .clamp(0., 1.),
        }
    }

    pub fn is_docked(&self) -> bool {
        self.origin == Origin::Undecided
    }

    pub fn settle(&mut self) {
        self.origin = Origin::Undecided;
    }

    pub fn track(&mut self, row: Option<SharedAnchor>, rtl: bool) -> Option<SharedAnchor> {
        let row = row.map(|anchor| anchor.without_slot(self.slot, rtl));
        self.origin = match (self.origin, row) {
            (Origin::Undecided | Origin::Row(_), Some(anchor)) => Origin::Row(anchor),
            (Origin::Undecided, None) => Origin::Edge,
            (kept, _) => kept,
        };
        match self.origin {
            Origin::Row(anchor) => Some(anchor),
            Origin::Undecided | Origin::Edge => None,
        }
    }

    pub fn set_slot(&mut self, slot: Pixels) {
        self.slot = slot;
    }

    pub fn root_probe(&self) -> Rc<Cell<Option<Bounds<Pixels>>>> {
        self.root.clone()
    }

    pub fn root(&self, window: &Window) -> Bounds<Pixels> {
        self.root.get().unwrap_or_else(|| Bounds {
            origin: Point::default(),
            size: window.viewport_size(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FlightFrame {
    pub progress: f32,
    pub bounds: Bounds<Pixels>,
    pub radius: Pixels,
    pub title: f32,
    pub face: f32,
    pub panel: f32,
    pub edge: f32,
}

impl FlightFrame {
    pub fn from_row(row: Bounds<Pixels>, radius: Pixels, dock: Bounds<Pixels>, p: f32) -> Self {
        Self {
            progress: p,
            bounds: row.interpolate(&dock, p),
            radius: radius * (1. - p),
            title: ramp(p, 0., 0.4),
            face: 1. - ramp(p, 0., 0.35),
            panel: ramp(p, 0.3, 0.7),
            edge: ramp(p, 0., 0.15) * (1. - ramp(p, 0.85, 1.)),
        }
    }

    pub fn from_edge(dock: Bounds<Pixels>, rtl: bool, p: f32) -> Self {
        let mut hidden = dock;
        hidden.origin.x += if rtl {
            -dock.size.width
        } else {
            dock.size.width
        };
        Self {
            progress: p,
            bounds: hidden.interpolate(&dock, p),
            radius: Pixels::ZERO,
            title: 1.,
            face: 0.,
            panel: 1.,
            edge: 1. - ramp(p, 0.85, 1.),
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::size;

    use super::*;

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn a_flight_moves_position_size_and_radius_together() {
        let (row, dock) = (rect(272., 120., 976., 76.), rect(900., 36., 380., 764.));
        let at = |p| FlightFrame::from_row(row, px(8.), dock, p);

        assert_eq!((at(0.).bounds, at(0.).radius), (row, px(8.)));
        assert_eq!((at(0.).face, at(0.).panel), (1., 0.));
        assert_eq!((at(1.).bounds, at(1.).radius), (dock, px(0.)));
        assert_eq!((at(1.).face, at(1.).panel), (0., 1.));
        assert_eq!(at(0.5).bounds, rect(586., 78., 678., 420.));
        assert_eq!(at(0.5).radius, px(4.));
    }

    #[test]
    fn the_origin_ignores_the_room_the_pane_takes_from_the_list() {
        let full = rect(272., 120., 976., 76.);
        for (rtl, narrowed) in [
            (false, rect(272., 120., 676., 76.)),
            (true, rect(572., 120., 676., 76.)),
        ] {
            let mut motion = DetailMotion::default();
            motion.set_slot(px(300.));
            let anchor = motion.track(
                Some(SharedAnchor {
                    frame: narrowed,
                    visible: narrowed,
                    title: None,
                }),
                rtl,
            );
            assert_eq!(anchor.map(|a| a.frame), Some(full));
        }
    }

    #[test]
    fn a_row_that_vanishes_mid_flight_keeps_its_last_place() {
        let row = rect(0., 0., 100., 50.);
        let anchor = SharedAnchor {
            frame: row,
            visible: row,
            title: None,
        };
        let mut motion = DetailMotion::default();
        assert_eq!(motion.track(Some(anchor), false), Some(anchor));
        assert_eq!(motion.track(None, false), Some(anchor));
        motion.settle();
        assert_eq!(motion.track(None, false), None);
        assert_eq!(motion.track(Some(anchor), false), None);
    }

    #[test]
    fn only_rows_inside_the_list_viewport_can_be_an_origin() {
        let geometry = RowGeometry::default();
        geometry.set_viewport(rect(0., 100., 500., 400.));
        geometry.set_frame("inside", rect(0., 120., 500., 60.));
        geometry.set_frame("half", rect(0., 70., 500., 60.));
        geometry.set_frame("above", rect(0., 0., 500., 60.));

        let visible = |gid| geometry.anchor(gid).map(|a| a.visible);
        assert_eq!(visible("inside"), Some(rect(0., 120., 500., 60.)));
        assert_eq!(visible("half"), Some(rect(0., 100., 500., 30.)));
        assert_eq!(visible("above"), None);
        assert_eq!(visible("missing"), None);
    }
}
