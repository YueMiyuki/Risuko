mod actions;
mod library_tab;
mod parts;
mod search_tab;
mod uploads_tab;

use std::collections::HashSet;
use std::sync::Arc;

use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    anchored, deferred, div, px, AnyElement, AppContext as _, Context, Div, Entity,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Pixels, Point, Render,
    Styled as _, Subscription, Task, TestSupportExt as _, Window,
};
use risuko_core::i18n::I18n;
use risuko_core::slsk_view::{Connection, Download, Phase as DownloadPhase, Status};
use risuko_core::RisukoCore;

use crate::ui::model::BackgroundRefreshMode;
use crate::ui::spacing::{gap, inset, page_inset};

use super::motion::{mo_enter, EnterPreset};
use super::soulseek_model::{Filters, Flat, Library, Results, SortKey, Totals};
use risuko_engine::engine::slsk::BrowseStage;

use super::theme::RisukoPalette;
use super::widgets::{page_header, segmented_tabs, status_banner, SegTabItem};

pub(super) const ROW_H: f32 = 30.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Tab {
    Search,
    Library,
    Uploads,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Target {
    File {
        user: String,
        path: String,
        size: u64,
    },
    Folder {
        user: String,
        folder: String,
    },
    User(String),
}

pub(super) enum LibraryState {
    Empty,
    Loading {
        user: String,
        stage: Option<BrowseStage>,
        request: u64,
        _progress: Task<()>,
    },
    Failed {
        user: String,
        reason: String,
    },
    Ready(Library),
}

impl LibraryState {
    pub fn ready(&self) -> Option<&Library> {
        match self {
            LibraryState::Ready(library) => Some(library),
            LibraryState::Empty | LibraryState::Loading { .. } | LibraryState::Failed { .. } => {
                None
            }
        }
    }

    pub fn loading_user(&self) -> Option<&str> {
        match self {
            LibraryState::Loading { user, .. } => Some(user),
            LibraryState::Empty | LibraryState::Failed { .. } | LibraryState::Ready(_) => None,
        }
    }
}

pub(super) struct ContextMenu {
    pub at: Point<Pixels>,
    pub target: Target,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Phase {
    Idle,
    Starting,
    Running,
    Finished,
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Poll {
    Idle,
    InFlight(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StatusPoll {
    Idle,
    InFlight,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ViewVisibility {
    Hidden,
    Visible,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UploadSort {
    Speed,
    Queue,
    User,
    Name,
}

impl UploadSort {
    pub fn next(self) -> UploadSort {
        match self {
            UploadSort::Speed => UploadSort::Queue,
            UploadSort::Queue => UploadSort::User,
            UploadSort::User => UploadSort::Name,
            UploadSort::Name => UploadSort::Speed,
        }
    }
}

pub struct SoulseekView {
    core: Arc<RisukoCore>,
    tab: Tab,
    query: Entity<InputState>,
    user: Entity<InputState>,
    filter: Entity<InputState>,
    phase: Phase,
    poll: Poll,
    status_poll: StatusPoll,
    visibility: ViewVisibility,
    refresh_mode: BackgroundRefreshMode,
    search_id: Option<u64>,
    cursor: usize,
    generation: u64,
    auto_opened: usize,
    results: Results,
    filters: Filters,
    sort: SortKey,
    ascending: bool,
    open_users: HashSet<usize>,
    open_folders: HashSet<(usize, usize)>,
    selected: HashSet<(usize, usize, usize)>,
    flat: Vec<Flat>,
    user_counts: Vec<usize>,
    totals: Totals,
    library: LibraryState,
    library_open: HashSet<String>,
    library_folder: Option<usize>,
    library_selected: HashSet<(usize, usize)>,
    upload_sort: UploadSort,
    upload_ascending: bool,
    status: Option<Status>,
    ctx: Option<ContextMenu>,
    status_loop: Option<Task<()>>,
    tree_rows: Vec<usize>,
    tree_key: (u64, String),
    library_files_cache: Vec<usize>,
    library_files_key: (u64, Option<usize>, String),
    library_rev: u64,
    uploads: Vec<uploads_tab::UploadItem>,
    downloads: Vec<uploads_tab::DownloadItem>,
    transfer_rows: Vec<uploads_tab::TransferRow>,
    _subs: Vec<Subscription>,
}

impl Drop for SoulseekView {
    fn drop(&mut self) {
        self.release_search();
        let _ = self.abandon_browse();
    }
}

fn downloads_text(t: &I18n, downloads: &[Download]) -> String {
    if downloads.is_empty() {
        return String::new();
    }
    let count = |wanted: &[DownloadPhase]| {
        downloads
            .iter()
            .filter(|download| wanted.contains(&download.phase))
            .count()
            .to_string()
    };
    t.t_args(
        "app.soulseek-downloads-line",
        &[
            ("active", &count(&[DownloadPhase::Transferring])),
            (
                "queued",
                &count(&[DownloadPhase::Queued, DownloadPhase::Connecting]),
            ),
            (
                "waiting",
                &count(&[
                    DownloadPhase::Unreachable,
                    DownloadPhase::Offline,
                    DownloadPhase::Retrying,
                ]),
            ),
        ],
    )
}

impl SoulseekView {
    pub fn new(core: Arc<RisukoCore>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let t = core.i18n();
        let search_ph = t.t("app.soulseek-search-placeholder");
        let browse_ph = t.t("app.soulseek-browse-placeholder");
        let filter_ph = t.t("app.soulseek-library-filter");
        let query = cx.new(|cx| InputState::new(window, cx).placeholder(search_ph));
        let user = cx.new(|cx| InputState::new(window, cx).placeholder(browse_ph));
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder(filter_ph));
        let filter_sub = cx.subscribe_in(&filter, window, |_this, _, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::Change) {
                cx.notify();
            }
        });
        Self {
            core,
            tab: Tab::Search,
            query,
            user,
            filter,
            phase: Phase::Idle,
            poll: Poll::Idle,
            status_poll: StatusPoll::Idle,
            visibility: ViewVisibility::Hidden,
            refresh_mode: BackgroundRefreshMode::ForegroundOnly,
            search_id: None,
            cursor: 0,
            generation: 0,
            auto_opened: 0,
            results: Results::default(),
            filters: Filters::default(),
            sort: SortKey::Speed,
            ascending: false,
            open_users: HashSet::new(),
            open_folders: HashSet::new(),
            selected: HashSet::new(),
            flat: Vec::new(),
            user_counts: Vec::new(),
            totals: Totals::default(),
            library: LibraryState::Empty,
            library_open: HashSet::new(),
            library_folder: None,
            library_selected: HashSet::new(),
            upload_sort: UploadSort::Speed,
            upload_ascending: false,
            status: None,
            ctx: None,
            status_loop: None,
            tree_rows: Vec::new(),
            tree_key: (u64::MAX, String::new()),
            library_files_cache: Vec::new(),
            library_files_key: (u64::MAX, None, String::new()),
            library_rev: 0,
            uploads: Vec::new(),
            downloads: Vec::new(),
            transfer_rows: Vec::new(),
            _subs: vec![filter_sub],
        }
    }

    pub fn has_live_activity(&self) -> bool {
        matches!(self.phase, Phase::Starting | Phase::Running)
            || self.library.loading_user().is_some()
            || !self.uploads.is_empty()
            || !self.downloads.is_empty()
    }

    fn connection_text(&self, t: &I18n) -> (String, bool) {
        let Some(status) = &self.status else {
            return (t.t("app.soulseek-connecting"), false);
        };
        if !status.enabled {
            return (t.t("app.soulseek-disabled"), true);
        }
        match status.state {
            Connection::Error => {
                let msg = if status.error.trim().is_empty() {
                    t.t("app.soulseek-connection-error")
                } else {
                    status.error.clone()
                };
                (msg, true)
            }
            Connection::Online => (
                t.t_args("app.soulseek-online", &[("user", &status.username)]),
                false,
            ),
            Connection::Connecting => (t.t("app.soulseek-signing-in"), false),
            Connection::Idle | Connection::Disabled => (t.t("app.soulseek-connecting"), false),
        }
    }

    fn banner_text(&self, t: &I18n) -> String {
        let (connection, _) = self.connection_text(t);
        let Some(status) = self.status.as_ref() else {
            return [connection, t.t("app.soulseek-not-sharing")].join("  ·  ");
        };
        let share = if status.sharing && status.shared_files > 0 {
            t.t_args(
                "app.soulseek-sharing",
                &[
                    ("files", &status.shared_files.to_string()),
                    ("folders", &status.shared_folders.to_string()),
                ],
            )
        } else {
            t.t("app.soulseek-not-sharing")
        };
        let mut parts = vec![connection, share];
        if status.unreadable_shares > 0 {
            parts.push(t.t_args(
                "app.soulseek-unreadable",
                &[("count", &status.unreadable_shares.to_string())],
            ));
        }
        if let Some(port) = status.listen_port {
            parts.push(t.t_args("app.soulseek-listening", &[("port", &port.to_string())]));
        } else if let Some(reason) = &status.listen_error {
            parts.push(t.t_args("app.soulseek-not-listening", &[("reason", reason)]));
        }
        parts.push(downloads_text(t, &status.downloads));
        parts.retain(|part| !part.is_empty());
        parts.join("  ·  ")
    }

    fn render_tabs(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let active = match self.tab {
            Tab::Search => 0,
            Tab::Library => 1,
            Tab::Uploads => 2,
        };
        let item = |id: &'static str, key: &str, tab: Tab, cx: &mut Context<Self>| {
            SegTabItem::new(
                id,
                t.t(key),
                cx.listener(move |this, _, window, cx| this.set_tab(tab, window, cx)),
            )
        };
        let items = vec![
            item(
                "slsk-tab-search",
                "app.soulseek-tab-search",
                Tab::Search,
                cx,
            ),
            item(
                "slsk-tab-library",
                "app.soulseek-tab-library",
                Tab::Library,
                cx,
            ),
            item(
                "slsk-tab-uploads",
                "app.soulseek-tab-uploads",
                Tab::Uploads,
                cx,
            ),
        ];
        div().w(px(420.)).max_w_full().child(segmented_tabs(
            "slsk-tabs-pill",
            active,
            items,
            t.is_rtl(),
            palette,
            window,
            cx,
        ))
    }

    fn render_context_menu(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let menu = self.ctx.as_ref()?;
        let body = parts::context_menu_body(&menu.target, self, t, palette, cx);
        Some(
            deferred(anchored().position(menu.at).snap_to_window().child(body))
                .priority(10)
                .into_any_element(),
        )
    }
}

impl Render for SoulseekView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();
        let width = window.viewport_size().width;
        let header = page_header(
            "soulseek-page-title",
            t.t("app.nav-soulseek"),
            None,
            None,
            width,
            palette,
            cx,
        );
        let (_, is_error) = self.connection_text(&t);
        let tabs = self.render_tabs(&t, palette, window, cx);
        let body = match self.tab {
            Tab::Search => self.render_search_tab(&t, palette, cx),
            Tab::Library => self.render_library_tab(&t, palette, width, cx),
            Tab::Uploads => self.render_uploads_tab(&t, palette, cx),
        };
        let content = v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .px(page_inset(width))
            .pb(inset::CARD)
            .gap(gap::GROUP)
            .child(status_banner(self.banner_text(&t), is_error, palette))
            .child(h_flex().flex_row_dir(cx).w_full().child(tabs))
            .child(body);
        let mut root = v_flex()
            .id("soulseek-view")
            .flex_1()
            .h_full()
            .min_w_0()
            .bg(palette.bg)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                if this.ctx.is_some() && ev.keystroke.key == "escape" {
                    this.ctx = None;
                    cx.notify();
                }
            }))
            .child(mo_enter(
                header,
                "soulseek-header",
                EnterPreset::HeaderEnter,
                cx,
            ))
            .child(content);
        if let Some(menu) = self.render_context_menu(&t, palette, cx) {
            root = root.child(menu);
        }
        root.test_support()
    }
}
