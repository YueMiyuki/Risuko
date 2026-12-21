use std::ops::Range;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::{
    div, px, uniform_list, AnyElement, Context, Div, IntoElement, ParentElement as _, SharedString,
    Styled as _,
};
use risuko_core::i18n::I18n;
use risuko_core::utils::format::bytes_to_size;
use serde_json::Value;

use crate::ui::soulseek_model::base_name;
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{sp, RisukoPalette};
use crate::ui::widgets::{card_box, chip_btn, IconBtn};

use super::parts::{cell, hint, row_shell, slice_rows};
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
    pub phase: String,
    pub queue: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TransferRow {
    UploadsHeading,
    Upload(usize),
    DownloadsHeading,
    Download(usize),
}

pub(super) fn parse_uploads(status: &Value) -> Vec<UploadItem> {
    status
        .get("uploads")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|upload| {
            Some(UploadItem {
                user: upload.get("username")?.as_str()?.to_string(),
                path: upload.get("path")?.as_str()?.to_string(),
                size: upload.get("size").and_then(Value::as_u64).unwrap_or(0),
                sent: upload.get("sent").and_then(Value::as_u64).unwrap_or(0),
                speed: upload.get("speed").and_then(Value::as_u64).unwrap_or(0),
                queue: upload.get("queuePosition").and_then(Value::as_u64),
            })
        })
        .collect()
}

pub(super) fn parse_downloads(status: &Value) -> Vec<DownloadItem> {
    status
        .get("downloads")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|download| {
            let uri = download.get("uri")?.as_str()?;
            let (user, path) = risuko_core::slsk_ops::describe(uri)?;
            Some(DownloadItem {
                user,
                path,
                phase: download.get("phase")?.as_str()?.to_string(),
                queue: download.get("queuePosition").and_then(Value::as_u64),
            })
        })
        .collect()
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
        if ascending {
            ordering
        } else {
            ordering.reverse()
        }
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
            Some(status) => (parse_uploads(status), parse_downloads(status)),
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
        let direction = if self.upload_ascending {
            IconName::ArrowUpNarrowWide
        } else {
            IconName::ArrowDownNarrowWide
        };
        let bar = h_flex()
            .flex_row_dir(cx)
            .w_full()
            .items_center()
            .justify_end()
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
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.upload_ascending = !this.upload_ascending;
                        this.rebuild_transfers();
                        cx.notify();
                    }))
                    .render(palette),
            );
        let frame = card_box(palette)
            .p(px(0.))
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
            TransferRow::UploadsHeading => heading(t.t("app.soulseek-uploads"), palette),
            TransferRow::DownloadsHeading => heading(t.t("app.soulseek-downloads"), palette),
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
                t.t_args(
                    "app.soulseek-upload-active",
                    &[("percent", &percent.to_string())],
                )
            }
        };
        let speed = if item.queue.is_some() || item.speed == 0 {
            String::new()
        } else {
            format!("{}/s", bytes_to_size(item.speed))
        };
        let (user, path) = (item.user.clone(), item.path.clone());
        row_shell(format!("slsk-up-{at}"), false, palette, cx)
            .child(cell(150., item.user.clone(), false, palette))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(base_name(&item.path).to_string()),
            )
            .child(cell(110., state, true, palette))
            .child(cell(100., speed, true, palette))
            .child(cell(84., bytes_to_size(item.size), true, palette))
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
        let label = match (item.phase.as_str(), item.queue) {
            ("queued", Some(place)) => t.t_args(
                "app.soulseek-upload-queued",
                &[("place", &place.to_string())],
            ),
            ("queued", None) => t.t("app.soulseek-phase-queued"),
            ("transferring", _) => t.t("app.soulseek-phase-transferring"),
            ("unreachable", _) => t.t("app.soulseek-phase-unreachable"),
            ("offline", _) => t.t("app.soulseek-phase-offline"),
            ("retrying", _) => t.t("app.soulseek-phase-retrying"),
            (_, _) => t.t("app.soulseek-phase-connecting"),
        };
        row_shell(format!("slsk-dl-{at}"), false, palette, cx)
            .child(cell(150., item.user.clone(), false, palette))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(base_name(&item.path).to_string()),
            )
            .child(cell(190., label, true, palette))
            .into_any_element()
    }
}

fn heading(text: String, palette: RisukoPalette) -> AnyElement {
    div()
        .w_full()
        .h(px(30.))
        .px(inset::CONTROL)
        .flex()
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
            phase: "queued".into(),
            queue: Some(3),
        }];
        let rows = transfer_rows(&uploads, &downloads, UploadSort::Name, true);
        assert_eq!(rows.first(), Some(&TransferRow::UploadsHeading));
        assert_eq!(rows.len(), 1 + 4 + 1 + 1);
        assert_eq!(rows.last(), Some(&TransferRow::Download(0)));
        assert!(transfer_rows(&[], &[], UploadSort::Speed, false).is_empty());
    }

    #[test]
    fn status_json_parses_into_rows() {
        let status = json!({
            "uploads": [{"username": "u", "path": "a\\b.mp3", "size": 5, "sent": 2, "speed": 7, "queuePosition": null}],
            "downloads": [{"uri": "slsk://bob/Music/a%20b.mp3", "phase": "offline", "queuePosition": null}],
        });
        assert_eq!(parse_uploads(&status)[0].speed, 7);
        let downloads = parse_downloads(&status);
        assert_eq!(downloads[0].user, "bob");
        assert_eq!(downloads[0].path, "Music\\a b.mp3");
    }
}
