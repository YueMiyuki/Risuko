use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, AnyElement, Axis, Context, Div, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, TestSupportExt as _, Window,
};
use risuko_core::i18n::ltr_value;
use risuko_core::tasks::TaskState;
use risuko_core::utils::format::{bytes_to_size, format_duration_localized};
use risuko_core::utils::seeding_rule::{global_seeding_summary, GlobalSeedingKind};
use serde_json::Value;

use super::{patch, EditTask, Tab};
use crate::ui::dialogs::task_options::{pair, Field, Seeding, Values};
use crate::ui::kit::modal::{Dialog, Leave};
use crate::ui::kit::motion::page_slot;
use crate::ui::kit::{
    code_area, labelled, problem, remark, scrolling, text_field, Btn, Sheet, Tabs, TextStyle as _,
};
use crate::ui::paragraph::paragraph;
use crate::ui::shared::{core, i18n, tr};
use crate::ui::spacing::{gap, inset, radius};
use crate::ui::theme::Palette;

// The list of files and the trackers can use more room than a few fields
const BODY_HEIGHT: f32 = 264.;
const TORRENT_BODY_HEIGHT: f32 = 320.;
// Title, name, tabs, warnings, buttons and the margins around the sheet
const AROUND_BODY: f32 = 268.;

fn note(text: String, cx: &Context<EditTask>) -> Div {
    div().note(&Palette::current(cx)).child(paragraph(text))
}

fn warning(text: String, cx: &Context<EditTask>) -> Div {
    let color = Palette::current(cx).warning;
    remark(IconName::TriangleAlert, color, text, cx)
}

// Whether the running task is over a limit of the rule, which stops it on save
fn is_over(facts: &super::Facts, values: &Values) -> bool {
    let ratio = values.ratio();
    let is_over_ratio =
        ratio > 0. && facts.total > 0 && facts.uploaded as f64 / facts.total as f64 >= ratio;
    let minutes = values.minutes();
    is_over_ratio || minutes > 0 && facts.seeding_ms >= minutes.saturating_mul(60_000)
}

impl EditTask {
    fn tabs(&self) -> Vec<(Tab, &'static str, &'static str)> {
        let general = (Tab::General, "edit-tab-General", "task.edit-tab-general");
        let network = (Tab::Network, "edit-tab-Network", "task.edit-tab-network");
        let mut tabs = if self.facts.is_torrent {
            let trackers = (Tab::Trackers, "edit-tab-Trackers", "task.edit-tab-trackers");
            let files = (Tab::Files, "edit-tab-Files", "task.detail-tab-files");
            let mut tabs = vec![trackers];
            tabs.extend(self.files.is_some().then_some(files));
            tabs.extend([general, network]);
            tabs
        } else {
            let sources = (Tab::Sources, "edit-tab-Sources", "task.edit-tab-sources");
            vec![general, sources, network]
        };
        let seeding = (Tab::Seeding, "edit-tab-Seeding", "task.edit-tab-seeding");
        tabs.extend(self.facts.shares.then_some(seeding));
        tabs
    }

    fn general(&mut self, cx: &mut Context<Self>) -> Div {
        let is_torrent = self.facts.is_torrent;
        let shares = self.facts.shares;
        let place = (!is_torrent).then(|| {
            let name = div()
                .id("edit-out")
                .child(text_field(&self.name, cx))
                .test_support();
            v_flex()
                .gap(gap::GROUP)
                .child(labelled(tr("task.task-out", cx), name, cx))
                .child(labelled(tr("task.task-dir", cx), self.folder.clone(), cx))
        });
        let fields = self.options.update(cx, |form, cx| {
            let mut fields = v_flex().gap(gap::GROUP);
            let down = form.field(Field::DownloadLimit, cx);
            if !is_torrent {
                let connections = form.field(Field::Connections, cx);
                fields = fields.child(pair(connections, down, cx));
                if shares {
                    fields = fields.child(form.field(Field::UploadLimit, cx));
                }
                return fields.child(form.field(Field::Checksum, cx));
            }
            let up = form.field(Field::UploadLimit, cx);
            fields.child(pair(down, up, cx))
        });
        v_flex().gap(gap::GROUP).children(place).child(fields)
    }

    fn mirror_row(&self, index: usize, mirror: &str, cx: &mut Context<Self>) -> AnyElement {
        let p = Palette::current(cx);
        let remove = Btn::icon(
            SharedString::from(format!("edit-rm-mirror-{index}")),
            IconName::X,
            tr("task.mirror-remove", cx),
        )
        .small()
        .on_click(cx.listener(move |dialog, _, _, cx| {
            if index < dialog.mirrors.len() {
                dialog.mirrors.remove(index);
                cx.notify();
            }
        }));
        h_flex()
            .flex_row_dir(cx)
            .gap(gap::PEER)
            .px(inset::CONTROL)
            .py(inset::CHIP)
            .rounded(radius::CONTROL)
            .bg(p.fill)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .body(&p)
                    .child(ltr_value(i18n(cx).locale(), mirror)),
            )
            .child(remove)
            .into_any_element()
    }

    fn sources(&mut self, cx: &mut Context<Self>) -> Div {
        let link = div()
            .id("edit-link")
            .child(code_area(&self.link, cx))
            .test_support();
        let rows: Vec<AnyElement> = self
            .mirrors
            .iter()
            .enumerate()
            .map(|(index, mirror)| self.mirror_row(index, mirror, cx))
            .collect();
        let can_add = self.typed_mirror(cx).is_some();
        let add = Btn::new("edit-mirror-add", tr("task.edit-mirror-add", cx))
            .disabled(!can_add)
            .on_click(cx.listener(|dialog, _, window, cx| dialog.add_mirror(window, cx)));
        let draft = div()
            .id("edit-mirror-draft")
            .flex_1()
            .min_w_0()
            .child(text_field(&self.mirror_draft, cx))
            .test_support();
        let mirrors = v_flex()
            .gap(gap::PEER)
            .children(rows)
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .gap(gap::PEER)
                    .child(draft)
                    .child(add),
            )
            .child(note(tr("task.mirror-hint", cx), cx));
        v_flex()
            .gap(gap::GROUP)
            .child(labelled(tr("task.edit-primary-uri", cx), link, cx))
            .child(labelled(tr("task.edit-mirrors", cx), mirrors, cx))
    }

    fn tracker_list(&self, cx: &mut Context<Self>) -> Div {
        let p = Palette::current(cx);
        let added = div()
            .id("edit-trackers")
            .child(code_area(&self.trackers, cx))
            .test_support();
        let t = i18n(cx);
        let known = self.before.trackers.iter().map(|tracker| {
            div()
                .note(&p)
                .truncate()
                .child(ltr_value(t.locale(), tracker))
        });
        v_flex()
            .gap(gap::GROUP)
            .child(
                v_flex()
                    .gap(gap::BOUND)
                    .child(labelled(tr("task.edit-new-trackers", cx), added, cx))
                    .child(note(tr("task.edit-trackers-hint", cx), cx)),
            )
            .child(v_flex().gap(gap::BOUND).children(known))
    }

    fn seeding(&mut self, cx: &mut Context<Self>) -> Div {
        if self.facts.seeding.in_place {
            return v_flex().child(note(tr("task.seeding-in-place-note", cx), cx));
        }
        let config = core(cx).get_config().unwrap_or(Value::Null);
        let values = self.options.read(cx).values().clone();
        let t = i18n(cx);
        let global = global_seeding_summary(&config);
        let ratio = global.ratio.to_string();
        let minutes = global.minutes.to_string();
        let rules = self
            .options
            .update(cx, |form, cx| form.seeding(&config, cx));

        let facts = &self.facts;
        let is_seeding = facts.state == TaskState::Seeding;
        let is_done = facts.total > 0 && facts.completed >= facts.total;
        let upload_off =
            facts.is_ed2k && matches!(config.get("ed2k-enable-upload"), Some(Value::Bool(false)));
        let is_changed = values.seeding != self.before.values.seeding
            || values.ratio() != self.before.values.ratio()
            || values.minutes() != self.before.values.minutes();
        let keeps = match values.seeding {
            Seeding::Never => false,
            Seeding::Global => global.kind != GlobalSeedingKind::Off,
            Seeding::Forever | Seeding::Limits | Seeding::Leftover => true,
        };
        let mut limits = values.clone();
        if values.seeding == Seeding::Global {
            limits.set(Field::SeedRatio, &ratio);
            limits.set(Field::SeedMinutes, &minutes);
        }
        let is_limited = matches!(values.seeding, Seeding::Global | Seeding::Limits);
        let stops = (is_seeding && is_changed && !values.lacks_limits())
            .then(|| {
                if !keeps {
                    return Some("task.seeding-stops-now");
                }
                (is_limited && is_over(facts, &limits)).then_some("task.seeding-limit-reached")
            })
            .flatten();

        let stats = (facts.uploaded > 0 || is_seeding).then(|| {
            let share = if facts.total == 0 {
                0.
            } else {
                facts.uploaded as f64 / facts.total as f64
            };
            let time = format_duration_localized(facts.seeding_ms / 1000, &t);
            let line = [
                format!(
                    "{}: {}",
                    t.t("task.task-upload-length"),
                    ltr_value(t.locale(), &bytes_to_size(facts.uploaded))
                ),
                format!("{}: {share:.2}", t.t("task.task-ratio")),
                format!("{}: {time}", t.t("task.seeding-for")),
            ];
            note(t.line(line), cx)
        });
        v_flex()
            .gap(gap::GROUP)
            .children(stats)
            .child(rules)
            .when(!is_done && !is_seeding, |el| {
                el.child(note(tr("task.seeding-applies-after-download", cx), cx))
            })
            .when(upload_off, |el| {
                el.child(warning(tr("task.seeding-ed2k-sharing-off", cx), cx))
            })
            .when(values.seeding == Seeding::Leftover, |el| {
                el.child(note(tr("task.seeding-leftover-values", cx), cx))
            })
            .children(stops.map(|key| warning(tr(key, cx), cx)))
    }

    fn page(&mut self, tab: Tab, height: f32, cx: &mut Context<Self>) -> AnyElement {
        match tab {
            Tab::General => self.general(cx).into_any_element(),
            Tab::Sources => self.sources(cx).into_any_element(),
            Tab::Trackers => self.tracker_list(cx).into_any_element(),
            Tab::Files => {
                let files = self.files.clone();
                // The tree has its own inset; its boxes line up with the fields
                let tree = div().h(px(height)).mx(-inset::WELL);
                tree.children(files).into_any_element()
            }
            Tab::Network => self
                .options
                .update(cx, |form, cx| form.network(cx))
                .into_any_element(),
            Tab::Seeding => self.seeding(cx).into_any_element(),
        }
    }
}

impl Render for EditTask {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let room = f32::from(window.viewport_size().height) - AROUND_BODY;
        let wanted = if self.facts.is_torrent {
            TORRENT_BODY_HEIGHT
        } else {
            BODY_HEIGHT
        };
        let height = wanted.min(room).max(120.);
        let select = cx.listener(|dialog, tab: &Tab, _, cx| {
            dialog.tab = *tab;
            cx.notify();
        });
        let mut tabs = Tabs::new(self.tab, move |tab, window, cx| select(&tab, window, cx));
        for (tab, id, label) in self.tabs() {
            tabs = tabs.tab(id, tr(label, cx), tab);
        }
        let title = ltr_value(i18n(cx).locale(), &self.title);
        let title = div()
            .note(&Palette::current(cx))
            .flex_shrink_0()
            .truncate()
            .text_start(cx)
            .mt(gap::PEER - gap::SECTION)
            .child(title);
        let (tab, slot) = page_slot("edit-slot", self.tab, Axis::Horizontal, window, cx);
        let page = scrolling(("edit-task-body", tab as usize)).h(px(height));
        let page = page.child(self.page(tab, height, cx));
        let body = slot.flex().flex_col().min_h_0().child(page);

        let patch = self.patch(cx);
        let is_running = matches!(self.facts.state, TaskState::Active | TaskState::Seeding);
        let restarts = is_running && !self.facts.is_torrent && patch::restarts(&patch);
        let new_link =
            self.before.uris.first() != patch.uris.as_ref().and_then(|uris| uris.first());
        let loses_progress = patch.uris.is_some() && new_link && self.facts.completed > 0;
        let no_files = self.files.as_ref();
        let no_files = no_files.is_some_and(|files| files.read(cx).chosen().is_empty());

        let cancel = Btn::new("edit-cancel", tr("app.cancel", cx))
            .on_click(cx.listener(|dialog, _, window, cx| dialog.leave(Leave::Escape, window, cx)));
        let save = Btn::new("edit-save", tr("task.edit-confirm", cx))
            .primary()
            .busy(self.is_saving)
            .disabled(!self.can_save(cx))
            .on_click(cx.listener(|dialog, _, window, cx| dialog.save(window, cx)));
        v_flex().min_h_0().track_focus(&self.focus).child(
            Sheet::new("edit-task-dialog", tr("task.edit-dialog-title", cx))
                .width(480.)
                .child(title)
                .child(tabs)
                .child(body)
                .when(no_files, |sheet| {
                    sheet.child(problem(tr("task.select-at-least-one", cx), cx))
                })
                .when(restarts, |sheet| {
                    sheet.child(warning(tr("task.edit-restart-warning", cx), cx))
                })
                .when(loses_progress, |sheet| {
                    sheet.child(warning(tr("task.edit-progress-warning", cx), cx))
                })
                .action(cancel)
                .action(save),
        )
    }
}
