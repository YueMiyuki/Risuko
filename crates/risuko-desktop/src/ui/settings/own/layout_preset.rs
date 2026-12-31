use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    div, px, relative, App, Context, Div, InteractiveElement as _, IntoElement, ParentElement as _,
    Pixels, Render, Styled as _, TestSupportExt as _, Window,
};
use risuko_core::settings::Setting;

use super::theme::preview::tile;
use crate::ui::kit::{Row, TextStyle as _};
use crate::ui::paragraph::paragraph;
use crate::ui::prefs::LayoutPreset;
use crate::ui::settings::change;
use crate::ui::shared::{prefs, tr};
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::Palette;

const PREVIEW: (f32, f32) = (132., 82.);
const PICTURE: Pixels = px(3.);

pub struct LayoutPresetPicker {
    setting: &'static Setting,
}

impl LayoutPresetPicker {
    pub fn new(setting: &'static Setting, _: &mut Window, _: &mut Context<Self>) -> Self {
        Self { setting }
    }
}

fn bar(share: f32, height: f32, color: gpui_kit::Hsla) -> Div {
    div()
        .h(px(height))
        .w(relative(share))
        .rounded(px(2.))
        .bg(color)
}

fn default_preview(p: &Palette, cx: &App) -> Div {
    let (width, height) = PREVIEW;
    let brand = h_flex()
        .flex_row_dir(cx)
        .items_center()
        .gap(px(3.))
        .child(div().size(px(5.)).rounded_full().bg(p.primary))
        .child(bar(0.55, 3., p.text_2));
    let nav = v_flex()
        .gap(px(3.))
        .child(bar(1., 5., p.primary))
        .child(bar(1., 4., p.fill_hover))
        .child(bar(0.75, 3., p.text_3.opacity(0.6)))
        .child(bar(0.85, 3., p.text_3.opacity(0.6)));
    let corner = h_flex()
        .flex_row_dir(cx)
        .justify_between()
        .children((0..4).map(|_| div().size(px(4.)).rounded(px(1.)).bg(p.text_3.opacity(0.6))));
    let side = v_flex()
        .w(relative(0.24))
        .h_full()
        .p(inset::CHIP)
        .justify_between()
        .rounded_s(PICTURE, cx)
        .bg(p.surface_1)
        .child(v_flex().gap(gap::BOUND).child(brand).child(nav))
        .child(corner);
    let header = h_flex()
        .flex_row_dir(cx)
        .justify_between()
        .items_center()
        .child(bar(0.26, 4., p.text_1))
        .child(div().w(px(24.)).h(px(5.)).rounded(px(2.)).bg(p.fill));
    let row = |progress: Option<f32>| {
        h_flex()
            .flex_row_dir(cx)
            .items_center()
            .gap(gap::BOUND)
            .child(div().size(px(10.)).rounded(px(2.)).bg(p.fill))
            .child(
                v_flex()
                    .flex_1()
                    .gap(px(2.))
                    .child(bar(0.65, 3., p.text_2))
                    .children(progress.map(|share| bar(share, 2., p.primary)))
                    .child(bar(0.45, 2., p.text_3.opacity(0.6))),
            )
    };
    let main = v_flex()
        .flex_1()
        .min_w_0()
        .h_full()
        .p(px(6.))
        .gap(px(6.))
        .child(header)
        .child(row(Some(0.7)))
        .child(row(None))
        .child(row(None));
    h_flex()
        .flex_row_dir(cx)
        .w(px(width))
        .h(px(height))
        .rounded(PICTURE)
        .bg(p.bg)
        .child(side)
        .child(main)
}

fn classic_preview_sidebar(p: &Palette, cx: &App) -> Div {
    let brand = h_flex()
        .flex_row_dir(cx)
        .items_center()
        .gap(px(3.))
        .child(div().size(px(5.)).rounded_full().bg(p.primary))
        .child(bar(0.6, 3., p.text_2));
    let nav = v_flex()
        .gap(px(3.))
        .child(bar(1., 5., p.primary))
        .child(div().h(px(5.)).w_full().rounded(px(2.)).bg(p.primary_soft))
        .child(bar(0.8, 3., p.text_3.opacity(0.6)));
    let speed = div()
        .h(px(7.))
        .w_full()
        .rounded(px(2.))
        .bg(p.bg)
        .border_1()
        .border_color(p.border);
    let bottom = v_flex()
        .gap(px(3.))
        .child(speed)
        .child(bar(0.75, 2.5, p.text_3.opacity(0.6)))
        .child(bar(0.6, 2.5, p.text_3.opacity(0.6)));
    v_flex()
        .w(relative(0.28))
        .h_full()
        .p(inset::CHIP)
        .justify_between()
        .rounded_s(PICTURE, cx)
        .bg(p.surface_1)
        .border_e(px(1.), cx)
        .border_color(p.border)
        .child(v_flex().gap(gap::BOUND).child(brand).child(nav))
        .child(bottom)
}

fn classic_preview(p: &Palette, cx: &App) -> Div {
    let (width, height) = PREVIEW;
    let header = h_flex()
        .flex_row_dir(cx)
        .justify_between()
        .items_center()
        .pb(px(3.))
        .border_b_1()
        .border_color(p.border)
        .child(bar(0.22, 4., p.text_1))
        .child(bar(0.32, 4., p.surface_2));
    let toolbar = h_flex()
        .flex_row_dir(cx)
        .justify_between()
        .items_center()
        .child(div().w(px(28.)).h(px(5.)).rounded(px(2.)).bg(p.fill))
        .child(
            h_flex()
                .flex_row_dir(cx)
                .gap(px(3.))
                .child(div().w(px(14.)).h(px(5.)).rounded(px(2.)).bg(p.surface_2))
                .child(div().w(px(14.)).h(px(5.)).rounded(px(2.)).bg(p.surface_2)),
        );
    let card = |fill: f32, dot: gpui_kit::Hsla| {
        v_flex()
            .w_full()
            .p(inset::CHIP)
            .gap(px(3.))
            .rounded(px(3.))
            .bg(p.surface_1)
            .border_1()
            .border_color(p.border)
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .items_center()
                    .gap(px(3.))
                    .child(div().size(px(3.)).rounded_full().bg(dot))
                    .child(bar(0.6, 2.5, p.text_2)),
            )
            .child(bar(fill, 2., p.primary))
    };
    let pager = h_flex()
        .flex_row_dir(cx)
        .pt(px(3.))
        .border_t_1()
        .border_color(p.border)
        .justify_center()
        .gap(gap::BOUND)
        .child(div().w(px(10.)).h(px(3.)).rounded(px(1.)).bg(p.surface_2))
        .child(
            div()
                .w(px(8.))
                .h(px(3.))
                .rounded(px(1.))
                .bg(p.text_3.opacity(0.6)),
        )
        .child(div().w(px(10.)).h(px(3.)).rounded(px(1.)).bg(p.surface_2));
    let main = v_flex()
        .flex_1()
        .min_w_0()
        .h_full()
        .p(px(5.))
        .justify_between()
        .child(
            v_flex()
                .gap(gap::BOUND)
                .child(header)
                .child(toolbar)
                .child(card(1., p.success))
                .child(card(0.6, p.primary)),
        )
        .child(pager);
    h_flex()
        .flex_row_dir(cx)
        .w(px(width))
        .h(px(height))
        .rounded(PICTURE)
        .bg(p.bg)
        .child(classic_preview_sidebar(p, cx))
        .child(main)
}

impl Render for LayoutPresetPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::current(cx);
        let active = prefs(cx).ui_layout().preset();
        let (width, _) = PREVIEW;
        let pick = |preset: LayoutPreset| {
            move |_: &gpui_kit::ClickEvent, _: &mut Window, cx: &mut App| {
                change(preset.patch(), cx);
            }
        };
        let default_tile = tile(
            "layout-preset-default",
            tr("preferences.layout-preset-default", cx),
            active == LayoutPreset::Default,
            width,
            default_preview(&p, cx),
            pick(LayoutPreset::Default),
            cx,
        );
        let classic_tile = tile(
            "layout-preset-classic",
            tr("preferences.layout-preset-classic", cx),
            active == LayoutPreset::Classic,
            width,
            classic_preview(&p, cx),
            pick(LayoutPreset::Classic),
            cx,
        );
        let tiles = h_flex()
            .flex_row_dir(cx)
            .flex_wrap()
            .items_start()
            .gap(gap::SECTION)
            .child(default_tile)
            .child(classic_tile);
        let custom_note = (active == LayoutPreset::Custom).then(|| {
            div()
                .id("layout-preset-custom-note")
                .note(&p)
                .child(paragraph(tr("preferences.layout-preset-custom-hint", cx)))
                .test_support()
        });
        let body = v_flex()
            .w_full()
            .gap(gap::PEER)
            .child(tiles)
            .children(custom_note);
        Row::new(tr(self.setting.label, cx)).below(body)
    }
}
