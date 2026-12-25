use std::collections::HashSet;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::input::InputState;
use gpui_kit::{AppContext as _, Context, Entity, Task, Window};
use risuko_core::slsk_view::{SearchPoll, SearchState};

use super::acts::Batch;
use super::results::{Filters, Listing, Results, Row, SortKey};
use super::row::{Chosen, Cursor};
use super::SoulseekPage;
use crate::ui::kit::{toast, Btn};
use crate::ui::shared::{core, run_on_core, tr, AskCore as _};

mod rows;
mod view;

const POLL_EVERY: Duration = Duration::from_millis(500);

pub enum Phase {
    Idle,
    Starting,
    Running { id: u64 },
    Finished { id: u64 },
    Stopped { id: Option<u64> },
}

impl Phase {
    fn id(&self) -> Option<u64> {
        match self {
            Phase::Running { id } | Phase::Finished { id } => Some(*id),
            Phase::Stopped { id } => *id,
            Phase::Idle | Phase::Starting => None,
        }
    }

    pub fn is_busy(&self) -> bool {
        matches!(self, Phase::Starting | Phase::Running { .. })
    }
}

pub struct Search {
    pub query: Entity<InputState>,
    pub phase: Phase,
    // Goes on after a stop, until all that was found is listed
    follow: Option<Task<()>>,
    generation: u64,
    pub results: Results,
    pub listing: Listing,
    filters: Filters,
    sort: SortKey,
    is_ascending: bool,
    pub chosen: HashSet<usize>,
    cursor: Cursor,
}

impl Search {
    pub fn new(window: &mut Window, cx: &mut Context<SoulseekPage>) -> Self {
        Self {
            query: cx.new(|cx| InputState::new(window, cx)),
            phase: Phase::Idle,
            follow: None,
            generation: 0,
            results: Results::default(),
            listing: Listing::default(),
            filters: Filters::default(),
            sort: SortKey::default(),
            is_ascending: false,
            chosen: HashSet::new(),
            cursor: Cursor::new(cx),
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    fn list_again(&mut self) {
        let at = self.cursor.at.and_then(|at| self.listing.rows.get(at));
        let at = at.cloned();
        self.listing = self
            .results
            .listing(&self.filters, self.sort, self.is_ascending);
        // Answers reorder the list, the keyboard stays on its row
        if let Some(row) = at {
            let rows = &mut self.listing.rows.iter();
            self.cursor.at = rows.position(|other| other.is_same(&row));
        }
    }

    fn refilter(&mut self) {
        self.list_again();
        let shown: HashSet<usize> = self.listing.shown.iter().copied().collect();
        self.chosen.retain(|id| shown.contains(id));
    }

    pub fn choose_all(&mut self) {
        self.chosen = self.listing.shown.iter().copied().collect();
    }

    pub fn batches(&self) -> Vec<Batch> {
        let listed = self.listing.users.iter();
        let batches = listed.map(|(user, files)| {
            let ids: Vec<usize> = self.listing.shown[files.clone()]
                .iter()
                .copied()
                .filter(|id| self.chosen.contains(id))
                .collect();
            let file = |id: &usize| &self.results.files[*id];
            Batch {
                user: self.results.users[*user].name.clone(),
                files: ids
                    .iter()
                    .map(|id| (file(id).path.clone(), file(id).size))
                    .collect(),
                ids,
            }
        });
        batches.filter(|batch| !batch.ids.is_empty()).collect()
    }

    pub fn end(&mut self, cx: &gpui_kit::App) {
        if let Some(id) = self.phase.id() {
            end_search(id, true, cx);
        }
    }

    fn files_of<'a>(&'a self, row: &'a Row) -> &'a [usize] {
        match row {
            Row::User { files, .. } | Row::Folder { files, .. } => {
                &self.listing.shown[files.clone()]
            }
            Row::File { id, .. } => std::slice::from_ref(id),
        }
    }

    fn toggle(&mut self, row: &Row) {
        let files = self.files_of(row).to_vec();
        if Chosen::of(&files, &self.chosen) == Chosen::All {
            files.iter().for_each(|id| {
                self.chosen.remove(id);
            });
        } else {
            self.chosen.extend(files);
        }
    }

    fn open(&mut self, row: &Row, is_open: Option<bool>) {
        let slot = match row {
            Row::User { user, .. } => &mut self.results.users[*user].is_open,
            Row::Folder { user, folder, .. } => {
                &mut self.results.users[*user].folders[*folder].is_open
            }
            Row::File { .. } => return,
        };
        let is_open = is_open.unwrap_or(!*slot);
        if std::mem::replace(slot, is_open) != is_open {
            self.list_again();
        }
    }
}

fn end_search(id: u64, remove: bool, cx: &gpui_kit::App) {
    drop(run_on_core(&core(cx), move |core| async move {
        core.slsk_search_stop(id, remove).await
    }));
}

pub fn direction_button(id: &'static str, is_ascending: bool, cx: &gpui_kit::App) -> Btn {
    let (icon, key) = if is_ascending {
        (IconName::ArrowUpNarrowWide, "task.sort-ascending")
    } else {
        (IconName::ArrowDownNarrowWide, "task.sort-descending")
    };
    Btn::icon(id, icon, tr(key, cx)).small()
}

struct Next {
    cursor: usize,
    is_behind: bool,
}

impl SoulseekPage {
    pub(super) fn start_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.search.query.read(cx).value().trim().to_string();
        if text.is_empty() {
            toast::warning(tr("app.soulseek-need-text", cx), window, cx);
            return;
        }
        let search = &mut self.search;
        search.end(cx);
        search.generation += 1;
        search.phase = Phase::Starting;
        search.follow = None;
        search.results = Results::default();
        search.chosen.clear();
        search.cursor.start_over();
        search.list_again();
        let generation = search.generation;
        cx.notify();
        cx.ask(
            window,
            move |core| async move { core.slsk_search_start(&text).await },
            move |page, answer: Result<u64, String>, window, cx| {
                page.search_started(generation, answer, window, cx);
            },
        );
    }

    fn search_started(
        &mut self,
        generation: u64,
        answer: Result<u64, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if generation != self.search.generation {
            if let Ok(id) = answer {
                end_search(id, true, cx);
            }
            return;
        }
        match answer {
            // Stop was pressed while the search was being sent
            Ok(id) if matches!(self.search.phase, Phase::Stopped { .. }) => {
                end_search(id, false, cx);
                self.search.phase = Phase::Stopped { id: Some(id) };
            }
            Ok(id) => {
                self.search.follow = Some(self.follow_search(id, window, cx));
                self.search.phase = Phase::Running { id };
            }
            Err(error) => {
                self.search.phase = Phase::Idle;
                toast::error(error, window, cx);
                self.ask_status(window, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn stop_search(&mut self, cx: &mut Context<Self>) {
        let id = self.search.phase.id();
        if let Some(id) = id {
            end_search(id, false, cx);
        }
        self.search.phase = Phase::Stopped { id };
        cx.notify();
    }

    fn follow_search(&self, id: u64, window: &Window, cx: &mut Context<Self>) -> Task<()> {
        let core = core(cx);
        cx.spawn_in(window, async move |page, cx| {
            let mut cursor = 0;
            loop {
                let answer = run_on_core(&core, move |core| async move {
                    core.slsk_search_poll(id, cursor).await
                });
                let Ok(answer) = answer.await else {
                    break;
                };
                let next = page.update_in(cx, |page, window, cx| page.took(id, answer, window, cx));
                let Ok(Some(next)) = next else {
                    break;
                };
                cursor = next.cursor;
                if !next.is_behind {
                    cx.background_executor().timer(POLL_EVERY).await;
                }
            }
        })
    }

    fn took(
        &mut self,
        id: u64,
        answer: Result<SearchPoll, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Next> {
        cx.notify();
        let poll = match answer {
            Ok(poll) => poll,
            Err(error) => {
                if self.search.phase.is_busy() {
                    self.search.phase = Phase::Finished { id };
                    toast::error(error, window, cx);
                }
                return None;
            }
        };
        if !poll.results.is_empty() {
            self.search.results.add(poll.results);
            self.search.list_again();
        }
        let is_behind = poll.next < poll.responses;
        if !is_behind && poll.state != SearchState::Running {
            if self.search.phase.is_busy() {
                self.search.phase = Phase::Finished { id };
            }
            self.ask_status(window, cx);
            return None;
        }
        Some(Next {
            cursor: poll.next,
            is_behind,
        })
    }

    pub(super) fn sort_results(&mut self, sort: SortKey, cx: &mut Context<Self>) {
        self.search.sort = sort;
        self.search.is_ascending = sort.starts_ascending();
        self.search.list_again();
        cx.notify();
    }

    fn filter(&mut self, change: impl FnOnce(&mut Filters), cx: &mut Context<Self>) {
        change(&mut self.search.filters);
        self.search.cursor.start_over();
        self.search.refilter();
        cx.notify();
    }
}
