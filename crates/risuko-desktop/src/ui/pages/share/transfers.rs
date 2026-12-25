use std::path::Path;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::{
    div, px, uniform_list, AnyElement, App, Context, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
};
use risuko_core::i18n::ltr_value;
use risuko_core::share_service::{ShareDirection, ShareStatus, ShareTransfer};
use risuko_core::utils::format::{bytes_to_size, format_speed_precision};

use super::{is_active, SharePage};
use crate::shell::os_services;
use crate::ui::kit::{icon, toast, Btn, Group, Meter, TextStyle as _, TIP_DELAY};
use crate::ui::paragraph::paragraph;
use crate::ui::shared::{core, i18n, tr, AskCore as _};
use crate::ui::spacing::{gap, inset};
use crate::ui::system::in_background;
use crate::ui::theme::{sp, Palette};

const FILE_HEIGHT: f32 = 30.;
const FILES_SHOWN: usize = 8;

pub(super) fn status_key(status: ShareStatus) -> &'static str {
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

fn status_color(status: ShareStatus, p: &Palette) -> gpui_kit::Hsla {
    match status {
        ShareStatus::Error => p.danger,
        ShareStatus::Completed => p.success,
        ShareStatus::Transferring | ShareStatus::Connecting => p.primary,
        ShareStatus::Preparing
        | ShareStatus::Waiting
        | ShareStatus::Terminated
        | ShareStatus::Cancelled => p.text_3,
    }
}

// How the two devices reach each other, known once data flows
pub(super) fn badge(transfer: &ShareTransfer, cx: &App) -> Option<impl IntoElement> {
    let flows = matches!(
        transfer.status,
        ShareStatus::Transferring | ShareStatus::Completed
    );
    let (short, long) = match transfer.path.as_str() {
        "direct" => ("share.path-direct-short", "share.path-direct"),
        "relay" => ("share.path-relay-short", "share.path-relay"),
        "mixed" => ("share.path-mixed-short", "share.path-mixed"),
        _ => return None,
    };
    let tip = SharedString::from(tr(long, cx));
    flows.then(|| {
        div()
            .id(SharedString::from(format!("path-{}", transfer.id)))
            .note(&Palette::current(cx))
            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
            .tooltip_show_delay(TIP_DELAY)
            .child(tr(short, cx))
    })
}

pub(super) fn progress_text(transfer: &ShareTransfer, cx: &App) -> String {
    let done = bytes_to_size(transfer.transferred);
    let mut text = format!("{done} / {}", bytes_to_size(transfer.total));
    if transfer.status == ShareStatus::Transferring && transfer.speed_bps > 0. {
        let speed = format_speed_precision(transfer.speed_bps as u64, 1);
        text = format!("{text}  ·  {speed}");
    }
    ltr_value(i18n(cx).locale(), &text)
}

fn title(transfer: &ShareTransfer, cx: &App) -> String {
    match (&transfer.first_file, transfer.file_count) {
        (None, _) => tr("share.untitled", cx),
        (Some(only), 1) => only.clone(),
        (Some(_), count) => i18n(cx).t_args("share.n-files", &[("count", &count.to_string())]),
    }
}

// The names in a list of files, with no more than a screen of them built
pub(super) fn file_list(
    id: &'static str,
    count: usize,
    cx: &mut Context<SharePage>,
    file: impl Fn(&mut SharePage, usize, &mut Context<SharePage>) -> (IconName, String, AnyElement)
        + 'static,
) -> impl IntoElement {
    let rows = cx.processor(
        move |page, range: std::ops::Range<usize>, _: &mut Window, cx| {
            range
                .map(|index| {
                    let (mark, name, end) = file(page, index, cx);
                    let p = Palette::current(cx);
                    h_flex()
                        .flex_row_dir(cx)
                        .w_full()
                        .h(px(FILE_HEIGHT))
                        .px(inset::WELL)
                        .gap(gap::PEER)
                        .child(icon(mark, 13., cx).text_color(p.text_3))
                        .child(div().flex_1().min_w_0().truncate().body(&p).child(name))
                        .child(end)
                })
                .collect()
        },
    );
    // Half a row more shows that the list goes on
    let rows_shown = if count > FILES_SHOWN {
        FILES_SHOWN as f32 + 0.5
    } else {
        count as f32
    };
    let height = rows_shown * FILE_HEIGHT;
    uniform_list(id, count, rows).w_full().h(px(height))
}

impl SharePage {
    pub(super) fn cancel(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if !self.cancelling.insert(id.clone()) {
            return;
        }
        let asked = id.clone();
        cx.ask(
            window,
            |core| async move { core.share_cancel(&asked).await },
            move |page, answer, window, cx| {
                page.cancelling.remove(&id);
                if let Err(error) = answer {
                    toast::warning(error, window, cx);
                }
                page.refresh(cx);
            },
        );
        cx.notify();
    }

    fn dismiss(&mut self, id: &str, cx: &mut Context<Self>) {
        core(cx).share_remove(id);
        self.refresh(cx);
    }

    fn actions(&self, transfer: &ShareTransfer, cx: &mut Context<Self>) -> gpui_kit::Div {
        let folder = transfer.dest_dir.clone().map(|folder| {
            let id = SharedString::from(format!("sh-dir-{}", transfer.id));
            let label = tr("task.show-in-folder", cx);
            Btn::icon(id, IconName::FolderOpen, label).on_click(move |_, window, cx| {
                let folder = folder.clone();
                let open = move || os_services::open_path(Path::new(&folder));
                in_background(open, window, cx);
            })
        });
        let is_running = is_active(transfer.status);
        let label = tr(
            if is_running {
                "share.cancel"
            } else {
                "share.dismiss"
            },
            cx,
        );
        let id = transfer.id.clone();
        let end = Btn::icon(
            SharedString::from(format!("sh-rm-{id}")),
            IconName::X,
            label,
        )
        .busy(self.cancelling.contains(&id))
        .on_click(cx.listener(move |page, _, window, cx| {
            if is_running {
                page.cancel(id.clone(), window, cx);
            } else {
                page.dismiss(&id, cx);
            }
        }));
        h_flex()
            .flex_row_dir(cx)
            .flex_shrink_0()
            .children(folder)
            .child(end)
    }

    fn transfer_row(&self, transfer: &ShareTransfer, cx: &mut Context<Self>) -> AnyElement {
        let p = Palette::current(cx);
        let mark = match transfer.direction {
            ShareDirection::Send => IconName::ArrowUp,
            ShareDirection::Receive => IconName::ArrowDown,
        };
        let status = div()
            .text_color(status_color(transfer.status, &p))
            .child(tr(status_key(transfer.status), cx));
        let meta = h_flex()
            .flex_row_dir(cx)
            .flex_wrap()
            .gap(gap::PEER)
            .note(&p)
            .child(status)
            .children(badge(transfer, cx))
            .children((transfer.total > 0).then(|| div().child(progress_text(transfer, cx))));
        let unfinished = matches!(
            transfer.status,
            ShareStatus::Transferring | ShareStatus::Terminated
        );
        let meter = (unfinished && transfer.total > 0).then(|| {
            let part = transfer.transferred as f32 / transfer.total as f32;
            let color = status_color(transfer.status, &p);
            Meter::new(
                SharedString::from(format!("sh-progress-{}", transfer.id)),
                part,
                color,
                3.,
            )
        });
        let error = transfer
            .error
            .clone()
            .filter(|error| transfer.status == ShareStatus::Error && !error.trim().is_empty());
        h_flex()
            .flex_row_dir(cx)
            .px(inset::WELL)
            .py(inset::CONTROL)
            .gap(gap::GROUP)
            .child(icon(mark, 15., cx).text_color(p.text_3))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(gap::BOUND)
                    .child(
                        div()
                            .truncate()
                            .text_size(sp(13.))
                            .font_medium()
                            .text_color(p.text_1)
                            .child(title(transfer, cx)),
                    )
                    .child(meta)
                    .children(meter)
                    .children(error.map(|error| {
                        div()
                            .text_size(sp(12.))
                            .text_color(p.danger)
                            .child(paragraph(error))
                    })),
            )
            .child(self.actions(transfer, cx))
            .into_any_element()
    }

    pub(super) fn history(&self, cx: &mut Context<Self>) -> Option<Group> {
        let live = (self.tab == super::Tab::Send)
            .then(|| self.active_send().map(|send| send.id.as_str()))
            .flatten();
        let listed = self
            .transfers
            .iter()
            .filter(|t| Some(t.id.as_str()) != live);
        let rows: Vec<AnyElement> = listed.map(|t| self.transfer_row(t, cx)).collect();
        if rows.is_empty() {
            return None;
        }
        let mut group = Group::new().title(i18n(cx).t("share.transfers"));
        group.extend(rows);
        Some(group)
    }
}
