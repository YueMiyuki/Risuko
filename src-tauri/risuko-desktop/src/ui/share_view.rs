use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{h_flex, v_flex, Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, rgb, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
};
use risuko_core::share_service::{
    generate_qr_matrix, ResolvedShareSession, ShareDirection, ShareStatus, ShareTransfer,
};
use risuko_core::utils::format::bytes_to_size;
use risuko_core::RisukoCore;

use crate::shell::os_services;

use super::run_on_core;
use super::theme::RisukoPalette;

pub struct ShareView {
    core: Arc<RisukoCore>,
    receive_input: Entity<InputState>,
    transfers: Vec<ShareTransfer>,
    resolved: Option<ResolvedShareSession>,
    status_msg: Option<String>,
    busy: bool,
}

impl ShareView {
    pub fn new(core: Arc<RisukoCore>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let receive_input = cx
            .new(|cx| InputState::new(window, cx).placeholder("Enter 6-char code or share URL..."));
        let transfers = core.share_list();
        Self {
            core,
            receive_input,
            transfers,
            resolved: None,
            status_msg: None,
            busy: false,
        }
    }

    pub fn refresh_transfers(&mut self, cx: &mut Context<Self>) {
        self.transfers = self.core.share_list();
        cx.notify();
    }

    fn send_files(&mut self, folder: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.busy = true;
        self.status_msg = None;
        cx.notify();
        let rx = run_on_core(&self.core, |core| async move {
            let paths: Vec<PathBuf> = if folder {
                os_services::pick_directory(None)
                    .await
                    .into_iter()
                    .collect()
            } else {
                os_services::pick_files("Select files to share", "All Files", &[]).await
            };
            if paths.is_empty() {
                return Ok(None);
            }
            core.share_start_send(paths).await.map(Some)
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = rx.await;
            let _ = this.update_in(cx, |view, _, cx| {
                view.busy = false;
                match res {
                    Ok(Ok(Some(_))) => {
                        view.transfers = view.core.share_list();
                    }
                    Ok(Ok(None)) => {}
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
            let _ = this.update_in(cx, |view, _, cx| {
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
            let _ = this.update_in(cx, |view, _, cx| {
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

impl Render for ShareView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();

        let mut transfer_list = v_flex().gap_3();
        for tr in &self.transfers {
            let id_cancel = tr.id.clone();
            let id_rm = tr.id.clone();
            let share_url = tr.url.clone();
            let code_opt = tr.device_code.clone();
            let dest_dir = tr.dest_dir.clone();
            let pct = if tr.total > 0 {
                (tr.transferred as f32 / tr.total as f32).clamp(0.0, 1.0)
            } else if tr.status == ShareStatus::Completed {
                1.0
            } else {
                0.0
            };

            let qr_elem = share_url
                .as_deref()
                .filter(|_| tr.status == ShareStatus::Waiting)
                .and_then(|u| generate_qr_matrix(u).ok())
                .map(|qr| {
                    let cell = (120.0 / qr.width.max(1) as f32).floor().max(2.0);
                    let mut rows = v_flex().p_2().rounded_md().bg(gpui_kit::white());
                    for r in 0..qr.width {
                        let mut row = h_flex();
                        for c in 0..qr.width {
                            let dark = qr.modules[r * qr.width + c];
                            row = row.child(div().w(px(cell)).h(px(cell)).bg(if dark {
                                rgb(0x111113)
                            } else {
                                rgb(0xffffff)
                            }));
                        }
                        rows = rows.child(row);
                    }
                    rows
                });

            transfer_list = transfer_list.child(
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
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        div()
                                            .px_2()
                                            .py_0p5()
                                            .rounded_sm()
                                            .bg(palette.surface_2)
                                            .text_xs()
                                            .font_semibold()
                                            .text_color(palette.primary)
                                            .child(match tr.direction {
                                                ShareDirection::Send => "SEND",
                                                ShareDirection::Receive => "RECEIVE",
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_medium()
                                            .text_color(palette.text_1)
                                            .child(
                                                tr.files
                                                    .first()
                                                    .map(|f| f.name.clone())
                                                    .unwrap_or_else(|| tr.id.clone()),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(palette.text_2)
                                            .child(format!("{:?} • {}", tr.status, tr.path)),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .gap_1()
                                    .when_some(dest_dir, |row, d| {
                                        row.child(
                                            Button::new(SharedString::from(format!(
                                                "sh-open-{}",
                                                tr.id
                                            )))
                                            .ghost()
                                            .xsmall()
                                            .icon(IconName::FolderOpen)
                                            .on_click(move |_, _, _| {
                                                let _ = os_services::open_path(
                                                    std::path::Path::new(&d),
                                                );
                                            }),
                                        )
                                    })
                                    .child(
                                        Button::new(SharedString::from(format!(
                                            "sh-cancel-{}",
                                            tr.id
                                        )))
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::X)
                                        .on_click(
                                            cx.listener(move |this, _, window, cx| {
                                                let id = id_cancel.clone();
                                                let rx =
                                                    run_on_core(&this.core, |core| async move {
                                                        core.share_cancel(&id).await;
                                                    });
                                                cx.spawn_in(window, async move |this, cx| {
                                                    let _ = rx.await;
                                                    let _ = this.update(cx, |v, cx| {
                                                        v.refresh_transfers(cx)
                                                    });
                                                })
                                                .detach();
                                            }),
                                        ),
                                    )
                                    .child(
                                        Button::new(SharedString::from(format!("sh-rm-{}", tr.id)))
                                            .ghost()
                                            .xsmall()
                                            .icon(IconName::Trash)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.core.share_remove(&id_rm);
                                                this.refresh_transfers(cx);
                                            })),
                                    ),
                            ),
                    )
                    .when_some(code_opt, |card, code| {
                        let copy_url = share_url.clone().unwrap_or_else(|| code.clone());
                        card.child(
                            h_flex()
                                .gap_4()
                                .items_center()
                                .when_some(qr_elem, |row, qr| row.child(qr))
                                .child(
                                    v_flex()
                                        .gap_1p5()
                                        .child(
                                            div()
                                                .text_xl()
                                                .font_bold()
                                                .text_color(palette.primary)
                                                .child(code),
                                        )
                                        .child(
                                            Button::new(SharedString::from(format!(
                                                "copy-{}",
                                                tr.id
                                            )))
                                            .small()
                                            .icon(IconName::Copy)
                                            .label("Copy Link")
                                            .on_click(move |_, _, _| {
                                                let _ = os_services::copy_to_clipboard(&copy_url);
                                            }),
                                        ),
                                ),
                        )
                    })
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
                            .text_xs()
                            .text_color(palette.text_2)
                            .child(format!(
                                "{} / {}",
                                bytes_to_size(tr.transferred),
                                bytes_to_size(tr.total)
                            ))
                            .child(format!("{}/s", bytes_to_size(tr.speed_bps as u64))),
                    ),
            );
        }

        v_flex()
            .id("share-view")
            .flex_1()
            .h_full()
            .overflow_y_scroll()
            .p_5()
            .gap_4()
            .bg(palette.bg)
            .child(
                div()
                    .text_lg()
                    .font_semibold()
                    .text_color(palette.text_1)
                    .child(t.t("share.title")),
            )
            .child(
                h_flex()
                    .gap_4()
                    .child(
                        v_flex()
                            .flex_1()
                            .p_4()
                            .rounded_lg()
                            .bg(palette.surface_1)
                            .border_1()
                            .border_color(palette.border)
                            .gap_3()
                            .child(
                                div()
                                    .text_sm()
                                    .font_semibold()
                                    .text_color(palette.text_1)
                                    .child(t.t("share.send")),
                            )
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(
                                        Button::new("share-send-files")
                                            .primary()
                                            .loading(self.busy)
                                            .icon(IconName::FileUp)
                                            .label("Send Files")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.send_files(false, window, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("share-send-folder")
                                            .loading(self.busy)
                                            .icon(IconName::FolderUp)
                                            .label("Send Folder")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.send_files(true, window, cx);
                                            })),
                                    ),
                            ),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .p_4()
                            .rounded_lg()
                            .bg(palette.surface_1)
                            .border_1()
                            .border_color(palette.border)
                            .gap_3()
                            .child(
                                div()
                                    .text_sm()
                                    .font_semibold()
                                    .text_color(palette.text_1)
                                    .child(t.t("share.receive")),
                            )
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(div().flex_1().child(Input::new(&self.receive_input)))
                                    .child(
                                        Button::new("share-lookup-btn")
                                            .primary()
                                            .loading(self.busy)
                                            .label("Resolve")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.lookup_receive(window, cx);
                                            })),
                                    ),
                            ),
                    ),
            )
            .when_some(self.resolved.clone(), |col, session| {
                let total: u64 = session.files.iter().map(|f| f.size).sum();
                col.child(
                    h_flex()
                        .p_3()
                        .rounded_lg()
                        .bg(palette.surface_2)
                        .border_1()
                        .border_color(palette.primary)
                        .justify_between()
                        .items_center()
                        .child(
                            v_flex().gap_0p5().child(
                                div()
                                    .text_sm()
                                    .font_semibold()
                                    .text_color(palette.text_1)
                                    .child(format!(
                                        "Code {} • {} file(s) • {}",
                                        session.device_code,
                                        session.files.len(),
                                        bytes_to_size(total)
                                    )),
                            ),
                        )
                        .child(
                            Button::new("share-accept-btn")
                                .primary()
                                .small()
                                .label("Save Files...")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.accept_resolved(window, cx);
                                })),
                        ),
                )
            })
            .when_some(self.status_msg.clone(), |col, msg| {
                col.child(div().text_xs().text_color(palette.danger).child(msg))
            })
            .child(transfer_list)
            .test_support()
    }
}
