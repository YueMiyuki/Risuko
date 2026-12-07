use crate::ui::toast::Tone;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{InputState, TextareaState};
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
use crate::ui::{control_input, control_textarea, run_on_core, task_is_bt, BoxUiAction};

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
    uri_input: Entity<TextareaState>,
    trackers_input: Entity<TextareaState>,
    dl_limit_input: Entity<InputState>,
    ul_limit_input: Entity<InputState>,
    split_input: Entity<InputState>,
    seed_ratio_input: Entity<InputState>,
    seed_time_input: Entity<InputState>,
    initial_out: String,
    initial_dir: String,
    initial_uri: String,
    initial_trackers: String,
    initial_dl_limit: String,
    initial_ul_limit: String,
    initial_split: String,
    initial_seed_ratio: String,
    initial_seed_time: String,
    busy: bool,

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
            TextareaState::new(window, cx)
                .rows(2)
                .placeholder(t.t("task.edit-primary-uri-placeholder"))
        });
        let trackers_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(5)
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
            initial_out: String::new(),
            initial_dir: String::new(),
            initial_uri: String::new(),
            initial_trackers: String::new(),
            initial_dl_limit: String::new(),
            initial_ul_limit: String::new(),
            initial_split: String::new(),
            initial_seed_ratio: String::new(),
            initial_seed_time: String::new(),
            busy: false,

            on_done: Box::new(on_done),
            on_cancel: Box::new(on_cancel),
        };
        view.load_existing(window, cx);
        view
    }

    pub fn is_busy(&self) -> bool {
        self.busy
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
                    let get_str = |key: &str| -> String {
                        snap.options
                            .get(key)
                            .or_else(|| snap.task.get(key))
                            .map(|val| match val {
                                Value::String(s) => s.clone(),
                                Value::Number(n) => n.to_string(),
                                _ => String::new(),
                            })
                            .unwrap_or_default()
                    };
                    let set = |ent: &Entity<InputState>,
                               val: &str,
                               window: &mut Window,
                               cx: &mut Context<Self>| {
                        if !val.is_empty() {
                            ent.update(cx, |s, cx| s.set_value(val.to_string(), window, cx));
                        }
                    };
                    v.initial_out = get_str("out");
                    v.initial_dir = get_str("dir");
                    v.initial_dl_limit = get_str("max-download-limit");
                    v.initial_ul_limit = get_str("max-upload-limit");
                    v.initial_split = get_str("split");
                    v.initial_seed_ratio = get_str("seed-ratio");
                    v.initial_seed_time = get_str("seed-time");
                    set(&v.out_input, &v.initial_out, window, cx);
                    set(&v.dir_input, &v.initial_dir, window, cx);
                    set(&v.dl_limit_input, &v.initial_dl_limit, window, cx);
                    set(&v.ul_limit_input, &v.initial_ul_limit, window, cx);
                    set(&v.split_input, &v.initial_split, window, cx);
                    set(&v.seed_ratio_input, &v.initial_seed_ratio, window, cx);
                    set(&v.seed_time_input, &v.initial_seed_time, window, cx);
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
                        v.initial_uri = uri.trim().to_string();
                        v.uri_input
                            .update(cx, |s, cx| s.set_value(v.initial_uri.clone(), window, cx));
                    }
                    let existing_trackers: Vec<String> = snap
                        .task
                        .get("bittorrent")
                        .and_then(|b| b.get("announceList"))
                        .and_then(Value::as_array)
                        .map(|tiers| {
                            tiers
                                .iter()
                                .flat_map(|tier| tier.as_array().into_iter().flatten())
                                .filter_map(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                                .collect::<Vec<_>>()
                        })
                        .filter(|list| !list.is_empty())
                        .unwrap_or_else(|| {
                            get_str("bt-tracker")
                                .split([',', '\n'])
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                                .collect()
                        });
                    if !existing_trackers.is_empty() {
                        v.initial_trackers = existing_trackers.join("\n");
                        v.trackers_input.update(cx, |s, cx| {
                            s.set_value(v.initial_trackers.clone(), window, cx);
                        });
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let mut opts = Map::new();
        let dl_limit = self.dl_limit_input.read(cx).value().trim().to_string();
        if dl_limit != self.initial_dl_limit {
            let val = if dl_limit.is_empty() {
                "0".to_string()
            } else {
                dl_limit
            };
            opts.insert("max-download-limit".into(), Value::String(val));
        }
        let ul_limit = self.ul_limit_input.read(cx).value().trim().to_string();
        if ul_limit != self.initial_ul_limit {
            let val = if ul_limit.is_empty() {
                "0".to_string()
            } else {
                ul_limit
            };
            opts.insert("max-upload-limit".into(), Value::String(val));
        }
        let split = self.split_input.read(cx).value().trim().to_string();
        if split != self.initial_split && !split.is_empty() {
            opts.insert("split".into(), Value::String(split));
        }
        let seed_ratio = self.seed_ratio_input.read(cx).value().trim().to_string();
        if seed_ratio != self.initial_seed_ratio && !seed_ratio.is_empty() {
            opts.insert("seed-ratio".into(), Value::String(seed_ratio));
        }
        let seed_time = self.seed_time_input.read(cx).value().trim().to_string();
        if seed_time != self.initial_seed_time && !seed_time.is_empty() {
            opts.insert("seed-time".into(), Value::String(seed_time));
        }

        let mut patch = Map::new();
        let out = self.out_input.read(cx).value().trim().to_string();
        if !self.is_bt && out != self.initial_out && !out.is_empty() {
            patch.insert("out".into(), json!(out));
        }
        let dir = self.dir_input.read(cx).value().trim().to_string();
        if !self.is_bt && dir != self.initial_dir && !dir.is_empty() {
            patch.insert("dir".into(), json!(dir));
        }
        let uri = self.uri_input.read(cx).value().trim().to_string();
        if !self.is_bt && uri != self.initial_uri && !uri.is_empty() {
            patch.insert("uris".into(), json!([uri]));
        }
        let trackers_lines: Vec<String> = self
            .trackers_input
            .read(cx)
            .value()
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect();
        let trackers_norm = trackers_lines.join("\n");
        if self.is_bt && trackers_norm != self.initial_trackers && !trackers_lines.is_empty() {
            patch.insert("trackers".into(), json!(trackers_lines));
        }

        if opts.is_empty() && patch.is_empty() {
            Tone::Info.msg(self.core.i18n().t("task.edit-no-changes"), cx);
            (self.on_done)(window, cx);
            return;
        }

        let gid = self.gid.clone();
        self.busy = true;

        cx.notify();
        let rx = run_on_core(&self.core, |core| async move {
            if !opts.is_empty() {
                core.change_task_option(&gid, opts).await?;
            }
            if !patch.is_empty() {
                core.update_task(&gid, Value::Object(patch)).await?;
            }
            Ok::<(), String>(())
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = rx.await;
            let _ = this.update_in(cx, |v, window, cx| {
                v.busy = false;
                match res {
                    Ok(Ok(())) => {
                        Tone::Success.msg(v.core.i18n().t("task.edit-success"), cx);
                        (v.on_done)(window, cx);
                    }
                    Ok(Err(e)) => {
                        Tone::Error.msg(e, cx);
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
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(palette.text_2)
                        .child(t.t("task.edit-primary-uri")),
                )
                .child(
                    control_textarea(&self.uri_input, palette)
                        .aria_label(t.t("task.edit-primary-uri"))
                        .font_family(crate::ui::theme::font_family_for_pref("mono")),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(palette.text_3)
                        .child(t.t("task.edit-progress-warning")),
                ),
            EditTab::Trackers => v_flex()
                .gap(px(8.))
                .child(
                    control_textarea(&self.trackers_input, palette)
                        .font_family(crate::ui::theme::font_family_for_pref("mono")),
                )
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
                                if !this.busy {
                                    (this.on_cancel)(window, cx);
                                }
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
                    )),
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
                                if !this.busy {
                                    (this.on_cancel)(window, cx);
                                }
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
        .child(control_input(state, palette).aria_label(label.to_owned()))
}
