use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::color_picker::{ColorPickerEvent, ColorPickerState, ColorSelect};
use gpui_kit::component::{h_flex, v_flex, Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, point, px, relative, rgb, App, AppContext as _, BoxShadow, Context, Div, Entity, Hsla,
    InteractiveElement as _, ParentElement as _, Rgba, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _, Toggled,
    Window,
};
use risuko_core::i18n::I18n;
use risuko_core::theme::{
    ActiveColorScheme, BuiltInColorScheme, ColorRole, CustomColorScheme, DarkColorScheme,
    LightColorScheme, SchemeName, SchemePolarity, CUSTOM_SCHEME_ID,
};
use serde_json::{json, Map, Value};
use std::time::Duration;

use crate::ui::control_select;
use crate::ui::model::SidebarLayout;
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{apply_risuko_theme, font_family_for_pref, sp, RisukoPalette};
use crate::ui::widgets::{chip_btn, segmented_tabs, SegTabItem};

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
    light_scheme: ActiveColorScheme,
    dark_scheme: ActiveColorScheme,
    rtl: bool,
}

struct SchemeTileSpec {
    tile_id: SharedString,
    patch: Value,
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
        .px(inset::CHIP)
        .py(inset::CHIP)
        .gap(gap::BOUND)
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
        .px(inset::CHIP)
        .pt(inset::CONTROL)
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
    let light_preview = PreviewPalette::from_palette(RisukoPalette::from_active(spec.light_scheme));
    let dark_preview = PreviewPalette::from_palette(RisukoPalette::from_active(spec.dark_scheme));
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
            self.render_theme_section(t, palette, rtl, window, cx),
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
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let cur_theme = cfg_str(&self.config, "theme", "auto");
        let cur_light = SchemePolarity::Light.active_from_config(&self.config);
        let cur_dark = SchemePolarity::Dark.active_from_config(&self.config);
        let cards = [
            ("auto", "theme-card-auto", t.t("preferences.theme-auto")),
            ("light", "theme-card-light", t.t("preferences.theme-light")),
            ("dark", "theme-card-dark", t.t("preferences.theme-dark")),
        ];
        let mut row = h_flex()
            .flex_row_dir(cx)
            .w_full()
            .justify_center()
            .gap(gap::SECTION);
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
                        .mt(gap::PEER)
                        .text_size(sp(12.))
                        .when(active, |el| el.font_semibold().text_color(palette.primary))
                        .when(!active, |el| el.font_medium().text_color(palette.text_2))
                        .child(label),
                )
                .test_support();
            row = row.child(card);
        }
        let scheme_picker = match cur_theme.as_str() {
            "light" => {
                self.render_scheme_picker(SchemePolarity::Light, cur_light, t, palette, window, cx)
            }
            "dark" => {
                self.render_scheme_picker(SchemePolarity::Dark, cur_dark, t, palette, window, cx)
            }
            _ => v_flex()
                .w_full()
                .gap(gap::GROUP)
                .child(self.render_scheme_picker(
                    SchemePolarity::Light,
                    cur_light,
                    t,
                    palette,
                    window,
                    cx,
                ))
                .child(self.render_scheme_picker(
                    SchemePolarity::Dark,
                    cur_dark,
                    t,
                    palette,
                    window,
                    cx,
                )),
        };
        let body = v_flex().w_full().gap(gap::SECTION).child(row).child(
            div()
                .w_full()
                .border_t_1()
                .border_color(palette.border)
                .pt(gap::SECTION)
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
            .gap(gap::BOUND)
            .px(inset::CHIP)
            .py(inset::CHIP)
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
        let patch = spec.patch;
        h_flex()
            .id(spec.tile_id)
            .flex_row_dir(cx)
            .items_center()
            .gap(gap::PEER)
            .px(inset::WELL)
            .py(inset::CONTROL)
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
                v.save_immediate_patch(patch.clone(), w, cx);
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
        editor: Option<Div>,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut tiles = h_flex()
            .flex_row_dir(cx)
            .flex_wrap()
            .w_full()
            .gap(gap::PEER);
        for spec in specs {
            tiles = tiles.child(self.render_scheme_tile(spec, palette, cx));
        }
        v_flex()
            .w_full()
            .gap(gap::PEER)
            .child(
                div()
                    .text_size(sp(12.))
                    .font_medium()
                    .text_color(palette.text_2)
                    .child(title),
            )
            .child(tiles)
            .when_some(editor, |el, editor| el.child(editor))
    }

    fn render_scheme_picker(
        &self,
        polarity: SchemePolarity,
        current: ActiveColorScheme,
        t: &I18n,
        palette: RisukoPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let select_key = polarity.select_key();
        let built_ins: Vec<BuiltInColorScheme> = match polarity {
            SchemePolarity::Light => LightColorScheme::ALL
                .into_iter()
                .map(BuiltInColorScheme::Light)
                .collect(),
            SchemePolarity::Dark => DarkColorScheme::ALL
                .into_iter()
                .map(BuiltInColorScheme::Dark)
                .collect(),
        };
        let mut specs: Vec<SchemeTileSpec> = built_ins
            .into_iter()
            .map(|scheme| {
                let scheme_id = scheme.id();
                SchemeTileSpec {
                    tile_id: SharedString::from(format!("{select_key}-{scheme_id}")),
                    patch: json!({ select_key: scheme_id }),
                    label: scheme_label(scheme, t),
                    active: current == ActiveColorScheme::from(scheme),
                    sample: RisukoPalette::from_active(scheme.into()),
                }
            })
            .collect();
        let custom = polarity.custom_from_config(&self.config);
        specs.push(SchemeTileSpec {
            tile_id: SharedString::from(format!("{select_key}-{CUSTOM_SCHEME_ID}")),
            patch: self.select_custom_patch(polarity, custom),
            label: t.t("preferences.color-scheme-custom"),
            active: matches!(current, ActiveColorScheme::Custom(_)),
            sample: RisukoPalette::from_active(ActiveColorScheme::Custom(custom)),
        });
        let editor = match current {
            ActiveColorScheme::Custom(active) => {
                Some(self.render_custom_scheme_editor(polarity, active, t, palette, window, cx))
            }
            ActiveColorScheme::Light(_) | ActiveColorScheme::Dark(_) => None,
        };
        let title = match polarity {
            SchemePolarity::Light => t.t("preferences.color-scheme-light"),
            SchemePolarity::Dark => t.t("preferences.color-scheme-dark"),
        };
        self.render_scheme_picker_group(title, specs, editor, palette, cx)
    }

    fn select_custom_patch(&self, polarity: SchemePolarity, custom: CustomColorScheme) -> Value {
        let mut patch = Map::new();
        patch.insert(polarity.select_key().into(), Value::from(CUSTOM_SCHEME_ID));
        if !polarity.has_saved_custom(&self.config) {
            patch.insert(polarity.custom_key().into(), custom.to_value());
        }
        Value::Object(patch)
    }

    fn render_custom_scheme_editor(
        &self,
        polarity: SchemePolarity,
        custom: CustomColorScheme,
        t: &I18n,
        palette: RisukoPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        self.sync_custom_scheme_pickers(polarity, custom, window, cx);
        let prefix = polarity.custom_key();
        let mut fields = h_flex()
            .flex_row_dir(cx)
            .flex_wrap()
            .w_full()
            .gap(gap::GROUP);
        for (role, state) in self.custom_schemes.pickers(polarity) {
            let label = t.t(color_role_label_key(role));
            fields = fields.child(
                v_flex()
                    .id(SharedString::from(format!("{prefix}-{}", role.key())))
                    .w(px(132.))
                    .gap(gap::BOUND)
                    .child(
                        div()
                            .text_size(sp(11.))
                            .font_medium()
                            .text_color(palette.text_2)
                            .child(label.clone()),
                    )
                    .child(ColorSelect::new(state).small().accessibility_label(label))
                    .test_support(),
            );
        }
        let base_label = scheme_label(custom.base(), t);
        let reset = chip_btn(
            SharedString::from(format!("{prefix}-reset")),
            t.t_args("preferences.color-scheme-reset", &[("name", &base_label)]),
            false,
            true,
            palette,
            cx.listener(move |v, _, w, cx| v.reset_custom_scheme(polarity, w, cx)),
        );
        v_flex()
            .w_full()
            .gap(gap::GROUP)
            .mt(gap::BOUND)
            .p(inset::WELL)
            .rounded(px(8.))
            .bg(palette.surface_1)
            .border_1()
            .border_color(palette.border)
            .child(fields)
            .child(h_flex().flex_row_dir(cx).child(reset))
    }

    fn sync_custom_scheme_pickers(
        &self,
        polarity: SchemePolarity,
        custom: CustomColorScheme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for (role, state) in self.custom_schemes.pickers(polarity) {
            let want = custom.colors().get(role);
            if state.read(cx).value().map(hsla_to_rgb) != Some(want) {
                state.update(cx, |picker, cx| picker.set_value(rgb(want), window, cx));
            }
        }
    }

    fn preview_custom_color(
        &mut self,
        polarity: SchemePolarity,
        role: ColorRole,
        color: Hsla,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let custom = polarity.custom_from_config(&self.config);
        let value = hsla_to_rgb(color);
        if custom.colors().get(role) == value {
            return;
        }
        let staged = polarity.recolored_custom(&self.config, role, value);
        let key = polarity.custom_key();
        if let Some(cfg) = self.config.as_object_mut() {
            cfg.insert(key.into(), staged.clone());
        }
        self.pending_scheme_patch.insert(key.into(), staged);
        apply_risuko_theme(&self.config, window.appearance(), cx);
        self.pending_scheme_save = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(400))
                .await;
            let _ = this.update_in(cx, |v, w, cx| v.flush_custom_scheme(w, cx));
        }));
        cx.notify();
    }

    fn flush_custom_scheme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let patch = std::mem::take(&mut self.pending_scheme_patch);
        if !patch.is_empty() {
            self.save_immediate_patch(Value::Object(patch), window, cx);
        }
    }

    fn reset_custom_scheme(
        &mut self,
        polarity: SchemePolarity,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = polarity.custom_key();
        self.pending_scheme_patch.remove(key);
        let reset = polarity.custom_from_config(&self.config).reset();
        self.save_immediate_patch(json!({ key: reset.to_value() }), window, cx);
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
            .gap(gap::SECTION)
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .flex_shrink_0()
                    .items_center()
                    .gap(gap::GROUP)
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
                    .px(inset::WELL)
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
            .gap(gap::SECTION)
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
                .gap(gap::GROUP)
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
            .gap(gap::BOUND)
            .child(checkbox_row(
                "sw-sidebar-collapsed",
                t.t("preferences.sidebar-collapsed"),
                Some(t.t("preferences.sidebar-collapsed-description")),
                sidebar_collapsed,
                palette,
                cx,
                cx.listener(|v, val: &bool, w, cx| {
                    let layout = if *val {
                        SidebarLayout::Collapsed
                    } else {
                        SidebarLayout::Expanded
                    };
                    (v.on_sidebar_layout)(layout, w, cx);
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

pub(super) struct CustomSchemePickers {
    light: [Entity<ColorPickerState>; 6],
    dark: [Entity<ColorPickerState>; 6],
}

impl CustomSchemePickers {
    pub(super) fn new(window: &mut Window, cx: &mut Context<PreferencesView>) -> Self {
        let mut make = || -> [Entity<ColorPickerState>; 6] {
            std::array::from_fn(|_| cx.new(|cx| ColorPickerState::new(window, cx)))
        };
        let light = make();
        let dark = make();
        Self { light, dark }
    }

    fn pickers(
        &self,
        polarity: SchemePolarity,
    ) -> impl Iterator<Item = (ColorRole, &Entity<ColorPickerState>)> {
        let states = match polarity {
            SchemePolarity::Light => &self.light,
            SchemePolarity::Dark => &self.dark,
        };
        ColorRole::ALL.into_iter().zip(states.iter())
    }

    pub(super) fn subscribe(
        &self,
        subs: &mut Vec<Subscription>,
        window: &mut Window,
        cx: &mut Context<PreferencesView>,
    ) {
        for polarity in [SchemePolarity::Light, SchemePolarity::Dark] {
            for (role, state) in self.pickers(polarity) {
                subs.push(cx.subscribe_in(
                    state,
                    window,
                    move |v, _, ev: &ColorPickerEvent, w, cx| {
                        let ColorPickerEvent::Change(Some(color)) = ev else {
                            return;
                        };
                        v.preview_custom_color(polarity, role, *color, w, cx);
                    },
                ));
            }
        }
    }
}

fn scheme_label(scheme: BuiltInColorScheme, t: &I18n) -> String {
    match scheme.name() {
        SchemeName::Proper(name) => name.to_string(),
        SchemeName::Localized(key) => t.t(key),
    }
}

fn color_role_label_key(role: ColorRole) -> &'static str {
    match role {
        ColorRole::Accent => "preferences.color-scheme-accent",
        ColorRole::Background => "preferences.color-scheme-background",
        ColorRole::Text => "preferences.color-scheme-text",
        ColorRole::Success => "preferences.color-scheme-success",
        ColorRole::Warning => "preferences.color-scheme-warning",
        ColorRole::Danger => "preferences.color-scheme-danger",
    }
}

fn hsla_to_rgb(color: Hsla) -> u32 {
    let c = Rgba::from(color);
    [c.r, c.g, c.b].into_iter().fold(0, |acc, channel| {
        (acc << 8) | (channel.clamp(0.0, 1.0) * 255.0).round() as u32
    })
}
