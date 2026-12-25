use std::ops::Range;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::{
    div, px, uniform_list, AnyElement, App, Context, Div, IntoElement, ParentElement as _,
    SharedString, Styled as _,
};
use risuko_core::i18n::{ltr_value, I18n};
use risuko_core::slsk_view::{Phase, Status};
use risuko_core::utils::format::bytes_to_size;

use crate::ui::soulseek_model::base_name;
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{sp, RisukoPalette};
use crate::ui::widgets::{card_box, chip_btn, IconBtn};

use super::parts::{cell, hint, slice_rows, static_row_shell};
use super::{SoulseekView, UploadSort};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct UploadItem {
    pub user: String,
    pub path: String,
    pub size: u64,
    pub sent: u64,
    pub speed: u64,
    pub queue: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DownloadItem {
    pub user: String,
    pub path: String,
    pub phase: Phase,
    pub queue: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TransferRow {
    UploadsHeading,
    Upload(usize),
    DownloadsHeading,
    Download(usize),
}

fn phase_rank(phase: Phase) -> u8 {
    match phase {
        Phase::Transferring => 0,
        Phase::Queued => 1,
        Phase::Connecting => 2,
        Phase::Retrying => 3,
        Phase::Unreachable => 4,
        Phase::Offline => 5,
    }
}

pub(super) fn upload_rows(status: &Status) -> Vec<UploadItem> {
    status
        .uploads
        .iter()
        .map(|upload| UploadItem {
            user: upload.username.clone(),
            path: upload.path.clone(),
            size: upload.size,
            sent: upload.sent,
            speed: upload.speed,
            queue: upload.queue_position,
        })
        .collect()
}

pub(super) fn download_rows(status: &Status) -> Vec<DownloadItem> {
    let mut rows: Vec<DownloadItem> = status
        .downloads
        .iter()
        .filter_map(|download| {
            let (user, path) = risuko_core::slsk_ops::describe(&download.uri)?;
            Some(DownloadItem {
                user,
                path,
                phase: download.phase,
                queue: download.queue_position,
            })
        })
        .collect();
    rows.sort_by(|a, b| {
        phase_rank(a.phase)
            .cmp(&phase_rank(b.phase))
            .then_with(|| {
                a.queue
                    .unwrap_or(u64::MAX)
                    .cmp(&b.queue.unwrap_or(u64::MAX))
            })
            .then_with(|| a.user.to_lowercase().cmp(&b.user.to_lowercase()))
            .then_with(|| a.path.to_lowercase().cmp(&b.path.to_lowercase()))
    });
    rows
}

fn upload_order(items: &[UploadItem], sort: UploadSort, ascending: bool) -> Vec<usize> {
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by(|a, b| {
        let (x, y) = (&items[*a], &items[*b]);
        let ordering = match sort {
            UploadSort::Speed => x.speed.cmp(&y.speed),
            UploadSort::Queue => x
                .queue
                .unwrap_or(0)
                .cmp(&y.queue.unwrap_or(0))
                .then(y.queue.is_none().cmp(&x.queue.is_none())),
            UploadSort::User => x.user.to_lowercase().cmp(&y.user.to_lowercase()),
            UploadSort::Name => base_name(&x.path)
                .to_lowercase()
                .cmp(&base_name(&y.path).to_lowercase()),
        };
        let ordering = if ascending {
            ordering
        } else {
            ordering.reverse()
        };
        ordering
            .then_with(|| x.user.to_lowercase().cmp(&y.user.to_lowercase()))
            .then_with(|| x.path.to_lowercase().cmp(&y.path.to_lowercase()))
    });
    order
}

pub(super) fn transfer_rows(
    uploads: &[UploadItem],
    downloads: &[DownloadItem],
    sort: UploadSort,
    ascending: bool,
) -> Vec<TransferRow> {
    let mut rows = Vec::new();
    if !uploads.is_empty() {
        rows.push(TransferRow::UploadsHeading);
        rows.extend(
            upload_order(uploads, sort, ascending)
                .into_iter()
                .map(TransferRow::Upload),
        );
    }
    if !downloads.is_empty() {
        rows.push(TransferRow::DownloadsHeading);
        rows.extend((0..downloads.len()).map(TransferRow::Download));
    }
    rows
}

impl SoulseekView {
    pub(super) fn rebuild_transfers(&mut self) {
        let (uploads, downloads) = match &self.status {
            Some(status) => (upload_rows(status), download_rows(status)),
            None => (Vec::new(), Vec::new()),
        };
        self.transfer_rows = transfer_rows(
            &uploads,
            &downloads,
            self.upload_sort,
            self.upload_ascending,
        );
        self.uploads = uploads;
        self.downloads = downloads;
    }

    pub(super) fn render_uploads_tab(
        &mut self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let sort_key = match self.upload_sort {
            UploadSort::Speed => "app.soulseek-sort-speed",
            UploadSort::Queue => "app.soulseek-sort-queue",
            UploadSort::User => "app.soulseek-sort-user",
            UploadSort::Name => "app.soulseek-sort-name",
        };
        let (direction, dir_tip) = if self.upload_ascending {
            (IconName::ArrowUpNarrowWide, t.t("task.sort-ascending"))
        } else {
            (IconName::ArrowDownNarrowWide, t.t("task.sort-descending"))
        };
        let bar = h_flex()
            .flex_row_dir(cx)
            .w_full()
            .items_center()
            .justify_flex_end()
            .gap(gap::BOUND)
            .child(chip_btn(
                "slsk-up-sort",
                t.t_args("app.soulseek-sort-by", &[("key", &t.t(sort_key))]),
                false,
                false,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.upload_sort = this.upload_sort.next();
                    this.upload_ascending = this.upload_sort == UploadSort::Queue
                        || this.upload_sort == UploadSort::User
                        || this.upload_sort == UploadSort::Name;
                    this.rebuild_transfers();
                    cx.notify();
                }),
            ))
            .child(
                IconBtn::new("slsk-up-dir", direction)
                    .tooltip(dir_tip)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.upload_ascending = !this.upload_ascending;
                        this.rebuild_transfers();
                        cx.notify();
                    }))
                    .render(palette),
            );
        let frame = card_box(palette)
            .p_0()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden();
        let body = if self.transfer_rows.is_empty() {
            frame.child(hint(t.t("app.soulseek-transfers-empty"), palette))
        } else {
            frame.child(
                div().size_full().p(inset::CHIP).child(
                    uniform_list(
                        "slsk-transfers",
                        self.transfer_rows.len(),
                        cx.processor(move |this, range: Range<usize>, _, cx| {
                            let palette = RisukoPalette::current(cx);
                            let t = this.core.i18n();
                            let rows = slice_rows(&this.transfer_rows, range);
                            rows.into_iter()
                                .map(|row| this.transfer_row(row, &t, palette, cx))
                                .collect::<Vec<AnyElement>>()
                        }),
                    )
                    .size_full(),
                ),
            )
        };
        v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .gap(gap::GROUP)
            .child(bar)
            .child(body)
    }

    fn transfer_row(
        &self,
        row: TransferRow,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match row {
            TransferRow::UploadsHeading => heading(t.t("app.soulseek-uploads"), palette, cx),
            TransferRow::DownloadsHeading => heading(t.t("app.soulseek-downloads"), palette, cx),
            TransferRow::Upload(at) => self.upload_row(at, t, palette, cx),
            TransferRow::Download(at) => self.download_row(at, t, palette, cx),
        }
    }

    fn upload_row(
        &self,
        at: usize,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(item) = self.uploads.get(at) else {
            return div().into_any_element();
        };
        let state = match item.queue {
            Some(place) => t.t_args(
                "app.soulseek-upload-queued",
                &[("place", &place.to_string())],
            ),
            None => {
                let percent = (item.sent.saturating_mul(100))
                    .checked_div(item.size)
                    .unwrap_or(0);
                ltr_value(
                    t.locale(),
                    &t.t_args(
                        "app.soulseek-upload-active",
                        &[("percent", &percent.to_string())],
                    ),
                )
            }
        };
        let speed = if item.queue.is_some() || item.speed == 0 {
            String::new()
        } else {
            ltr_value(t.locale(), &format!("{}/s", bytes_to_size(item.speed)))
        };
        let (user, path) = (item.user.clone(), item.path.clone());
        static_row_shell(format!("slsk-up-{at}"), palette, cx)
            .child(cell(150., item.user.clone(), false, palette, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(base_name(&item.path).to_string()),
            )
            .child(cell(110., state, true, palette, cx))
            .child(cell(100., speed, true, palette, cx))
            .child(cell(
                84.,
                ltr_value(t.locale(), &bytes_to_size(item.size)),
                true,
                palette,
                cx,
            ))
            .child(
                IconBtn::new(SharedString::from(format!("slsk-upx-{at}")), IconName::X)
                    .tooltip(t.t("app.soulseek-upload-cancel"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.cancel_upload(user.clone(), path.clone(), window, cx);
                    }))
                    .render(palette),
            )
            .into_any_element()
    }

    fn download_row(
        &self,
        at: usize,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(item) = self.downloads.get(at) else {
            return div().into_any_element();
        };
        let label = match (item.phase, item.queue) {
            (Phase::Queued, Some(place)) => t.t_args(
                "app.soulseek-upload-queued",
                &[("place", &place.to_string())],
            ),
            (Phase::Queued, None) => t.t("app.soulseek-phase-queued"),
            (Phase::Transferring, _) => t.t("app.soulseek-phase-transferring"),
            (Phase::Unreachable, _) => t.t("app.soulseek-phase-unreachable"),
            (Phase::Offline, _) => t.t("app.soulseek-phase-offline"),
            (Phase::Retrying, _) => t.t("app.soulseek-phase-retrying"),
            (Phase::Connecting, _) => t.t("app.soulseek-phase-connecting"),
        };
        static_row_shell(format!("slsk-dl-{at}"), palette, cx)
            .child(cell(150., item.user.clone(), false, palette, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(base_name(&item.path).to_string()),
            )
            .child(cell(190., label, true, palette, cx))
            .into_any_element()
    }
}

fn heading(text: String, palette: RisukoPalette, cx: &App) -> AnyElement {
    h_flex()
        .flex_row_dir(cx)
        .w_full()
        .h(px(30.))
        .px(inset::CONTROL)
        .items_center()
        .text_size(sp(11.5))
        .font_semibold()
        .text_color(palette.text_3)
        .child(text)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn items() -> Vec<UploadItem> {
        let make = |user: &str, speed: u64, queue: Option<u64>| UploadItem {
            user: user.into(),
            path: format!("a\\{user}.mp3"),
            size: 10,
            sent: 1,
            speed,
            queue,
        };
        vec![
            make("slow", 10, None),
            make("fast", 900, None),
            make("later", 0, Some(5)),
            make("next", 0, Some(1)),
        ]
    }

    #[test]
    fn uploads_sort_by_speed_and_queue_position() {
        let uploads = items();
        let by_speed = upload_order(&uploads, UploadSort::Speed, false);
        assert_eq!(uploads[by_speed[0]].user, "fast");
        let by_queue = upload_order(&uploads, UploadSort::Queue, true);
        let queued: Vec<&str> = by_queue
            .iter()
            .map(|at| uploads[*at].user.as_str())
            .collect();
        let first_queued = queued.iter().position(|user| *user == "next");
        let second_queued = queued.iter().position(|user| *user == "later");
        assert!(first_queued < second_queued);
    }

    #[test]
    fn transfer_rows_group_uploads_and_downloads_under_headings() {
        let uploads = items();
        let downloads = vec![DownloadItem {
            user: "bob".into(),
            path: "x\\y.mp3".into(),
            phase: Phase::Queued,
            queue: Some(3),
        }];
        let rows = transfer_rows(&uploads, &downloads, UploadSort::Name, true);
        assert_eq!(rows.first(), Some(&TransferRow::UploadsHeading));
        assert_eq!(rows.len(), 1 + 4 + 1 + 1);
        assert_eq!(rows.last(), Some(&TransferRow::Download(0)));
        assert!(transfer_rows(&[], &[], UploadSort::Speed, false).is_empty());
    }

    #[test]
    fn download_rows_name_the_user_and_path_from_the_link() {
        let status: Status = serde_json::from_value(json!({
            "downloads": [{"uri": "slsk://bob/Music/a%20b.mp3", "phase": "offline", "queuePosition": null}],
        }))
        .unwrap();
        let rows = download_rows(&status);
        assert_eq!(rows[0].user, "bob");
        assert_eq!(rows[0].path, "Music\\a b.mp3");
        assert_eq!(rows[0].phase, Phase::Offline);
    }
}
