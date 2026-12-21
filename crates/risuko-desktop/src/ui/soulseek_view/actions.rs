use std::collections::HashMap;
use std::time::Duration;

use gpui_kit::{Context, Task, Window};
use serde_json::Value;

use crate::ui::soulseek_model::{Flat, Library, View};
use crate::ui::{run_on_core, toast};

use super::{LibraryState, Phase, Poll, SoulseekView, Tab};

const POLL_EVERY: Duration = Duration::from_millis(500);
const STATUS_EVERY: Duration = Duration::from_secs(2);
const BROWSE_PROGRESS_EVERY: Duration = Duration::from_millis(300);
const AUTO_OPEN_USERS: usize = 25;

impl SoulseekView {
    pub fn set_visible(&mut self, visible: bool, window: &mut Window, cx: &mut Context<Self>) {
        if visible {
            self.fetch_status(window, cx);
            self.ensure_status_loop(window, cx);
        } else {
            self.status_loop = None;
        }
    }

    pub fn refresh_status(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.fetch_status(window, cx);
    }

    fn fetch_status(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        toast::spawn_core_result(
            &self.core,
            |c| async move { c.slsk_status().await },
            window,
            cx,
            |view, result, _, cx| {
                if let Ok(status) = result {
                    view.status = Some(status);
                    view.rebuild_transfers();
                    cx.notify();
                }
            },
        );
    }

    fn ensure_status_loop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.status_loop.is_some() {
            return;
        }
        self.status_loop = Some(cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(STATUS_EVERY).await;
            let alive = this
                .update_in(cx, |view, window, cx| view.fetch_status(window, cx))
                .is_ok();
            if !alive {
                break;
            }
        }));
    }

    pub(super) fn set_tab(&mut self, tab: Tab, _window: &mut Window, cx: &mut Context<Self>) {
        self.tab = tab;
        self.ctx = None;
        cx.notify();
    }

    pub(super) fn rebuild(&mut self) {
        let view = View {
            filters: &self.filters,
            sort: self.sort,
            ascending: self.ascending,
            open_users: &self.open_users,
            open_folders: &self.open_folders,
        };
        let (flat, totals) = crate::ui::soulseek_model::flatten(&self.results, &view);
        self.flat = flat;
        self.totals = totals;
    }

    pub(super) fn start_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.query.read(cx).value().trim().to_string();
        if text.is_empty() {
            toast::warning(self.core.i18n().t("app.soulseek-need-text"), window, cx);
            return;
        }
        self.release_search();
        self.generation += 1;
        let generation = self.generation;
        self.phase = Phase::Starting;
        self.results = Default::default();
        self.auto_opened = 0;
        self.open_users.clear();
        self.open_folders.clear();
        self.selected.clear();
        self.cursor = 0;
        self.rebuild();
        cx.notify();
        toast::spawn_core_result(
            &self.core,
            move |c| async move { c.slsk_search_start(&text).await },
            window,
            cx,
            move |view, result, window, cx| {
                if view.generation != generation {
                    return;
                }
                match result {
                    Ok(id) => {
                        view.search_id = Some(id);
                        view.phase = Phase::Running;
                        view.poll_loop(generation, window, cx);
                    }
                    Err(error) => {
                        view.phase = Phase::Idle;
                        toast::error(error, window, cx);
                        view.fetch_status(window, cx);
                    }
                }
                cx.notify();
            },
        );
    }

    fn release_search(&mut self) {
        if let Some(id) = self.search_id.take() {
            drop(crate::ui::run_on_core(&self.core, move |c| async move {
                c.slsk_search_stop(id, true).await
            }));
        }
    }

    pub(super) fn stop_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.search_id else {
            return;
        };
        self.phase = Phase::Stopped;
        toast::spawn_core_result(
            &self.core,
            move |c| async move { Ok(c.slsk_search_stop(id, false).await) },
            window,
            cx,
            |_, _, _, cx| cx.notify(),
        );
        cx.notify();
    }

    fn poll_loop(&mut self, generation: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.poll_once(window, cx);
        cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(POLL_EVERY).await;
            let keep = this
                .update_in(cx, |view, window, cx| {
                    if view.generation != generation || view.phase != Phase::Running {
                        return false;
                    }
                    view.poll_once(window, cx);
                    true
                })
                .unwrap_or(false);
            if !keep {
                break;
            }
        })
        .detach();
    }

    fn poll_once(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.search_id else {
            return;
        };
        if self.poll == Poll::InFlight {
            return;
        }
        self.poll = Poll::InFlight;
        let (cursor, generation) = (self.cursor, self.generation);
        toast::spawn_core_result(
            &self.core,
            move |c| async move { c.slsk_search_poll(id, cursor).await },
            window,
            cx,
            move |view, result, window, cx| {
                view.poll = Poll::Idle;
                if view.generation != generation {
                    return;
                }
                match result {
                    Ok(value) => view.apply_poll(&value, window, cx),
                    Err(_) => view.phase = Phase::Finished,
                }
                cx.notify();
            },
        );
    }

    fn apply_poll(&mut self, value: &Value, window: &mut Window, cx: &mut Context<Self>) {
        let batch = value
            .get("results")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let next = value
            .get("next")
            .and_then(Value::as_u64)
            .map_or(self.cursor, |n| n as usize);
        let total = value
            .get("responses")
            .and_then(Value::as_u64)
            .map_or(next, |n| n as usize);
        if !batch.is_empty() {
            self.results.ingest(&batch);
            self.auto_open_new_users();
            self.rebuild();
        }
        self.cursor = next;
        let running = value.get("state").and_then(Value::as_str) == Some("running");
        if next < total {
            self.poll_once(window, cx);
        } else if !running && self.phase == Phase::Running {
            self.phase = Phase::Finished;
            self.fetch_status(window, cx);
        }
    }

    fn auto_open_new_users(&mut self) {
        for at in self.auto_opened..self.results.users.len() {
            if at < AUTO_OPEN_USERS {
                self.open_users.insert(at);
                let folders = self.results.users[at].folders.len();
                if folders <= 3 {
                    self.open_folders.extend((0..folders).map(|f| (at, f)));
                }
            }
        }
        self.auto_opened = self.results.users.len();
    }

    pub(super) fn toggle_user(&mut self, user: usize, cx: &mut Context<Self>) {
        if !self.open_users.remove(&user) {
            self.open_users.insert(user);
        }
        self.rebuild();
        cx.notify();
    }

    pub(super) fn toggle_folder(&mut self, user: usize, folder: usize, cx: &mut Context<Self>) {
        if !self.open_folders.remove(&(user, folder)) {
            self.open_folders.insert((user, folder));
        }
        self.rebuild();
        cx.notify();
    }

    pub(super) fn expand_all(&mut self, open: bool, cx: &mut Context<Self>) {
        self.open_users.clear();
        self.open_folders.clear();
        if open {
            for (at, user) in self.results.users.iter().enumerate() {
                self.open_users.insert(at);
                self.open_folders
                    .extend((0..user.folders.len()).map(|f| (at, f)));
            }
        }
        self.rebuild();
        cx.notify();
    }

    pub(super) fn toggle_file(&mut self, key: (usize, usize, usize), cx: &mut Context<Self>) {
        if !self.selected.remove(&key) {
            self.selected.insert(key);
        }
        cx.notify();
    }

    pub(super) fn folder_keys(&self, user: usize, folder: usize) -> Vec<(usize, usize, usize)> {
        let group = &self.results.users[user].folders[folder];
        group
            .files
            .iter()
            .enumerate()
            .filter(|(_, file)| self.filters.accepts_file(file))
            .map(|(i, _)| (user, folder, i))
            .collect()
    }

    pub(super) fn user_keys(&self, user: usize) -> Vec<(usize, usize, usize)> {
        (0..self.results.users[user].folders.len())
            .flat_map(|f| self.folder_keys(user, f))
            .collect()
    }

    pub(super) fn set_keys(
        &mut self,
        keys: Vec<(usize, usize, usize)>,
        on: bool,
        cx: &mut Context<Self>,
    ) {
        for key in keys {
            if on {
                self.selected.insert(key);
            } else {
                self.selected.remove(&key);
            }
        }
        cx.notify();
    }

    pub(super) fn select_all_visible(&mut self, cx: &mut Context<Self>) {
        let keys: Vec<_> = self
            .flat
            .iter()
            .filter_map(|row| match row {
                Flat::File(u, f, i) => Some((*u, *f, *i)),
                Flat::User(_) | Flat::Folder(..) => None,
            })
            .collect();
        self.set_keys(keys, true, cx);
    }

    pub(super) fn selected_count(&self) -> usize {
        self.selected.len() + self.library_selected.len()
    }

    pub(super) fn clear_selection(&mut self, cx: &mut Context<Self>) {
        self.selected.clear();
        self.library_selected.clear();
        cx.notify();
    }

    pub(super) fn download_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut by_user: HashMap<String, Vec<(String, u64)>> = HashMap::new();
        for (u, f, i) in &self.selected {
            let user = &self.results.users[*u];
            let file = &user.folders[*f].files[*i];
            by_user
                .entry(user.user.clone())
                .or_default()
                .push((file.path.clone(), file.size));
        }
        if let Some(library) = self.library.ready() {
            for (f, i) in &self.library_selected {
                let file = &library.folders[*f].files[*i];
                by_user
                    .entry(library.user.clone())
                    .or_default()
                    .push((file.path.clone(), file.size));
            }
        }
        self.selected.clear();
        self.library_selected.clear();
        for (user, files) in by_user {
            self.download_files(user, files, None, window, cx);
        }
        cx.notify();
    }

    pub(super) fn download_files(
        &mut self,
        user: String,
        files: Vec<(String, u64)>,
        folder: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        toast::spawn_core_result(
            &self.core,
            move |c| async move { c.slsk_download_files(&user, files, folder.as_deref()).await },
            window,
            cx,
            |view, result, window, cx| match result {
                Ok(count) => toast::success(
                    view.core.i18n().t_args(
                        "app.soulseek-folder-added",
                        &[("count", &count.to_string())],
                    ),
                    window,
                    cx,
                ),
                Err(error) => toast::error(error, window, cx),
            },
        );
    }

    pub(super) fn toggle_library_folder(&mut self, path: &str, cx: &mut Context<Self>) {
        if !self.library_open.remove(path) {
            self.library_open.insert(path.to_string());
        }
        self.library_rev += 1;
        cx.notify();
    }

    pub(super) fn toggle_library_file(&mut self, key: (usize, usize), cx: &mut Context<Self>) {
        if !self.library_selected.remove(&key) {
            self.library_selected.insert(key);
        }
        cx.notify();
    }

    fn local_folder_files(&self, user: &str, folder: &str) -> Vec<(String, u64)> {
        match self.library.ready() {
            Some(library) if library.user == user => library
                .subtree(folder)
                .into_iter()
                .map(|file| (file.path.clone(), file.size))
                .collect(),
            Some(_) | None => Vec::new(),
        }
    }

    pub(super) fn download_folder(
        &mut self,
        user: String,
        folder: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let local = self.local_folder_files(&user, &folder);
        if !local.is_empty() {
            self.download_files(user, local, Some(folder), window, cx);
            return;
        }
        toast::info(
            self.core.i18n().t("app.soulseek-folder-requesting"),
            window,
            cx,
        );
        toast::spawn_core_result(
            &self.core,
            move |c| async move { c.slsk_download_folder(&user, &folder).await },
            window,
            cx,
            |view, result, window, cx| match result {
                Ok(count) => toast::success(
                    view.core.i18n().t_args(
                        "app.soulseek-folder-added",
                        &[("count", &count.to_string())],
                    ),
                    window,
                    cx,
                ),
                Err(error) => toast::error(error, window, cx),
            },
        );
    }

    pub(super) fn browse_user(
        &mut self,
        user: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let user = user.trim().to_string();
        if user.is_empty() {
            toast::warning(self.core.i18n().t("app.soulseek-need-user"), window, cx);
            return;
        }
        self.tab = Tab::Library;
        if self.library.loading_user() == Some(user.as_str()) {
            cx.notify();
            return;
        }
        self.abandon_browse(window, cx);
        self.library_folder = None;
        self.library_open.clear();
        self.library_selected.clear();
        self.library_rev += 1;
        self.library_requests += 1;
        let request = self.library_requests;
        self.library = LibraryState::Loading {
            user: user.clone(),
            stage: None,
            request,
            _progress: self.follow_browse(user.clone(), window, cx),
        };
        let name = user.clone();
        self.user
            .update(cx, |input, cx| input.set_value(name, window, cx));
        cx.notify();
        let wanted = user.clone();
        toast::spawn_core_result(
            &self.core,
            move |c| async move {
                let dirs = c.slsk_browse(&user).await?;
                tokio::task::spawn_blocking(move || Library::from_dirs(user, dirs))
                    .await
                    .map_err(|error| error.to_string())
            },
            window,
            cx,
            move |view, result, window, cx| view.finish_browse(wanted, request, result, window, cx),
        );
    }

    fn finish_browse(
        &mut self,
        user: String,
        request: u64,
        result: Result<Library, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = matches!(
            &self.library,
            LibraryState::Loading { request: wanted, .. } if *wanted == request
        );
        if !current {
            return;
        }
        self.library = match result {
            Ok(library) => LibraryState::Ready(library),
            Err(reason) => {
                toast::error(reason.clone(), window, cx);
                LibraryState::Failed { user, reason }
            }
        };
        self.library_rev += 1;
        self.fetch_status(window, cx);
        cx.notify();
    }

    fn follow_browse(&self, user: String, window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        let core = self.core.clone();
        cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(BROWSE_PROGRESS_EVERY).await;
            let name = user.clone();
            let reply = run_on_core(&core, move |c| async move {
                Ok::<_, String>(c.slsk_browse_stage(&name).await)
            });
            let Ok(Ok(current)) = reply.await else {
                continue;
            };
            let alive = this.update(cx, |view, cx| {
                if let LibraryState::Loading { stage, .. } = &mut view.library {
                    if *stage != current {
                        *stage = current;
                        cx.notify();
                    }
                }
            });
            if alive.is_err() {
                break;
            }
        })
    }

    fn abandon_browse(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<String> {
        let user = self.library.loading_user()?.to_string();
        self.library = LibraryState::Empty;
        let name = user.clone();
        toast::spawn_core_result(
            &self.core,
            move |c| async move { Ok(c.slsk_cancel_browse(&name).await) },
            window,
            cx,
            |_, _: Result<bool, String>, _, _| {},
        );
        Some(user)
    }

    pub(super) fn cancel_browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(user) = self.abandon_browse(window, cx) {
            let message = self
                .core
                .i18n()
                .t_args("app.soulseek-library-cancelled", &[("user", &user)]);
            toast::info(message, window, cx);
        }
        cx.notify();
    }

    pub(super) fn copy_text(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let done = self.core.i18n().t("app.soulseek-copied");
        toast::copy_text(&self.core, text, done, window, cx);
    }

    pub(super) fn copy_link(
        &mut self,
        user: &str,
        path: &str,
        size: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let link = risuko_core::slsk_ops::link(user, path, Some(size));
        self.copy_text(link, window, cx);
    }

    pub(super) fn cancel_upload(
        &mut self,
        user: String,
        path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        toast::spawn_core_result(
            &self.core,
            move |c| async move { Ok(c.slsk_cancel_upload(&user, &path).await) },
            window,
            cx,
            |view, _, window, cx| view.fetch_status(window, cx),
        );
    }
}
