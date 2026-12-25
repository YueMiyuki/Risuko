use std::collections::BTreeSet;

use gpui_kit::base::{IndexPath, LogicalStyledExt as _};
use gpui_kit::component::input::InputState;
use gpui_kit::component::select::SelectState;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    div, px, App, AppContext as _, Context, DismissEvent, Entity, EventEmitter, FocusHandle,
    Focusable, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Window,
};
use risuko_core::engine::task::TaskKind;
use risuko_core::engine::upload::{RuleMatch, UploadRule};
use risuko_core::RisukoCore;

use super::{name_of, Targets};
use crate::ui::kit::modal::{self, Dialog, Leave};
use crate::ui::kit::{
    check, labelled, picker, problem, text_field, Btn, Choice, Sheet, TextStyle as _,
};
use crate::ui::shared::{tr, AskCore as _};
use crate::ui::spacing::gap;
use crate::ui::theme::Palette;

const MIB: f64 = 1_048_576.;

const CATEGORIES: [&str; 6] = [
    "music",
    "video",
    "image",
    "document",
    "compressed",
    "program",
];

const KINDS: [TaskKind; 12] = [
    TaskKind::Http,
    TaskKind::Torrent,
    TaskKind::Media,
    TaskKind::M3u8,
    TaskKind::Ftp,
    TaskKind::Metalink,
    TaskKind::Ed2k,
    TaskKind::Usenet,
    TaskKind::Slsk,
    TaskKind::Adc,
    TaskKind::Gnutella,
    TaskKind::G2,
];

#[derive(Debug, Clone, Copy)]
enum List {
    Categories,
    Kinds,
}

pub(super) struct RuleForm {
    id: String,
    label: Entity<InputState>,
    extensions: Entity<InputState>,
    min: Entity<InputState>,
    max: Entity<InputState>,
    sink: Entity<SelectState<Vec<Choice<String>>>>,
    categories: BTreeSet<String>,
    kinds: BTreeSet<String>,
    is_enabled: bool,
    is_saving: bool,
    problem: Option<String>,
    focus: FocusHandle,
}

impl EventEmitter<DismissEvent> for RuleForm {}

// Exact, so that saving an unchanged rule keeps its limits
fn megabytes(bytes: Option<u64>) -> String {
    let bytes = bytes.filter(|bytes| *bytes > 0);
    bytes.map_or_else(String::new, |bytes| (bytes as f64 / MIB).to_string())
}

fn bytes(text: &str) -> Result<Option<u64>, &'static str> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    match text.parse::<f64>() {
        Ok(size) if size.is_finite() && size >= 0. => {
            Ok(Some((size * MIB).round() as u64).filter(|bytes| *bytes > 0))
        }
        _ => Err("cloudSinks.errRuleSizeNumber"),
    }
}

fn extensions(text: &str) -> Vec<String> {
    let mut all = Vec::new();
    for part in text.split(|c: char| c == ',' || c.is_whitespace()) {
        let end = part.trim_start_matches('.').to_ascii_lowercase();
        if !end.is_empty() && !all.contains(&end) {
            all.push(end);
        }
    }
    all
}

pub(super) fn open(rule: Option<UploadRule>, targets: &Targets, window: &mut Window, cx: &mut App) {
    let choices: Vec<_> = targets
        .sinks
        .iter()
        .map(|sink| Choice(name_of(sink), sink.id.clone()))
        .collect();
    let rule = rule.unwrap_or_else(|| UploadRule {
        id: String::new(),
        label: String::new(),
        sink_id: targets
            .default_id
            .clone()
            .or_else(|| targets.sinks.first().map(|sink| sink.id.clone()))
            .unwrap_or_default(),
        r#match: RuleMatch::default(),
        enabled: true,
    });
    let any = tr("cloudSinks.ruleAnySize", cx);
    let name_hint = tr("cloudSinks.ruleLabelPlaceholder", cx);
    let dialog = cx.new(|cx| {
        let mut line = |value: String, hint: String| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(hint)
                    .default_value(value)
            })
        };
        let label = line(rule.label, name_hint);
        let extensions = line(rule.r#match.extensions.join(", "), "mkv, mp4".into());
        let min = line(megabytes(rule.r#match.min_size), any.clone());
        let max = line(megabytes(rule.r#match.max_size), any);
        let at = choices.iter().position(|choice| choice.1 == rule.sink_id);
        let sink = cx.new(|cx| SelectState::new(choices, at.map(IndexPath::new), window, cx));
        RuleForm {
            id: rule.id,
            focus: label.focus_handle(cx),
            label,
            extensions,
            min,
            max,
            sink,
            categories: rule.r#match.categories.into_iter().collect(),
            kinds: rule.r#match.task_kinds.into_iter().collect(),
            is_enabled: rule.enabled,
            is_saving: false,
            problem: None,
        }
    });
    modal::open(&dialog, window, cx);
}

impl RuleForm {
    fn rule(&self, cx: &App) -> Result<UploadRule, &'static str> {
        let typed = |field: &Entity<InputState>| field.read(cx).value().trim().to_string();
        let label = typed(&self.label);
        if label.is_empty() {
            return Err("cloudSinks.errLabelRequired");
        }
        let sink_id = self.sink.read(cx).selected_value().cloned();
        let sink_id = sink_id.ok_or("cloudSinks.errRuleSinkRequired")?;
        let (min, max) = (bytes(&typed(&self.min))?, bytes(&typed(&self.max))?);
        if min.zip(max).is_some_and(|(min, max)| min > max) {
            return Err("cloudSinks.errRuleSizeRange");
        }
        Ok(UploadRule {
            id: self.id.clone(),
            label,
            sink_id,
            enabled: self.is_enabled,
            r#match: RuleMatch {
                categories: self.categories.iter().cloned().collect(),
                extensions: extensions(&typed(&self.extensions)),
                task_kinds: self.kinds.iter().cloned().collect(),
                min_size: min,
                max_size: max,
            },
        })
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_saving {
            return;
        }
        let rule = match self.rule(cx) {
            Ok(rule) => rule,
            Err(key) => {
                self.problem = Some(tr(key, cx));
                return cx.notify();
            }
        };
        self.is_saving = true;
        self.problem = None;
        let work = async move |core: std::sync::Arc<RisukoCore>| {
            if rule.id.is_empty() {
                core.add_upload_rule(rule).await.map(|_| ())
            } else {
                core.update_upload_rule(rule).await
            }
        };
        cx.ask(window, work, |form, answer, _, cx| {
            form.is_saving = false;
            match answer {
                Ok(()) => {
                    crate::ui::settings::own::sinks::changed(cx);
                    cx.emit(DismissEvent);
                }
                Err(error) => form.problem = Some(error),
            }
            cx.notify();
        });
        cx.notify();
    }

    fn chosen(&mut self, list: List) -> &mut BTreeSet<String> {
        match list {
            List::Categories => &mut self.categories,
            List::Kinds => &mut self.kinds,
        }
    }

    fn checks(
        &mut self,
        list: List,
        choices: Vec<(&'static str, String)>,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let boxes = choices.into_iter().map(|(value, label)| {
            let is_on = self.chosen(list).contains(value);
            let form = cx.weak_entity();
            let id = gpui_kit::SharedString::from(format!("rule-match-{value}"));
            let tick = check(id, is_on, label, move |on, _, cx| {
                let _ = form.update(cx, |form, cx| {
                    let chosen = form.chosen(list);
                    if on {
                        chosen.insert(value.to_string());
                    } else {
                        chosen.remove(value);
                    }
                    cx.notify();
                });
            });
            div().w(px(120.)).child(tick)
        });
        h_flex()
            .flex_row_dir(cx)
            .flex_wrap()
            .gap(gap::PEER)
            .children(boxes)
    }
}

impl Focusable for RuleForm {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Dialog for RuleForm {
    fn leave(&mut self, how: Leave, _: &mut Window, cx: &mut Context<Self>) {
        if how == Leave::Escape && !self.is_saving {
            cx.emit(DismissEvent);
        }
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save(window, cx);
    }
}

impl Render for RuleForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = if self.id.is_empty() {
            "cloudSinks.addRule"
        } else {
            "cloudSinks.editRule"
        };
        let field = |id: &'static str, label: String, state: &Entity<InputState>, cx: &App| {
            labelled(label, text_field(state, cx).id(id), cx)
        };
        let categories = CATEGORIES
            .iter()
            .map(|name| (*name, tr(&format!("cloudSinks.cat_{name}"), cx)))
            .collect();
        let categories = self.checks(List::Categories, categories, cx);
        let kinds = KINDS
            .iter()
            .map(|kind| (kind.as_str(), kind.as_str().to_ascii_uppercase()))
            .collect();
        let kinds = self.checks(List::Kinds, kinds, cx);
        let size = format!("{} (MB)", tr("cloudSinks.ruleSize", cx));
        let range = h_flex()
            .flex_row_dir(cx)
            .gap(gap::PEER)
            .child(text_field(&self.min, cx).id("rule-min").flex_1())
            .child(text_field(&self.max, cx).id("rule-max").flex_1());
        let form = cx.weak_entity();
        let enabled = check(
            "rule-enabled",
            self.is_enabled,
            tr("cloudSinks.ruleEnabled", cx),
            move |on, _, cx| {
                let _ = form.update(cx, |form, cx| {
                    form.is_enabled = on;
                    cx.notify();
                });
            },
        );
        let p = Palette::current(cx);
        let target = picker(&self.sink, cx).id("rule-sink");
        let fields = v_flex()
            .id("rule-fields")
            .min_h_0()
            .overflow_y_scroll()
            .gap(gap::GROUP)
            .child(field(
                "rule-label",
                tr("cloudSinks.label", cx),
                &self.label,
                cx,
            ))
            .child(labelled(tr("cloudSinks.ruleTarget", cx), target, cx))
            .child(labelled(
                tr("cloudSinks.ruleCategories", cx),
                categories,
                cx,
            ))
            .child(labelled(tr("cloudSinks.ruleTaskKinds", cx), kinds, cx))
            .child(field(
                "rule-extensions",
                tr("cloudSinks.ruleExtensions", cx),
                &self.extensions,
                cx,
            ))
            .child(labelled(size, range, cx))
            .child(
                div()
                    .note(&p)
                    .child(tr("cloudSinks.ruleConditionsHint", cx)),
            )
            .child(enabled);
        let cancel = Btn::new("rule-cancel", tr("cloudSinks.cancel", cx))
            .on_click(cx.listener(|form, _, window, cx| form.leave(Leave::Escape, window, cx)));
        let save = Btn::new("rule-save", tr("cloudSinks.save", cx))
            .primary()
            .busy(self.is_saving)
            .on_click(cx.listener(|form, _, window, cx| form.save(window, cx)));
        let wrong = self.problem.clone().map(|text| problem(text, cx));
        Sheet::new("rule-form", tr(title, cx))
            .width(440.)
            .child(fields)
            .children(wrong)
            .action(cancel)
            .action(save)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_limits_survive_an_edit_and_typos_are_refused() {
        for stored in [524_288, 1_000_000, 1_572_864, 5 * 1_048_576 * 1024] {
            assert_eq!(bytes(&megabytes(Some(stored))), Ok(Some(stored)));
        }
        assert_eq!(bytes("1,5"), Err("cloudSinks.errRuleSizeNumber"));
        assert_eq!(bytes(" "), Ok(None));
    }
}
