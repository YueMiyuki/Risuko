use std::sync::Arc;

use gpui_kit::{App, Context, Window};
use risuko_core::parsers::mirrors::parse_mirror_list;
use risuko_core::policies::ScriptPair;
use risuko_core::tasks::TaskFilter;
use risuko_core::RisukoCore;
use serde_json::Value;

use super::item::{Item, Lookup, Source};
use super::plan::{jobs, Entry, Job, Shared, What};
use super::{AddTask, Switch, DEFAULT_SCRIPT_TIMEOUT};
use crate::ui::dialogs::confirm::{Answer, Confirm};
use crate::ui::frame::Workspace;
use crate::ui::kit::toast;
use crate::ui::shared::{core, i18n, part_of_window, tr, AskCore as _};

fn entry(item: &Item, cx: &App) -> Entry {
    let mut own = serde_json::Map::new();
    let what = match &item.source {
        Source::Link { uri, own: brought } => {
            own = brought.clone();
            let mut mirrors = item.mirror_list().uris;
            mirrors.retain(|mirror| !mirror.eq_ignore_ascii_case(uri));
            if mirrors.is_empty() {
                What::Link(uri.clone())
            } else {
                mirrors.insert(0, uri.clone());
                What::Mirrors(mirrors)
            }
        }
        Source::File { path, kind } => What::File(path.to_string_lossy().into_owned(), *kind),
    };
    let select = match &item.lookup {
        Lookup::Files(picker) => {
            let picker = picker.read(cx);
            (!picker.chosen().is_empty()).then(|| picker.select_option())
        }
        Lookup::Off
        | Lookup::Pending
        | Lookup::Running { .. }
        | Lookup::Formats(_)
        | Lookup::Failed(_) => Some(String::new()),
    };
    Entry {
        id: item.id,
        what,
        name: item.name.clone(),
        own,
        select,
        force_ytdlp: item.force_ytdlp,
        format: item.format(cx),
    }
}

async fn add(core: &RisukoCore, job: Job) -> Result<(), String> {
    let Job {
        what,
        name,
        mut options,
        ..
    } = job;
    let named = |options: &mut serde_json::Map<String, Value>| {
        if !name.is_empty() {
            options.insert("out".into(), name.clone().into());
        }
    };
    match what {
        What::Link(link) => {
            let names: &[String] = if name.is_empty() {
                &[]
            } else {
                std::slice::from_ref(&name)
            };
            core.add_links(vec![link], names, options).await.map(drop)
        }
        What::Mirrors(links) => {
            named(&mut options);
            core.add_mirrors(links, options).await.map(drop)
        }
        What::File(path, _) => {
            named(&mut options);
            let added = core.add_files(vec![path], options).await?;
            let refused = added.into_iter().find(|file| file.gid.is_none());
            refused.map_or(Ok(()), |file| Err(file.error.unwrap_or_default()))
        }
    }
}

impl AddTask {
    // What every item is added with
    pub(super) fn shared(&self, cx: &App) -> Shared {
        let mut options = serde_json::Map::new();
        self.options.read(cx).values().add_to(&mut options);
        let folder = self.folder.read(cx).path(cx);
        if !folder.is_empty() {
            options.insert("dir".into(), folder.into());
        }
        if self.is_on(Switch::Paused) {
            options.insert("pause".into(), "true".into());
        }
        if let Some(at) = self.start_at.read(cx).at() {
            options.insert("risuko-start-at".into(), at.into());
        }
        if self.is_on(Switch::OwnScript) {
            match self.own_script(cx) {
                Some(pair) => {
                    let timeout = self.script.timeout.read(cx).value().trim().parse::<u64>();
                    let timeout = timeout.ok().filter(|timeout| *timeout >= 1000);
                    let timeout = timeout.unwrap_or(DEFAULT_SCRIPT_TIMEOUT).min(300_000);
                    options.insert(
                        "risuko-completion-script-command".into(),
                        pair.command.into(),
                    );
                    options.insert("risuko-completion-script-args".into(), pair.args.into());
                    options.insert("risuko-completion-script-timeout-ms".into(), timeout.into());
                }
                None => {
                    options.insert("risuko-completion-script-enabled".into(), false.into());
                }
            }
        }
        let login = self.login.as_ref();
        Shared {
            options,
            name: self.name.read(cx).value().to_string(),
            login: login.and_then(|id| self.logins.iter().find(|sink| sink.id == *id).cloned()),
        }
    }

    fn own_script(&self, cx: &App) -> Option<ScriptPair> {
        let command = self.script.command.read(cx).value();
        let args = self.script.args.read(cx).value();
        let pair = ScriptPair::new(&command, &args);
        (!pair.command.is_empty()).then_some(pair)
    }

    // Links that may all be sources of one file
    pub(super) fn can_mirror(&self) -> bool {
        self.items.len() > 1
            && self
                .items
                .iter()
                .all(|item| item.link().is_some() && !item.is_magnet())
            && self
                .items
                .iter()
                .filter(|item| item.takes_mirrors())
                .count()
                > 1
    }

    // The lines that stop the list from being one file
    pub(super) fn not_mirrors(&self) -> Vec<String> {
        if !(self.is_on(Switch::Mirrored) && self.can_mirror()) {
            return Vec::new();
        }
        let links = self.items.iter().filter_map(Item::link);
        links
            .filter(|link| parse_mirror_list(link).uris.is_empty())
            .map(str::to_string)
            .collect()
    }

    fn entries(&self, cx: &App) -> Vec<Entry> {
        let mut entries: Vec<Entry> = self.items.iter().map(|item| entry(item, cx)).collect();
        if !(self.is_on(Switch::Mirrored) && self.can_mirror()) {
            return entries;
        }
        let links: Vec<String> = self.links().map(str::to_string).collect();
        entries.truncate(1);
        for first in &mut entries {
            first.what = What::Mirrors(links.clone());
        }
        entries
    }

    pub(super) fn is_start_past(&self, cx: &App) -> bool {
        let start = self.start_at.read(cx);
        start.at().is_some() && start.is_past()
    }

    pub(super) fn can_submit(&self, cx: &App) -> bool {
        !self.is_busy
            && self.has_input()
            && self.options.read(cx).values().is_valid()
            && self.folder.read(cx).is_usable(cx)
            && !self.is_start_past(cx)
            && self.not_mirrors().is_empty()
            && self.bad_mirrors().is_none()
    }

    // The first item with a mirror line that is not a link to a file
    fn bad_mirrors(&self) -> Option<u64> {
        let is_bad = |item: &&Item| !item.mirror_list().rejected.is_empty();
        self.items.iter().find(is_bad).map(|item| item.id)
    }

    pub(super) fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy {
            return;
        }
        self.commit_draft(window, cx);
        if self.items.is_empty() {
            toast::warning(tr("task.new-task-uris-required", cx), window, cx);
            return;
        }
        if !self.can_submit(cx) {
            match self.bad_mirrors() {
                Some(id) if self.open_item != Some(id) => self.show_item(id, window, cx),
                Some(_) => {}
                None => {
                    self.switches.insert(Switch::Advanced);
                }
            }
            toast::warning(tr("task.add-check-options", cx), window, cx);
            cx.notify();
            return;
        }
        let script = self.is_on(Switch::OwnScript).then(|| self.own_script(cx));
        let Some(pair) = script.flatten() else {
            return self.add_all(window, cx);
        };
        self.is_busy = true;
        let asked = pair.clone();
        cx.ask(
            window,
            |core| async move { core.policies.scripts.is_approved(&asked).await },
            move |dialog, is_approved, window, cx| {
                dialog.is_busy = false;
                if is_approved {
                    dialog.add_all(window, cx);
                } else {
                    dialog.ask_about_script(pair, window, cx);
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    // Nothing is added before the program that runs afterwards is allowed
    fn ask_about_script(&mut self, pair: ScriptPair, window: &mut Window, cx: &mut Context<Self>) {
        let dialog = cx.weak_entity();
        let (program, given) = pair.visible_summary();
        let mut code = format!(
            "{}: {program}",
            tr("preferences.completion-script-command", cx)
        );
        if !given.trim().is_empty() {
            code += &format!(
                "\n{}: {given}",
                tr("preferences.completion-script-args", cx)
            );
        }
        Confirm::ask("add-script", tr("preferences.completion-script", cx), cx)
            .text(tr("preferences.script-approval-text", cx))
            .code(code)
            .yes(tr("preferences.script-approval-allow", cx))
            .no(tr("preferences.script-approval-deny", cx))
            .careful()
            .over_dialog()
            .then(window, cx, move |answer, window, cx| {
                if answer == Answer::No {
                    core(cx).policies.scripts.decline(&pair);
                    toast::error(tr("task.completion-script-not-approved", cx), window, cx);
                    return;
                }
                match core(cx).policies.scripts.approve(&pair) {
                    Ok(()) => {
                        let _ = dialog.update(cx, |dialog, cx| dialog.add_all(window, cx));
                    }
                    Err(error) => toast::error(error, window, cx),
                }
            });
    }

    fn add_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // An answered question may find the list already added
        if self.is_busy || self.items.is_empty() {
            return;
        }
        let shared = self.shared(cx);
        let folder = shared.options.get("dir").and_then(Value::as_str);
        let folder = folder.map(str::to_string);
        let (mut ready, mut refused) = (Vec::new(), Vec::new());
        for job in jobs(self.entries(cx), &shared) {
            match job {
                Ok(job) => ready.push(job),
                Err((id, key)) => refused.push((id, Err(key.to_string()))),
            }
        }
        // One task stands for every link; links that arrive meanwhile are not among them
        let is_mirrored = self.is_on(Switch::Mirrored) && self.can_mirror();
        let listed: Vec<u64> = if is_mirrored {
            self.items.iter().map(|item| item.id).collect()
        } else {
            Vec::new()
        };
        self.is_busy = true;
        cx.ask(
            window,
            |core: Arc<RisukoCore>| async move {
                if let Some(folder) = folder.filter(|_| !ready.is_empty()) {
                    if let Err(error) = core.record_history_directory(&folder).await {
                        tracing::warn!("could not remember the folder: {error}");
                    }
                }
                let mut done = refused;
                for job in ready {
                    let id = job.id;
                    done.push((id, add(&core, job).await));
                }
                done
            },
            move |dialog, done, window, cx| {
                if done.iter().all(|(_, result)| result.is_ok()) {
                    dialog.items.retain(|item| !listed.contains(&item.id));
                }
                dialog.added(done, window, cx);
            },
        );
        cx.notify();
    }

    // What was added leaves the list, the rest stays with its reason
    fn added(
        &mut self,
        done: Vec<(u64, Result<(), String>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.is_busy = false;
        let total = done.len();
        let mut ok = 0;
        for (id, result) in done {
            match result {
                Ok(()) => {
                    ok += 1;
                    self.items.retain(|item| item.id != id);
                }
                Err(error) => {
                    let error = if error.starts_with("task.") {
                        tr(&error, cx)
                    } else {
                        error
                    };
                    if let Some(item) = self.items.iter_mut().find(|item| item.id == id) {
                        item.error = Some(error);
                    }
                }
            }
        }
        let t = i18n(cx);
        let (ok_text, total_text) = (ok.to_string(), total.to_string());
        if ok == total {
            let told = t.t_args("task.batch-all-success", &[("count", &ok_text)]);
            toast::success(told, window, cx);
        } else if ok > 0 {
            let parts = [("ok", ok_text.as_str()), ("total", total_text.as_str())];
            toast::warning(t.t_args("task.batch-partial-success", &parts), window, cx);
        } else {
            let reason = self.items.iter().find_map(|item| item.error.clone());
            let told = reason.filter(|_| total == 1);
            toast::error(
                told.unwrap_or_else(|| t.t("task.batch-all-failed")),
                window,
                cx,
            );
        }
        if !self.has_input() {
            let shows_downloads = self.is_on(Switch::ShowDownloads);
            self.close(cx);
            if let Some(workspace) =
                part_of_window::<Workspace>(window, cx).filter(|_| shows_downloads)
            {
                workspace.update(cx, |workspace, cx| {
                    workspace.show_filter(TaskFilter::Active, window, cx);
                });
            }
        }
        cx.notify();
    }
}
