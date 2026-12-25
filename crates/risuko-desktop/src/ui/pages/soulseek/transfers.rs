use std::ops::Range;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::native_menu::NativeMenu;
use gpui_kit::component::{h_flex, StyledExt as _};
use gpui_kit::{
    div, px, uniform_list, AnyElement, App, Context, IntoElement, ParentElement as _, Styled as _,
    TestSupportExt as _, Window,
};
use risuko_core::i18n::{ltr_value, I18n};
use risuko_core::slsk_view::{Download, Phase, Status, Upload};
use risuko_core::utils::format::bytes_to_size;

use super::acts::Act;
use super::model::base_name;
use super::row::{entry, mark, numbered, texts, Look};
use super::SoulseekPage;
use crate::ui::kit::{empty, menu_button, toast, Btn, TextStyle as _};
use crate::ui::shared::{i18n, tr, AskCore as _};
use crate::ui::spacing::{inset, page_inset};
use crate::ui::theme::Palette;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum UploadSort {
    #[default]
    Speed,
    Queue,
    User,
    Name,
}

impl UploadSort {
    const ALL: [UploadSort; 4] = [
        UploadSort::Speed,
        UploadSort::Queue,
        UploadSort::User,
        UploadSort::Name,
    ];

    fn label(self) -> &'static str {
        match self {
            UploadSort::Speed => "app.soulseek-sort-speed",
            UploadSort::Queue => "app.soulseek-sort-queue",
            UploadSort::User => "app.soulseek-sort-user",
            UploadSort::Name => "app.soulseek-sort-name",
        }
    }

    fn sort(self, uploads: &mut [Upload], is_ascending: bool) {
        uploads.sort_by_cached_key(|upload| {
            (upload.username.to_lowercase(), upload.path.to_lowercase())
        });
        uploads.sort_by(|x, y| {
            let ordering = match self {
                UploadSort::Speed => x.speed.cmp(&y.speed),
                // Running uploads have no place and count as ahead of the queue
                UploadSort::Queue => x.queue_position.cmp(&y.queue_position),
                UploadSort::User => x.username.to_lowercase().cmp(&y.username.to_lowercase()),
                UploadSort::Name => base_name(&x.path)
                    .to_lowercase()
                    .cmp(&base_name(&y.path).to_lowercase()),
            };
            if is_ascending {
                ordering
            } else {
                ordering.reverse()
            }
        });
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Waiting {
    user: String,
    path: String,
    phase: Phase,
    queue: Option<u64>,
}

fn rank(phase: Phase) -> u8 {
    match phase {
        Phase::Transferring => 0,
        Phase::Queued => 1,
        Phase::Connecting => 2,
        Phase::Retrying => 3,
        Phase::Unreachable => 4,
        Phase::Offline => 5,
    }
}

pub fn waiting(downloads: &[Download]) -> Vec<Waiting> {
    let mut rows: Vec<Waiting> = downloads
        .iter()
        .filter_map(|download| {
            let (user, path) = risuko_core::slsk_ops::describe(&download.uri)?;
            Some(Waiting {
                user,
                path,
                phase: download.phase,
                queue: download.queue_position,
            })
        })
        .collect();
    rows.sort_by_cached_key(|row| {
        (
            rank(row.phase),
            row.queue.unwrap_or(u64::MAX),
            row.user.to_lowercase(),
            row.path.to_lowercase(),
        )
    });
    rows
}

#[derive(Default)]
pub struct Transfers {
    pub sort: UploadSort,
    pub is_ascending: bool,
    pub downloads: Vec<Waiting>,
}

impl Transfers {
    pub fn arrange(&self, status: &mut Status) {
        self.sort.sort(&mut status.uploads, self.is_ascending);
    }
}

#[derive(Clone, Copy)]
enum Line {
    Heading(&'static str),
    Upload(usize),
    Download(usize),
}

fn line(at: usize, uploads: usize, downloads: usize) -> Option<Line> {
    let above = if uploads == 0 { 0 } else { uploads + 1 };
    if at < above {
        return Some(match at.checked_sub(1) {
            None => Line::Heading("app.soulseek-uploads"),
            Some(upload) => Line::Upload(upload),
        });
    }
    match (at - above).checked_sub(1) {
        None if downloads > 0 => Some(Line::Heading("app.soulseek-downloads")),
        Some(download) if download < downloads => Some(Line::Download(download)),
        None | Some(_) => None,
    }
}

fn phase_text(row: &Waiting, t: &I18n) -> String {
    match (row.phase, row.queue) {
        (Phase::Queued, Some(place)) => {
            let place = place.to_string();
            t.t_args("app.soulseek-upload-queued", &[("place", &place)])
        }
        (Phase::Queued, None) => t.t("app.soulseek-phase-queued"),
        (Phase::Transferring, _) => t.t("app.soulseek-phase-transferring"),
        (Phase::Unreachable, _) => t.t("app.soulseek-phase-unreachable"),
        (Phase::Offline, _) => t.t("app.soulseek-phase-offline"),
        (Phase::Retrying, _) => t.t("app.soulseek-phase-retrying"),
        (Phase::Connecting, _) => t.t("app.soulseek-phase-connecting"),
    }
}

fn upload_text(upload: &Upload, t: &I18n) -> String {
    let ltr = |text: String| ltr_value(t.locale(), &text);
    let mut parts = vec![upload.username.clone()];
    if let Some(place) = upload.queue_position {
        let place = place.to_string();
        parts.push(t.t_args("app.soulseek-upload-queued", &[("place", &place)]));
    } else {
        let done = upload.sent.saturating_mul(100);
        let percent = done.checked_div(upload.size).unwrap_or(0).to_string();
        parts.push(ltr(
            t.t_args("app.soulseek-upload-active", &[("percent", &percent)])
        ));
        if upload.speed > 0 {
            parts.push(ltr(format!("{}/s", bytes_to_size(upload.speed))));
        }
    }
    parts.push(ltr(bytes_to_size(upload.size)));
    parts.join(" · ")
}

fn heading(key: &str, cx: &App) -> AnyElement {
    let p = Palette::current(cx);
    h_flex()
        .flex_row_dir(cx)
        .w_full()
        .h(px(super::row::ROW_HEIGHT))
        .px(inset::CONTROL)
        .items_end()
        .pb(inset::CONTROL)
        .note(&p)
        .font_semibold()
        .child(tr(key, cx))
        .into_any_element()
}

impl SoulseekPage {
    pub(super) fn sort_uploads(&mut self, sort: UploadSort, cx: &mut Context<Self>) {
        self.transfers.sort = sort;
        self.transfers.is_ascending = sort != UploadSort::Speed;
        self.rearrange(cx);
    }

    fn rearrange(&mut self, cx: &mut Context<Self>) {
        if let Some(status) = &mut self.status {
            self.transfers.arrange(status);
        }
        cx.notify();
    }

    pub(super) fn transfer_tools(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let uploads = self
            .status
            .as_ref()
            .map_or(0, |status| status.uploads.len());
        if uploads < 2 {
            return Vec::new();
        }
        let t = i18n(cx);
        let sort = self.transfers.sort;
        let label = t.t_args("app.soulseek-sort-by", &[("key", &t.t(sort.label()))]);
        let focus = self.focus.clone();
        let button = Btn::new("slsk-up-sort", label).quiet().small();
        let by = menu_button(button, move |window, cx| {
            focus.focus(window, cx);
            let t = i18n(cx);
            UploadSort::ALL
                .iter()
                .fold(NativeMenu::new(), |menu, &key| {
                    let act = Box::new(Act::SortUploads(key));
                    menu.menu_with_check(t.t(key.label()), key == sort, act)
                })
        });
        let direction =
            super::search::direction_button("slsk-up-dir", self.transfers.is_ascending, cx)
                .on_click(cx.listener(|page, _, _, cx| {
                    page.transfers.is_ascending = !page.transfers.is_ascending;
                    page.rearrange(cx);
                }));
        vec![by.into_any_element(), direction.into_any_element()]
    }

    fn cancel_upload(
        &mut self,
        user: String,
        path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = user.clone();
        cx.ask(
            window,
            move |core| async move { core.slsk_cancel_upload(&name, &path).await },
            move |page, was_running, window, cx| {
                let t = i18n(cx);
                if was_running {
                    let text = t.t_args("app.soulseek-upload-cancelled", &[("user", &user)]);
                    toast::success(text, window, cx);
                } else {
                    toast::info(t.t("app.soulseek-upload-gone"), window, cx);
                }
                page.ask_status(window, cx);
            },
        );
    }

    fn transfer_line(&self, at: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let status = self.status.as_ref()?;
        let downloads = &self.transfers.downloads;
        let t = i18n(cx);
        match line(at, status.uploads.len(), downloads.len())? {
            Line::Heading(key) => Some(heading(key, cx)),
            Line::Upload(at) => {
                let upload = status.uploads.get(at)?;
                let name = base_name(&upload.path).to_string();
                let (user, path) = (upload.username.clone(), upload.path.clone());
                let label = t.t("app.soulseek-upload-cancel");
                let cancel = Btn::icon(numbered("slsk-upx", at), IconName::X, label)
                    .danger()
                    .on_click(cx.listener(move |page, _, window, cx| {
                        page.cancel_upload(user.clone(), path.clone(), window, cx);
                    }));
                let look = Look::tall(0, false, false);
                let row = entry(numbered("slsk-up", at), name.clone(), look, cx)
                    .child(mark(IconName::ArrowUp, cx))
                    .child(texts(name, upload_text(upload, &t), cx))
                    .child(cancel);
                Some(row.test_support().into_any_element())
            }
            Line::Download(at) => {
                let waiting = downloads.get(at)?;
                let name = base_name(&waiting.path).to_string();
                let note = format!("{} · {}", waiting.user, phase_text(waiting, &t));
                let look = Look::tall(0, false, false);
                let row = entry(numbered("slsk-dl", at), name.clone(), look, cx)
                    .child(mark(IconName::ArrowDown, cx))
                    .child(texts(name, note, cx));
                Some(row.test_support().into_any_element())
            }
        }
    }

    pub(super) fn transfers_tab(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let uploads = self
            .status
            .as_ref()
            .map_or(0, |status| status.uploads.len());
        let downloads = self.transfers.downloads.len();
        let count = [uploads, downloads]
            .into_iter()
            .filter(|count| *count > 0)
            .map(|count| count + 1)
            .sum();
        if count == 0 {
            let text = tr("app.soulseek-transfers-empty", cx);
            return empty(IconName::Inbox, text, None, cx).into_any_element();
        }
        let list = uniform_list(
            "slsk-transfers",
            count,
            cx.processor(|page, range: Range<usize>, _, cx| {
                range.filter_map(|at| page.transfer_line(at, cx)).collect()
            }),
        )
        .size_full();
        div()
            .flex_1()
            .min_h_0()
            .px(page_inset(window) - inset::CONTROL)
            .child(list)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn transfers_sort_and_name_the_user_behind_a_link() {
        let upload = |user: &str, speed: u64, queue: Option<u64>| {
            json!({"username": user, "path": "a\\b.mp3", "size": 10, "sent": 1,
                "speed": speed, "queuePosition": queue})
        };
        let mut status: Status = serde_json::from_value(json!({
            "uploads": [upload("later", 0, Some(5)), upload("fast", 900, None),
                upload("next", 0, Some(1))],
            "downloads": [{"uri": "slsk://bob/Music/a%20b.mp3", "phase": "offline",
                "queuePosition": null}],
        }))
        .expect("status");
        let names = |status: &Status| {
            let uploads = status.uploads.iter();
            uploads.map(|u| u.username.clone()).collect::<Vec<_>>()
        };
        UploadSort::Speed.sort(&mut status.uploads, false);
        assert_eq!(names(&status)[0], "fast");
        UploadSort::Queue.sort(&mut status.uploads, true);
        assert_eq!(names(&status), ["fast", "next", "later"]);
        let rows = waiting(&status.downloads);
        let shape: Vec<_> = (0..)
            .map_while(|at| line(at, 1, 1))
            .map(|line| match line {
                Line::Heading(_) => 'h',
                Line::Upload(_) => 'u',
                Line::Download(_) => 'd',
            })
            .collect();
        assert_eq!(shape, ['h', 'u', 'h', 'd']);
        assert!(line(0, 0, 0).is_none());
        assert_eq!(
            (rows[0].user.as_str(), rows[0].path.as_str()),
            ("bob", "Music\\a b.mp3")
        );
    }
}
