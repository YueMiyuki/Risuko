use std::sync::{Arc, Mutex};

use super::*;

const FILE: &[u8] = b"0123456789abcdefghij";

// Serves `FILE`, at most `most` bytes a time, and notes what was asked
fn server(most: usize, asked: Arc<Mutex<Vec<u64>>>) -> Fetch {
    Box::new(move |offset, len| {
        asked.lock().unwrap().push(offset);
        let from = (offset as usize).min(FILE.len());
        let to = FILE.len().min(from + len.min(most));
        Box::pin(async move { Ok(Bytes::from_static(&FILE[from..to])) })
    })
}

async fn drain(reads: &mut ReadAhead) -> Result<Vec<u8>, Error> {
    let mut got = Vec::new();
    loop {
        match reads.next().await? {
            [] => return Ok(got),
            data => got.extend_from_slice(data),
        }
    }
}

#[tokio::test]
async fn short_answers_are_completed_and_put_in_order() {
    for size in [Some(FILE.len() as u64), None] {
        let fetch = server(3, Arc::default());
        let mut reads = ReadAhead::new(fetch, 2, size, 8, None);
        assert_eq!(drain(&mut reads).await.unwrap(), &FILE[2..], "{size:?}");
    }
}

#[tokio::test]
async fn a_hole_before_the_end_is_not_taken_for_the_whole_file() {
    let fetch: Fetch = Box::new(|offset, len| {
        Box::pin(async move {
            Ok(match offset {
                4 => Bytes::new(),
                _ => Bytes::from(vec![0; len]),
            })
        })
    });
    let mut reads = ReadAhead::new(fetch, 0, None, 4, None);
    assert!(matches!(drain(&mut reads).await, Err(Error::Transient(_))));
}

#[tokio::test]
async fn an_answer_longer_than_asked_is_not_held() {
    let fetch: Fetch =
        Box::new(|_, len| Box::pin(async move { Ok(Bytes::from(vec![0; len + 1])) }));
    let mut reads = ReadAhead::new(fetch, 0, None, 4, None);
    assert!(matches!(drain(&mut reads).await, Err(Error::Transient(_))));
}

#[tokio::test(start_paused = true)]
async fn a_lost_reply_stops_reading_one_window_ahead() {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = asked.clone();
    let fetch: Fetch = Box::new(move |offset, len| {
        seen.lock().unwrap().push(offset);
        Box::pin(async move {
            if offset == 0 {
                std::future::pending::<()>().await;
            }
            Ok(Bytes::from(vec![0; len]))
        })
    });
    let timeout = Some(Duration::from_secs(5));
    let mut reads = ReadAhead::new(fetch, 0, None, 1024, timeout);
    let failed = reads.next().await.unwrap_err();
    assert_eq!(
        failed,
        Error::Transient("SFTP read error: timed out".into())
    );
    assert_eq!(asked.lock().unwrap().len(), MAX_DEPTH);
}
