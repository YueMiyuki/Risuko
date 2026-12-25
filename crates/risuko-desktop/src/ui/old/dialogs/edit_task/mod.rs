mod seeding;

use std::collections::BTreeSet;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::input::{Enter as InputEnter, InputEvent, InputState, TextareaState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, App, AppContext as _, Context, Div, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
};
use risuko_core::i18n::I18n;
use risuko_core::utils::seeding_rule::SeedingRule;
use risuko_core::RisukoCore;
use serde_json::{json, Map, Value};

use crate::ui::dialogs::history_dir::render_history_dir_popover;
use crate::ui::model::{TaskDetailModel, TaskStatus};
use crate::ui::motion::{mo_enter, EnterPreset};
use crate::ui::paragraph::paragraph;
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{mono_font_family, sp, RisukoPalette};
use crate::ui::toast::{self, spawn_core_result};
use crate::ui::widgets::{
    field_box, segmented_tabs, status_banner, BtnSize, IconBtn, ModalFrame, SegTabItem, UiBtn,
};
use crate::ui::{
    control_input, control_textarea, header_value, input_is_composing, mono_textarea,
    prompt_directory, BoxUiAction,
};

use self::seeding::{render_seeding_tab, SeedingForm, UploadKind};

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

#[derive(Clone, Copy, PartialEq, Eq)]
enum EditStage {
    Loading,
    Ready,
    Submitting,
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
        self.input
            .update(cx, |s, cx| s.set_value(val.clone(), window, cx));
        self.initial = val;
    }

    fn value(&self, cx: &App) -> String {
        self.input.read(cx).value().trim().to_string()
    }

    fn is_changed(&self, cx: &App) -> bool {
        self.value(cx) != self.initial.trim()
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
        self.input
            .update(cx, |s, cx| s.set_value(val.clone(), window, cx));
        self.initial = val;
    }

    fn value(&self, cx: &App) -> String {
        self.input.read(cx).value().trim().to_string()
    }

    fn is_changed(&self, cx: &App) -> bool {
        self.value(cx) != self.initial.trim()
    }
}

struct NetworkFields {
    proxy: TrackedInput,
    ua: TrackedTextarea,
    referer: TrackedTextarea,
    cookie: TrackedTextarea,
    authorization: TrackedTextarea,
    other_headers: Vec<String>,
}

impl NetworkFields {
    fn new(t: &I18n, window: &mut Window, cx: &mut App) -> Self {
        Self {
            proxy: TrackedInput::new(t.t("task.task-proxy-placeholder"), window, cx),
            ua: TrackedTextarea::new(2, "", window, cx),
            referer: TrackedTextarea::new(2, "", window, cx),
            cookie: TrackedTextarea::new(2, "", window, cx),
            authorization: TrackedTextarea::new(2, "", window, cx),
            other_headers: Vec::new(),
        }
    }

    fn any_changed(&self, cx: &App) -> bool {
        self.proxy.is_changed(cx)
            || self.ua.is_changed(cx)
            || self.referer.is_changed(cx)
            || self.cookie.is_changed(cx)
            || self.authorization.is_changed(cx)
    }

    fn apply_patch(&self, options: &mut Map<String, Value>, cx: &App) {
        if self.proxy.is_changed(cx) {
            options.insert("all-proxy".into(), Value::String(self.proxy.value(cx)));
        }
        if self.ua.is_changed(cx) {
            options.insert(
                "user-agent".into(),
                Value::String(header_value(&self.ua.value(cx))),
            );
        }
        if self.referer.is_changed(cx) {
            options.insert(
                "referer".into(),
                Value::String(header_value(&self.referer.value(cx))),
            );
        }
        if self.cookie.is_changed(cx) || self.authorization.is_changed(cx) || self.ua.is_changed(cx)
        {
            let mut hdrs: Vec<Value> = self
                .other_headers
                .iter()
                .cloned()
                .map(Value::String)
                .collect();
            let ua = header_value(&self.ua.value(cx));
            let cookie = header_value(&self.cookie.value(cx));
            let auth = header_value(&self.authorization.value(cx));
            if !ua.is_empty() {
                hdrs.push(Value::String(format!("User-Agent: {ua}")));
            }
            if !cookie.is_empty() {
                hdrs.push(Value::String(format!("Cookie: {cookie}")));
            }
            if !auth.is_empty() {
                hdrs.push(Value::String(format!("Authorization: {auth}")));
            }
            options.insert("header".into(), Value::Array(hdrs));
            if cookie.is_empty() {
                options.insert("cookie".into(), Value::Null);
            } else {
                options.insert("cookie".into(), Value::String(cookie));
            }
        }
    }
}

pub struct EditTaskView {
    pub(super) core: Arc<RisukoCore>,
    gid: String,
    task_name: String,
    is_bt: bool,
    is_active: bool,
    uploads: bool,
    tab: EditTab,
    stage: EditStage,
    out: TrackedInput,
    dir: TrackedInput,
    split: TrackedInput,
    dl_limit: TrackedInput,
    primary_uri: TrackedTextarea,
    mirrors: Vec<String>,
    initial_mirrors: Vec<String>,
    mirror_draft: Entity<InputState>,
    existing_trackers: Vec<String>,
    trackers_to_add: Entity<TextareaState>,
    network: NetworkFields,
    seeding: SeedingForm,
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
        let out = TrackedInput::new(t.t("task.task-out-tips"), window, cx);
        let dir = TrackedInput::new(t.t("task.task-dir"), window, cx);
        let split = TrackedInput::new("16", window, cx);
        let dl_limit = TrackedInput::new(t.t("task.edit-speed-limit-placeholder"), window, cx);
        let primary_uri =
            TrackedTextarea::new(2, t.t("task.edit-primary-uri-placeholder"), window, cx);
        let mirror_draft =
            cx.new(|cx| InputState::new(window, cx).placeholder(t.t("task.mirror-placeholder")));
        let trackers_to_add = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(5)
                .placeholder(t.t("preferences.bt-tracker-input-tips"))
        });
        let network = NetworkFields::new(&t, window, cx);
        let seeding = SeedingForm::new(window, cx);

        for inp in [
            &out.input,
            &dir.input,
            &split.input,
            &dl_limit.input,
            &mirror_draft,
            &network.proxy.input,
            &seeding.ratio_input,
            &seeding.time_input,
        ] {
            cx.subscribe(inp, |_, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify();
                }
            })
            .detach();
        }
        for area in [
            &primary_uri.input,
            &trackers_to_add,
            &network.ua.input,
            &network.referer.input,
            &network.cookie.input,
            &network.authorization.input,
        ] {
            cx.subscribe(area, |_, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify();
                }
            })
            .detach();
        }

        let mut view = Self {
            core,
            gid,
            task_name: String::new(),
            is_bt: false,
            is_active: false,
            uploads: false,
            tab: EditTab::General,
            stage: EditStage::Loading,
            out,
            dir,
            split,
            dl_limit,
            primary_uri,
            mirrors: Vec::new(),
            initial_mirrors: Vec::new(),
            mirror_draft,
            existing_trackers: Vec::new(),
            trackers_to_add,
            network,
            seeding,
            error: None,
            on_done: Box::new(on_done),
            on_cancel: Box::new(on_cancel),
        };
        view.load_existing(window, cx);
        view
    }

    pub fn is_busy(&self) -> bool {
        self.stage == EditStage::Submitting
    }

    pub(super) fn show_seeding_tab(&self) -> bool {
        self.uploads
    }

    fn load_existing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let gid = self.gid.clone();
        spawn_core_result(
            &self.core,
            move |c| async move { c.task_detail(&gid).await },
            window,
            cx,
            |v, res, w, cx| {
                v.stage = EditStage::Ready;
                match res {
                    Ok(snap) => {
                        v.apply_loaded_snapshot(snap, w, cx);
                        cx.notify();
                    }
                    Err(e) => {
                        let msg = if e.trim().is_empty() {
                            v.core.i18n().t("task.edit-fail")
                        } else {
                            e
                        };
                        toast::error(msg, w, cx);
                        (v.on_cancel)(w, cx);
                    }
                }
            },
        );
    }

    fn apply_loaded_snapshot(
        &mut self,
        snap: risuko_core::TaskDetailSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let raw_task = snap.task.clone();
        let model = TaskDetailModel::from(snap);
        self.task_name = model.task.name.clone();
        self.is_bt = model.task.is_bt;
        self.is_active = matches!(model.task.status, TaskStatus::Active { .. });
        self.uploads = model.task.uploads;
        self.tab = if self.is_bt {
            EditTab::Trackers
        } else {
            EditTab::General
        };

        let opts_map = model.options.as_object().cloned().unwrap_or_default();
        let opt = |k: &str| opt_str(&model.options, k);
        let fallback_out = model
            .task
            .files
            .first()
            .and_then(|f| Path::new(&f.path).file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        self.out
            .set_initial(first_non_empty(opt("out"), fallback_out), window, cx);
        self.dir.set_initial(
            first_non_empty(model.task.dir.clone(), opt("dir")),
            window,
            cx,
        );
        let split_val = opt("split")
            .parse::<u32>()
            .ok()
            .filter(|&n| n > 0)
            .map(|n| n.clamp(1, 128))
            .unwrap_or(16);
        self.split.set_initial(split_val.to_string(), window, cx);
        self.dl_limit
            .set_initial(normalize_limit(&opt("max-download-limit")), window, cx);

        let uris = extract_task_uris(&raw_task);
        self.primary_uri
            .set_initial(uris.first().cloned().unwrap_or_default(), window, cx);
        self.mirrors = uris.into_iter().skip(1).collect();
        self.initial_mirrors = self.mirrors.clone();

        let (hdr_cookie, hdr_auth, hdr_ua, others) =
            split_header_lines(model.options.get("header"));
        self.network.other_headers = others;
        self.network.proxy.set_initial(opt("all-proxy"), window, cx);
        self.network
            .ua
            .set_initial(first_non_empty(hdr_ua, opt("user-agent")), window, cx);
        self.network.referer.set_initial(opt("referer"), window, cx);
        self.network
            .cookie
            .set_initial(first_non_empty(opt("cookie"), hdr_cookie), window, cx);
        self.network.authorization.set_initial(hdr_auth, window, cx);

        let mut combined_trackers = model.task.trackers.join("\n");
        let opt_tr = opt("bt-tracker");
        if !opt_tr.is_empty() {
            if !combined_trackers.is_empty() {
                combined_trackers.push('\n');
            }
            combined_trackers.push_str(&opt_tr);
        }
        self.existing_trackers = parse_tracker_lines(&combined_trackers);

        let seeding_state = SeedingRule::state_from_options(&opts_map);
        let upload_kind = if raw_task
            .get("ed2kLink")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
        {
            UploadKind::Ed2k
        } else {
            UploadKind::Bt
        };
        self.seeding
            .load_from(seeding_state, &raw_task, upload_kind, window, cx);
    }

    fn can_add_mirror(&self, cx: &App) -> bool {
        let cand = self.mirror_draft.read(cx).value().trim().to_string();
        if cand.is_empty() {
            return false;
        }
        let lower = cand.to_ascii_lowercase();
        if self.primary_uri.value(cx).to_ascii_lowercase() == lower {
            return false;
        }
        !self
            .mirrors
            .iter()
            .any(|m| m.trim().to_ascii_lowercase() == lower)
    }

    fn add_mirror(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_add_mirror(cx) {
            return;
        }
        let cand = self.mirror_draft.read(cx).value().trim().to_string();
        self.mirrors.push(cand);
        self.mirror_draft
            .update(cx, |s, cx| s.set_value("", window, cx));
        cx.notify();
    }

    fn uris_changed(&self, cx: &App) -> bool {
        if self.is_bt {
            return false;
        }
        let next = self.collect_uris(cx);
        let mut prev = Vec::new();
        let init_p = self.primary_uri.initial.trim();
        if !init_p.is_empty() {
            prev.push(init_p.to_string());
        }
        prev.extend(
            self.initial_mirrors
                .iter()
                .map(|m| m.trim().to_string())
                .filter(|m| !m.is_empty()),
        );
        next != prev
    }

    fn collect_uris(&self, cx: &App) -> Vec<String> {
        let mut out = Vec::new();
        let p = self.primary_uri.value(cx);
        if !p.is_empty() {
            out.push(p);
        }
        out.extend(
            self.mirrors
                .iter()
                .map(|m| m.trim().to_string())
                .filter(|m| !m.is_empty()),
        );
        out
    }

    fn primary_uri_changed(&self, cx: &App) -> bool {
        !self.is_bt && self.primary_uri.is_changed(cx) && !self.primary_uri.value(cx).is_empty()
    }

    fn path_or_options_changed(&self, cx: &App) -> bool {
        let orig_split = parse_split_opt(&self.split.initial).unwrap_or(16);
        let cur_split = parse_split_opt(&self.split.value(cx)).unwrap_or(orig_split);
        let split_changed = !self.is_bt && cur_split != orig_split;
        let limit_changed =
            normalize_limit(&self.dl_limit.value(cx)) != normalize_limit(&self.dl_limit.initial);
        (!self.is_bt && (self.out.is_changed(cx) || self.dir.is_changed(cx)))
            || split_changed
            || limit_changed
            || self.network.any_changed(cx)
    }

    fn new_trackers(&self, cx: &App) -> Vec<String> {
        if !self.is_bt {
            return Vec::new();
        }
        let known: BTreeSet<String> = self
            .existing_trackers
            .iter()
            .map(|t| t.to_ascii_lowercase())
            .collect();
        parse_tracker_lines(&self.trackers_to_add.read(cx).value())
            .into_iter()
            .filter(|t| !known.contains(&t.to_ascii_lowercase()))
            .collect()
    }

    fn seeding_editable(&self) -> bool {
        self.show_seeding_tab() && !self.seeding.in_place()
    }

    fn has_changes(&self, cx: &App) -> bool {
        self.uris_changed(cx)
            || self.path_or_options_changed(cx)
            || !self.new_trackers(cx).is_empty()
            || self.seeding.is_changed(self.seeding_editable(), cx)
    }

    fn can_confirm(&self, cx: &App) -> bool {
        if self.stage != EditStage::Ready || !self.has_changes(cx) {
            return false;
        }
        if !self.is_bt && (self.primary_uri.value(cx).is_empty() || self.dir.value(cx).is_empty()) {
            return false;
        }
        !self.seeding.is_limits_invalid(self.seeding_editable(), cx)
    }

    fn build_patch(&self, cx: &App) -> Option<Map<String, Value>> {
        let mut patch = Map::new();
        let mut options = Map::new();
        if !self.is_bt && self.uris_changed(cx) {
            patch.insert("uris".into(), json!(self.collect_uris(cx)));
        }
        if !self.is_bt && self.out.is_changed(cx) {
            patch.insert("out".into(), Value::String(self.out.value(cx)));
        }
        if !self.is_bt && self.dir.is_changed(cx) {
            patch.insert("dir".into(), Value::String(self.dir.value(cx)));
        }
        let orig_split = parse_split_opt(&self.split.initial).unwrap_or(16);
        let cur_split = parse_split_opt(&self.split.value(cx)).unwrap_or(orig_split);
        if !self.is_bt && cur_split != orig_split {
            options.insert("split".into(), Value::String(cur_split.to_string()));
        }
        let next_lim = normalize_limit(&self.dl_limit.value(cx));
        if next_lim != normalize_limit(&self.dl_limit.initial) {
            options.insert(
                "max-download-limit".into(),
                Value::String(if next_lim.is_empty() {
                    "0".into()
                } else {
                    next_lim
                }),
            );
        }
        self.network.apply_patch(&mut options, cx);
        self.seeding
            .apply_if_changed(self.seeding_editable(), &mut options, cx);
        let new_tr = self.new_trackers(cx);
        if !new_tr.is_empty() {
            patch.insert("trackers".into(), json!(new_tr));
        }
        if !options.is_empty() {
            patch.insert("options".into(), Value::Object(options));
        }
        (!patch.is_empty()).then_some(patch)
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_confirm(cx) {
            return;
        }
        let Some(patch) = self.build_patch(cx) else {
            toast::info(self.core.i18n().t("task.edit-no-changes"), window, cx);
            return;
        };
        let gid = self.gid.clone();
        self.stage = EditStage::Submitting;
        self.error = None;
        cx.notify();
        spawn_core_result(
            &self.core,
            move |c| async move { c.update_task(&gid, Value::Object(patch)).await.map(|_| ()) },
            window,
            cx,
            |v, res, w, cx| {
                v.stage = EditStage::Ready;
                match res {
                    Ok(()) => {
                        toast::success(v.core.i18n().t("task.edit-success"), w, cx);
                        (v.on_done)(w, cx);
                    }
                    Err(e) => {
                        let msg = if e.trim().is_empty() {
                            v.core.i18n().t("task.edit-fail")
                        } else {
                            e
                        };
                        toast::error(msg.clone(), w, cx);
                        v.error = Some(msg);
                        cx.notify();
                    }
                }
            },
        );
    }

    fn render_general_tab(&self, t: &I18n, palette: RisukoPalette, cx: &mut Context<Self>) -> Div {
        let weak_sel = cx.weak_entity();
        let weak_chg = cx.weak_entity();
        let history_btn = render_history_dir_popover(
            "edit-task-dir-hist",
            self.core.clone(),
            palette,
            Rc::new(move |dir, w, cx| {
                let _ = weak_sel.update(cx, |this, cx| {
                    this.dir.input.update(cx, |s, cx| s.set_value(dir, w, cx));
                    cx.notify();
                });
            }),
            Rc::new(move |_, cx| {
                let _ = weak_chg.update(cx, |_, cx| cx.notify());
            }),
        );
        v_flex()
            .gap(gap::GROUP)
            .child(field_box(
                t.t("task.task-out"),
                control_input(&self.out.input, palette, cx).aria_label(t.t("task.task-out")),
                palette,
            ))
            .child(field_box(
                t.t("task.task-dir"),
                h_flex()
                    .flex_row_dir(cx)
                    .items_center()
                    .gap(gap::BOUND)
                    .child(history_btn)
                    .child(
                        div().flex_1().min_w_0().child(
                            control_input(&self.dir.input, palette, cx)
                                .readonly(true)
                                .aria_label(t.t("task.task-dir")),
                        ),
                    )
                    .child(
                        IconBtn::new("edit-browse-dir", IconName::FolderOpen)
                            .input_addon()
                            .tooltip(t.t("app.browse"))
                            .on_click(cx.listener(|this, _, w, cx| {
                                let rx = prompt_directory(cx);
                                let core = this.core.clone();
                                cx.spawn_in(w, async move |ent, cx| {
                                    if let Ok(Ok(Some(paths))) = rx.await {
                                        if let Some(p) = paths.into_iter().next() {
                                            let s = p.to_string_lossy().into_owned();
                                            let s_rec = s.clone();
                                            crate::ui::spawn_on_core(&core, move |c| async move {
                                                let _ = c.record_history_directory(&s_rec).await;
                                            });
                                            let _ = ent.update_in(cx, |v, w, cx| {
                                                v.dir
                                                    .input
                                                    .update(cx, |st, cx| st.set_value(s, w, cx));
                                                cx.notify();
                                            });
                                        }
                                    }
                                })
                                .detach();
                            }))
                            .render(palette),
                    ),
                palette,
            ))
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .items_start()
                    .gap(gap::GROUP)
                    .child(
                        div().flex_1().min_w_0().child(field_box(
                            t.t("task.task-split"),
                            control_input(&self.split.input, palette, cx)
                                .aria_label(t.t("task.task-split")),
                            palette,
                        )),
                    )
                    .child(
                        div().flex_1().min_w_0().child(field_box(
                            t.t("task.edit-speed-limit"),
                            control_input(&self.dl_limit.input, palette, cx)
                                .aria_label(t.t("task.edit-speed-limit")),
                            palette,
                        )),
                    ),
            )
    }

    fn render_sources_tab(&self, t: &I18n, palette: RisukoPalette, cx: &mut Context<Self>) -> Div {
        let mut mirror_list = v_flex().gap(gap::BOUND);
        for (idx, m) in self.mirrors.iter().enumerate() {
            let m_tip = SharedString::from(m.clone());
            mirror_list = mirror_list.child(
                h_flex()
                    .flex_row_dir(cx)
                    .items_center()
                    .gap(gap::PEER)
                    .px(inset::CONTROL)
                    .py(inset::CHIP)
                    .rounded(px(6.))
                    .border_1()
                    .border_color(palette.border)
                    .child(
                        div()
                            .id(SharedString::from(format!("edit-mirror-txt-{idx}")))
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(mono_font_family())
                            .text_size(sp(11.))
                            .text_color(palette.text_1)
                            .tooltip(move |w, cx| Tooltip::new(m_tip.clone()).build(w, cx))
                            .tooltip_show_delay(Duration::from_millis(300))
                            .child(m.clone()),
                    )
                    .child(
                        IconBtn::new(
                            SharedString::from(format!("edit-rm-mirror-{idx}")),
                            IconName::X,
                        )
                        .size_px(20., 12.)
                        .danger()
                        .tooltip(t.t("task.mirror-remove"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if idx < this.mirrors.len() {
                                this.mirrors.remove(idx);
                                cx.notify();
                            }
                        }))
                        .render(palette),
                    ),
            );
        }
        v_flex()
            .gap(gap::GROUP)
            .child(field_box(
                t.t("task.edit-primary-uri"),
                mono_textarea(&self.primary_uri.input, palette, cx)
                    .aria_label(t.t("task.edit-primary-uri")),
                palette,
            ))
            .child(
                v_flex()
                    .gap(gap::PEER)
                    .child(
                        div()
                            .text_size(sp(11.5))
                            .font_medium()
                            .text_color(palette.text_2)
                            .child(t.t("task.edit-mirrors")),
                    )
                    .child(
                        div()
                            .text_size(sp(11.))
                            .text_color(palette.text_3)
                            .child(paragraph(t.t("task.mirror-hint"))),
                    )
                    .when(!self.mirrors.is_empty(), |col| col.child(mirror_list))
                    .child(
                        h_flex()
                            .flex_row_dir(cx)
                            .gap(gap::PEER)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .on_action(cx.listener(|this, ev: &InputEnter, w, cx| {
                                        if !ev.secondary && !ev.shift && !input_is_composing(w, cx)
                                        {
                                            cx.stop_propagation();
                                            this.add_mirror(w, cx);
                                        }
                                    }))
                                    .child(
                                        control_input(&self.mirror_draft, palette, cx)
                                            .font_family(mono_font_family()),
                                    ),
                            )
                            .child(
                                UiBtn::new("edit-mirror-add", t.t("task.edit-mirror-add"))
                                    .size(BtnSize::Sm)
                                    .height_px(34.)
                                    .disabled(!self.can_add_mirror(cx))
                                    .on_click(cx.listener(|this, _, w, cx| this.add_mirror(w, cx)))
                                    .render(palette, cx),
                            ),
                    ),
            )
    }

    fn render_trackers_tab(&self, t: &I18n, palette: RisukoPalette, cx: &App) -> Div {
        let mut existing = v_flex()
            .id("edit-existing-trackers")
            .max_h(px(144.))
            .gap(gap::BOUND);
        for (idx, tr) in self.existing_trackers.iter().enumerate() {
            let tip = SharedString::from(tr.clone());
            existing = existing.child(
                div()
                    .id(SharedString::from(format!("edit-existing-tr-{idx}")))
                    .px(inset::CONTROL)
                    .py(inset::CHIP)
                    .rounded(px(5.))
                    .border_1()
                    .border_color(palette.border)
                    .bg(palette.surface_1)
                    .truncate()
                    .font_family(mono_font_family())
                    .text_size(sp(11.))
                    .text_color(palette.text_1)
                    .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                    .tooltip_show_delay(Duration::from_millis(300))
                    .child(tr.clone()),
            );
        }
        v_flex()
            .gap(gap::GROUP)
            .when(!self.existing_trackers.is_empty(), |col| {
                col.child(
                    v_flex()
                        .gap(gap::BOUND)
                        .child(
                            div()
                                .text_size(sp(11.))
                                .text_color(palette.text_3)
                                .child(t.t("preferences.bt-tracker")),
                        )
                        .child(existing.overflow_y_scrollbar()),
                )
            })
            .child(field_box(
                t.t("task.edit-trackers-hint"),
                mono_textarea(&self.trackers_to_add, palette, cx),
                palette,
            ))
    }

    fn render_network_tab(&self, t: &I18n, palette: RisukoPalette, cx: &App) -> Div {
        v_flex()
            .gap(gap::GROUP)
            .child(field_box(
                t.t("task.task-proxy"),
                control_input(&self.network.proxy.input, palette, cx)
                    .aria_label(t.t("task.task-proxy")),
                palette,
            ))
            .child(field_box(
                t.t("task.task-user-agent"),
                control_textarea(&self.network.ua.input, palette)
                    .aria_label(t.t("task.task-user-agent")),
                palette,
            ))
            .child(field_box(
                t.t("task.task-referer"),
                control_textarea(&self.network.referer.input, palette)
                    .aria_label(t.t("task.task-referer")),
                palette,
            ))
            .child(field_box(
                t.t("task.task-cookie"),
                control_textarea(&self.network.cookie.input, palette)
                    .aria_label(t.t("task.task-cookie")),
                palette,
            ))
            .child(field_box(
                t.t("task.task-authorization"),
                control_textarea(&self.network.authorization.input, palette)
                    .aria_label(t.t("task.task-authorization")),
                palette,
            ))
    }
    fn visible_tabs(&self) -> Vec<EditTab> {
        let mut tabs = if self.is_bt {
            vec![EditTab::Trackers, EditTab::Network]
        } else {
            vec![EditTab::General, EditTab::Sources, EditTab::Network]
        };
        if self.show_seeding_tab() {
            tabs.push(EditTab::Seeding);
        }
        tabs
    }

    fn render_footer(&self, t: &I18n, palette: RisukoPalette, cx: &mut Context<Self>) -> Div {
        let submitting = self.stage == EditStage::Submitting;
        let can_ok = self.can_confirm(cx);
        h_flex()
            .flex_row_dir(cx)
            .gap(gap::PEER)
            .child(
                UiBtn::new("edit-cancel", t.t("app.cancel"))
                    .ghost()
                    .disabled(submitting)
                    .on_click(cx.listener(|this, _, w, cx| {
                        if !this.is_busy() {
                            (this.on_cancel)(w, cx);
                        }
                    }))
                    .render(palette, cx),
            )
            .child(
                UiBtn::new("edit-save", t.t("task.edit-confirm"))
                    .primary()
                    .loading(submitting)
                    .disabled(!can_ok)
                    .on_click(cx.listener(|this, _, w, cx| this.save(w, cx)))
                    .render(palette, cx),
            )
    }
}

impl EditTaskView {
    fn render_active_tab_section(
        &self,
        tabs: &[EditTab],
        t: &I18n,
        palette: RisukoPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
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
        let tab_content = match self.tab {
            EditTab::General => self.render_general_tab(t, palette, cx),
            EditTab::Sources => self.render_sources_tab(t, palette, cx),
            EditTab::Trackers => self.render_trackers_tab(t, palette, cx),
            EditTab::Network => self.render_network_tab(t, palette, cx),
            EditTab::Seeding => render_seeding_tab(self, t, palette, cx),
        };
        v_flex()
            .gap(gap::GROUP)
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
                tab_content,
                SharedString::from(format!("edit-body-{:?}", self.tab)),
                EnterPreset::TabEnter,
                cx,
            ))
    }
}

impl Render for EditTaskView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();
        let tabs = self.visible_tabs();
        if !tabs.contains(&self.tab) {
            self.tab = tabs[0];
        }
        let show_restart_warn = self.stage != EditStage::Loading
            && self.is_active
            && !self.is_bt
            && (self.uris_changed(cx) || self.path_or_options_changed(cx));
        let show_progress_warn = self.stage != EditStage::Loading && self.primary_uri_changed(cx);
        let max_body_h = window.viewport_size().height * 0.65;
        let width = (window.viewport_size().width * 0.92).min(px(576.));

        let body = v_flex()
            .id("edit-task-body-scroll")
            .max_h(max_body_h)
            .gap(gap::GROUP)
            .when(!self.task_name.is_empty(), |col| {
                col.child(
                    div()
                        .truncate()
                        .text_size(sp(12.))
                        .font_medium()
                        .text_color(palette.text_1)
                        .child(self.task_name.clone()),
                )
            })
            .when(self.stage == EditStage::Loading, |col| {
                col.child(
                    div()
                        .py(inset::EMPTY)
                        .text_center()
                        .text_size(sp(12.))
                        .text_color(palette.text_3)
                        .child("…"),
                )
            })
            .when(self.stage != EditStage::Loading, |col| {
                col.child(self.render_active_tab_section(&tabs, &t, palette, window, cx))
            })
            .when(show_restart_warn, |col| {
                col.child(amber_banner(t.t("task.edit-restart-warning"), palette))
            })
            .when(show_progress_warn, |col| {
                col.child(amber_banner(t.t("task.edit-progress-warning"), palette))
            })
            .when_some(self.error.clone(), |col, err| {
                col.child(status_banner(err, true, palette))
            });

        ModalFrame::new(
            "edit-task-dialog",
            width,
            t.t("task.edit-dialog-title"),
            body.overflow_y_scrollbar(),
        )
        .icon_badge(IconName::Pencil, palette.primary, palette.primary_soft)
        .closable(
            "edit-close",
            t.t("window.close"),
            cx.listener(|this, _, w, cx| {
                if !this.is_busy() {
                    (this.on_cancel)(w, cx);
                }
            }),
        )
        .footer(self.render_footer(&t, palette, cx))
        .render(palette, cx)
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
    if a.trim().is_empty() {
        b
    } else {
        a
    }
}

fn normalize_limit(raw: &str) -> String {
    let s = raw.trim();
    if s.is_empty() || s == "0" {
        String::new()
    } else {
        s.to_string()
    }
}

fn amber_banner(text: String, palette: RisukoPalette) -> Div {
    div()
        .w_full()
        .px(inset::WELL)
        .py(inset::CONTROL)
        .rounded(px(6.))
        .bg(palette.warning_soft)
        .border_1()
        .border_color(palette.warning.opacity(0.35))
        .text_size(sp(12.))
        .text_color(palette.badge_fg(crate::ui::toast::ToastKind::Warning))
        .child(paragraph(text))
}

fn parse_split_opt(raw: &str) -> Option<u32> {
    raw.trim()
        .parse::<u32>()
        .ok()
        .filter(|&n| n > 0)
        .map(|n| n.clamp(1, 128))
}

fn extract_task_uris(raw_task: &Value) -> Vec<String> {
    raw_task
        .get("files")
        .and_then(Value::as_array)
        .and_then(|files| files.first())
        .and_then(|f| f.get("uris"))
        .and_then(Value::as_array)
        .map(|uris| {
            uris.iter()
                .filter_map(|u| u.get("uri").and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn split_header_lines(header: Option<&Value>) -> (String, String, String, Vec<String>) {
    let mut cookie = String::new();
    let mut auth = String::new();
    let mut ua = String::new();
    let mut others = Vec::new();
    let lines: Vec<String> = match header {
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        Some(Value::String(s)) => s.lines().map(str::to_string).collect(),
        _ => Vec::new(),
    };
    for line in lines {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let val = v.trim();
        match k.trim().to_ascii_lowercase().as_str() {
            "cookie" if cookie.is_empty() => cookie = val.to_string(),
            "authorization" if auth.is_empty() => auth = val.to_string(),
            "user-agent" if ua.is_empty() => ua = val.to_string(),
            "cookie" | "authorization" | "user-agent" => {}
            _ => others.push(line.trim().to_string()),
        }
    }
    (cookie, auth, ua, others)
}

fn parse_tracker_lines(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for part in text.split(['\n', '\r', ',']) {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let key = trimmed.to_ascii_lowercase();
        if seen.insert(key) {
            out.push(trimmed.to_string());
        }
    }
    out
}
