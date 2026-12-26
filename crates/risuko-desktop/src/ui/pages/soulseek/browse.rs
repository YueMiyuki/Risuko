use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use gpui_kit::component::input::InputState;
use gpui_kit::{AppContext as _, Context, Entity, Task, Window};
use risuko_engine::engine::slsk::{BrowseStage, RemoteDir};

use super::acts::Batch;
use super::library::Library;
use super::row::Cursor;
use super::{SoulseekPage, Tab};
use crate::ui::kit::toast;
use crate::ui::shared::{core, i18n, run_on_core, tr, AskCore as _};

mod files;
mod tree;

const PROGRESS_EVERY: Duration = Duration::from_millis(300);
const TREE_WIDTH: f32 = 300.;
const STACK_BELOW: f32 = 860.;
const MAX_INDENT: usize = 8;

// Outlives the page, so a cancellation left over from a closed window never matches a new browse
static REQUESTS: AtomicU64 = AtomicU64::new(1);

pub enum Shared {
    Nothing,
    Loading {
        user: String,
        request: u64,
        stage: Option<BrowseStage>,
        _follow: Task<()>,
    },
    Failed {
        user: String,
        reason: String,
    },
    Ready(Box<Open>),
}

pub struct Open {
    pub library: Library,
    pub request: u64,
    tree: Vec<(usize, usize)>,
    pub folder: Option<usize>,
    files: Vec<usize>,
    below: usize,
    pub chosen: HashSet<usize>,
}

impl Open {
    fn new(library: Library, request: u64, filter: &str) -> Self {
        Self {
            tree: library.tree(filter),
            library,
            request,
            folder: None,
            files: Vec::new(),
            below: 0,
            chosen: HashSet::new(),
        }
    }

    // The chosen files stay chosen only while they are listed
    fn list_again(&mut self, filter: &str) {
        self.tree = self.library.tree(filter);
        self.files = self
            .folder
            .map(|folder| self.library.matching(folder, filter))
            .unwrap_or_default();
        let listed: HashSet<usize> = self.files.iter().copied().collect();
        self.chosen.retain(|id| listed.contains(id));
    }

    fn pick_folder(&mut self, folder: usize, filter: &str) {
        if self.folder != Some(folder) {
            self.chosen.clear();
        }
        self.folder = Some(folder);
        let entry = self.library.folders.get(folder);
        self.below = entry.map_or(0, |entry| self.library.subtree(&entry.path).count());
        self.list_again(filter);
    }

    pub fn choose_all(&mut self) {
        self.chosen = self.files.iter().copied().collect();
    }

    pub fn batches(&self) -> Vec<Batch> {
        let ids: Vec<usize> = self
            .files
            .iter()
            .copied()
            .filter(|id| self.chosen.contains(id))
            .collect();
        if ids.is_empty() {
            return Vec::new();
        }
        let files = ids.iter().map(|id| &self.library.files[*id]);
        vec![Batch {
            user: self.library.user.clone(),
            files: files.map(|file| (file.path.clone(), file.size)).collect(),
            ids,
        }]
    }
}

pub struct Browse {
    pub user: Entity<InputState>,
    pub filter: Entity<InputState>,
    pub shared: Shared,
    tree_cursor: Cursor,
    file_cursor: Cursor,
}

impl Browse {
    pub fn new(window: &mut Window, cx: &mut Context<SoulseekPage>) -> Self {
        Self {
            user: cx.new(|cx| InputState::new(window, cx)),
            filter: cx.new(|cx| InputState::new(window, cx)),
            shared: Shared::Nothing,
            tree_cursor: Cursor::new(cx),
            file_cursor: Cursor::new(cx),
        }
    }

    pub fn open_library(&mut self) -> Option<&mut Open> {
        match &mut self.shared {
            Shared::Ready(open) => Some(open),
            Shared::Nothing | Shared::Loading { .. } | Shared::Failed { .. } => None,
        }
    }

    pub fn open(&self) -> Option<&Open> {
        match &self.shared {
            Shared::Ready(open) => Some(open),
            Shared::Nothing | Shared::Loading { .. } | Shared::Failed { .. } => None,
        }
    }

    pub fn library_of(&self, user: &str) -> Option<&Library> {
        let open = self.open()?;
        (open.library.user == user).then_some(&open.library)
    }

    pub fn abandon(&mut self, cx: &gpui_kit::App) {
        let Shared::Loading { user, request, .. } = &self.shared else {
            return;
        };
        let (user, request) = (user.clone(), *request);
        self.shared = Shared::Nothing;
        drop(run_on_core(&core(cx), move |core| async move {
            core.slsk_cancel_browse(&user, request).await;
        }));
    }

    pub fn refilter(&mut self, cx: &gpui_kit::App) {
        let filter = self.filter.read(cx).value().to_string();
        self.tree_cursor.start_over();
        self.file_cursor.start_over();
        if let Some(open) = self.open_library() {
            open.list_again(&filter);
        }
    }
}

impl SoulseekPage {
    pub(super) fn browse(&mut self, user: &str, window: &mut Window, cx: &mut Context<Self>) {
        let user = user.trim().to_string();
        if user.is_empty() {
            toast::warning(tr("app.soulseek-need-user", cx), window, cx);
            return;
        }
        self.tab = Tab::Library;
        cx.notify();
        if matches!(&self.browse.shared, Shared::Loading { user: at, .. } if *at == user) {
            return;
        }
        self.browse.abandon(cx);
        self.browse.tree_cursor.start_over();
        self.browse.file_cursor.start_over();
        let request = REQUESTS.fetch_add(1, Ordering::Relaxed);
        self.browse.shared = Shared::Loading {
            user: user.clone(),
            request,
            stage: None,
            _follow: self.follow_browse(user.clone(), window, cx),
        };
        let name = user.clone();
        self.browse
            .user
            .update(cx, |input, cx| input.set_value(name, window, cx));
        cx.ask(
            window,
            move |core| async move {
                let dirs: Vec<RemoteDir> = core.slsk_browse(&user, request).await?;
                tokio::task::spawn_blocking(move || Library::new(user, dirs))
                    .await
                    .map_err(|error| error.to_string())
            },
            move |page, answer, window, cx| page.browsed(request, answer, window, cx),
        );
    }

    fn browsed(
        &mut self,
        request: u64,
        answer: Result<Library, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Shared::Loading {
            user, request: at, ..
        } = &self.browse.shared
        else {
            return;
        };
        if *at != request {
            return;
        }
        let user = user.clone();
        self.browse.shared = match answer {
            Ok(library) => {
                let count = library.files.len().to_string();
                let args = [("user", user.as_str()), ("count", &count)];
                let loaded = i18n(cx).t_args("app.soulseek-library-loaded", &args);
                toast::success(loaded, window, cx);
                let filter = self.browse.filter.read(cx).value().to_string();
                Shared::Ready(Box::new(Open::new(library, request, &filter)))
            }
            Err(reason) => {
                toast::error(reason.clone(), window, cx);
                Shared::Failed { user, reason }
            }
        };
        self.ask_status(window, cx);
        cx.notify();
    }

    fn follow_browse(&self, user: String, window: &Window, cx: &mut Context<Self>) -> Task<()> {
        let core = core(cx);
        cx.spawn_in(window, async move |page, cx| loop {
            cx.background_executor().timer(PROGRESS_EVERY).await;
            let name = user.clone();
            let asked = run_on_core(&core, move |core| async move {
                core.slsk_browse_stage(&name).await
            });
            let Ok(current) = asked.await else {
                break;
            };
            let is_gone = page
                .update(cx, |page, cx| {
                    if let Shared::Loading { stage, .. } = &mut page.browse.shared {
                        if *stage != current {
                            *stage = current;
                            cx.notify();
                        }
                    }
                })
                .is_err();
            if is_gone {
                break;
            }
        })
    }
}
