use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::motion::{PresenceSample, TransitionId};
use gpui_kit::base::{LayoutDirection, LogicalStyledExt as _};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    canvas, div, hsla, point, px, radians, white, AnyElement, App, Bounds, ClickEvent, Div,
    ElementId, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, PathBuilder, Pixels,
    Rems, ShapedLine, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, TextAlign, TextRun, Window,
};
use risuko_core::stats_timeline::select_axis_labels;

use super::motion::{rtl_icon, segmented_pill_overlay, smooth_f32, spinning_icon};
use super::theme::{font_scale, sp, RisukoPalette};

pub type ClickCb = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BtnTone {
    Primary,
    Outline,
    Danger,
    Soft,
    Ghost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BtnSize {
    Xs,
    Sm,
    Md,
}

impl BtnSize {
    fn dims(self) -> (Pixels, Pixels, Rems, Pixels) {
        match self {
            Self::Xs => (px(24.), px(8.), sp(11.), px(12.)),
            Self::Sm => (px(28.), px(10.), sp(12.), px(13.)),
            Self::Md => (px(32.), px(12.), sp(12.5), px(14.)),
        }
    }
}

pub struct UiBtn {
    id: ElementId,
    label: SharedString,
    tone: BtnTone,
    size: BtnSize,
    height_override: Option<Pixels>,
    icon: Option<IconName>,
    badge: Option<SharedString>,
    tooltip: Option<SharedString>,
    loading: bool,
    disabled: bool,
    test_support: bool,
    on_click: Option<ClickCb>,
}

impl UiBtn {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            tone: BtnTone::Outline,
            size: BtnSize::Sm,
            height_override: None,
            icon: None,
            badge: None,
            tooltip: None,
            loading: false,
            disabled: false,
            test_support: false,
            on_click: None,
        }
    }

    pub fn primary(mut self) -> Self {
        self.tone = BtnTone::Primary;
        self
    }

    pub fn danger(mut self) -> Self {
        self.tone = BtnTone::Danger;
        self
    }

    pub fn soft(mut self) -> Self {
        self.tone = BtnTone::Soft;
        self
    }

    pub fn ghost(mut self) -> Self {
        self.tone = BtnTone::Ghost;
        self
    }

    pub fn tone(mut self, tone: BtnTone) -> Self {
        self.tone = tone;
        self
    }

    pub fn size(mut self, size: BtnSize) -> Self {
        self.size = size;
        self
    }

    pub fn height_px(mut self, h: f32) -> Self {
        self.height_override = Some(px(h));
        self
    }

    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn badge(mut self, badge: impl Into<SharedString>) -> Self {
        self.badge = Some(badge.into());
        self
    }

    pub fn tooltip(mut self, tip: impl Into<SharedString>) -> Self {
        self.tooltip = Some(tip.into());
        self
    }

    pub fn loading(mut self, loading: bool) -> Self {
        self.loading = loading;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn test_support(mut self) -> Self {
        self.test_support = true;
        self
    }

    pub fn on_click(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(f));
        self
    }

    pub fn render(self, palette: RisukoPalette, cx: &App) -> AnyElement {
        let (base_h, px_pad, text_sz, icon_sz) = self.size.dims();
        let h = self.height_override.unwrap_or(base_h);
        let inactive = self.disabled || self.loading;
        let (bg, hover_bg, active_bg, fg, border) = match self.tone {
            BtnTone::Primary => (
                palette.primary,
                palette.primary_hover,
                palette.primary_active,
                white(),
                None,
            ),
            BtnTone::Danger => (
                palette.danger,
                palette.danger_hover,
                palette.danger_active,
                white(),
                None,
            ),
            BtnTone::Soft => (
                palette.primary_soft,
                palette.primary_soft_hover,
                palette.primary_soft_active,
                palette.primary,
                Some(palette.primary_selected_border),
            ),
            BtnTone::Outline => (
                palette.surface_1,
                palette.surface_2,
                palette.border_strong,
                palette.text_1,
                Some(palette.border),
            ),
            BtnTone::Ghost => (
                gpui_kit::transparent_black(),
                palette.surface_2,
                palette.border,
                palette.text_2,
                None,
            ),
        };
        let spin_id = ElementId::NamedChild(Arc::new(self.id.clone()), "spin".into());
        let el = h_flex()
            .id(self.id)
            .flex_row_dir(cx)
            .h(h)
            .px(px_pad)
            .gap(px(5.))
            .rounded(px(6.))
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .bg(bg)
            .text_size(text_sz)
            .font_medium()
            .text_color(fg)
            .when_some(border, |el, bc| el.border_1().border_color(bc))
            .when_some(self.tooltip, |el, tip| {
                el.tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                    .tooltip_show_delay(Duration::from_millis(300))
            })
            .when(inactive, |el| el.opacity(0.55))
            .when(!inactive, |el| {
                el.focusable()
                    .tab_stop(true)
                    .focus_visible(move |s| s.border_2().border_color(palette.primary))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .active(move |s| s.bg(active_bg))
                    .when_some(self.on_click, |el, cb| el.on_click(cb))
            })
            .when(self.loading, |el| {
                el.child(spinning_icon(
                    IconName::LoaderCircle,
                    icon_sz,
                    fg,
                    spin_id,
                    cx,
                ))
            })
            .when(!self.loading, |el| {
                let rtl = LayoutDirection::global(cx).is_rtl();
                el.when_some(self.icon, |el, ic| {
                    el.child(rtl_icon(ic, rtl).size(icon_sz).text_color(fg))
                })
            })
            .when(!self.label.is_empty(), |el| el.child(self.label))
            .when_some(self.badge, |el, b| {
                el.child(
                    div()
                        .ml(px(2.))
                        .px(px(5.))
                        .py(px(1.))
                        .rounded(px(4.))
                        .bg(gpui_kit::hsla(0.0, 0.0, 1.0, 0.2))
                        .text_size(sp(10.))
                        .child(b),
                )
            });
        if self.test_support {
            el.test_support().into_any_element()
        } else {
            el.into_any_element()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IconBtnChrome {
    Ghost,
    Addon,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IconBtnTone {
    Normal,
    Danger,
}

pub struct IconBtn {
    id: ElementId,
    icon: IconName,
    box_px: f32,
    icon_px: f32,
    chrome: IconBtnChrome,
    tone: IconBtnTone,
    disabled: bool,
    rotate_rad: Option<f32>,
    tooltip: Option<SharedString>,
    test_support: bool,
    on_click: Option<ClickCb>,
}

impl IconBtn {
    pub fn new(id: impl Into<ElementId>, icon: IconName) -> Self {
        Self {
            id: id.into(),
            icon,
            box_px: 26.0,
            icon_px: 13.0,
            chrome: IconBtnChrome::Ghost,
            tone: IconBtnTone::Normal,
            disabled: false,
            rotate_rad: None,
            tooltip: None,
            test_support: false,
            on_click: None,
        }
    }

    pub fn size_px(mut self, box_px: f32, icon_px: f32) -> Self {
        self.box_px = box_px;
        self.icon_px = icon_px;
        self
    }

    pub fn input_addon(mut self) -> Self {
        self.box_px = 34.0;
        self.icon_px = 14.0;
        self.chrome = IconBtnChrome::Addon;
        self
    }

    pub fn danger(mut self) -> Self {
        self.tone = IconBtnTone::Danger;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn rotate(mut self, rad: Option<f32>) -> Self {
        self.rotate_rad = rad;
        self
    }

    pub fn tooltip(mut self, tip: impl Into<SharedString>) -> Self {
        self.tooltip = Some(tip.into());
        self
    }

    pub fn test_support(mut self) -> Self {
        self.test_support = true;
        self
    }

    pub fn on_click(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(f));
        self
    }

    pub fn render(self, palette: RisukoPalette) -> AnyElement {
        self.render_dir(palette, false)
    }

    pub fn render_dir(self, palette: RisukoPalette, rtl: bool) -> AnyElement {
        let mut ic = rtl_icon(self.icon, rtl).size(px(self.icon_px));
        if let Some(rad) = self.rotate_rad {
            ic = ic.rotate(radians(rad));
        }
        let hover_fg = match self.tone {
            IconBtnTone::Danger => palette.danger,
            IconBtnTone::Normal => palette.text_1,
        };
        let aria_tip = self.tooltip.clone();
        let el = h_flex()
            .id(self.id)
            .w(px(self.box_px))
            .h(px(self.box_px))
            .rounded(px(6.))
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .when(self.chrome == IconBtnChrome::Addon, |el| {
                el.bg(palette.surface_1)
                    .border_1()
                    .border_color(palette.border)
            })
            .text_color(palette.text_2)
            .when_some(aria_tip, |el, tip| el.aria_label(tip))
            .when_some(self.tooltip, |el, tip| {
                el.tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                    .tooltip_show_delay(Duration::from_millis(300))
            })
            .when(self.disabled, |el| el.opacity(0.3))
            .when(!self.disabled, |el| {
                el.focusable()
                    .tab_stop(true)
                    .focus_visible(move |s| s.border_2().border_color(palette.primary))
                    .cursor_pointer()
                    .hover(move |s| s.bg(palette.surface_2).text_color(hover_fg))
                    .active(move |s| s.bg(palette.border).text_color(hover_fg))
                    .when_some(self.on_click, |el, cb| el.on_click(cb))
            })
            .child(ic);
        if self.test_support {
            el.test_support().into_any_element()
        } else {
            el.into_any_element()
        }
    }
}

pub struct SegTabItem {
    pub id: ElementId,
    pub label: SharedString,
    pub icon: Option<IconName>,
    pub test_support: bool,
    pub on_click: ClickCb,
}

impl SegTabItem {
    pub fn new(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            icon: None,
            test_support: false,
            on_click: Box::new(on_click),
        }
    }

    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn test_support(mut self) -> Self {
        self.test_support = true;
        self
    }
}

pub fn segmented_tabs(
    pill_id: &'static str,
    active_idx: usize,
    items: Vec<SegTabItem>,
    rtl: bool,
    palette: RisukoPalette,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let count = items.len().max(1);
    let mut row = h_flex()
        .relative()
        .w_full()
        .when(rtl, |el| el.flex_row_reverse())
        .child(
            segmented_pill_overlay(pill_id, active_idx, count, rtl, palette.card, window, cx)
                .rounded(px(5.))
                .border_1()
                .border_color(palette.border)
                .shadow_xs(),
        );
    for (idx, item) in items.into_iter().enumerate() {
        let active = idx == active_idx;
        let tab = h_flex()
            .id(item.id)
            .relative()
            .flex_1()
            .min_w_0()
            .h(px(28.))
            .px(px(4.))
            .gap(px(4.))
            .rounded(px(5.))
            .items_center()
            .justify_center()
            .focusable()
            .tab_stop(true)
            .focus_visible(move |s| s.border_2().border_color(palette.primary))
            .cursor_pointer()
            .text_size(sp(12.))
            .when(active, |el| el.font_semibold().text_color(palette.text_1))
            .when(!active, |el| {
                el.text_color(palette.text_2)
                    .hover(|s| s.text_color(palette.text_1))
                    .active(|s| s.opacity(0.8))
            })
            .on_click(item.on_click)
            .when_some(item.icon, |el, ic| {
                el.child(Icon::new(ic).size(px(13.)).flex_shrink_0())
            })
            .child(div().min_w_0().truncate().child(item.label));
        row = if item.test_support {
            row.child(tab.test_support())
        } else {
            row.child(tab)
        };
    }
    div()
        .p(px(3.))
        .rounded(px(8.))
        .bg(palette.surface_2)
        .border_1()
        .border_color(palette.border)
        .child(row)
}

pub fn chip_btn(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
    test_support: bool,
    palette: RisukoPalette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let el = h_flex()
        .id(id)
        .h(px(26.))
        .px(px(10.))
        .rounded(px(6.))
        .items_center()
        .focusable()
        .tab_stop(true)
        .focus_visible(move |s| s.border_2().border_color(palette.primary))
        .cursor_pointer()
        .text_size(sp(12.))
        .border_1()
        .when(active, |el| {
            el.bg(palette.primary_soft)
                .border_color(palette.primary_selected_border)
                .text_color(palette.primary)
                .font_medium()
                .active(|s| s.bg(palette.primary_soft_active))
        })
        .when(!active, |el| {
            el.bg(palette.surface_1)
                .border_color(palette.border)
                .text_color(palette.text_2)
                .hover(|s| s.bg(palette.surface_2).text_color(palette.text_1))
                .active(|s| s.bg(palette.border))
        })
        .on_click(on_click)
        .child(label.into());
    if test_support {
        el.test_support().into_any_element()
    } else {
        el.into_any_element()
    }
}

pub fn card_box(palette: RisukoPalette) -> Div {
    v_flex()
        .p(px(14.))
        .rounded(px(8.))
        .bg(palette.surface_1)
        .border_1()
        .border_color(palette.border)
}

pub fn pill_badge(text: impl Into<SharedString>, fg: Hsla, bg: Hsla) -> Div {
    div()
        .px(px(6.))
        .py(px(2.))
        .rounded(px(4.))
        .bg(bg)
        .border_1()
        .border_color(fg.opacity(0.22))
        .text_size(sp(10.))
        .font_medium()
        .text_color(fg)
        .child(text.into())
}

pub fn progress_bar(frac: f32, color: Hsla, height: f32, palette: RisukoPalette) -> Div {
    let pct = frac.clamp(0.0, 1.0);
    div()
        .w_full()
        .h(px(height))
        .rounded(px(height / 2.0))
        .bg(palette.surface_2)
        .overflow_hidden()
        .child(
            div()
                .h_full()
                .w(gpui_kit::relative(pct))
                .rounded(px(height / 2.0))
                .bg(color),
        )
}

pub fn smooth_progress_bar(
    id: impl Into<TransitionId>,
    frac: f32,
    color: Hsla,
    height: f32,
    palette: RisukoPalette,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let animated = smooth_f32(id, frac.clamp(0.0, 1.0), 200, window, cx);
    progress_bar(animated, color, height, palette)
}

pub fn field_label(label: impl Into<SharedString>, palette: RisukoPalette) -> Div {
    div()
        .text_size(sp(12.))
        .font_medium()
        .text_color(palette.text_2)
        .child(label.into())
}

pub fn field_box(
    label: impl Into<SharedString>,
    control: impl IntoElement,
    palette: RisukoPalette,
) -> Div {
    v_flex()
        .gap(px(5.))
        .child(field_label(label, palette))
        .child(control)
}

pub fn status_banner(text: impl Into<SharedString>, is_error: bool, palette: RisukoPalette) -> Div {
    let fg = if is_error {
        palette.danger
    } else {
        palette.primary
    };
    div()
        .px(px(10.))
        .py(px(7.))
        .rounded(px(6.))
        .bg(palette.surface_2)
        .border_1()
        .border_color(if is_error {
            palette.danger
        } else {
            palette.border
        })
        .text_size(sp(12.))
        .text_color(fg)
        .child(text.into())
}

pub fn page_header(
    title_id: &'static str,
    title: impl Into<SharedString>,
    badge: Option<AnyElement>,
    right: Option<AnyElement>,
    win_w: Pixels,
    palette: RisukoPalette,
    cx: &App,
) -> Div {
    let mx = if win_w < px(568.) { px(16.) } else { px(36.) };
    #[cfg(not(target_os = "macos"))]
    let pe = px(128.);
    #[cfg(target_os = "macos")]
    let pe = px(0.);
    h_flex()
        .flex_row_dir(cx)
        .mx(mx)
        .pt(px(8.))
        .pb(px(10.))
        .pe(pe, cx)
        .border_b_1()
        .border_color(palette.border)
        .items_center()
        .justify_between()
        .gap(px(12.))
        .child(
            h_flex()
                .flex_row_dir(cx)
                .items_center()
                .gap(px(8.))
                .min_w_0()
                .child(
                    div()
                        .id(title_id)
                        .text_size(sp(15.))
                        .font_semibold()
                        .text_color(palette.text_1)
                        .truncate()
                        .child(title.into())
                        .test_support(),
                )
                .when_some(badge, |el, b| el.child(b)),
        )
        .when_some(right, |el, r| el.child(r))
}

pub fn loading_overlay(
    show: bool,
    text: Option<SharedString>,
    id: &'static str,
    cx: &App,
) -> Option<AnyElement> {
    if !show {
        return None;
    }
    let fg = gpui_kit::rgb(0xf8fafc).into();
    Some(
        div()
            .id(id)
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(hsla(222.0 / 360.0, 0.47, 0.11, 0.4))
            .occlude()
            .child(
                v_flex()
                    .items_center()
                    .justify_center()
                    .gap(px(8.))
                    .child(spinning_icon(
                        IconName::LoaderCircle,
                        px(24.),
                        fg,
                        SharedString::from(format!("{id}-spin")),
                        cx,
                    ))
                    .when_some(text, |el, label| {
                        el.child(
                            div()
                                .max_w(px(220.))
                                .text_center()
                                .text_size(sp(12.))
                                .text_color(fg)
                                .child(label),
                        )
                    }),
            )
            .into_any_element(),
    )
}

pub struct ModalFrame {
    id: ElementId,
    width: Pixels,
    title: SharedString,
    icon_badge: Option<(IconName, Hsla, Hsla)>,
    header_extra: Option<AnyElement>,
    on_close: Option<(ElementId, ClickCb)>,
    body: AnyElement,
    footer: Option<AnyElement>,
    test_support: bool,
}

impl ModalFrame {
    pub fn new(
        id: impl Into<ElementId>,
        width: Pixels,
        title: impl Into<SharedString>,
        body: impl IntoElement,
    ) -> Self {
        Self {
            id: id.into(),
            width,
            title: title.into(),
            icon_badge: None,
            header_extra: None,
            on_close: None,
            body: body.into_any_element(),
            footer: None,
            test_support: false,
        }
    }

    pub fn icon_badge(mut self, icon: IconName, fg: Hsla, bg: Hsla) -> Self {
        self.icon_badge = Some((icon, fg, bg));
        self
    }

    pub fn warning_badge(self, palette: RisukoPalette) -> Self {
        self.icon_badge(
            IconName::TriangleAlert,
            palette.warning,
            palette.warning.opacity(0.12),
        )
    }

    pub fn header_extra(mut self, extra: impl IntoElement) -> Self {
        self.header_extra = Some(extra.into_any_element());
        self
    }

    pub fn closable(
        mut self,
        close_id: impl Into<ElementId>,
        on_close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_close = Some((close_id.into(), Box::new(on_close)));
        self
    }

    pub fn footer(mut self, footer: impl IntoElement) -> Self {
        self.footer = Some(footer.into_any_element());
        self
    }

    pub fn test_support(mut self) -> Self {
        self.test_support = true;
        self
    }

    pub fn render(self, palette: RisukoPalette) -> AnyElement {
        let el = v_flex()
            .id(self.id)
            .w(self.width)
            .max_w(px(760.))
            .rounded(px(10.))
            .bg(palette.popover)
            .border_1()
            .border_color(palette.border_strong)
            .shadow_xl()
            .p(px(20.))
            .gap(px(14.))
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(10.))
                            .min_w_0()
                            .when_some(self.icon_badge, |el, (icon, fg, bg)| {
                                el.child(
                                    h_flex()
                                        .size(px(34.))
                                        .rounded(px(7.))
                                        .bg(bg)
                                        .items_center()
                                        .justify_center()
                                        .flex_shrink_0()
                                        .child(Icon::new(icon).size(px(18.)).text_color(fg)),
                                )
                            })
                            .child(
                                div()
                                    .min_w_0()
                                    .text_size(sp(15.))
                                    .font_semibold()
                                    .text_color(palette.text_1)
                                    .child(self.title),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(6.))
                            .when_some(self.header_extra, |el, x| el.child(x))
                            .when_some(self.on_close, |el, (cid, cb)| {
                                el.child(
                                    IconBtn::new(cid, IconName::X)
                                        .size_px(24., 13.)
                                        .tooltip("Close")
                                        .on_click(cb)
                                        .render(palette),
                                )
                            }),
                    ),
            )
            .child(self.body)
            .when_some(self.footer, |el, f| {
                el.child(
                    h_flex()
                        .pt(px(8.))
                        .border_t_1()
                        .border_color(palette.border)
                        .justify_end()
                        .items_center()
                        .gap(px(8.))
                        .child(f),
                )
            });
        if self.test_support {
            el.test_support().into_any_element()
        } else {
            el.into_any_element()
        }
    }
}

pub struct DropdownOption {
    pub id: ElementId,
    pub label: SharedString,
    pub selected: bool,
    pub on_select: ClickCb,
}

pub struct DropdownSpec {
    pub btn_id: &'static str,
    pub label: SharedString,
    pub active: bool,
    pub open: bool,
    pub rtl: bool,
    pub sample: PresenceSample,
    pub min_w: f32,
}

pub fn dropdown_menu(
    spec: DropdownSpec,
    options: Vec<DropdownOption>,
    palette: RisukoPalette,
    on_toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let trigger = h_flex()
        .id(spec.btn_id)
        .when(spec.rtl, |el| el.flex_row_reverse())
        .h(px(26.))
        .px(px(8.))
        .gap(px(5.))
        .rounded(px(6.))
        .items_center()
        .focusable()
        .tab_stop(true)
        .focus_visible(move |s| s.border_2().border_color(palette.primary))
        .cursor_pointer()
        .text_size(sp(12.))
        .border_1()
        .when(spec.active || spec.open, |el| {
            el.bg(palette.primary_soft)
                .border_color(palette.primary_selected_border)
                .text_color(palette.primary)
                .active(|s| s.bg(palette.primary_soft_active))
        })
        .when(!spec.active && !spec.open, |el| {
            el.bg(palette.surface_1)
                .border_color(palette.border)
                .text_color(palette.text_2)
                .hover(|s| s.bg(palette.surface_2).text_color(palette.text_1))
                .active(|s| s.bg(palette.border))
        })
        .on_click(move |ev, window, cx| {
            cx.stop_propagation();
            on_toggle(ev, window, cx);
        })
        .child(spec.label)
        .child(Icon::new(IconName::ChevronDown).size(px(12.)));

    let menu = if spec.sample.should_render() {
        let p = spec.sample.progress.clamp(0.0, 1.0);
        let mut list = v_flex()
            .id(SharedString::from(format!("{}-menu", spec.btn_id)))
            .max_h(px(240.))
            .p(px(4.))
            .gap(px(2.));
        for opt in options {
            list = list.child(
                h_flex()
                    .id(opt.id)
                    .when(spec.rtl, |el| el.flex_row_reverse())
                    .h(px(26.))
                    .px(px(8.))
                    .gap(px(6.))
                    .rounded(px(5.))
                    .items_center()
                    .justify_between()
                    .cursor_pointer()
                    .text_size(sp(12.))
                    .when(opt.selected, |el| {
                        el.bg(palette.primary_soft)
                            .text_color(palette.primary)
                            .font_medium()
                    })
                    .when(!opt.selected, |el| {
                        el.text_color(palette.text_1)
                            .hover(|s| s.bg(palette.surface_2))
                    })
                    .on_click(opt.on_select)
                    .child(opt.label)
                    .when(opt.selected, |el| {
                        el.child(Icon::new(IconName::Check).size(px(12.)))
                    }),
            );
        }
        Some(
            div()
                .absolute()
                .top(px(30. - (1.0 - p) * 3.0))
                .when(!spec.rtl, |el| el.right_0())
                .when(spec.rtl, |el| el.left_0())
                .min_w(px(spec.min_w))
                .rounded(px(8.))
                .bg(palette.popover)
                .border_1()
                .border_color(palette.border_strong)
                .shadow(palette.shadow_2())
                .opacity(p)
                .occlude()
                .on_mouse_down(gpui_kit::MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation()
                })
                .child(list.overflow_y_scrollbar()),
        )
    } else {
        None
    };

    div()
        .relative()
        .child(trigger)
        .when_some(menu, |el, m| el.child(m))
}

pub struct ChartFrame {
    pub bounds: Bounds<Pixels>,
    pub width: f32,
    pub plot_top: Pixels,
    pub plot_top_off: f32,
    pub plot_h: f32,
}

impl ChartFrame {
    pub fn compute(bounds: Bounds<Pixels>, label_strip_h: f32) -> Self {
        let width = f32::from(bounds.size.width).max(1.0);
        let h = f32::from(bounds.size.height).max(1.0);
        let plot_top_off = 4.0;
        let plot_h = (h - plot_top_off - label_strip_h).max(1.0);
        Self {
            bounds,
            width,
            plot_top: bounds.origin.y + px(plot_top_off),
            plot_top_off,
            plot_h,
        }
    }

    pub fn paint_grid(&self, steps: &[f32], color: Hsla, window: &mut Window) {
        for &step in steps {
            let y = self.plot_top + px(self.plot_h * step);
            let mut grid = PathBuilder::stroke(px(1.)).dash_array(&[px(4.), px(3.)]);
            grid.move_to(point(self.bounds.origin.x, y));
            grid.line_to(point(self.bounds.origin.x + px(self.width), y));
            if let Ok(path) = grid.build() {
                window.paint_path(path, color);
            }
        }
    }

    pub fn paint_polyline(
        &self,
        values: &[u64],
        scale_max: u64,
        color: Hsla,
        dashed: bool,
        window: &mut Window,
    ) {
        if values.len() < 2 {
            return;
        }
        let mut pb = PathBuilder::stroke(px(1.75));
        if dashed {
            pb = pb.dash_array(&[px(5.), px(3.)]);
        }
        let denom = (values.len() - 1) as f32;
        let max_f = scale_max.max(1) as f32;
        for (i, &val) in values.iter().enumerate() {
            let x = self.bounds.origin.x + px(self.width * (i as f32 / denom));
            let norm = (val as f32 / max_f).clamp(0.0, 1.0);
            let y = self.plot_top + px(self.plot_h - norm * (self.plot_h - 4.0) - 2.0);
            if i == 0 {
                pb.move_to(point(x, y));
            } else {
                pb.line_to(point(x, y));
            }
        }
        if let Ok(path) = pb.build() {
            window.paint_path(path, color);
        }
    }

    pub fn paint_x_axis(
        &self,
        centers: &[f32],
        labels: &[String],
        color: Hsla,
        window: &mut Window,
        cx: &mut App,
    ) {
        let mut shaped: Vec<ShapedLine> = Vec::with_capacity(labels.len());
        let mut widths: Vec<f32> = Vec::with_capacity(labels.len());
        let mut refs: Vec<&str> = Vec::with_capacity(labels.len());
        let label_px = px(10.5 * font_scale(cx));
        for label in labels {
            let line = shape_axis_label(label, label_px, color, window);
            widths.push(f32::from(line.width));
            shaped.push(line);
            refs.push(label.as_str());
        }
        let visible = select_axis_labels(centers, &widths, &refs, self.width, 8.0);
        let label_y = self.plot_top + px(self.plot_h + 7.0);
        for (idx, left) in visible {
            if let Some(line) = shaped.get(idx) {
                let _ = line.paint(
                    point(self.bounds.origin.x + px(left), label_y),
                    px(14.),
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
            }
        }
    }
}

pub fn shape_axis_label(
    text: &str,
    font_size: Pixels,
    color: Hsla,
    window: &mut Window,
) -> ShapedLine {
    let s = SharedString::from(text.to_string());
    let run = TextRun {
        len: s.len(),
        font: window.text_style().font(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window.text_system().shape_line(s, font_size, &[run], None)
}

pub fn speed_line_chart(
    dl_hist: &[u64],
    ul_hist: &[u64],
    dl_color: Hsla,
    ul_color: Hsla,
    grid_color: Hsla,
    height: Pixels,
) -> Div {
    let scale_max = dl_hist
        .iter()
        .chain(ul_hist.iter())
        .copied()
        .max()
        .unwrap_or(0)
        .max(1024);
    let dl_pts = if dl_hist.len() >= 2 {
        dl_hist.to_vec()
    } else {
        vec![0, 0]
    };
    let ul_pts = if ul_hist.len() >= 2 {
        ul_hist.to_vec()
    } else {
        vec![0, 0]
    };
    div().w_full().h(height).child(
        canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let frame = ChartFrame::compute(bounds, 0.0);
                frame.paint_grid(&[0.0, 0.5, 1.0], grid_color, window);
                frame.paint_polyline(&ul_pts, scale_max, ul_color, false, window);
                frame.paint_polyline(&dl_pts, scale_max, dl_color, false, window);
            },
        )
        .size_full(),
    )
}
