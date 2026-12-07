use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, hsla, px, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
};
use risuko_core::health::{HealthCategory, HealthPlatformContext, HealthReport, HealthStatus};
use risuko_core::RisukoCore;

use crate::shell::os_services;

use super::log_inspector::LogInspectorView;
use super::motion::{
    inline_presence, mo_enter, modal_presence, overlay_opacity, spinning_icon, EnterPreset,
};
use super::run_on_core;
use super::theme::RisukoPalette;
use super::BoxAppActionArg;

pub struct HealthView {
    core: Arc<RisukoCore>,
    report: Option<HealthReport>,
    expanded_groups: BTreeSet<String>,
    initialized_groups: bool,
    last_run_at: Option<Instant>,
    loading: bool,
    visible: bool,
    poll_running: bool,
    show_logs: bool,
    log_inspector: Entity<LogInspectorView>,
    notice: Option<String>,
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
            expanded_groups: BTreeSet::new(),
            initialized_groups: false,
            last_run_at: None,
            loading: false,
            visible: false,
            poll_running: false,
            show_logs: false,
            log_inspector,
            notice: None,
            on_open_pref: Box::new(on_open_pref),
        }
    }

    fn ensure_poll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.poll_running || !self.visible {
            return;
        }
        self.poll_running = true;
        cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_secs(15))
                .await;
            let keep_going = this
                .update_in(cx, |v, window, cx| {
                    if !v.visible {
                        v.poll_running = false;
                        return false;
                    }
                    if !v.loading && !v.show_logs {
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
        self.visible = visible;
        if visible {
            if !self.loading
                && self
                    .last_run_at
                    .is_none_or(|t| t.elapsed() >= Duration::from_secs(15))
            {
                self.run_check(None, false, window, cx);
            }
            self.ensure_poll(window, cx);
        }
    }

    pub fn hide(&mut self) {
        self.visible = false;
    }

    pub fn run_check(
        &mut self,
        category: Option<String>,
        slow_probes: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.loading = true;
        self.notice = None;
        cx.notify();
        let sleep_inhibit_active = os_services::sleep_inhibit_active();
        let is_single = category.is_some();
        let cats = category.map(|c| vec![c]);
        let rx = run_on_core(&self.core, move |core| async move {
            let autostart_enabled = tokio::task::spawn_blocking(os_services::is_autostart_enabled)
                .await
                .ok();
            let platform = HealthPlatformContext {
                autostart_enabled,
                sleep_inhibit_active,
                vault_enabled: false,
            };
            core.run_health_checks(cats.as_deref(), slow_probes, platform)
                .await
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = rx.await;
            let _ = this.update(cx, |v, cx| {
                v.loading = false;
                if let Ok(Ok(rep)) = res {
                    if !v.initialized_groups {
                        v.expanded_groups.clear();
                        for cat in &rep.categories {
                            if cat.status != HealthStatus::Ok {
                                v.expanded_groups.insert(cat.id.to_string());
                            }
                        }
                        v.initialized_groups = true;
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
                cx.notify();
            });
        })
        .detach();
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

fn fix_key(kind: &str) -> &'static str {
    match kind {
        "open-preference" => "health.fixes.open-preference",
        "restart-engine" => "health.fixes.restart-engine",
        "open-log-dir" => "health.fixes.open-log-dir",
        _ => "health.fixes.open-preference",
    }
}

impl Render for HealthView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();

        let overall_status = self.report.as_ref().map(|r| r.overall_status);
        let last_run_text = match self.last_run_at {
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
        };

        #[cfg(not(target_os = "macos"))]
        let header_pr = px(128.);
        #[cfg(target_os = "macos")]
        let header_pr = px(0.);

        let side_px = if window.viewport_size().width < px(680.) {
            px(20.)
        } else {
            px(36.)
        };

        let header = v_flex()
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
                            .when_some(overall_status, |row, st| {
                                let col = status_color(st, palette);
                                row.child(
                                    div()
                                        .px(px(7.))
                                        .py(px(2.))
                                        .rounded_full()
                                        .bg(col.opacity(0.14))
                                        .text_size(px(10.5))
                                        .font_semibold()
                                        .text_color(col)
                                        .child(t.t(status_key(st))),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .flex_wrap()
                            .gap(px(8.))
                            .items_center()
                            .child(
                                h_flex()
                                    .id("health-toggle-logs")
                                    .h(px(30.))
                                    .px(px(12.))
                                    .rounded(px(6.))
                                    .border_1()
                                    .border_color(palette.border_strong)
                                    .items_center()
                                    .gap(px(6.))
                                    .cursor_pointer()
                                    .text_size(px(12.))
                                    .text_color(palette.text_1)
                                    .hover(|s| s.bg(palette.surface_2))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.show_logs = true;
                                        this.log_inspector.update(cx, |v, cx| v.reload(window, cx));
                                        cx.notify();
                                    }))
                                    .child(Icon::new(IconName::FileText).size(px(13.)))
                                    .child(t.t("health.inspect-logs"))
                                    .test_support(),
                            )
                            .child(
                                h_flex()
                                    .id("health-full")
                                    .h(px(30.))
                                    .px(px(12.))
                                    .rounded(px(6.))
                                    .bg(palette.primary)
                                    .items_center()
                                    .gap(px(6.))
                                    .when(self.loading, |el| el.opacity(0.75))
                                    .when(!self.loading, |el| {
                                        el.cursor_pointer().hover(|s| s.bg(palette.primary_hover))
                                    })
                                    .text_size(px(12.))
                                    .font_medium()
                                    .text_color(gpui_kit::white())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        if !this.loading {
                                            this.run_check(None, true, window, cx);
                                        }
                                    }))
                                    .child(if self.loading {
                                        spinning_icon(
                                            IconName::RefreshCw,
                                            px(13.),
                                            gpui_kit::white(),
                                            "health-run-spin",
                                            cx,
                                        )
                                    } else {
                                        Icon::new(IconName::RefreshCw)
                                            .size(px(13.))
                                            .into_any_element()
                                    })
                                    .child(t.t("health.run-all"))
                                    .test_support(),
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
                        last_run_text
                    )),
            );

        let mut groups = v_flex()
            .w_full()
            .max_w(px(880.))
            .mx_auto()
            .px(side_px)
            .py(px(20.))
            .gap(px(8.));

        if let Some(rep) = &self.report {
            for cat in &rep.categories {
                let cat_id = cat.id.to_string();
                let cat_id_run = cat.id.to_string();
                let expanded = self.expanded_groups.contains(cat_id.as_str());
                let cat_col = status_color(cat.status, palette);

                let mut group_card = v_flex()
                    .rounded(px(8.))
                    .bg(palette.surface_1)
                    .border_1()
                    .border_color(palette.border)
                    .overflow_hidden()
                    .child(
                        h_flex()
                            .id(SharedString::from(format!("health-grp-{cat_id}")))
                            .px(px(14.))
                            .py(px(10.))
                            .items_center()
                            .justify_between()
                            .cursor_pointer()
                            .hover(|s| s.bg(palette.surface_2))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if !this.expanded_groups.insert(cat_id.clone()) {
                                    this.expanded_groups.remove(&cat_id);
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
                                        h_flex()
                                            .id(SharedString::from(format!(
                                                "health-run-{}",
                                                cat.id
                                            )))
                                            .h(px(24.))
                                            .px(px(8.))
                                            .rounded(px(5.))
                                            .bg(palette.bg)
                                            .border_1()
                                            .border_color(palette.border)
                                            .items_center()
                                            .cursor_pointer()
                                            .text_size(px(11.))
                                            .text_color(palette.text_2)
                                            .hover(|s| s.text_color(palette.text_1))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                cx.stop_propagation();
                                                this.run_check(
                                                    Some(cat_id_run.clone()),
                                                    true,
                                                    window,
                                                    cx,
                                                );
                                            }))
                                            .child(t.t("health.run-group")),
                                    ),
                            ),
                    );

                let cat_sample = inline_presence(
                    SharedString::from(format!("health-cat-{}", cat.id)),
                    expanded,
                    150,
                    110,
                    window,
                    cx,
                );
                if cat_sample.should_render() {
                    let p = cat_sample.progress.clamp(0.0, 1.0);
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
                        let fix_opt = chk.fix.clone();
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
                                    let id = SharedString::from(format!("fix-{}", chk.id));
                                    let lbl = t.t(fix_key(fix.kind));
                                    row.child(
                                        h_flex()
                                            .id(id)
                                            .h(px(24.))
                                            .px(px(9.))
                                            .rounded(px(5.))
                                            .bg(palette.primary_soft)
                                            .items_center()
                                            .cursor_pointer()
                                            .text_size(px(11.))
                                            .font_medium()
                                            .text_color(palette.primary)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                match fix.kind {
                                                    "open-preference" => {
                                                        let target = fix
                                                            .target
                                                            .clone()
                                                            .unwrap_or_else(|| "basic".to_string());
                                                        (this.on_open_pref)(target, cx);
                                                    }
                                                    "open-log-dir" => {
                                                        let _ = os_services::open_path(
                                                            &this.core.paths.log_dir,
                                                        );
                                                    }
                                                    "restart-engine" => {
                                                        let rx = run_on_core(
                                                            &this.core,
                                                            |core| async move {
                                                                core.restart_engine().await
                                                            },
                                                        );
                                                        cx.spawn_in(
                                                            window,
                                                            async move |this, cx| {
                                                                let _ = rx.await;
                                                                let _ = this.update_in(
                                                                    cx,
                                                                    |v, window, cx| {
                                                                        v.run_check(
                                                                            None, false, window, cx,
                                                                        );
                                                                    },
                                                                );
                                                            },
                                                        )
                                                        .detach();
                                                    }
                                                    _ => {}
                                                }
                                            }))
                                            .child(lbl),
                                    )
                                }),
                        );
                    }
                    group_card = group_card.child(checks_col);
                }

                groups = groups.child(group_card);
            }
        } else if self.loading {
            groups = groups.child(
                div()
                    .py(px(40.))
                    .text_size(px(13.))
                    .text_color(palette.text_3)
                    .child(t.t("health.loading")),
            );
        }

        let log_sample = modal_presence("log-inspector-modal", self.show_logs, window, cx);
        let shade = overlay_opacity("log-backdrop", self.show_logs, window, cx);
        let log_modal = log_sample.should_render().then(|| {
            let p = log_sample.progress.clamp(0.0, 1.0);
            let win_size = window.viewport_size();
            let modal_w = (f32::from(win_size.width) * 0.92).clamp(520.0, 1100.0);
            let modal_h = (f32::from(win_size.height) * 0.80).max(360.0);
            div()
                .id("log-modal-backdrop")
                .absolute()
                .inset_0()
                .occlude()
                .on_scroll(|_, _, cx| cx.stop_propagation())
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
                        .top(px((1. - p) * if self.show_logs { 4. } else { 2. }))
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
        });

        v_flex()
            .id("health-view")
            .relative()
            .flex_1()
            .h_full()
            .min_w_0()
            .bg(palette.bg)
            .child(mo_enter(
                header,
                "health-header",
                EnterPreset::HeaderEnter,
                cx,
            ))
            .when_some(self.notice.clone(), |col, msg| {
                col.child(
                    div()
                        .px(side_px)
                        .pt(px(8.))
                        .text_size(px(12.))
                        .text_color(palette.primary)
                        .child(msg),
                )
            })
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

fn status_color(status: HealthStatus, palette: RisukoPalette) -> gpui_kit::Hsla {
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
