use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{h_flex, v_flex, Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
};
use risuko_core::health::{HealthPlatformContext, HealthReport, HealthStatus};
use risuko_core::RisukoCore;

use crate::shell::os_services;

use super::log_inspector::LogInspectorView;
use super::run_on_core;
use super::theme::RisukoPalette;
use super::BoxAppActionArg;

pub struct HealthView {
    core: Arc<RisukoCore>,
    report: Option<HealthReport>,
    loading: bool,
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
        let log_inspector = cx.new(|cx| LogInspectorView::new(core.clone(), window, cx));
        let mut view = Self {
            core,
            report: None,
            loading: false,
            show_logs: false,
            log_inspector,
            notice: None,
            on_open_pref: Box::new(on_open_pref),
        };
        view.run_check(false, window, cx);
        view
    }

    pub fn run_check(&mut self, slow_probes: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.loading = true;
        self.notice = None;
        cx.notify();
        let platform = HealthPlatformContext {
            autostart_enabled: Some(os_services::is_autostart_enabled()),
            sleep_inhibit_active: os_services::sleep_inhibit_active(),
            vault_enabled: false,
        };
        let rx = run_on_core(&self.core, |core| async move {
            core.run_health_checks(None, slow_probes, platform).await
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = rx.await;
            let _ = this.update(cx, |v, cx| {
                v.loading = false;
                if let Ok(Ok(rep)) = res {
                    v.report = Some(rep);
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for HealthView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();

        let header = h_flex()
            .justify_between()
            .items_center()
            .child(
                div()
                    .text_lg()
                    .font_semibold()
                    .text_color(palette.text_1)
                    .child(t.t("health.title")),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("health-toggle-logs")
                            .small()
                            .icon(IconName::FileText)
                            .label(if self.show_logs {
                                "Health Checks"
                            } else {
                                "Log Inspector"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_logs = !this.show_logs;
                                if this.show_logs {
                                    this.log_inspector.update(cx, |v, cx| v.reload(cx));
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("health-quick")
                            .small()
                            .loading(self.loading)
                            .label("Quick Check")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.run_check(false, window, cx);
                            })),
                    )
                    .child(
                        Button::new("health-full")
                            .primary()
                            .small()
                            .loading(self.loading)
                            .label("Full Check")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.run_check(true, window, cx);
                            })),
                    )
                    .when_some(self.report.clone(), |row, rep| {
                        row.child(
                            Button::new("health-copy-json")
                                .small()
                                .icon(IconName::Copy)
                                .label("Copy JSON")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Ok(json) = serde_json::to_string_pretty(&rep) {
                                        let _ = os_services::copy_to_clipboard(&json);
                                        this.notice = Some("Copied diagnostic report".to_string());
                                        cx.notify();
                                    }
                                })),
                        )
                    }),
            );

        let mut body = v_flex()
            .id("health-body")
            .flex_1()
            .overflow_y_scroll()
            .gap_3();
        if self.show_logs {
            body = body.child(self.log_inspector.clone());
        } else if let Some(rep) = &self.report {
            for cat in &rep.categories {
                let cat_col = status_color(cat.status, palette);
                let mut checks_col = v_flex().gap_1p5();
                for chk in &cat.checks {
                    let chk_col = status_color(chk.status, palette);
                    let fix_opt = chk.fix.clone();
                    checks_col = checks_col.child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .px_2p5()
                            .py_1p5()
                            .rounded_md()
                            .bg(palette.bg)
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_semibold()
                                            .text_color(chk_col)
                                            .child(status_tag(chk.status)),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_medium()
                                            .text_color(palette.text_1)
                                            .child(chk.id.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(palette.text_2)
                                            .child(chk.message.clone()),
                                    ),
                            )
                            .when_some(fix_opt, |row, fix| {
                                let id = SharedString::from(format!("fix-{}", chk.id));
                                row.child(Button::new(id).ghost().xsmall().label("Fix").on_click(
                                    cx.listener(move |this, _, window, cx| match fix.kind {
                                        "open-preference" => {
                                            let target = fix
                                                .target
                                                .clone()
                                                .unwrap_or_else(|| "basic".to_string());
                                            (this.on_open_pref)(target, cx);
                                        }
                                        "open-log-dir" => {
                                            let _ =
                                                os_services::open_path(&this.core.paths.log_dir);
                                        }
                                        "restart-engine" => {
                                            let rx = run_on_core(&this.core, |core| async move {
                                                core.restart_engine().await
                                            });
                                            cx.spawn_in(window, async move |this, cx| {
                                                let _ = rx.await;
                                                let _ = this.update_in(cx, |v, window, cx| {
                                                    v.run_check(false, window, cx);
                                                });
                                            })
                                            .detach();
                                        }
                                        _ => {}
                                    }),
                                ))
                            }),
                    );
                }

                body = body.child(
                    v_flex()
                        .p_3()
                        .rounded_lg()
                        .bg(palette.surface_1)
                        .border_1()
                        .border_color(palette.border)
                        .gap_2()
                        .child(
                            h_flex()
                                .justify_between()
                                .items_center()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_semibold()
                                        .text_color(palette.text_1)
                                        .child(cat.id.to_uppercase()),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .font_semibold()
                                        .text_color(cat_col)
                                        .child(status_tag(cat.status)),
                                ),
                        )
                        .child(checks_col),
                );
            }
        }

        v_flex()
            .id("health-view")
            .flex_1()
            .h_full()
            .p_5()
            .gap_4()
            .bg(palette.bg)
            .child(header)
            .when_some(self.notice.clone(), |col, msg| {
                col.child(div().text_xs().text_color(palette.primary).child(msg))
            })
            .child(body)
            .test_support()
    }
}

fn status_color(status: HealthStatus, palette: RisukoPalette) -> gpui_kit::Hsla {
    match status {
        HealthStatus::Ok => palette.success,
        HealthStatus::Warn => palette.warning,
        HealthStatus::Fail => palette.danger,
        HealthStatus::Skipped => palette.text_2,
    }
}

fn status_tag(status: HealthStatus) -> &'static str {
    match status {
        HealthStatus::Ok => "OK",
        HealthStatus::Warn => "WARN",
        HealthStatus::Fail => "FAIL",
        HealthStatus::Skipped => "SKIP",
    }
}
