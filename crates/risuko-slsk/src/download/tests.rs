use super::*;

#[tokio::test(start_paused = true)]
async fn queue_polls_do_not_postpone_the_start_deadline() {
    let (_tx, mut events) = mpsc::channel(1);
    let mut poll = tokio::time::interval(POLL_QUEUE);
    let started = Instant::now();
    let deadline = Some(started + GRANT_TO_STREAM);
    let mut polls = 0;
    while !matches!(
        next_step(&mut poll, &mut events, deadline).await,
        Step::Expired
    ) {
        polls += 1;
        assert!(polls < 5, "the deadline never fired");
    }
    assert_eq!(started.elapsed(), GRANT_TO_STREAM);
}
