use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    canvas, div, fill, point, px, size, App, Bounds, Div, InteractiveElement as _, IntoElement,
    ParentElement as _, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
};
use risuko_core::i18n::I18n;
use risuko_core::tasks::{MirrorView, TaskDetail, TaskState, TaskView, TorrentInfo};
use risuko_core::utils::format::{
    bytes_to_size, format_duration_localized, format_local_datetime, format_speed,
};
use risuko_engine::engine::task::{Ed2kKadTaskStatus, MirrorState};

use super::super::row::error_text;
use crate::ui::frame::reference_of;
use crate::ui::kit::{line_chart, Btn, KeyPress as _, Line, TextStyle as _};
use crate::ui::paragraph::paragraph;
use crate::ui::shared::i18n;
use crate::ui::spacing::{gap, inset, radius};
use crate::ui::system;
use crate::ui::theme::{mono_font_family, sp, tabular_nums, Palette};

const SECONDS: usize = 60;
const CELL: f32 = 9.;
const CELL_GAP: f32 = 3.;

type Act = Box<dyn Fn(&mut Window, &mut App)>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Look {
    Text,
    Code,
    Path,
}

struct Fact {
    id: &'static str,
    label: String,
    value: String,
    look: Look,
    act: Option<Act>,
}

impl Fact {
    fn new(id: &'static str, label: String, value: impl Into<String>) -> Self {
        Self {
            id,
            label,
            value: value.into(),
            look: Look::Text,
            act: None,
        }
    }

    fn code(mut self) -> Self {
        self.look = Look::Code;
        self.copying("share.copied")
    }

    fn path(mut self) -> Self {
        self.look = Look::Path;
        self
    }

    fn copying(self, told: &'static str) -> Self {
        let value = self.value.clone();
        self.on_click(move |window, cx| system::copy(value.clone(), told, window, cx))
    }

    fn on_click(mut self, act: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.act = Some(Box::new(act));
        self
    }

    fn draw(self, label_width: f32, cx: &App) -> impl IntoElement {
        let p = Palette::current(cx);
        let label = format!("{}: {}", self.label, self.value);
        let value = div().flex_1().min_w_0().font_features(tabular_nums());
        let value = match self.look {
            Look::Text => value.child(paragraph(self.value)),
            Look::Code => value
                .font_family(mono_font_family())
                .text_size(sp(11.))
                .child(paragraph(self.value)),
            // The end of a path says the most
            Look::Path => value
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis_start()
                .child(self.value),
        };
        h_flex()
            .id(self.id)
            .flex_row_dir(cx)
            .items_start()
            .gap(gap::GROUP)
            .p(inset::CHIP)
            .mx(-inset::CHIP)
            .text_size(sp(12.))
            .line_height(sp(19.))
            .text_color(p.text_1)
            .child(
                div()
                    .flex_shrink_0()
                    .w(px(label_width))
                    .text_color(p.text_3)
                    .child(paragraph(self.label)),
            )
            .child(value)
            .when_some(self.act, |el, act| {
                el.cursor_pointer()
                    .role(Role::Button)
                    .aria_label(label)
                    .rounded(radius::INNER)
                    .hover(move |s| s.text_color(p.primary))
                    .key_press(&p)
                    .on_click(move |_, window, cx| act(window, cx))
            })
            .test_support()
    }
}

fn speeds(detail: &TaskDetail, cx: &App) -> Option<impl IntoElement> {
    let p = Palette::current(cx);
    let task = &detail.task;
    let mut lines = vec![(
        &detail.download_history,
        p.chart_download,
        task.download_speed,
        "↓",
    )];
    if task.shares {
        lines.insert(
            0,
            (
                &detail.upload_history,
                p.chart_upload,
                task.upload_speed,
                "↑",
            ),
        );
    }
    let peak = lines
        .iter()
        .flat_map(|(values, ..)| values.iter())
        .max()
        .copied();
    let peak = peak.filter(|peak| *peak > 0)?;
    let now = lines.iter().rev().map(|(_, color, speed, arrow)| {
        h_flex()
            .gap(gap::BOUND)
            .child(div().size(px(6.)).rounded_full().bg(*color))
            .child(format!("{arrow} {}", format_speed(*speed)))
    });
    let now: Vec<Div> = now.collect();
    let lines = lines.into_iter().map(|(values, color, ..)| Line {
        values: values.clone(),
        color,
    });
    let scale = div()
        .absolute()
        .top_0()
        .left_0()
        .note(&p)
        .child(format_speed(peak));
    let ago = i18n(cx).t_args(
        "task.task-speed-time-ago",
        &[("seconds", &SECONDS.to_string())],
    );
    Some(
        v_flex()
            .id("detail-speed")
            .w_full()
            .gap(gap::PEER)
            .relative()
            .child(line_chart(lines.collect(), SECONDS, peak, 88., cx))
            .child(scale)
            .child(
                h_flex()
                    .note(&p)
                    .justify_between()
                    .child(ago)
                    .child(h_flex().gap(gap::GROUP).text_color(p.text_2).children(now)),
            )
            .test_support(),
    )
}

fn pieces(percents: &[u8], width: f32, cx: &App) -> Option<impl IntoElement> {
    if percents.is_empty() {
        return None;
    }
    let p = Palette::current(cx);
    let colors: Vec<_> = percents
        .iter()
        .map(|percent| match percent {
            0 => p.fill_hover,
            percent => p.primary.opacity(0.25 + f32::from(*percent) * 0.0075),
        })
        .collect();
    let step = CELL + CELL_GAP;
    let count = colors.len();
    let columns = (((width + CELL_GAP) / step) as usize).max(1);
    // A single line fills the width
    let across = if count <= columns {
        (width + CELL_GAP) / count as f32
    } else {
        step
    };
    Some(
        div()
            .id("detail-pieces")
            .w_full()
            .child(
                canvas(
                    |_, _, _| {},
                    move |area, (), window, _| {
                        for (index, color) in colors.iter().enumerate() {
                            let (column, line) = (index % columns, index / columns);
                            let at = area.origin
                                + point(px(column as f32 * across), px(line as f32 * step));
                            let cell = Bounds::new(at, size(px(across - CELL_GAP), px(CELL)));
                            window.paint_quad(fill(cell, *color).corner_radii(px(2.)));
                        }
                    },
                )
                .w_full()
                .h(px(count.div_ceil(columns) as f32 * step - CELL_GAP)),
            )
            .test_support(),
    )
}

fn kad_text(kad: &Ed2kKadTaskStatus, t: &I18n) -> String {
    let count = |key: &str, count: u32| t.t_args(key, &[("count", &count.to_string())]);
    let state = t.t(&format!("task.ed2k-kad-state-{}", kad.state));
    t.line([
        state,
        count("task.ed2k-kad-sources", kad.discovered_sources),
        count("task.ed2k-kad-nodes", kad.queried_nodes),
    ])
}

fn torrent_facts(torrent: &TorrentInfo, t: &I18n) -> Vec<Fact> {
    let mut facts = Vec::new();
    if let Some(hash) = &torrent.hash {
        facts.push(Fact::new("detail-hash", t.t("task.task-info-hash"), hash).code());
    }
    if let Some(hash) = &torrent.hash_v2 {
        facts.push(Fact::new("detail-hash-v2", t.t("task.task-info-hash-v2"), hash).code());
    }
    if let Some(version) = &torrent.version {
        facts.push(Fact::new(
            "detail-version",
            t.t("task.task-meta-version"),
            version,
        ));
    }
    if torrent.pieces > 0 {
        let size = bytes_to_size(u64::from(torrent.piece_length));
        let value = format!("{} × {size}", torrent.pieces);
        facts.push(Fact::new(
            "detail-piece-count",
            t.t("task.task-num-pieces"),
            value,
        ));
    }
    if let Some(created) = torrent.created_at {
        let when = format_local_datetime(created.unsigned_abs());
        let label = t.t("task.task-bittorrent-creation-date");
        facts.push(Fact::new("detail-created", label, when));
    }
    if let Some(comment) = &torrent.comment {
        let label = t.t("task.task-bittorrent-comment");
        facts.push(Fact::new("detail-comment", label, comment).copying("share.copied"));
    }
    facts
}

fn progress_facts(task: &TaskView, t: &I18n) -> Vec<Fact> {
    let mut facts = Vec::new();
    if let Some(start_at) = task.start_at.filter(|_| task.state == TaskState::Scheduled) {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        let left = start_at.saturating_sub(now.map_or(0, |now| now.as_secs()));
        let left = format_duration_localized(left, t);
        let value = t.t_args("task.starting-after", &[("duration", &left)]);
        facts.push(Fact::new(
            "detail-start",
            t.t("task.schedule-start-at"),
            value,
        ));
    }
    if task.state.is_running() {
        let count = task.connections.to_string();
        facts.push(Fact::new(
            "detail-connections",
            t.t("task.task-connections"),
            count,
        ));
    }
    if task.shares && task.state.is_running() {
        let count = task.seeders.to_string();
        facts.push(Fact::new(
            "detail-seeders",
            t.t("task.task-num-seeders"),
            count,
        ));
    }
    if task.shares {
        let ratio = task.uploaded as f64 / task.total.max(1) as f64;
        let value = t.line([bytes_to_size(task.uploaded), format!("{ratio:.2}")]);
        let label = t.line([t.t("task.task-upload-length"), t.t("task.task-ratio")]);
        facts.push(Fact::new("detail-uploaded", label, value));
    }
    facts
}

fn place_facts(detail: &TaskDetail, t: &I18n) -> Vec<Fact> {
    let task = &detail.task;
    let (path, folder) = (task.path.clone(), task.dir.clone());
    let mut facts = Vec::new();
    if !folder.is_empty() {
        let show = move |window: &mut Window, cx: &mut App| {
            system::reveal(&path, &folder, window, cx);
        };
        let fact = Fact::new("detail-reveal-dir", t.t("task.task-dir"), task.dir.clone());
        facts.push(fact.path().on_click(show));
    }
    if let Some(kad) = &detail.kad {
        let value = kad_text(kad, t);
        facts.push(Fact::new("detail-kad", t.t("task.ed2k-kad-status"), value));
    }
    let protocol = t.t("stats.protocol");
    facts.push(Fact::new("detail-protocol", protocol, task.protocol));
    facts.push(Fact::new("detail-gid", t.t("task.task-gid"), &task.gid).code());
    facts
}

fn problem(task: &TaskView, t: &I18n, cx: &App) -> Option<impl IntoElement> {
    let p = Palette::current(cx);
    let warning = task.warning.as_ref().map(|key| t.t(key));
    let (text, color) = match task.error.as_ref().and_then(|error| error_text(error, t)) {
        Some(text) => (text, p.danger),
        None => (warning?, p.warning),
    };
    let page = task
        .error
        .as_ref()
        .and_then(|error| reference_of(&error.code));
    Some(
        v_flex()
            .id("detail-problem")
            .w_full()
            .items_start()
            .gap(gap::PEER)
            .p(inset::WELL)
            .rounded(radius::CARD)
            .bg(color.opacity(0.1))
            .body(&p)
            .text_size(sp(12.))
            .child(paragraph(text))
            .children(page.map(|page| {
                let label = t.t("task.open-error-code-reference");
                Btn::new("detail-error-ref", label)
                    .with_icon(IconName::ExternalLink)
                    .small()
                    .on_click(move |_, window, cx| system::open_url(&page, window, cx))
            }))
            .test_support(),
    )
}

fn mirror(index: usize, mirror: &MirrorView, t: &I18n, cx: &App) -> impl IntoElement {
    let p = Palette::current(cx);
    let (state, color) = match mirror.state {
        MirrorState::Active => (format_speed(mirror.speed), p.text_2),
        MirrorState::Idle => (t.t("task.mirror-idle"), p.text_3),
        MirrorState::Failing => (t.t("task.mirror-failing"), p.danger),
    };
    let done = (mirror.completed > 0).then(|| bytes_to_size(mirror.completed));
    let count = (mirror.connections > 0).then(|| format!("× {}", mirror.connections));
    let facts = t.line(done.into_iter().chain([state]).chain(count));
    let uri = mirror.uri.clone();
    h_flex()
        .id(SharedString::from(format!("mirror-{index}")))
        .role(Role::Button)
        .aria_label(mirror.label.clone())
        .flex_row_dir(cx)
        .gap(gap::SECTION)
        .p(inset::CHIP)
        .mx(-inset::CHIP)
        .rounded(radius::INNER)
        .key_press(&p)
        .text_size(sp(12.))
        .cursor_pointer()
        .hover(move |s| s.text_color(p.primary))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(mirror.label.clone()),
        )
        .child(
            div()
                .flex_shrink_0()
                .note(&p)
                .text_color(color)
                .child(facts),
        )
        .on_click(move |_, window, cx| {
            system::copy(uri.clone(), "task.copy-link-success", window, cx);
        })
        .test_support()
}

fn section(title: String, cx: &App) -> Div {
    let p = Palette::current(cx);
    v_flex()
        .w_full()
        .child(div().heading(&p).pb(gap::BOUND).child(title))
}

pub fn overview(detail: &TaskDetail, width: f32, cx: &App) -> impl IntoElement {
    let t = i18n(cx);
    let task = &detail.task;
    let mut facts = progress_facts(task, &t);
    facts.extend(place_facts(detail, &t));
    if let Some(torrent) = &detail.torrent {
        facts.extend(torrent_facts(torrent, &t));
    }
    let label_width = (width * 0.3).clamp(96., 160.);
    let mirrors = (detail.mirrors.len() > 1).then(|| {
        let rows = detail.mirrors.iter().enumerate();
        section(t.t("task.edit-mirrors"), cx)
            .children(rows.map(|(index, row)| mirror(index, row, &t, cx)))
    });
    v_flex()
        .w_full()
        .pt(gap::PEER)
        .gap(gap::SECTION)
        .children(problem(task, &t, cx))
        .children(speeds(detail, cx))
        .children(pieces(&detail.pieces, width, cx))
        .children(mirrors)
        .child(
            v_flex()
                .w_full()
                .children(facts.into_iter().map(|fact| fact.draw(label_width, cx))),
        )
}
