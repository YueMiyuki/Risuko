use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, radians, App, Context, Div, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
};
use risuko_core::health::{HealthCategory, HealthPlatformContext, HealthReport, HealthStatus};
use risuko_core::i18n::I18n;
use risuko_core::utils::format::format_local_datetime_with_secs;
use risuko_core::RisukoCore;

use crate::shell::os_services;
use crate::ui::paragraph::paragraph;
use crate::ui::spacing::{gap, inset, page_inset};

use super::model::{BackgroundRefreshMode, DesktopConfig};
use super::motion::{inline_presence, mo_enter, spinning_icon, EnterPreset};
use super::theme::{sp, tabular_nums, RisukoPalette};
use super::toast;
use super::widgets::{BtnSize, UiBtn};
use super::{BoxUiAction, BoxUiActionArg};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PollState {
    Hidden,
    VisibleIdle,
    VisiblePolling,
}

#[derive(Debug, Clone)]
enum HealthFixKind {
    OpenPreference(String),
    OpenLogDir,
    RestartEngine,
}

impl HealthFixKind {
    fn from_raw(kind: &str, target: Option<&str>) -> Option<Self> {
        match kind {
            "open-preference" => Some(Self::OpenPreference(target.unwrap_or("basic").to_string())),
            "open-log-dir" => Some(Self::OpenLogDir),
            "restart-engine" => Some(Self::RestartEngine),
            _ => None,
        }
    }

    fn label_key(&self) -> &'static str {
        match self {
            Self::OpenPreference(_) => "health.fixes.open-preference",
            Self::OpenLogDir => "health.fixes.open-log-dir",
            Self::RestartEngine => "health.fixes.restart-engine",
        }
    }
}

pub struct HealthView {
    core: Arc<RisukoCore>,
    report: Option<HealthReport>,
    expanded_groups: Option<BTreeSet<String>>,
    loading_all: bool,
    restarting_engine: bool,
    loading_categories: BTreeSet<String>,
    last_error: Option<String>,
    now_ms: u64,
    poll: PollState,
    poll_gen: u64,
    background_refresh: BackgroundRefreshMode,
    on_open_pref: BoxUiActionArg<String>,
    on_open_logs: BoxUiAction,
}

fn current_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl HealthView {
    pub fn new(
        core: Arc<RisukoCore>,
        on_open_pref: impl Fn(String, &mut Window, &mut App) + 'static,
        on_open_logs: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        let background_refresh = DesktopConfig::load(&core).background_refresh;
        Self {
            core,
            report: None,
            expanded_groups: None,
            loading_all: false,
            restarting_engine: false,
            loading_categories: BTreeSet::new(),
            last_error: None,
            now_ms: current_epoch_ms(),
            poll: PollState::Hidden,
            poll_gen: 0,
            background_refresh,
            on_open_pref: Box::new(on_open_pref),
            on_open_logs: Box::new(on_open_logs),
        }
    }

    pub fn set_background_refresh(&mut self, mode: BackgroundRefreshMode) {
        self.background_refresh = mode;
    }

    pub fn refresh_if_stale(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.poll == PollState::Hidden {
            return;
        }
        self.now_ms = current_epoch_ms();
        let stale = self
            .report
            .as_ref()
            .is_none_or(|r| self.now_ms.saturating_sub(r.generated_at_ms) >= 15_000);
        if !self.loading_all && !self.restarting_engine && stale {
            self.run_check(None, false, window, cx);
        } else {
            cx.notify();
        }
    }

    fn ensure_poll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.poll != PollState::VisibleIdle {
            return;
        }
        self.poll = PollState::VisiblePolling;
        let gen = self.poll_gen;
        cx.spawn_in(window, async move |this, cx| {
            let mut ticks: u32 = 0;
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                ticks = ticks.wrapping_add(1);
                let trigger_refresh = ticks.is_multiple_of(15);
                let keep_going = this
                    .update_in(cx, |v, window, cx| {
                        if v.poll_gen != gen || v.poll == PollState::Hidden {
                            return false;
                        }
                        if v.background_refresh.should_refresh_window(window) {
                            v.now_ms = current_epoch_ms();
                            if trigger_refresh && !v.loading_all && !v.restarting_engine {
                                v.run_check(None, false, window, cx);
                            } else {
                                cx.notify();
                            }
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    pub fn set_visible(&mut self, visible: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !visible {
            self.poll_gen = self.poll_gen.wrapping_add(1);
            self.poll = PollState::Hidden;
            return;
        }
        self.now_ms = current_epoch_ms();
        if self.poll == PollState::Hidden {
            self.poll = PollState::VisibleIdle;
        }
        let stale = self
            .report
            .as_ref()
            .is_none_or(|r| self.now_ms.saturating_sub(r.generated_at_ms) >= 15_000);
        if !self.loading_all && !self.restarting_engine && stale {
            self.run_check(None, false, window, cx);
        }
        self.ensure_poll(window, cx);
    }

    pub fn run_check(
        &mut self,
        category: Option<String>,
        slow_probes: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(ref cat) = category {
            if !self.loading_categories.insert(cat.clone()) {
                return;
            }
        } else {
            if self.loading_all {
                return;
            }
            self.loading_all = true;
            self.last_error = None;
        }
        cx.notify();
        let sleep_inhibit_active = os_services::sleep_inhibit_active();
        let cat_done = category.clone();
        let cats = category.map(|c| vec![c]);
        toast::spawn_core_result(
            &self.core,
            move |core| async move {
                let autostart_enabled =
                    tokio::task::spawn_blocking(os_services::is_autostart_enabled)
                        .await
                        .ok();
                let platform = HealthPlatformContext {
                    autostart_enabled,
                    sleep_inhibit_active,
                    vault_enabled: false,
                };
                core.run_health_checks(cats.as_deref(), slow_probes, platform)
                    .await
            },
            window,
            cx,
            move |v, res, _, cx| {
                if let Some(ref cat) = cat_done {
                    v.loading_categories.remove(cat);
                } else {
                    v.loading_all = false;
                }
                v.now_ms = current_epoch_ms();
                match res {
                    Ok(rep) => {
                        v.last_error = None;
                        if v.expanded_groups.is_none() {
                            let set = rep
                                .categories
                                .iter()
                                .filter(|cat| cat.status != HealthStatus::Ok)
                                .map(|cat| cat.id.to_string())
                                .collect();
                            v.expanded_groups = Some(set);
                        }
                        if cat_done.is_some() {
                            if let Some(existing) = v.report.as_mut() {
                                merge_health_report(existing, rep);
                            } else {
                                v.report = Some(rep);
                            }
                        } else {
                            v.report = Some(rep);
                        }
                    }
                    Err(e) => {
                        v.last_error = Some(e);
                    }
                }
                cx.notify();
            },
        );
    }

    fn apply_fix(&mut self, fix: HealthFixKind, window: &mut Window, cx: &mut Context<Self>) {
        match fix {
            HealthFixKind::OpenPreference(target) => (self.on_open_pref)(target, window, cx),
            HealthFixKind::OpenLogDir => {
                let target_path = self
                    .report
                    .as_ref()
                    .map(|r| r.log_path.trim())
                    .filter(|p| !p.is_empty())
                    .map(std::path::PathBuf::from);
                let log_dir = self.core.log_dir.clone();
                toast::open_off_thread(
                    move || match target_path {
                        Some(p) => os_services::reveal_in_folder(&p),
                        None => os_services::open_path(&log_dir),
                    },
                    |_, _| {},
                    window,
                    cx,
                );
            }
            HealthFixKind::RestartEngine => {
                if self.restarting_engine {
                    return;
                }
                self.restarting_engine = true;
                cx.notify();
                toast::spawn_core_result(
                    &self.core,
                    |core| async move { core.restart_engine().await },
                    window,
                    cx,
                    |v, res, window, cx| {
                        v.restarting_engine = false;
                        if let Err(e) = res {
                            toast::error(e, window, cx);
                        }
                        v.run_check(None, false, window, cx);
                    },
                );
            }
        }
    }

    fn render_header(
        &self,
        t: &I18n,
        side_px: gpui_kit::Pixels,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let run_label = if self.loading_all {
            t.t("health.loading")
        } else {
            t.t("health.run-all")
        };

        v_flex()
            .mx(side_px)
            .pt(inset::CONTROL)
            .pb(inset::WELL)
            .border_b_1()
            .border_color(palette.border)
            .gap(gap::PEER)
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(gap::GROUP)
                    .flex_wrap()
                    .child(
                        div()
                            .min_w_0()
                            .text_size(sp(15.))
                            .font_semibold()
                            .text_color(palette.text_1)
                            .child(t.t("health.title")),
                    )
                    .child(
                        h_flex()
                            .flex_row_dir(cx)
                            .flex_shrink_0()
                            .flex_wrap()
                            .gap(gap::PEER)
                            .items_center()
                            .child(
                                UiBtn::new("health-full", run_label)
                                    .primary()
                                    .icon(IconName::RefreshCw)
                                    .loading(self.loading_all)
                                    .test_support()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.run_check(None, true, window, cx);
                                    }))
                                    .render(palette, cx),
                            )
                            .child(
                                UiBtn::new("health-toggle-logs", t.t("health.inspect-logs"))
                                    .icon(IconName::FileText)
                                    .test_support()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        (this.on_open_logs)(window, cx);
                                    }))
                                    .render(palette, cx),
                            ),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_size(sp(12.))
                    .text_color(palette.text_3)
                    .child(t.t("health.subtitle")),
            )
            .when_some(self.report.as_ref(), |col, rep| {
                col.child(render_health_meta(rep, self.now_ms, t, palette, cx))
            })
            .when(self.report.is_none() && !self.loading_all, |col| {
                col.child(
                    div()
                        .text_size(sp(11.5))
                        .text_color(palette.text_3)
                        .child(format!(
                            "{}: {}",
                            t.t("health.last-run"),
                            t.t("health.never-run")
                        )),
                )
            })
    }

    fn render_category_actions(
        &self,
        cat_id: &str,
        group_name: SharedString,
        expanded: bool,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let group_busy = self.loading_categories.contains(cat_id);
        let cat_id_run = cat_id.to_string();
        let cat_id_toggle = cat_id.to_string();
        let run_tip = SharedString::from(t.t("health.run-group"));
        let toggle_tip = SharedString::from(t.t(if expanded {
            "health.collapse"
        } else {
            "health.expand"
        }));
        h_flex()
            .flex_row_dir(cx)
            .flex_shrink_0()
            .items_center()
            .gap(gap::BOUND)
            .child(
                div()
                    .id(SharedString::from(format!("health-run-{cat_id}")))
                    .size(px(26.))
                    .rounded(px(6.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(!group_busy, |el| {
                        el.opacity(0.0)
                            .group_hover(group_name, |s| s.opacity(1.0))
                            .cursor_pointer()
                            .hover(|s| s.bg(palette.surface_2).text_color(palette.text_1))
                    })
                    .when(group_busy, |el| el.opacity(0.6))
                    .text_color(palette.text_3)
                    .tooltip(move |w, cx| Tooltip::new(run_tip.clone()).build(w, cx))
                    .tooltip_show_delay(Duration::from_millis(300))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.run_check(Some(cat_id_run.clone()), false, window, cx);
                    }))
                    .child(if group_busy {
                        spinning_icon(
                            IconName::RefreshCw,
                            px(14.),
                            palette.text_2,
                            SharedString::from(format!("health-cat-spin-{cat_id}")),
                            cx,
                        )
                    } else {
                        Icon::new(IconName::RefreshCw)
                            .size(px(14.))
                            .into_any_element()
                    }),
            )
            .child(
                div()
                    .id(SharedString::from(format!("health-tog-{cat_id}")))
                    .size(px(26.))
                    .rounded(px(6.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .text_color(palette.text_3)
                    .hover(|s| s.bg(palette.surface_2).text_color(palette.text_1))
                    .tooltip(move |w, cx| Tooltip::new(toggle_tip.clone()).build(w, cx))
                    .tooltip_show_delay(Duration::from_millis(300))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        let set = this.expanded_groups.get_or_insert_with(BTreeSet::new);
                        if !set.insert(cat_id_toggle.clone()) {
                            set.remove(&cat_id_toggle);
                        }
                        cx.notify();
                    }))
                    .child({
                        let ic = Icon::new(IconName::ChevronDown).size(px(14.));
                        if expanded {
                            ic.rotate(radians(std::f32::consts::PI))
                        } else {
                            ic
                        }
                    }),
            )
    }

    fn render_category_section(
        &self,
        cat: &HealthCategory,
        is_first: bool,
        t: &I18n,
        palette: RisukoPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let cat_id = cat.id.to_string();
        let expanded = self
            .expanded_groups
            .as_ref()
            .is_some_and(|set| set.contains(cat_id.as_str()));
        let cat_col = status_color(cat.status, palette);
        let group_name = SharedString::from(format!("health-cat-hdr-{}", cat.id));
        let counts = count_statuses(&cat.checks);

        let mut section = v_flex()
            .when(!is_first, |el| el.border_t_1().border_color(palette.border))
            .child(
                h_flex()
                    .id(SharedString::from(format!("health-grp-{cat_id}")))
                    .group(group_name.clone())
                    .flex_row_dir(cx)
                    .px(inset::CARD)
                    .py(inset::WELL)
                    .gap(gap::PEER)
                    .items_center()
                    .cursor_pointer()
                    .hover(|s| s.bg(palette.surface_2.opacity(0.6)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let set = this.expanded_groups.get_or_insert_with(BTreeSet::new);
                        if !set.insert(cat_id.clone()) {
                            set.remove(&cat_id);
                        }
                        cx.notify();
                    }))
                    .child(
                        Icon::new(status_icon(cat.status))
                            .size(px(16.))
                            .text_color(cat_col),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(sp(13.))
                            .font_semibold()
                            .text_color(palette.text_1)
                            .child(t.t(category_key(cat.id))),
                    )
                    .child(render_status_counts(cat.id, counts, t, palette, cx))
                    .child(
                        self.render_category_actions(cat.id, group_name, expanded, t, palette, cx),
                    ),
            );

        let sample = inline_presence(
            SharedString::from(format!("health-cat-{}", cat.id)),
            expanded,
            150,
            110,
            window,
            cx,
        );
        if sample.should_render() {
            section = section.child(self.render_category_checks(
                cat,
                sample.progress.clamp(0.0, 1.0),
                t,
                palette,
                cx,
            ));
        }
        section
    }

    fn render_category_checks(
        &self,
        cat: &HealthCategory,
        p: f32,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut checks_col = v_flex()
            .relative()
            .top(px((1.0 - p) * -3.0))
            .opacity(p)
            .bg(palette.bg)
            .border_t_1()
            .border_color(palette.border);
        for (idx, chk) in cat.checks.iter().enumerate() {
            let chk_col = status_color(chk.status, palette);
            let fix_opt = chk
                .fix
                .as_ref()
                .and_then(|f| HealthFixKind::from_raw(f.kind, f.target.as_deref()));
            checks_col = checks_col.child(
                h_flex()
                    .flex_row_dir(cx)
                    .ps(inset::CARD + px(16.) + gap::PEER, cx)
                    .pe(inset::CARD, cx)
                    .py(inset::CONTROL)
                    .when(idx > 0, |r| {
                        r.border_t_1().border_color(palette.border.opacity(0.5))
                    })
                    .items_start()
                    .justify_between()
                    .gap(gap::PEER)
                    .child(
                        h_flex().h(px(20.)).flex_shrink_0().child(
                            Icon::new(status_icon(chk.status))
                                .size(px(14.))
                                .text_color(chk_col),
                        ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(sp(13.))
                            .text_color(palette.text_1)
                            .child(chk.message.clone()),
                    )
                    .when_some(fix_opt, |row, fix| {
                        let lbl = t.t(fix.label_key());
                        let is_restart = matches!(fix, HealthFixKind::RestartEngine);
                        let is_restarting = is_restart && self.restarting_engine;
                        row.child(
                            UiBtn::new(SharedString::from(format!("fix-{}", chk.id)), lbl)
                                .size(BtnSize::Xs)
                                .loading(is_restarting)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.apply_fix(fix.clone(), window, cx);
                                }))
                                .render(palette, cx),
                        )
                    }),
            );
        }
        checks_col
    }
}

impl Render for HealthView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();
        let side_px = page_inset(window.viewport_size().width);

        let mut inner = v_flex()
            .w_full()
            .max_w(px(880.))
            .mx_auto()
            .px(side_px)
            .pt(inset::CARD)
            .pb(inset::PAGE)
            .gap(gap::SECTION);

        if let Some(ref err) = self.last_error {
            inner = inner.child(
                h_flex()
                    .flex_row_dir(cx)
                    .items_center()
                    .gap(gap::PEER)
                    .px(inset::CARD)
                    .py(inset::WELL)
                    .rounded(px(6.))
                    .bg(palette.danger_soft)
                    .border_1()
                    .border_color(palette.danger.opacity(0.35))
                    .text_size(sp(13.))
                    .text_color(palette.danger)
                    .child(
                        Icon::new(IconName::CircleAlert)
                            .size(px(16.))
                            .flex_shrink_0(),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(paragraph(t.t_args("health.error", &[("error", err)]))),
                    ),
            );
        }

        if let Some(rep) = &self.report {
            if !rep.categories.is_empty() {
                let mut groups = v_flex()
                    .rounded(px(8.))
                    .bg(palette.surface_1)
                    .border_1()
                    .border_color(palette.border)
                    .overflow_hidden();
                for (idx, cat) in rep.categories.iter().enumerate() {
                    groups = groups.child(self.render_category_section(
                        cat,
                        idx == 0,
                        &t,
                        palette,
                        window,
                        cx,
                    ));
                }
                inner = inner.child(groups);
            }
        } else if self.loading_all {
            inner = inner.child(
                h_flex()
                    .flex_row_dir(cx)
                    .py(inset::EMPTY)
                    .items_center()
                    .justify_center()
                    .gap(gap::PEER)
                    .text_size(sp(13.))
                    .text_color(palette.text_3)
                    .child(spinning_icon(
                        IconName::RefreshCw,
                        px(16.),
                        palette.text_3,
                        "health-init-spin",
                        cx,
                    ))
                    .child(t.t("health.loading")),
            );
        }

        v_flex()
            .id("health-view")
            .relative()
            .flex_1()
            .h_full()
            .min_w_0()
            .bg(palette.bg)
            .child(mo_enter(
                self.render_header(&t, side_px, palette, cx),
                "health-header",
                EnterPreset::HeaderEnter,
                cx,
            ))
            .child(
                div().flex_1().min_h_0().w_full().overflow_hidden().child(
                    v_flex()
                        .id("health-body")
                        .size_full()
                        .child(inner)
                        .overflow_y_scrollbar(),
                ),
            )
            .test_support()
    }
}

fn render_health_meta(
    rep: &HealthReport,
    now_ms: u64,
    t: &I18n,
    palette: RisukoPalette,
    cx: &App,
) -> Div {
    let overall_col = match rep.overall_status {
        HealthStatus::Ok => palette.primary,
        HealthStatus::Warn => palette.warning,
        HealthStatus::Fail => palette.danger,
        HealthStatus::Skipped => palette.text_3,
    };
    let overall_bg = match rep.overall_status {
        HealthStatus::Ok => palette.primary_soft,
        HealthStatus::Warn => palette.warning_soft,
        HealthStatus::Fail => palette.danger_soft,
        HealthStatus::Skipped => palette.surface_2,
    };
    let exact_time = SharedString::from(format_local_datetime_with_secs(rep.generated_at_ms));
    let rel = format_last_run_ms(rep.generated_at_ms, now_ms, t);

    h_flex()
        .flex_row_dir(cx)
        .items_center()
        .flex_wrap()
        .gap(gap::GROUP)
        .pt(gap::BOUND)
        .child(
            h_flex()
                .flex_row_dir(cx)
                .items_center()
                .gap(gap::BOUND)
                .px(inset::WELL)
                .py(inset::CHIP)
                .rounded_full()
                .bg(overall_bg)
                .text_size(sp(12.))
                .font_medium()
                .text_color(overall_col)
                .child(Icon::new(status_icon(rep.overall_status)).size(px(14.)))
                .child(t.t(status_key(rep.overall_status))),
        )
        .child(
            div()
                .id("health-last-run")
                .text_size(sp(12.))
                .font_features(tabular_nums())
                .text_color(palette.text_3)
                .when(!exact_time.is_empty(), |el| {
                    el.tooltip(move |w, cx| Tooltip::new(exact_time.clone()).build(w, cx))
                        .tooltip_show_delay(Duration::from_millis(300))
                })
                .child(format!("{}: {rel}", t.t("health.last-run"))),
        )
}

#[derive(Default, Clone, Copy)]
struct StatusCounts {
    ok: usize,
    warn: usize,
    fail: usize,
    skipped: usize,
}

fn count_statuses(checks: &[risuko_core::health::HealthCheck]) -> StatusCounts {
    let mut c = StatusCounts::default();
    for chk in checks {
        match chk.status {
            HealthStatus::Ok => c.ok += 1,
            HealthStatus::Warn => c.warn += 1,
            HealthStatus::Fail => c.fail += 1,
            HealthStatus::Skipped => c.skipped += 1,
        }
    }
    c
}

fn render_status_counts(
    cat_id: &str,
    counts: StatusCounts,
    t: &I18n,
    palette: RisukoPalette,
    cx: &App,
) -> Div {
    let mut row = h_flex().flex_row_dir(cx).items_center().gap(gap::GROUP);
    for (count, status, color) in [
        (counts.ok, HealthStatus::Ok, palette.text_3),
        (counts.warn, HealthStatus::Warn, palette.warning),
        (counts.fail, HealthStatus::Fail, palette.danger),
        (counts.skipped, HealthStatus::Skipped, palette.text_3),
    ] {
        if count == 0 {
            continue;
        }
        let tip = SharedString::from(t.t(status_key(status)));
        row = row.child(
            h_flex()
                .id(SharedString::from(format!("hcnt-{cat_id}-{status:?}")))
                .flex_row_dir(cx)
                .items_center()
                .gap(gap::BOUND)
                .text_size(sp(11.5))
                .font_medium()
                .font_features(tabular_nums())
                .text_color(color)
                .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                .tooltip_show_delay(Duration::from_millis(300))
                .child(Icon::new(status_icon(status)).size(px(12.)))
                .child(count.to_string()),
        );
    }
    row
}

fn format_last_run_ms(generated_at_ms: u64, now_ms: u64, t: &I18n) -> String {
    let diff = now_ms.saturating_sub(generated_at_ms);
    if diff < 5_000 {
        t.t("health.justNow")
    } else if diff < 60_000 {
        t.t_args(
            "health.secondsAgo",
            &[("count", &(diff / 1_000).to_string())],
        )
    } else if diff < 3_600_000 {
        t.t_args(
            "health.minutesAgo",
            &[("count", &(diff / 60_000).to_string())],
        )
    } else {
        t.t_args(
            "health.hoursAgo",
            &[("count", &(diff / 3_600_000).to_string())],
        )
    }
}

fn status_icon(status: HealthStatus) -> IconName {
    match status {
        HealthStatus::Ok => IconName::CircleCheck,
        HealthStatus::Warn => IconName::TriangleAlert,
        HealthStatus::Fail => IconName::CircleX,
        HealthStatus::Skipped => IconName::CircleDashed,
    }
}

fn status_key(status: HealthStatus) -> &'static str {
    match status {
        HealthStatus::Ok => "health.statuses.ok",
        HealthStatus::Warn => "health.statuses.warn",
        HealthStatus::Fail => "health.statuses.fail",
        HealthStatus::Skipped => "health.statuses.skipped",
    }
}

fn category_key(id: &str) -> &'static str {
    match id {
        "general" => "health.categories.general",
        "network" => "health.categories.network",
        "bittorrent" => "health.categories.bittorrent",
        "disk" => "health.categories.disk",
        "system" => "health.categories.system",
        "config" => "health.categories.config",
        "logs" => "health.categories.logs",
        "tools" => "health.categories.tools",
        _ => "health.categories.general",
    }
}

fn status_color(status: HealthStatus, palette: RisukoPalette) -> Hsla {
    match status {
        HealthStatus::Ok => palette.success,
        HealthStatus::Warn => palette.warning,
        HealthStatus::Fail => palette.danger,
        HealthStatus::Skipped => palette.text_3,
    }
}

fn status_rank(status: HealthStatus) -> u8 {
    match status {
        HealthStatus::Ok => 0,
        HealthStatus::Skipped => 1,
        HealthStatus::Warn => 2,
        HealthStatus::Fail => 3,
    }
}

fn compute_overall_status(categories: &[HealthCategory]) -> HealthStatus {
    let mut overall = HealthStatus::Ok;
    for cat in categories {
        if status_rank(cat.status) > status_rank(overall) {
            overall = cat.status;
        }
    }
    overall
}

fn merge_health_report(existing: &mut HealthReport, incoming: HealthReport) {
    for cat in incoming.categories {
        if let Some(slot) = existing.categories.iter_mut().find(|c| c.id == cat.id) {
            *slot = cat;
        } else {
            existing.categories.push(cat);
        }
    }
    existing.generated_at_ms = incoming.generated_at_ms;
    existing.engine_running = incoming.engine_running;
    if !incoming.log_path.is_empty() {
        existing.log_path = incoming.log_path;
    }
    existing.overall_status = compute_overall_status(&existing.categories);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_single_category_and_updates_log_path_and_overall_status() {
        let mut base = HealthReport {
            generated_at_ms: 1,
            engine_running: true,
            overall_status: HealthStatus::Fail,
            categories: vec![
                HealthCategory {
                    id: "general",
                    status: HealthStatus::Ok,
                    checks: Vec::new(),
                },
                HealthCategory {
                    id: "network",
                    status: HealthStatus::Fail,
                    checks: Vec::new(),
                },
            ],
            log_path: "/old/log".into(),
        };
        let incoming = HealthReport {
            generated_at_ms: 2,
            engine_running: true,
            overall_status: HealthStatus::Warn,
            categories: vec![HealthCategory {
                id: "network",
                status: HealthStatus::Warn,
                checks: Vec::new(),
            }],
            log_path: "/new/log".into(),
        };
        merge_health_report(&mut base, incoming);
        assert_eq!(base.categories.len(), 2);
        assert_eq!(base.generated_at_ms, 2);
        assert_eq!(base.log_path, "/new/log");
        assert_eq!(base.overall_status, HealthStatus::Warn);
    }

    #[test]
    fn formats_relative_hours_ago() {
        let t = I18n::new("en-US");
        let text = format_last_run_ms(0, 7_200_000, &t);
        assert!(text.contains('2'));
    }
}
