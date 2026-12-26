use std::net::Ipv4Addr;

use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

use super::*;
use crate::download::sources::Origin;
use crate::share::ShareRegistry;

type Dial = (Candidate, oneshot::Sender<Result<PeerOutcome, PeerError>>);

struct Running {
    scheduler: Arc<Scheduler>,
    dials: mpsc::UnboundedReceiver<Dial>,
}

impl Running {
    async fn next(&mut self) -> Dial {
        timeout(Duration::from_secs(3600), self.dials.recv())
            .await
            .expect("a dial")
            .expect("the scheduler runs")
    }

    async fn end(&mut self, result: Result<PeerOutcome, PeerError>) -> SocketAddrV4 {
        let (candidate, reply) = self.next().await;
        reply.send(result).expect("the session waits");
        self.settle().await;
        candidate.addr
    }

    async fn settle(&self) {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    fn submit(&self, index: usize) -> bool {
        self.scheduler.submit(candidate(index))
    }
}

fn addr(index: usize) -> SocketAddrV4 {
    let ip = Ipv4Addr::new(8, 8, (index / 250) as u8, (index % 250) as u8 + 1);
    SocketAddrV4::new(ip, 4662)
}

fn candidate(index: usize) -> Candidate {
    Candidate::new(addr(index), Origin::Kad)
}

fn start() -> Running {
    let scheduler = Scheduler::new(CancellationToken::new(), false);
    let (started, dials) = mpsc::unbounded_channel();
    tokio::spawn(scheduler.clone().run(move |candidate, permit| {
        let (reply, result) = oneshot::channel();
        let _ = started.send((candidate, reply));
        async move {
            let _permit = permit;
            result.await.unwrap_or(Ok(PeerOutcome::Finished))
        }
    }));
    Running { scheduler, dials }
}

fn failed() -> Result<PeerOutcome, PeerError> {
    Err(PeerError::Failed("timed out waiting for peer".into()))
}

#[tokio::test(start_paused = true)]
async fn a_source_is_dialled_once_and_the_download_stays_busy_until_it_ends() {
    let mut running = start();
    assert!(running.scheduler.is_idle());
    assert!(!running.scheduler.found_source());
    assert!(running.submit(1));
    assert!(!running.scheduler.is_idle(), "queued for dialling");
    assert!(!running.submit(1));

    let (_, reply) = running.next().await;
    assert!(!running.scheduler.is_idle(), "being dialled");
    assert_eq!(running.scheduler.sessions(), 1);
    reply.send(Ok(PeerOutcome::Finished)).unwrap();
    running.settle().await;
    assert!(running.scheduler.is_idle());
    assert!(running.scheduler.found_source());
    assert!(!running.submit(1));
}

#[tokio::test(start_paused = true)]
async fn dials_are_capped_and_the_waiting_queue_is_bounded() {
    let mut running = start();
    for index in 0..=MAX_ACTIVE_DIALS {
        assert!(running.submit(index));
    }
    let mut held = Vec::new();
    for _ in 0..MAX_ACTIVE_DIALS {
        held.push(running.next().await);
    }
    running.settle().await;
    assert!(running.dials.try_recv().is_err());
    let extra = (MAX_ACTIVE_DIALS + 1..)
        .take_while(|index| running.submit(*index))
        .count();
    assert_eq!(extra, MAX_WAITING_SOURCES - 1);

    held.pop();
    assert_eq!(running.next().await.0.addr, addr(MAX_ACTIVE_DIALS));
    running.scheduler.cancel.cancel();
    drop(held);
}

#[tokio::test(start_paused = true)]
async fn a_queued_source_is_asked_again_after_the_reask_delay_and_not_before() {
    let mut running = start();
    for (index, outcome) in [
        PeerOutcome::Queued(9),
        PeerOutcome::NothingNeeded,
        PeerOutcome::RateLimited,
    ]
    .into_iter()
    .enumerate()
    {
        assert!(running.submit(index));
        running.end(Ok(outcome)).await;
        assert!(!running.scheduler.is_idle());
        assert!(!running.submit(index));
    }
    tokio::time::sleep(FILE_REASK_INTERVAL - Duration::from_secs(1)).await;
    assert!(running.dials.try_recv().is_err());
    tokio::time::sleep(Duration::from_secs(FILE_REASK_JITTER_SECS + 2)).await;
    for _ in 0..3 {
        running.next().await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_source_that_finds_the_wait_queue_full_can_be_offered_again() {
    let mut running = start();
    for index in 0..=MAX_WAITING_SOURCES {
        assert!(running.submit(index));
        running.end(Ok(PeerOutcome::Queued(1))).await;
    }
    let last = MAX_WAITING_SOURCES;
    assert!(!running.submit(last), "not before the reask delay");
    tokio::time::advance(FILE_REASK_INTERVAL * 2).await;
    assert!(running.submit(last));
}

#[tokio::test(start_paused = true)]
async fn failures_back_off_and_misconduct_is_final() {
    let mut running = start();
    assert!(running.submit(1));
    running.end(failed()).await;
    assert!(running.scheduler.is_idle());
    assert!(!running.submit(1));
    tokio::time::advance(Duration::from_secs(120)).await;
    assert!(running.submit(1));
    running.end(Err(PeerError::Misconduct("corrupt"))).await;
    tokio::time::advance(Duration::from_secs(24 * 3600)).await;
    assert!(!running.submit(1));
}

#[tokio::test(start_paused = true)]
async fn an_offered_slot_goes_to_the_download_that_asked_last() {
    let registry = ShareRegistry::new();
    let mut downloads = Vec::new();
    for asks in [true, true, false] {
        let mut running = start();
        registry.watch_offers(&running.scheduler);
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(running.submit(1));
        let (_, reply) = running.next().await;
        if asks {
            assert!(running.scheduler.may_ask(addr(1)));
        }
        reply.send(Ok(PeerOutcome::Queued(1))).unwrap();
        running.settle().await;
        downloads.push(running);
    }
    registry.offer_slot(addr(1));
    tokio::time::sleep(Duration::from_secs(1)).await;
    let dialled: Vec<bool> = downloads
        .iter_mut()
        .map(|running| running.dials.try_recv().is_ok())
        .collect();
    assert_eq!(dialled, [false, true, false]);
}
