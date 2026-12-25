use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::input::{Enter as InputEnter, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tooltip::Tooltip;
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
use crate::ui::paragraph::paragraph;
use crate::ui::spacing::{gap, inset, page_inset};

use super::motion::{mo_enter, rtl_icon, spinning_icon, EnterPreset};
use super::theme::{mono_font_family, sp, tabular_nums, RisukoPalette};
use super::toast;
use super::widgets::{
    card_box, page_header, progress_bar, segmented_tabs, status_banner, BtnSize, IconBtn,
    SegTabItem, UiBtn,
};
use super::{control_input, prompt_directory, prompt_files, BoxUiAction};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShareTab {
    Send,
    Receive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SlideDir {
    Forward,
    Back,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShareBusy {
    Idle,
    Sending,
    LookingUp,
    Receiving,
}

struct StagedItem {
    path: PathBuf,
    is_dir: bool,
}

pub struct ShareView {
    core: Arc<RisukoCore>,
    tab: ShareTab,
    slide_dir: SlideDir,
    staged: Vec<StagedItem>,
    receive_input: Entity<InputState>,
    transfers: Vec<ShareTransfer>,
    resolved: Option<ResolvedShareSession>,
    receive_error: Option<String>,
    pending_share_id: Option<String>,
    cached_qr: Option<(String, Arc<QrMatrix>)>,
    busy: ShareBusy,
    receive_seq: u64,
    cancelling_ids: BTreeSet<String>,
    on_open_login: BoxUiAction,
}

fn extract_share_id_from_deep_link(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    let idx = lower.find("risuko://share/")?;
    let rest = &trimmed[idx + "risuko://share/".len()..];
    let seg = rest.split(['/', '?', '#']).next().unwrap_or("").trim();
    if seg.is_empty() {
        None
    } else {
        Some(seg.to_string())
    }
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
            slide_dir: SlideDir::Forward,
            staged: Vec::new(),
            receive_input,
            transfers,
            resolved: None,
            receive_error: None,
            pending_share_id: None,
            cached_qr: None,
            busy: ShareBusy::Idle,
            receive_seq: 0,
            cancelling_ids: BTreeSet::new(),
            on_open_login: Box::new(on_open_login),
        }
    }

    pub fn refresh_transfers(&mut self, cx: &mut Context<Self>) {
        self.transfers = self.core.share_list();
        cx.notify();
    }

    pub fn open_from_deep_link(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab != ShareTab::Receive {
            self.slide_dir = SlideDir::Forward;
            self.tab = ShareTab::Receive;
        }
        self.receive_error = None;
        let Some(share_id) = extract_share_id_from_deep_link(url) else {
            cx.notify();
            return;
        };
        if self.core.auth_snapshot().is_logged_in {
            self.pending_share_id = None;
            self.resolve_share_id(share_id, window, cx);
        } else {
            self.pending_share_id = Some(share_id);
            (self.on_open_login)(window, cx);
            cx.notify();
        }
    }

    pub fn resume_after_login(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.core.auth_snapshot().is_logged_in {
            return;
        }
        if let Some(share_id) = self.pending_share_id.take() {
            self.tab = ShareTab::Receive;
            self.resolve_share_id(share_id, window, cx);
        }
    }

    fn resolve_share_id(&mut self, share_id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy != ShareBusy::Idle {
            return;
        }
        self.busy = ShareBusy::LookingUp;
        self.resolved = None;
        self.receive_error = None;
        cx.notify();
        toast::spawn_core_result(
            &self.core,
            move |core| async move { core.share_resolve_id(&share_id).await },
            window,
            cx,
            |view, res, window, cx| {
                view.busy = ShareBusy::Idle;
                match res {
                    Ok(session) => {
                        view.receive_error = None;
                        view.resolved = Some(session);
                    }
                    Err(e) => {
                        view.receive_error = Some(e.clone());
                        toast::error(e, window, cx);
                    }
                }
                cx.notify();
            },
        );
    }

    fn pick_to_stage(&mut self, is_dir: bool, window: &mut Window, cx: &mut Context<Self>) {
        let rx = if is_dir {
            prompt_directory(cx)
        } else {
            prompt_files(true, cx)
        };
        cx.spawn_in(window, async move |this, cx| {
            let res = rx.await;
            let _ = this.update_in(cx, |view, window, cx| match res {
                Ok(Ok(Some(paths))) => {
                    for p in paths {
                        if !view.staged.iter().any(|item| item.path == p) {
                            view.staged.push(StagedItem { path: p, is_dir });
                        }
                    }
                    cx.notify();
                }
                Ok(Ok(None)) | Err(_) => {}
                Ok(Err(e)) => toast::error(e.to_string(), window, cx),
            });
        })
        .detach();
    }

    fn start_send_staged(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.staged.is_empty() || self.busy != ShareBusy::Idle {
            return;
        }
        let paths: Vec<PathBuf> = self.staged.iter().map(|s| s.path.clone()).collect();
        self.busy = ShareBusy::Sending;
        cx.notify();
        toast::spawn_core_result(
            &self.core,
            move |core| async move { core.share_start_send(paths).await },
            window,
            cx,
            |view, res, window, cx| {
                view.busy = ShareBusy::Idle;
                match res {
                    Ok(sent) => {
                        if sent.status != ShareStatus::Cancelled {
                            view.staged.clear();
                        }
                        view.transfers = view.core.share_list();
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
            return;
        }
        self.busy = ShareBusy::LookingUp;
        self.resolved = None;
        self.receive_error = None;
        cx.notify();
        toast::spawn_core_result(
            &self.core,
            move |core| async move { core.share_lookup_code(&raw).await },
            window,
            cx,
            |view, res, window, cx| {
                view.busy = ShareBusy::Idle;
                match res {
                    Ok(session) => {
                        view.receive_error = None;
                        view.resolved = Some(session);
                    }
                    Err(e) => {
                        view.receive_error = Some(e.clone());
                        toast::error(e, window, cx);
                    }
                }
                cx.notify();
            },
        );
    }

    fn clear_pending(&mut self, cx: &mut Context<Self>) {
        self.receive_seq = self.receive_seq.wrapping_add(1);
        self.busy = ShareBusy::Idle;
        if let Some(session) = self.resolved.take() {
            self.core.share_cancel_pending_receive(&session.share_id);
        }
        self.receive_error = None;
        cx.notify();
    }

    fn accept_resolved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy != ShareBusy::Idle {
            return;
        }
        let Some(session) = self.resolved.clone() else {
            return;
        };
        self.busy = ShareBusy::Receiving;
        self.receive_error = None;
        self.receive_seq = self.receive_seq.wrapping_add(1);
        let seq = self.receive_seq;
        cx.notify();
        let paths_rx = prompt_directory(cx);
        cx.spawn_in(window, async move |this, cx| {
            let pick = paths_rx.await;
            let _ = this.update_in(cx, |view, window, cx| {
                if view.receive_seq != seq {
                    return;
                }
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
                    move |view, res, window, cx| {
                        if view.receive_seq != seq {
                            return;
                        }
                        view.busy = ShareBusy::Idle;
                        match res {
                            Ok(_) => {
                                view.resolved = None;
                                view.receive_error = None;
                                view.receive_input
                                    .update(cx, |s, cx| s.set_value("", window, cx));
                                view.transfers = view.core.share_list();
                            }
                            Err(e) => {
                                view.receive_error = Some(e.clone());
                                toast::error(e, window, cx);
                            }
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
                if let Err(e) = res {
                    toast::warning(e, window, cx);
                }
                view.refresh_transfers(cx);
            },
        );
    }

    fn remove_transfer(&mut self, id: &str, cx: &mut Context<Self>) {
        self.core.share_remove(id);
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
            .p(inset::EMPTY)
            .items_center()
            .gap(gap::GROUP)
            .child(
                h_flex()
                    .size(px(48.))
                    .rounded_full()
                    .bg(palette.primary_soft)
                    .items_center()
                    .justify_center()
                    .child(
                        rtl_icon(IconName::LogIn, t.is_rtl())
                            .size(px(24.))
                            .text_color(palette.primary),
                    ),
            )
            .child(
                div()
                    .text_size(sp(15.))
                    .font_semibold()
                    .text_color(palette.text_1)
                    .child(t.t("share.login-required-title")),
            )
            .child(
                div()
                    .text_size(sp(12.5))
                    .text_color(palette.text_2)
                    .text_center()
                    .child(paragraph(t.t("share.login-required-description"))),
            )
            .child(
                UiBtn::new("share-login-btn", t.t("sync.login"))
                    .primary()
                    .size(BtnSize::Md)
                    .icon(IconName::LogIn)
                    .test_support()
                    .on_click(cx.listener(|this, _, window, cx| {
                        (this.on_open_login)(window, cx);
                    }))
                    .render(palette, cx),
            )
    }

    fn render_active_send_credentials(
        &self,
        code: String,
        url: String,
        qr_box: Option<Div>,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let code_cp = code.clone();
        let url_cp = url.clone();
        let mono = mono_font_family();
        v_flex()
            .gap(gap::GROUP)
            .when_some(qr_box, |col, qr| {
                col.child(
                    v_flex().items_center().gap(gap::PEER).child(qr).child(
                        div()
                            .text_size(sp(11.5))
                            .text_color(palette.text_3)
                            .child(paragraph(t.t("share.qr-hint"))),
                    ),
                )
            })
            .child(
                v_flex()
                    .gap(gap::BOUND)
                    .child(
                        div()
                            .text_size(sp(11.5))
                            .font_medium()
                            .text_color(palette.text_3)
                            .child(t.t("share.device-code")),
                    )
                    .child(
                        h_flex()
                            .flex_row_dir(cx)
                            .items_center()
                            .gap(gap::PEER)
                            .child(
                                div()
                                    .font_family(mono)
                                    .text_size(sp(26.))
                                    .font_bold()
                                    .text_color(palette.primary)
                                    .child(code),
                            )
                            .child(
                                IconBtn::new("share-copy-code", IconName::Copy)
                                    .tooltip(t.t("share.copy-code"))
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
                                    .render(palette),
                            ),
                    ),
            )
            .when(!url.is_empty(), |col| {
                col.child(
                    v_flex()
                        .gap(gap::BOUND)
                        .child(
                            div()
                                .text_size(sp(11.5))
                                .font_medium()
                                .text_color(palette.text_3)
                                .child(t.t("share.magic-url")),
                        )
                        .child(
                            h_flex()
                                .flex_row_dir(cx)
                                .gap(gap::PEER)
                                .items_center()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .px(inset::WELL)
                                        .py(inset::CONTROL)
                                        .rounded(px(6.))
                                        .bg(palette.bg)
                                        .border_1()
                                        .border_color(palette.border)
                                        .font_family(mono)
                                        .text_size(sp(11.5))
                                        .text_color(palette.text_2)
                                        .truncate()
                                        .child(url),
                                )
                                .child(
                                    IconBtn::new("share-copy-url", IconName::Copy)
                                        .tooltip(t.t("share.copy-url"))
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
                                        .render(palette),
                                ),
                        ),
                )
            })
    }

    fn render_active_send(
        &mut self,
        tr: &ShareTransfer,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let code = tr.device_code.clone().unwrap_or_default();
        let has_code = !code.is_empty();
        let url = tr.url.clone().unwrap_or_default();
        let id_cancel = tr.id.clone();
        let cancelling = self.cancelling_ids.contains(&tr.id);
        let pct = transfer_pct(tr);
        let show_prog = tr.status == ShareStatus::Transferring && tr.total > 0;
        let qr_box = if has_code {
            self.qr_for_url(&url).map(|qr| render_qr_box(qr, palette))
        } else {
            None
        };
        let status_ic = render_share_status_icon(tr.status, "active-send-spin", palette, cx);
        let hint = share_hint(tr, t);
        let badge = show_path_badge(tr)
            .then(|| render_path_badge(&tr.path, "active-path", t, palette, cx))
            .flatten();

        let mut card = card_box(palette).p(inset::CARD).gap(gap::GROUP).child(
            h_flex()
                .flex_row_dir(cx)
                .items_center()
                .justify_between()
                .gap(gap::GROUP)
                .child(
                    h_flex()
                        .flex_row_dir(cx)
                        .items_center()
                        .gap(gap::GROUP)
                        .min_w_0()
                        .child(status_ic)
                        .child(
                            v_flex()
                                .min_w_0()
                                .gap(gap::BOUND)
                                .child(
                                    div()
                                        .text_size(sp(13.5))
                                        .font_semibold()
                                        .text_color(palette.text_1)
                                        .child(t.t(status_key(tr.status))),
                                )
                                .when(!hint.is_empty(), |col| {
                                    col.child(
                                        div()
                                            .text_size(sp(12.))
                                            .text_color(palette.text_3)
                                            .child(paragraph(hint)),
                                    )
                                }),
                        ),
                )
                .when_some(badge, |row, b| row.child(b)),
        );

        if has_code {
            card =
                card.child(self.render_active_send_credentials(code, url, qr_box, t, palette, cx));
        }

        card.when(show_prog, |col| {
            col.child(progress_bar(pct, palette.primary, 5.0, palette, cx))
                .child(
                    div()
                        .text_size(sp(12.))
                        .font_features(tabular_nums())
                        .text_color(palette.text_2)
                        .child(transfer_progress_text(tr)),
                )
        })
        .child(
            h_flex().flex_row_dir(cx).justify_flex_end().child(
                UiBtn::new("share-cancel-active", t.t("share.cancel"))
                    .loading(cancelling)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.cancel_transfer(id_cancel.clone(), window, cx);
                    }))
                    .render(palette, cx),
            ),
        )
    }

    fn render_staged_list(&self, t: &I18n, palette: RisukoPalette, cx: &mut Context<Self>) -> Div {
        let mut staged_list = v_flex().w_full().gap(gap::PEER);
        for (idx, item) in self.staged.iter().enumerate() {
            let name = item
                .path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file")
                .to_string();
            let ic = if item.is_dir {
                IconName::Folder
            } else {
                IconName::File
            };
            staged_list = staged_list.child(
                h_flex()
                    .flex_row_dir(cx)
                    .px(inset::WELL)
                    .py(inset::CONTROL)
                    .rounded(px(6.))
                    .bg(palette.bg)
                    .border_1()
                    .border_color(palette.border)
                    .justify_between()
                    .items_center()
                    .gap(gap::PEER)
                    .child(
                        h_flex()
                            .flex_row_dir(cx)
                            .items_center()
                            .gap(gap::PEER)
                            .min_w_0()
                            .child(Icon::new(ic).size(px(15.)).text_color(palette.text_3))
                            .child(
                                div()
                                    .text_size(sp(12.5))
                                    .text_color(palette.text_1)
                                    .truncate()
                                    .child(name),
                            ),
                    )
                    .child(
                        IconBtn::new(SharedString::from(format!("staged-rm-{idx}")), IconName::X)
                            .size_px(22., 13.)
                            .danger()
                            .tooltip(t.t("share.remove"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if idx < this.staged.len() {
                                    this.staged.remove(idx);
                                    cx.notify();
                                }
                            }))
                            .render(palette),
                    ),
            );
        }
        staged_list
    }

    fn render_send_picker(&self, t: &I18n, palette: RisukoPalette, cx: &mut Context<Self>) -> Div {
        let sending = self.busy == ShareBusy::Sending;
        let has_staged = !self.staged.is_empty();
        let cta_lbl = if sending {
            t.t("share.preparing")
        } else {
            t.t("share.generate-code")
        };

        card_box(palette)
            .p(inset::CARD)
            .gap(gap::GROUP)
            .child(section_heading(
                IconName::Upload,
                t.t("share.send-title"),
                Some(t.t("share.send-description")),
                palette,
                cx,
            ))
            .child(
                v_flex()
                    .w_full()
                    .p(inset::WELL)
                    .rounded(px(8.))
                    .bg(palette.bg)
                    .border_1()
                    .border_dashed()
                    .border_color(palette.border_strong)
                    .items_center()
                    .gap(gap::GROUP)
                    .when(!has_staged, |box_el| {
                        box_el
                            .child(
                                Icon::new(IconName::FolderPlus)
                                    .size(px(28.))
                                    .text_color(palette.text_3),
                            )
                            .child(
                                div()
                                    .text_size(sp(12.5))
                                    .text_color(palette.text_3)
                                    .text_center()
                                    .child(paragraph(t.t("share.empty-hint"))),
                            )
                    })
                    .when(has_staged, |box_el| {
                        box_el.child(self.render_staged_list(t, palette, cx))
                    })
                    .child(
                        h_flex()
                            .flex_row_dir(cx)
                            .items_center()
                            .gap(gap::PEER)
                            .child(
                                UiBtn::new("share-send-files", t.t("share.add-files"))
                                    .icon(IconName::FilePlus)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.pick_to_stage(false, window, cx);
                                    }))
                                    .render(palette, cx),
                            )
                            .child(
                                UiBtn::new("share-send-folder", t.t("share.add-folder"))
                                    .icon(IconName::FolderPlus)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.pick_to_stage(true, window, cx);
                                    }))
                                    .render(palette, cx),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .items_center()
                    .justify_flex_end()
                    .gap(gap::GROUP)
                    .when(has_staged, |row| {
                        row.child(div().text_size(sp(12.)).text_color(palette.text_3).child(
                            t.t_args(
                                "share.selected-count",
                                &[("count", &self.staged.len().to_string())],
                            ),
                        ))
                    })
                    .child(
                        UiBtn::new("share-generate-code", cta_lbl)
                            .primary()
                            .size(BtnSize::Md)
                            .icon(IconName::Share2)
                            .loading(sending)
                            .disabled(!has_staged)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.start_send_staged(window, cx);
                            }))
                            .render(palette, cx),
                    ),
            )
    }

    fn render_receive_panel(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let looking_up = self.busy == ShareBusy::LookingUp;
        let code_empty = self.receive_input.read(cx).value().trim().is_empty();
        let resolved_card = self
            .resolved
            .as_ref()
            .map(|session| self.render_resolved_card(session, t, palette, cx));
        let mono = mono_font_family();

        card_box(palette)
            .p(inset::CARD)
            .gap(gap::GROUP)
            .child(section_heading(
                IconName::Download,
                t.t("share.receive-title"),
                Some(t.t("share.receive-description")),
                palette,
                cx,
            ))
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .items_center()
                    .gap(gap::PEER)
                    .child(
                        div()
                            .flex_1()
                            .font_family(mono)
                            .on_action(cx.listener(|this, ev: &InputEnter, window, cx| {
                                if !ev.secondary
                                    && !ev.shift
                                    && !this.receive_input.read(cx).is_composing()
                                {
                                    cx.stop_propagation();
                                    this.lookup_receive(window, cx);
                                }
                            }))
                            .child(control_input(&self.receive_input, palette, cx)),
                    )
                    .child(
                        UiBtn::new("share-lookup-btn", t.t("share.look-up"))
                            .primary()
                            .size(BtnSize::Md)
                            .height_px(34.)
                            .icon(IconName::Search)
                            .loading(looking_up)
                            .disabled(code_empty)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.lookup_receive(window, cx);
                            }))
                            .render(palette, cx),
                    ),
            )
            .when_some(self.receive_error.clone(), |col, err| {
                col.child(status_banner(err, true, palette))
            })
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
        let mut preview = v_flex().gap(gap::BOUND);
        for f in &session.files {
            preview = preview.child(
                h_flex()
                    .flex_row_dir(cx)
                    .items_center()
                    .justify_between()
                    .gap(gap::PEER)
                    .text_size(sp(12.))
                    .text_color(palette.text_2)
                    .child(
                        h_flex()
                            .flex_row_dir(cx)
                            .items_center()
                            .gap(gap::BOUND)
                            .min_w_0()
                            .child(
                                Icon::new(IconName::File)
                                    .size(px(14.))
                                    .text_color(palette.text_3),
                            )
                            .child(div().min_w_0().truncate().child(f.name.clone())),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_features(tabular_nums())
                            .text_color(palette.text_3)
                            .child(bytes_to_size(f.size)),
                    ),
            );
        }
        mo_enter(
            v_flex()
                .p(inset::WELL)
                .rounded(px(8.))
                .bg(palette.bg)
                .border_1()
                .border_color(palette.primary)
                .gap(gap::GROUP)
                .child(
                    div()
                        .text_size(sp(13.))
                        .font_semibold()
                        .text_color(palette.text_1)
                        .child(t.t("share.incoming-files")),
                )
                .when(session.files.is_empty(), |col| {
                    col.child(
                        div()
                            .text_size(sp(12.))
                            .text_color(palette.text_3)
                            .child(t.t("share.incoming-pending")),
                    )
                })
                .when(!session.files.is_empty(), |col| col.child(preview))
                .child(
                    h_flex()
                        .flex_row_dir(cx)
                        .justify_flex_end()
                        .gap(gap::PEER)
                        .child(
                            UiBtn::new("share-incoming-cancel", t.t("share.cancel"))
                                .on_click(cx.listener(|this, _, _, cx| this.clear_pending(cx)))
                                .render(palette, cx),
                        )
                        .child(
                            UiBtn::new("share-accept-btn", t.t("share.choose-folder-receive"))
                                .primary()
                                .icon(IconName::FolderDown)
                                .loading(receiving)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.accept_resolved(window, cx);
                                }))
                                .render(palette, cx),
                        ),
                ),
            "share-resolved-card",
            EnterPreset::TabEnter,
            cx,
        )
    }

    fn render_transfer_actions(
        &self,
        tr: &ShareTransfer,
        active: bool,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let id_action = tr.id.clone();
        let cancelling = active && self.cancelling_ids.contains(&tr.id);
        let dest_dir = tr.dest_dir.clone();
        let action_tip = t.t(if active {
            "share.cancel"
        } else {
            "share.dismiss"
        });
        h_flex()
            .flex_row_dir(cx)
            .flex_shrink_0()
            .items_center()
            .gap(gap::BOUND)
            .when_some(dest_dir, |row, dir| {
                row.child(
                    IconBtn::new(
                        SharedString::from(format!("sh-dir-{}", tr.id)),
                        IconName::FolderOpen,
                    )
                    .size_px(24., 13.)
                    .tooltip(t.t("task.show-in-folder"))
                    .on_click(move |_, window, cx| {
                        let dir = dir.clone();
                        toast::open_off_thread(
                            move || os_services::open_path(Path::new(&dir)),
                            |_, _| {},
                            window,
                            cx,
                        );
                    })
                    .render(palette),
                )
            })
            .child(
                IconBtn::new(SharedString::from(format!("sh-rm-{}", tr.id)), IconName::X)
                    .size_px(24., 13.)
                    .danger()
                    .disabled(cancelling)
                    .tooltip(action_tip)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if active {
                            this.cancel_transfer(id_action.clone(), window, cx);
                        } else {
                            this.remove_transfer(&id_action, cx);
                        }
                    }))
                    .render(palette),
            )
    }

    fn render_transfer_row(
        &self,
        tr: &ShareTransfer,
        is_first: bool,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let active = is_active_status(tr.status);
        let pct = transfer_pct(tr);
        let badge = show_path_badge(tr)
            .then(|| render_path_badge(&tr.path, &format!("tr-path-{}", tr.id), t, palette, cx))
            .flatten();
        let err_msg = (tr.status == ShareStatus::Error)
            .then(|| tr.error.clone())
            .flatten()
            .filter(|e| !e.trim().is_empty());
        let title = transfer_title(tr, t);
        let show_bar = tr.total > 0
            && matches!(
                tr.status,
                ShareStatus::Transferring | ShareStatus::Terminated
            );
        let bar_col = if tr.status == ShareStatus::Terminated {
            palette.text_3
        } else {
            palette.primary
        };
        let dir_icon = match tr.direction {
            ShareDirection::Send => IconName::Upload,
            ShareDirection::Receive => IconName::Download,
        };

        h_flex()
            .flex_row_dir(cx)
            .py(inset::WELL)
            .gap(gap::GROUP)
            .items_start()
            .when(!is_first, |r| r.border_t_1().border_color(palette.border))
            .child(
                h_flex()
                    .size(px(30.))
                    .flex_shrink_0()
                    .rounded(px(6.))
                    .bg(palette.surface_2)
                    .items_center()
                    .justify_center()
                    .child(Icon::new(dir_icon).size(px(15.)).text_color(palette.text_2)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(gap::BOUND)
                    .child(
                        div()
                            .text_size(sp(13.))
                            .font_medium()
                            .text_color(palette.text_1)
                            .truncate()
                            .child(title),
                    )
                    .child(
                        h_flex()
                            .flex_row_dir(cx)
                            .flex_wrap()
                            .items_center()
                            .gap(gap::PEER)
                            .text_size(sp(11.5))
                            .child(
                                div()
                                    .font_medium()
                                    .text_color(transfer_status_color(tr.status, palette))
                                    .child(t.t(status_key(tr.status))),
                            )
                            .when_some(badge, |row, b| row.child(b))
                            .when(tr.total > 0, |row| {
                                row.child(div().text_color(palette.text_3).child("·"))
                                    .child(
                                        div()
                                            .font_features(tabular_nums())
                                            .text_color(palette.text_2)
                                            .child(transfer_progress_text(tr)),
                                    )
                            }),
                    )
                    .when(show_bar, |col| {
                        col.child(progress_bar(pct, bar_col, 4.0, palette, cx))
                    })
                    .when_some(err_msg, |col, msg| {
                        col.child(
                            div()
                                .text_size(sp(11.5))
                                .text_color(palette.danger)
                                .child(paragraph(msg)),
                        )
                    }),
            )
            .child(self.render_transfer_actions(tr, active, t, palette, cx))
    }

    fn render_logged_in_body(
        &mut self,
        t: &I18n,
        palette: RisukoPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let rtl = t.is_rtl();
        let active_idx = usize::from(self.tab == ShareTab::Receive);
        let tabs = div().w(px(240.)).child(segmented_tabs(
            "share-tab-pill",
            active_idx,
            vec![
                SegTabItem::new(
                    "share-tab-send",
                    t.t("share.send"),
                    cx.listener(|this, _, _, cx| {
                        if this.tab != ShareTab::Send {
                            this.slide_dir = SlideDir::Back;
                            this.tab = ShareTab::Send;
                            cx.notify();
                        }
                    }),
                )
                .icon(IconName::Upload),
                SegTabItem::new(
                    "share-tab-receive",
                    t.t("share.receive"),
                    cx.listener(|this, _, _, cx| {
                        if this.tab != ShareTab::Receive {
                            this.slide_dir = SlideDir::Forward;
                            this.tab = ShareTab::Receive;
                            cx.notify();
                        }
                    }),
                )
                .icon(IconName::Download),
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
                Some(tr) => self.render_active_send(tr, t, palette, cx),
                None => self.render_send_picker(t, palette, cx),
            },
            ShareTab::Receive => self.render_receive_panel(t, palette, cx),
        };
        let enter_preset = match (self.slide_dir, rtl) {
            (SlideDir::Forward, false) | (SlideDir::Back, true) => EnterPreset::SlideLeft,
            (SlideDir::Back, false) | (SlideDir::Forward, true) => EnterPreset::SlideRight,
        };

        let mut col = v_flex().gap(gap::SECTION).child(tabs).child(mo_enter(
            tab_body,
            SharedString::from(format!("share-tab-body-{:?}", self.tab)),
            enter_preset,
            cx,
        ));

        let listed: Vec<&ShareTransfer> = self
            .transfers
            .iter()
            .filter(|tr| active_send_id.as_deref() != Some(tr.id.as_str()))
            .collect();
        if !listed.is_empty() {
            let mut list_col = v_flex();
            for (idx, tr) in listed.into_iter().enumerate() {
                list_col = list_col.child(self.render_transfer_row(tr, idx == 0, t, palette, cx));
            }
            col = col.child(
                card_box(palette)
                    .p(inset::CARD)
                    .gap(gap::GROUP)
                    .child(section_heading(
                        IconName::ArrowRightLeft,
                        t.t("share.transfers"),
                        None,
                        palette,
                        cx,
                    ))
                    .child(list_col),
            );
        }
        col
    }
}

impl Render for ShareView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();
        let auth = self.core.auth_snapshot();
        let header = page_header(
            "share-page-title",
            t.t("share.title"),
            None,
            None,
            window.viewport_size().width,
            palette,
            cx,
        );

        let center = v_flex()
            .w_full()
            .max_w(px(760.))
            .mx_auto()
            .px(page_inset(window.viewport_size().width))
            .py(inset::CARD)
            .gap(gap::SECTION)
            .child(if !auth.is_logged_in {
                self.render_login_gate(&t, palette, cx)
            } else {
                self.render_logged_in_body(&t, palette, window, cx)
            });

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
                div().flex_1().min_h_0().w_full().overflow_hidden().child(
                    v_flex()
                        .id("share-scroll")
                        .size_full()
                        .child(center)
                        .overflow_y_scrollbar(),
                ),
            )
            .test_support()
    }
}

fn section_heading(
    icon: IconName,
    title: String,
    desc: Option<String>,
    palette: RisukoPalette,
    cx: &App,
) -> Div {
    h_flex()
        .flex_row_dir(cx)
        .items_start()
        .gap(gap::GROUP)
        .child(
            h_flex()
                .size(px(30.))
                .flex_shrink_0()
                .rounded(px(6.))
                .bg(palette.surface_2)
                .items_center()
                .justify_center()
                .child(Icon::new(icon).size(px(15.)).text_color(palette.text_2)),
        )
        .child(
            v_flex()
                .min_w_0()
                .gap(gap::BOUND)
                .child(
                    div()
                        .text_size(sp(14.))
                        .font_semibold()
                        .text_color(palette.text_1)
                        .child(title),
                )
                .when_some(desc, |col, d| {
                    col.child(
                        div()
                            .text_size(sp(12.))
                            .text_color(palette.text_3)
                            .child(paragraph(d)),
                    )
                }),
        )
}

fn render_share_status_icon(
    status: ShareStatus,
    spin_id: &'static str,
    palette: RisukoPalette,
    cx: &App,
) -> gpui_kit::AnyElement {
    match status {
        ShareStatus::Preparing | ShareStatus::Connecting => spinning_icon(
            IconName::LoaderCircle,
            px(18.),
            palette.primary,
            spin_id,
            cx,
        ),
        ShareStatus::Completed => Icon::new(IconName::CircleCheck)
            .size(px(18.))
            .text_color(palette.success)
            .into_any_element(),
        ShareStatus::Terminated | ShareStatus::Error | ShareStatus::Cancelled => {
            Icon::new(IconName::CircleX)
                .size(px(18.))
                .text_color(palette.danger)
                .into_any_element()
        }
        ShareStatus::Waiting => Icon::new(IconName::Radio)
            .size(px(18.))
            .text_color(palette.primary)
            .into_any_element(),
        ShareStatus::Transferring => Icon::new(IconName::Zap)
            .size(px(18.))
            .text_color(palette.primary)
            .into_any_element(),
    }
}

fn render_path_badge(
    path: &str,
    id: &str,
    t: &I18n,
    palette: RisukoPalette,
    cx: &App,
) -> Option<gpui_kit::Stateful<Div>> {
    let lower = path.to_ascii_lowercase();
    let (icon, short_key, full_key, fg, bg) = match lower.as_str() {
        "direct" | "mixed" => (
            IconName::Zap,
            "share.path-direct-short",
            "share.path-direct",
            palette.success,
            palette.success_soft,
        ),
        "relay" => (
            IconName::Radio,
            "share.path-relay-short",
            "share.path-relay",
            palette.warning,
            palette.warning_soft,
        ),
        _ => return None,
    };
    let tip = SharedString::from(t.t(full_key));
    Some(
        h_flex()
            .id(SharedString::from(id.to_string()))
            .flex_row_dir(cx)
            .items_center()
            .gap(gap::BOUND)
            .px(inset::CONTROL)
            .py(inset::CHIP)
            .rounded(px(4.))
            .bg(bg)
            .border_1()
            .border_color(fg.opacity(0.25))
            .text_size(sp(10.5))
            .font_medium()
            .text_color(fg)
            .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
            .tooltip_show_delay(Duration::from_millis(300))
            .child(Icon::new(icon).size(px(11.)))
            .child(t.t(short_key)),
    )
}

fn show_path_badge(tr: &ShareTransfer) -> bool {
    !tr.path.eq_ignore_ascii_case("unknown")
        && !tr.path.trim().is_empty()
        && matches!(
            tr.status,
            ShareStatus::Transferring | ShareStatus::Completed
        )
}

fn render_qr_box(qr: Arc<QrMatrix>, palette: RisukoPalette) -> Div {
    let side = qr.width.max(1);
    let cell = (180.0 / side as f32).floor().max(2.0);
    let total_px = cell * side as f32;
    div()
        .p(inset::WELL)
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

fn transfer_progress_text(tr: &ShareTransfer) -> String {
    if tr.total == 0 {
        return String::new();
    }
    let mut text = format!(
        "{} / {}",
        bytes_to_size(tr.transferred),
        bytes_to_size(tr.total)
    );
    if tr.status == ShareStatus::Transferring && tr.speed_bps > 0.0 {
        text.push_str(&format!(" · {}/s", bytes_to_size(tr.speed_bps as u64)));
    }
    text
}

fn transfer_title(tr: &ShareTransfer, t: &I18n) -> String {
    match (&tr.first_file, tr.file_count) {
        (None, _) => t.t("share.untitled"),
        (Some(only), 1) => only.clone(),
        (Some(_), count) => t.t_args("share.n-files", &[("count", &count.to_string())]),
    }
}

fn share_hint(tr: &ShareTransfer, t: &I18n) -> String {
    match tr.status {
        ShareStatus::Preparing => t.t("share.preparing-hint"),
        ShareStatus::Waiting => t.t("share.waiting-hint"),
        ShareStatus::Transferring | ShareStatus::Connecting => t.t("share.transferring-hint"),
        ShareStatus::Completed => t.t("share.completed-hint"),
        ShareStatus::Terminated => t.t("share.terminated-hint"),
        ShareStatus::Cancelled => t.t("share.cancelled-hint"),
        ShareStatus::Error => tr
            .error
            .clone()
            .filter(|e| !e.trim().is_empty())
            .unwrap_or_else(|| t.t("share.status-error")),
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

fn is_active_status(status: ShareStatus) -> bool {
    matches!(
        status,
        ShareStatus::Preparing
            | ShareStatus::Waiting
            | ShareStatus::Connecting
            | ShareStatus::Transferring
    )
}

#[cfg(test)]
mod tests {
    use super::extract_share_id_from_deep_link;

    #[test]
    fn extracts_share_id_from_deep_link() {
        assert_eq!(
            extract_share_id_from_deep_link("risuko://share/abc123?foo=bar").as_deref(),
            Some("abc123")
        );
        assert_eq!(
            extract_share_id_from_deep_link("RISUKO://SHARE/XYZ-99#frag").as_deref(),
            Some("XYZ-99")
        );
        assert_eq!(extract_share_id_from_deep_link("risuko://share/"), None);
    }
}
