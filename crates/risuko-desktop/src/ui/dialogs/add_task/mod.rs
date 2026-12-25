mod item;
mod lookup;
mod plan;
mod rows;
mod submit;
mod view;

use std::collections::BTreeSet;
use std::path::PathBuf;

use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::{
    App, AppContext as _, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    Subscription, Window,
};
use risuko_core::parsers::batch_links::is_task_link;
use risuko_engine::engine::upload::UploadSinkRecord;
use serde_json::{Map, Value};

use self::item::{kind_of, links_of, FileKind, Item, Source};
use crate::ui::dialogs::task_options::{OptionsForm, Values};
use crate::ui::folder::FolderField;
use crate::ui::kit::modal::{self, Dialog, Leave};
use crate::ui::kit::{toast, DateTimeField};
use crate::ui::shared::{i18n, tr, AskCore as _};
use crate::ui::system::{self, Pick};

const CLIPBOARD_LIMIT: usize = 4096;
const DEFAULT_SCRIPT_TIMEOUT: u64 = 30_000;

#[derive(Debug, Clone, Default)]
pub struct Seed {
    pub links: Vec<String>,
    pub files: Vec<PathBuf>,
    pub picks_files: bool,
    pub name: Option<String>,
    pub options: Map<String, Value>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Switch {
    Advanced,
    Paused,
    ShowDownloads,
    OwnScript,
    // Every link is one more source of the same file
    Mirrored,
}

struct Script {
    command: Entity<InputState>,
    args: Entity<InputState>,
    timeout: Entity<InputState>,
}

pub struct AddTask {
    items: Vec<Item>,
    next_id: u64,
    draft: Entity<TextareaState>,
    // The links of the field, read again only when it changes
    typed: Vec<(Source, String)>,
    // The item whose details are shown, and the fields that edit it
    open_item: Option<u64>,
    item_name: Entity<InputState>,
    item_mirrors: Entity<TextareaState>,
    name: Entity<InputState>,
    folder: Entity<FolderField>,
    options: Entity<OptionsForm>,
    start_at: Entity<DateTimeField>,
    script: Script,
    switches: BTreeSet<Switch>,
    logins: Vec<UploadSinkRecord>,
    login: Option<String>,
    is_busy: bool,
    focus: FocusHandle,
    _watched: Vec<Subscription>,
}

impl EventEmitter<DismissEvent> for AddTask {}

pub fn open(seed: Seed, window: &mut Window, cx: &mut App) {
    if let Some(dialog) = modal::raise::<AddTask>(window, cx) {
        dialog.update(cx, |dialog, cx| dialog.take(seed, window, cx));
        return;
    }
    let dialog = cx.new(|cx| AddTask::new(window, cx));
    modal::open(&dialog, window, cx);
    dialog.update(cx, |dialog, cx| {
        let is_empty = seed.links.is_empty() && seed.files.is_empty() && !seed.picks_files;
        dialog.take(seed, window, cx);
        if is_empty {
            dialog.offer_clipboard(window, cx);
        }
        dialog.draft.focus_handle(cx).focus(window, cx);
    });
}

fn field(window: &mut Window, cx: &mut Context<AddTask>, hint: String) -> Entity<InputState> {
    cx.new(|cx| InputState::new(window, cx).placeholder(hint))
}

impl AddTask {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let config = crate::ui::shared::core(cx).get_config().unwrap_or_default();
        let text = |key: &str| config.get(key).and_then(Value::as_str).unwrap_or_default();
        let draft = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(3)
                .submit_on_enter(true)
                .placeholder(tr("task.uri-task-tips", cx))
        });
        let item_mirrors = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(3)
                .placeholder(tr("task.mirror-list-placeholder", cx))
        });
        let item_name = field(window, cx, tr("task.task-out-tips", cx));
        let name = field(window, cx, tr("task.task-out-tips", cx));
        let folder = cx.new(|cx| FolderField::new("add-dir", text("dir"), window, cx));
        let options = cx.new(|cx| OptionsForm::new("add", Values::default(), window, cx));
        let start_at = cx.new(|cx| {
            DateTimeField::new("add-task-start-at", None, window, cx)
                .may_be_empty(tr("task.schedule-start-at-placeholder", cx))
                .for_later()
        });
        let script = Script {
            command: field(
                window,
                cx,
                tr("preferences.completion-script-command-placeholder", cx),
            ),
            args: field(
                window,
                cx,
                tr("preferences.completion-script-args-placeholder", cx),
            ),
            timeout: field(window, cx, DEFAULT_SCRIPT_TIMEOUT.to_string()),
        };
        let shows = config.get("new-task-show-downloading");
        let shows = shows.is_some_and(|v| v.as_bool() == Some(true) || v == "true");
        let watched = vec![
            cx.subscribe(&draft, |dialog, draft, event, cx| {
                if matches!(event, InputEvent::Change) {
                    dialog.typed = links_of(&draft.read(cx).value());
                    dialog.follow_links(cx);
                }
            }),
            cx.subscribe(&item_name, |dialog, input, event, cx| {
                if matches!(event, InputEvent::Change) {
                    let name = input.read(cx).value().trim().to_string();
                    dialog.edit_open(cx, |item| item.name = name);
                }
            }),
            cx.subscribe(&item_mirrors, |dialog, input, event, cx| {
                if matches!(event, InputEvent::Change) {
                    let text = input.read(cx).value().to_string();
                    dialog.edit_open(cx, |item| item.mirrors = text);
                }
            }),
            cx.observe(&options, |_, _, cx| cx.notify()),
            cx.observe(&folder, |_, _, cx| cx.notify()),
            cx.observe(&start_at, |_, _, cx| cx.notify()),
            cx.observe(&script.command, |_, _, cx| cx.notify()),
        ];
        cx.ask(
            window,
            |core| async move { core.list_upload_sinks().await },
            |dialog, logins, _, cx| {
                dialog.logins = logins;
                cx.notify();
            },
        );
        Self {
            items: Vec::new(),
            next_id: 1,
            draft,
            typed: Vec::new(),
            open_item: None,
            item_name,
            item_mirrors,
            name,
            folder,
            options,
            start_at,
            script,
            switches: shows.then_some(Switch::ShowDownloads).into_iter().collect(),
            logins: Vec::new(),
            login: None,
            is_busy: false,
            focus: cx.focus_handle(),
            _watched: watched,
        }
    }

    fn offer_clipboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return;
        };
        let is_offered =
            text.len() <= CLIPBOARD_LIMIT && text.lines().next().is_some_and(is_task_link);
        if is_offered {
            let text = text.trim().to_string();
            self.typed = links_of(&text);
            self.draft.update(cx, |draft, cx| {
                let end = text.len();
                draft.set_value(text, window, cx);
                draft.set_selected_range(end..end, cx);
            });
            self.follow_links(cx);
        }
    }

    // What New Task was opened with, or what arrived while it was open
    fn take(&mut self, seed: Seed, window: &mut Window, cx: &mut Context<Self>) {
        if !seed.options.is_empty() {
            let (values, _) = Values::from_options(&seed.options);
            self.options = cx.new(|cx| OptionsForm::new("add", values, window, cx));
            self._watched
                .push(cx.observe(&self.options, |_, _, cx| cx.notify()));
            if let Some(dir) = seed.options.get("dir").and_then(Value::as_str) {
                let dir = dir.to_string();
                self.folder
                    .update(cx, |folder, cx| folder.set(&dir, window, cx));
            }
        }
        let out = seed.options.get("out").and_then(Value::as_str);
        if let Some(name) = seed.name.as_deref().or(out) {
            let name = name.to_string();
            self.name
                .update(cx, |input, cx| input.set_value(name, window, cx));
        }
        self.push_links(links_of(&seed.links.join("\n")), window, cx);
        if !seed.files.is_empty() {
            self.push_files(seed.files, window, cx);
        }
        if seed.picks_files {
            self.pick_files(window, cx);
        }
        self.follow_links(cx);
    }

    fn push(&mut self, source: Source, name: String) {
        self.items.push(Item::new(self.next_id, source, name));
        self.next_id += 1;
    }

    fn push_links(
        &mut self,
        links: Vec<(Source, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let unknown = links.iter().filter(|(source, _)| kind_of(source).is_none());
        let unknown = unknown.count();
        for (source, name) in links {
            self.push(source, name);
        }
        if unknown > 0 {
            toast::warning(tr("task.add-unknown-link", cx), window, cx);
        }
        self.start_lookups(window, cx);
        self.follow_links(cx);
    }

    fn push_files(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let files: Vec<(PathBuf, FileKind)> = paths
            .into_iter()
            .filter_map(|path| FileKind::of(&path).map(|kind| (path, kind)))
            .collect();
        if files.is_empty() {
            toast::warning(tr("task.new-task-file-required", cx), window, cx);
            return;
        }
        let count = files.len().to_string();
        for (path, kind) in files {
            let is_listed = self.items.iter().any(
                |item| matches!(&item.source, Source::File { path: listed, .. } if *listed == path),
            );
            if !is_listed {
                self.push(Source::File { path, kind }, String::new());
            }
        }
        let told = if count == "1" {
            tr("task.download-file-detected", cx)
        } else {
            i18n(cx).t_args("task.download-file-detected-multi", &[("count", &count)])
        };
        toast::info(told, window, cx);
        self.start_lookups(window, cx);
        cx.notify();
    }

    fn pick_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dialog = cx.weak_entity();
        system::pick(Pick::Files, window, cx, move |paths, window, cx| {
            let _ = dialog.update(cx, |dialog, cx| dialog.push_files(paths, window, cx));
        });
    }

    // Moves the links of the field into the list
    fn commit_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Not `typed`: after a paste this runs before the change is heard of
        let typed = links_of(&self.draft.read(cx).value());
        if typed.is_empty() {
            return;
        }
        self.typed.clear();
        self.draft
            .update(cx, |draft, cx| draft.set_value("", window, cx));
        self.push_links(typed, window, cx);
    }

    fn links(&self) -> impl Iterator<Item = &str> {
        let listed = self.items.iter().filter_map(Item::link);
        let typed = self.typed.iter().filter_map(|(source, _)| match source {
            Source::Link { uri, .. } => Some(uri.as_str()),
            Source::File { .. } => None,
        });
        listed.chain(typed)
    }

    fn follow_links(&mut self, cx: &mut Context<Self>) {
        let is_web = |link: &&str| link.starts_with("http://") || link.starts_with("https://");
        let web = self.links().find(is_web).map(str::to_string);
        self.options
            .update(cx, |form, cx| form.set_cookie_url(web, cx));
        cx.notify();
    }

    fn edit_open(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Item)) {
        let open = self.open_item;
        if let Some(item) = self.items.iter_mut().find(|item| Some(item.id) == open) {
            change(item);
            cx.notify();
        }
    }

    fn show_item(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.open_item = (self.open_item != Some(id)).then_some(id);
        if let Some(item) = self.items.iter().find(|item| item.id == id) {
            let (name, mirrors) = (item.name.clone(), item.mirrors.clone());
            self.item_name
                .update(cx, |input, cx| input.set_value(name, window, cx));
            self.item_mirrors
                .update(cx, |input, cx| input.set_value(mirrors, window, cx));
        }
        cx.notify();
    }

    fn remove(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.items.retain(|item| item.id != id);
        self.start_lookups(window, cx);
        self.follow_links(cx);
    }

    fn flip(&mut self, switch: Switch, cx: &mut Context<Self>) {
        if !self.switches.remove(&switch) {
            self.switches.insert(switch);
        }
        cx.notify();
    }

    fn is_on(&self, switch: Switch) -> bool {
        self.switches.contains(&switch)
    }

    fn has_input(&self) -> bool {
        !self.items.is_empty() || !self.typed.is_empty()
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.items.clear();
        cx.emit(DismissEvent);
    }
}

impl Focusable for AddTask {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Dialog for AddTask {
    fn leave(&mut self, leave: Leave, _: &mut Window, cx: &mut Context<Self>) {
        let keeps_input = leave == Leave::Outside && self.has_input();
        if !self.is_busy && !keeps_input {
            self.close(cx);
        }
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.submit(window, cx);
    }
}

#[cfg(test)]
mod tests;
