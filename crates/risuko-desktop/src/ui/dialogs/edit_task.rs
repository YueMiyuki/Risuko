use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{InputState, Textarea, TextareaState};
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
};
use risuko_core::RisukoCore;
use serde_json::{json, Map, Value};

use crate::ui::motion::{mo_enter, segmented_pill_overlay, EnterPreset};
use crate::ui::theme::RisukoPalette;
use crate::ui::{control_input, run_on_core, task_is_bt, BoxUiAction};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditTab {
    General,
    Sources,
    Trackers,
    Network,
    Seeding,
}

pub struct EditTaskView {
    core: Arc<RisukoCore>,
    gid: String,
    is_bt: bool,
    tab: EditTab,
    out_input: Entity<InputState>,
    dir_input: Entity<InputState>,
    uri_input: Entity<InputState>,
    trackers_input: Entity<TextareaState>,
    dl_limit_input: Entity<InputState>,
    ul_limit_input: Entity<InputState>,
    split_input: Entity<InputState>,
    seed_ratio_input: Entity<InputState>,
    seed_time_input: Entity<InputState>,
    busy: bool,
    error: Option<String>,
    on_done: BoxUiAction,
    on_cancel: BoxUiAction,
}

impl EditTaskView {
    pub fn new(
        core: Arc<RisukoCore>,
        gid: String,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_done: impl Fn(&mut Window, &mut App) + 'static,
        on_cancel: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        let t = core.i18n();
        let out_input = cx.new(|cx| InputState::new(window, cx).placeholder(t.t("task.task-out")));
        let dir_input = cx.new(|cx| InputState::new(window, cx).placeholder(t.t("task.task-dir")));
        let uri_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t.t("task.edit-primary-uri-placeholder"))
        });
        let trackers_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(4)
                .placeholder(t.t("task.edit-trackers-hint"))
        });
        let dl_limit_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t.t("task.edit-speed-limit-placeholder"))
        });
        let ul_limit_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t.t("task.edit-speed-limit-placeholder"))
        });
        let split_input = cx.new(|cx| InputState::new(window, cx).placeholder("16"));
        let seed_ratio_input = cx.new(|cx| InputState::new(window, cx).placeholder("2.0"));
        let seed_time_input = cx.new(|cx| InputState::new(window, cx).placeholder("2880"));

        let mut view = Self {
            core,
            gid,
            is_bt: false,
            tab: EditTab::General,
            out_input,
            dir_input,
            uri_input,
            trackers_input,
            dl_limit_input,
            ul_limit_input,
            split_input,
            seed_ratio_input,
            seed_time_input,
            busy: false,
            error: None,
            on_done: Box::new(on_done),
            on_cancel: Box::new(on_cancel),
        };
        view.load_existing(window, cx);
        view
    }

    fn load_existing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let gid = self.gid.clone();
        let rx = run_on_core(
            &self.core,
            |core| async move { core.task_detail(&gid).await },
        );
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(snap)) = rx.await {
                let _ = this.update_in(cx, |v, window, cx| {
                    v.is_bt = task_is_bt(&snap.task);
                    if v.is_bt {
                        v.tab = EditTab::Trackers;
                    }
                    let set = |ent: &Entity<InputState>,
                               key: &str,
                               window: &mut Window,
                               cx: &mut Context<Self>| {
                        if let Some(val) = snap.options.get(key).or_else(|| snap.task.get(key)) {
                            let txt = match val {
                                Value::String(s) => s.clone(),
                                Value::Number(n) => n.to_string(),
                                _ => String::new(),
                            };
                            if !txt.is_empty() {
                                ent.update(cx, |s, cx| s.set_value(txt, window, cx));
                            }
                        }
                    };
                    set(&v.out_input, "out", window, cx);
                    set(&v.dir_input, "dir", window, cx);
                    set(&v.dl_limit_input, "max-download-limit", window, cx);
                    set(&v.ul_limit_input, "max-upload-limit", window, cx);
                    set(&v.split_input, "split", window, cx);
                    set(&v.seed_ratio_input, "seed-ratio", window, cx);
                    set(&v.seed_time_input, "seed-time", window, cx);
                    if let Some(uri) = snap
                        .task
                        .get("files")
                        .and_then(Value::as_array)
                        .and_then(|a| a.first())
                        .and_then(|f| f.get("uris"))
                        .and_then(Value::as_array)
                        .and_then(|u| u.first())
                        .and_then(|u| u.get("uri"))
                        .and_then(Value::as_str)
                    {
                        v.uri_input
                            .update(cx, |s, cx| s.set_value(uri.to_string(), window, cx));
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut opts = Map::new();
        let pairs = [
            (
                "max-download-limit",
                self.dl_limit_input.read(cx).value().trim().to_string(),
            ),
            (
                "max-upload-limit",
                self.ul_limit_input.read(cx).value().trim().to_string(),
            ),
            (
                "split",
                self.split_input.read(cx).value().trim().to_string(),
            ),
            (
                "seed-ratio",
                self.seed_ratio_input.read(cx).value().trim().to_string(),
            ),
            (
                "seed-time",
                self.seed_time_input.read(cx).value().trim().to_string(),
            ),
        ];
        for (k, v) in pairs {
            if !v.is_empty() {
                opts.insert(k.to_string(), Value::String(v));
            }
        }
        let trackers_raw = self.trackers_input.read(cx).value().to_string();
        let trackers_joined: String = trackers_raw
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(",");
        if !trackers_joined.is_empty() {
            opts.insert("bt-tracker".into(), Value::String(trackers_joined));
        }

        let out = self.out_input.read(cx).value().trim().to_string();
        let dir = self.dir_input.read(cx).value().trim().to_string();
        let gid = self.gid.clone();
        self.busy = true;
        cx.notify();
        let rx = run_on_core(&self.core, |core| async move {
            if !opts.is_empty() {
                core.change_task_option(&gid, opts).await?;
            }
            if !out.is_empty() || !dir.is_empty() {
                let mut patch = Map::new();
                if !out.is_empty() {
                    patch.insert("out".into(), json!(out));
                }
                if !dir.is_empty() {
                    patch.insert("dir".into(), json!(dir));
                }
                let _ = core.update_task(&gid, Value::Object(patch)).await;
            }
            Ok::<(), String>(())
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = rx.await;
            let _ = this.update_in(cx, |v, window, cx| {
                v.busy = false;
                match res {
                    Ok(Ok(())) => (v.on_done)(window, cx),
                    Ok(Err(e)) => {
                        v.error = Some(e);
                        cx.notify();
                    }
                    Err(_) => {}
                }
            });
        })
        .detach();
    }
}

impl Render for EditTaskView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();
        let rtl = t.is_rtl();

        let tabs: Vec<(EditTab, String)> = if self.is_bt {
            vec![
                (EditTab::Trackers, t.t("task.edit-tab-trackers")),
                (EditTab::Network, t.t("task.edit-tab-network")),
                (EditTab::Seeding, t.t("task.edit-tab-seeding")),
            ]
        } else {
            vec![
                (EditTab::General, t.t("task.edit-tab-general")),
                (EditTab::Sources, t.t("task.edit-tab-sources")),
                (EditTab::Network, t.t("task.edit-tab-network")),
            ]
        };

        let active_idx = tabs.iter().position(|(tb, _)| *tb == self.tab).unwrap_or(0);
        let mut tab_inner = h_flex().relative().w_full().h_full().child(
            segmented_pill_overlay(
                "edit-tab-pill",
                active_idx,
                tabs.len(),
                rtl,
                palette.bg,
                px(6.),
                window,
                cx,
            )
            .shadow_xs(),
        );
        for (tb, lbl) in tabs {
            let active = self.tab == tb;
            tab_inner = tab_inner.child(
                h_flex()
                    .id(SharedString::from(format!("edit-tab-{tb:?}")))
                    .relative()
                    .flex_1()
                    .h_full()
                    .rounded(px(6.))
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .text_size(px(12.))
                    .font_medium()
                    .when(active, |el| el.text_color(palette.text_1))
                    .when(!active, |el| {
                        el.text_color(palette.text_2)
                            .hover(|s| s.text_color(palette.text_1))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.tab = tb;
                        cx.notify();
                    }))
                    .child(lbl),
            );
        }
        let tab_bar = h_flex()
            .h(px(34.))
            .p(px(3.))
            .rounded(px(8.))
            .bg(palette.surface_2)
            .child(tab_inner);

        let body = match self.tab {
            EditTab::General => v_flex()
                .gap(px(10.))
                .child(field_box(&t.t("task.task-out"), &self.out_input, palette))
                .child(field_box(&t.t("task.task-dir"), &self.dir_input, palette)),
            EditTab::Sources => v_flex()
                .gap(px(10.))
                .child(field_box(
                    &t.t("task.edit-primary-uri"),
                    &self.uri_input,
                    palette,
                ))
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(palette.text_3)
                        .child(t.t("task.edit-progress-warning")),
                ),
            EditTab::Trackers => v_flex()
                .gap(px(8.))
                .child(Textarea::new(&self.trackers_input))
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(palette.text_3)
                        .child(t.t("task.edit-trackers-hint")),
                ),
            EditTab::Network => v_flex()
                .gap(px(10.))
                .child(field_box(
                    &t.t("task.edit-speed-limit"),
                    &self.dl_limit_input,
                    palette,
                ))
                .child(field_box(
                    &t.t("preferences.transfer-speed-upload"),
                    &self.ul_limit_input,
                    palette,
                ))
                .child(field_box(
                    &t.t("task.task-split"),
                    &self.split_input,
                    palette,
                )),
            EditTab::Seeding => v_flex()
                .gap(px(10.))
                .child(field_box(
                    &t.t("preferences.seed-ratio"),
                    &self.seed_ratio_input,
                    palette,
                ))
                .child(field_box(
                    &t.t("preferences.seed-time"),
                    &self.seed_time_input,
                    palette,
                )),
        };

        v_flex()
            .w(px(576.))
            .rounded(px(8.))
            .bg(palette.bg)
            .border_1()
            .border_color(palette.border_strong)
            .shadow_xl()
            .overflow_hidden()
            .child(
                h_flex()
                    .px(px(20.))
                    .py(px(14.))
                    .border_b_1()
                    .border_color(palette.border)
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_size(px(14.5))
                            .font_semibold()
                            .text_color(palette.text_1)
                            .child(t.t("task.edit-dialog-title")),
                    )
                    .child(
                        h_flex()
                            .id("edit-close")
                            .w(px(26.))
                            .h(px(26.))
                            .rounded_full()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .text_color(palette.text_3)
                            .hover(|s| s.bg(palette.surface_2).text_color(palette.text_1))
                            .on_click(cx.listener(|this, _, window, cx| {
                                (this.on_cancel)(window, cx);
                            }))
                            .child(Icon::new(IconName::X).size(px(14.))),
                    ),
            )
            .child(
                v_flex()
                    .px(px(20.))
                    .py(px(16.))
                    .gap(px(14.))
                    .child(tab_bar)
                    .child(mo_enter(
                        v_flex().child(body),
                        SharedString::from(format!("edit-tab-body-{:?}", self.tab)),
                        EnterPreset::TabEnter,
                        cx,
                    ))
                    .when_some(self.error.clone(), |col, e| {
                        col.child(
                            div()
                                .text_size(px(11.5))
                                .text_color(palette.danger)
                                .child(e),
                        )
                    }),
            )
            .child(
                h_flex()
                    .px(px(20.))
                    .py(px(12.))
                    .border_t_1()
                    .border_color(palette.border)
                    .bg(palette.surface_1)
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        h_flex()
                            .id("edit-cancel")
                            .h(px(30.))
                            .px(px(12.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(palette.border_strong)
                            .bg(palette.bg)
                            .hover(|s| s.bg(palette.surface_2))
                            .items_center()
                            .cursor_pointer()
                            .text_size(px(12.5))
                            .text_color(palette.text_1)
                            .on_click(cx.listener(|this, _, window, cx| {
                                (this.on_cancel)(window, cx);
                            }))
                            .child(t.t("app.cancel")),
                    )
                    .child(
                        h_flex()
                            .id("edit-save")
                            .h(px(30.))
                            .px(px(16.))
                            .rounded(px(6.))
                            .bg(palette.primary)
                            .hover(|s| s.bg(palette.primary_hover))
                            .items_center()
                            .cursor_pointer()
                            .text_size(px(12.5))
                            .font_medium()
                            .text_color(gpui_kit::white())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.save(window, cx);
                            }))
                            .child(t.t("task.edit-confirm")),
                    ),
            )
    }
}

fn field_box(label: &str, state: &Entity<InputState>, palette: RisukoPalette) -> impl IntoElement {
    v_flex()
        .gap(px(4.))
        .child(
            div()
                .text_size(px(11.5))
                .text_color(palette.text_2)
                .child(label.to_string()),
        )
        .child(control_input(state))
}
