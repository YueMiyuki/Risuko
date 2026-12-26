use gpui_kit::base::IndexPath;
use gpui_kit::component::input::{InputState, TextareaState};
use gpui_kit::component::select::{SelectEvent, SelectState};
use gpui_kit::{
    App, AppContext as _, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    IntoElement, ParentElement as _, Render, Styled as _, Subscription, Window,
};
use risuko_core::engine::upload::{PostUploadAction, SinkConfig, UploadSinkRecord};
use risuko_core::utils::saved_login::saved_logins;
use risuko_core::RisukoCore;

use crate::ui::kit::modal::{self, Dialog, Leave};
use crate::ui::kit::{labelled, picker, problem, scrolling, text_field, Btn, Choice, Sheet, Tabs};
use crate::ui::shared::{tr, AskCore as _};
use crate::ui::spacing::gap;

mod fields;
mod record;

type Picker<T> = Entity<SelectState<Vec<Choice<T>>>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Protocol {
    Webdav,
    S3,
    Sftp,
    Ftp,
}

impl Protocol {
    const ALL: [(Self, &'static str, &'static str); 4] = [
        (Self::Webdav, "sink-kind-webdav", "WebDAV"),
        (Self::S3, "sink-kind-s3", "S3"),
        (Self::Sftp, "sink-kind-sftp", "SFTP"),
        (Self::Ftp, "sink-kind-ftp", "FTP"),
    ];

    fn of(config: &SinkConfig) -> Self {
        match config {
            SinkConfig::Webdav(_) => Self::Webdav,
            SinkConfig::S3(_) => Self::S3,
            SinkConfig::Sftp(_) => Self::Sftp,
            SinkConfig::Ftp(_) => Self::Ftp,
        }
    }

    const fn port(self) -> u16 {
        match self {
            Self::Ftp => 21,
            Self::Webdav | Self::S3 | Self::Sftp => 22,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Options {
    is_insecure: bool,
    is_path_style: bool,
    is_ftps: bool,
}

struct Fields {
    label: Entity<InputState>,
    endpoint: Entity<InputState>,
    region: Entity<InputState>,
    bucket: Entity<InputState>,
    host: Entity<InputState>,
    port: Entity<InputState>,
    user: Entity<InputState>,
    secret: Entity<InputState>,
    path: Entity<InputState>,
    key: Entity<TextareaState>,
    move_target: Entity<InputState>,
}

pub(super) struct SinkForm {
    before: Option<UploadSinkRecord>,
    others: Vec<UploadSinkRecord>,
    protocol: Protocol,
    options: Options,
    fields: Fields,
    after: Picker<PostUploadAction>,
    login: Option<(Picker<String>, Subscription)>,
    problem: Option<String>,
    is_saving: bool,
    focus: FocusHandle,
    _after_chosen: Subscription,
}

impl EventEmitter<DismissEvent> for SinkForm {}

pub(super) fn open(
    before: Option<UploadSinkRecord>,
    others: &[UploadSinkRecord],
    window: &mut Window,
    cx: &mut App,
) {
    let others = others.to_vec();
    let dialog = cx.new(|cx| SinkForm::new(before, others, window, cx));
    modal::open(&dialog, window, cx);
}

fn line(value: &str, window: &mut Window, cx: &mut Context<SinkForm>) -> Entity<InputState> {
    let value = value.to_string();
    cx.new(|cx| InputState::new(window, cx).default_value(value))
}

fn set(field: &Entity<InputState>, value: &str, window: &mut Window, cx: &mut App) {
    let value = value.to_string();
    field.update(cx, |field, cx| field.set_value(value, window, cx));
}

impl SinkForm {
    fn new(
        before: Option<UploadSinkRecord>,
        others: Vec<UploadSinkRecord>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let actions = [
            (PostUploadAction::Keep, "cloudSinks.postKeep"),
            (PostUploadAction::Trash, "cloudSinks.postTrash"),
            (PostUploadAction::Move, "cloudSinks.postMove"),
        ];
        let chosen = before.as_ref().map(|sink| sink.post_action);
        let chosen = chosen.unwrap_or_default();
        let at = actions.iter().position(|(action, _)| *action == chosen);
        let choices: Vec<_> = actions
            .iter()
            .map(|(action, key)| Choice(tr(key, cx), *action))
            .collect();
        let after = cx.new(|cx| SelectState::new(choices, at.map(IndexPath::new), window, cx));
        let after_chosen = cx.subscribe(
            &after,
            |_, _, _: &SelectEvent<Vec<Choice<PostUploadAction>>>, cx| cx.notify(),
        );
        let label = before.as_ref().map_or("", |sink| sink.label.as_str());
        let move_target = before.as_ref().and_then(|sink| sink.move_target.as_ref());
        let move_target = move_target.map(|path| path.to_string_lossy().into_owned());
        let fields = Fields {
            label: line(label, window, cx),
            endpoint: line("", window, cx),
            region: line("", window, cx),
            bucket: line("", window, cx),
            host: line("", window, cx),
            port: line("", window, cx),
            user: line("", window, cx),
            secret: cx.new(|cx| InputState::new(window, cx).masked(true)),
            path: line("", window, cx),
            key: cx.new(|cx| TextareaState::new(window, cx).auto_grow(3, 6)),
            move_target: line(&move_target.unwrap_or_default(), window, cx),
        };
        let mut form = Self {
            before,
            others,
            protocol: Protocol::Webdav,
            options: Options::default(),
            fields,
            after,
            login: None,
            problem: None,
            is_saving: false,
            focus: cx.focus_handle(),
            _after_chosen: after_chosen,
        };
        match form.before.as_ref().map(|sink| sink.config.clone()) {
            Some(config) => {
                form.protocol = Protocol::of(&config);
                form.show(&config, window, cx);
            }
            None => {
                set(&form.fields.region, "us-east-1", window, cx);
                form.offer_logins(window, cx);
            }
        }
        form.give_examples(window, cx);
        form.focus = form.fields.label.focus_handle(cx);
        form
    }

    fn give_examples(&self, window: &mut Window, cx: &mut Context<Self>) {
        let optional = tr("task.task-out-tips", cx);
        let label = tr("cloudSinks.labelPlaceholder", cx);
        let (endpoint, user) = match self.protocol {
            Protocol::Webdav => ("https://dav.example.com", optional.as_str()),
            Protocol::S3 => ("https://s3.amazonaws.com", ""),
            Protocol::Sftp => ("", ""),
            Protocol::Ftp => ("", optional.as_str()),
        };
        let at = &self.fields;
        for (field, example) in [
            (&at.label, label.as_str()),
            (&at.endpoint, endpoint),
            (&at.host, "nas.example.com"),
            (&at.user, user),
            (&at.path, &optional),
        ] {
            let example = example.to_string();
            field.update(cx, |field, cx| field.set_placeholder(example, window, cx));
        }
    }

    // Saved passwords and keys never go back into a field
    fn show(&mut self, config: &SinkConfig, window: &mut Window, cx: &mut Context<Self>) {
        let at = &self.fields;
        match config {
            SinkConfig::Webdav(c) => {
                set(&at.endpoint, &c.endpoint, window, cx);
                set(&at.path, &c.base_path, window, cx);
                set(&at.user, &c.username, window, cx);
                self.options.is_insecure = c.insecure;
            }
            SinkConfig::S3(c) => {
                set(&at.endpoint, &c.endpoint, window, cx);
                set(&at.region, &c.region, window, cx);
                set(&at.bucket, &c.bucket, window, cx);
                set(&at.user, &c.access_key_id, window, cx);
                set(&at.path, &c.prefix, window, cx);
                self.options.is_path_style = c.force_path_style;
            }
            SinkConfig::Sftp(c) => {
                set(&at.host, &c.host, window, cx);
                set(&at.port, &c.port.max(1).to_string(), window, cx);
                set(&at.user, &c.username, window, cx);
                set(&at.path, &c.base_path, window, cx);
            }
            SinkConfig::Ftp(c) => {
                set(&at.host, &c.host, window, cx);
                set(&at.port, &c.port.max(1).to_string(), window, cx);
                set(&at.user, &c.username, window, cx);
                set(&at.path, &c.base_path, window, cx);
                self.options.is_ftps = c.secure;
                self.options.is_insecure = c.insecure;
            }
        }
    }

    fn pick_protocol(&mut self, protocol: Protocol, window: &mut Window, cx: &mut Context<Self>) {
        if protocol == self.protocol {
            return;
        }
        self.protocol = protocol;
        self.problem = None;
        set(&self.fields.secret, "", window, cx);
        self.fields
            .key
            .update(cx, |key, cx| key.set_value("", window, cx));
        let stored = self.before.as_ref().map(|sink| &sink.config);
        let stored = stored.filter(|config| Protocol::of(config) == protocol);
        let (port, is_insecure) = match stored {
            Some(SinkConfig::Webdav(c)) => (None, c.insecure),
            Some(SinkConfig::Sftp(c)) => (Some(c.port), false),
            Some(SinkConfig::Ftp(c)) => (Some(c.port), c.insecure),
            Some(SinkConfig::S3(_)) | None => (None, false),
        };
        // Accepting any certificate of one server says nothing about another kind
        self.options.is_insecure = is_insecure;
        if matches!(protocol, Protocol::Sftp | Protocol::Ftp) {
            let port = port.unwrap_or_else(|| protocol.port());
            set(&self.fields.port, &port.to_string(), window, cx);
        }
        if protocol == Protocol::S3 && self.fields.region.read(cx).value().is_empty() {
            set(&self.fields.region, "us-east-1", window, cx);
        }
        self.give_examples(window, cx);
        self.offer_logins(window, cx);
        cx.notify();
    }

    fn offer_logins(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let same: Vec<_> = self
            .others
            .iter()
            .filter(|sink| Protocol::of(&sink.config) == self.protocol)
            .cloned()
            .collect();
        let logins = saved_logins(&same);
        if self.before.is_some() || logins.is_empty() {
            self.login = None;
            return;
        }
        let new = Choice(tr("cloudSinks.savedLoginNone", cx), String::new());
        let saved = logins
            .into_iter()
            .map(|login| Choice(format!("{} · {}", login.label, login.account), login.id));
        let choices: Vec<_> = std::iter::once(new).chain(saved).collect();
        let state = cx.new(|cx| SelectState::new(choices, Some(IndexPath::new(0)), window, cx));
        let chosen = cx.subscribe_in(
            &state,
            window,
            |form, _, event: &SelectEvent<Vec<Choice<String>>>, window, cx| {
                let SelectEvent::Confirm(Some(id)) = event else {
                    return;
                };
                form.use_login(id, window, cx);
            },
        );
        self.login = Some((state, chosen));
    }

    fn use_login(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let saved = self.others.iter().find(|sink| sink.id == id);
        if let Some(config) = saved.map(|sink| sink.config.clone()) {
            let path = self.fields.path.read(cx).value().to_string();
            self.show(&config, window, cx);
            set(&self.fields.path, &path, window, cx);
            set(&self.fields.secret, "", window, cx);
            self.fields
                .key
                .update(cx, |key, cx| key.set_value("", window, cx));
        }
        cx.notify();
    }

    fn login_id(&self, cx: &App) -> Option<String> {
        let (state, _) = self.login.as_ref()?;
        state
            .read(cx)
            .selected_value()
            .filter(|id| !id.is_empty())
            .cloned()
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_saving {
            return;
        }
        let (record, login) = match self.record(cx) {
            Ok(ready) => ready,
            Err(key) => {
                self.problem = Some(tr(key, cx));
                return cx.notify();
            }
        };
        self.is_saving = true;
        self.problem = None;
        let is_new = self.before.is_none();
        let work = async move |core: std::sync::Arc<RisukoCore>| {
            if is_new {
                core.add_upload_sink(record, login).await.map(|_| ())
            } else {
                core.update_upload_sink(record).await
            }
        };
        cx.ask(window, work, |form, answer, _, cx| {
            form.is_saving = false;
            match answer {
                Ok(()) => {
                    super::changed(cx);
                    cx.emit(DismissEvent);
                }
                Err(error) => form.problem = Some(error),
            }
            cx.notify();
        });
        cx.notify();
    }
}

impl Focusable for SinkForm {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Dialog for SinkForm {
    fn leave(&mut self, how: Leave, _: &mut Window, cx: &mut Context<Self>) {
        if how == Leave::Escape && !self.is_saving {
            cx.emit(DismissEvent);
        }
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save(window, cx);
    }
}

impl Render for SinkForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = if self.before.is_some() {
            "cloudSinks.editSink"
        } else {
            "cloudSinks.addSink"
        };
        let form = cx.weak_entity();
        let kinds = Tabs::new(self.protocol, move |protocol, window, cx| {
            let _ = form.update(cx, |form, cx| form.pick_protocol(protocol, window, cx));
        });
        let kinds = Protocol::ALL
            .into_iter()
            .fold(kinds.segments(), |tabs, (protocol, id, name)| {
                tabs.tab(id, name, protocol)
            });
        let label = text_field(&self.fields.label, cx).id("sink-label");
        let after = picker(&self.after, cx).id("sink-after");
        let after = labelled(tr("cloudSinks.postAction", cx), after, cx);
        let is_move = self.after.read(cx).selected_value() == Some(&PostUploadAction::Move);
        let move_to = is_move.then(|| {
            let input = text_field(&self.fields.move_target, cx).id("sink-move-target");
            labelled(tr("cloudSinks.moveTarget", cx), input, cx)
        });
        let fields = scrolling("sink-fields")
            .gap(gap::GROUP)
            .child(labelled(tr("stats.protocol", cx), kinds, cx))
            .child(labelled(tr("cloudSinks.label", cx), label, cx))
            .children(self.connection(cx))
            .child(after)
            .children(move_to);
        let cancel = Btn::new("sink-cancel", tr("cloudSinks.cancel", cx))
            .on_click(cx.listener(|form, _, window, cx| form.leave(Leave::Escape, window, cx)));
        let save = Btn::new("sink-save", tr("cloudSinks.save", cx))
            .primary()
            .busy(self.is_saving)
            .on_click(cx.listener(|form, _, window, cx| form.save(window, cx)));
        let wrong = self.problem.clone().map(|text| problem(text, cx));
        Sheet::new("sink-form", tr(title, cx))
            .width(440.)
            .child(fields)
            .children(wrong)
            .action(cancel)
            .action(save)
    }
}
