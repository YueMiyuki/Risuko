use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, point, px, relative, App, BoxShadow, Context, Div, Hsla, InteractiveElement as _,
    ParentElement as _, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Toggled, Window,
};
use risuko_core::i18n::I18n;
use risuko_core::theme::{DarkColorScheme, LightColorScheme};
use serde_json::json;

use crate::ui::control_select;
use crate::ui::theme::{font_family_for_pref, sp, RisukoPalette};
use crate::ui::widgets::{segmented_tabs, SegTabItem};

use super::helpers::{
    cfg_bool, cfg_str, checkbox_row, section_card, section_card_full, SectionHeaderSpec,
};
use super::PreferencesView;

#[derive(Clone, Copy)]
struct PreviewPalette {
    bg: Hsla,
    side: Hsla,
    bar: Hsla,
    divider: Hsla,
    accent: Hsla,
}

impl PreviewPalette {
    fn from_palette(p: RisukoPalette) -> Self {
        Self {
            bg: p.bg,
            side: p.surface_1,
            bar: p.border_strong,
            divider: p.border,
            accent: p.primary,
        }
    }
}

struct ThemePreviewSpec {
    mode: &'static str,
    active: bool,
    group_id: &'static str,
    light_scheme: LightColorScheme,
    dark_scheme: DarkColorScheme,
    rtl: bool,
}

struct SchemeTileSpec {
    tile_id: SharedString,
    config_key: &'static str,
    scheme_id: &'static str,
    label: String,
    active: bool,
    sample: RisukoPalette,
}

#[derive(Clone, Copy)]
enum PreviewCorners {
    Full,
    StartHalf,
    EndHalf,
}

fn round_start_corners(el: Div, r: gpui_kit::Pixels, rtl: bool) -> Div {
    if rtl {
        el.rounded_tr(r).rounded_br(r)
    } else {
        el.rounded_tl(r).rounded_bl(r)
    }
}

fn round_end_corners(el: Div, r: gpui_kit::Pixels, rtl: bool) -> Div {
    if rtl {
        el.rounded_tl(r).rounded_bl(r)
    } else {
        el.rounded_tr(r).rounded_br(r)
    }
}

fn render_preview_shell(
    c: PreviewPalette,
    split: bool,
    corners: PreviewCorners,
    rtl: bool,
    cx: &App,
) -> Div {
    let inner_r = px(4.);
    let round_start = matches!(corners, PreviewCorners::Full | PreviewCorners::StartHalf);
    let round_end = matches!(corners, PreviewCorners::Full | PreviewCorners::EndHalf);
    let bar_widths: &[f32] = if split {
        &[1.0, 0.75]
    } else {
        &[1.0, 0.75, 0.85]
    };
    let mut side = v_flex()
        .w(relative(0.22))
        .flex_shrink_0()
        .h_full()
        .px(px(3.))
        .py(px(5.))
        .gap(px(3.))
        .bg(c.side)
        .border_e(px(1.), cx)
        .border_color(c.divider)
        .when(round_start, |el| round_start_corners(el, inner_r, rtl));
    for &w in bar_widths {
        side = side.child(div().h(px(3.)).w(relative(w)).rounded(px(2.)).bg(c.bar));
    }

    let row_count = if split { 2 } else { 3 };
    let mut main = v_flex()
        .flex_1()
        .min_w_0()
        .h_full()
        .px(px(5.))
        .pt(px(6.))
        .when(round_end, |el| round_end_corners(el, inner_r, rtl));
    for idx in 0..row_count {
        main = main.child(
            div()
                .relative()
                .w_full()
                .h(px(12.))
                .border_b_1()
                .border_color(c.divider)
                .when(idx == 0, |row| {
                    row.child(
                        div()
                            .absolute()
                            .bottom_0()
                            .when(!rtl, |el| el.left_0())
                            .when(rtl, |el| el.right_0())
                            .w(relative(0.62))
                            .h(px(2.))
                            .rounded(px(1.))
                            .bg(c.accent),
                    )
                }),
        );
    }

    h_flex()
        .flex_row_dir(cx)
        .flex_1()
        .min_w_0()
        .h_full()
        .bg(c.bg)
        .when(round_start, |el| round_start_corners(el, inner_r, rtl))
        .when(round_end, |el| round_end_corners(el, inner_r, rtl))
        .child(side)
        .child(main)
}

fn render_theme_preview(spec: ThemePreviewSpec, palette: RisukoPalette, cx: &App) -> Div {
    let light_preview = PreviewPalette::from_palette(RisukoPalette::from_light(spec.light_scheme));
    let dark_preview = PreviewPalette::from_palette(RisukoPalette::from_dark(spec.dark_scheme));
    let box_el = h_flex()
        .flex_row_dir(cx)
        .w(px(88.))
        .h(px(56.))
        .rounded(px(6.))
        .border_2()
        .overflow_hidden()
        .border_color(if spec.active {
            palette.primary
        } else {
            palette.border_strong
        })
        .when(spec.active, |el| {
            el.shadow(vec![BoxShadow {
                color: palette.primary_soft,
                offset: point(px(0.), px(0.)),
                blur_radius: px(0.),
                spread_radius: px(3.),
                inset: false,
            }])
        })
        .when(!spec.active, |el| {
            el.group_hover(spec.group_id, |s| {
                s.border_color(palette.primary.opacity(0.5))
            })
        });
    match spec.mode {
        "light" => box_el.child(render_preview_shell(
            light_preview,
            false,
            PreviewCorners::Full,
            spec.rtl,
            cx,
        )),
        "dark" => box_el.child(render_preview_shell(
            dark_preview,
            false,
            PreviewCorners::Full,
            spec.rtl,
            cx,
        )),
        _ => box_el
            .child(render_preview_shell(
                light_preview,
                true,
                PreviewCorners::StartHalf,
                spec.rtl,
                cx,
            ))
            .child(render_preview_shell(
                dark_preview,
                true,
                PreviewCorners::EndHalf,
                spec.rtl,
                cx,
            )),
    }
}

impl PreferencesView {
    pub(super) fn render_appearance_tab(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        rtl: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Div> {
        vec![
            self.render_theme_section(t, palette, rtl, cx),
            self.render_typography_section(t, palette, rtl, window, cx),
            self.render_task_list_style_section(t, palette, rtl, window, cx),
            self.render_window_section(t, palette, cx),
        ]
    }

    fn render_theme_section(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        rtl: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let cur_theme = cfg_str(&self.config, "theme", "auto");
        let cur_light =
            LightColorScheme::parse(&cfg_str(&self.config, "color-scheme-light", "default"));
        let cur_dark =
            DarkColorScheme::parse(&cfg_str(&self.config, "color-scheme-dark", "default"));
        let cards = [
            ("auto", "theme-card-auto", t.t("preferences.theme-auto")),
            ("light", "theme-card-light", t.t("preferences.theme-light")),
            ("dark", "theme-card-dark", t.t("preferences.theme-dark")),
        ];
        let mut row = h_flex()
            .flex_row_dir(cx)
            .w_full()
            .justify_center()
            .gap(px(16.));
        for (val, id, label) in cards {
            let active = cur_theme == val;
            let val_s = val.to_string();
            let spec = ThemePreviewSpec {
                mode: val,
                active,
                group_id: id,
                light_scheme: cur_light,
                dark_scheme: cur_dark,
                rtl,
            };
            let card = v_flex()
                .id(id)
                .group(id)
                .items_center()
                .cursor_pointer()
                .on_click(cx.listener(move |v, _, w, cx| {
                    v.save_immediate_patch(json!({ "theme": val_s }), w, cx);
                }))
                .child(render_theme_preview(spec, palette, cx))
                .child(
                    div()
                        .mt(px(8.))
                        .text_size(sp(12.))
                        .when(active, |el| el.font_semibold().text_color(palette.primary))
                        .when(!active, |el| el.font_medium().text_color(palette.text_2))
                        .child(label),
                )
                .test_support();
            row = row.child(card);
        }
        let scheme_picker = match cur_theme.as_str() {
            "light" => self.render_light_scheme_picker(cur_light, t, palette, cx),
            "dark" => self.render_dark_scheme_picker(cur_dark, t, palette, cx),
            _ => v_flex()
                .w_full()
                .gap(px(12.))
                .child(self.render_light_scheme_picker(cur_light, t, palette, cx))
                .child(self.render_dark_scheme_picker(cur_dark, t, palette, cx)),
        };
        let body = v_flex().w_full().gap(px(14.)).child(row).child(
            div()
                .w_full()
                .border_t_1()
                .border_color(palette.border)
                .pt(px(14.))
                .child(scheme_picker),
        );
        section_card_full(
            SectionHeaderSpec {
                icon: IconName::Palette,
                title: t.t("preferences.appearance-theme"),
                subtitle: None,
                highlighted: self.is_highlighted("preferences.appearance-theme"),
                action: None,
            },
            body,
            palette,
            cx,
        )
    }

    fn render_scheme_tile(
        &self,
        spec: SchemeTileSpec,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> impl gpui_kit::IntoElement {
        let swatch = h_flex()
            .items_center()
            .gap(px(3.))
            .px(px(5.))
            .py(px(3.))
            .rounded(px(4.))
            .bg(spec.sample.bg)
            .border_1()
            .border_color(spec.sample.border_strong)
            .child(div().size(px(8.)).rounded_full().bg(spec.sample.primary))
            .child(
                div()
                    .size(px(8.))
                    .rounded_full()
                    .bg(spec.sample.status_seeding),
            )
            .child(div().size(px(8.)).rounded_full().bg(spec.sample.success));
        let config_key = spec.config_key;
        let scheme_id = spec.scheme_id;
        h_flex()
            .id(spec.tile_id)
            .flex_row_dir(cx)
            .items_center()
            .gap(px(8.))
            .px(px(10.))
            .py(px(7.))
            .rounded(px(6.))
            .border_1()
            .cursor_pointer()
            .focusable()
            .tab_stop(true)
            .role(Role::RadioButton)
            .aria_label(spec.label.clone())
            .aria_toggled(if spec.active {
                Toggled::True
            } else {
                Toggled::False
            })
            .when(spec.active, |el| {
                el.border_color(palette.primary)
                    .bg(palette.primary_soft)
                    .text_color(palette.primary)
                    .font_semibold()
            })
            .when(!spec.active, |el| {
                el.border_color(palette.border)
                    .bg(palette.surface_1)
                    .text_color(palette.text_1)
                    .hover(move |s| s.bg(palette.surface_2).border_color(palette.border_strong))
            })
            .focus_visible(move |s| s.border_color(palette.primary))
            .on_click(cx.listener(move |v, _, w, cx| {
                v.save_immediate_patch(json!({ config_key: scheme_id }), w, cx);
            }))
            .child(swatch)
            .child(
                div()
                    .text_size(sp(12.))
                    .whitespace_nowrap()
                    .child(spec.label),
            )
            .test_support()
    }

    fn render_scheme_picker_group(
        &self,
        title: String,
        specs: impl IntoIterator<Item = SchemeTileSpec>,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut tiles = h_flex().flex_row_dir(cx).flex_wrap().w_full().gap(px(8.));
        for spec in specs {
            tiles = tiles.child(self.render_scheme_tile(spec, palette, cx));
        }
        v_flex()
            .w_full()
            .gap(px(10.))
            .child(
                div()
                    .text_size(sp(12.))
                    .font_medium()
                    .text_color(palette.text_2)
                    .child(title),
            )
            .child(tiles)
    }

    fn render_light_scheme_picker(
        &self,
        cur_light: LightColorScheme,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let specs = LightColorScheme::ALL.into_iter().map(|scheme| {
            let scheme_id = scheme.id();
            SchemeTileSpec {
                tile_id: SharedString::from(format!("color-scheme-light-{scheme_id}")),
                config_key: "color-scheme-light",
                scheme_id,
                label: scheme
                    .label()
                    .map(str::to_string)
                    .unwrap_or_else(|| t.t("preferences.color-scheme-default")),
                active: cur_light == scheme,
                sample: RisukoPalette::from_light(scheme),
            }
        });
        self.render_scheme_picker_group(t.t("preferences.color-scheme-light"), specs, palette, cx)
    }

    fn render_dark_scheme_picker(
        &self,
        cur_dark: DarkColorScheme,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let specs = DarkColorScheme::ALL.into_iter().map(|scheme| {
            let scheme_id = scheme.id();
            SchemeTileSpec {
                tile_id: SharedString::from(format!("color-scheme-dark-{scheme_id}")),
                config_key: "color-scheme-dark",
                scheme_id,
                label: scheme
                    .label()
                    .map(str::to_string)
                    .unwrap_or_else(|| t.t("preferences.color-scheme-default")),
                active: cur_dark == scheme,
                sample: RisukoPalette::from_dark(scheme),
            }
        });
        self.render_scheme_picker_group(t.t("preferences.color-scheme-dark"), specs, palette, cx)
    }

    fn render_font_row(
        &self,
        cur_font: &str,
        t: &I18n,
        palette: RisukoPalette,
        cx: &App,
    ) -> gpui_kit::Stateful<Div> {
        h_flex()
            .id("pref-font-row")
            .flex_row_dir(cx)
            .w_full()
            .items_center()
            .justify_between()
            .gap(px(14.))
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        div()
                            .whitespace_nowrap()
                            .text_size(sp(12.))
                            .font_medium()
                            .text_color(palette.text_2)
                            .child(t.t("preferences.font-family")),
                    )
                    .child(
                        div()
                            .id("pref-font-select")
                            .w(px(136.))
                            .flex_shrink_0()
                            .test_support()
                            .child(control_select(&self.basic_selects.font_family)),
                    ),
            )
            .child(
                h_flex()
                    .id("pref-font-sample")
                    .flex_1()
                    .min_w_0()
                    .h(px(34.))
                    .items_center()
                    .px(px(10.))
                    .rounded(px(6.))
                    .bg(palette.surface_2)
                    .border_1()
                    .border_color(palette.border)
                    .font_family(font_family_for_pref(cur_font))
                    .text_size(sp(13.))
                    .text_color(palette.text_2)
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .child(t.t("preferences.font-family-sample")),
                    )
                    .test_support(),
            )
    }

    fn render_typography_section(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        rtl: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let cur_font = cfg_str(&self.config, "font-family", "system");
        let cur_size = cfg_str(&self.config, "font-size", "default");
        let sizes = [
            ("small", t.t("preferences.font-size-small")),
            ("default", t.t("preferences.font-size-default")),
            ("large", t.t("preferences.font-size-large")),
            (
                "extra-large",
                t.t("preferences.font-size-extra-large-short"),
            ),
        ];
        let active_sz_idx = sizes.iter().position(|(k, _)| *k == cur_size).unwrap_or(1);
        let size_items: Vec<SegTabItem> = sizes
            .into_iter()
            .map(|(val, label)| {
                let v_s = val.to_string();
                SegTabItem::new(
                    SharedString::from(format!("font-sz-{val}")),
                    label,
                    cx.listener(move |v, _, w, cx| {
                        v.save_immediate_patch(json!({ "font-size": v_s }), w, cx);
                    }),
                )
            })
            .collect();

        let font_row = self.render_font_row(&cur_font, t, palette, cx);

        let size_block = h_flex()
            .flex_row_dir(cx)
            .w_full()
            .items_center()
            .justify_between()
            .gap(px(14.))
            .child(
                div()
                    .text_size(sp(12.))
                    .font_medium()
                    .text_color(palette.text_2)
                    .child(t.t("preferences.font-size")),
            )
            .child(div().w(px(280.)).flex_shrink_0().child(segmented_tabs(
                "pref-font-size-pill",
                active_sz_idx,
                size_items,
                rtl,
                palette,
                window,
                cx,
            )));

        section_card(
            SectionHeaderSpec {
                icon: IconName::SlidersHorizontal,
                title: t.t("preferences.appearance-typography"),
                subtitle: None,
                highlighted: self.is_highlighted("preferences.font-family")
                    || self.is_highlighted("preferences.font-size"),
                action: None,
            },
            v_flex()
                .w_full()
                .gap(px(12.))
                .child(font_row)
                .child(size_block),
            palette,
            cx,
        )
    }

    fn render_task_list_style_section(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        rtl: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let style = cfg_str(&self.config, "task-list-style", "compact");
        let active_idx = usize::from(style == "card");
        let items = vec![
            SegTabItem::new(
                "task-style-compact",
                t.t("preferences.task-list-style-compact"),
                cx.listener(|v, _, w, cx| {
                    v.save_immediate_patch(json!({ "task-list-style": "compact" }), w, cx);
                }),
            )
            .icon(IconName::Rows3),
            SegTabItem::new(
                "task-style-card",
                t.t("preferences.task-list-style-card"),
                cx.listener(|v, _, w, cx| {
                    v.save_immediate_patch(json!({ "task-list-style": "card" }), w, cx);
                }),
            )
            .icon(IconName::LayoutGrid),
        ];
        let body = div().w(px(280.)).child(segmented_tabs(
            "pref-task-style-pill",
            active_idx,
            items,
            rtl,
            palette,
            window,
            cx,
        ));
        section_card(
            SectionHeaderSpec {
                icon: IconName::LayoutList,
                title: t.t("preferences.task-list-style"),
                subtitle: Some(t.t("preferences.task-list-style-description")),
                highlighted: self.is_highlighted("preferences.task-list-style"),
                action: None,
            },
            body,
            palette,
            cx,
        )
    }

    fn render_window_section(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let sidebar_collapsed = cfg_bool(&self.config, "sidebar-collapsed", false);
        let refresh_in_bg = cfg_bool(&self.config, "refresh-in-background", false);
        let mut body = v_flex()
            .w_full()
            .gap(px(6.))
            .child(checkbox_row(
                "sw-sidebar-collapsed",
                t.t("preferences.sidebar-collapsed"),
                Some(t.t("preferences.sidebar-collapsed-description")),
                sidebar_collapsed,
                palette,
                cx,
                cx.listener(|v, val: &bool, w, cx| {
                    v.save_immediate_patch(json!({ "sidebar-collapsed": *val }), w, cx);
                }),
            ))
            .child(checkbox_row(
                "sw-refresh-in-background",
                t.t("preferences.refresh-in-background"),
                Some(t.t("preferences.refresh-in-background-description")),
                refresh_in_bg,
                palette,
                cx,
                cx.listener(|v, val: &bool, w, cx| {
                    v.save_immediate_patch(json!({ "refresh-in-background": *val }), w, cx);
                }),
            ));

        #[cfg(not(target_os = "macos"))]
        {
            let hide_menu = cfg_bool(&self.config, "hide-app-menu", true);
            body = body.child(checkbox_row(
                "sw-hide-app-menu",
                t.t("preferences.hide-app-menu"),
                None,
                hide_menu,
                palette,
                cx,
                cx.listener(|v, val: &bool, w, cx| {
                    v.save_immediate_patch(json!({ "hide-app-menu": *val }), w, cx);
                }),
            ));
        }

        #[cfg(target_os = "macos")]
        {
            let speedometer = cfg_bool(&self.config, "tray-speedometer", true);
            body = body.child(checkbox_row(
                "sw-tray-speedometer",
                t.t("preferences.tray-speedometer"),
                None,
                speedometer,
                palette,
                cx,
                cx.listener(|v, val: &bool, w, cx| {
                    v.save_immediate_patch(json!({ "tray-speedometer": *val }), w, cx);
                }),
            ));
        }

        section_card(
            SectionHeaderSpec {
                icon: IconName::Monitor,
                title: t.t("preferences.appearance-window"),
                subtitle: None,
                highlighted: self.is_highlighted("preferences.appearance-window")
                    || self.is_highlighted("preferences.sidebar-collapsed")
                    || self.is_highlighted("preferences.refresh-in-background")
                    || self.is_highlighted("preferences.hide-app-menu")
                    || self.is_highlighted("preferences.tray-speedometer"),
                action: None,
            },
            body,
            palette,
            cx,
        )
    }
}
