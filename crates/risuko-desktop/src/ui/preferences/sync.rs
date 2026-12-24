use std::collections::BTreeSet;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{div, px, App, Context, Div, ParentElement as _, SharedString, Styled as _, Window};
use risuko_core::cloud_auth::{normalize_sync_server_url, sends_token_unencrypted};
use risuko_core::config_keys::EFFECTIVE_SYNC_CATEGORIES;
use risuko_core::i18n::I18n;
use risuko_core::utils::format::format_local_datetime_with_secs;
use serde_json::{json, Value};

use crate::ui::control_input;
use crate::ui::paragraph::paragraph;
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{apply_risuko_theme, sp, RisukoPalette};
use crate::ui::toast::{self, spawn_core_result};
use crate::ui::widgets::{BtnSize, UiBtn};

use super::helpers::{
    cfg_bool, cfg_u64, checkbox_row, pref_banner, section_card, SectionHeaderSpec,
};
use super::state::{set_input_value, ServerCheckState};
use super::PreferencesView;

fn visible_sync_category_ids() -> Vec<String> {
    let mut ids: Vec<String> = EFFECTIVE_SYNC_CATEGORIES
        .iter()
        .filter(|cat| !cat.keys.is_empty())
        .map(|cat| cat.id.clone())
        .collect();
    if !ids.iter().any(|id| id == "stats") {
        ids.push("stats".to_string());
    }
    ids
}

fn render_sync_categories_heading(
    selected_count: usize,
    t: &I18n,
    palette: RisukoPalette,
    cx: &App,
) -> Div {
    v_flex()
        .flex_1()
        .min_w_0()
        .gap(gap::BOUND)
        .child(
            h_flex()
                .flex_row_dir(cx)
                .flex_wrap()
                .items_center()
                .gap(gap::PEER)
                .child(
                    div()
                        .text_size(sp(12.))
                        .font_semibold()
                        .text_color(palette.text_2)
                        .child(t.t("sync.cloud-sync-categories")),
                )
                .child(
                    div()
                        .text_size(sp(11.))
                        .text_color(palette.text_3)
                        .child(t.t_args(
                            "sync.cloud-sync-categories-selected",
                            &[("count", selected_count.to_string().as_str())],
                        )),
                ),
        )
        .child(
            div()
                .text_size(sp(11.))
                .text_color(palette.text_3)
                .child(paragraph(t.t("sync.cloud-sync-categories-description"))),
        )
}

struct SyncCategories<'a> {
    logged_in: bool,
    columns: usize,
    all: &'a [String],
    selected: &'a BTreeSet<String>,
}

impl PreferencesView {
    pub(super) fn check_sync_server_health(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.server_check = ServerCheckState::Checking;
        cx.notify();
        spawn_core_result(
            &self.core,
            |c| async move { c.fetch_server_config().await },
            window,
            cx,
            |v, res, _, cx| {
                v.server_check = if res.is_ok() {
                    ServerCheckState::Connected
                } else {
                    ServerCheckState::Unreachable
                };
                cx.notify();
            },
        );
    }

    pub(super) fn render_sync_tab(
        &self,
        narrow: bool,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Vec<Div> {
        vec![
            self.render_sync_server_section(t, palette, cx),
            self.render_sync_account_section(t, palette, cx),
            self.render_sync_settings_section(narrow, t, palette, cx),
        ]
    }

    fn render_sync_server_section(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let server_url = self
            .adv_inputs
            .sync_server
            .read(cx)
            .value()
            .trim()
            .to_string();
        let insecure = sends_token_unencrypted(&server_url);

        let status_row = match self.server_check {
            ServerCheckState::Idle => None,
            ServerCheckState::Checking => Some(
                h_flex()
                    .flex_row_dir(cx)
                    .items_center()
                    .gap(gap::BOUND)
                    .text_size(sp(11.5))
                    .text_color(palette.text_3)
                    .child(Icon::new(IconName::LoaderCircle).size(px(13.)))
                    .child("..."),
            ),
            ServerCheckState::Connected => Some(
                h_flex()
                    .flex_row_dir(cx)
                    .items_center()
                    .gap(gap::BOUND)
                    .text_size(sp(11.5))
                    .text_color(palette.success)
                    .child(Icon::new(IconName::CircleCheck).size(px(13.)))
                    .child(t.t("sync.server-connected")),
            ),
            ServerCheckState::Unreachable => Some(
                h_flex()
                    .flex_row_dir(cx)
                    .items_center()
                    .gap(gap::BOUND)
                    .text_size(sp(11.5))
                    .text_color(palette.danger)
                    .child(Icon::new(IconName::CircleX).size(px(13.)))
                    .child(t.t("sync.server-unreachable")),
            ),
        };

        let body = v_flex()
            .w_full()
            .gap(gap::PEER)
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .w_full()
                    .items_center()
                    .gap(gap::PEER)
                    .child(control_input(&self.adv_inputs.sync_server, palette, cx).flex_1())
                    .child(
                        UiBtn::new("sync-server-save", t.t("app.save"))
                            .size(BtnSize::Sm)
                            .height_px(34.)
                            .test_support()
                            .on_click(cx.listener(|v, _, w, cx| v.save_sync_server_url(w, cx)))
                            .render(palette, cx),
                    ),
            )
            .when_some(status_row, |el, row| el.child(row))
            .when(insecure, |el| {
                el.child(pref_banner(
                    IconName::TriangleAlert,
                    t.t("sync.cloud-sync-server-url-unencrypted"),
                    palette.warning,
                    palette.warning_soft,
                    cx,
                ))
            });

        section_card(
            SectionHeaderSpec {
                icon: IconName::Server,
                title: t.t("sync.cloud-sync-server-url"),
                subtitle: Some(t.t("sync.cloud-sync-server-url-description")),
                highlighted: self.is_highlighted("sync.cloud-sync-server-url"),
                action: None,
            },
            body,
            palette,
            cx,
        )
    }

    fn render_sync_account_section(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let auth = self.core.auth_snapshot();
        let body = if let Some(user) = auth.user {
            let ident = user
                .email
                .clone()
                .or(user.github_username.clone())
                .unwrap_or_else(|| user.id.clone());
            h_flex()
                .flex_row_dir(cx)
                .w_full()
                .items_center()
                .justify_between()
                .gap(gap::GROUP)
                .child(
                    div()
                        .text_size(sp(12.5))
                        .text_color(palette.text_1)
                        .child(format!("{} {ident}", t.t("sync.login-logged-in-as"))),
                )
                .child(
                    UiBtn::new("sync-logout-btn", t.t("sync.logout"))
                        .size(BtnSize::Sm)
                        .on_click(cx.listener(|v, _, w, cx| v.logout_sync(w, cx)))
                        .render(palette, cx),
                )
        } else {
            h_flex()
                .flex_row_dir(cx)
                .w_full()
                .items_center()
                .justify_between()
                .gap(gap::GROUP)
                .child(
                    div()
                        .text_size(sp(12.5))
                        .text_color(palette.text_3)
                        .child(paragraph(t.t("sync.login-required"))),
                )
                .child(
                    UiBtn::new("sync-login-btn", t.t("sync.login"))
                        .primary()
                        .icon(IconName::LogIn)
                        .size(BtnSize::Sm)
                        .on_click(cx.listener(|v, _, w, cx| (v.on_open_login)(w, cx)))
                        .render(palette, cx),
                )
        };

        section_card(
            SectionHeaderSpec {
                icon: IconName::CircleUser,
                title: t.t("sync.login-title"),
                subtitle: None,
                highlighted: self.is_highlighted("sync.login"),
                action: None,
            },
            body,
            palette,
            cx,
        )
    }

    fn render_sync_settings_section(
        &self,
        narrow: bool,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let logged_in = self.core.auth_snapshot().is_logged_in;
        let auto_sync = cfg_bool(&self.config, "cloud-sync-auto", false);
        let selected: BTreeSet<String> = self
            .config
            .get("cloud-sync-categories")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let all_cats = visible_sync_category_ids();

        let mut body = v_flex().w_full().gap(gap::GROUP);
        if !logged_in {
            body = body.child(pref_banner(
                IconName::CircleAlert,
                t.t("sync.cloud-sync-login-required"),
                palette.text_2,
                palette.surface_2,
                cx,
            ));
        }
        let auto_row = if logged_in {
            checkbox_row(
                "sw-cloud-sync-auto",
                t.t("sync.cloud-sync-auto"),
                Some(t.t("sync.cloud-sync-auto-description")),
                auto_sync,
                palette,
                cx,
                cx.listener(|v, val: &bool, w, cx| {
                    v.save_immediate_patch(json!({ "cloud-sync-auto": *val }), w, cx);
                }),
            )
        } else {
            div().opacity(0.55).child(checkbox_row(
                "sw-cloud-sync-auto-dis",
                t.t("sync.cloud-sync-auto"),
                Some(t.t("sync.cloud-sync-auto-description")),
                auto_sync,
                palette,
                cx,
                |_, _, _| {},
            ))
        };

        body = body
            .child(auto_row)
            .child(self.render_sync_categories_picker(
                SyncCategories {
                    logged_in,
                    columns: if narrow { 2 } else { 3 },
                    all: &all_cats,
                    selected: &selected,
                },
                t,
                palette,
                cx,
            ))
            .child(self.render_sync_actions_footer(
                logged_in,
                !selected.is_empty(),
                t,
                palette,
                cx,
            ));

        section_card(
            SectionHeaderSpec {
                icon: IconName::RefreshCw,
                title: t.t("sync.cloud-sync"),
                subtitle: Some(t.t("sync.cloud-sync-description")),
                highlighted: self.is_highlighted("sync.cloud-sync")
                    || self.is_highlighted("sync.cloud-sync-categories")
                    || self.is_highlighted("sync.cloud-sync-auto")
                    || self.highlight_starts_with("sync.category-"),
                action: None,
            },
            body,
            palette,
            cx,
        )
    }

    fn render_sync_categories_picker(
        &self,
        categories: SyncCategories<'_>,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let SyncCategories {
            logged_in,
            columns,
            all: all_cats,
            selected,
        } = categories;
        let mut cat_header = h_flex()
            .flex_row_dir(cx)
            .w_full()
            .items_center()
            .gap(gap::GROUP)
            .child(render_sync_categories_heading(
                selected.len(),
                t,
                palette,
                cx,
            ));
        if logged_in {
            let cats_all = all_cats.to_vec();
            cat_header = cat_header.child(
                h_flex()
                    .flex_row_dir(cx)
                    .flex_shrink_0()
                    .gap(gap::PEER)
                    .child(
                        UiBtn::new("sync-select-all", t.t("sync.cloud-sync-select-all"))
                            .ghost()
                            .size(BtnSize::Xs)
                            .test_support()
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.save_immediate_patch(
                                    json!({ "cloud-sync-categories": cats_all }),
                                    w,
                                    cx,
                                );
                            }))
                            .render(palette, cx),
                    )
                    .child(
                        UiBtn::new("sync-deselect-all", t.t("sync.cloud-sync-deselect-all"))
                            .ghost()
                            .size(BtnSize::Xs)
                            .test_support()
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.save_immediate_patch(
                                    json!({ "cloud-sync-categories": [] }),
                                    w,
                                    cx,
                                );
                            }))
                            .render(palette, cx),
                    ),
            );
        }
        let mut cells = Vec::with_capacity(all_cats.len());
        for cat in all_cats {
            let checked = selected.contains(cat);
            let cat_id = cat.clone();
            let sel_copy = selected.clone();
            let key = format!("sync.category-{cat}");
            let lbl = t.t(&key);
            let cb = Checkbox::new(SharedString::from(format!("sync-cat-{cat}")))
                .checked(checked)
                .label(if lbl == key { cat.clone() } else { lbl })
                .when(logged_in, |el| {
                    el.on_click(cx.listener(move |v, val: &bool, w, cx| {
                        let mut next = sel_copy.clone();
                        if *val {
                            next.insert(cat_id.clone());
                        } else {
                            next.remove(&cat_id);
                        }
                        let list: Vec<String> = next.into_iter().collect();
                        v.save_immediate_patch(json!({ "cloud-sync-categories": list }), w, cx);
                    }))
                });
            cells.push(
                div()
                    .flex_1()
                    .min_w_0()
                    .px(inset::CONTROL)
                    .py(inset::CHIP)
                    .rounded(px(6.))
                    .bg(palette.surface_1)
                    .border_1()
                    .border_color(palette.border)
                    .child(cb),
            );
        }
        while !cells.len().is_multiple_of(columns) {
            cells.push(div().flex_1().px(inset::CONTROL).border_1());
        }
        let mut cats_grid = v_flex()
            .w_full()
            .gap(gap::PEER)
            .when(!logged_in, |el| el.opacity(0.55));
        let mut cells = cells.into_iter().peekable();
        while cells.peek().is_some() {
            let row = cells.by_ref().take(columns);
            let line = h_flex().flex_row_dir(cx).items_stretch().gap(gap::PEER);
            cats_grid = cats_grid.child(line.children(row));
        }
        v_flex()
            .w_full()
            .gap(gap::PEER)
            .child(cat_header)
            .child(cats_grid)
    }

    fn render_sync_actions_footer(
        &self,
        logged_in: bool,
        has_selected: bool,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let last_sync = cfg_u64(&self.config, "cloud-sync-last-at", 0);
        let last_label = if last_sync > 0 {
            format_local_datetime_with_secs(last_sync)
        } else {
            t.t("sync.cloud-sync-never")
        };
        let mut col = v_flex().w_full().gap(gap::PEER).child(
            div()
                .text_size(sp(11.5))
                .text_color(palette.text_3)
                .child(format!("{} {last_label}", t.t("sync.cloud-sync-last-at"))),
        );
        if logged_in {
            if !has_selected {
                col = col.child(
                    v_flex()
                        .gap(gap::BOUND)
                        .child(
                            div()
                                .text_size(sp(12.))
                                .font_medium()
                                .text_color(palette.text_2)
                                .child(t.t("sync.cloud-sync-no-categories")),
                        )
                        .child(
                            div()
                                .text_size(sp(11.5))
                                .text_color(palette.text_3)
                                .child(t.t("sync.cloud-sync-no-categories-description")),
                        ),
                );
            } else {
                col = col
                    .child(
                        div()
                            .text_size(sp(11.5))
                            .text_color(palette.text_3)
                            .child(paragraph(t.t("sync.cloud-sync-actions-description"))),
                    )
                    .child(
                        h_flex()
                            .flex_row_dir(cx)
                            .gap(gap::PEER)
                            .child(
                                UiBtn::new("sync-push-btn", t.t("sync.cloud-sync-push"))
                                    .primary()
                                    .icon(IconName::Upload)
                                    .loading(self.sync_busy)
                                    .size(BtnSize::Sm)
                                    .on_click(
                                        cx.listener(|v, _, w, cx| v.run_cloud_sync(false, w, cx)),
                                    )
                                    .render(palette, cx),
                            )
                            .child(
                                UiBtn::new("sync-pull-btn", t.t("sync.cloud-sync-pull"))
                                    .icon(IconName::Download)
                                    .loading(self.sync_busy)
                                    .size(BtnSize::Sm)
                                    .on_click(
                                        cx.listener(|v, _, w, cx| v.run_cloud_sync(true, w, cx)),
                                    )
                                    .render(palette, cx),
                            ),
                    );
            }
        }
        col
    }

    fn save_sync_server_url(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw_next = self
            .adv_inputs
            .sync_server
            .read(cx)
            .value()
            .trim()
            .to_string();
        let next = normalize_sync_server_url(if raw_next.is_empty() {
            None
        } else {
            Some(raw_next.as_str())
        });
        let prev = normalize_sync_server_url(
            self.config
                .get("cloud-sync-server-url")
                .and_then(Value::as_str),
        );
        let changed = next != prev;
        let next_for_ui = next.clone();
        spawn_core_result(
            &self.core,
            move |c| async move {
                if changed {
                    let _ = c.logout().await;
                }
                c.save_preference(json!({ "cloud-sync-server-url": next }), false)
                    .await
            },
            window,
            cx,
            move |v, res, w, cx| match res {
                Ok(_) => {
                    if let Ok(cfg) = v.core.get_config() {
                        v.config = cfg;
                    }
                    set_input_value(&v.adv_inputs.sync_server, &next_for_ui, w, cx);
                    toast::success(v.core.i18n().t("preferences.save-success-message"), w, cx);
                    v.check_sync_server_health(w, cx);
                }
                Err(e) => toast::error(e, w, cx),
            },
        );
    }

    fn logout_sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        spawn_core_result(
            &self.core,
            |c| async move { c.logout().await },
            window,
            cx,
            |v, res, w, cx| match res {
                Ok(()) => {
                    toast::info(v.core.i18n().t("sync.logout"), w, cx);
                    cx.notify();
                }
                Err(e) => toast::error(e, w, cx),
            },
        );
    }

    fn run_cloud_sync(&mut self, force_restore: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.sync_busy {
            return;
        }
        self.sync_busy = true;
        cx.notify();
        spawn_core_result(
            &self.core,
            move |c| async move { c.sync_now(force_restore).await },
            window,
            cx,
            move |v, res, w, cx| {
                v.sync_busy = false;
                let t = v.core.i18n();
                let pulled = v.core.get_config().ok().filter(|cfg| *cfg != v.config);
                // Other categories may have synced before one failed
                if res.is_ok() || pulled.is_some() {
                    if let Some(cfg) = pulled {
                        v.config = cfg;
                    }
                    v.resync_draft_and_inputs(w, cx);
                    let appearance = w.appearance();
                    apply_risuko_theme(&v.config, appearance, cx);
                    v.sync_locale_ui(w, cx);
                    (v.on_config_changed)(w, cx);
                }
                match res {
                    Ok(_) => {
                        let key = if force_restore {
                            "sync.cloud-sync-restore-success"
                        } else {
                            "sync.cloud-sync-success"
                        };
                        toast::success(t.t(key), w, cx);
                    }
                    Err(e) => toast::error(e, w, cx),
                }
                cx.notify();
            },
        );
    }
}
