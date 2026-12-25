use std::sync::atomic::{AtomicU64, AtomicUsize};
use std::time::Duration;

use futures_util::future::join_all;
use risuko_util::limiter::Throttle;
use tokio::sync::oneshot;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::engine::usenet::capacity::ProviderConnectionCapacityRegistry;
use crate::engine::usenet::testing::*;

type Registry = Arc<ProviderConnectionCapacityRegistry>;

const QUICK_BACKOFF: [Duration; 3] = [Duration::from_millis(50); 3];
const LONG_BACKOFF: [Duration; 1] = [Duration::from_secs(60)];

struct Fixture {
    client: Client,
    logins: Arc<Logins>,
    received: Arc<AtomicU64>,
    cancel: CancellationToken,
}

fn client_on(profiles: Vec<UsenetProviderProfile>, capacity: Registry) -> Fixture {
    let logins = Arc::new(Logins::default());
    let received = Arc::new(AtomicU64::new(0));
    let cancel = CancellationToken::new();
    let wire = Wire {
        capacity,
        resolver: logins.clone(),
        proxy: None,
        throttle: Throttle::unlimited(),
        received: received.clone(),
        connections: Arc::default(),
        cancel: cancel.clone(),
        workers: Default::default(),
    };
    let mut client = Client::new(Arc::new(Providers::new(profiles).unwrap()), wire);
    client.retry_backoff = &[];
    Fixture {
        client,
        logins,
        received,
        cancel,
    }
}

fn client_of(profiles: Vec<UsenetProviderProfile>) -> Fixture {
    client_on(profiles, Registry::default())
}

fn single(port: u16, max_connections: u32) -> Fixture {
    let mut primary = profile("primary", port, 0);
    primary.max_connections = max_connections;
    client_of(vec![primary])
}

impl Fixture {
    async fn get(&self, id: &str) -> Result<Vec<u8>, NntpError> {
        let part = timeout(Duration::from_secs(5), self.client.article(id)).await;
        part.expect("the article never came").map(|part| part.data)
    }

    async fn get_all(&self, ids: &[String]) -> Vec<bool> {
        let parts = join_all(ids.iter().map(|id| self.get(id))).await;
        parts.iter().map(Result::is_ok).collect()
    }
}

fn ids(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| name.to_string()).collect()
}

fn many(count: usize) -> Vec<String> {
    (0..count).map(|index| format!("{index}@x")).collect()
}

#[tokio::test]
async fn a_connection_and_its_login_are_reused() {
    let (listener, port) = listen().await;
    let other = listen().await;
    tokio::spawn(async move {
        let mut stream = login(&listener, "primary").await;
        serve(&mut stream, &["one@x", "two@x"]).await;
        std::future::pending::<()>().await;
    });
    let fixture = client_of(vec![
        profile("primary", port, 0),
        profile("equal", other.1, 0),
    ]);

    assert_eq!(fixture.get("one@x").await.unwrap(), b"A");
    assert_eq!(fixture.get("two@x").await.unwrap(), b"A");

    assert_eq!(fixture.logins.asked_for("primary"), 1);
    assert_eq!(fixture.logins.asked_for("equal"), 0);
}

#[tokio::test]
async fn a_closed_connection_is_reopened_without_asking_for_the_login_again() {
    let (listener, port) = listen().await;
    tokio::spawn(async move {
        for id in ["one@x", "two@x"] {
            let mut stream = login(&listener, "primary").await;
            serve(&mut stream, &[id]).await;
        }
    });
    let fixture = single(port, 1);

    assert_eq!(fixture.get("one@x").await.unwrap(), b"A");
    assert_eq!(fixture.get("two@x").await.unwrap(), b"A");
    assert_eq!(fixture.logins.asked_for("primary"), 1);
}

#[tokio::test]
async fn missing_and_damaged_articles_keep_the_connection() {
    let (listener, port) = listen().await;
    tokio::spawn(async move {
        let mut stream = login(&listener, "primary").await;
        assert_eq!(read_command(&mut stream).await, "ARTICLE <gone@x>");
        say(&mut stream, "451 removed\r\n").await;
        assert_eq!(read_command(&mut stream).await, "ARTICLE <damaged@x>");
        send_article(&mut stream, b"not yEnc\r\n").await;
        serve(&mut stream, &["good@x"]).await;
    });
    let fixture = single(port, 1);

    assert!(matches!(
        fixture.get("gone@x").await,
        Err(NntpError::ArticleUnavailable { code: 451, .. })
    ));
    assert!(matches!(
        fixture.get("damaged@x").await,
        Err(NntpError::ArticleCorrupt { .. })
    ));
    assert_eq!(fixture.get("good@x").await.unwrap(), b"A");
}

#[tokio::test]
async fn a_damaged_or_missing_article_is_fetched_from_the_next_provider_with_its_own_login() {
    for answer in [&b"220 follows\r\nnot yEnc\r\n.\r\n"[..], b"430 gone\r\n"] {
        let primary = listen().await;
        let backup = listen().await;
        let fixture = client_of(vec![
            profile("primary", primary.1, 0),
            profile("backup", backup.1, 1),
        ]);
        tokio::spawn(async move {
            let mut stream = login(&primary.0, "primary").await;
            read_command(&mut stream).await;
            tokio::io::AsyncWriteExt::write_all(stream.get_mut(), answer)
                .await
                .unwrap();
            std::future::pending::<()>().await;
        });
        tokio::spawn(async move {
            let mut stream = login(&backup.0, "backup").await;
            serve(&mut stream, &["a@x"]).await;
        });

        assert_eq!(fixture.get("a@x").await.unwrap(), b"A");
        assert_eq!(fixture.logins.asked_for("primary"), 1);
        assert_eq!(fixture.logins.asked_for("backup"), 1);
    }
}

#[tokio::test]
async fn tasks_share_a_providers_connections() {
    let (listener, port) = listen().await;
    tokio::spawn(async move {
        let mut first = login(&listener, "primary").await;
        serve(&mut first, &["one@x"]).await;
        // The idle connection has to close before the next one is accepted as within the plan
        let mut end = [0; 1];
        assert_eq!(
            tokio::io::AsyncReadExt::read(&mut first, &mut end)
                .await
                .unwrap(),
            0
        );
        let mut second = login(&listener, "primary").await;
        serve(&mut second, &["two@x"]).await;
    });
    let registry = Registry::default();
    let primary = profile("primary", port, 0);
    let first = client_on(vec![primary.clone()], registry.clone());
    let second = client_on(vec![primary], registry);

    assert_eq!(first.get("one@x").await.unwrap(), b"A");
    assert_eq!(second.get("two@x").await.unwrap(), b"A");
}

#[tokio::test]
async fn a_full_primary_uses_a_free_backup_before_waiting() {
    let primary = listen().await;
    let backup = listen().await;
    let (registry, profiles) = (
        Registry::default(),
        [
            profile("primary", primary.1, 0),
            profile("backup", backup.1, 1),
        ],
    );
    let _held = registry.try_acquire(&profiles[0]).unwrap().unwrap();
    tokio::spawn(async move {
        let mut stream = login(&backup.0, "backup").await;
        serve(&mut stream, &["a@x"]).await;
    });
    let fixture = client_on(profiles.to_vec(), registry);

    assert_eq!(fixture.get("a@x").await.unwrap(), b"A");
}

#[tokio::test]
async fn a_cooling_backup_is_asked_before_an_article_counts_as_missing() {
    for (answer, is_found) in [("220", true), ("500 unknown command\r\n", false)] {
        let primary = listen().await;
        let backup = listen().await;
        let fixture = client_of(vec![
            profile("primary", primary.1, 0),
            profile("backup", backup.1, 1),
        ]);
        tokio::spawn(async move {
            let mut stream = login(&primary.0, "primary").await;
            read_command(&mut stream).await;
            say(&mut stream, "430 no\r\n").await;
            std::future::pending::<()>().await;
        });
        tokio::spawn(async move {
            let mut stream = login(&backup.0, "backup").await;
            read_command(&mut stream).await;
            if is_found {
                send_article(&mut stream, ARTICLE).await;
            } else {
                say(&mut stream, answer).await;
            }
        });
        let reset = NntpError::Io("reset".into());
        fixture.client.providers.mark_failure("backup", &reset);

        match fixture.get("a@x").await {
            Ok(data) => assert!(is_found && data == b"A"),
            Err(error) => assert!(!is_found && error.to_string().contains("500"), "{error}"),
        }
    }
}

#[tokio::test]
async fn cancelling_stops_a_hanging_login_and_read_and_frees_the_connection() {
    for does_greet in [false, true] {
        let (listener, port) = listen().await;
        let (hanging_tx, hanging) = oneshot::channel();
        tokio::spawn(async move {
            let mut stream = tokio::io::BufReader::new(listener.accept().await.unwrap().0);
            if does_greet {
                say(&mut stream, "200 ready\r\n").await;
                answer_login(&mut stream, "primary").await;
                read_command(&mut stream).await;
            }
            hanging_tx.send(()).unwrap();
            std::future::pending::<()>().await;
        });
        let registry = Registry::default();
        let primary = profile("primary", port, 0);
        let fixture = client_on(vec![primary.clone()], registry.clone());

        let (part, ()) = tokio::join!(fixture.get("a@x"), async {
            hanging.await.unwrap();
            fixture.cancel.cancel();
        });

        assert!(matches!(part, Err(NntpError::Cancelled)), "{part:?}");
        fixture.client.close().await;
        assert!(registry.try_acquire(&primary).unwrap().is_some());
    }
}

#[tokio::test]
async fn cancelling_ends_a_wait_for_a_connection() {
    let registry = Registry::default();
    let primary = profile("primary", 1, 0);
    let held = registry.try_acquire(&primary).unwrap().unwrap();
    let fixture = client_on(vec![primary.clone()], registry.clone());

    let (part, ()) = tokio::join!(fixture.get("a@x"), async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        fixture.cancel.cancel();
    });

    assert!(matches!(part, Err(NntpError::Cancelled)), "{part:?}");
    fixture.client.close().await;
    drop(held);
    assert!(registry.try_acquire(&primary).unwrap().is_some());
}

#[tokio::test]
async fn commands_are_written_ahead_of_the_first_answer() {
    let (listener, port) = listen().await;
    tokio::spawn(async move {
        let mut stream = login(&listener, "primary").await;
        for _ in 0..PIPELINE_DEPTH {
            read_command(&mut stream).await;
        }
        for _ in 0..PIPELINE_DEPTH {
            send_article(&mut stream, ARTICLE).await;
        }
    });
    let fixture = single(port, 1);
    assert_eq!(fixture.client.window(), PIPELINE_DEPTH);

    assert_eq!(
        fixture.get_all(&ids(&["a@x", "b@x", "c@x"])).await,
        [true; 3]
    );
}

#[tokio::test]
async fn articles_spread_over_free_connections_before_pipelining() {
    let (listener, port) = listen().await;
    tokio::spawn(async move {
        let mut streams = Vec::new();
        for _ in 0..3 {
            streams.push(login(&listener, "primary").await);
        }
        // Answering nothing before all three have asked
        for stream in &mut streams {
            read_command(stream).await;
        }
        for stream in &mut streams {
            send_article(stream, ARTICLE).await;
        }
        std::future::pending::<()>().await;
    });
    let fixture = single(port, 3);

    assert_eq!(
        fixture.get_all(&ids(&["a@x", "b@x", "c@x"])).await,
        [true; 3]
    );
}

#[tokio::test]
async fn a_dropped_connection_gives_its_unanswered_articles_to_the_next_one() {
    // A connection that had answered costs nobody, a fresh one the oldest article
    for (answered, failed) in [(1, 0), (0, 1)] {
        let (listener, port) = listen().await;
        tokio::spawn(async move {
            let mut stream = login(&listener, "primary").await;
            for _ in 0..PIPELINE_DEPTH {
                read_command(&mut stream).await;
            }
            for _ in 0..answered {
                send_article(&mut stream, ARTICLE).await;
            }
            drop(stream);
            serve_all(greet(&listener, "200 ready").await).await;
        });
        let fixture = single(port, 1);

        let results = fixture.get_all(&ids(&["a@x", "b@x", "c@x"])).await;

        assert_eq!(results.iter().filter(|ok| !**ok).count(), failed);
    }
}

#[tokio::test]
async fn a_dropped_fresh_connection_is_retried_after_a_backoff() {
    let (listener, port) = listen().await;
    tokio::spawn(async move {
        let mut dropped = login(&listener, "primary").await;
        read_command(&mut dropped).await;
        drop(dropped);
        serve_all(greet(&listener, "200 ready").await).await;
    });
    let mut fixture = single(port, 1);
    fixture.client.retry_backoff = &[Duration::ZERO];
    fixture.received.store(1, Ordering::Relaxed);

    assert_eq!(fixture.get("a@x").await.unwrap(), b"A");
}

// Accepts so many connections and refuses every later one
async fn limited_plan(allowed: usize) -> (u16, Arc<AtomicUsize>) {
    let (listener, port) = listen().await;
    let refused = Arc::new(AtomicUsize::new(0));
    let count = refused.clone();
    tokio::spawn(async move {
        for _ in 0..allowed {
            tokio::spawn(serve_all(greet(&listener, "200 ready").await));
        }
        loop {
            greet(&listener, "502 too many connections").await;
            count.fetch_add(1, Ordering::SeqCst);
        }
    });
    (port, refused)
}

#[tokio::test]
async fn a_plan_limit_below_the_setting_fails_no_article() {
    for allowed in [1, 2] {
        let (port, refused) = limited_plan(allowed).await;
        let fixture = single(port, 5);

        assert_eq!(fixture.get_all(&many(60)).await, [true; 60]);

        let refused = refused.load(Ordering::SeqCst);
        assert!(refused <= 10, "{refused} refused logins");
    }
}

#[tokio::test]
async fn a_provider_that_refuses_every_connection_fails_over_in_one_round() {
    let (port, refused) = limited_plan(0).await;
    let (backup_port, _) = limited_plan(9).await;
    let mut primary = profile("primary", port, 0);
    primary.max_connections = 3;
    let fixture = client_of(vec![primary, profile("backup", backup_port, 1)]);

    assert_eq!(
        fixture.get_all(&ids(&["a@x", "b@x", "c@x"])).await,
        [true; 3]
    );
    assert_eq!(refused.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn a_hanging_extra_login_holds_no_article_back_and_ends_with_the_client() {
    let (listener, port) = listen().await;
    tokio::spawn(async move {
        tokio::spawn(serve_all(greet(&listener, "200 ready").await));
        let _hanging = listener.accept().await.unwrap();
        std::future::pending::<()>().await;
    });
    let registry = Registry::default();
    let mut primary = profile("primary", port, 0);
    primary.max_connections = 2;
    let fixture = client_on(vec![primary.clone()], registry.clone());

    assert_eq!(fixture.get_all(&ids(&["a@x", "b@x"])).await, [true; 2]);
    fixture.client.close().await;

    let first = registry.try_acquire(&primary).unwrap();
    let second = registry.try_acquire(&primary).unwrap();
    assert!(first.is_some() && second.is_some());
}

#[tokio::test]
async fn a_refusal_from_before_does_not_fail_a_requeued_article() {
    let (listener, port) = listen().await;
    tokio::spawn(async move {
        let first = listener.accept().await.unwrap().0;
        greet(&listener, "502 too many connections").await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        let mut first = tokio::io::BufReader::new(first);
        say(&mut first, "200 ready\r\n").await;
        answer_login(&mut first, "primary").await;
        read_command(&mut first).await;
        read_command(&mut first).await;
        drop(first);
        serve_all(greet(&listener, "200 ready").await).await;
    });
    let fixture = single(port, 2);

    assert_eq!(fixture.get_all(&ids(&["a@x", "b@x"])).await, [false, true]);
}

#[tokio::test]
async fn a_server_that_drops_everyone_and_then_refuses_is_asked_once_per_wait() {
    let (listener, port) = listen().await;
    let refused = Arc::new(AtomicUsize::new(0));
    let count = refused.clone();
    tokio::spawn(async move {
        let mut streams = Vec::new();
        for _ in 0..4 {
            streams.push(login(&listener, "primary").await);
        }
        for stream in &mut streams {
            read_command(stream).await;
            send_article(stream, ARTICLE).await;
        }
        drop(streams);
        loop {
            greet(&listener, "502 too many connections").await;
            count.fetch_add(1, Ordering::SeqCst);
        }
    });
    let mut fixture = single(port, 4);
    fixture.client.retry_backoff = &QUICK_BACKOFF;

    let results = fixture.get_all(&many(40)).await;

    assert_eq!(results.iter().filter(|ok| **ok).count(), 4);
    let refused = refused.load(Ordering::SeqCst);
    assert!((1..=16).contains(&refused), "{refused} refused logins");
}

#[tokio::test]
async fn a_provider_that_never_delivered_fails_without_a_backoff() {
    let (port, _) = limited_plan(0).await;
    let mut fixture = single(port, 1);
    fixture.client.retry_backoff = &LONG_BACKOFF;

    assert!(fixture.get("a@x").await.is_err());
}

#[tokio::test]
async fn cancelling_ends_a_retry_backoff() {
    let (port, refused) = limited_plan(0).await;
    let mut fixture = single(port, 1);
    fixture.client.retry_backoff = &LONG_BACKOFF;
    fixture.received.store(1, Ordering::Relaxed);

    let (part, ()) = tokio::join!(fixture.get("a@x"), async {
        while refused.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        fixture.cancel.cancel();
    });

    assert!(matches!(part, Err(NntpError::Cancelled)), "{part:?}");
}
