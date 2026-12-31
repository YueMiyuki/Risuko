use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, Context, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    Styled as _, Window,
};
use risuko_core::i18n::ltr_value;
use risuko_core::share_service::{ShareStatus, ShareTransfer};

use super::transfers::{badge, progress_text, status_key};
use super::{qr, SharePage};
use crate::ui::kit::{icon, spinner, toast, Btn, Meter, TextStyle as _};
use crate::ui::shared::{i18n, prefs, tr, AskCore as _};
use crate::ui::spacing::{gap, inset, radius};
use crate::ui::system::{copy, pick, Pick};
use crate::ui::theme::{mono_font_family, sp, Palette};

pub(super) struct Staged {
    pub(super) path: PathBuf,
    is_folder: bool,
}

impl SharePage {
    pub(super) fn stage(&mut self, found: Vec<PathBuf>, cx: &mut Context<Self>) {
        for path in found {
            if !self.staged.iter().any(|item| item.path == path) {
                let is_folder = path.is_dir();
                self.staged.push(Staged { path, is_folder });
            }
        }
        cx.notify();
    }

    fn choose(what: Pick, window: &mut Window, cx: &mut Context<Self>) {
        let page = cx.weak_entity();
        pick(what, window, cx, move |found, _, cx| {
            let _ = page.update(cx, |page, cx| page.stage(found, cx));
        });
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // One send at a time: only the live one shows its code
        if self.sending > 0 || self.staged.is_empty() || self.active_send().is_some() {
            return;
        }
        let paths: Vec<PathBuf> = self.staged.iter().map(|item| item.path.clone()).collect();
        self.sending = paths.len();
        let asked = paths.clone();
        cx.ask(
            window,
            |core| async move { core.share_start_send(asked).await },
            move |page, answer, window, cx| {
                page.sending = 0;
                match answer {
                    // Cancelled while it was prepared: the files stay for another try
                    Ok(sent) if sent.status == ShareStatus::Cancelled => {}
                    // What was dropped meanwhile stays for the next send
                    Ok(_) => page.staged.retain(|item| !paths.contains(&item.path)),
                    Err(error) => toast::error(error, window, cx),
                }
                page.refresh(cx);
            },
        );
        cx.notify();
    }

    pub(super) fn send_tab(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.active_send().cloned();
        let is_picking = active.is_none() || self.staged.len() > self.sending;
        v_flex()
            .gap(gap::REGION)
            .children(active.map(|send| self.live(&send, cx)))
            .when(is_picking, |el| el.child(self.picker(cx)))
    }

    fn adders(cx: &mut Context<Self>) -> [Btn; 2] {
        [
            Btn::new("share-send-files", tr("share.add-files", cx))
                .with_icon(IconName::File)
                .on_click(cx.listener(|_, _, window, cx| Self::choose(Pick::Files, window, cx))),
            Btn::new("share-send-folder", tr("share.add-folder", cx))
                .with_icon(IconName::Folder)
                .on_click(cx.listener(|_, _, window, cx| Self::choose(Pick::Folder, window, cx))),
        ]
    }

    fn picker(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::current(cx);
        let [files, folder] = Self::adders(cx);
        let adders = h_flex()
            .flex_row_dir(cx)
            .flex_wrap()
            .justify_center()
            .gap(gap::PEER)
            .child(files)
            .child(folder);
        if self.staged.is_empty() {
            return v_flex()
                .items_center()
                .gap(gap::GROUP)
                .p(inset::EMPTY)
                .rounded(radius::CARD)
                .border_1()
                .border_dashed()
                .border_color(p.border_strong)
                .child(icon(IconName::Share2, 28., cx).text_color(p.text_3))
                .child(
                    div()
                        .text_center()
                        .text_size(sp(13.))
                        .text_color(p.text_3)
                        .child(tr("share.empty-hint", cx)),
                )
                .child(adders);
        }
        let count = self.staged.len();
        let list =
            super::transfers::file_list("share-staged", count, cx, |page: &mut Self, index, cx| {
                let item = &page.staged[index];
                let mark = if item.is_folder {
                    IconName::Folder
                } else {
                    IconName::File
                };
                let label = tr("share.remove", cx);
                let id = SharedString::from(format!("staged-rm-{index}"));
                let remove =
                    Btn::icon(id, IconName::X, label)
                        .small()
                        .last()
                        .on_click(cx.listener(move |page, _, _, cx| {
                            if index < page.staged.len() {
                                page.staged.remove(index);
                                cx.notify();
                            }
                        }));
                let name = item.path.file_name().unwrap_or(item.path.as_os_str());
                let name = name.to_string_lossy().into_owned();
                (mark, name, remove.into_any_element())
            });
        let selected = i18n(cx).t_args("share.selected-count", &[("count", &count.to_string())]);
        let generate = Btn::new("share-generate-code", tr("share.generate-code", cx))
            .primary()
            .busy(self.sending > 0)
            .disabled(self.sending == 0 && self.active_send().is_some())
            .on_click(cx.listener(|page, _, window, cx| page.send(window, cx)));
        let bordered = prefs(cx).ui_layout().chrome_borders;
        v_flex()
            .gap(gap::GROUP)
            .child(
                div()
                    .py(inset::CHIP)
                    .rounded(radius::CARD)
                    .bg(p.surface_1)
                    .when(bordered, |el| el.border_1().border_color(p.border))
                    .child(list),
            )
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .flex_wrap()
                    .justify_between()
                    .gap(gap::GROUP)
                    .child(adders.justify_start())
                    .child(
                        h_flex()
                            .flex_row_dir(cx)
                            .flex_1()
                            .justify_flex_end()
                            .gap(gap::GROUP)
                            .child(div().note(&p).child(selected))
                            .child(generate),
                    ),
            )
    }

    fn copy_line(
        id: &'static str,
        label: &str,
        text: String,
        shown: gpui_kit::Div,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let label = tr(label, cx);
        h_flex()
            .flex_row_dir(cx)
            .max_w_full()
            .items_center()
            .gap(gap::BOUND)
            .child(shown)
            .child(
                Btn::icon(id, IconName::Copy, label).on_click(move |_, window, cx| {
                    copy(text.clone(), "share.copied", window, cx);
                }),
            )
    }

    fn credentials(&self, send: &ShareTransfer, cx: &mut Context<Self>) -> Option<gpui_kit::Div> {
        let p = Palette::current(cx);
        let code = send.device_code.clone().filter(|code| !code.is_empty())?;
        let big = div()
            .font_family(mono_font_family())
            .text_size(sp(26.))
            .font_bold()
            .text_color(p.text_1)
            .child(code.clone());
        let locale = i18n(cx).locale();
        let link = send.url.clone().filter(|url| !url.is_empty()).map(|url| {
            let shown = div()
                .min_w_0()
                .truncate()
                .note(&p)
                .font_family(mono_font_family())
                .child(ltr_value(locale, &url));
            Self::copy_line("share-copy-url", "share.copy-url", url, shown, cx)
        });
        Some(
            v_flex()
                .w_full()
                .items_center()
                .gap(gap::PEER)
                .children(self.qr.as_ref().map(|(_, qr)| qr::picture(qr.clone())))
                .child(Self::copy_line(
                    "share-copy-code",
                    "share.copy-code",
                    code,
                    big,
                    cx,
                ))
                .children(link),
        )
    }

    // The send that is going on, with what the receiver needs
    fn live(&self, send: &ShareTransfer, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::current(cx);
        let hint = match send.status {
            ShareStatus::Preparing => "share.preparing-hint",
            ShareStatus::Waiting => "share.waiting-hint",
            ShareStatus::Connecting
            | ShareStatus::Transferring
            | ShareStatus::Completed
            | ShareStatus::Terminated
            | ShareStatus::Error
            | ShareStatus::Cancelled => "share.transferring-hint",
        };
        let is_working = matches!(
            send.status,
            ShareStatus::Preparing | ShareStatus::Connecting
        );
        let heading = h_flex()
            .flex_row_dir(cx)
            .items_center()
            .gap(gap::PEER)
            .when(is_working, |el| {
                el.child(spinner("share-working", 14., p.primary, cx))
            })
            .child(div().heading(&p).child(tr(status_key(send.status), cx)))
            .children(badge(send, cx));
        let progress = (send.status == ShareStatus::Transferring && send.total > 0).then(|| {
            let part = send.transferred as f32 / send.total as f32;
            v_flex()
                .w_full()
                .items_center()
                .gap(gap::BOUND)
                .child(Meter::new("share-progress", part, p.primary, 4.))
                .child(div().note(&p).child(progress_text(send, cx)))
        });
        let id = send.id.clone();
        let cancel = Btn::new("share-cancel-active", tr("share.cancel", cx))
            .busy(self.cancelling.contains(&send.id))
            .on_click(cx.listener(move |page, _, window, cx| page.cancel(id.clone(), window, cx)));
        let bordered = prefs(cx).ui_layout().chrome_borders;
        v_flex()
            .id("share-live")
            .items_center()
            .gap(gap::SECTION)
            .p(inset::CARD)
            .rounded(radius::CARD)
            .bg(p.surface_1)
            .when(bordered, |el| el.border_1().border_color(p.border))
            .child(
                v_flex()
                    .items_center()
                    .gap(gap::BOUND)
                    .child(heading)
                    .child(div().text_center().note(&p).child(tr(hint, cx))),
            )
            .children(self.credentials(send, cx))
            .children(progress)
            .child(cancel)
    }
}
