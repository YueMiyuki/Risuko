use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use gpui_kit::Global;

use super::model::SidebarLayout;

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

    pub(crate) fn pending(&self) -> Option<SidebarLayout> {
        let intent = self.intent();
        match intent.writer {
            Writer::Running => intent.wanted,
            Writer::Idle => None,
        }
    }

    pub(crate) fn want(&self, layout: SidebarLayout) -> bool {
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
            intent.writer = Writer::Idle;
        }
        next
    }

    // Runs on the core, so the last choice is stored even when its window has closed
    pub(crate) async fn write<Saving>(
        self,
        save: impl Fn(SidebarLayout) -> Saving,
    ) -> Result<(), String>
    where
        Saving: Future<Output = Result<(), String>>,
    {
        let mut stored = None;
        while let Some(next) = self.next_after(stored) {
            if let Err(error) = save(next).await {
                self.intent().writer = Writer::Idle;
                return Err(error);
            }
            stored = Some(next);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::future::ready;
    use std::task::{Context, Poll, Waker};

    use super::*;

    fn finished<T>(work: impl Future<Output = T>) -> Option<T> {
        let mut work = std::pin::pin!(work);
        match work.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(done) => Some(done),
            Poll::Pending => None,
        }
    }

    #[test]
    fn a_choice_made_during_a_save_is_stored_by_the_writer_already_running() {
        let intent = SidebarIntent::default();
        assert!(intent.want(SidebarLayout::Collapsed));
        let saves = RefCell::new(Vec::new());
        let written = finished(intent.clone().write(|layout| {
            saves.borrow_mut().push(layout);
            if saves.borrow().len() == 1 {
                assert!(!intent.want(SidebarLayout::Expanded));
            }
            ready(Ok(()))
        }));
        assert_eq!(written, Some(Ok(())));
        let (first, last) = (SidebarLayout::Collapsed, SidebarLayout::Expanded);
        assert_eq!(*saves.borrow(), [first, last]);
        assert!(intent.is_idle());
    }

    #[test]
    fn a_save_that_fails_ends_the_writer_so_the_next_choice_starts_one() {
        let intent = SidebarIntent::default();
        assert!(intent.want(SidebarLayout::Collapsed));
        let failing = |_| ready(Err("disk full".to_string()));
        let written = finished(intent.clone().write(failing));
        assert_eq!(written, Some(Err("disk full".to_string())));
        assert!(intent.is_idle());
        assert!(intent.want(SidebarLayout::Collapsed));
    }

    #[test]
    fn one_writer_stores_every_choice_made_while_it_runs() {
        let intent = SidebarIntent::default();
        assert!(intent.is_idle());
        assert_eq!(intent.pending(), None);

        assert!(intent.want(SidebarLayout::Collapsed));
        assert!(
            !intent.want(SidebarLayout::Expanded),
            "one writer at a time"
        );
        assert_eq!(intent.pending(), Some(SidebarLayout::Expanded));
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
