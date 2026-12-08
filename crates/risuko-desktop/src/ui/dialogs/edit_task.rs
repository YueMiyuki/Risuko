use std::sync::Arc;

use gpui_kit::component::input::{InputState, TextareaState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    px, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render,
    SharedString, Styled as _, Window,
};
use risuko_core::RisukoCore;
use serde_json::{json, Map, Value};

use crate::ui::model::TaskDetailModel;
use crate::ui::motion::{mo_enter, EnterPreset};
use crate::ui::theme::{font_family_for_pref, RisukoPalette};
use crate::ui::toast::{self, spawn_core_result};
use crate::ui::widgets::{field_box, segmented_tabs, status_banner, ModalFrame, SegTabItem, UiBtn};
use crate::ui::{control_input, control_textarea, BoxUiAction};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditTab {
    General,
    Sources,
    Trackers,
    Network,
    Seeding,
}

impl EditTab {
    fn label_key(self) -> &'static str {
        match self {
            Self::General => "task.edit-tab-general",
            Self::Sources => "task.edit-tab-sources",
            Self::Trackers => "task.edit-tab-trackers",
            Self::Network => "task.edit-tab-network",
            Self::Seeding => "task.edit-tab-seeding",
        }
    }
}

struct TrackedInput {
    input: Entity<InputState>,
    initial: String,
}

impl TrackedInput {
    fn new(placeholder: impl Into<SharedString>, window: &mut Window, cx: &mut App) -> Self {
        let ph = placeholder.into();
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(ph));
        Self {
            input,
            initial: String::new(),
        }
    }

    fn set_initial(&mut self, val: String, window: &mut Window, cx: &mut App) {
        if !val.is_empty() {
            self.input
                .update(cx, |s, cx| s.set_value(val.clone(), window, cx));
        }
        self.initial = val;
    }

    fn changed(&self, cx: &App) -> Option<String> {
        let cur = self.input.read(cx).value().trim().to_string();
        (cur != self.initial).then_some(cur)
    }
}

struct TrackedTextarea {
    input: Entity<TextareaState>,
    initial: String,
}

impl TrackedTextarea {
    fn new(
        rows: usize,
        placeholder: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let ph = placeholder.into();
        let input = cx.new(|cx| TextareaState::new(window, cx).rows(rows).placeholder(ph));
        Self {
            input,
            initial: String::new(),
        }
    }

    fn set_initial(&mut self, val: String, window: &mut Window, cx: &mut App) {
        if !val.is_empty() {
            self.input
                .update(cx, |s, cx| s.set_value(val.clone(), window, cx));
        }
        self.initial = val;
    }

    fn changed(&self, cx: &App) -> Option<String> {
        let cur = self.input.read(cx).value().trim().to_string();
        (cur != self.initial).then_some(cur)
    }
}

pub struct EditTaskView {
    core: Arc<RisukoCore>,
    gid: String,
    is_bt: bool,
    tab: EditTab,
    out: TrackedInput,
    dir: TrackedInput,
    uri: TrackedTextarea,
    dl_limit: TrackedInput,
    ul_limit: TrackedInput,
    split: TrackedInput,
    seed_ratio: TrackedInput,
    seed_time: TrackedInput,
    trackers_input: Entity<TextareaState>,
    initial_trackers: String,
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
        let trackers_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(5)
                .placeholder(t.t("task.edit-trackers-hint"))
        });
        let speed_ph = t.t("task.edit-speed-limit-placeholder");
        let mut view = Self {
            core,
            gid,
            is_bt: false,
            tab: EditTab::General,
            out: TrackedInput::new(t.t("task.task-out"), window, cx),
            dir: TrackedInput::new(t.t("task.task-dir"), window, cx),
            uri: TrackedTextarea::new(2, t.t("task.edit-primary-uri-placeholder"), window, cx),
            dl_limit: TrackedInput::new(speed_ph.clone(), window, cx),
            ul_limit: TrackedInput::new(speed_ph, window, cx),
            split: TrackedInput::new("16", window, cx),
            seed_ratio: TrackedInput::new("2.0", window, cx),
            seed_time: TrackedInput::new("2880", window, cx),
            trackers_input,
            initial_trackers: String::new(),
            busy: false,
            error: None,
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
        spawn_core_result(
            &self.core,
            move |c| async move { c.task_detail(&gid).await },
            window,
            cx,
            |v, res, w, cx| match res {
                Ok(snap) => {
                    let model = TaskDetailModel::from(snap);
                    v.is_bt = model.task.is_bt;
                    if v.is_bt {
                        v.tab = EditTab::Trackers;
                    }
                    let opt = |k: &str| opt_str(&model.options, k);
                    v.out.set_initial(opt("out"), w, cx);
                    v.dir
                        .set_initial(first_non_empty(opt("dir"), model.task.dir.clone()), w, cx);
                    v.dl_limit.set_initial(opt("max-download-limit"), w, cx);
                    v.ul_limit.set_initial(opt("max-upload-limit"), w, cx);
                    v.split.set_initial(opt("split"), w, cx);
                    v.seed_ratio.set_initial(opt("seed-ratio"), w, cx);
                    v.seed_time.set_initial(opt("seed-time"), w, cx);
                    if let Some(u) = model.task.copy_uri {
                        v.uri.set_initial(u, w, cx);
                    }
                    let trackers = if !model.task.trackers.is_empty() {
                        model
                            .task
                            .trackers
                            .iter()
                            .map(|s| s.trim())
                            .filter(|s| !s.is_empty())
                            .collect::<Vec<_>>()
                            .join("\n")
                    } else {
                        opt("bt-tracker")
                            .split([',', '\n'])
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .collect::<Vec<_>>()
                            .join("\n")
                    };
                    if !trackers.is_empty() {
                        v.initial_trackers = trackers.clone();
                        v.trackers_input
                            .update(cx, |s, cx| s.set_value(trackers, w, cx));
                    }
                    cx.notify();
                }
                Err(e) => {
                    toast::error(e.clone(), w, cx);
                    v.error = Some(e);
                    cx.notify();
                }
            },
        );
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let mut opts = Map::new();
        if let Some(v) = self.dl_limit.changed(cx) {
            opts.insert(
                "max-download-limit".into(),
                Value::String(if v.is_empty() { "0".into() } else { v }),
            );
        }
        if let Some(v) = self.ul_limit.changed(cx) {
            opts.insert(
                "max-upload-limit".into(),
                Value::String(if v.is_empty() { "0".into() } else { v }),
            );
        }
        for (key, field) in [
            ("split", &self.split),
            ("seed-ratio", &self.seed_ratio),
            ("seed-time", &self.seed_time),
        ] {
            if let Some(v) = field.changed(cx).filter(|s| !s.is_empty()) {
                opts.insert(key.into(), Value::String(v));
            }
        }

        let mut patch = Map::new();
        if !self.is_bt {
            if let Some(v) = self.out.changed(cx).filter(|s| !s.is_empty()) {
                patch.insert("out".into(), json!(v));
            }
            if let Some(v) = self.dir.changed(cx).filter(|s| !s.is_empty()) {
                patch.insert("dir".into(), json!(v));
            }
            if let Some(v) = self.uri.changed(cx).filter(|s| !s.is_empty()) {
                patch.insert("uris".into(), json!([v]));
            }
        } else {
            let lines: Vec<String> = self
                .trackers_input
                .read(cx)
                .value()
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_string)
                .collect();
            if lines.join("\n") != self.initial_trackers && !lines.is_empty() {
                patch.insert("trackers".into(), json!(lines));
            }
        }

        if opts.is_empty() && patch.is_empty() {
            toast::info(self.core.i18n().t("task.edit-no-changes"), window, cx);
            (self.on_done)(window, cx);
            return;
        }

        let gid = self.gid.clone();
        self.busy = true;
        self.error = None;
        cx.notify();
        spawn_core_result(
            &self.core,
            move |c| async move {
                if !opts.is_empty() {
                    c.change_task_option(&gid, opts).await?;
                }
                if !patch.is_empty() {
                    c.update_task(&gid, Value::Object(patch)).await?;
                }
                Ok(())
            },
            window,
            cx,
            |v, res, w, cx| {
                v.busy = false;
                match res {
                    Ok(()) => {
                        toast::success(v.core.i18n().t("task.edit-success"), w, cx);
                        (v.on_done)(w, cx);
                    }
                    Err(e) => {
                        toast::error(e.clone(), w, cx);
                        v.error = Some(e);
                        cx.notify();
                    }
                }
            },
        );
    }
}

fn opt_str(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn first_non_empty(a: String, b: String) -> String {
    if a.is_empty() {
        b
    } else {
        a
    }
}

impl EditTaskView {
    fn render_tab_content(
        &self,
        t: &risuko_core::i18n::I18n,
        palette: RisukoPalette,
    ) -> gpui_kit::Div {
        match self.tab {
            EditTab::General => v_flex()
                .gap(px(10.))
                .child(field_box(
                    t.t("task.task-out"),
                    control_input(&self.out.input, palette).aria_label(t.t("task.task-out")),
                    palette,
                ))
                .child(field_box(
                    t.t("task.task-dir"),
                    control_input(&self.dir.input, palette).aria_label(t.t("task.task-dir")),
                    palette,
                )),
            EditTab::Sources => v_flex()
                .gap(px(10.))
                .child(field_box(
                    t.t("task.edit-primary-uri"),
                    control_textarea(&self.uri.input, palette)
                        .aria_label(t.t("task.edit-primary-uri"))
                        .font_family(font_family_for_pref("mono")),
                    palette,
                ))
                .child(status_banner(
                    t.t("task.edit-progress-warning"),
                    false,
                    palette,
                )),
            EditTab::Trackers => v_flex().gap(px(8.)).child(field_box(
                t.t("task.edit-tab-trackers"),
                control_textarea(&self.trackers_input, palette)
                    .font_family(font_family_for_pref("mono")),
                palette,
            )),
            EditTab::Network => v_flex()
                .gap(px(10.))
                .child(field_box(
                    t.t("task.task-download-speed"),
                    control_input(&self.dl_limit.input, palette)
                        .aria_label(t.t("task.task-download-speed")),
                    palette,
                ))
                .child(field_box(
                    t.t("task.task-upload-speed"),
                    control_input(&self.ul_limit.input, palette)
                        .aria_label(t.t("task.task-upload-speed")),
                    palette,
                ))
                .child(field_box(
                    t.t("task.task-split"),
                    control_input(&self.split.input, palette).aria_label(t.t("task.task-split")),
                    palette,
                )),
            EditTab::Seeding => v_flex()
                .gap(px(10.))
                .child(field_box(
                    t.t("task.task-ratio"),
                    control_input(&self.seed_ratio.input, palette)
                        .aria_label(t.t("task.task-ratio")),
                    palette,
                ))
                .child(field_box(
                    t.t("task.seeding-for"),
                    control_input(&self.seed_time.input, palette)
                        .aria_label(t.t("task.seeding-for")),
                    palette,
                )),
        }
    }
}

impl Render for EditTaskView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();
        let tabs: &[EditTab] = if self.is_bt {
            &[EditTab::Trackers, EditTab::Network, EditTab::Seeding]
        } else {
            &[EditTab::General, EditTab::Sources, EditTab::Network]
        };
        if !tabs.contains(&self.tab) {
            self.tab = tabs[0];
        }
        let active_idx = tabs.iter().position(|&tb| tb == self.tab).unwrap_or(0);
        let tab_items: Vec<SegTabItem> = tabs
            .iter()
            .copied()
            .map(|tb| {
                SegTabItem::new(
                    SharedString::from(format!("edit-tab-{tb:?}")),
                    t.t(tb.label_key()),
                    cx.listener(move |this, _, _, cx| {
                        this.tab = tb;
                        cx.notify();
                    }),
                )
            })
            .collect();

        let body = v_flex()
            .gap(px(12.))
            .child(segmented_tabs(
                "edit-tab-pill",
                active_idx,
                tab_items,
                t.is_rtl(),
                palette,
                window,
                cx,
            ))
            .child(mo_enter(
                self.render_tab_content(&t, palette),
                SharedString::from(format!("edit-body-{:?}", self.tab)),
                EnterPreset::TabEnter,
                cx,
            ))
            .when_some(self.error.clone(), |col, err| {
                col.child(status_banner(err, true, palette))
            });

        let footer = h_flex()
            .gap(px(8.))
            .child(
                UiBtn::new("edit-cancel", t.t("app.cancel"))
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, w, cx| {
                        if !this.busy {
                            (this.on_cancel)(w, cx);
                        }
                    }))
                    .render(palette, cx),
            )
            .child(
                UiBtn::new("edit-save", t.t("task.edit-confirm"))
                    .primary()
                    .loading(self.busy)
                    .on_click(cx.listener(|this, _, w, cx| this.save(w, cx)))
                    .render(palette, cx),
            );

        ModalFrame::new(
            "edit-task-dialog",
            px(460.),
            t.t("task.edit-dialog-title"),
            body,
        )
        .closable(
            "edit-close",
            cx.listener(|this, _, w, cx| {
                if !this.busy {
                    (this.on_cancel)(w, cx);
                }
            }),
        )
        .footer(footer)
        .render(palette)
    }
}
