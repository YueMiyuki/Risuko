mod patch;
mod view;

use std::sync::Arc;

use gpui_kit::component::input::{InputState, TextareaState};
use gpui_kit::{
    App, AppContext as _, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    Subscription, Window,
};
use risuko_core::tasks::{DetailParts, TaskDetail, TaskState};
use risuko_core::utils::seeding_rule::SeedingState;
use risuko_core::RisukoCore;
use risuko_engine::engine::task::{TaskPatch, UpdateTaskOutcome};

use self::patch::{is_new_link, tracker_lines, Draft};
use crate::ui::dialogs::task_options::{OptionsForm, Values};
use crate::ui::files::{FilePicker, PickFile};
use crate::ui::folder::FolderField;
use crate::ui::kit::modal::{self, Dialog, Leave};
use crate::ui::kit::toast;
use crate::ui::shared::{ask_core, i18n, tr, AskCore as _};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd)]
enum Tab {
    Trackers,
    Files,
    General,
    Sources,
    Network,
    Seeding,
}

// What the task is, as far as it changes what can be edited
struct Facts {
    state: TaskState,
    is_torrent: bool,
    is_ed2k: bool,
    shares: bool,
    total: u64,
    completed: u64,
    uploaded: u64,
    seeding_ms: u64,
    seeding: SeedingState,
}

pub struct EditTask {
    gid: String,
    title: String,
    facts: Facts,
    before: Draft,
    tab: Tab,
    name: Entity<InputState>,
    folder: Entity<FolderField>,
    link: Entity<TextareaState>,
    mirrors: Vec<String>,
    mirror_draft: Entity<InputState>,
    trackers: Entity<TextareaState>,
    files: Option<Entity<FilePicker>>,
    options: Entity<OptionsForm>,
    is_saving: bool,
    focus: FocusHandle,
    _watched: Vec<Subscription>,
}

impl EventEmitter<DismissEvent> for EditTask {}

pub fn open(gid: String, window: &mut Window, cx: &mut App) {
    let asked = gid.clone();
    ask_core(
        |core: Arc<RisukoCore>| async move { core.task_detail(&asked, DetailParts::ALL).await },
        window,
        cx,
        move |answer, window, cx| match answer {
            Ok(detail) => {
                if modal::raise::<EditTask>(window, cx).is_none() {
                    let dialog = cx.new(|cx| EditTask::new(gid, detail, window, cx));
                    modal::open(&dialog, window, cx);
                }
            }
            Err(error) => toast::error(error, window, cx),
        },
    );
}

fn file_picker(detail: &TaskDetail, cx: &mut Context<EditTask>) -> Option<Entity<FilePicker>> {
    let files = detail.files.as_ref().filter(|files| files.len() > 1)?;
    detail.torrent.as_ref()?;
    let chosen = files.iter().filter(|file| file.selected);
    let chosen = chosen.map(|file| file.index).collect();
    let rows = files.iter().map(|file| PickFile {
        index: file.index,
        path: file.path.clone(),
        length: file.length,
        note: None,
    });
    let rows = rows.collect();
    Some(cx.new(|_| FilePicker::new(rows, chosen)))
}

impl EditTask {
    fn new(gid: String, detail: TaskDetail, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let task = &detail.task;
        let none = serde_json::Map::new();
        let (values, seeding) = Values::from_options(detail.options.as_ref().unwrap_or(&none));
        let option = |key: &str| {
            let value = detail.options.as_ref().and_then(|options| options.get(key));
            value.and_then(|value| value.as_str()).unwrap_or_default()
        };
        let facts = Facts {
            state: task.state,
            is_torrent: detail.torrent.is_some(),
            is_ed2k: task.protocol == "eD2K",
            shares: task.shares,
            total: task.total,
            completed: task.completed,
            uploaded: task.uploaded,
            seeding_ms: detail.seeding_ms,
            seeding,
        };
        let out = Some(option("out")).filter(|out| !out.is_empty());
        let file_name = std::path::Path::new(&task.path).file_name();
        let file_name = file_name.and_then(|name| name.to_str()).unwrap_or_default();
        let uris = detail.mirrors.iter().map(|mirror| mirror.uri.clone());
        let trackers = detail.torrent.iter().flat_map(|info| &info.trackers);
        let trackers = trackers.cloned().chain(tracker_lines(option("bt-tracker")));
        let files = file_picker(&detail, cx);
        let before = Draft {
            uris: if facts.is_torrent {
                Vec::new()
            } else {
                uris.collect()
            },
            name: out.unwrap_or(file_name).to_string(),
            dir: task.dir.clone(),
            trackers: trackers.collect(),
            select: files.as_ref().map(|files| files.read(cx).select_option()),
            values: values.clone(),
        };

        let link = before.uris.first().cloned().unwrap_or_default();
        let link = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(3)
                .submit_on_enter(true)
                .placeholder(tr("task.edit-primary-uri-placeholder", cx))
                .default_value(link)
        });
        let name = cx.new(|cx| InputState::new(window, cx).default_value(before.name.clone()));
        let mirror_draft =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("task.mirror-placeholder", cx)));
        let added = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(4)
                .placeholder(tr("preferences.bt-tracker-input-tips", cx))
        });
        let folder = cx.new(|cx| FolderField::new("edit-dir", &before.dir, window, cx));
        let options = cx.new(|cx| OptionsForm::new("edit", values, window, cx));
        options.update(cx, |form, cx| {
            form.set_cookie_url(web_link(before.uris.first()), cx);
        });
        let mut watched = vec![
            cx.observe(&link, |_, _, cx| cx.notify()),
            cx.observe(&name, |_, _, cx| cx.notify()),
            cx.observe(&mirror_draft, |_, _, cx| cx.notify()),
            cx.observe(&added, |_, _, cx| cx.notify()),
            cx.observe(&folder, |_, _, cx| cx.notify()),
            cx.observe(&options, |_, _, cx| cx.notify()),
        ];
        watched.extend(
            files
                .as_ref()
                .map(|files| cx.observe(files, |_, _, cx| cx.notify())),
        );
        Self {
            gid,
            title: detail.task.name.clone(),
            tab: if facts.is_torrent {
                Tab::Trackers
            } else {
                Tab::General
            },
            facts,
            mirrors: before.uris.iter().skip(1).cloned().collect(),
            before,
            name,
            folder,
            link,
            mirror_draft,
            trackers: added,
            files,
            options,
            is_saving: false,
            focus: cx.focus_handle(),
            _watched: watched,
        }
    }

    fn typed_mirror(&self, cx: &App) -> Option<String> {
        let typed = self.mirror_draft.read(cx).value().trim().to_string();
        let link = self.link.read(cx).value().trim().to_string();
        (is_new_link(&self.mirrors, &typed) && !typed.eq_ignore_ascii_case(&link)).then_some(typed)
    }

    fn add_mirror(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(mirror) = self.typed_mirror(cx) {
            self.mirrors.push(mirror);
            self.mirror_draft
                .update(cx, |input, cx| input.set_value("", window, cx));
            cx.notify();
        }
    }

    // What the task would be if it were saved now
    fn draft(&self, cx: &App) -> Draft {
        let mut draft = self.before.clone();
        draft.values = self.options.read(cx).values().clone();
        draft.trackers = tracker_lines(&self.trackers.read(cx).value());
        draft.select = self
            .files
            .as_ref()
            .map(|files| files.read(cx).select_option());
        if self.facts.is_torrent {
            return draft;
        }
        let link = self.link.read(cx).value().trim().to_string();
        // A mirror typed but not yet added is saved too
        let mirrors = self.mirrors.iter().cloned().chain(self.typed_mirror(cx));
        draft.uris = std::iter::once(link).chain(mirrors).collect();
        draft.uris.retain(|uri| !uri.is_empty());
        draft.name = self.name.read(cx).value().trim().to_string();
        draft.dir = self.folder.read(cx).path(cx);
        draft
    }

    fn patch(&self, cx: &App) -> TaskPatch {
        patch::patch(&self.before, &self.draft(cx))
    }

    fn can_save(&self, cx: &App) -> bool {
        let has_link = self.facts.is_torrent || !self.link.read(cx).value().trim().is_empty();
        let folder = self.folder.read(cx);
        let is_folder = !folder.path(cx).is_empty() && folder.is_usable(cx);
        let has_folder = self.facts.is_torrent || is_folder;
        let is_unnamed = self.name.read(cx).value().trim().is_empty();
        let has_name = self.facts.is_torrent || !is_unnamed || self.before.name.is_empty();
        let has_files = self.files.as_ref();
        let has_files = has_files.is_none_or(|files| !files.read(cx).chosen().is_empty());
        has_link
            && has_name
            && has_folder
            && has_files
            && self.options.read(cx).values().is_valid()
            && !patch::is_empty(&self.patch(cx))
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_saving || !self.can_save(cx) {
            return;
        }
        self.is_saving = true;
        cx.notify();
        let gid = self.gid.clone();
        let patch = self.patch(cx);
        let folder = patch.dir.clone();
        cx.ask(
            window,
            |core| async move {
                let outcome = core.update_task(&gid, patch).await?;
                if let Some(folder) = folder {
                    core.record_history_directory(&folder).await?;
                }
                Ok::<_, String>(outcome)
            },
            |dialog, answer, window, cx| {
                dialog.is_saving = false;
                match answer {
                    Ok(outcome) => {
                        toast::success(told(&outcome, cx), window, cx);
                        cx.emit(DismissEvent);
                    }
                    Err(error) if error.trim().is_empty() => {
                        toast::error(tr("task.edit-fail", cx), window, cx);
                    }
                    Err(error) => toast::error(error, window, cx),
                }
                cx.notify();
            },
        );
    }
}

fn web_link(link: Option<&String>) -> Option<String> {
    link.filter(|link| link.starts_with("http://") || link.starts_with("https://"))
        .cloned()
}

fn told(outcome: &UpdateTaskOutcome, cx: &App) -> String {
    match outcome {
        UpdateTaskOutcome {
            restarted: true,
            progress_preserved: true,
            ..
        } => tr("task.edit-restarted", cx),
        UpdateTaskOutcome {
            restarted: true, ..
        } => tr("task.edit-restarted-from-start", cx),
        UpdateTaskOutcome {
            trackers_added: 0, ..
        } => tr("task.edit-success", cx),
        UpdateTaskOutcome { trackers_added, .. } => {
            let count = trackers_added.to_string();
            i18n(cx).t_args("task.edit-trackers-added", &[("count", &count)])
        }
    }
}

impl Focusable for EditTask {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Dialog for EditTask {
    fn leave(&mut self, leave: Leave, _: &mut Window, cx: &mut Context<Self>) {
        let keeps_input = leave == Leave::Outside && !patch::is_empty(&self.patch(cx));
        if !self.is_saving && !keeps_input {
            cx.emit(DismissEvent);
        }
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let is_adding = self.mirror_draft.focus_handle(cx).is_focused(window);
        if is_adding && self.typed_mirror(cx).is_some() {
            self.add_mirror(window, cx);
        } else {
            self.save(window, cx);
        }
    }
}

#[cfg(test)]
mod tests;
