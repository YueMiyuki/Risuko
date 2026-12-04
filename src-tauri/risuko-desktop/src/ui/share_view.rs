use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, rgb, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
};
use risuko_core::share_service::{
    generate_qr_matrix, ResolvedShareSession, ShareDirection, ShareStatus, ShareTransfer,
};
use risuko_core::utils::format::bytes_to_size;
use risuko_core::RisukoCore;

use crate::shell::os_services;

use super::motion::{mo_enter, segmented_pill_overlay, EnterPreset};
use super::run_on_core;
use super::theme::RisukoPalette;
use super::BoxUiAction;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShareTab {
    Send,
    Receive,
}

pub struct ShareView {
    core: Arc<RisukoCore>,
    tab: ShareTab,
    staged_paths: Vec<PathBuf>,
    receive_input: Entity<InputState>,
    transfers: Vec<ShareTransfer>,
    resolved: Option<ResolvedShareSession>,
    status_msg: Option<String>,
    busy: bool,
    on_open_login: BoxUiAction,
}

impl ShareView {
    pub fn new(
        core: Arc<RisukoCore>,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_open_login: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        let ph = core.i18n().t("share.code-placeholder");
        let receive_input = cx.new(|cx| InputState::new(window, cx).placeholder(ph));
        let transfers = core.share_list();
        Self {
            core,
            tab: ShareTab::Send,
            staged_paths: Vec::new(),
            receive_input,
            transfers,
            resolved: None,
            status_msg: None,
            busy: false,
            on_open_login: Box::new(on_open_login),
        }
    }

    pub fn refresh_transfers(&mut self, cx: &mut Context<Self>) {
        self.transfers = self.core.share_list();
        cx.notify();
    }

    fn pick_to_stage(&mut self, folder: bool, window: &mut Window, cx: &mut Context<Self>) {
        let rx = run_on_core(&self.core, |_| async move {
            if folder {
                os_services::pick_directory(None)
                    .await
                    .into_iter()
                    .collect()
            } else {
                os_services::pick_files("Select files", "All Files", &[]).await
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(paths) = rx.await {
                let _ = this.update(cx, |view, cx| {
                    for p in paths {
                        if !view.staged_paths.contains(&p) {
                            view.staged_paths.push(p);
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn start_send_staged(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.staged_paths.is_empty() {
            return;
        }
        let paths = self.staged_paths.clone();
        self.busy = true;
        self.status_msg = None;
        cx.notify();
        let rx = run_on_core(&self.core, |core| async move {
            core.share_start_send(paths).await
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = rx.await;
            let _ = this.update(cx, |view, cx| {
                view.busy = false;
                match res {
                    Ok(Ok(_)) => {
                        view.staged_paths.clear();
                        view.transfers = view.core.share_list();
                    }
                    Ok(Err(e)) => view.status_msg = Some(e),
                    Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn lookup_receive(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.receive_input.read(cx).value().to_string();
        if raw.trim().is_empty() {
            return;
        }
        self.busy = true;
        self.status_msg = None;
        cx.notify();
        let rx = run_on_core(&self.core, |core| async move {
            core.share_lookup_code(&raw).await
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = rx.await;
            let _ = this.update(cx, |view, cx| {
                view.busy = false;
                match res {
                    Ok(Ok(session)) => view.resolved = Some(session),
                    Ok(Err(e)) => view.status_msg = Some(e),
                    Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn accept_resolved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.resolved.clone() else {
            return;
        };
        self.busy = true;
        cx.notify();
        let rx = run_on_core(&self.core, |core| async move {
            let default_dir = core
                .get_config()
                .ok()
                .and_then(|c| c.get("dir").and_then(|v| v.as_str()).map(PathBuf::from));
            let chosen = os_services::pick_directory(default_dir.as_deref())
                .await
                .or(default_dir)
                .unwrap_or_else(|| PathBuf::from("."));
            core.share_start_receive(session, chosen).await
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = rx.await;
            let _ = this.update(cx, |view, cx| {
                view.busy = false;
                match res {
                    Ok(Ok(_)) => {
                        view.resolved = None;
                        view.transfers = view.core.share_list();
                    }
                    Ok(Err(e)) => view.status_msg = Some(e),
                    Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
    }
}

fn status_key(status: ShareStatus) -> &'static str {
    match status {
        ShareStatus::Preparing => "share.status-preparing",
        ShareStatus::Waiting => "share.status-waiting",
        ShareStatus::Connecting => "share.status-connecting",
        ShareStatus::Transferring => "share.status-transferring",
        ShareStatus::Completed => "share.status-completed",
        ShareStatus::Terminated => "share.status-terminated",
        ShareStatus::Error => "share.status-error",
        ShareStatus::Cancelled => "share.status-cancelled",
    }
}

impl Render for ShareView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();
        let rtl = t.is_rtl();
        let auth = self.core.auth_snapshot();

        #[cfg(not(target_os = "macos"))]
        let header_pr = px(128.);
        #[cfg(target_os = "macos")]
        let header_pr = px(0.);

        let header = h_flex()
            .mx(px(36.))
            .pt(px(8.))
            .pb(px(8.))
            .pr(header_pr)
            .border_b_1()
            .border_color(palette.border)
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_size(px(15.))
                    .font_semibold()
                    .text_color(palette.text_1)
                    .child(t.t("share.title")),
            );

        let mut center = v_flex()
            .w_full()
            .max_w(px(760.))
            .mx_auto()
            .px(px(28.))
            .py(px(24.))
            .gap(px(18.));

        if !auth.is_logged_in {
            center = center.child(
                v_flex()
                    .p(px(32.))
                    .rounded(px(10.))
                    .bg(palette.surface_1)
                    .border_1()
                    .border_color(palette.border)
                    .items_center()
                    .gap(px(12.))
                    .child(
                        h_flex()
                            .w(px(48.))
                            .h(px(48.))
                            .rounded_full()
                            .bg(palette.primary_soft)
                            .items_center()
                            .justify_center()
                            .child(
                                Icon::new(IconName::Share2)
                                    .size(px(22.))
                                    .text_color(palette.primary),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_semibold()
                            .text_color(palette.text_1)
                            .child(t.t("share.login-required-title")),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(palette.text_2)
                            .text_center()
                            .child(t.t("share.login-required-description")),
                    )
                    .child(
                        h_flex()
                            .id("share-login-btn")
                            .mt(px(4.))
                            .h(px(32.))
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
                                (this.on_open_login)(window, cx);
                            }))
                            .child(t.t("sync.login")),
                    ),
            );
        } else {
            let active_idx = if self.tab == ShareTab::Send { 0 } else { 1 };
            let tabs = h_flex()
                .w(px(220.))
                .h(px(34.))
                .p(px(3.))
                .rounded(px(8.))
                .bg(palette.surface_2)
                .child(
                    h_flex()
                        .relative()
                        .w_full()
                        .h_full()
                        .child(
                            segmented_pill_overlay(
                                "share-tab-pill",
                                active_idx,
                                2,
                                rtl,
                                palette.bg,
                                px(6.),
                                window,
                                cx,
                            )
                            .shadow_xs(),
                        )
                        .child(
                            h_flex()
                                .id("share-tab-send")
                                .relative()
                                .flex_1()
                                .h_full()
                                .rounded(px(6.))
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .text_size(px(12.5))
                                .font_medium()
                                .when(self.tab == ShareTab::Send, |el| {
                                    el.text_color(palette.text_1)
                                })
                                .when(self.tab != ShareTab::Send, |el| {
                                    el.text_color(palette.text_2)
                                        .hover(|s| s.text_color(palette.text_1))
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.tab = ShareTab::Send;
                                    cx.notify();
                                }))
                                .child(t.t("share.send")),
                        )
                        .child(
                            h_flex()
                                .id("share-tab-receive")
                                .relative()
                                .flex_1()
                                .h_full()
                                .rounded(px(6.))
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .text_size(px(12.5))
                                .font_medium()
                                .when(self.tab == ShareTab::Receive, |el| {
                                    el.text_color(palette.text_1)
                                })
                                .when(self.tab != ShareTab::Receive, |el| {
                                    el.text_color(palette.text_2)
                                        .hover(|s| s.text_color(palette.text_1))
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.tab = ShareTab::Receive;
                                    cx.notify();
                                }))
                                .child(t.t("share.receive")),
                        ),
                );

            let active_send = self.transfers.iter().find(|tr| {
                tr.direction == ShareDirection::Send
                    && matches!(
                        tr.status,
                        ShareStatus::Preparing
                            | ShareStatus::Waiting
                            | ShareStatus::Connecting
                            | ShareStatus::Transferring
                    )
            });

            let tab_body = match self.tab {
                ShareTab::Send => {
                    if let Some(tr) = active_send {
                        let code = tr.device_code.clone().unwrap_or_default();
                        let url = tr.url.clone().unwrap_or_default();
                        let code_cp = code.clone();
                        let url_cp = url.clone();
                        let id_cancel = tr.id.clone();
                        let pct = if tr.total > 0 {
                            (tr.transferred as f32 / tr.total as f32).clamp(0.0, 1.0)
                        } else {
                            0.0
                        };
                        let qr_box =
                            (!url.is_empty())
                                .then(|| generate_qr_matrix(&url).ok())
                                .flatten()
                                .map(|qr| {
                                    let cell = (160.0 / qr.width.max(1) as f32).floor().max(2.0);
                                    let mut rows = v_flex()
                                        .p(px(10.))
                                        .rounded(px(10.))
                                        .bg(gpui_kit::white())
                                        .border_1()
                                        .border_color(palette.border);
                                    for r in 0..qr.width {
                                        let mut row = h_flex();
                                        for c in 0..qr.width {
                                            let dark = qr.modules[r * qr.width + c];
                                            row = row.child(div().w(px(cell)).h(px(cell)).bg(
                                                if dark { rgb(0x111111) } else { rgb(0xffffff) },
                                            ));
                                        }
                                        rows = rows.child(row);
                                    }
                                    rows
                                });

                        v_flex()
                            .p(px(20.))
                            .rounded(px(10.))
                            .bg(palette.surface_1)
                            .border_1()
                            .border_color(palette.border)
                            .gap(px(14.))
                            .child(
                                h_flex()
                                    .gap(px(20.))
                                    .items_center()
                                    .when_some(qr_box, |row, qr| row.child(qr))
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .gap(px(10.))
                                            .child(
                                                div()
                                                    .text_size(px(11.5))
                                                    .text_color(palette.text_3)
                                                    .child(t.t("share.device-code")),
                                            )
                                            .child(
                                                h_flex()
                                                    .items_center()
                                                    .gap(px(10.))
                                                    .child(
                                                        div()
                                                            .text_size(px(28.))
                                                            .font_bold()
                                                            .text_color(palette.primary)
                                                            .child(code),
                                                    )
                                                    .child(
                                                        h_flex()
                                                            .id("share-copy-code")
                                                            .h(px(28.))
                                                            .px(px(10.))
                                                            .rounded(px(6.))
                                                            .border_1()
                                                            .border_color(palette.border_strong)
                                                            .items_center()
                                                            .gap(px(5.))
                                                            .cursor_pointer()
                                                            .text_size(px(11.5))
                                                            .text_color(palette.text_1)
                                                            .on_click(move |_, _, cx| {
                                                                cx.write_to_clipboard(
                                                                    gpui_kit::ClipboardItem::new_string(
                                                                        code_cp.clone(),
                                                                    ),
                                                                );
                                                            })
                                                            .child(Icon::new(IconName::Copy).size(px(12.)))
                                                            .child(t.t("share.copy-code")),
                                                    ),
                                            )
                                            .when(!url.is_empty(), |col| {
                                                col.child(
                                                    h_flex()
                                                        .gap(px(8.))
                                                        .items_center()
                                                        .child(
                                                            div()
                                                                .flex_1()
                                                                .min_w_0()
                                                                .truncate()
                                                                .text_size(px(11.5))
                                                                .text_color(palette.text_2)
                                                                .child(url),
                                                        )
                                                        .child(
                                                            h_flex()
                                                                .id("share-copy-url")
                                                                .h(px(26.))
                                                                .px(px(9.))
                                                                .rounded(px(6.))
                                                                .bg(palette.surface_2)
                                                                .items_center()
                                                                .cursor_pointer()
                                                                .text_size(px(11.5))
                                                                .text_color(palette.text_1)
                                                                .on_click(move |_, _, cx| {
                                                                    cx.write_to_clipboard(
                                                                        gpui_kit::ClipboardItem::new_string(
                                                                            url_cp.clone(),
                                                                        ),
                                                                    );
                                                                })
                                                                .child(t.t("share.copy-url")),
                                                        ),
                                                )
                                            })
                                            .child(
                                                h_flex()
                                                    .gap(px(8.))
                                                    .items_center()
                                                    .child(
                                                        div()
                                                            .px(px(7.))
                                                            .py(px(2.))
                                                            .rounded(px(4.))
                                                            .bg(palette.primary_soft)
                                                            .text_size(px(11.))
                                                            .text_color(palette.primary)
                                                            .child(t.t(status_key(tr.status))),
                                                    )
                                                    .child(
                                                        div()
                                                            .px(px(7.))
                                                            .py(px(2.))
                                                            .rounded(px(4.))
                                                            .bg(palette.surface_2)
                                                            .text_size(px(11.))
                                                            .text_color(palette.text_2)
                                                            .child(tr.path.clone()),
                                                    ),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .h(px(4.))
                                    .rounded_full()
                                    .bg(palette.surface_2)
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .h_full()
                                            .w(gpui_kit::relative(pct))
                                            .bg(palette.primary),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(palette.text_2)
                                            .child(format!(
                                                "{} / {} · {}/s",
                                                bytes_to_size(tr.transferred),
                                                bytes_to_size(tr.total),
                                                bytes_to_size(tr.speed_bps as u64)
                                            )),
                                    )
                                    .child(
                                        h_flex()
                                            .id("share-cancel-active")
                                            .h(px(28.))
                                            .px(px(12.))
                                            .rounded(px(6.))
                                            .border_1()
                                            .border_color(palette.danger.opacity(0.4))
                                            .items_center()
                                            .cursor_pointer()
                                            .text_size(px(12.))
                                            .text_color(palette.danger)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                let id = id_cancel.clone();
                                                let rx = run_on_core(&this.core, |c| async move {
                                                    c.share_cancel(&id).await;
                                                });
                                                cx.spawn_in(window, async move |this, cx| {
                                                    let _ = rx.await;
                                                    let _ = this.update(cx, |v, cx| {
                                                        v.refresh_transfers(cx)
                                                    });
                                                })
                                                .detach();
                                            }))
                                            .child(t.t("share.cancel")),
                                    ),
                            )
                    } else {
                        let mut staged_list = v_flex().gap(px(6.));
                        for (idx, p) in self.staged_paths.iter().enumerate() {
                            let name = p
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("file")
                                .to_string();
                            staged_list = staged_list.child(
                                h_flex()
                                    .px(px(10.))
                                    .py(px(6.))
                                    .rounded(px(6.))
                                    .bg(palette.bg)
                                    .border_1()
                                    .border_color(palette.border)
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .text_color(palette.text_1)
                                            .truncate()
                                            .child(name),
                                    )
                                    .child(
                                        div()
                                            .id(SharedString::from(format!("staged-rm-{idx}")))
                                            .cursor_pointer()
                                            .text_color(palette.text_3)
                                            .hover(|s| s.text_color(palette.danger))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if idx < this.staged_paths.len() {
                                                    this.staged_paths.remove(idx);
                                                    cx.notify();
                                                }
                                            }))
                                            .child(Icon::new(IconName::X).size(px(13.))),
                                    ),
                            );
                        }

                        v_flex()
                            .p(px(20.))
                            .rounded(px(10.))
                            .bg(palette.surface_1)
                            .border_1()
                            .border_color(palette.border)
                            .gap(px(12.))
                            .child(
                                v_flex()
                                    .gap(px(2.))
                                    .child(
                                        div()
                                            .text_size(px(14.))
                                            .font_semibold()
                                            .text_color(palette.text_1)
                                            .child(t.t("share.send-title")),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .text_color(palette.text_3)
                                            .child(t.t("share.send-description")),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .gap(px(8.))
                                    .child(
                                        h_flex()
                                            .id("share-send-files")
                                            .h(px(32.))
                                            .px(px(12.))
                                            .rounded(px(6.))
                                            .border_1()
                                            .border_color(palette.border_strong)
                                            .bg(palette.bg)
                                            .hover(|s| s.bg(palette.surface_2))
                                            .items_center()
                                            .gap(px(6.))
                                            .cursor_pointer()
                                            .text_size(px(12.5))
                                            .text_color(palette.text_1)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.pick_to_stage(false, window, cx);
                                            }))
                                            .child(Icon::new(IconName::FileUp).size(px(14.)))
                                            .child(t.t("share.add-files")),
                                    )
                                    .child(
                                        h_flex()
                                            .id("share-send-folder")
                                            .h(px(32.))
                                            .px(px(12.))
                                            .rounded(px(6.))
                                            .border_1()
                                            .border_color(palette.border_strong)
                                            .bg(palette.bg)
                                            .hover(|s| s.bg(palette.surface_2))
                                            .items_center()
                                            .gap(px(6.))
                                            .cursor_pointer()
                                            .text_size(px(12.5))
                                            .text_color(palette.text_1)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.pick_to_stage(true, window, cx);
                                            }))
                                            .child(Icon::new(IconName::FolderUp).size(px(14.)))
                                            .child(t.t("share.add-folder")),
                                    ),
                            )
                            .when(self.staged_paths.is_empty(), |col| {
                                col.child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(palette.text_3)
                                        .child(t.t("share.empty-hint")),
                                )
                            })
                            .when(!self.staged_paths.is_empty(), |col| {
                                col.child(staged_list).child(
                                    h_flex()
                                        .id("share-generate-code")
                                        .h(px(32.))
                                        .px(px(16.))
                                        .w(px(180.))
                                        .rounded(px(6.))
                                        .bg(palette.primary)
                                        .hover(|s| s.bg(palette.primary_hover))
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .text_size(px(12.5))
                                        .font_medium()
                                        .text_color(gpui_kit::white())
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.start_send_staged(window, cx);
                                        }))
                                        .child(t.t("share.generate-code")),
                                )
                            })
                    }
                }
                ShareTab::Receive => v_flex()
                    .p(px(20.))
                    .rounded(px(10.))
                    .bg(palette.surface_1)
                    .border_1()
                    .border_color(palette.border)
                    .gap(px(12.))
                    .child(
                        v_flex()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .font_semibold()
                                    .text_color(palette.text_1)
                                    .child(t.t("share.receive-title")),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(palette.text_3)
                                    .child(t.t("share.receive-description")),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .child(div().flex_1().child(Input::new(&self.receive_input)))
                            .child(
                                h_flex()
                                    .id("share-lookup-btn")
                                    .h(px(32.))
                                    .px(px(14.))
                                    .rounded(px(6.))
                                    .bg(palette.primary)
                                    .hover(|s| s.bg(palette.primary_hover))
                                    .items_center()
                                    .cursor_pointer()
                                    .text_size(px(12.5))
                                    .font_medium()
                                    .text_color(gpui_kit::white())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.lookup_receive(window, cx);
                                    }))
                                    .child(t.t("share.look-up")),
                            ),
                    )
                    .when_some(self.resolved.clone(), |col, session| {
                        let total: u64 = session.files.iter().map(|f| f.size).sum();
                        col.child(
                            v_flex()
                                .p(px(12.))
                                .rounded(px(8.))
                                .bg(palette.bg)
                                .border_1()
                                .border_color(palette.primary)
                                .gap(px(8.))
                                .child(
                                    h_flex()
                                        .justify_between()
                                        .items_center()
                                        .child(
                                            div()
                                                .text_size(px(13.))
                                                .font_semibold()
                                                .text_color(palette.text_1)
                                                .child(format!(
                                                    "{} · {} · {}",
                                                    session.device_code,
                                                    t.t_args(
                                                        "share.n-files",
                                                        &[(
                                                            "count",
                                                            &session.files.len().to_string()
                                                        )],
                                                    ),
                                                    bytes_to_size(total)
                                                )),
                                        )
                                        .child(
                                            h_flex()
                                                .id("share-accept-btn")
                                                .h(px(28.))
                                                .px(px(12.))
                                                .rounded(px(6.))
                                                .bg(palette.primary)
                                                .items_center()
                                                .cursor_pointer()
                                                .text_size(px(12.))
                                                .font_medium()
                                                .text_color(gpui_kit::white())
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.accept_resolved(window, cx);
                                                }))
                                                .child(t.t("share.choose-folder-receive")),
                                        ),
                                ),
                        )
                    }),
            };

            center = center.child(tabs).child(mo_enter(
                v_flex().child(tab_body),
                SharedString::from(format!("share-tab-body-{:?}", self.tab)),
                EnterPreset::TabEnter,
                cx,
            ));

            if !self.transfers.is_empty() {
                let mut tr_col = v_flex().gap(px(2.)).child(
                    div()
                        .text_size(px(12.))
                        .font_semibold()
                        .text_color(palette.text_3)
                        .mb(px(6.))
                        .child(t.t("share.transfers")),
                );
                for tr in &self.transfers {
                    let id_rm = tr.id.clone();
                    let title = tr
                        .files
                        .first()
                        .map(|f| f.name.clone())
                        .unwrap_or_else(|| t.t("share.untitled"));
                    tr_col = tr_col.child(
                        h_flex()
                            .py(px(10.))
                            .border_b_1()
                            .border_color(palette.border)
                            .items_center()
                            .justify_between()
                            .gap(px(10.))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .min_w_0()
                                    .child(
                                        div()
                                            .px(px(6.))
                                            .py(px(2.))
                                            .rounded(px(4.))
                                            .bg(palette.surface_2)
                                            .text_size(px(10.5))
                                            .text_color(palette.text_2)
                                            .child(match tr.direction {
                                                ShareDirection::Send => t.t("share.send"),
                                                ShareDirection::Receive => t.t("share.receive"),
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(13.))
                                            .text_color(palette.text_1)
                                            .truncate()
                                            .child(title),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(10.))
                                    .text_size(px(11.5))
                                    .text_color(palette.text_3)
                                    .child(t.t(status_key(tr.status)))
                                    .child(bytes_to_size(tr.total))
                                    .child(
                                        div()
                                            .id(SharedString::from(format!("sh-rm-{}", tr.id)))
                                            .cursor_pointer()
                                            .hover(|s| s.text_color(palette.danger))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.core.share_remove(&id_rm);
                                                this.refresh_transfers(cx);
                                            }))
                                            .child(Icon::new(IconName::Trash).size(px(13.))),
                                    ),
                            ),
                    );
                }
                center = center.child(tr_col);
            }
        }

        if let Some(msg) = &self.status_msg {
            center = center.child(
                div()
                    .text_size(px(12.))
                    .text_color(palette.danger)
                    .child(msg.clone()),
            );
        }

        v_flex()
            .id("share-view")
            .flex_1()
            .h_full()
            .min_w_0()
            .bg(palette.bg)
            .child(header)
            .child(
                v_flex()
                    .id("share-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .child(center),
            )
            .test_support()
    }
}
