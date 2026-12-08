use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, hsla, px, App, AppContext as _, Context, Div, Entity, FocusHandle, Hsla,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
};
use risuko_core::health::{HealthCategory, HealthPlatformContext, HealthReport, HealthStatus};
use risuko_core::i18n::I18n;
use risuko_core::RisukoCore;

use crate::shell::os_services;

use super::log_inspector::LogInspectorView;
use super::motion::{inline_presence, mo_enter, modal_presence, overlay_opacity, EnterPreset};
use super::theme::RisukoPalette;
use super::toast;
use super::widgets::{card_box, pill_badge, BtnSize, UiBtn};
use super::BoxAppActionArg;

#[derive(Debug, Clone, PartialEq, Eq)]
enum HealthBusy {
    Idle,
    CheckingAll,
    CheckingCategory(String),
    RestartingEngine,
}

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
    last_run_at: Option<Instant>,
    busy: HealthBusy,
    poll: PollState,
    poll_gen: u64,
    show_logs: bool,
    log_modal_focus: FocusHandle,
    log_inspector: Entity<LogInspectorView>,
    on_open_pref: BoxAppActionArg<String>,
}

impl HealthView {
    pub fn new(
        core: Arc<RisukoCore>,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_open_pref: impl Fn(String, &mut App) + 'static,
    ) -> Self {
        let weak = cx.weak_entity();
        let log_inspector = cx.new(|cx| {
            LogInspectorView::new(
                core.clone(),
                window,
                cx,
                Some(Box::new(move |_, cx| {
                    let _ = weak.update(cx, |v, cx| {
                        v.show_logs = false;
                        cx.notify();
                    });
                })),
            )
        });
        Self {
            core,
            report: None,
            expanded_groups: None,
            last_run_at: None,
            busy: HealthBusy::Idle,
            poll: PollState::Hidden,
            poll_gen: 0,
            show_logs: false,
            log_modal_focus: cx.focus_handle(),
            log_inspector,
            on_open_pref: Box::new(on_open_pref),
        }
    }

    fn ensure_poll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.poll != PollState::VisibleIdle {
            return;
        }
        self.poll = PollState::VisiblePolling;
        let gen = self.poll_gen;
        cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_secs(15))
                .await;
            let keep_going = this
                .update_in(cx, |v, window, cx| {
                    if v.poll_gen != gen || v.poll == PollState::Hidden {
                        return false;
                    }
                    if v.busy == HealthBusy::Idle && !v.show_logs {
                        v.run_check(None, false, window, cx);
                    }
                    true
                })
                .unwrap_or(false);
            if !keep_going {
                break;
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
        if self.poll == PollState::Hidden {
            self.poll = PollState::VisibleIdle;
        }
        if self.busy == HealthBusy::Idle
            && self
                .last_run_at
                .is_none_or(|at| at.elapsed() >= Duration::from_secs(15))
        {
            self.run_check(None, false, window, cx);
        }
        self.ensure_poll(window, cx);
    }

    pub fn hide(&mut self) {
        self.poll_gen = self.poll_gen.wrapping_add(1);
        self.poll = PollState::Hidden;
    }

    pub fn run_check(
        &mut self,
        category: Option<String>,
        slow_probes: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy != HealthBusy::Idle {
            return;
        }
        self.busy = match &category {
            Some(c) => HealthBusy::CheckingCategory(c.clone()),
            None => HealthBusy::CheckingAll,
        };
        cx.notify();
        let sleep_inhibit_active = os_services::sleep_inhibit_active();
        let is_single = category.is_some();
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
            move |v, res, window, cx| {
                v.busy = HealthBusy::Idle;
                let t = v.core.i18n();
                match res {
                    Ok(rep) => {
                        if v.expanded_groups.is_none() {
                            let set = rep
                                .categories
                                .iter()
                                .filter(|cat| cat.status != HealthStatus::Ok)
                                .map(|cat| cat.id.to_string())
                                .collect();
                            v.expanded_groups = Some(set);
                        }
                        if is_single {
                            if let Some(existing) = v.report.as_mut() {
                                merge_health_report(existing, rep);
                            } else {
                                v.report = Some(rep);
                            }
                        } else {
                            v.report = Some(rep);
                        }
                        v.last_run_at = Some(Instant::now());
                    }
                    Err(e) => {
                        toast::error(t.t_args("health.error", &[("error", &e)]), window, cx);
                    }
                }
                cx.notify();
            },
        );
    }

    fn apply_fix(&mut self, fix: HealthFixKind, window: &mut Window, cx: &mut Context<Self>) {
        match fix {
            HealthFixKind::OpenPreference(target) => (self.on_open_pref)(target, cx),
            HealthFixKind::OpenLogDir => {
                if let Err(e) = os_services::open_path(&self.core.paths.log_dir) {
                    toast::error(e, window, cx);
                }
            }
            HealthFixKind::RestartEngine => {
                if self.busy != HealthBusy::Idle {
                    return;
                }
                self.busy = HealthBusy::RestartingEngine;
                cx.notify();
                toast::spawn_core_result(
                    &self.core,
                    |core| async move { core.restart_engine().await },
                    window,
                    cx,
                    |v, res, window, cx| {
                        v.busy = HealthBusy::Idle;
                        let t = v.core.i18n();
                        match res {
                            Ok(()) => {
                                toast::success(t.t("app.mobile.engine-restarted"), window, cx);
                                v.run_check(None, false, window, cx);
                            }
                            Err(e) => {
                                toast::error(e, window, cx);
                                cx.notify();
                            }
                        }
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
        let overall = self.report.as_ref().map(|r| r.overall_status);
        let checking_all = self.busy == HealthBusy::CheckingAll;
        let other_busy = self.busy != HealthBusy::Idle && !checking_all;
        #[cfg(not(target_os = "macos"))]
        let header_pr = px(128.);
        #[cfg(target_os = "macos")]
        let header_pr = px(0.);

        v_flex()
            .mx(side_px)
            .pt(px(8.))
            .pb(px(10.))
            .pr(header_pr)
            .border_b_1()
            .border_color(palette.border)
            .gap(px(4.))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .flex_wrap()
                    .child(
                        h_flex()
                            .min_w_0()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .text_size(px(15.))
                                    .font_semibold()
                                    .text_color(palette.text_1)
                                    .child(t.t("health.title")),
                            )
                            .when_some(overall, |row, st| {
                                let col = status_color(st, palette);
                                row.child(pill_badge(t.t(status_key(st)), col, col.opacity(0.14)))
                            }),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .flex_wrap()
                            .gap(px(8.))
                            .items_center()
                            .child(
                                UiBtn::new("health-toggle-logs", t.t("health.inspect-logs"))
                                    .icon(IconName::FileText)
                                    .test_support()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.show_logs = true;
                                        this.log_modal_focus.focus(window, cx);
                                        this.log_inspector.update(cx, |v, cx| v.reload(window, cx));
                                        cx.notify();
                                    }))
                                    .render(palette, cx),
                            )
                            .child(
                                UiBtn::new("health-full", t.t("health.run-all"))
                                    .primary()
                                    .icon(IconName::RefreshCw)
                                    .loading(checking_all)
                                    .disabled(other_busy)
                                    .test_support()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.run_check(None, true, window, cx);
                                    }))
                                    .render(palette, cx),
                            ),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_size(px(11.5))
                    .text_color(palette.text_3)
                    .child(format!(
                        "{} · {}: {}",
                        t.t("health.subtitle"),
                        t.t("health.last-run"),
                        format_last_run(self.last_run_at, t)
                    )),
            )
    }

    fn render_category_card(
        &self,
        cat: &HealthCategory,
        t: &I18n,
        palette: RisukoPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let cat_id = cat.id.to_string();
        let cat_id_run = cat_id.clone();
        let expanded = self
            .expanded_groups
            .as_ref()
            .is_some_and(|set| set.contains(cat_id.as_str()));
        let cat_col = status_color(cat.status, palette);
        let group_busy = matches!(&self.busy, HealthBusy::CheckingCategory(c) if c == cat.id);
        let other_busy = self.busy != HealthBusy::Idle && !group_busy;

        let mut card = card_box(palette).p(px(0.)).overflow_hidden().child(
            h_flex()
                .id(SharedString::from(format!("health-grp-{cat_id}")))
                .px(px(14.))
                .py(px(10.))
                .items_center()
                .justify_between()
                .cursor_pointer()
                .hover(|s| s.bg(palette.surface_2))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let set = this.expanded_groups.get_or_insert_with(BTreeSet::new);
                    if !set.insert(cat_id.clone()) {
                        set.remove(&cat_id);
                    }
                    cx.notify();
                }))
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(10.))
                        .child(
                            Icon::new(if expanded {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .size(px(14.))
                            .text_color(palette.text_3),
                        )
                        .child(div().w(px(8.)).h(px(8.)).rounded_full().bg(cat_col))
                        .child(
                            div()
                                .text_size(px(13.))
                                .font_semibold()
                                .text_color(palette.text_1)
                                .child(t.t(category_key(cat.id))),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(palette.text_3)
                                .child(format!("({})", cat.checks.len())),
                        ),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_size(px(11.))
                                .font_medium()
                                .text_color(cat_col)
                                .child(t.t(status_key(cat.status))),
                        )
                        .child(
                            UiBtn::new(
                                SharedString::from(format!("health-run-{}", cat.id)),
                                t.t("health.run-group"),
                            )
                            .size(BtnSize::Xs)
                            .loading(group_busy)
                            .disabled(other_busy)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.run_check(Some(cat_id_run.clone()), true, window, cx);
                            }))
                            .render(palette, cx),
                        ),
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
            card = card.child(self.render_category_checks(
                cat,
                sample.progress.clamp(0.0, 1.0),
                t,
                palette,
                cx,
            ));
        }
        card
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
            .pl(px(41.))
            .pr(px(14.))
            .pb(px(10.))
            .pt(px(4.))
            .border_t_1()
            .border_color(palette.border)
            .gap(px(6.));
        for chk in &cat.checks {
            let chk_col = status_color(chk.status, palette);
            let fix_opt = chk
                .fix
                .as_ref()
                .and_then(|f| HealthFixKind::from_raw(f.kind, f.target.as_deref()));
            checks_col = checks_col.child(
                h_flex()
                    .py(px(5.))
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(8.))
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .w(px(6.))
                                    .h(px(6.))
                                    .rounded_full()
                                    .bg(chk_col)
                                    .flex_shrink_0(),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_medium()
                                    .text_color(palette.text_1)
                                    .child(chk.id.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(palette.text_2)
                                    .truncate()
                                    .child(chk.message.clone()),
                            ),
                    )
                    .when_some(fix_opt, |row, fix| {
                        let lbl = t.t(fix.label_key());
                        let is_restart = matches!(fix, HealthFixKind::RestartEngine);
                        let is_restarting = is_restart && self.busy == HealthBusy::RestartingEngine;
                        let restart_blocked =
                            is_restart && self.busy != HealthBusy::Idle && !is_restarting;
                        row.child(
                            UiBtn::new(SharedString::from(format!("fix-{}", chk.id)), lbl)
                                .soft()
                                .size(BtnSize::Xs)
                                .loading(is_restarting)
                                .disabled(restart_blocked)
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

    fn render_log_modal(
        &self,
        palette: RisukoPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let sample = modal_presence("log-inspector-modal", self.show_logs, window, cx);
        let shade = overlay_opacity("log-backdrop", self.show_logs, window, cx);
        sample.should_render().then(|| {
            let p = sample.progress.clamp(0.0, 1.0);
            let win_size = window.viewport_size();
            let modal_w = (f32::from(win_size.width) * 0.92).clamp(520.0, 1100.0);
            let modal_h = (f32::from(win_size.height) * 0.80).max(360.0);
            div()
                .id("log-modal-backdrop")
                .track_focus(&self.log_modal_focus)
                .absolute()
                .inset_0()
                .occlude()
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .on_key_down(cx.listener(|this, ev: &KeyDownEvent, w, cx| {
                    if ev.keystroke.key.eq_ignore_ascii_case("escape")
                        && !super::input_is_composing(w, cx)
                    {
                        this.show_logs = false;
                        cx.notify();
                    }
                }))
                .flex()
                .items_center()
                .justify_center()
                .bg(hsla(0.0, 0.0, 0.0, shade))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.show_logs = false;
                    cx.notify();
                }))
                .child(
                    div()
                        .id("log-modal-card")
                        .relative()
                        .top(px((1.0 - p) * if self.show_logs { 4.0 } else { 2.0 }))
                        .opacity(p)
                        .w(px(modal_w))
                        .h(px(modal_h))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(palette.border_strong)
                        .shadow_xl()
                        .overflow_hidden()
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .child(self.log_inspector.clone()),
                )
        })
    }
}

impl Render for HealthView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();
        let side_px = if window.viewport_size().width < px(680.) {
            px(20.)
        } else {
            px(36.)
        };

        let mut groups = v_flex()
            .w_full()
            .max_w(px(880.))
            .mx_auto()
            .px(side_px)
            .py(px(20.))
            .gap(px(8.));

        if let Some(rep) = &self.report {
            for cat in &rep.categories {
                groups = groups.child(self.render_category_card(cat, &t, palette, window, cx));
            }
        } else if self.busy != HealthBusy::Idle {
            groups = groups.child(
                div()
                    .py(px(40.))
                    .text_size(px(13.))
                    .text_color(palette.text_3)
                    .child(t.t("health.loading")),
            );
        }

        let log_modal = self.render_log_modal(palette, window, cx);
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
                v_flex()
                    .id("health-body")
                    .flex_1()
                    .overflow_y_scroll()
                    .child(groups),
            )
            .when_some(log_modal, |root, modal| root.child(modal))
            .test_support()
    }
}

fn format_last_run(last_run_at: Option<Instant>, t: &I18n) -> String {
    match last_run_at {
        None => t.t("health.never-run"),
        Some(at) => {
            let secs = at.elapsed().as_secs();
            if secs < 5 {
                t.t("health.justNow")
            } else if secs < 60 {
                t.t_args("health.secondsAgo", &[("count", &secs.to_string())])
            } else {
                t.t_args("health.minutesAgo", &[("count", &(secs / 60).to_string())])
            }
        }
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
    existing.overall_status = compute_overall_status(&existing.categories);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_single_category_and_recomputes_overall_status() {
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
            log_path: String::new(),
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
            log_path: String::new(),
        };
        merge_health_report(&mut base, incoming);
        assert_eq!(base.categories.len(), 2);
        assert_eq!(base.generated_at_ms, 2);
        assert_eq!(base.overall_status, HealthStatus::Warn);
        assert_eq!(base.categories[0].id, "general");
        assert_eq!(base.categories[1].status, HealthStatus::Warn);
    }
}
