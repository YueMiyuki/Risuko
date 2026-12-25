mod form;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::h_flex;
use gpui_kit::{
    Context, IntoElement, ParentElement as _, Render, SharedString, Styled as _, Subscription,
    Window,
};
use risuko_core::engine::upload::UploadRule;
use risuko_core::i18n::ltr_value;
use risuko_core::policies::CoreEvent;
use risuko_core::settings::Setting;
use risuko_core::utils::format::bytes_to_size;
use risuko_core::RisukoCore;

use super::sinks::{apply, load, name_of, Targets};
use crate::ui::dialogs::confirm::{Answer, Confirm};
use crate::ui::kit::{switch, Btn, Group, Row};
use crate::ui::shared::{core_events, i18n, tr, AskCore as _, Turn};
use crate::ui::spacing::gap;

fn name_or_unnamed(rule: &UploadRule, cx: &gpui_kit::App) -> String {
    if rule.label.is_empty() {
        tr("cloudSinks.unnamedRule", cx)
    } else {
        rule.label.clone()
    }
}

fn summary(rule: &UploadRule, targets: &Targets, cx: &gpui_kit::App) -> String {
    let wanted = &rule.r#match;
    let sink = targets.sinks.iter().find(|sink| sink.id == rule.sink_id);
    let sink = sink.map_or_else(|| rule.sink_id.clone(), name_of);
    let mut parts = vec![format!("→ {sink}")];
    let kinds = wanted
        .task_kinds
        .iter()
        .map(|kind| kind.to_ascii_uppercase());
    parts.push(kinds.collect::<Vec<_>>().join("/"));
    let categories = wanted.categories.iter().map(|category| {
        let key = format!("cloudSinks.cat_{category}");
        match tr(&key, cx) {
            name if name == key => category.clone(),
            name => name,
        }
    });
    parts.push(categories.collect::<Vec<_>>().join(", "));
    let extensions = wanted.extensions.iter().map(|end| format!(".{end}"));
    parts.push(extensions.collect::<Vec<_>>().join(" "));
    let locale = i18n(cx).locale();
    let size = |sign: &str, bytes: Option<u64>| {
        bytes
            .filter(|bytes| *bytes > 0)
            .map(|bytes| ltr_value(locale, &format!("{sign} {}", bytes_to_size(bytes))))
    };
    parts.extend(size("≥", wanted.min_size));
    parts.extend(size("≤", wanted.max_size));
    parts.retain(|part| !part.is_empty());
    if parts.len() == 1 {
        parts.push(tr("cloudSinks.ruleMatchAny", cx));
    }
    parts.join(" · ")
}

pub struct UploadRules {
    targets: Option<Targets>,
    asking: Turn,
    _events: Subscription,
}

impl UploadRules {
    pub fn new(_: &'static Setting, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let events = core_events(cx);
        let events = cx.subscribe_in(&events, window, |view, _, event, window, cx| {
            if matches!(event, CoreEvent::UploadsChanged) {
                view.reload(window, cx);
            }
        });
        let mut view = Self {
            targets: None,
            asking: Turn::default(),
            _events: events,
        };
        view.reload(window, cx);
        view
    }

    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.asking.take() {
            return;
        }
        cx.ask(window, load, |view, targets, window, cx| {
            view.targets = Some(targets);
            if view.asking.end() {
                view.reload(window, cx);
            }
            cx.notify();
        });
    }

    fn edit(&self, rule: Option<UploadRule>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(targets) = &self.targets {
            form::open(rule, targets, window, cx);
        }
    }

    fn ask_remove(rule: &UploadRule, window: &mut Window, cx: &mut Context<Self>) {
        let id = rule.id.clone();
        Confirm::ask(
            "rule-remove",
            tr("cloudSinks.confirmRemoveRuleTitle", cx),
            cx,
        )
        .text(tr("cloudSinks.confirmRemoveRule", cx))
        .yes(tr("cloudSinks.deleteRule", cx))
        .danger()
        .then(window, cx, move |answer, window, cx| {
            if answer == Answer::No {
                return;
            }
            let work =
                async move |core: std::sync::Arc<RisukoCore>| core.remove_upload_rule(&id).await;
            apply(work, None, window, cx);
        });
    }

    fn row(index: usize, rule: &UploadRule, targets: &Targets, cx: &mut Context<Self>) -> Row {
        let id = |part: &str| SharedString::from(format!("rule-{index}-{part}"));
        let toggled = rule.clone();
        let enabled = switch(
            id("enabled"),
            rule.enabled,
            tr("cloudSinks.ruleEnabled", cx),
            move |enabled, window, cx| {
                let rule = UploadRule {
                    enabled,
                    ..toggled.clone()
                };
                let work = async move |core: std::sync::Arc<RisukoCore>| {
                    core.update_upload_rule(rule).await
                };
                apply(work, None, window, cx);
            },
        );
        let edit = Btn::icon(id("edit"), IconName::Pencil, tr("cloudSinks.edit", cx)).on_click({
            let rule = rule.clone();
            cx.listener(move |view, _, window, cx| view.edit(Some(rule.clone()), window, cx))
        });
        let remove = Btn::icon(
            id("remove"),
            IconName::Trash,
            tr("cloudSinks.deleteRule", cx),
        )
        .danger()
        .on_click({
            let rule = rule.clone();
            cx.listener(move |_, _, window, cx| Self::ask_remove(&rule, window, cx))
        });
        let actions = h_flex()
            .flex_row_dir(cx)
            .items_center()
            .gap(gap::BOUND)
            .child(enabled)
            .child(edit)
            .child(remove);
        Row::new(name_or_unnamed(rule, cx))
            .one_line()
            .hint(summary(rule, targets, cx))
            .control(actions)
    }
}

impl Render for UploadRules {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(targets) = &self.targets else {
            return Group::new();
        };
        let rows: Vec<Row> = targets
            .rules
            .iter()
            .enumerate()
            .map(|(index, rule)| Self::row(index, rule, targets, cx))
            .collect();
        let no_sinks = targets.sinks.is_empty();
        let note = match (no_sinks, rows.is_empty()) {
            (true, _) => tr("cloudSinks.rulesNeedSink", cx),
            (false, true) => tr("cloudSinks.rulesEmpty", cx),
            (false, false) => String::new(),
        };
        let add = Btn::new("rule-add", tr("cloudSinks.addRule", cx))
            .with_icon(IconName::Plus)
            .disabled(no_sinks)
            .on_click(cx.listener(|view, _, window, cx| view.edit(None, window, cx)));
        Group::new()
            .children(rows)
            .child(Row::new(note).control(add))
    }
}
