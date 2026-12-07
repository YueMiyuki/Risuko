use crate::ui::toast::Tone;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Enter as InputEnter, InputState};
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    canvas, div, fill, point, px, rgb, size, App, AppContext as _, Bounds, Context, Entity, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
};
use risuko_core::i18n::I18n;
use risuko_core::share_service::{
    generate_qr_matrix, QrMatrix, ResolvedShareSession, ShareDirection, ShareStatus, ShareTransfer,
};
use risuko_core::utils::format::bytes_to_size;
use risuko_core::RisukoCore;

use crate::shell::os_services;

use super::motion::{mo_enter, segmented_pill_overlay, spinning_icon, EnterPreset};
use super::theme::RisukoPalette;
use super::{
    control_input, copy_to_clipboard, prompt_directory, prompt_files, run_on_core, BoxUiAction,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShareTab {
    Send,
    Receive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShareBusy {
    None,
    Sending,
    LookingUp,
    Receiving,
}

pub struct ShareView {
    core: Arc<RisukoCore>,
    tab: ShareTab,
    staged_paths: Vec<PathBuf>,
    receive_input: Entity<InputState>,
    transfers: Vec<ShareTransfer>,
    resolved: Option<ResolvedShareSession>,
    cached_qr: Option<(String, Arc<QrMatrix>)>,

    busy: ShareBusy,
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
            cached_qr: None,

            busy: ShareBusy::None,
            on_open_login: Box::new(on_open_login),
        }
    }

    pub fn refresh_transfers(&mut self, cx: &mut Context<Self>) {
        self.transfers = self.core.share_list();
        cx.notify();
    }

    pub fn open_from_deep_link(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.tab = ShareTab::Receive;
        let val = url.to_string();
        self.receive_input.update(cx, |s, cx| {
            s.set_value(val, window, cx);
        });
        if self.core.auth_snapshot().is_logged_in {
            self.lookup_receive(window, cx);
        } else {
            (self.on_open_login)(window, cx);
            cx.notify();
        }
    }

    fn pick_to_stage(&mut self, folder: bool, window: &mut Window, cx: &mut Context<Self>) {
        let rx = if folder {
            prompt_directory(cx)
        } else {
            prompt_files(true, cx)
        };
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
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
        if self.staged_paths.is_empty() || self.busy != ShareBusy::None {
            return;
        }
        let paths = self.staged_paths.clone();
        self.busy = ShareBusy::Sending;

        cx.notify();
        let rx = run_on_core(&self.core, |core| async move {
            core.share_start_send(paths).await
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = rx.await;
            let _ = this.update(cx, |view, cx| {
                view.busy = ShareBusy::None;
                match res {
                    Ok(Ok(_)) => {
                        view.staged_paths.clear();
                        view.transfers = view.core.share_list();
                    }
                    Ok(Err(e)) => Tone::Error.msg(e, cx),
                    Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn lookup_receive(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy != ShareBusy::None {
            return;
        }
        let raw = self.receive_input.read(cx).value().to_string();
        if raw.trim().is_empty() {
            return;
        }
        self.busy = ShareBusy::LookingUp;

        self.resolved = None;
        cx.notify();
        let rx = run_on_core(&self.core, |core| async move {
            core.share_lookup_code(&raw).await
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = rx.await;
            let _ = this.update(cx, |view, cx| {
                view.busy = ShareBusy::None;
                match res {
                    Ok(Ok(session)) => view.resolved = Some(session),
                    Ok(Err(e)) => Tone::Error.msg(e, cx),
                    Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn accept_resolved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy != ShareBusy::None {
            return;
        }
        let Some(session) = self.resolved.clone() else {
            return;
        };
        self.busy = ShareBusy::Receiving;

        cx.notify();
        let core = self.core.clone();
        let paths_rx = prompt_directory(cx);
        cx.spawn_in(window, async move |this, cx| {
            let chosen = match paths_rx.await {
                Ok(Ok(Some(mut paths))) => paths.pop(),
                _ => None,
            };
            let Some(chosen) = chosen else {
                let _ = this.update(cx, |view, cx| {
                    view.busy = ShareBusy::None;
                    cx.notify();
                });
                return;
            };
            let rx = run_on_core(&core, |c| async move {
                c.share_start_receive(session, chosen).await
            });
            let res = rx.await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.busy = ShareBusy::None;
                match res {
                    Ok(Ok(_)) => {
                        view.resolved = None;
                        view.receive_input.update(cx, |s, cx| {
                            s.set_value("", window, cx);
                        });
                        view.transfers = view.core.share_list();
                    }
                    Ok(Err(e)) => Tone::Error.msg(e, cx),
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

fn path_badge(path: &str, t: &I18n, palette: RisukoPalette) -> Option<(String, Hsla)> {
    match path.to_ascii_lowercase().as_str() {
        "direct" => Some((t.t("share.path-direct-short"), palette.success)),
        "relay" => Some((t.t("share.path-relay-short"), palette.warning)),
        "mixed" => Some((t.t("share.path-mixed-short"), palette.primary)),
        _ => None,
    }
}

fn is_active_status(status: ShareStatus) -> bool {
    matches!(
        status,
        ShareStatus::Preparing
            | ShareStatus::Waiting
            | ShareStatus::Connecting
            | ShareStatus::Transferring
    )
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
                    .rounded(px(8.))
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

            let active_send = self
                .transfers
                .iter()
                .find(|tr| tr.direction == ShareDirection::Send && is_active_status(tr.status))
                .cloned();

            let active_send_id = active_send.as_ref().map(|tr| tr.id.clone());

            let tab_body = match self.tab {
                ShareTab::Send => {
                    if let Some(tr) = active_send.as_ref() {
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
                        let badge = path_badge(&tr.path, &t, palette);
                        let qr_matrix = if url.is_empty() {
                            None
                        } else {
                            if self
                                .cached_qr
                                .as_ref()
                                .is_none_or(|(cached_url, _)| cached_url != &url)
                            {
                                self.cached_qr = generate_qr_matrix(&url)
                                    .ok()
                                    .map(|qr| (url.clone(), Arc::new(qr)));
                            }
                            self.cached_qr.as_ref().map(|(_, qr)| qr.clone())
                        };
                        let qr_box = qr_matrix.map(|qr| {
                            let side = qr.width.max(1);
                            let cell = (160.0 / side as f32).floor().max(2.0);
                            let total_px = cell * side as f32;
                            div()
                                .p(px(10.))
                                .rounded(px(8.))
                                .bg(gpui_kit::white())
                                .border_1()
                                .border_color(palette.border)
                                .child(
                                    div().w(px(total_px)).h(px(total_px)).child(
                                        canvas(
                                            |_, _, _| {},
                                            move |bounds, _, window, _| {
                                                let dark_col: Hsla = rgb(0x111111).into();
                                                let w = qr.width;
                                                for r in 0..w {
                                                    let row_off = r * w;
                                                    let mut c = 0;
                                                    while c < w {
                                                        if !qr.modules[row_off + c] {
                                                            c += 1;
                                                            continue;
                                                        }
                                                        let start = c;
                                                        while c < w && qr.modules[row_off + c] {
                                                            c += 1;
                                                        }
                                                        window.paint_quad(fill(
                                                            Bounds::new(
                                                                point(
                                                                    bounds.origin.x
                                                                        + px(start as f32 * cell),
                                                                    bounds.origin.y
                                                                        + px(r as f32 * cell),
                                                                ),
                                                                size(
                                                                    px((c - start) as f32 * cell),
                                                                    px(cell),
                                                                ),
                                                            ),
                                                            dark_col,
                                                        ));
                                                    }
                                                }
                                            },
                                        )
                                        .size_full(),
                                    ),
                                )
                        });

                        v_flex()
                            .p(px(20.))
                            .rounded(px(8.))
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
                                                            .hover(|s| s.bg(palette.surface_2))
                                                            .text_size(px(11.5))
                                                            .text_color(palette.text_1)
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    copy_to_clipboard(
                                                                        &this.core,
                                                                        code_cp.clone(),
                                                                        cx,
                                                                    );
                                                                    Tone::Success.msg(
                                                                        this.core
                                                                            .i18n()
                                                                            .t("share.copied"),
                                                                        cx,
                                                                    );
                                                                },
                                                            ))
                                                            .child(
                                                                Icon::new(IconName::Copy)
                                                                    .size(px(12.)),
                                                            )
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
                                                                .h(px(28.))
                                                                .px(px(10.))
                                                                .rounded(px(6.))
                                                                .bg(palette.surface_2)
                                                                .hover(|s| {
                                                                    s.bg(palette.border_strong)
                                                                })
                                                                .items_center()
                                                                .cursor_pointer()
                                                                .text_size(px(11.5))
                                                                .text_color(palette.text_1)
                                                                .on_click(cx.listener(
                                                                    move |this, _, _, cx| {
                                                                        copy_to_clipboard(
                                                                            &this.core,
                                                                            url_cp.clone(),
                                                                            cx,
                                                                        );
                                                                        Tone::Success.msg(
                                                                            this.core
                                                                                .i18n()
                                                                                .t("share.copied"),
                                                                            cx,
                                                                        );
                                                                    },
                                                                ))
                                                                .child(t.t("share.copy-url")),
                                                        ),
                                                )
                                            })
                                            .child(
                                                h_flex().gap(px(8.)).items_center().child(
                                                    div()
                                                        .px(px(7.))
                                                        .py(px(2.))
                                                        .rounded(px(4.))
                                                        .bg(palette.primary_soft)
                                                        .text_size(px(11.))
                                                        .text_color(palette.primary)
                                                        .child(t.t(status_key(tr.status))),
                                                ),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .h(px(5.))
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
                                    .gap(px(10.))
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap(px(8.))
                                            .when_some(badge, |row, (label, tint)| {
                                                row.child(
                                                    div()
                                                        .px(px(7.))
                                                        .py(px(2.))
                                                        .rounded(px(4.))
                                                        .bg(tint.opacity(0.14))
                                                        .text_size(px(11.))
                                                        .font_medium()
                                                        .text_color(tint)
                                                        .child(label),
                                                )
                                            })
                                            .child(
                                                div()
                                                    .text_size(px(11.5))
                                                    .text_color(palette.text_2)
                                                    .child(format!(
                                                        "{:.0}% · {} / {} · {}/s",
                                                        pct * 100.0,
                                                        bytes_to_size(tr.transferred),
                                                        bytes_to_size(tr.total),
                                                        bytes_to_size(tr.speed_bps as u64)
                                                    )),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .id("share-cancel-active")
                                            .h(px(28.))
                                            .px(px(12.))
                                            .rounded(px(6.))
                                            .border_1()
                                            .border_color(palette.danger.opacity(0.4))
                                            .hover(|s| s.bg(palette.danger.opacity(0.08)))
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
                        let sending = self.busy == ShareBusy::Sending;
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
                            .rounded(px(8.))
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
                                    .items_center()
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
                                        .w(px(190.))
                                        .rounded(px(6.))
                                        .bg(palette.primary)
                                        .items_center()
                                        .justify_center()
                                        .gap(px(6.))
                                        .when(sending, |el| el.opacity(0.7))
                                        .when(!sending, |el| {
                                            el.cursor_pointer()
                                                .hover(|s| s.bg(palette.primary_hover))
                                        })
                                        .text_size(px(12.5))
                                        .font_medium()
                                        .text_color(gpui_kit::white())
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.start_send_staged(window, cx);
                                        }))
                                        .when(sending, |el| {
                                            el.child(spinning_icon(
                                                IconName::RefreshCw,
                                                px(13.),
                                                gpui_kit::white(),
                                                "share-gen-spin",
                                                cx,
                                            ))
                                        })
                                        .child(if sending {
                                            t.t("share.preparing")
                                        } else {
                                            t.t("share.generate-code")
                                        }),
                                )
                            })
                    }
                }
                ShareTab::Receive => {
                    let looking_up = self.busy == ShareBusy::LookingUp;
                    let receiving = self.busy == ShareBusy::Receiving;
                    v_flex()
                        .p(px(20.))
                        .rounded(px(8.))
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
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .flex_1()
                                        .on_action(cx.listener(
                                            |this, ev: &InputEnter, window, cx| {
                                                if !ev.secondary
                                                    && !ev.shift
                                                    && !this.receive_input.read(cx).is_composing()
                                                {
                                                    cx.stop_propagation();
                                                    this.lookup_receive(window, cx);
                                                }
                                            },
                                        ))
                                        .child(control_input(&self.receive_input, palette)),
                                )
                                .child(
                                    h_flex()
                                        .id("share-lookup-btn")
                                        .h(px(32.))
                                        .px(px(14.))
                                        .rounded(px(6.))
                                        .bg(palette.primary)
                                        .items_center()
                                        .justify_center()
                                        .gap(px(6.))
                                        .when(looking_up, |el| el.opacity(0.7))
                                        .when(!looking_up, |el| {
                                            el.cursor_pointer()
                                                .hover(|s| s.bg(palette.primary_hover))
                                        })
                                        .text_size(px(12.5))
                                        .font_medium()
                                        .text_color(gpui_kit::white())
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.lookup_receive(window, cx);
                                        }))
                                        .when(looking_up, |el| {
                                            el.child(spinning_icon(
                                                IconName::RefreshCw,
                                                px(13.),
                                                gpui_kit::white(),
                                                "share-lookup-spin",
                                                cx,
                                            ))
                                        })
                                        .child(t.t("share.look-up")),
                                ),
                        )
                        .when_some(self.resolved.clone(), |col, session| {
                            let total: u64 = session.files.iter().map(|f| f.size).sum();
                            let mut file_preview = v_flex().gap(px(3.));
                            for f in session.files.iter().take(5) {
                                file_preview = file_preview.child(
                                    h_flex()
                                        .justify_between()
                                        .gap(px(8.))
                                        .text_size(px(11.5))
                                        .text_color(palette.text_2)
                                        .child(div().min_w_0().truncate().child(f.name.clone()))
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .text_color(palette.text_3)
                                                .child(bytes_to_size(f.size)),
                                        ),
                                );
                            }
                            col.child(mo_enter(
                                v_flex()
                                    .p(px(14.))
                                    .rounded(px(8.))
                                    .bg(palette.bg)
                                    .border_1()
                                    .border_color(palette.primary)
                                    .gap(px(10.))
                                    .child(
                                        h_flex()
                                            .justify_between()
                                            .items_center()
                                            .gap(px(12.))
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
                                                    .h(px(32.))
                                                    .px(px(12.))
                                                    .rounded(px(6.))
                                                    .bg(palette.primary)
                                                    .items_center()
                                                    .justify_center()
                                                    .gap(px(6.))
                                                    .when(receiving, |el| el.opacity(0.7))
                                                    .when(!receiving, |el| {
                                                        el.cursor_pointer()
                                                            .hover(|s| s.bg(palette.primary_hover))
                                                    })
                                                    .text_size(px(12.))
                                                    .font_medium()
                                                    .text_color(gpui_kit::white())
                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                        this.accept_resolved(window, cx);
                                                    }))
                                                    .when(receiving, |el| {
                                                        el.child(spinning_icon(
                                                            IconName::RefreshCw,
                                                            px(12.),
                                                            gpui_kit::white(),
                                                            "share-accept-spin",
                                                            cx,
                                                        ))
                                                    })
                                                    .child(t.t("share.choose-folder-receive")),
                                            ),
                                    )
                                    .when(!session.files.is_empty(), |box_el| {
                                        box_el.child(file_preview)
                                    }),
                                "share-resolved-card",
                                EnterPreset::TabEnter,
                                cx,
                            ))
                        })
                }
            };

            center = center.child(tabs).child(mo_enter(
                v_flex().child(tab_body),
                SharedString::from(format!("share-tab-body-{:?}", self.tab)),
                EnterPreset::TabEnter,
                cx,
            ));

            let listed: Vec<&ShareTransfer> = self
                .transfers
                .iter()
                .filter(|tr| {
                    !(self.tab == ShareTab::Send && active_send_id.as_deref() == Some(&tr.id))
                })
                .collect();

            if !listed.is_empty() {
                let mut tr_col = v_flex().gap(px(8.)).child(
                    div()
                        .text_size(px(12.))
                        .font_semibold()
                        .text_color(palette.text_3)
                        .child(t.t("share.transfers")),
                );
                for tr in listed {
                    let id_action = tr.id.clone();
                    let active = is_active_status(tr.status);
                    let pct = if tr.total > 0 {
                        (tr.transferred as f32 / tr.total as f32).clamp(0.0, 1.0)
                    } else if tr.status == ShareStatus::Completed {
                        1.0
                    } else {
                        0.0
                    };
                    let badge = path_badge(&tr.path, &t, palette);
                    let dest_dir = tr.dest_dir.clone();
                    let err_msg = tr.error.clone().filter(|e| !e.trim().is_empty());
                    let title = tr
                        .files
                        .first()
                        .map(|f| {
                            if tr.files.len() > 1 {
                                format!("{} (+{})", f.name, tr.files.len() - 1)
                            } else {
                                f.name.clone()
                            }
                        })
                        .unwrap_or_else(|| t.t("share.untitled"));
                    let show_progress = active
                        || tr.status == ShareStatus::Completed
                        || tr.status == ShareStatus::Terminated;
                    let status_color = match tr.status {
                        ShareStatus::Error => palette.danger,
                        ShareStatus::Completed => palette.success,
                        ShareStatus::Transferring | ShareStatus::Connecting => palette.primary,
                        _ => palette.text_3,
                    };

                    tr_col = tr_col.child(
                        v_flex()
                            .p(px(12.))
                            .rounded(px(8.))
                            .bg(palette.surface_1)
                            .border_1()
                            .border_color(palette.border)
                            .gap(px(8.))
                            .child(
                                h_flex()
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
                                                        ShareDirection::Receive => {
                                                            t.t("share.receive")
                                                        }
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(13.))
                                                    .font_medium()
                                                    .text_color(palette.text_1)
                                                    .truncate()
                                                    .child(title),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap(px(8.))
                                            .child(
                                                div()
                                                    .text_size(px(11.5))
                                                    .font_medium()
                                                    .text_color(status_color)
                                                    .child(t.t(status_key(tr.status))),
                                            )
                                            .when_some(dest_dir, |row, dir| {
                                                let dir_id = format!("sh-dir-{}", tr.id);
                                                row.child(
                                                    h_flex()
                                                        .id(SharedString::from(dir_id))
                                                        .w(px(24.))
                                                        .h(px(24.))
                                                        .rounded(px(5.))
                                                        .items_center()
                                                        .justify_center()
                                                        .cursor_pointer()
                                                        .text_color(palette.text_2)
                                                        .hover(|s| {
                                                            s.bg(palette.surface_2)
                                                                .text_color(palette.text_1)
                                                        })
                                                        .on_click(move |_, _, _| {
                                                            let _ = os_services::open_path(
                                                                Path::new(&dir),
                                                            );
                                                        })
                                                        .child(
                                                            Icon::new(IconName::FolderOpen)
                                                                .size(px(13.)),
                                                        ),
                                                )
                                            })
                                            .child(
                                                h_flex()
                                                    .id(SharedString::from(format!(
                                                        "sh-rm-{}",
                                                        tr.id
                                                    )))
                                                    .w(px(24.))
                                                    .h(px(24.))
                                                    .rounded(px(5.))
                                                    .items_center()
                                                    .justify_center()
                                                    .cursor_pointer()
                                                    .text_color(palette.text_3)
                                                    .hover(|s| {
                                                        s.bg(palette.surface_2)
                                                            .text_color(palette.danger)
                                                    })
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            let id = id_action.clone();
                                                            if active {
                                                                let rx = run_on_core(
                                                                    &this.core,
                                                                    |c| async move {
                                                                        c.share_cancel(&id).await;
                                                                    },
                                                                );
                                                                cx.spawn_in(
                                                                    window,
                                                                    async move |this, cx| {
                                                                        let _ = rx.await;
                                                                        let _ = this.update(
                                                                            cx,
                                                                            |v, cx| {
                                                                                v.refresh_transfers(
                                                                                    cx,
                                                                                )
                                                                            },
                                                                        );
                                                                    },
                                                                )
                                                                .detach();
                                                            } else {
                                                                this.core.share_remove(&id);
                                                                this.refresh_transfers(cx);
                                                            }
                                                        },
                                                    ))
                                                    .child(
                                                        Icon::new(if active {
                                                            IconName::X
                                                        } else {
                                                            IconName::Trash
                                                        })
                                                        .size(px(13.)),
                                                    ),
                                            ),
                                    ),
                            )
                            .when(show_progress && tr.total > 0, |card| {
                                card.child(
                                    div()
                                        .w_full()
                                        .h(px(4.))
                                        .rounded_full()
                                        .bg(palette.surface_2)
                                        .overflow_hidden()
                                        .child(div().h_full().w(gpui_kit::relative(pct)).bg(
                                            if tr.status == ShareStatus::Completed {
                                                palette.success
                                            } else {
                                                palette.primary
                                            },
                                        )),
                                )
                                .child(
                                    h_flex()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(8.))
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .gap(px(8.))
                                                .when_some(badge, |row, (label, tint)| {
                                                    row.child(
                                                        div()
                                                            .px(px(6.))
                                                            .py(px(2.))
                                                            .rounded(px(4.))
                                                            .bg(tint.opacity(0.14))
                                                            .text_size(px(10.5))
                                                            .font_medium()
                                                            .text_color(tint)
                                                            .child(label),
                                                    )
                                                })
                                                .child(
                                                    div()
                                                        .text_size(px(11.5))
                                                        .text_color(palette.text_2)
                                                        .child(format!(
                                                            "{:.0}% · {} / {}",
                                                            pct * 100.0,
                                                            bytes_to_size(tr.transferred),
                                                            bytes_to_size(tr.total),
                                                        )),
                                                ),
                                        )
                                        .when(
                                            tr.speed_bps > 0.0
                                                && tr.status == ShareStatus::Transferring,
                                            |row| {
                                                row.child(
                                                    div()
                                                        .text_size(px(11.5))
                                                        .font_medium()
                                                        .text_color(palette.primary)
                                                        .child(format!(
                                                            "{}/s",
                                                            bytes_to_size(tr.speed_bps as u64)
                                                        )),
                                                )
                                            },
                                        ),
                                )
                            })
                            .when_some(err_msg, |card, msg| {
                                card.child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(palette.danger)
                                        .child(msg),
                                )
                            }),
                    );
                }
                center = center.child(tr_col);
            }
        }

        v_flex()
            .id("share-view")
            .flex_1()
            .h_full()
            .min_w_0()
            .bg(palette.bg)
            .child(mo_enter(
                header,
                "share-header",
                EnterPreset::HeaderEnter,
                cx,
            ))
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
