use std::collections::VecDeque;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use super::*;

enum Step {
    Data(&'static [u8]),
    Fail,
    Cancel(CancellationToken),
}

struct Script {
    steps: VecDeque<Step>,
    current: &'static [u8],
}

impl Source for Script {
    const NAME: &'static str = "FTP";

    async fn connect(_: &Server<'_>) -> Result<Self, Error> {
        unimplemented!()
    }

    async fn stat(&mut self) -> Result<Remote, Error> {
        unimplemented!()
    }

    async fn open(&mut self, _: u64, _: Option<u64>) -> Result<u64, Error> {
        unimplemented!()
    }

    async fn read(&mut self) -> Result<&[u8], Error> {
        match self.steps.pop_front() {
            Some(Step::Data(data)) => self.current = data,
            Some(Step::Fail) => return Err(Error::Transient("reset".into())),
            Some(Step::Cancel(token)) => {
                token.cancel();
                std::future::pending::<()>().await;
            }
            None => self.current = b"",
        }
        Ok(self.current)
    }

    async fn close(&mut self) -> Result<(), String> {
        Ok(())
    }
}

async fn copy_script(
    steps: Vec<Step>,
    writer: impl AsyncWrite + Unpin,
    cancel: CancellationToken,
) -> Result<u64, Error> {
    let mut source = Script {
        steps: steps.into(),
        current: b"",
    };
    let mut file = BufWriter::with_capacity(8, writer);
    let (completed, received) = (AtomicU64::new(0), AtomicU64::new(0));
    let counts = Counts {
        completed: &completed,
        received: &received,
    };
    let throttle = Throttle::unlimited();
    copy(&mut source, &mut file, 0, counts, &cancel, &throttle).await
}

#[tokio::test]
async fn what_arrived_is_on_disk_after_an_error_or_a_cancel() {
    let dir = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    for (end, expected) in [
        (Step::Fail, Error::Transient("reset".into())),
        (Step::Cancel(cancel.clone()), Error::Cancelled),
    ] {
        let path = dir.path().join("part");
        let file = tokio::fs::File::create(&path).await.unwrap();
        let steps = vec![Step::Data(b"abc"), end];
        let ended = copy_script(steps, file, cancel.clone()).await;
        assert_eq!(ended, Err(expected));
        assert_eq!(std::fs::read(&path).unwrap(), b"abc");
    }
}

// Takes one write, then fails the next, like a buffered file that runs out of space
#[derive(Default)]
struct Full {
    writes: usize,
    flushes: usize,
}

impl AsyncWrite for Full {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.writes += 1;
        Poll::Ready(match self.writes {
            2 => Err(io::Error::other("disk full")),
            _ => Ok(data.len()),
        })
    }

    fn poll_flush(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.flushes += 1;
        Poll::Ready(Err(io::Error::other("disk full")))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

#[tokio::test]
async fn a_disk_that_fails_is_reported_over_whatever_else_happened() {
    let big: &[u8] = b"more than the buffer";
    let mut full = Full::default();
    let steps = vec![Step::Data(big), Step::Data(big)];
    let ended = copy_script(steps, &mut full, CancellationToken::new()).await;
    assert!(matches!(ended, Err(Error::Fatal(m)) if m.starts_with("Failed to write")));
    assert_eq!(full.flushes, 0);

    let steps = vec![Step::Data(b"abc"), Step::Fail];
    let ended = copy_script(steps, Full::default(), CancellationToken::new()).await;
    assert!(matches!(ended, Err(Error::Fatal(m)) if m.starts_with("Failed to flush")));
}

#[test]
fn a_wrong_length_is_never_taken_for_the_file() {
    let check = |got, size, closed| check_length("FTP", got, size, closed);
    assert_eq!(check(5, Some(5), Err("426".into())), Ok(()));
    assert!(matches!(
        check(4, Some(5), Ok(())),
        Err(Error::Transient(_))
    ));
    assert!(matches!(check(6, Some(5), Ok(())), Err(Error::Grew(_))));
    assert_eq!(check(5, None, Ok(())), Ok(()));
    assert!(matches!(
        check(5, None, Err("426".into())),
        Err(Error::Transient(_))
    ));
}

fn budget(options: Value) -> Budget {
    Budget::new(options.as_object().unwrap(), 0)
}

fn reset() -> Error {
    Error::Transient("reset".into())
}

#[test]
fn only_passing_errors_are_retried_and_progress_renews_the_budget() {
    let mut fatal = budget(serde_json::json!({}));
    assert!(fatal.after(Error::Fatal("530".into()), 0).is_err());
    assert_eq!(
        fatal.after(Error::Cancelled, 0),
        Err("Download cancelled".to_string())
    );

    let mut moving = budget(serde_json::json!({ "max-tries": 2 }));
    for reached in 1..6 {
        assert!(moving.after(reset(), reached).is_ok(), "{reached}");
    }
    assert!(moving.after(reset(), 5).is_err());

    let mut growing = budget(serde_json::json!({ "max-tries": 2 }));
    assert!(growing.after(Error::Grew("x".into()), 10).is_ok());
    assert!(growing.after(Error::Grew("x".into()), 20).is_err());
}

#[test]
fn the_wait_doubles_unless_one_is_set() {
    let waits = |mut budget: Budget| {
        std::iter::from_fn(move || budget.after(reset(), 0).ok())
            .take(8)
            .map(|wait| wait.as_secs())
            .collect::<Vec<_>>()
    };
    assert_eq!(waits(budget(serde_json::json!({}))), [2, 4, 8, 16]);
    assert_eq!(
        waits(budget(serde_json::json!({ "max-tries": 0 }))),
        [2, 4, 8, 16, 30, 30, 30, 30]
    );
    assert_eq!(
        waits(budget(
            serde_json::json!({ "max-tries": 3, "retry-wait": 3 })
        )),
        [3, 3]
    );
}
