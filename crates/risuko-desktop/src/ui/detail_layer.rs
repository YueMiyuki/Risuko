use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::base::motion::Interpolate as _;
use gpui_kit::base::{ElementExt as _, FocusTrapElement as _};
use gpui_kit::component::StyledExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, hsla, point, px, AnyElement, Bounds, BoxShadow, Div, Entity, FocusHandle,
    InteractiveElement as _, IntoElement as _, ParentElement as _, Pixels, Point, SharedString,
    Stateful, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
};

use super::action::{Dispatch, WorkspaceAction};
use super::shared_element::{start_inset, DetailMode, DetailSample, FlightFrame, SharedAnchor};
use super::spacing::TITLEBAR_HEIGHT;
use super::task_detail::TaskDetailPanel;
use super::theme::{sp, RisukoPalette};

const CONTENT_ID: &str = "task-detail-content";

pub struct RowFlight {
    pub anchor: SharedAnchor,
    pub name: SharedString,
    pub surface: Div,
    pub content: Div,
}

pub struct DetailFlight {
    pub frame: FlightFrame,
    pub row: Option<RowFlight>,
}

pub struct DetailLayerProps<'a> {
    pub panel: &'a Entity<TaskDetailPanel>,
    pub underlay: Option<&'a Entity<TaskDetailPanel>>,
    pub panel_frame: &'a Rc<Cell<Option<Bounds<Pixels>>>>,
    pub panel_title: Option<Bounds<Pixels>>,
    pub focus: &'a FocusHandle,
    pub mode: DetailMode,
    pub open: bool,
    pub rtl: bool,
    pub sample: DetailSample,
    pub root: Bounds<Pixels>,
    pub flight: Option<DetailFlight>,
}

fn pin_start(el: Div, inset: Pixels, rtl: bool) -> Div {
    if rtl {
        el.right(inset)
    } else {
        el.left(inset)
    }
}

fn lift_shadow(strength: f32) -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: hsla(0., 0., 0., 0.3 * strength),
        offset: point(px(0.), px(12.)),
        blur_radius: px(32.),
        spread_radius: px(0.),
        inset: false,
    }]
}

fn docked_frame(
    el: Stateful<Div>,
    mode: DetailMode,
    dock: Bounds<Pixels>,
    rtl: bool,
) -> Stateful<Div> {
    el.absolute()
        .bottom_0()
        .w(dock.size.width)
        .when(rtl, |el| el.left_0())
        .when(!rtl, |el| el.right_0())
        .map(|el| match mode {
            DetailMode::Inline => el.top(TITLEBAR_HEIGHT),
            DetailMode::Sheet => el.top_0().shadow(lift_shadow(1.)),
        })
}

struct TravellingTitle {
    at: Point<Pixels>,
    shift: Point<Pixels>,
    width: Pixels,
}

impl TravellingTitle {
    fn new(
        row: &SharedAnchor,
        frame: FlightFrame,
        panel: Option<(Bounds<Pixels>, Bounds<Pixels>)>,
        rtl: bool,
    ) -> Option<Self> {
        let title = row.title?;
        let p = frame.title;
        let from = start_inset(title, row.visible, rtl);
        let (to, to_width) = panel.map_or((from, title.size.width), |(title, panel)| {
            (start_inset(title, panel, rtl), title.size.width)
        });
        let at = from.interpolate(&to, p);
        let slack = 1. + 0.4 * p * (1. - p);
        Some(Self {
            at,
            shift: at - from,
            width: title.size.width.interpolate(&to_width, p) * slack + px(1.),
        })
    }

    fn render(
        &self,
        name: SharedString,
        frame: FlightFrame,
        rtl: bool,
        palette: RisukoPalette,
    ) -> Div {
        pin_start(div().absolute().top(self.at.y), self.at.x, rtl)
            .w(self.width)
            .truncate()
            .when(rtl, |el| el.text_right())
            .text_size(sp(13. + frame.title))
            .text_color(palette.text_1)
            .map(|el| {
                if frame.title < 0.5 {
                    el.font_medium()
                } else {
                    el.font_semibold()
                }
            })
            .child(name)
    }
}

fn render_row_side(
    row: RowFlight,
    frame: FlightFrame,
    panel: Option<(Bounds<Pixels>, Bounds<Pixels>)>,
    rtl: bool,
    palette: RisukoPalette,
) -> [Option<Div>; 3] {
    let title = TravellingTitle::new(&row.anchor, frame, panel, rtl);
    let shift = title.as_ref().map(|title| title.shift).unwrap_or_default();
    let top = row.anchor.frame.top() - row.anchor.visible.top() + shift.y;
    let surface = row
        .surface
        .absolute()
        .inset_0()
        .rounded(frame.radius)
        .opacity(frame.face);
    let content = pin_start(row.content.absolute().top(top), shift.x, rtl)
        .w(frame.bounds.size.width - shift.x)
        .opacity(frame.face);
    let title = title.map(|title| title.render(row.name, frame, rtl, palette));
    [Some(surface), Some(content), title]
}

fn render_flying(
    DetailFlight { frame, row }: DetailFlight,
    props: &DetailLayerProps<'_>,
    palette: RisukoPalette,
) -> Stateful<Div> {
    let rtl = props.rtl;
    let dock = props.mode.dock_bounds(props.root, rtl);
    let size = frame.bounds.size;
    let panel = pin_start(div().absolute().top_0(), px(0.), rtl)
        .w(size.width.max(dock.size.width))
        .h(dock.size.height)
        .opacity(frame.panel)
        .child(panel_content(props));
    let measured = props.panel_title.zip(props.panel_frame.get());
    let [surface, content, title] = row.map_or([None, None, None], |row| {
        render_row_side(row, frame, measured, rtl, palette)
    });
    let lift = match props.mode {
        DetailMode::Inline => frame.edge,
        DetailMode::Sheet => frame.progress,
    };
    let settled = props.open && frame.progress > 0.5;
    div()
        .id("task-detail-panel")
        .absolute()
        .left(frame.bounds.left() - props.root.left())
        .top(frame.bounds.top() - props.root.top())
        .w(size.width)
        .h(size.height)
        .rounded(frame.radius)
        .shadow(lift_shadow(lift))
        .children(surface)
        .children(content)
        .child(panel)
        .children(title)
        .child(
            div()
                .absolute()
                .inset_0()
                .rounded(frame.radius)
                .border_1()
                .border_color(palette.border)
                .opacity(frame.edge),
        )
        .when(!settled, |el| {
            el.child(div().absolute().inset_0().occlude())
        })
}

fn panel_content(props: &DetailLayerProps<'_>) -> AnyElement {
    let probe = props.panel_frame.clone();
    let content = div()
        .relative()
        .size_full()
        .child(props.panel.clone())
        .on_prepaint(move |bounds, _, _| probe.set(Some(bounds)));
    match props.mode {
        DetailMode::Inline => content.id(CONTENT_ID).into_any_element(),
        DetailMode::Sheet => content
            .focus_trap(CONTENT_ID, props.focus)
            .into_any_element(),
    }
}

pub fn render_detail_layer(
    mut props: DetailLayerProps<'_>,
    palette: RisukoPalette,
    dispatch: &Dispatch,
) -> Stateful<Div> {
    let dock = props.mode.dock_bounds(props.root, props.rtl);
    let pane = match props.flight.take() {
        Some(flight) => render_flying(flight, &props, palette),
        None => docked_frame(div().id("task-detail-panel"), props.mode, dock, props.rtl)
            .child(panel_content(&props)),
    };
    let menus = dispatch.clone();
    let pane = pane
        .bg(palette.bg)
        .overflow_hidden()
        .occlude()
        .on_click(move |_, w, cx| {
            cx.stop_propagation();
            menus(WorkspaceAction::ToggleMenu(None), w, cx);
        })
        .test_support();
    let underlay = props.underlay.map(|panel| {
        docked_frame(div().id("task-detail-panel"), props.mode, dock, props.rtl)
            .bg(palette.bg)
            .child(div().id(CONTENT_ID).size_full().child(panel.clone()))
            .child(div().absolute().inset_0().occlude())
    });
    let close = dispatch.clone();
    div()
        .id("task-detail-layer")
        .absolute()
        .inset_0()
        .when(props.mode == DetailMode::Sheet, |el| {
            el.bg(hsla(0., 0., 0., 0.8 * props.sample.dock))
                .when(props.open, |el| {
                    el.occlude()
                        .on_scroll(|_, _, cx| cx.stop_propagation())
                        .on_click(move |_, w, cx| close(WorkspaceAction::CloseDetail, w, cx))
                })
        })
        .when_some(underlay, |el, underlay| el.child(underlay))
        .child(pane)
}
