mod form;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::h_flex;
use gpui_kit::{
    App, Context, IntoElement, ParentElement as _, Render, SharedString, Styled as _, Subscription,
    Window,
};
use risuko_core::engine::upload::{SinkConfig, UploadRule, UploadSinkRecord};
use risuko_core::i18n::ltr_value;
use risuko_core::policies::CoreEvent;
use risuko_core::settings::Setting;
use risuko_core::RisukoCore;

use crate::ui::dialogs::confirm::{Answer, Confirm};
use crate::ui::kit::{toast, Btn, Group, Row};
use crate::ui::shared::{ask_core, core_events, i18n, tr, AskCore as _, Turn};
use crate::ui::spacing::gap;

#[derive(Default)]
pub(super) struct Targets {
    pub sinks: Vec<UploadSinkRecord>,
    pub default_id: Option<String>,
    pub rules: Vec<UploadRule>,
}

pub(super) async fn load(core: std::sync::Arc<RisukoCore>) -> Targets {
    Targets {
        sinks: core.list_upload_sinks().await,
        default_id: core.get_default_upload_sink().await,
        rules: core.list_upload_rules().await,
    }
}

pub(super) fn name_of(sink: &UploadSinkRecord) -> String {
    if sink.label.is_empty() {
        sink.id.clone()
    } else {
        sink.label.clone()
    }
}

// The core announces only job changes, so the other upload blocks are told from here
pub(super) fn changed(cx: &mut App) {
    core_events(cx).update(cx, |_, cx| cx.emit(CoreEvent::UploadsChanged));
}

pub(super) fn apply<Fut>(
    work: impl FnOnce(std::sync::Arc<RisukoCore>) -> Fut,
    done: Option<String>,
    window: &Window,
    cx: &mut App,
) where
    Fut: std::future::Future<Output = Result<(), String>> + Send + 'static,
{
    ask_core(work, window, cx, move |answer, window, cx| {
        match answer {
            Ok(()) => {
                if let Some(done) = done {
                    toast::success(done, window, cx);
                }
            }
            Err(error) => toast::error(error, window, cx),
        }
        changed(cx);
    });
}

fn under(base: String, path: &str) -> String {
    let path = path.trim();
    if path.is_empty() {
        base
    } else {
        format!(
            "{}/{}",
            base.trim_end_matches('/'),
            path.trim_start_matches('/')
        )
    }
}

fn place_of(config: &SinkConfig) -> String {
    match config {
        SinkConfig::Webdav(c) => under(c.endpoint.clone(), &c.base_path),
        SinkConfig::S3(c) => under(under(c.endpoint.clone(), &c.bucket), &c.prefix),
        SinkConfig::Sftp(c) => under(
            format!("sftp://{}@{}:{}", c.username, c.host, c.port),
            &c.base_path,
        ),
        SinkConfig::Ftp(c) => {
            let scheme = if c.secure { "ftps" } else { "ftp" };
            let user = match c.username.as_str() {
                "" => "anonymous",
                user => user,
            };
            under(
                format!("{scheme}://{user}@{}:{}", c.host, c.port),
                &c.base_path,
            )
        }
    }
}

// A web address does not tell WebDAV from S3
fn kind_of(config: &SinkConfig) -> Option<&'static str> {
    match config {
        SinkConfig::Webdav(_) => Some("WebDAV"),
        SinkConfig::S3(_) => Some("S3"),
        SinkConfig::Sftp(_) | SinkConfig::Ftp(_) => None,
    }
}

pub struct Sinks {
    targets: Option<Targets>,
    testing: Option<String>,
    asking: Turn,
    _events: Subscription,
}

impl Sinks {
    pub fn new(_: &'static Setting, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let events = core_events(cx);
        let events = cx.subscribe_in(&events, window, |view, _, event, window, cx| {
            if matches!(event, CoreEvent::UploadsChanged) {
                view.reload(window, cx);
            }
        });
        let mut view = Self {
            targets: None,
            testing: None,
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

    fn test(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.testing = Some(id.clone());
        let tested = id.clone();
        let work = async move |core: std::sync::Arc<RisukoCore>| core.test_upload_sink(&id).await;
        let view = cx.weak_entity();
        ask_core(work, window, cx, move |answer, window, cx| {
            match answer {
                Ok(()) => toast::success(tr("cloudSinks.testOk", cx), window, cx),
                Err(error) => {
                    let failed = tr("cloudSinks.testFail", cx);
                    toast::error(format!("{failed}: {error}"), window, cx);
                }
            }
            let _ = view.update(cx, |view, cx| {
                view.testing.take_if(|testing| *testing == tested);
                cx.notify();
            });
        });
        cx.notify();
    }

    fn ask_remove(sink: &UploadSinkRecord, window: &mut Window, cx: &mut Context<Self>) {
        let (id, name) = (sink.id.clone(), name_of(sink));
        Confirm::ask("sink-remove", tr("cloudSinks.confirmRemoveTitle", cx), cx)
            .text(tr("cloudSinks.confirmRemove", cx))
            .yes(tr("cloudSinks.delete", cx))
            .danger()
            .then(window, cx, move |answer, window, cx| {
                if answer == Answer::No {
                    return;
                }
                let done = i18n(cx).t_args("cloudSinks.removed", &[("label", &name)]);
                let work = async move |core: std::sync::Arc<RisukoCore>| {
                    core.remove_upload_sink(&id).await
                };
                apply(work, Some(done), window, cx);
            });
    }

    fn row(
        &self,
        index: usize,
        sink: &UploadSinkRecord,
        is_default: bool,
        cx: &mut Context<Self>,
    ) -> Row {
        let locale = i18n(cx).locale();
        let marker = is_default.then(|| tr("cloudSinks.defaultBadge", cx));
        let kind = kind_of(&sink.config).map(str::to_string);
        let place = ltr_value(locale, &place_of(&sink.config));
        let hint: Vec<String> = [marker, kind, Some(place)].into_iter().flatten().collect();
        let id = |part: &str| SharedString::from(format!("sink-{index}-{part}"));
        let test = Btn::icon(id("test"), IconName::Plug, tr("cloudSinks.test", cx))
            .busy(self.testing.as_ref() == Some(&sink.id))
            .on_click({
                let target = sink.id.clone();
                cx.listener(move |view, _, window, cx| view.test(target.clone(), window, cx))
            });
        let default = (!is_default).then(|| {
            let target = sink.id.clone();
            Btn::icon(
                id("default"),
                IconName::Star,
                tr("cloudSinks.makeDefault", cx),
            )
            .on_click(move |_, window, cx| {
                let target = target.clone();
                let work = async move |core: std::sync::Arc<RisukoCore>| {
                    core.set_default_upload_sink(Some(target)).await
                };
                apply(work, None, window, cx);
            })
        });
        let edit = Btn::icon(id("edit"), IconName::Pencil, tr("cloudSinks.edit", cx)).on_click({
            let sink = sink.clone();
            cx.listener(move |view, _, window, cx| {
                let sinks = view
                    .targets
                    .as_ref()
                    .map(|targets| targets.sinks.as_slice());
                form::open(Some(sink.clone()), sinks.unwrap_or_default(), window, cx);
            })
        });
        let remove = Btn::icon(id("remove"), IconName::Trash, tr("cloudSinks.delete", cx))
            .danger()
            .last()
            .on_click({
                let sink = sink.clone();
                cx.listener(move |_, _, window, cx| Self::ask_remove(&sink, window, cx))
            });
        let actions = h_flex()
            .flex_row_dir(cx)
            .gap(gap::BOUND)
            .children(default)
            .child(test)
            .child(edit)
            .child(remove);
        Row::new(name_of(sink))
            .one_line()
            .hint(i18n(cx).line(hint))
            .control(actions)
    }
}

impl Render for Sinks {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(targets) = &self.targets else {
            return Group::new();
        };
        let rows: Vec<Row> = targets
            .sinks
            .iter()
            .enumerate()
            .map(|(index, sink)| {
                let is_default = targets.default_id.as_ref() == Some(&sink.id);
                self.row(index, sink, is_default, cx)
            })
            .collect();
        let add = Btn::new("sink-add", tr("cloudSinks.addSink", cx))
            .with_icon(IconName::Plus)
            .on_click(cx.listener(|view, _, window, cx| {
                let sinks = view
                    .targets
                    .as_ref()
                    .map(|targets| targets.sinks.as_slice());
                form::open(None, sinks.unwrap_or_default(), window, cx);
            }));
        let note = if rows.is_empty() {
            tr("cloudSinks.empty", cx)
        } else {
            String::new()
        };
        Group::new()
            .children(rows)
            .child(Row::new(note).control(add))
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;
    use serde_json::json;

    use crate::shell::{Command, Place};
    use crate::ui::stage::Stage;

    #[gpui_kit::test]
    fn a_target_and_a_rule_for_it_are_added_and_removed(cx: &mut TestAppContext) {
        let mut stage = Stage::new(&json!({}), 1024., cx);
        stage.app(|cx| Command::Go(Place::Settings).send(cx));
        stage.click("pref-tab-CloudSinks");

        stage.click("sink-add");
        stage.wait_for("sink-label");
        stage.input("Home");
        stage.click("sink-endpoint");
        stage.input("http://127.0.0.1:9/dav");
        stage.press("enter");
        stage.wait_for("sink-0-edit");

        stage.click("rule-add");
        stage.wait_for("rule-label");
        stage.input("Films");
        stage.click("rule-save");
        stage.wait_for("rule-0-edit");

        stage.click("sink-0-remove");
        stage.click("sink-remove-yes");
        stage.until("no target and no rule", |stage| {
            stage.find("sink-0-edit").is_none() && stage.find("rule-0-edit").is_none()
        });
    }
}
