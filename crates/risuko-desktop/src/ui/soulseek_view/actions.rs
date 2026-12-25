use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use gpui_kit::{Context, Focusable as _, Task, Window};
use risuko_core::slsk_view::{SearchPoll, SearchState};

use crate::ui::model::BackgroundRefreshMode;
use crate::ui::soulseek_model::{base_name, Library, View};
use crate::ui::{run_on_core, toast};

use super::{LibraryState, Phase, Poll, SoulseekView, StatusPoll, Tab, ViewVisibility};

const POLL_EVERY: Duration = Duration::from_millis(500);
const STATUS_EVERY: Duration = Duration::from_secs(2);
const BROWSE_PROGRESS_EVERY: Duration = Duration::from_millis(300);
const AUTO_OPEN_USERS: usize = 25;
// Outlives the view, so a cancellation left over from a closed window never matches a new browse
static BROWSE_REQUESTS: AtomicU64 = AtomicU64::new(1);

impl SoulseekView {
    pub fn set_visible(&mut self, visible: bool, window: &mut Window, cx: &mut Context<Self>) {
        if visible {
            self.visibility = ViewVisibility::Visible;
            self.fetch_status(window, cx);
            self.ensure_status_loop(window, cx);
        } else {
            self.visibility = ViewVisibility::Hidden;
            self.ctx = None;
            self.status_loop = None;
        }
    }

    pub fn set_background_refresh(&mut self, mode: BackgroundRefreshMode) {
        self.refresh_mode = mode;
    }

    pub fn refresh_if_visible(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.visibility == ViewVisibility::Visible
            && self.refresh_mode.should_refresh_window(window)
        {
            self.fetch_status(window, cx);
        }
    }

    pub fn sync_locale_ui(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let t = self.core.i18n();
        let search_ph = t.t("app.soulseek-search-placeholder");
        let browse_ph = t.t("app.soulseek-browse-placeholder");
        let filter_ph = t.t("app.soulseek-library-filter");
        self.query
            .update(cx, |s, cx| s.set_placeholder(search_ph, window, cx));
        self.user
            .update(cx, |s, cx| s.set_placeholder(browse_ph, window, cx));
        self.filter
            .update(cx, |s, cx| s.set_placeholder(filter_ph, window, cx));
    }

    pub fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.tab {
            Tab::Search | Tab::Uploads => {
                self.tab = Tab::Search;
                self.query.focus_handle(cx).focus(window, cx);
            }
            Tab::Library => {
                self.filter.focus_handle(cx).focus(window, cx);
            }
        }
        cx.notify();
    }

    pub fn select_all_active(&mut self, cx: &mut Context<Self>) {
        self.select_all_visible(cx);
    }

    pub(super) fn fetch_status(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.status_poll == StatusPoll::InFlight {
            return;
        }
        self.status_poll = StatusPoll::InFlight;
        toast::spawn_core_result(
            &self.core,
            |c| async move { c.slsk_status().await },
            window,
            cx,
            |view, result, _, cx| {
                view.status_poll = StatusPoll::Idle;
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
                .update_in(cx, |view, window, cx| {
                    if view.refresh_mode.should_refresh_window(window) {
                        view.fetch_status(window, cx);
                    }
                })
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
        let out = crate::ui::soulseek_model::flatten(&self.results, &view);
        self.flat = out.rows;
        self.user_counts = out.user_counts;
        self.totals = out.totals;
        self.prune_hidden_selection();
    }

    fn prune_hidden_selection(&mut self) {
        self.selected.retain(|(u, f, i)| {
            self.results
                .users
                .get(*u)
                .filter(|user| self.filters.accepts_user(user))
                .and_then(|user| user.folders.get(*f))
                .and_then(|folder| folder.files.get(*i))
                .is_some_and(|file| self.filters.accepts_file(file))
        });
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
        self.poll = Poll::Idle;
        self.results = Default::default();
        self.auto_opened = 0;
        let started = self
            .core
            .i18n()
            .t_args("app.soulseek-search-started", &[("query", &text)]);
        toast::info(started, window, cx);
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
                    if let Ok(id) = result {
                        view.end_search(id, true);
                    }
                    return;
                }
                match result {
                    // Stop was pressed while the search was still being sent
                    Ok(id) if view.phase == Phase::Stopped => {
                        view.search_id = Some(id);
                        view.end_search(id, false);
                    }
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

    pub(super) fn release_search(&mut self) {
        if let Some(id) = self.search_id.take() {
            self.end_search(id, true);
        }
    }

    fn end_search(&self, id: u64, remove: bool) {
        drop(run_on_core(&self.core, move |c| async move {
            c.slsk_search_stop(id, remove).await
        }));
    }

    pub(super) fn stop_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.phase = Phase::Stopped;
        if let Some(id) = self.search_id {
            self.end_search(id, false);
        }
        toast::info(self.core.i18n().t("app.soulseek-search-halted"), window, cx);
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
        let generation = self.generation;
        if self.poll == Poll::InFlight(generation) {
            return;
        }
        self.poll = Poll::InFlight(generation);
        let cursor = self.cursor;
        toast::spawn_core_result(
            &self.core,
            move |c| async move { c.slsk_search_poll(id, cursor).await },
            window,
            cx,
            move |view, result, window, cx| {
                if view.poll == Poll::InFlight(generation) {
                    view.poll = Poll::Idle;
                }
                if view.generation != generation {
                    return;
                }
                match result {
                    Ok(poll) => view.apply_poll(&poll, window, cx),
                    Err(error) => {
                        view.phase = Phase::Finished;
                        toast::error(error, window, cx);
                    }
                }
                cx.notify();
            },
        );
    }

    fn apply_poll(&mut self, poll: &SearchPoll, window: &mut Window, cx: &mut Context<Self>) {
        if !poll.results.is_empty() {
            self.results.ingest(&poll.results);
            self.auto_open_new_users();
            self.rebuild();
        }
        self.cursor = poll.next;
        if poll.next < poll.responses {
            self.poll_once(window, cx);
        } else if poll.state != SearchState::Running && self.phase == Phase::Running {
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
        let Some(group) = self
            .results
            .users
            .get(user)
            .and_then(|u| u.folders.get(folder))
        else {
            return Vec::new();
        };
        group
            .files
            .iter()
            .enumerate()
            .filter(|(_, file)| self.filters.accepts_file(file))
            .map(|(i, _)| (user, folder, i))
            .collect()
    }

    pub(super) fn user_keys(&self, user: usize) -> Vec<(usize, usize, usize)> {
        let Some(group) = self.results.users.get(user) else {
            return Vec::new();
        };
        (0..group.folders.len())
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
        match self.tab {
            Tab::Search => {
                let mut keys = Vec::new();
                for (u, user) in self.results.users.iter().enumerate() {
                    if !self.filters.accepts_user(user) {
                        continue;
                    }
                    for (f, folder) in user.folders.iter().enumerate() {
                        for (i, file) in folder.files.iter().enumerate() {
                            if self.filters.accepts_file(file) {
                                keys.push((u, f, i));
                            }
                        }
                    }
                }
                self.set_keys(keys, true, cx);
            }
            Tab::Library => {
                if let Some(folder) = self.library_folder {
                    self.refresh_library_files();
                    self.library_selected = self
                        .library_files_cache
                        .iter()
                        .map(|file| (folder, *file))
                        .collect();
                    cx.notify();
                }
            }
            Tab::Uploads => {}
        }
    }

    // Each tab acts on its own selection, the other one is not on screen
    pub(super) fn selected_count(&self) -> usize {
        match self.tab {
            Tab::Search => self.selected.len(),
            Tab::Library => self.library_selected.len(),
            Tab::Uploads => 0,
        }
    }

    pub(super) fn clear_selection(&mut self, cx: &mut Context<Self>) {
        match self.tab {
            Tab::Search => self.selected.clear(),
            Tab::Library => self.library_selected.clear(),
            Tab::Uploads => {}
        }
        cx.notify();
    }

    fn collect_selected_batches(&mut self) -> Vec<SelectedBatch> {
        let mut by_user: HashMap<String, SelectedBatch> = HashMap::new();
        match self.tab {
            Tab::Search => {
                self.prune_hidden_selection();
                for &(u, f, i) in &self.selected {
                    let Some(user) = self.results.users.get(u) else {
                        continue;
                    };
                    let Some(file) = user.folders.get(f).and_then(|dir| dir.files.get(i)) else {
                        continue;
                    };
                    let batch = by_user
                        .entry(user.user.clone())
                        .or_insert_with(|| SelectedBatch::new(user.user.clone()));
                    batch.files.push((file.path.clone(), file.size));
                    batch.search_keys.push((u, f, i));
                }
            }
            Tab::Library => {
                if let Some(library) = self.library.ready() {
                    let filter = self.tree_key.1.clone();
                    let allowed: HashSet<(usize, usize)> = self
                        .library_folder
                        .map(|folder| {
                            library
                                .matching_files(folder, &filter)
                                .into_iter()
                                .map(|i| (folder, i))
                                .collect()
                        })
                        .unwrap_or_default();
                    for &(f, i) in &self.library_selected {
                        if !allowed.contains(&(f, i)) {
                            continue;
                        }
                        let Some(file) = library.folders.get(f).and_then(|dir| dir.files.get(i))
                        else {
                            continue;
                        };
                        let batch = by_user
                            .entry(library.user.clone())
                            .or_insert_with(|| SelectedBatch::new(library.user.clone()));
                        batch.files.push((file.path.clone(), file.size));
                        batch.lib_keys.push((f, i));
                    }
                }
            }
            Tab::Uploads => {}
        }
        by_user.into_values().collect()
    }

    pub(super) fn download_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let batches = self.collect_selected_batches();
        if batches.is_empty() {
            return;
        }
        let tab = self.tab;
        let single_name = (batches.len() == 1)
            .then(|| {
                batches
                    .first()
                    .filter(|batch| batch.files.len() == 1)
                    .and_then(|batch| batch.files.first())
                    .map(|(path, _)| base_name(path).to_string())
            })
            .flatten();
        toast::spawn_core_result(
            &self.core,
            move |c| async move {
                let mut total = 0usize;
                let mut done = Vec::new();
                let mut last_err = None;
                for batch in batches {
                    match c.slsk_download_files(&batch.user, batch.files, None).await {
                        Ok(count) => {
                            total += count;
                            done.push((batch.search_keys, batch.lib_keys));
                        }
                        Err(error) => last_err = Some(error),
                    }
                }
                if total == 0 {
                    Err(last_err.unwrap_or_else(|| "No files added".into()))
                } else {
                    Ok((total, done, last_err))
                }
            },
            window,
            cx,
            move |view, result, window, cx| match result {
                Ok((count, done, partial_err)) => {
                    for (search_keys, lib_keys) in done {
                        match tab {
                            Tab::Search => {
                                for key in search_keys {
                                    view.selected.remove(&key);
                                }
                            }
                            Tab::Library => {
                                for key in lib_keys {
                                    view.library_selected.remove(&key);
                                }
                            }
                            Tab::Uploads => {}
                        }
                    }
                    let msg = added_message(&view.core.i18n(), count, single_name.as_deref());
                    toast::success(msg, window, cx);
                    if let Some(error) = partial_err {
                        toast::error(error, window, cx);
                    }
                    view.fetch_status(window, cx);
                    cx.notify();
                }
                Err(error) => toast::error(error, window, cx),
            },
        );
    }

    pub(super) fn download_files(
        &mut self,
        user: String,
        files: Vec<(String, u64)>,
        folder: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let single_name = (files.len() == 1)
            .then(|| files.first().map(|(path, _)| base_name(path).to_string()))
            .flatten();
        toast::spawn_core_result(
            &self.core,
            move |c| async move { c.slsk_download_files(&user, files, folder.as_deref()).await },
            window,
            cx,
            move |view, result, window, cx| match result {
                Ok(count) => {
                    let msg = added_message(&view.core.i18n(), count, single_name.as_deref());
                    toast::success(msg, window, cx);
                    view.fetch_status(window, cx);
                }
                Err(error) => toast::error(error, window, cx),
            },
        );
    }

    pub(super) fn toggle_library_folder(&mut self, path: &str, cx: &mut Context<Self>) {
        let key = path.to_lowercase();
        if !self.library_open.remove(&key) {
            self.library_open.insert(key);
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

    fn local_folder_files(&self, user: &str, folder: &str) -> Option<Vec<(String, u64)>> {
        match self.library.ready() {
            Some(library) if library.user == user => Some(
                library
                    .subtree(folder)
                    .into_iter()
                    .map(|file| (file.path.clone(), file.size))
                    .collect(),
            ),
            Some(_) | None => None,
        }
    }

    pub(super) fn download_folder(
        &mut self,
        user: String,
        folder: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(local) = self.local_folder_files(&user, &folder) {
            if local.is_empty() {
                toast::info(self.core.i18n().t("app.soulseek-folder-empty"), window, cx);
            } else {
                self.download_files(user, local, Some(folder), window, cx);
            }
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
                Ok(count) => {
                    toast::success(
                        view.core.i18n().t_args(
                            "app.soulseek-folder-added",
                            &[("count", &count.to_string())],
                        ),
                        window,
                        cx,
                    );
                    view.fetch_status(window, cx);
                }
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
        self.ctx = None;
        self.tab = Tab::Library;
        if self.library.loading_user() == Some(user.as_str()) {
            cx.notify();
            return;
        }
        self.abandon_browse();
        self.library_folder = None;
        self.library_open.clear();
        self.library_selected.clear();
        self.library_rev += 1;
        let request = BROWSE_REQUESTS.fetch_add(1, Ordering::Relaxed);
        let connecting = self
            .core
            .i18n()
            .t_args("app.soulseek-library-connecting", &[("user", &user)]);
        toast::info(connecting, window, cx);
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
                let dirs = c.slsk_browse(&user, request).await?;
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
            Ok(library) => {
                let loaded = self.core.i18n().t_args(
                    "app.soulseek-library-loaded",
                    &[("user", &user), ("count", &library.files.to_string())],
                );
                toast::success(loaded, window, cx);
                LibraryState::Ready(library)
            }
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

    pub(super) fn abandon_browse(&mut self) -> Option<String> {
        let LibraryState::Loading { user, request, .. } = &self.library else {
            return None;
        };
        let (user, request) = (user.clone(), *request);
        self.library = LibraryState::Empty;
        let name = user.clone();
        drop(run_on_core(&self.core, move |c| async move {
            c.slsk_cancel_browse(&name, request).await
        }));
        Some(user)
    }

    pub(super) fn cancel_browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(user) = self.abandon_browse() {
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
        let name = user.clone();
        toast::spawn_core_result(
            &self.core,
            move |c| async move { Ok(c.slsk_cancel_upload(&name, &path).await) },
            window,
            cx,
            move |view, result: Result<bool, String>, window, cx| {
                match result {
                    Ok(true) => toast::success(
                        view.core
                            .i18n()
                            .t_args("app.soulseek-upload-cancelled", &[("user", &user)]),
                        window,
                        cx,
                    ),
                    Ok(false) => {
                        toast::info(view.core.i18n().t("app.soulseek-upload-gone"), window, cx)
                    }
                    Err(error) => toast::error(error, window, cx),
                }
                view.fetch_status(window, cx);
            },
        );
    }
}

struct SelectedBatch {
    user: String,
    files: Vec<(String, u64)>,
    search_keys: Vec<(usize, usize, usize)>,
    lib_keys: Vec<(usize, usize)>,
}

impl SelectedBatch {
    fn new(user: String) -> Self {
        Self {
            user,
            files: Vec::new(),
            search_keys: Vec::new(),
            lib_keys: Vec::new(),
        }
    }
}

fn added_message(t: &risuko_core::i18n::I18n, count: usize, single_name: Option<&str>) -> String {
    if count == 1 {
        if let Some(name) = single_name {
            return t.t_args("app.soulseek-added", &[("name", name)]);
        }
    }
    t.t_args(
        "app.soulseek-folder-added",
        &[("count", &count.to_string())],
    )
}
