use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_channel::{Receiver, Sender};
use gpui_kit::Global;

pub use super::model::SidebarLayout;

pub type Settled = Result<(), String>;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Writer {
    #[default]
    Idle,
    Running,
}

#[derive(Default)]
struct Intent {
    wanted: Option<SidebarLayout>,
    writer: Writer,
    listeners: Vec<Sender<Settled>>,
}

impl Intent {
    fn settle(&mut self, outcome: &Settled) {
        self.writer = Writer::Idle;
        self.listeners
            .retain(|listener| listener.try_send(outcome.clone()).is_ok());
    }
}

#[derive(Clone, Default)]
pub struct SidebarIntent(Arc<Mutex<Intent>>);

impl Global for SidebarIntent {}

impl SidebarIntent {
    fn intent(&self) -> MutexGuard<'_, Intent> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn is_idle(&self) -> bool {
        self.intent().writer == Writer::Idle
    }

    // The choice being saved and the news of how its save ends are taken under one lock, so a window opened meanwhile misses neither
    pub(crate) fn listen(&self) -> (Option<SidebarLayout>, Receiver<Settled>) {
        let (listener, settled) = async_channel::unbounded();
        let mut intent = self.intent();
        intent.listeners.retain(|known| !known.is_closed());
        intent.listeners.push(listener);
        let pending = match intent.writer {
            Writer::Running => intent.wanted,
            Writer::Idle => None,
        };
        (pending, settled)
    }

    pub fn want(&self, layout: SidebarLayout) -> bool {
        let mut intent = self.intent();
        intent.wanted = Some(layout);
        let start = intent.writer == Writer::Idle;
        intent.writer = Writer::Running;
        start
    }

    // Decided under the same lock as `want`, so a choice either reaches this writer or starts the next one
    fn next_after(&self, stored: Option<SidebarLayout>) -> Option<SidebarLayout> {
        let mut intent = self.intent();
        let next = intent.wanted.filter(|wanted| Some(*wanted) != stored);
        if next.is_none() {
            intent.settle(&Ok(()));
        }
        next
    }

    // Runs on the core and tells every open window how it ended, so neither the save nor its result needs the window that asked
    pub async fn write<Saving>(self, save: impl Fn(SidebarLayout) -> Saving)
    where
        Saving: Future<Output = Settled>,
    {
        let mut stored = None;
        while let Some(next) = self.next_after(stored) {
            if let Err(error) = save(next).await {
                self.intent().settle(&Err(error));
                return;
            }
            stored = Some(next);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::future::ready;
    use std::task::{Context, Poll, Waker};

    use super::*;

    fn finished(work: impl Future<Output = ()>) -> bool {
        let mut work = std::pin::pin!(work);
        let polled = work.as_mut().poll(&mut Context::from_waker(Waker::noop()));
        polled == Poll::Ready(())
    }

    #[test]
    fn a_choice_made_during_a_save_is_stored_by_the_writer_already_running() {
        let intent = SidebarIntent::default();
        let (pending, settled) = intent.listen();
        assert_eq!(pending, None);
        assert!(intent.want(SidebarLayout::Collapsed));
        let saves = RefCell::new(Vec::new());
        assert!(finished(intent.clone().write(|layout| {
            saves.borrow_mut().push(layout);
            if saves.borrow().len() == 1 {
                assert!(!intent.want(SidebarLayout::Expanded));
            }
            ready(Ok(()))
        })));
        let (first, last) = (SidebarLayout::Collapsed, SidebarLayout::Expanded);
        assert_eq!(*saves.borrow(), [first, last]);
        assert!(intent.is_idle());
        assert_eq!(settled.try_recv(), Ok(Ok(())));
        assert!(
            settled.try_recv().is_err(),
            "one result for the whole burst"
        );
    }

    #[test]
    fn a_save_that_fails_ends_the_writer_so_the_next_choice_starts_one() {
        let intent = SidebarIntent::default();
        assert!(intent.want(SidebarLayout::Collapsed));
        let failing = |_| ready(Err("disk full".to_string()));
        assert!(finished(intent.clone().write(failing)));
        assert!(intent.is_idle());
        assert!(intent.want(SidebarLayout::Collapsed));
    }

    #[test]
    fn a_window_opened_during_a_save_hears_how_it_ended() {
        let intent = SidebarIntent::default();
        let (_, closed) = intent.listen();
        assert!(intent.want(SidebarLayout::Collapsed));
        drop(closed);

        let (pending, reopened) = intent.listen();
        assert_eq!(pending, Some(SidebarLayout::Collapsed));
        let failing = |_| ready(Err("disk full".to_string()));
        assert!(finished(intent.clone().write(failing)));
        assert_eq!(reopened.try_recv(), Ok(Err("disk full".to_string())));
        assert_eq!(
            intent.intent().listeners.len(),
            1,
            "the closed one is let go"
        );

        let (pending, _late) = intent.listen();
        assert_eq!(pending, None, "nothing is pending once the writer rests");
    }

    #[test]
    fn one_writer_stores_every_choice_made_while_it_runs() {
        let intent = SidebarIntent::default();
        assert!(intent.is_idle());

        assert!(intent.want(SidebarLayout::Collapsed));
        assert!(
            !intent.want(SidebarLayout::Expanded),
            "one writer at a time"
        );
        assert_eq!(intent.listen().0, Some(SidebarLayout::Expanded));
        assert_eq!(intent.next_after(None), Some(SidebarLayout::Expanded));

        assert!(!intent.want(SidebarLayout::Collapsed));
        let stored = Some(SidebarLayout::Expanded);
        assert_eq!(intent.next_after(stored), Some(SidebarLayout::Collapsed));
        assert!(!intent.is_idle());

        assert_eq!(intent.next_after(Some(SidebarLayout::Collapsed)), None);
        assert!(intent.is_idle());
        assert!(
            intent.want(SidebarLayout::Collapsed),
            "a choice after the last look starts a writer of its own"
        );
    }
}
