use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Enter as InputEnter, InputState};
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    canvas, div, fill, point, px, rgb, size, App, AppContext as _, Bounds, Context, Div, Entity,
    Hsla, InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
};
use risuko_core::i18n::I18n;
use risuko_core::share_service::{
    generate_qr_matrix, QrMatrix, ResolvedShareSession, ShareDirection, ShareStatus, ShareTransfer,
};
use risuko_core::utils::format::bytes_to_size;
use risuko_core::RisukoCore;

use crate::shell::os_services;

use super::motion::{mo_enter, EnterPreset};
use super::theme::RisukoPalette;
use super::toast;
use super::widgets::{
    card_box, page_header, pill_badge, progress_bar, segmented_tabs, BtnSize, IconBtn, SegTabItem,
    UiBtn,
};
use super::{control_input, prompt_directory, prompt_files, BoxUiAction};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShareTab {
    Send,
    Receive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShareBusy {
    Idle,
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
    cancelling_ids: BTreeSet<String>,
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
            busy: ShareBusy::Idle,
            cancelling_ids: BTreeSet::new(),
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
        self.receive_input
            .update(cx, |s, cx| s.set_value(val, window, cx));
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
            let res = rx.await;
            let _ = this.update_in(cx, |view, window, cx| match res {
                Ok(Ok(Some(paths))) => {
                    for p in paths {
                        if !view.staged_paths.contains(&p) {
                            view.staged_paths.push(p);
                        }
                    }
                    cx.notify();
                }
                Ok(Ok(None)) => {}
                Ok(Err(e)) => toast::error(e.to_string(), window, cx),
                Err(_) => {}
            });
        })
        .detach();
    }

    fn start_send_staged(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.staged_paths.is_empty() || self.busy != ShareBusy::Idle {
            return;
        }
        let paths = self.staged_paths.clone();
        self.busy = ShareBusy::Sending;
        cx.notify();
        toast::spawn_core_result(
            &self.core,
            move |core| async move { core.share_start_send(paths).await },
            window,
            cx,
            |view, res, window, cx| {
                view.busy = ShareBusy::Idle;
                let t = view.core.i18n();
                match res {
                    Ok(_) => {
                        view.staged_paths.clear();
                        view.transfers = view.core.share_list();
                        toast::success(t.t("share.waiting-hint"), window, cx);
                    }
                    Err(e) => toast::error(e, window, cx),
                }
                cx.notify();
            },
        );
    }

    fn lookup_receive(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy != ShareBusy::Idle {
            return;
        }
        let raw = self.receive_input.read(cx).value().to_string();
        if raw.trim().is_empty() {
            let t = self.core.i18n();
            toast::warning(t.t("share.code-placeholder"), window, cx);
            return;
        }
        self.busy = ShareBusy::LookingUp;
        self.resolved = None;
        cx.notify();
        toast::spawn_core_result(
            &self.core,
            move |core| async move { core.share_lookup_code(&raw).await },
            window,
            cx,
            |view, res, window, cx| {
                view.busy = ShareBusy::Idle;
                match res {
                    Ok(session) => view.resolved = Some(session),
                    Err(e) => toast::error(e, window, cx),
                }
                cx.notify();
            },
        );
    }

    fn accept_resolved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy != ShareBusy::Idle {
            return;
        }
        let Some(session) = self.resolved.clone() else {
            return;
        };
        self.busy = ShareBusy::Receiving;
        cx.notify();
        let paths_rx = prompt_directory(cx);
        cx.spawn_in(window, async move |this, cx| {
            let pick = paths_rx.await;
            let _ = this.update_in(cx, |view, window, cx| {
                let chosen = match pick {
                    Ok(Ok(Some(mut paths))) => paths.pop(),
                    Ok(Ok(None)) | Err(_) => None,
                    Ok(Err(e)) => {
                        toast::error(e.to_string(), window, cx);
                        None
                    }
                };
                let Some(chosen) = chosen else {
                    view.busy = ShareBusy::Idle;
                    cx.notify();
                    return;
                };
                toast::spawn_core_result(
                    &view.core,
                    move |c| async move { c.share_start_receive(session, chosen).await },
                    window,
                    cx,
                    |view, res, window, cx| {
                        view.busy = ShareBusy::Idle;
                        let t = view.core.i18n();
                        match res {
                            Ok(_) => {
                                view.resolved = None;
                                view.receive_input
                                    .update(cx, |s, cx| s.set_value("", window, cx));
                                view.transfers = view.core.share_list();
                                toast::success(t.t("share.status-connecting"), window, cx);
                            }
                            Err(e) => toast::error(e, window, cx),
                        }
                        cx.notify();
                    },
                );
            });
        })
        .detach();
    }

    fn cancel_transfer(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if !self.cancelling_ids.insert(id.clone()) {
            return;
        }
        cx.notify();
        let id_core = id.clone();
        toast::spawn_core_result(
            &self.core,
            move |c| async move { c.share_cancel(&id_core).await },
            window,
            cx,
            move |view, res, window, cx| {
                view.cancelling_ids.remove(&id);
                let t = view.core.i18n();
                match res {
                    Ok(()) => toast::info(t.t("share.cancelled-hint"), window, cx),
                    Err(e) => toast::warning(e, window, cx),
                }
                view.refresh_transfers(cx);
            },
        );
    }

    fn remove_transfer(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.core.share_remove(id);
        let t = self.core.i18n();
        toast::info(t.t("share.dismiss"), window, cx);
        self.refresh_transfers(cx);
    }

    fn qr_for_url(&mut self, url: &str) -> Option<Arc<QrMatrix>> {
        if url.is_empty() {
            return None;
        }
        if self
            .cached_qr
            .as_ref()
            .is_none_or(|(cached, _)| cached != url)
        {
            self.cached_qr = generate_qr_matrix(url)
                .ok()
                .map(|qr| (url.to_string(), Arc::new(qr)));
        }
        self.cached_qr.as_ref().map(|(_, qr)| qr.clone())
    }

    fn render_login_gate(&self, t: &I18n, palette: RisukoPalette, cx: &mut Context<Self>) -> Div {
        card_box(palette)
            .p(px(32.))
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
                UiBtn::new("share-login-btn", t.t("sync.login"))
                    .primary()
                    .size(BtnSize::Md)
                    .on_click(cx.listener(|this, _, window, cx| {
                        (this.on_open_login)(window, cx);
                    }))
                    .render(palette, cx),
            )
    }

    fn render_active_send_info(
        &self,
        tr: &ShareTransfer,
        code: String,
        url: String,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let code_cp = code.clone();
        let url_cp = url.clone();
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
                        UiBtn::new("share-copy-code", t.t("share.copy-code"))
                            .icon(IconName::Copy)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let t = this.core.i18n();
                                toast::copy_text(
                                    &this.core,
                                    code_cp.clone(),
                                    t.t("share.copied"),
                                    window,
                                    cx,
                                );
                            }))
                            .render(palette, cx),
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
                            UiBtn::new("share-copy-url", t.t("share.copy-url"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let t = this.core.i18n();
                                    toast::copy_text(
                                        &this.core,
                                        url_cp.clone(),
                                        t.t("share.copied"),
                                        window,
                                        cx,
                                    );
                                }))
                                .render(palette, cx),
                        ),
                )
            })
            .child(h_flex().gap(px(8.)).items_center().child(pill_badge(
                t.t(status_key(tr.status)),
                palette.primary,
                palette.primary_soft,
            )))
    }

    fn render_active_send(
        &mut self,
        tr: &ShareTransfer,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let code = tr.device_code.clone().unwrap_or_default();
        let url = tr.url.clone().unwrap_or_default();
        let id_cancel = tr.id.clone();
        let cancelling = self.cancelling_ids.contains(&tr.id);
        let pct = transfer_pct(tr);
        let badge = path_badge(&tr.path, t, palette);
        let qr_box = self.qr_for_url(&url).map(|qr| render_qr_box(qr, palette));
        let info_col = self.render_active_send_info(tr, code, url, t, palette, cx);

        card_box(palette)
            .p(px(20.))
            .gap(px(14.))
            .child(
                h_flex()
                    .gap(px(20.))
                    .items_center()
                    .when_some(qr_box, |row, qr| row.child(qr))
                    .child(info_col),
            )
            .child(progress_bar(pct, palette.primary, 5.0, palette))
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
                                row.child(pill_badge(label, tint, tint.opacity(0.14)))
                            })
                            .child(div().text_size(px(11.5)).text_color(palette.text_2).child(
                                format!(
                                    "{:.0}% · {} / {} · {}/s",
                                    pct * 100.0,
                                    bytes_to_size(tr.transferred),
                                    bytes_to_size(tr.total),
                                    bytes_to_size(tr.speed_bps as u64)
                                ),
                            )),
                    )
                    .child(
                        UiBtn::new("share-cancel-active", t.t("share.cancel"))
                            .danger()
                            .loading(cancelling)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.cancel_transfer(id_cancel.clone(), window, cx);
                            }))
                            .render(palette, cx),
                    ),
            )
    }

    fn render_send_picker(&self, t: &I18n, palette: RisukoPalette, cx: &mut Context<Self>) -> Div {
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
                        IconBtn::new(SharedString::from(format!("staged-rm-{idx}")), IconName::X)
                            .size_px(22., 13.)
                            .danger()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if idx < this.staged_paths.len() {
                                    this.staged_paths.remove(idx);
                                    cx.notify();
                                }
                            }))
                            .render(palette),
                    ),
            );
        }

        card_box(palette)
            .p(px(20.))
            .gap(px(12.))
            .child(section_heading(
                t.t("share.send-title"),
                t.t("share.send-description"),
                palette,
            ))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        UiBtn::new("share-send-files", t.t("share.add-files"))
                            .size(BtnSize::Md)
                            .icon(IconName::FileUp)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.pick_to_stage(false, window, cx);
                            }))
                            .render(palette, cx),
                    )
                    .child(
                        UiBtn::new("share-send-folder", t.t("share.add-folder"))
                            .size(BtnSize::Md)
                            .icon(IconName::FolderUp)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.pick_to_stage(true, window, cx);
                            }))
                            .render(palette, cx),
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
                let lbl = if sending {
                    t.t("share.preparing")
                } else {
                    t.t("share.generate-code")
                };
                col.child(staged_list).child(
                    UiBtn::new("share-generate-code", lbl)
                        .primary()
                        .size(BtnSize::Md)
                        .loading(sending)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.start_send_staged(window, cx);
                        }))
                        .render(palette, cx),
                )
            })
    }

    fn render_receive_panel(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let looking_up = self.busy == ShareBusy::LookingUp;
        let resolved_card = self
            .resolved
            .as_ref()
            .map(|session| self.render_resolved_card(session, t, palette, cx));

        card_box(palette)
            .p(px(20.))
            .gap(px(12.))
            .child(section_heading(
                t.t("share.receive-title"),
                t.t("share.receive-description"),
                palette,
            ))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .on_action(cx.listener(|this, ev: &InputEnter, window, cx| {
                                if !ev.secondary
                                    && !ev.shift
                                    && !this.receive_input.read(cx).is_composing()
                                {
                                    cx.stop_propagation();
                                    this.lookup_receive(window, cx);
                                }
                            }))
                            .child(control_input(&self.receive_input, palette)),
                    )
                    .child(
                        UiBtn::new("share-lookup-btn", t.t("share.look-up"))
                            .primary()
                            .size(BtnSize::Md)
                            .loading(looking_up)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.lookup_receive(window, cx);
                            }))
                            .render(palette, cx),
                    ),
            )
            .when_some(resolved_card, |col, card| col.child(card))
    }

    fn render_resolved_card(
        &self,
        session: &ResolvedShareSession,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let receiving = self.busy == ShareBusy::Receiving;
        let total: u64 = session.files.iter().map(|f| f.size).sum();
        let mut preview = v_flex().gap(px(3.));
        for f in session.files.iter().take(5) {
            preview = preview.child(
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
        mo_enter(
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
                                        &[("count", &session.files.len().to_string())],
                                    ),
                                    bytes_to_size(total)
                                )),
                        )
                        .child(
                            UiBtn::new("share-accept-btn", t.t("share.choose-folder-receive"))
                                .primary()
                                .size(BtnSize::Md)
                                .loading(receiving)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.accept_resolved(window, cx);
                                }))
                                .render(palette, cx),
                        ),
                )
                .when(!session.files.is_empty(), |box_el| box_el.child(preview)),
            "share-resolved-card",
            EnterPreset::TabEnter,
            cx,
        )
    }

    fn render_transfer_card(
        &self,
        tr: &ShareTransfer,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let id_action = tr.id.clone();
        let active = is_active_status(tr.status);
        let cancelling = active && self.cancelling_ids.contains(&tr.id);
        let pct = transfer_pct(tr);
        let badge = path_badge(&tr.path, t, palette);
        let dest_dir = tr.dest_dir.clone();
        let err_msg = tr.error.clone().filter(|e| !e.trim().is_empty());
        let title = transfer_title(tr, t);
        let show_progress =
            active || matches!(tr.status, ShareStatus::Completed | ShareStatus::Terminated);
        let bar_col = if tr.status == ShareStatus::Completed {
            palette.success
        } else {
            palette.primary
        };
        let dir_label = match tr.direction {
            ShareDirection::Send => t.t("share.send"),
            ShareDirection::Receive => t.t("share.receive"),
        };

        card_box(palette)
            .p(px(12.))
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
                            .child(pill_badge(dir_label, palette.text_2, palette.surface_2))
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
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_medium()
                                    .text_color(transfer_status_color(tr.status, palette))
                                    .child(t.t(status_key(tr.status))),
                            )
                            .when_some(dest_dir, |row, dir| {
                                row.child(
                                    IconBtn::new(
                                        SharedString::from(format!("sh-dir-{}", tr.id)),
                                        IconName::FolderOpen,
                                    )
                                    .size_px(24., 13.)
                                    .on_click(move |_, window, cx| {
                                        if let Err(e) = os_services::open_path(Path::new(&dir)) {
                                            toast::error(e, window, cx);
                                        }
                                    })
                                    .render(palette),
                                )
                            })
                            .child(
                                IconBtn::new(
                                    SharedString::from(format!("sh-rm-{}", tr.id)),
                                    if active { IconName::X } else { IconName::Trash },
                                )
                                .size_px(24., 13.)
                                .danger()
                                .disabled(cancelling)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if active {
                                        this.cancel_transfer(id_action.clone(), window, cx);
                                    } else {
                                        this.remove_transfer(&id_action, window, cx);
                                    }
                                }))
                                .render(palette),
                            ),
                    ),
            )
            .when(show_progress && tr.total > 0, |card| {
                card.child(render_transfer_progress(tr, pct, bar_col, badge, palette))
            })
            .when_some(err_msg, |card, msg| {
                card.child(
                    div()
                        .text_size(px(11.5))
                        .text_color(palette.danger)
                        .child(msg),
                )
            })
    }
}

fn render_transfer_progress(
    tr: &ShareTransfer,
    pct: f32,
    bar_col: Hsla,
    badge: Option<(String, Hsla)>,
    palette: RisukoPalette,
) -> Div {
    v_flex()
        .gap(px(6.))
        .child(progress_bar(pct, bar_col, 4.0, palette))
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
                            row.child(pill_badge(label, tint, tint.opacity(0.14)))
                        })
                        .child(div().text_size(px(11.5)).text_color(palette.text_2).child(
                            format!(
                                "{:.0}% · {} / {}",
                                pct * 100.0,
                                bytes_to_size(tr.transferred),
                                bytes_to_size(tr.total),
                            ),
                        )),
                )
                .when(
                    tr.speed_bps > 0.0 && tr.status == ShareStatus::Transferring,
                    |row| {
                        row.child(
                            div()
                                .text_size(px(11.5))
                                .font_medium()
                                .text_color(palette.primary)
                                .child(format!("{}/s", bytes_to_size(tr.speed_bps as u64))),
                        )
                    },
                ),
        )
}

impl Render for ShareView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();
        let rtl = t.is_rtl();
        let auth = self.core.auth_snapshot();
        let header = page_header(
            "share-page-title",
            t.t("share.title"),
            None,
            None,
            window.viewport_size().width,
            palette,
        );

        let mut center = v_flex()
            .w_full()
            .max_w(px(760.))
            .mx_auto()
            .px(px(28.))
            .py(px(24.))
            .gap(px(18.));

        if !auth.is_logged_in {
            center = center.child(self.render_login_gate(&t, palette, cx));
        } else {
            let active_idx = usize::from(self.tab == ShareTab::Receive);
            let tabs = div().w(px(220.)).child(segmented_tabs(
                "share-tab-pill",
                active_idx,
                vec![
                    SegTabItem::new(
                        "share-tab-send",
                        t.t("share.send"),
                        cx.listener(|this, _, _, cx| {
                            this.tab = ShareTab::Send;
                            cx.notify();
                        }),
                    ),
                    SegTabItem::new(
                        "share-tab-receive",
                        t.t("share.receive"),
                        cx.listener(|this, _, _, cx| {
                            this.tab = ShareTab::Receive;
                            cx.notify();
                        }),
                    ),
                ],
                rtl,
                palette,
                window,
                cx,
            ));

            let active_send = self
                .transfers
                .iter()
                .find(|tr| tr.direction == ShareDirection::Send && is_active_status(tr.status))
                .cloned();
            let active_send_id = active_send.as_ref().map(|tr| tr.id.clone());

            let tab_body = match self.tab {
                ShareTab::Send => match active_send.as_ref() {
                    Some(tr) => self.render_active_send(tr, &t, palette, cx),
                    None => self.render_send_picker(&t, palette, cx),
                },
                ShareTab::Receive => self.render_receive_panel(&t, palette, cx),
            };

            center = center.child(tabs).child(mo_enter(
                tab_body,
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
                    tr_col = tr_col.child(self.render_transfer_card(tr, &t, palette, cx));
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

fn section_heading(title: String, desc: String, palette: RisukoPalette) -> Div {
    v_flex()
        .gap(px(2.))
        .child(
            div()
                .text_size(px(14.))
                .font_semibold()
                .text_color(palette.text_1)
                .child(title),
        )
        .child(
            div()
                .text_size(px(12.))
                .text_color(palette.text_3)
                .child(desc),
        )
}

fn render_qr_box(qr: Arc<QrMatrix>, palette: RisukoPalette) -> Div {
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
                        let dark: Hsla = rgb(0x111111).into();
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
                                            bounds.origin.x + px(start as f32 * cell),
                                            bounds.origin.y + px(r as f32 * cell),
                                        ),
                                        size(px((c - start) as f32 * cell), px(cell)),
                                    ),
                                    dark,
                                ));
                            }
                        }
                    },
                )
                .size_full(),
            ),
        )
}

fn transfer_pct(tr: &ShareTransfer) -> f32 {
    if tr.total > 0 {
        (tr.transferred as f32 / tr.total as f32).clamp(0.0, 1.0)
    } else if tr.status == ShareStatus::Completed {
        1.0
    } else {
        0.0
    }
}

fn transfer_title(tr: &ShareTransfer, t: &I18n) -> String {
    tr.files
        .first()
        .map(|f| {
            if tr.files.len() > 1 {
                format!("{} (+{})", f.name, tr.files.len() - 1)
            } else {
                f.name.clone()
            }
        })
        .unwrap_or_else(|| t.t("share.untitled"))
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

fn transfer_status_color(status: ShareStatus, palette: RisukoPalette) -> Hsla {
    match status {
        ShareStatus::Error => palette.danger,
        ShareStatus::Completed => palette.success,
        ShareStatus::Transferring | ShareStatus::Connecting => palette.primary,
        ShareStatus::Preparing
        | ShareStatus::Waiting
        | ShareStatus::Terminated
        | ShareStatus::Cancelled => palette.text_3,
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
