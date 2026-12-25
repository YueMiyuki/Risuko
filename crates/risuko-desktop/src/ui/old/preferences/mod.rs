mod advanced;
mod advanced_extra;
mod appearance;
mod basic;
mod cloud_sinks;
mod helpers;
mod save;
mod search;
mod state;
mod sync;
mod usenet;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::base::{LayoutDirection, LogicalStyledExt as _};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::select::SelectEvent;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, AnyElement, AppContext as _, Context, Div, Entity, Focusable as _,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render, ScrollHandle,
    StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _, Window,
};
use risuko_core::cookie_ops::CookieEntryView;
use risuko_core::engine::upload::{UploadRule, UploadSinkRecord};
use risuko_core::preferences::DOH_PROVIDERS;
use risuko_core::search_index::PreferenceTab;
use risuko_core::RisukoCore;
use serde_json::{json, Value};

use crate::shell::{
    os_services,
    protocol_handlers::{self, DefaultProtocolClients},
};
use crate::ui::dialogs::modals::{render_script_approval_body, script_approval_copy};
use crate::ui::model::BackgroundRefreshMode;
use crate::ui::motion::page_swap;
use crate::ui::spacing::{gap, inset, page_inset};
use crate::ui::theme::RisukoPalette;
use crate::ui::toast::{self, spawn_core_result};
use crate::ui::widgets::{page_header, segmented_tabs, BtnSize, ModalFrame, SegTabItem, UiBtn};
use crate::ui::{
    input_is_composing, search_input, BoxUiAction, BoxUiActionArg, Choice, NavSection,
};

use self::helpers::{
    cfg_bool, cfg_str, checkbox_row, render_confirm_modal, sink_meta, ConfirmModalSpec, SpeedUnit,
};
use self::search::{section_index_for_target, tab_icon, tab_label};
use self::state::{
    bt_encryption_choices, build_draft_from_config, create_advanced_inputs, create_basic_inputs,
    create_rule_dialog_inputs, create_sink_dialog_inputs, create_usenet_dialog_inputs,
    doh_provider_choices, file_allocation_choices, font_family_choices, language_choices,
    log_level_choices, m3u8_format_choices, make_select, retry_strategy_choices, rpc_host_choices,
    run_mode_choices, set_input_value, set_select_items_and_value, speed_unit_choices,
    sync_advanced_inputs_from_config, sync_basic_inputs_from_config, sync_usenet_limit_inputs,
    uri_selector_choices, usenet_cleanup_choices, AdvancedInputs, AdvancedSelects, BasicInputs,
    BasicSelects, PostActionChoice, PrefDraft, PrefModal, RuleDialogInputs, RuleDialogState,
    ScriptApprovalNext, ServerCheckState, SinkDialogInputs, SinkDialogState, SinkProtocol,
    UnsavedLeaveTarget, UploadJobRow, UsenetAuthMode, UsenetCleanupMode, UsenetDialogInputs,
    UsenetDialogState, UsenetSecurityMode,
};

pub struct PreferencesCallbacks {
    pub on_config_changed: BoxUiAction,
    pub on_open_login: BoxUiAction,
    pub on_leave_section: BoxUiActionArg<NavSection>,
}

const APP_RESTART_KEYS: &[&str] = &["log-dir-override", "log-level"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreferenceApplyEffect {
    Live,
    EngineRestarted,
    AppRestartRequired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SectionVisibility {
    Hidden,
    Visible,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SlskPasswordState {
    Unknown,
    Saved,
    Unset,
    Busy,
}

pub fn classify_preference_effect(
    prev: &Value,
    patch: &Value,
    engine_restarted: bool,
) -> PreferenceApplyEffect {
    let needs_app_restart = patch.as_object().is_some_and(|map| {
        map.iter()
            .any(|(k, next)| APP_RESTART_KEYS.contains(&k.as_str()) && prev.get(k) != Some(next))
    });
    if needs_app_restart {
        PreferenceApplyEffect::AppRestartRequired
    } else if engine_restarted {
        PreferenceApplyEffect::EngineRestarted
    } else {
        PreferenceApplyEffect::Live
    }
}

const PREF_TABS: [(PreferenceTab, &str); 6] = [
    (PreferenceTab::Basic, "pref-tab-basic"),
    (PreferenceTab::Appearance, "pref-tab-appearance"),
    (PreferenceTab::Advanced, "pref-tab-advanced"),
    (PreferenceTab::Usenet, "pref-tab-usenet"),
    (PreferenceTab::CloudSinks, "pref-tab-sinks"),
    (PreferenceTab::Sync, "pref-tab-sync"),
];

pub struct PreferencesView {
    pub(super) core: Arc<RisukoCore>,
    pub(super) config: Value,
    pub(super) original_snapshot: serde_json::Map<String, Value>,
    pub(super) tab: PreferenceTab,
    pub(super) search_input: Entity<InputState>,
    pub(super) content_scroll: ScrollHandle,
    pub(super) highlight_target: Option<String>,
    pub(super) highlight_seq: u64,
    pub(super) draft: PrefDraft,
    pub(super) basic_inputs: BasicInputs,
    pub(super) basic_selects: BasicSelects,
    pub(super) adv_inputs: AdvancedInputs,
    pub(super) adv_selects: AdvancedSelects,
    pub(super) usenet_inputs: UsenetDialogInputs,
    pub(super) usenet_dlg: UsenetDialogState,
    pub(super) sink_inputs: SinkDialogInputs,
    pub(super) sink_dlg: SinkDialogState,
    pub(super) rule_inputs: RuleDialogInputs,
    pub(super) rule_dlg: RuleDialogState,
    pub(super) modal: PrefModal,
    pub(super) cookie_entries: Vec<CookieEntryView>,
    pub(super) default_clients: DefaultProtocolClients,
    pub(super) default_clients_seq: u64,
    pub(super) sinks: Vec<UploadSinkRecord>,
    pub(super) default_sink_id: Option<String>,
    pub(super) upload_rules: Vec<UploadRule>,
    pub(super) upload_jobs: Vec<UploadJobRow>,
    pub(super) usenet_cred_status: BTreeMap<String, Option<bool>>,
    pub(super) slsk_password_state: SlskPasswordState,
    pub(super) testing_usenet_id: Option<String>,
    pub(super) testing_sink_id: Option<String>,
    pub(super) server_check: ServerCheckState,
    pub(super) script_test_output: Option<String>,
    pub(super) script_testing_count: u8,
    pub(super) tracker_syncing_count: u8,
    pub(super) tracker_picker_open: bool,
    pub(super) usenet_limits_expanded: bool,
    pub(super) sync_busy: bool,
    pub(super) rpc_reveal_seq: u64,
    pub(super) pbh_reveal_seq: u64,
    pub(super) last_locale_tag: String,
    custom_schemes: appearance::CustomSchemePickers,
    pending_scheme_patch: serde_json::Map<String, Value>,
    pending_scheme_save: Option<gpui_kit::Task<()>>,
    visibility: SectionVisibility,
    upload_poll: Option<gpui_kit::Task<()>>,
    pub(super) on_config_changed: BoxUiAction,
    pub(super) on_open_login: BoxUiAction,
    pub(super) on_leave_section: BoxUiActionArg<NavSection>,
    _subs: Vec<Subscription>,
}

impl PreferencesView {
    pub fn new(
        core: Arc<RisukoCore>,
        window: &mut Window,
        cx: &mut Context<Self>,
        callbacks: PreferencesCallbacks,
    ) -> Self {
        let config = core.get_config().unwrap_or_else(|_| json!({}));
        let t = core.i18n();
        let search_ph = t.t("preferences.search-placeholder");
        let search_ent = cx.new(|cx| InputState::new(window, cx).placeholder(search_ph));
        let draft = build_draft_from_config(&config, window, cx);
        let basic_inputs = create_basic_inputs(&t, window, cx);
        let adv_inputs = create_advanced_inputs(&t, window, cx);
        let usenet_inputs = create_usenet_dialog_inputs(&t, window, cx);
        let sink_inputs = create_sink_dialog_inputs(&t, window, cx);
        let rule_inputs = create_rule_dialog_inputs(&t, window, cx);

        sync_basic_inputs_from_config(&basic_inputs, &config, window, cx);
        sync_advanced_inputs_from_config(&adv_inputs, &config, window, cx);
        sync_usenet_limit_inputs(&usenet_inputs, &config, window, cx);

        let (basic_selects, adv_selects) = Self::build_selects(&config, &draft, &t, window, cx);
        let mut subs = Vec::new();
        subs.push(
            cx.subscribe_in(&search_ent, window, |_, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify();
                }
            }),
        );
        Self::wire_basic_select_subs(&basic_selects, &mut subs, window, cx);
        let custom_schemes = appearance::CustomSchemePickers::new(window, cx);
        custom_schemes.subscribe(&mut subs, window, cx);
        Self::wire_adv_select_subs(&adv_selects, &mut subs, window, cx);
        Self::wire_modal_select_subs(
            &usenet_inputs,
            &sink_inputs,
            &rule_inputs,
            &mut subs,
            window,
            cx,
        );

        let limits_adjusted = cfg_bool(&config, "usenet-limits-adjusted", false);
        let last_locale_tag = t.locale().to_string();
        let mut view = Self {
            core,
            config,
            original_snapshot: serde_json::Map::new(),
            tab: PreferenceTab::Basic,
            search_input: search_ent,
            content_scroll: ScrollHandle::new(),
            highlight_target: None,
            highlight_seq: 0,
            draft,
            basic_inputs,
            basic_selects,
            adv_inputs,
            adv_selects,
            usenet_inputs,
            usenet_dlg: UsenetDialogState::default(),
            sink_inputs,
            sink_dlg: SinkDialogState::default(),
            rule_inputs,
            rule_dlg: RuleDialogState::default(),
            modal: PrefModal::None,
            cookie_entries: Vec::new(),
            default_clients: DefaultProtocolClients::unqueried(),
            default_clients_seq: 0,
            sinks: Vec::new(),
            default_sink_id: None,
            upload_rules: Vec::new(),
            upload_jobs: Vec::new(),
            usenet_cred_status: BTreeMap::new(),
            slsk_password_state: SlskPasswordState::Unknown,
            testing_usenet_id: None,
            testing_sink_id: None,
            server_check: ServerCheckState::Idle,
            script_test_output: None,
            script_testing_count: 0,
            tracker_syncing_count: 0,
            tracker_picker_open: false,
            usenet_limits_expanded: limits_adjusted,
            sync_busy: false,
            rpc_reveal_seq: 0,
            pbh_reveal_seq: 0,
            last_locale_tag,
            custom_schemes,
            pending_scheme_patch: serde_json::Map::new(),
            pending_scheme_save: None,
            visibility: SectionVisibility::Hidden,
            upload_poll: None,
            on_config_changed: callbacks.on_config_changed,
            on_open_login: callbacks.on_open_login,
            on_leave_section: callbacks.on_leave_section,
            _subs: subs,
        };
        view.capture_original_snapshot(cx);
        view.sync_os_autostart_flag(window, cx);
        view.refresh_cloud_sinks_data(window, cx);
        view
    }

    fn sync_os_autostart_flag(&self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            let enabled = cx
                .background_executor()
                .spawn(async move { os_services::is_autostart_enabled() })
                .await;
            let _ = this.update(cx, |v, cx| {
                let orig = v
                    .original_snapshot
                    .get("open-at-login")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if v.draft.flag("open-at-login") == orig {
                    v.draft.set_flag("open-at-login", enabled);
                    v.original_snapshot
                        .insert("open-at-login".to_string(), json!(enabled));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn refresh_default_clients(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.default_clients.supported {
            return;
        }
        self.default_clients_seq += 1;
        let seq = self.default_clients_seq;
        cx.spawn_in(window, async move |this, cx| {
            let next = cx
                .background_executor()
                .spawn(async move { protocol_handlers::query_default_clients() })
                .await;
            let _ = this.update(cx, |v, cx| {
                // a toggle made since has newer state
                if v.default_clients_seq == seq {
                    v.default_clients = next;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn build_selects(
        config: &Value,
        draft: &PrefDraft,
        t: &risuko_core::i18n::I18n,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (BasicSelects, AdvancedSelects) {
        let cur_font = cfg_str(config, "font-family", "system");
        let cur_cleanup =
            UsenetCleanupMode::from_config(&cfg_str(config, "usenet-cleanup-mode", "keep-all"));
        let basic = BasicSelects {
            language: make_select(language_choices(), &draft.locale, window, cx),
            run_mode: make_select(run_mode_choices(t), &draft.run_mode.to_string(), window, cx),
            dl_unit: make_select(speed_unit_choices(), draft.dl_unit.as_str(), window, cx),
            ul_unit: make_select(speed_unit_choices(), draft.ul_unit.as_str(), window, cx),
            bt_ul_unit: make_select(speed_unit_choices(), draft.bt_ul_unit.as_str(), window, cx),
            retry_strategy: make_select(
                retry_strategy_choices(t),
                &draft.retry_strategy,
                window,
                cx,
            ),
            font_family: make_select(font_family_choices(t), &cur_font, window, cx),
        };
        let adv = AdvancedSelects {
            doh_provider: make_select(doh_provider_choices(t), &draft.doh_provider, window, cx),
            bt_encryption: make_select(
                bt_encryption_choices(t),
                &draft.bt_encryption_policy,
                window,
                cx,
            ),
            uri_selector: make_select(uri_selector_choices(t), &draft.uri_selector, window, cx),
            file_allocation: make_select(
                file_allocation_choices(t),
                &draft.file_allocation,
                window,
                cx,
            ),
            m3u8_format: make_select(m3u8_format_choices(), &draft.m3u8_format, window, cx),
            rpc_host: make_select(
                rpc_host_choices(t, &draft.rpc_host),
                &draft.rpc_host,
                window,
                cx,
            ),
            log_level: make_select(log_level_choices(), &draft.log_level, window, cx),
            usenet_cleanup: make_select(
                usenet_cleanup_choices(t),
                cur_cleanup.as_str(),
                window,
                cx,
            ),
        };
        (basic, adv)
    }

    fn wire_basic_select_subs(
        sels: &BasicSelects,
        subs: &mut Vec<Subscription>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        subs.push(cx.subscribe_in(
            &sels.language,
            window,
            |v, _, ev: &SelectEvent<Vec<Choice<String>>>, _, cx| {
                if let SelectEvent::Confirm(Some(val)) = ev {
                    v.draft.locale = val.clone();
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &sels.run_mode,
            window,
            |v, _, ev: &SelectEvent<Vec<Choice<String>>>, _, cx| {
                if let SelectEvent::Confirm(Some(val)) = ev {
                    v.draft.run_mode = val.parse::<u64>().unwrap_or(1).clamp(1, 2);
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &sels.dl_unit,
            window,
            |v, _, ev: &SelectEvent<Vec<Choice<String>>>, _, cx| {
                if let SelectEvent::Confirm(Some(val)) = ev {
                    v.draft.dl_unit = SpeedUnit::from_code(val);
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &sels.ul_unit,
            window,
            |v, _, ev: &SelectEvent<Vec<Choice<String>>>, _, cx| {
                if let SelectEvent::Confirm(Some(val)) = ev {
                    v.draft.ul_unit = SpeedUnit::from_code(val);
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &sels.bt_ul_unit,
            window,
            |v, _, ev: &SelectEvent<Vec<Choice<String>>>, _, cx| {
                if let SelectEvent::Confirm(Some(val)) = ev {
                    v.draft.bt_ul_unit = SpeedUnit::from_code(val);
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &sels.retry_strategy,
            window,
            |v, _, ev: &SelectEvent<Vec<Choice<String>>>, _, cx| {
                if let SelectEvent::Confirm(Some(val)) = ev {
                    v.draft.retry_strategy = val.clone();
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &sels.font_family,
            window,
            |v, _, ev: &SelectEvent<Vec<Choice<String>>>, w, cx| {
                if let SelectEvent::Confirm(Some(val)) = ev {
                    v.save_immediate_patch(json!({ "font-family": val }), w, cx);
                }
            },
        ));
    }

    fn wire_adv_select_subs(
        sels: &AdvancedSelects,
        subs: &mut Vec<Subscription>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        subs.push(cx.subscribe_in(
            &sels.doh_provider,
            window,
            |v, _, ev: &SelectEvent<Vec<Choice<String>>>, w, cx| {
                if let SelectEvent::Confirm(Some(val)) = ev {
                    v.draft.doh_provider = val.clone();
                    if val != "custom" {
                        if let Some((_, _, bootstrap)) =
                            DOH_PROVIDERS.iter().find(|(id, _, _)| id == val)
                        {
                            set_input_value(&v.adv_inputs.doh_bootstrap, bootstrap, w, cx);
                        }
                    }
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &sels.bt_encryption,
            window,
            |v, _, ev: &SelectEvent<Vec<Choice<String>>>, _, cx| {
                if let SelectEvent::Confirm(Some(val)) = ev {
                    v.draft.bt_encryption_policy = val.clone();
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &sels.uri_selector,
            window,
            |v, _, ev: &SelectEvent<Vec<Choice<String>>>, _, cx| {
                if let SelectEvent::Confirm(Some(val)) = ev {
                    v.draft.uri_selector = val.clone();
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &sels.file_allocation,
            window,
            |v, _, ev: &SelectEvent<Vec<Choice<String>>>, _, cx| {
                if let SelectEvent::Confirm(Some(val)) = ev {
                    v.draft.file_allocation = val.clone();
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &sels.m3u8_format,
            window,
            |v, _, ev: &SelectEvent<Vec<Choice<String>>>, _, cx| {
                if let SelectEvent::Confirm(Some(val)) = ev {
                    v.draft.m3u8_format = val.clone();
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &sels.rpc_host,
            window,
            |v, _, ev: &SelectEvent<Vec<Choice<String>>>, _, cx| {
                if let SelectEvent::Confirm(Some(val)) = ev {
                    v.draft.rpc_host = val.clone();
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &sels.log_level,
            window,
            |v, _, ev: &SelectEvent<Vec<Choice<String>>>, _, cx| {
                if let SelectEvent::Confirm(Some(val)) = ev {
                    v.draft.log_level = val.clone();
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &sels.usenet_cleanup,
            window,
            |v, _, ev: &SelectEvent<Vec<Choice<String>>>, w, cx| {
                if let SelectEvent::Confirm(Some(val)) = ev {
                    v.save_immediate_patch(json!({ "usenet-cleanup-mode": val }), w, cx);
                }
            },
        ));
    }

    fn wire_modal_select_subs(
        usenet: &UsenetDialogInputs,
        sink: &SinkDialogInputs,
        rule: &RuleDialogInputs,
        subs: &mut Vec<Subscription>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        subs.push(cx.subscribe_in(
            &usenet.security_select,
            window,
            |v, _, ev: &SelectEvent<Vec<Choice<String>>>, w, cx| {
                if let SelectEvent::Confirm(Some(val)) = ev {
                    let prev = v.usenet_dlg.security;
                    let next = UsenetSecurityMode::from_str_val(val);
                    let cur_port = v
                        .usenet_inputs
                        .port
                        .read(cx)
                        .value()
                        .trim()
                        .parse::<u16>()
                        .ok();
                    if cur_port == Some(prev.standard_port()) {
                        set_input_value(
                            &v.usenet_inputs.port,
                            &next.standard_port().to_string(),
                            w,
                            cx,
                        );
                    }
                    v.usenet_dlg.security = next;
                    if next != UsenetSecurityMode::Plain {
                        v.usenet_dlg.allow_plain = false;
                    }
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &usenet.auth_select,
            window,
            |v, _, ev: &SelectEvent<Vec<Choice<String>>>, _, cx| {
                if let SelectEvent::Confirm(Some(val)) = ev {
                    v.usenet_dlg.auth = UsenetAuthMode::from_str_val(val);
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &sink.protocol_select,
            window,
            |v, _, ev: &SelectEvent<Vec<Choice<String>>>, w, cx| {
                if let SelectEvent::Confirm(Some(val)) = ev {
                    v.sink_dlg.protocol = SinkProtocol::from_str_val(val);
                    v.sink_dlg.login_from.clear();
                    v.sync_saved_login_choices(w, cx);
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &sink.saved_login_select,
            window,
            |v, _, ev: &SelectEvent<Vec<Choice<String>>>, w, cx| {
                if let SelectEvent::Confirm(Some(val)) = ev {
                    v.apply_reusable_login(val, w, cx);
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &sink.post_action_select,
            window,
            |v, _, ev: &SelectEvent<Vec<Choice<String>>>, _, cx| {
                if let SelectEvent::Confirm(Some(val)) = ev {
                    v.sink_dlg.post_action = PostActionChoice::from_str_val(val);
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &rule.sink_select,
            window,
            |v, _, ev: &SelectEvent<Vec<Choice<String>>>, _, cx| {
                if let SelectEvent::Confirm(Some(val)) = ev {
                    v.rule_dlg.sink_id = val.clone();
                    cx.notify();
                }
            },
        ));
    }

    pub fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_input.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    pub fn open_tab(&mut self, tab_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(tab_id, "rpc-allow-any-dir" | "rpc-allow-origin-all") {
            self.perform_search_jump(
                PreferenceTab::Advanced,
                format!("preferences.{tab_id}"),
                window,
                cx,
            );
            return;
        }
        let next = match tab_id {
            "appearance" => PreferenceTab::Appearance,
            "advanced" => PreferenceTab::Advanced,
            t if t.starts_with("rpc-") => PreferenceTab::Advanced,
            "usenet" => PreferenceTab::Usenet,
            "cloud-sinks" | "sinks" => PreferenceTab::CloudSinks,
            "sync" => PreferenceTab::Sync,
            _ => PreferenceTab::Basic,
        };
        self.apply_tab_switch(next, window, cx);
    }

    pub fn request_leave_section(
        &mut self,
        next: NavSection,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if matches!(self.tab, PreferenceTab::Basic | PreferenceTab::Advanced)
            && self.has_unsaved_changes(cx)
        {
            self.modal = PrefModal::UnsavedChanges(UnsavedLeaveTarget::NavSection(next));
            cx.notify();
            true
        } else {
            false
        }
    }

    pub fn reload_config_snapshot(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Ok(cfg) = self.core.get_config() {
            self.config = cfg;
        }
        self.sync_locale_ui(window, cx);
        cx.notify();
    }

    pub fn set_visible(&mut self, visible: bool, window: &mut Window, cx: &mut Context<Self>) {
        let next = if visible {
            SectionVisibility::Visible
        } else {
            SectionVisibility::Hidden
        };
        if self.visibility == next {
            return;
        }
        self.visibility = next;
        if !visible {
            self.upload_poll = None;
            return;
        }
        if matches!(
            self.tab,
            PreferenceTab::CloudSinks | PreferenceTab::Advanced
        ) {
            self.refresh_cloud_sinks_data(window, cx);
        }
        self.refresh_slsk_password_state(window, cx);
        self.ensure_upload_jobs_poll(window, cx);
    }

    pub fn on_upload_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.visibility == SectionVisibility::Visible
            && matches!(
                self.tab,
                PreferenceTab::CloudSinks | PreferenceTab::Advanced
            )
        {
            self.refresh_cloud_sinks_data(window, cx);
        }
    }

    pub(super) fn resync_draft_and_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let t = self.core.i18n();
        self.draft = build_draft_from_config(&self.config, window, cx);
        sync_basic_inputs_from_config(&self.basic_inputs, &self.config, window, cx);
        sync_advanced_inputs_from_config(&self.adv_inputs, &self.config, window, cx);
        sync_usenet_limit_inputs(&self.usenet_inputs, &self.config, window, cx);
        self.sync_all_selects(&t, window, cx);
        self.capture_original_snapshot(cx);
    }

    pub(super) fn sync_locale_ui(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let t = self.core.i18n();
        if t.locale() == self.last_locale_tag {
            return;
        }
        self.last_locale_tag = t.locale().to_string();
        self.search_input.update(cx, |s, cx| {
            s.set_placeholder(t.t("preferences.search-placeholder"), window, cx);
        });
        let slsk_dir_ph = t.t("preferences.slsk-download-dir-input-tips");
        self.adv_inputs
            .slsk_dir
            .update(cx, |s, cx| s.set_placeholder(slsk_dir_ph, window, cx));
        let slsk_shares_ph = t.t("preferences.slsk-share-dirs-input-tips");
        self.adv_inputs
            .slsk_share_dirs
            .update(cx, |s, cx| s.set_placeholder(slsk_shares_ph, window, cx));
        self.sync_all_selects(&t, window, cx);
    }

    fn sync_all_selects(
        &self,
        t: &risuko_core::i18n::I18n,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync_basic_selects(t, window, cx);
        self.sync_adv_selects(t, window, cx);
    }

    fn sync_basic_selects(
        &self,
        t: &risuko_core::i18n::I18n,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        set_select_items_and_value(
            &self.basic_selects.language,
            language_choices(),
            &self.draft.locale,
            window,
            cx,
        );
        set_select_items_and_value(
            &self.basic_selects.run_mode,
            run_mode_choices(t),
            &self.draft.run_mode.to_string(),
            window,
            cx,
        );
        set_select_items_and_value(
            &self.basic_selects.dl_unit,
            speed_unit_choices(),
            self.draft.dl_unit.as_str(),
            window,
            cx,
        );
        set_select_items_and_value(
            &self.basic_selects.ul_unit,
            speed_unit_choices(),
            self.draft.ul_unit.as_str(),
            window,
            cx,
        );
        set_select_items_and_value(
            &self.basic_selects.bt_ul_unit,
            speed_unit_choices(),
            self.draft.bt_ul_unit.as_str(),
            window,
            cx,
        );
        set_select_items_and_value(
            &self.basic_selects.retry_strategy,
            retry_strategy_choices(t),
            &self.draft.retry_strategy,
            window,
            cx,
        );
        let cur_font = cfg_str(&self.config, "font-family", "system");
        set_select_items_and_value(
            &self.basic_selects.font_family,
            font_family_choices(t),
            &cur_font,
            window,
            cx,
        );
    }

    fn sync_adv_selects(
        &self,
        t: &risuko_core::i18n::I18n,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        set_select_items_and_value(
            &self.adv_selects.doh_provider,
            doh_provider_choices(t),
            &self.draft.doh_provider,
            window,
            cx,
        );
        set_select_items_and_value(
            &self.adv_selects.bt_encryption,
            bt_encryption_choices(t),
            &self.draft.bt_encryption_policy,
            window,
            cx,
        );
        set_select_items_and_value(
            &self.adv_selects.uri_selector,
            uri_selector_choices(t),
            &self.draft.uri_selector,
            window,
            cx,
        );
        set_select_items_and_value(
            &self.adv_selects.file_allocation,
            file_allocation_choices(t),
            &self.draft.file_allocation,
            window,
            cx,
        );
        set_select_items_and_value(
            &self.adv_selects.m3u8_format,
            m3u8_format_choices(),
            &self.draft.m3u8_format,
            window,
            cx,
        );
        set_select_items_and_value(
            &self.adv_selects.rpc_host,
            rpc_host_choices(t, &self.draft.rpc_host),
            &self.draft.rpc_host,
            window,
            cx,
        );
        set_select_items_and_value(
            &self.adv_selects.log_level,
            log_level_choices(),
            &self.draft.log_level,
            window,
            cx,
        );
        let cleanup = UsenetCleanupMode::from_config(&cfg_str(
            &self.config,
            "usenet-cleanup-mode",
            "keep-all",
        ));
        set_select_items_and_value(
            &self.adv_selects.usenet_cleanup,
            usenet_cleanup_choices(t),
            cleanup.as_str(),
            window,
            cx,
        );
    }

    pub(super) fn load_cookie_entries(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        spawn_core_result(
            &self.core,
            |c| async move { c.list_cookie_entries().await },
            window,
            cx,
            |v, res, _, cx| {
                v.cookie_entries = res.unwrap_or_default();
                cx.notify();
            },
        );
    }

    fn has_active_upload_jobs(&self) -> bool {
        self.visibility == SectionVisibility::Visible
            && self.tab == PreferenceTab::CloudSinks
            && self
                .upload_jobs
                .iter()
                .any(|j| matches!(j.status.as_str(), "active" | "queued"))
    }

    pub fn refresh_active_uploads(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_active_upload_jobs() {
            self.refresh_cloud_sinks_data(window, cx);
        }
    }

    fn ensure_upload_jobs_poll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.has_active_upload_jobs() {
            self.upload_poll = None;
            return;
        }
        if self.upload_poll.is_some() {
            return;
        }
        self.upload_poll = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let active = this.update_in(cx, |v, w, cx| {
                    let active = v.has_active_upload_jobs();
                    let mode = BackgroundRefreshMode::from_value(&v.config);
                    if active && mode.should_refresh_window(w) {
                        v.refresh_cloud_sinks_data(w, cx);
                    }
                    active
                });
                if !matches!(active, Ok(true)) {
                    break;
                }
            }
            let _ = this.update(cx, |v, _| v.upload_poll = None);
        }));
    }

    pub(super) fn request_tab_switch(
        &mut self,
        next: PreferenceTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if next == self.tab {
            return;
        }
        let leaving_form = matches!(self.tab, PreferenceTab::Basic | PreferenceTab::Advanced)
            && !matches!(next, PreferenceTab::Basic | PreferenceTab::Advanced);
        if leaving_form && self.has_unsaved_changes(cx) {
            self.modal = PrefModal::UnsavedChanges(UnsavedLeaveTarget::Tab(next));
            cx.notify();
            return;
        }
        self.apply_tab_switch(next, window, cx);
    }

    fn finish_leave_target(
        &mut self,
        target: UnsavedLeaveTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match target {
            UnsavedLeaveTarget::Tab(next) => self.apply_tab_switch(next, window, cx),
            UnsavedLeaveTarget::SearchJump { tab, target } => {
                self.perform_search_jump(tab, target, window, cx);
            }
            UnsavedLeaveTarget::NavSection(sec) => (self.on_leave_section)(sec, window, cx),
        }
    }

    fn apply_tab_switch(
        &mut self,
        next: PreferenceTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tab = next;
        match next {
            PreferenceTab::Advanced => {
                self.load_cookie_entries(window, cx);
                self.refresh_default_clients(window, cx);
            }
            PreferenceTab::Usenet => self.refresh_usenet_cred_statuses(window, cx),
            PreferenceTab::CloudSinks => self.refresh_cloud_sinks_data(window, cx),
            PreferenceTab::Sync => self.check_sync_server_health(window, cx),
            PreferenceTab::Basic | PreferenceTab::Appearance => {}
        }
        cx.notify();
    }

    pub(super) fn jump_to_search_target(
        &mut self,
        tab: PreferenceTab,
        target: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let leaving_form = matches!(self.tab, PreferenceTab::Basic | PreferenceTab::Advanced)
            && !matches!(tab, PreferenceTab::Basic | PreferenceTab::Advanced);
        if leaving_form && self.has_unsaved_changes(cx) {
            self.modal = PrefModal::UnsavedChanges(UnsavedLeaveTarget::SearchJump { tab, target });
            cx.notify();
            return;
        }
        self.perform_search_jump(tab, target, window, cx);
    }

    fn perform_search_jump(
        &mut self,
        tab: PreferenceTab,
        target: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        set_input_value(&self.search_input, "", window, cx);
        self.apply_tab_switch(tab, window, cx);
        let show_auto_update = !os_services::updates_via_package_manager();
        let sec_idx = section_index_for_target(
            tab,
            &target,
            show_auto_update,
            self.default_clients.supported,
        );
        self.content_scroll.scroll_to_item(sec_idx);
        self.highlight_target = Some(target);
        self.highlight_seq = self.highlight_seq.wrapping_add(1);
        let seq = self.highlight_seq;
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1400))
                .await;
            let _ = this.update(cx, |v, cx| {
                if v.highlight_seq == seq {
                    v.highlight_target = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn is_highlighted(&self, target: &str) -> bool {
        self.highlight_target.as_deref() == Some(target)
    }

    pub(super) fn highlight_starts_with(&self, prefix: &str) -> bool {
        self.highlight_target
            .as_deref()
            .is_some_and(|t| t.starts_with(prefix))
    }

    pub(super) fn draft_checkbox_row(
        &self,
        id: &'static str,
        key: &'static str,
        title: String,
        desc: Option<String>,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        checkbox_row(
            id,
            title,
            desc,
            self.draft.flag(key),
            palette,
            cx,
            cx.listener(move |v, val: &bool, _, cx| {
                v.draft.set_flag(key, *val);
                cx.notify();
            }),
        )
    }

    pub(super) fn render_form_footer(
        &self,
        t: &risuko_core::i18n::I18n,
        side: gpui_kit::Pixels,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        h_flex()
            .flex_row_dir(cx)
            .w_full()
            .justify_flex_end()
            .gap(gap::PEER)
            .px(side)
            .py(inset::WELL)
            .bg(palette.surface_1)
            .border_t_1()
            .border_color(palette.border)
            .child(
                UiBtn::new("pref-discard-all", t.t("preferences.discard"))
                    .size(BtnSize::Md)
                    .test_support()
                    .on_click(cx.listener(|v, _, w, cx| v.discard_draft_form(w, cx)))
                    .render(palette, cx),
            )
            .child(
                UiBtn::new("pref-save-all", t.t("preferences.save"))
                    .primary()
                    .size(BtnSize::Md)
                    .test_support()
                    .on_click(cx.listener(|v, _, w, cx| v.submit_draft_form(w, cx)))
                    .render(palette, cx),
            )
    }

    fn render_active_modal(
        &self,
        t: &risuko_core::i18n::I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        match &self.modal {
            PrefModal::None => None,
            PrefModal::UsenetProfile => Some(self.render_usenet_profile_modal(t, palette, cx)),
            PrefModal::CloudSink => Some(self.render_cloud_sink_modal(t, palette, cx)),
            PrefModal::CloudRule => Some(self.render_cloud_rule_modal(t, palette, cx)),
            PrefModal::UnsavedChanges { .. }
            | PrefModal::ConfirmP2pProxyRestart { .. }
            | PrefModal::ApproveCompletionScript { .. } => {
                self.render_form_confirm_modal(t, palette, cx)
            }
            PrefModal::ConfirmResetSession
            | PrefModal::ConfirmFactoryReset
            | PrefModal::ConfirmClearCookies => self.render_danger_confirm_modal(t, palette, cx),
            PrefModal::ConfirmRemoveUsenet(_)
            | PrefModal::ConfirmRemoveSink(_)
            | PrefModal::ConfirmRemoveRule(_) => self.render_delete_confirm_modal(t, palette, cx),
        }
    }

    fn render_form_confirm_modal(
        &self,
        t: &risuko_core::i18n::I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let close = cx.listener(|v, _, _, cx| {
            v.modal = PrefModal::None;
            cx.notify();
        });
        match &self.modal {
            PrefModal::UnsavedChanges(target) => {
                let target = target.clone();
                Some(render_confirm_modal(
                    ConfirmModalSpec {
                        id: "pref-unsaved-modal",
                        title: t.t("preferences.not-saved"),
                        message: t.t("preferences.not-saved-confirm"),
                        detail: None,
                        cancel_label: t.t("app.no"),
                        confirm_label: t.t("app.yes"),
                        destructive: false,
                    },
                    palette,
                    cx,
                    close,
                    cx.listener(move |v, _, w, cx| {
                        v.modal = PrefModal::None;
                        v.discard_draft_form(w, cx);
                        v.finish_leave_target(target.clone(), w, cx);
                    }),
                ))
            }
            PrefModal::ConfirmP2pProxyRestart { patch } => {
                let patch = patch.clone();
                Some(render_confirm_modal(
                    ConfirmModalSpec {
                        id: "pref-p2p-restart-modal",
                        title: t.t("preferences.proxy-p2p-restart-title"),
                        message: t.t("preferences.proxy-p2p-restart-confirm"),
                        detail: None,
                        cancel_label: t.t("app.no"),
                        confirm_label: t.t("app.yes"),
                        destructive: false,
                    },
                    palette,
                    cx,
                    close,
                    cx.listener(move |v, _, w, cx| {
                        v.modal = PrefModal::None;
                        v.continue_submit_after_p2p(patch.clone(), w, cx);
                    }),
                ))
            }
            PrefModal::ApproveCompletionScript {
                command,
                args,
                next,
            } => Some(self.render_script_approval_modal(command, args, next, t, palette, cx)),
            PrefModal::None
            | PrefModal::UsenetProfile
            | PrefModal::CloudSink
            | PrefModal::CloudRule
            | PrefModal::ConfirmResetSession
            | PrefModal::ConfirmFactoryReset
            | PrefModal::ConfirmClearCookies
            | PrefModal::ConfirmRemoveUsenet(_)
            | PrefModal::ConfirmRemoveSink(_)
            | PrefModal::ConfirmRemoveRule(_) => None,
        }
    }

    fn render_danger_confirm_modal(
        &self,
        t: &risuko_core::i18n::I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let close = cx.listener(|v, _, _, cx| {
            v.modal = PrefModal::None;
            cx.notify();
        });
        match &self.modal {
            PrefModal::ConfirmResetSession => Some(render_confirm_modal(
                ConfirmModalSpec {
                    id: "pref-reset-session-modal",
                    title: t.t("preferences.session-reset"),
                    message: t.t("preferences.session-reset-confirm"),
                    detail: None,
                    cancel_label: t.t("app.no"),
                    confirm_label: t.t("app.yes"),
                    destructive: true,
                },
                palette,
                cx,
                close,
                cx.listener(|v, _, w, cx| {
                    v.modal = PrefModal::None;
                    v.execute_reset_session(w, cx);
                }),
            )),
            PrefModal::ConfirmFactoryReset => Some(render_confirm_modal(
                ConfirmModalSpec {
                    id: "pref-factory-reset-modal",
                    title: t.t("preferences.factory-reset"),
                    message: t.t("preferences.factory-reset-confirm"),
                    detail: None,
                    cancel_label: t.t("app.no"),
                    confirm_label: t.t("app.yes"),
                    destructive: true,
                },
                palette,
                cx,
                close,
                cx.listener(|v, _, w, cx| {
                    v.modal = PrefModal::None;
                    v.execute_factory_reset(w, cx);
                }),
            )),
            PrefModal::ConfirmClearCookies => Some(render_confirm_modal(
                ConfirmModalSpec {
                    id: "pref-clear-cookies-modal",
                    title: t.t("preferences.saved-cookies-clear"),
                    message: t.t("preferences.saved-cookies-confirm-clear"),
                    detail: None,
                    cancel_label: t.t("app.no"),
                    confirm_label: t.t("app.yes"),
                    destructive: true,
                },
                palette,
                cx,
                close,
                cx.listener(|v, _, w, cx| {
                    v.modal = PrefModal::None;
                    v.execute_clear_cookies(w, cx);
                }),
            )),
            PrefModal::None
            | PrefModal::UsenetProfile
            | PrefModal::CloudSink
            | PrefModal::CloudRule
            | PrefModal::UnsavedChanges { .. }
            | PrefModal::ConfirmP2pProxyRestart { .. }
            | PrefModal::ApproveCompletionScript { .. }
            | PrefModal::ConfirmRemoveUsenet(_)
            | PrefModal::ConfirmRemoveSink(_)
            | PrefModal::ConfirmRemoveRule(_) => None,
        }
    }

    fn render_delete_confirm_modal(
        &self,
        t: &risuko_core::i18n::I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let close = cx.listener(|v, _, _, cx| {
            v.modal = PrefModal::None;
            cx.notify();
        });
        match &self.modal {
            PrefModal::ConfirmRemoveUsenet(profile) => {
                let p = profile.clone();
                Some(render_confirm_modal(
                    ConfirmModalSpec {
                        id: "pref-rm-usenet-modal",
                        title: t.t("preferences.usenet-remove-title"),
                        message: t
                            .t_args("preferences.usenet-remove-confirm", &[("name", &p.name)]),
                        detail: Some(format!("{}:{}", p.host, p.port)),
                        cancel_label: t.t("app.cancel"),
                        confirm_label: t.t("preferences.usenet-remove"),
                        destructive: true,
                    },
                    palette,
                    cx,
                    close,
                    cx.listener(move |v, _, w, cx| {
                        v.modal = PrefModal::None;
                        v.execute_remove_usenet_profile(p.clone(), w, cx);
                    }),
                ))
            }
            PrefModal::ConfirmRemoveSink(sink) => {
                let s = sink.clone();
                Some(render_confirm_modal(
                    ConfirmModalSpec {
                        id: "pref-rm-sink-modal",
                        title: t.t("cloudSinks.confirmRemoveTitle"),
                        message: t.t("cloudSinks.confirmRemove"),
                        detail: Some(format!("{} — {}", s.label, sink_meta(&s))),
                        cancel_label: t.t("cloudSinks.cancel"),
                        confirm_label: t.t("cloudSinks.delete"),
                        destructive: true,
                    },
                    palette,
                    cx,
                    close,
                    cx.listener(move |v, _, w, cx| {
                        v.modal = PrefModal::None;
                        v.execute_remove_sink(s.clone(), w, cx);
                    }),
                ))
            }
            PrefModal::ConfirmRemoveRule(rule) => {
                let r = rule.clone();
                Some(render_confirm_modal(
                    ConfirmModalSpec {
                        id: "pref-rm-rule-modal",
                        title: t.t("cloudSinks.confirmRemoveRuleTitle"),
                        message: t.t("cloudSinks.confirmRemoveRule"),
                        detail: Some(r.label.clone()),
                        cancel_label: t.t("cloudSinks.cancel"),
                        confirm_label: t.t("cloudSinks.delete"),
                        destructive: true,
                    },
                    palette,
                    cx,
                    close,
                    cx.listener(move |v, _, w, cx| {
                        v.modal = PrefModal::None;
                        v.execute_remove_rule(r.clone(), w, cx);
                    }),
                ))
            }
            PrefModal::None
            | PrefModal::UsenetProfile
            | PrefModal::CloudSink
            | PrefModal::CloudRule
            | PrefModal::UnsavedChanges { .. }
            | PrefModal::ConfirmP2pProxyRestart { .. }
            | PrefModal::ApproveCompletionScript { .. }
            | PrefModal::ConfirmResetSession
            | PrefModal::ConfirmFactoryReset
            | PrefModal::ConfirmClearCookies => None,
        }
    }

    fn render_script_approval_modal(
        &self,
        command: &str,
        args: &str,
        next: &ScriptApprovalNext,
        t: &risuko_core::i18n::I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let cmd = command.to_string();
        let a = args.to_string();
        let next_step = next.clone();
        let copy = script_approval_copy(t.locale());
        let body = render_script_approval_body(command, args, t, palette, cx);
        let footer = h_flex()
            .flex_row_dir(cx)
            .gap(gap::PEER)
            .child(
                UiBtn::new("pref-approve-script-modal-cancel", copy.deny)
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.modal = PrefModal::None;
                        toast::error(
                            v.core
                                .i18n()
                                .t("preferences.completion-script-not-approved"),
                            w,
                            cx,
                        );
                        cx.notify();
                    }))
                    .render(palette, cx),
            )
            .child(
                UiBtn::new("pref-approve-script-modal-confirm", copy.allow)
                    .primary()
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.modal = PrefModal::None;
                        v.approve_and_continue_script(
                            cmd.clone(),
                            a.clone(),
                            next_step.clone(),
                            w,
                            cx,
                        );
                    }))
                    .render(palette, cx),
            );
        ModalFrame::new(
            "pref-approve-script-modal",
            px(460.),
            t.t("preferences.completion-script"),
            body,
        )
        .footer(footer)
        .render(palette, cx)
    }

    fn approve_and_continue_script(
        &mut self,
        cmd: String,
        args: String,
        next: ScriptApprovalNext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Err(e) = self.core.approve_completion_script(&cmd, &args) {
            toast::error(e, window, cx);
            return;
        }
        match next {
            ScriptApprovalNext::SavePatch(patch) => self.commit_patch(patch, true, window, cx),
            ScriptApprovalNext::RunTest { timeout_ms } => {
                self.execute_test_completion_script(cmd, args, timeout_ms, window, cx);
            }
        }
    }

    fn confirm_active_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = std::mem::replace(&mut self.modal, PrefModal::None);
        match current {
            PrefModal::UnsavedChanges(target) => {
                self.discard_draft_form(window, cx);
                self.finish_leave_target(target, window, cx);
            }
            PrefModal::ConfirmP2pProxyRestart { patch } => {
                self.continue_submit_after_p2p(patch, window, cx);
            }
            PrefModal::ApproveCompletionScript {
                command,
                args,
                next,
            } => {
                self.approve_and_continue_script(command, args, next, window, cx);
            }
            PrefModal::ConfirmResetSession => self.execute_reset_session(window, cx),
            PrefModal::ConfirmFactoryReset => self.execute_factory_reset(window, cx),
            PrefModal::ConfirmClearCookies => self.execute_clear_cookies(window, cx),
            PrefModal::ConfirmRemoveUsenet(p) => self.execute_remove_usenet_profile(p, window, cx),
            PrefModal::ConfirmRemoveSink(s) => self.execute_remove_sink(s, window, cx),
            PrefModal::ConfirmRemoveRule(r) => self.execute_remove_rule(r, window, cx),
            other @ (PrefModal::None
            | PrefModal::UsenetProfile
            | PrefModal::CloudSink
            | PrefModal::CloudRule) => {
                self.modal = other;
            }
        }
        cx.notify();
    }

    fn dismiss_modal_outside(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let can_close = match &self.modal {
            PrefModal::None => false,
            PrefModal::UsenetProfile => !self.usenet_dlg.saving,
            PrefModal::CloudSink => !self.sink_dlg.saving,
            PrefModal::CloudRule => !self.rule_dlg.saving,
            PrefModal::ApproveCompletionScript { .. } => {
                self.modal = PrefModal::None;
                toast::error(
                    self.core
                        .i18n()
                        .t("preferences.completion-script-not-approved"),
                    w,
                    cx,
                );
                cx.notify();
                return;
            }
            PrefModal::UnsavedChanges(_)
            | PrefModal::ConfirmP2pProxyRestart { .. }
            | PrefModal::ConfirmResetSession
            | PrefModal::ConfirmFactoryReset
            | PrefModal::ConfirmClearCookies
            | PrefModal::ConfirmRemoveUsenet(_)
            | PrefModal::ConfirmRemoveSink(_)
            | PrefModal::ConfirmRemoveRule(_) => true,
        };
        if can_close {
            self.modal = PrefModal::None;
            cx.notify();
        }
    }

    fn handle_key_down(&mut self, ev: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        if input_is_composing(w, cx) {
            return;
        }
        if ev.keystroke.key == "escape" {
            if !matches!(self.modal, PrefModal::None) {
                self.dismiss_modal_outside(w, cx);
            } else if !self.search_input.read(cx).value().is_empty() {
                set_input_value(&self.search_input, "", w, cx);
                cx.notify();
            }
        } else if ev.keystroke.key == "enter" {
            self.confirm_active_modal(w, cx);
        }
    }

    fn render_scroll_area(
        &self,
        query: &str,
        t: &risuko_core::i18n::I18n,
        rtl: bool,
        palette: RisukoPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut scroller = v_flex()
            .id("preferences-scroll")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.content_scroll)
            .px(page_inset(window.viewport_size().width))
            .py(inset::WELL)
            .gap(gap::SECTION);

        let narrow = window.viewport_size().width <= px(791.);
        if !query.is_empty() {
            scroller = scroller.child(
                div()
                    .w_full()
                    .max_w(px(780.))
                    .mx_auto()
                    .child(self.render_search_results(query, t, palette, rtl, cx)),
            );
        } else {
            let (shown_tab, opacity, y_off) = page_swap("pref-tab-swap", self.tab, window, cx);
            let sections = match shown_tab {
                PreferenceTab::Basic => self.render_basic_tab(narrow, t, palette, cx),
                PreferenceTab::Appearance => {
                    self.render_appearance_tab(t, palette, rtl, window, cx)
                }
                PreferenceTab::Advanced => self.render_advanced_tab(t, palette, cx),
                PreferenceTab::Usenet => self.render_usenet_tab(t, palette, cx),
                PreferenceTab::CloudSinks => self.render_cloud_sinks_tab(t, palette, cx),
                PreferenceTab::Sync => self.render_sync_tab(narrow, t, palette, cx),
            };
            for sec in sections {
                scroller = scroller.child(
                    div()
                        .w_full()
                        .max_w(px(780.))
                        .mx_auto()
                        .relative()
                        .opacity(opacity)
                        .top(y_off)
                        .child(sec),
                );
            }
        }

        div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .child(scroller.test_support())
            .vertical_scrollbar(&self.content_scroll)
    }

    fn render_tabs_bar(
        &self,
        t: &risuko_core::i18n::I18n,
        rtl: bool,
        palette: RisukoPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let tab_items: Vec<SegTabItem> = PREF_TABS
            .iter()
            .map(|&(tab, id)| {
                SegTabItem::new(
                    id,
                    tab_label(tab, t),
                    cx.listener(move |v, _, w, cx| v.request_tab_switch(tab, w, cx)),
                )
                .icon(tab_icon(tab))
                .test_support()
            })
            .collect();
        div()
            .w_full()
            .px(page_inset(window.viewport_size().width))
            .py(inset::CONTROL)
            .border_b_1()
            .border_color(palette.border)
            .child(
                div()
                    .w_full()
                    .max_w(px(780.))
                    .mx_auto()
                    .child(segmented_tabs(
                        "pref-main-tabs",
                        tab_index(self.tab),
                        tab_items,
                        rtl,
                        palette,
                        window,
                        cx,
                    )),
            )
    }
}

fn tab_index(tab: PreferenceTab) -> usize {
    PREF_TABS.iter().position(|(t, _)| *t == tab).unwrap_or(0)
}

impl Render for PreferencesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();
        let rtl = LayoutDirection::global(cx) == LayoutDirection::Rtl;
        let query = self.search_input.read(cx).value().trim().to_string();
        let tabs_bar = self.render_tabs_bar(&t, rtl, palette, window, cx);

        let scroll_area = self.render_scroll_area(&query, &t, rtl, palette, window, cx);

        let header = page_header(
            "pref-page-title",
            t.t("subnav.preferences"),
            None,
            Some(
                div()
                    .id("pref-search-box")
                    .w(px(240.))
                    .test_support()
                    .child(search_input(&self.search_input, palette, 30., cx))
                    .into_any_element(),
            ),
            window.viewport_size().width,
            palette,
            cx,
        );

        let modal_overlay = self.render_active_modal(&t, palette, cx).map(|dialog| {
            div()
                .id("pref-modal-backdrop")
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(if palette.is_dark {
                    gpui_kit::black().opacity(0.6)
                } else {
                    gpui_kit::black().opacity(0.35)
                })
                .occlude()
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|v, _, w, cx| v.dismiss_modal_outside(w, cx)))
                .test_support()
                .child(
                    div()
                        .id("pref-modal-card")
                        .on_mouse_down(gpui_kit::MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .child(dialog),
                )
        });

        let show_footer =
            query.is_empty() && matches!(self.tab, PreferenceTab::Basic | PreferenceTab::Advanced);
        v_flex()
            .id("preferences-view")
            .relative()
            .size_full()
            .bg(palette.bg)
            .on_key_down(cx.listener(|v, ev: &KeyDownEvent, w, cx| v.handle_key_down(ev, w, cx)))
            .child(header)
            .child(tabs_bar)
            .child(scroll_area)
            .when(show_footer, |el| {
                el.child(self.render_form_footer(
                    &t,
                    page_inset(window.viewport_size().width),
                    palette,
                    cx,
                ))
            })
            .when_some(modal_overlay, |el, overlay| el.child(overlay))
            .test_support()
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{Entity, TestAppContext, VisualTestContext};
    use risuko_core::paths::AppPaths;

    use super::state::UploadJobRow;
    use super::*;

    fn open_preferences(
        cx: &mut TestAppContext,
        seed: impl FnOnce(&mut PreferencesView),
    ) -> (
        tempfile::TempDir,
        Entity<PreferencesView>,
        &mut VisualTestContext,
    ) {
        cx.executor().allow_parking();
        cx.update(gpui_kit::init);
        let dir = tempfile::tempdir().expect("tempdir");
        let core =
            RisukoCore::boot_with_paths(AppPaths::with_root(dir.path().to_path_buf()), false)
                .expect("boot core");
        let (view, vcx) = cx.add_window_view(|window, cx| {
            let callbacks = PreferencesCallbacks {
                on_config_changed: Box::new(|_, _| {}),
                on_open_login: Box::new(|_, _| {}),
                on_leave_section: Box::new(|_, _, _| {}),
            };
            let mut view = PreferencesView::new(core, window, cx, callbacks);
            seed(&mut view);
            view.upload_jobs = vec![job("sentinel")];
            view
        });
        vcx.update(|window, _| window.activate_window());
        assert!(wait_for_no_jobs(&view, vcx), "startup sinks load");
        (dir, view, vcx)
    }

    fn wait_for_no_jobs(view: &Entity<PreferencesView>, cx: &mut VisualTestContext) -> bool {
        for _ in 0..500 {
            cx.run_until_parked();
            if view.read_with(cx, |v, _| v.upload_jobs.is_empty()) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    fn settle(cx: &mut VisualTestContext) {
        for _ in 0..20 {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        cx.run_until_parked();
    }

    fn job(status: &str) -> UploadJobRow {
        UploadJobRow {
            id: "job".to_string(),
            status: status.to_string(),
            name: "file".to_string(),
            uploaded: 0,
            size: 1,
        }
    }

    #[gpui_kit::test]
    fn hidden_tabs_are_not_loaded_with_the_view(cx: &mut TestAppContext) {
        let (_dir, view, cx) = open_preferences(cx, |v| {
            v.cookie_entries = vec![CookieEntryView {
                host: "kept".to_string(),
                browser_id: String::new(),
                user_agent: String::new(),
                cookie_count: 0,
                imported_at: 0,
                last_validated_at: 0,
            }];
            v.usenet_cred_status.insert("kept".to_string(), None);
        });
        settle(cx);
        view.read_with(cx, |v, _| {
            assert_eq!(v.cookie_entries.len(), 1);
            assert!(v.usenet_cred_status.contains_key("kept"));
        });
    }

    #[gpui_kit::test]
    fn upload_events_are_ignored_while_the_sinks_tab_is_closed(cx: &mut TestAppContext) {
        let (_dir, view, cx) = open_preferences(cx, |_| {});
        let event = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                view.update(cx, |v, cx| {
                    v.upload_jobs = vec![job("complete")];
                    v.on_upload_changed(window, cx);
                });
            });
        };
        event(cx);
        settle(cx);
        assert_eq!(view.read_with(cx, |v, _| v.upload_jobs.len()), 1);

        view.update(cx, |v, _| v.tab = PreferenceTab::CloudSinks);
        event(cx);
        settle(cx);
        assert_eq!(
            view.read_with(cx, |v, _| v.upload_jobs.len()),
            1,
            "preferences section is hidden"
        );

        cx.update(|window, cx| {
            view.update(cx, |v, cx| v.set_visible(true, window, cx));
        });
        assert!(wait_for_no_jobs(&view, cx));
        event(cx);
        assert!(wait_for_no_jobs(&view, cx));
    }

    #[gpui_kit::test]
    fn upload_jobs_poll_runs_only_while_the_tab_shows_active_jobs(cx: &mut TestAppContext) {
        let (_dir, view, cx) = open_preferences(cx, |_| {});
        let apply = |status: &str, cx: &mut VisualTestContext| {
            let jobs = json!([{ "id": "job", "status": status }]);
            cx.update(|window, cx| {
                view.update(cx, |v, cx| {
                    let data = (Vec::new(), None, Vec::new(), jobs);
                    v.apply_cloud_sinks_data(data, window, cx);
                    v.upload_poll.is_some()
                })
            })
        };
        let tick = |cx: &mut VisualTestContext| {
            cx.executor().advance_clock(Duration::from_secs(1));
            cx.run_until_parked();
            view.read_with(cx, |v, _| v.upload_poll.is_some())
        };

        assert!(view.read_with(cx, |v, _| v.upload_poll.is_none()));
        assert!(!apply("active", cx), "another tab is open");
        view.update(cx, |v, _| v.tab = PreferenceTab::CloudSinks);
        assert!(!apply("active", cx), "preferences section is hidden");

        cx.update(|window, cx| {
            view.update(cx, |v, cx| v.set_visible(true, window, cx));
        });
        assert!(wait_for_no_jobs(&view, cx));
        assert!(!apply("complete", cx));
        assert!(apply("queued", cx));

        assert!(tick(cx), "the first tick refreshes the list");
        assert!(wait_for_no_jobs(&view, cx));
        assert!(!tick(cx), "nothing is active any more");

        assert!(apply("active", cx));
        cx.update(|window, cx| {
            view.update(cx, |v, cx| v.set_visible(false, window, cx));
        });
        assert!(view.read_with(cx, |v, _| v.upload_poll.is_none()));
        cx.update(|window, cx| {
            view.update(cx, |v, cx| v.set_visible(true, window, cx));
        });
        assert!(view.read_with(cx, |v, _| v.upload_poll.is_some()));
        assert!(wait_for_no_jobs(&view, cx));
        assert!(!tick(cx));

        assert!(apply("active", cx));
        view.update(cx, |v, _| v.tab = PreferenceTab::Basic);
        assert!(!tick(cx));
    }

    #[test]
    fn classify_live_vs_engine_vs_app_restart() {
        let prev = json!({
            "doh-enable": false,
            "ed2k-enable-kad": true,
            "log-level": "warn",
            "hide-app-menu": true,
        });
        assert_eq!(
            classify_preference_effect(&prev, &json!({ "doh-enable": true }), false),
            PreferenceApplyEffect::Live
        );
        assert_eq!(
            classify_preference_effect(&prev, &json!({ "ed2k-enable-kad": false }), true),
            PreferenceApplyEffect::EngineRestarted
        );
        assert_eq!(
            classify_preference_effect(&prev, &json!({ "log-level": "debug" }), false),
            PreferenceApplyEffect::AppRestartRequired
        );
        assert_eq!(
            classify_preference_effect(&prev, &json!({ "hide-app-menu": false }), false),
            PreferenceApplyEffect::Live
        );
    }

    #[gpui_kit::test]
    fn default_link_handlers_are_queried_only_when_their_tab_opens(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::AppContext as _;

        cx.executor().allow_parking();
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = risuko_core::paths::AppPaths::with_root(dir.path().to_path_buf());
        let core = RisukoCore::boot_with_paths(paths, false).expect("boot core");
        let (window, view) = cx.update(|cx| {
            gpui_kit::init(cx);
            gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, |window, cx| {
                let callbacks = PreferencesCallbacks {
                    on_config_changed: Box::new(|_, _| {}),
                    on_open_login: Box::new(|_, _| {}),
                    on_leave_section: Box::new(|_, _, _| {}),
                };
                cx.new(|cx| PreferencesView::new(core, window, cx, callbacks))
            })
            .expect("open window")
        });
        let groups = |cx: &mut gpui_kit::TestAppContext| {
            cx.run_until_parked();
            cx.read(|cx| view.read(cx).default_clients.groups.len())
        };
        assert_eq!(groups(cx), 0);
        let expected = cx.read(|cx| {
            let supported = view.read(cx).default_clients.supported;
            if supported {
                protocol_handlers::PROTOCOL_GROUPS.len()
            } else {
                0
            }
        });

        cx.update_window(window, |_, window, cx| {
            view.update(cx, |v, cx| {
                v.refresh_default_clients(window, cx);
                // as a toggle does: the query already running must be dropped
                v.default_clients_seq += 1;
            });
        })
        .expect("superseded query");
        assert_eq!(groups(cx), 0);

        cx.update_window(window, |_, window, cx| {
            view.update(cx, |v, cx| {
                v.request_tab_switch(PreferenceTab::Advanced, window, cx);
            });
        })
        .expect("open Advanced");
        assert_eq!(groups(cx), expected);
    }
}
