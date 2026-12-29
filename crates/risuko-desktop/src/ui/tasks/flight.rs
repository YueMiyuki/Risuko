use std::time::Duration;

use gpui_kit::base::animation::cubic_bezier;
use gpui_kit::base::motion::{Interpolate as _, Transition, TransitionState};
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::{
    div, hsla, point, px, AnyElement, App, Bounds, BoxShadow, Entity, InteractiveElement as _,
    IntoElement as _, ParentElement as _, Pixels, Styled as _, TestSupportExt as _, Window,
};

use super::detail::DetailPanel;
use crate::ui::spacing::radius;
use crate::ui::theme::Palette;

const TIME: Duration = Duration::from_millis(400);
const SIDE_BY_SIDE_FROM: Pixels = px(1100.);
const SIDE_WIDTH: Pixels = px(380.);

// The row of a task opens into its detail and folds back into the row
pub struct Flight {
    pub panel: Entity<DetailPanel>,
    pub is_open: bool,
    row: Option<Bounds<Pixels>>,
    motion: TransitionState<f32>,
    is_flying: bool,
}

pub fn is_beside(window: &Window) -> bool {
    window.viewport_size().width >= SIDE_BY_SIDE_FROM
}

fn timing() -> Transition {
    Transition::new(TIME).ease(cubic_bezier(0.2, 0., 0., 1.))
}

fn dock(area: Bounds<Pixels>, is_beside: bool, is_rtl: bool) -> Bounds<Pixels> {
    if !is_beside {
        return area;
    }
    let left = if is_rtl {
        area.left()
    } else {
        area.right() - SIDE_WIDTH
    };
    Bounds::from_corners(
        point(left, area.top()),
        point(left + SIDE_WIDTH, area.bottom()),
    )
}

impl Flight {
    pub fn start(
        panel: Entity<DetailPanel>,
        row: Option<Bounds<Pixels>>,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let motion = TransitionState::default();
        motion.sample(0., timing(), window, cx);
        Self {
            panel,
            is_open: true,
            row,
            motion,
            is_flying: true,
        }
    }

    pub fn gid(&self, cx: &App) -> String {
        self.panel.read(cx).task().gid.clone()
    }

    pub fn row_away(&self, cx: &App) -> Option<String> {
        (self.is_flying && self.row.is_some()).then(|| self.gid(cx))
    }

    pub fn go_back(&mut self, row: Option<Bounds<Pixels>>) {
        self.is_open = false;
        self.is_flying = true;
        self.row = row;
    }

    // The room it takes from the list, and the panel. Nothing once it is back in its row
    pub fn draw(
        &mut self,
        area: Bounds<Pixels>,
        is_rtl: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<(Pixels, AnyElement)> {
        let target = if self.is_open { 1. } else { 0. };
        let sample = self.motion.sample(target, timing(), window, cx);
        let t = sample.value.clamp(0., 1.);
        self.is_flying = t < 1.;
        if !self.is_open && t <= 0. {
            return None;
        }
        let is_beside = is_beside(window);
        let dock = dock(area, is_beside, is_rtl);
        let from = self.row.unwrap_or_else(|| {
            let mut outside = dock;
            let way = if is_rtl {
                -dock.size.width
            } else {
                dock.size.width
            };
            outside.origin.x += way;
            outside
        });
        let now = from.interpolate(&dock, t);
        let lift = (t * (1. - t) * 4.).clamp(0., 1.);
        let p = Palette::current(cx);
        self.panel.update(cx, |panel, _| panel.unfold(t, dock.size));
        let panel = div()
            .id("task-detail-panel")
            .absolute()
            .left(now.left() - area.left())
            .top(now.top() - area.top())
            .w(now.size.width)
            .h(now.size.height)
            .overflow_hidden()
            .occlude()
            .rounded(radius::CARD * (1. - t))
            .bg(p.bg)
            .shadow(vec![BoxShadow {
                color: hsla(0., 0., 0., 0.16 * lift),
                offset: point(px(0.), px(12.)),
                blur_radius: px(32.),
                spread_radius: px(0.),
                inset: false,
            }])
            .child(self.panel.clone())
            .children(is_beside.then(|| {
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .inset_s(px(0.), cx)
                    .w(px(1.))
                    .bg(p.border)
                    .opacity(t)
            }))
            .test_support();
        let room = if is_beside { SIDE_WIDTH * t } else { px(0.) };
        Some((room, panel.into_any_element()))
    }
}
