use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::input::{Enter as InputEnter, InputState};
use gpui_kit::component::select::SelectState;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{h_flex, v_flex, Disableable as _, Icon, IndexPath, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, AnyElement, App, AppContext as _, Context, Div, Entity, InteractiveElement as _,
    IntoElement, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
};
use risuko_core::i18n::I18n;
use risuko_core::parsers::mirrors::is_mirror_url;
use risuko_core::utils::format::bytes_to_size;
use serde_json::Value;

use crate::ui::motion::{directional_icon, mo_enter, EnterPreset};
use crate::ui::paragraph::paragraph;
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{mono_font_family, sp, RisukoPalette};
use crate::ui::widgets::{loading_overlay, pill_badge, BtnSize, IconBtn, UiBtn};
use crate::ui::{control_input, control_select, input_is_composing, Choice};

use super::torrent_tree::{render_flat_file_selector, render_torrent_preview, FilePreview};
use super::{AddTaskView, FileBatchKind};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ItemStatus {
    Pending,
    Submitting,
    Failed,
}

#[derive(Clone, PartialEq, Eq)]
pub enum MediaInfoState {
    Idle,
    Loading,
    Ready,
    Error(String),
}

pub struct MediaPicker {
    pub is_media: bool,
    pub force_ytdlp: bool,
    pub state: MediaInfoState,
    pub title: String,
    pub format_select: Option<Entity<SelectState<Vec<Choice<String>>>>>,
}

impl MediaPicker {
    pub fn new(is_media: bool) -> Self {
        Self {
            is_media,
            force_ytdlp: false,
            state: MediaInfoState::Idle,
            title: String::new(),
            format_select: None,
        }
    }

    pub fn active(&self) -> bool {
        self.is_media || self.force_ytdlp
    }

    pub fn selected_format_id(&self, cx: &App) -> Option<String> {
        self.format_select
            .as_ref()
            .and_then(|s| s.read(cx).selected_value())
            .filter(|v| !v.is_empty())
            .cloned()
    }

    pub fn reset_formats(&mut self) {
        self.state = MediaInfoState::Idle;
        self.title.clear();
        self.format_select = None;
    }

    pub fn apply_media_info(
        &mut self,
        info: &Value,
        t: &I18n,
        window: &mut Window,
        cx: &mut Context<AddTaskView>,
    ) {
        self.state = MediaInfoState::Ready;
        self.title = info
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let raw_formats = info
            .get("formats")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let all_audio = !raw_formats.is_empty()
            && raw_formats.iter().all(|f| {
                f.get("audio_only")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            });
        let mut choices = vec![Choice(t.t("task.media-format-auto"), String::new())];
        for f in &raw_formats {
            let audio_only = f
                .get("audio_only")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if audio_only && !all_audio {
                continue;
            }
            let Some(fid) = f
                .get("format_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            choices.push(Choice(describe_media_format(f), fid.to_string()));
        }
        if choices.len() > 1 {
            let sel =
                cx.new(|cx| SelectState::new(choices, Some(IndexPath::default()), window, cx));
            cx.observe(&sel, |_, _, cx| cx.notify()).detach();
            self.format_select = Some(sel);
        } else {
            self.format_select = None;
        }
    }
}

fn describe_media_format(f: &Value) -> String {
    let mut parts = Vec::new();
    let audio_only = f
        .get("audio_only")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if audio_only {
        parts.push("Audio".to_string());
        if let Some(abr) = f.get("abr").and_then(Value::as_f64).filter(|&v| v > 0.0) {
            parts.push(format!("{}kbps", abr.round() as u64));
        }
    } else {
        let res = f
            .get("resolution")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("video");
        parts.push(res.to_string());
        if let Some(fps) = f.get("fps").and_then(Value::as_f64).filter(|&v| v > 0.0) {
            parts.push(format!("{}fps", fps.round() as u64));
        }
        if f.get("video_only")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            parts.push("video-only".to_string());
        }
    }
    if let Some(ext) = f
        .get("ext")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        parts.push(ext.to_string());
    }
    let size = f
        .get("filesize")
        .or_else(|| f.get("filesize_approx"))
        .and_then(Value::as_u64)
        .filter(|&v| v > 0);
    if let Some(sz) = size {
        parts.push(bytes_to_size(sz));
    }
    parts.join(" · ")
}

pub enum QueuedKind {
    Uri {
        uri: String,
        out: Option<String>,
        mirrors: Vec<String>,
        mirror_input: Entity<InputState>,
        media: MediaPicker,
    },
    Magnet {
        uri: String,
        out: Option<String>,
        resolving: bool,
        resolve_error: Option<String>,
        preview: FilePreview,
    },
    File {
        path: String,
        file_kind: FileBatchKind,
        preview: FilePreview,
    },
}

pub struct QueuedItem {
    pub id: u64,
    pub label: String,
    pub expanded: bool,
    pub status: ItemStatus,
    pub error: Option<String>,
    pub kind: QueuedKind,
}

fn can_offer_ytdlp(uri: &str, is_media: bool) -> bool {
    if is_media {
        return false;
    }
    let lower = uri.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

fn render_force_ytdlp_row(
    item_id: u64,
    force: bool,
    busy: bool,
    t: &I18n,
    palette: RisukoPalette,
    cx: &mut Context<AddTaskView>,
) -> Div {
    h_flex()
        .flex_row_dir(cx)
        .items_center()
        .justify_between()
        .gap(gap::PEER)
        .px(inset::WELL)
        .py(inset::CONTROL)
        .rounded(px(6.))
        .border_1()
        .border_color(palette.border)
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(gap::BOUND)
                .child(
                    div()
                        .text_size(sp(11.5))
                        .font_medium()
                        .text_color(palette.text_1)
                        .child(t.t("task.media-force-ytdlp")),
                )
                .child(
                    div()
                        .text_size(sp(10.5))
                        .text_color(palette.text_3)
                        .child(paragraph(t.t("task.media-force-ytdlp-tips"))),
                ),
        )
        .child(
            Switch::new(SharedString::from(format!("add-ytdlp-{item_id}")))
                .checked(force)
                .disabled(busy)
                .on_click(cx.listener(move |this, val: &bool, _, cx| {
                    this.toggle_force_ytdlp(item_id, *val, cx);
                })),
        )
}

fn render_media_picker(
    item_id: u64,
    media: &MediaPicker,
    busy: bool,
    t: &I18n,
    palette: RisukoPalette,
    cx: &mut Context<AddTaskView>,
) -> Div {
    let is_loading = media.state == MediaInfoState::Loading;
    let is_ready = media.state == MediaInfoState::Ready;
    let err_msg = match &media.state {
        MediaInfoState::Error(msg) => Some(msg.clone()),
        MediaInfoState::Idle | MediaInfoState::Loading | MediaInfoState::Ready => None,
    };
    let picker_card = v_flex()
        .gap(gap::PEER)
        .px(inset::WELL)
        .py(inset::CONTROL)
        .rounded(px(6.))
        .border_1()
        .border_color(palette.border)
        .child(
            h_flex()
                .flex_row_dir(cx)
                .items_center()
                .justify_between()
                .gap(gap::PEER)
                .child(
                    h_flex()
                        .flex_row_dir(cx)
                        .items_center()
                        .gap(gap::BOUND)
                        .child(
                            Icon::new(IconName::Video)
                                .size(px(13.))
                                .text_color(palette.text_3),
                        )
                        .child(
                            div()
                                .text_size(sp(11.5))
                                .font_medium()
                                .text_color(palette.text_1)
                                .child(t.t("task.media-format-picker")),
                        ),
                )
                .child(if is_loading {
                    div()
                        .text_size(sp(11.))
                        .text_color(palette.text_3)
                        .child(t.t("task.media-format-loading"))
                        .into_any_element()
                } else {
                    UiBtn::new(
                        SharedString::from(format!("add-media-fetch-{item_id}")),
                        t.t(if is_ready {
                            "task.media-format-refresh"
                        } else {
                            "task.media-format-fetch"
                        }),
                    )
                    .size(BtnSize::Xs)
                    .disabled(busy)
                    .on_click(cx.listener(move |this, _, w, cx| {
                        this.fetch_media_formats(item_id, w, cx);
                    }))
                    .render(palette, cx)
                }),
        )
        .when_some(err_msg, |col, msg| {
            col.child(
                div()
                    .text_size(sp(11.))
                    .text_color(palette.danger)
                    .child(paragraph(msg)),
            )
        })
        .when(!media.title.is_empty(), |col| {
            col.child(
                div()
                    .truncate()
                    .text_size(sp(11.))
                    .text_color(palette.text_3)
                    .child(media.title.clone()),
            )
        })
        .child(match &media.format_select {
            Some(sel) => control_select(sel).disabled(busy).into_any_element(),
            None => div()
                .text_size(sp(11.))
                .text_color(palette.text_3)
                .child(t.t("task.media-format-hint"))
                .into_any_element(),
        });

    v_flex()
        .gap(gap::PEER)
        .pt(gap::PEER)
        .when(!media.is_media, |col| {
            col.child(render_force_ytdlp_row(
                item_id,
                media.force_ytdlp,
                busy,
                t,
                palette,
                cx,
            ))
        })
        .child(picker_card)
}

struct PlainUriSpec<'a> {
    item_id: u64,
    uri: &'a str,
    mirrors: &'a [String],
    mirror_input: &'a Entity<InputState>,
    media: &'a MediaPicker,
    busy: bool,
}

fn render_mirrors_panel(
    spec: &PlainUriSpec<'_>,
    t: &I18n,
    palette: RisukoPalette,
    cx: &mut Context<AddTaskView>,
) -> Div {
    let item_id = spec.item_id;
    let cand = spec.mirror_input.read(cx).value().trim().to_string();
    let can_add = !spec.busy
        && is_mirror_url(&cand)
        && !spec.uri.trim().eq_ignore_ascii_case(&cand)
        && !spec
            .mirrors
            .iter()
            .any(|m| m.trim().eq_ignore_ascii_case(&cand));
    let mut mirror_rows = v_flex().gap(gap::BOUND);
    for (m_idx, m) in spec.mirrors.iter().enumerate() {
        mirror_rows = mirror_rows.child(
            h_flex()
                .flex_row_dir(cx)
                .items_center()
                .justify_between()
                .gap(gap::PEER)
                .text_size(sp(11.))
                .text_color(palette.text_1)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(mono_font_family())
                        .child(m.clone()),
                )
                .child(
                    IconBtn::new(
                        SharedString::from(format!("add-rm-mirror-{item_id}-{m_idx}")),
                        IconName::X,
                    )
                    .size_px(18., 11.)
                    .tooltip(t.t("task.mirror-remove"))
                    .disabled(spec.busy)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.remove_item_mirror(item_id, m_idx, cx);
                    }))
                    .render(palette),
                ),
        );
    }
    v_flex()
        .gap(gap::PEER)
        .p(inset::CONTROL)
        .rounded(px(6.))
        .border_1()
        .border_color(palette.border)
        .child(
            div()
                .text_size(sp(10.5))
                .text_color(palette.text_3)
                .child(paragraph(t.t("task.mirror-hint"))),
        )
        .when(!spec.mirrors.is_empty(), |col| col.child(mirror_rows))
        .child(
            h_flex()
                .flex_row_dir(cx)
                .gap(gap::PEER)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .on_action(cx.listener(move |this, ev: &InputEnter, w, cx| {
                            if !ev.secondary && !ev.shift && !input_is_composing(w, cx) {
                                cx.stop_propagation();
                                this.add_mirror(item_id, w, cx);
                            }
                        }))
                        .child(
                            control_input(spec.mirror_input, palette, cx)
                                .font_family(mono_font_family())
                                .disabled(spec.busy),
                        ),
                )
                .child(
                    UiBtn::new(
                        SharedString::from(format!("add-mirror-btn-{item_id}")),
                        t.t("task.mirror-add"),
                    )
                    .size(BtnSize::Sm)
                    .height_px(34.)
                    .disabled(!can_add)
                    .on_click(cx.listener(move |this, _, w, cx| this.add_mirror(item_id, w, cx)))
                    .render(palette, cx),
                ),
        )
}

fn render_plain_uri_body(
    spec: &PlainUriSpec<'_>,
    t: &I18n,
    palette: RisukoPalette,
    cx: &mut Context<AddTaskView>,
) -> Div {
    v_flex().gap(gap::PEER).pt(gap::PEER).child(
        v_flex()
            .gap(gap::PEER)
            .p(inset::CONTROL)
            .rounded(px(6.))
            .border_1()
            .border_color(palette.border)
            .child(
                div()
                    .font_family(mono_font_family())
                    .text_size(sp(11.))
                    .text_color(palette.text_2)
                    .child(spec.uri.to_string()),
            )
            .child(
                div()
                    .text_size(sp(11.))
                    .text_color(palette.text_3)
                    .child(paragraph(t.t("task.batch-uri-body"))),
            )
            .child(render_mirrors_panel(spec, t, palette, cx))
            .when(can_offer_ytdlp(spec.uri, spec.media.is_media), |col| {
                col.child(render_force_ytdlp_row(
                    spec.item_id,
                    spec.media.force_ytdlp,
                    spec.busy,
                    t,
                    palette,
                    cx,
                ))
            }),
    )
}

fn localize_magnet_error(raw: &str, t: &I18n) -> String {
    if raw.contains("Timed out") {
        t.t("task.resolve-magnet-timeout")
    } else if raw.contains("piece layers unavailable") {
        t.t("task.resolve-magnet-no-piece-layers")
    } else {
        t.t("task.resolve-magnet-error")
    }
}

fn render_magnet_body(
    item_id: u64,
    resolving: bool,
    resolve_error: Option<&str>,
    preview: &FilePreview,
    t: &I18n,
    palette: RisukoPalette,
    cx: &mut Context<AddTaskView>,
) -> Div {
    v_flex()
        .relative()
        .min_h(px(54.))
        .gap(gap::PEER)
        .pt(gap::PEER)
        .when_some(resolve_error, |col, err| {
            col.child(
                h_flex()
                    .flex_row_dir(cx)
                    .items_center()
                    .gap(gap::PEER)
                    .px(inset::CONTROL)
                    .py(inset::CONTROL)
                    .rounded(px(6.))
                    .border_1()
                    .border_color(palette.border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(sp(11.5))
                            .text_color(palette.text_2)
                            .child(paragraph(localize_magnet_error(err, t))),
                    )
                    .child(
                        UiBtn::new(
                            SharedString::from(format!("add-resolve-magnet-{item_id}")),
                            t.t("task.resolve-magnet-retry"),
                        )
                        .size(BtnSize::Xs)
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.resolve_magnet(item_id, w, cx);
                        }))
                        .render(palette, cx),
                    ),
            )
        })
        .child(render_flat_file_selector(
            item_id,
            "add-mfile",
            preview,
            t,
            palette,
            cx,
        ))
        .when_some(
            loading_overlay(
                resolving,
                Some(t.t("task.loading-resolve-magnet").into()),
                "add-magnet-loading",
                cx,
            ),
            |col, ov| col.child(ov),
        )
}

fn render_item_body(
    item: &QueuedItem,
    busy: bool,
    t: &I18n,
    palette: RisukoPalette,
    cx: &mut Context<AddTaskView>,
) -> Div {
    let item_id = item.id;
    match &item.kind {
        QueuedKind::Uri {
            uri,
            mirrors,
            mirror_input,
            media,
            ..
        } => {
            if media.active() {
                render_media_picker(item_id, media, busy, t, palette, cx)
            } else {
                let spec = PlainUriSpec {
                    item_id,
                    uri,
                    mirrors,
                    mirror_input,
                    media,
                    busy,
                };
                render_plain_uri_body(&spec, t, palette, cx)
            }
        }
        QueuedKind::Magnet {
            resolving,
            resolve_error,
            preview,
            ..
        } => render_magnet_body(
            item_id,
            *resolving,
            resolve_error.as_deref(),
            preview,
            t,
            palette,
            cx,
        ),
        QueuedKind::File {
            path,
            file_kind,
            preview,
        } => {
            if *file_kind == FileBatchKind::Torrent {
                v_flex()
                    .relative()
                    .pt(gap::PEER)
                    .child(render_torrent_preview(
                        item_id, path, preview, t, palette, cx,
                    ))
                    .when_some(
                        loading_overlay(
                            preview.loading,
                            Some(t.t("task.loading-resolve-torrent").into()),
                            "add-torrent-loading",
                            cx,
                        ),
                        |col, ov| col.child(ov),
                    )
            } else {
                v_flex().pt(gap::PEER).child(
                    div()
                        .p(inset::CONTROL)
                        .rounded(px(6.))
                        .border_1()
                        .border_color(palette.border)
                        .font_family(mono_font_family())
                        .text_size(sp(11.))
                        .text_color(palette.text_2)
                        .child(path.clone()),
                )
            }
        }
    }
}

fn render_item_header(
    idx: usize,
    item: &QueuedItem,
    busy: bool,
    t: &I18n,
    palette: RisukoPalette,
    cx: &mut Context<AddTaskView>,
) -> Div {
    let item_id = item.id;
    let (icon, mirror_count) = match &item.kind {
        QueuedKind::Uri { media, mirrors, .. } => (
            if media.active() {
                IconName::Video
            } else {
                IconName::Link
            },
            if media.active() { 0 } else { mirrors.len() },
        ),
        QueuedKind::Magnet { .. } => (IconName::Magnet, 0),
        QueuedKind::File { .. } => (IconName::Archive, 0),
    };
    let status_chip = match item.status {
        ItemStatus::Pending => None,
        ItemStatus::Submitting => Some(pill_badge(
            t.t("task.loading-add-task"),
            palette.text_2,
            palette.surface_2,
        )),
        ItemStatus::Failed => Some(pill_badge("!", palette.danger, palette.danger_soft)),
    };

    h_flex()
        .flex_row_dir(cx)
        .items_center()
        .justify_between()
        .gap(gap::PEER)
        .child(
            h_flex()
                .id(SharedString::from(format!("add-toggle-item-{idx}")))
                .flex_row_dir(cx)
                .flex_1()
                .min_w_0()
                .gap(gap::PEER)
                .items_center()
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(it) = this.items.iter_mut().find(|it| it.id == item_id) {
                        it.expanded = !it.expanded;
                        cx.notify();
                    }
                }))
                .child(Icon::new(icon).size(px(13.)).text_color(palette.text_3))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(sp(12.5))
                        .font_medium()
                        .text_color(palette.text_1)
                        .child(item.label.clone()),
                )
                .when(mirror_count > 0, |row| {
                    row.child(pill_badge(
                        t.t_args(
                            "task.mirror-sources",
                            &[("count", &(mirror_count + 1).to_string())],
                        ),
                        palette.text_2,
                        palette.surface_2,
                    ))
                })
                .when_some(status_chip, |row, chip| row.child(chip))
                .child(
                    Icon::new(if item.expanded {
                        IconName::ChevronDown
                    } else {
                        directional_icon(IconName::ChevronRight, t.is_rtl())
                    })
                    .size(px(12.))
                    .text_color(palette.text_3),
                )
                .test_support(),
        )
        .child(
            IconBtn::new(
                SharedString::from(format!("add-rm-item-{idx}")),
                IconName::X,
            )
            .size_px(22., 12.)
            .tooltip(t.t("task.batch-remove-item"))
            .danger()
            .disabled(busy)
            .test_support()
            .on_click(cx.listener(move |this, _, w, cx| {
                this.remove_queued_item(item_id, w, cx);
            }))
            .render(palette),
        )
}

pub fn render_queued_item(
    idx: usize,
    item: &QueuedItem,
    busy: bool,
    t: &I18n,
    palette: RisukoPalette,
    cx: &mut Context<AddTaskView>,
) -> AnyElement {
    let header = render_item_header(idx, item, busy, t, palette, cx);
    let body = item
        .expanded
        .then(|| render_item_body(item, busy, t, palette, cx));

    mo_enter(
        v_flex()
            .id(SharedString::from(format!("add-queued-item-{}", item.id)))
            .p(inset::WELL)
            .rounded(px(6.))
            .bg(palette.surface_1)
            .border_1()
            .border_color(if item.error.is_some() {
                palette.danger
            } else {
                palette.border
            })
            .child(header)
            .when_some(body, |c, b| c.child(b))
            .when_some(item.error.clone(), |c, err| {
                c.child(
                    div()
                        .pt(gap::BOUND)
                        .text_size(sp(11.))
                        .text_color(palette.danger)
                        .child(paragraph(err)),
                )
            })
            .test_support(),
        SharedString::from(format!("add-item-enter-{}", item.id)),
        EnterPreset::TabEnter,
        cx,
    )
}
