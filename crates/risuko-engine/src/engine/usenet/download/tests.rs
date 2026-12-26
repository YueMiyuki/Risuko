use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::time::Duration;

use serde_json::json;
use tokio::sync::mpsc::UnboundedReceiver;

use super::*;
use crate::engine::task::{UsenetTaskFile, UsenetTaskSegment};
use crate::engine::usenet::credentials::NoCredentials;
use crate::engine::usenet::par2::tests::{write_fixture, write_set_fixture};
use crate::engine::usenet::sidecar::manifest_sha256;
use crate::engine::usenet::testing::*;

const DATA: &[u8] = b"ABCDEFGH";

// A post: its files and the articles the server has
#[derive(Default)]
struct Post {
    files: Vec<UsenetTaskFile>,
    articles: HashMap<String, Vec<u8>>,
    options: Map<String, Value>,
    // A file of another program that appears when an article is asked for
    intruder: Option<(&'static str, PathBuf)>,
    blocks_sidecar: Option<(&'static str, PathBuf)>,
}

struct Ran {
    result: Result<UsenetDownloadOutput, UsenetDownloadError>,
    requested: Vec<String>,
    told: Vec<(PathBuf, bool)>,
    total: u64,
    completed: u64,
    received: u64,
}

impl Ran {
    fn output(self) -> UsenetDownloadOutput {
        self.result.unwrap_or_else(|error| panic!("{error}"))
    }

    fn error(&self) -> String {
        self.result
            .as_ref()
            .err()
            .expect("it must fail")
            .to_string()
    }
}

impl Post {
    // Segments as (article id, bytes of the file, place in it); None is lost at the provider
    fn file(
        mut self,
        name: &str,
        segments: &[(&str, &[u8], Option<(u64, u64, u64)>, bool)],
    ) -> Self {
        let mut file = UsenetTaskFile {
            name: name.into(),
            subject: name.into(),
            groups: Vec::new(),
            segments: Vec::new(),
        };
        for (number, &(id, data, part, is_there)) in (1..).zip(segments) {
            file.segments.push(UsenetTaskSegment {
                number,
                bytes: data.len() as u64,
                message_id: id.into(),
            });
            if is_there {
                self.articles
                    .insert(id.into(), yenc_article(name, data, part));
            }
        }
        self.files.push(file);
        self
    }

    fn whole(self, name: &str, id: &str, data: &[u8]) -> Self {
        self.file(name, &[(id, data, None, true)])
    }

    // DATA in two halves, the second of which may be lost
    fn halves(self, name: &str, ids: [&str; 2], has_second: bool) -> Self {
        self.file(
            name,
            &[
                (ids[0], &DATA[..4], Some((1, 4, 8)), true),
                (ids[1], &DATA[4..], Some((5, 8, 8)), has_second),
            ],
        )
    }

    async fn run(&self, dir: &Path) -> Ran {
        let intruder = self.intruder.clone();
        let blocks = self.blocks_sidecar.clone();
        let server = article_server(self.articles.clone(), move |id| {
            if let Some((_, path)) = intruder.as_ref().filter(|(article, _)| *article == id) {
                fs::write(path, b"a file of the user").unwrap();
            }
            if let Some((_, path)) = blocks.as_ref().filter(|(article, _)| *article == id) {
                let _ = fs::remove_file(path);
                fs::create_dir_all(path).unwrap();
            }
        })
        .await;
        let mut options = self.options.clone();
        options.insert(
            "usenet-profiles".into(),
            json!([profile("primary", server.port, 0)]),
        );
        // The result must not depend on how full the disk is
        options.insert(
            "usenet-archive-limits".into(),
            json!({ "freeSpaceReserveBytes": 0 }),
        );
        let job = Job::new(Vec::new(), &dir.to_string_lossy(), options);
        let metadata = UsenetTaskData {
            files: self.files.clone(),
            ..Default::default()
        };
        let received = Arc::new(AtomicU64::new(0));
        let (events_tx, events) = tokio::sync::mpsc::unbounded_channel();
        let run = run_usenet_download(
            &job,
            &metadata,
            received.clone(),
            Arc::new(NoCredentials),
            Arc::default(),
            Some(events_tx),
        );
        let result = tokio::time::timeout(Duration::from_secs(20), run)
            .await
            .expect("usenet run timed out");
        let requested = server.requested.lock().clone();
        Ran {
            result,
            requested,
            told: told(events),
            total: job.progress.total.load(Ordering::Relaxed),
            completed: job.progress.completed.load(Ordering::Relaxed),
            received: received.load(Ordering::Relaxed),
        }
    }
}

fn told(mut events: UnboundedReceiver<UsenetEvent>) -> Vec<(PathBuf, bool)> {
    std::iter::from_fn(|| events.try_recv().ok())
        .filter_map(|event| match event {
            UsenetEvent::Output {
                path, is_finished, ..
            } => Some((path, is_finished)),
            UsenetEvent::Stage(_) => None,
        })
        .collect()
}

fn read_all(paths: &[PathBuf]) -> Vec<Vec<u8>> {
    paths.iter().map(|path| fs::read(path).unwrap()).collect()
}

struct Parity {
    index: Vec<u8>,
    volume: Vec<u8>,
}

// The recovery set for DATA under the given name
fn parity_for(name: &str) -> Parity {
    let dir = tempfile::tempdir().unwrap();
    let files = read_all(&write_fixture(dir.path(), name, DATA, true));
    Parity {
        index: files[0].clone(),
        volume: files[1].clone(),
    }
}

// data.bin with its recovery set
fn protected(has_second: bool) -> (Post, Parity) {
    let parity = parity_for("data.bin");
    let post = Post::default()
        .halves("data.bin", ["data-1@t", "data-2@t"], has_second)
        .whole("sample.par2", "index@t", &parity.index)
        .whole("sample.vol00+1.par2", "volume@t", &parity.volume);
    (post, parity)
}

// A second set, for next.bin, whose second half is lost
fn with_second_set(post: Post) -> Post {
    let dir = tempfile::tempdir().unwrap();
    let set = read_all(&write_set_fixture(
        dir.path(),
        [2; 16],
        [3; 16],
        "next.bin",
        "next",
        DATA,
        true,
    ));
    post.halves("next.bin", ["next-1@t", "next-lost@t"], false)
        .whole("next.par2", "next-index@t", &set[0])
        .whole("next.vol00+1.par2", "next-volume@t", &set[1])
}

fn plain(has_second: bool) -> Post {
    Post::default().halves("data.bin", ["half-1@t", "half-2@t"], has_second)
}

#[tokio::test]
async fn a_download_tells_which_file_it_writes_and_when_it_is_finished() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("data.bin"), b"a file of the user").unwrap();
    let ours = dir.path().join("data (1).bin");

    let first = plain(false).run(dir.path()).await;
    assert!(first.error().contains("no PAR2 recovery data"));
    assert_eq!(first.told, [(ours.clone(), false)]);

    let second = plain(true).run(dir.path()).await;
    assert_eq!(second.requested, ["half-2@t"]);
    assert_eq!(second.completed, 8);
    let article = yenc_article("data.bin", &DATA[4..], Some((5, 8, 8)));
    assert_eq!(second.received, (article.len() + 3) as u64);
    assert_eq!(second.told, [(ours.clone(), false), (ours.clone(), true)]);
    assert_eq!(fs::read(&ours).unwrap(), DATA);

    let third = plain(true).run(dir.path()).await;
    assert!(third.requested.is_empty());
    assert_eq!(third.told, [(ours, true)]);
}

#[tokio::test]
async fn a_changed_file_keeps_its_name_when_its_articles_are_gone() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("data.bin");
    plain(true).run(dir.path()).await.output();
    let mut gone = plain(true);
    gone.articles.clear();

    for changed in [&b"ABCDxxxx"[..], b"ABCDEFGH and a note"] {
        fs::write(&file, changed).unwrap();
        let ran = gone.run(dir.path()).await;
        assert!(ran.result.is_err());
        assert_eq!(ran.told.last(), Some(&(file.clone(), false)));
        assert_eq!(fs::read(&file).unwrap(), changed);
        assert!(!partial_path(&file).exists());
    }

    fs::write(&file, b"ABCDxxxx").unwrap();
    plain(true).run(dir.path()).await.output();
    assert_eq!(fs::read(&file).unwrap(), DATA);
}

#[tokio::test]
async fn undamaged_downloads_never_request_recovery_volumes() {
    let dir = tempfile::tempdir().unwrap();
    let (mut post, parity) = protected(true);
    // A cleanup choice of an older release
    post.options.insert(
        "usenet-cleanup-mode".into(),
        json!("delete-par2-and-volumes"),
    );

    let ran = post.run(dir.path()).await;

    assert!(!ran.requested.iter().any(|id| id == "volume@t"));
    assert_eq!(ran.total, 8 + parity.index.len() as u64);
    let output = ran.output();
    assert_eq!(output.warning, None);
    assert_eq!(output.outputs.len(), 2);
    assert_eq!(fs::read(dir.path().join("data.bin")).unwrap(), DATA);
}

#[tokio::test]
async fn damage_fetches_the_recovery_volume_and_counts_it() {
    let dir = tempfile::tempdir().unwrap();
    let (post, parity) = protected(false);

    let ran = post.run(dir.path()).await;

    assert!(ran.requested.iter().any(|id| id == "volume@t"));
    let parity_bytes = (parity.index.len() + parity.volume.len()) as u64;
    assert_eq!(ran.total, 8 + parity_bytes);
    assert_eq!(ran.completed, ran.total);
    let repaired = dir.path().join("data.bin");
    assert_eq!(ran.told[0], (repaired.clone(), false));
    assert_eq!(ran.told.last(), Some(&(repaired.clone(), true)));
    assert_eq!(fs::read(&repaired).unwrap(), DATA);
    assert!(!partial_path(&repaired).exists());
}

#[tokio::test]
async fn cleanup_removes_the_parity_files_with_their_resume_files() {
    let dir = tempfile::tempdir().unwrap();
    let (mut post, _) = protected(false);
    post.options
        .insert("usenet-cleanup-mode".into(), json!("delete-par2"));

    assert_eq!(post.run(dir.path()).await.output().warning, None);

    let mut left: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| !name.starts_with('.'))
        .collect();
    left.sort();
    assert_eq!(left, ["data.bin", "data.bin.resume.json"]);
    // The task added again takes its file as done and asks for no volume
    let again = post.run(dir.path()).await;
    assert!(!again.requested.iter().any(|id| id == "volume@t"));
    again.output();
}

#[tokio::test]
async fn a_failed_set_leaves_the_repaired_one_done_for_the_next_run() {
    let dir = tempfile::tempdir().unwrap();
    let [repaired, taken] = ["data.bin", "next.bin"].map(|name| dir.path().join(name));
    let mut post = with_second_set(protected(false).0);
    post.intruder = Some(("next-volume@t", taken.clone()));

    let ran = post.run(dir.path()).await;

    assert!(ran.error().contains("appeared while"), "{}", ran.error());
    assert_eq!(fs::read(&repaired).unwrap(), DATA);
    assert!(!partial_path(&repaired).exists());
    assert!(ran.told.contains(&(repaired.clone(), true)));
    assert!(!ran.told.contains(&(taken.clone(), true)));
    assert_eq!(fs::read(&taken).unwrap(), b"a file of the user");
    let segments: Vec<_> = post.files[0].segments.iter().collect();
    let stored = fs::read(resume_sidecar_path(&repaired)).unwrap();
    let stored = crate::engine::usenet::sidecar::ResumeSidecar::parse(&stored).unwrap();
    assert!(stored.belongs_to(&manifest_sha256(&segments)));
    assert!(stored.repaired);
    assert_eq!(stored.expected_size, Some(8));

    fs::remove_file(&taken).unwrap();
    post.intruder = None;
    post.articles.remove("data-1@t");
    let resumed = post.run(dir.path()).await;
    assert!(!resumed.requested.iter().any(|id| id.starts_with("data-")));
    resumed.output();
    assert_eq!(fs::read(&repaired).unwrap(), DATA);
    assert_eq!(fs::read(&taken).unwrap(), DATA);
}

#[tokio::test]
async fn a_repair_that_cannot_be_recorded_is_not_told_as_finished() {
    let dir = tempfile::tempdir().unwrap();
    let repaired = dir.path().join("data.bin");
    let mut post = protected(false).0;
    post.blocks_sidecar = Some(("volume@t", resume_sidecar_path(&repaired)));

    let ran = post.run(dir.path()).await;

    let error = ran.error();
    assert!(
        error.contains("persist PAR2 repair resume metadata"),
        "{error}"
    );
    assert!(!repaired.exists());
    assert!(!ran.told.contains(&(repaired, true)));
}

#[tokio::test]
async fn too_little_recovery_data_is_told_in_blocks() {
    let dir = tempfile::tempdir().unwrap();
    let parity = parity_for("data.bin");
    let post = Post::default()
        .halves("data.bin", ["data-1@t", "data-2@t"], false)
        .whole("sample.par2", "index@t", &parity.index);

    let ran = post.run(dir.path()).await;

    let error = ran.result.err().unwrap();
    let failure = error.repair_failure().expect("a block count");
    assert_eq!(failure.available_blocks, 0);
    assert!(failure.needed_blocks > 0 && failure.partials_retained);
    let message = error.to_string();
    assert!(
        message.starts_with("PAR2 recovery is insufficient"),
        "{message}"
    );
    assert!(
        message.ends_with("unavailable segments: data.bin:[2]"),
        "{message}"
    );
}

#[tokio::test]
async fn a_post_of_many_small_files_arrives_complete() {
    let dir = tempfile::tempdir().unwrap();
    let post = (0..40).fold(Post::default(), |post, index| {
        post.whole(&format!("{index}.bin"), &format!("{index}@t"), DATA)
    });

    let output = post.run(dir.path()).await.output();

    assert_eq!(output.outputs.len(), 40);
}

// A.bin and a.bin with one recovery set, which cannot tell them apart
fn colliding(has_second: bool) -> Post {
    let dir = tempfile::tempdir().unwrap();
    let index = fs::read(&write_fixture(dir.path(), "A.bin", DATA, false)[0]).unwrap();
    Post::default()
        .halves("A.bin", ["upper-1@t", "upper-2@t"], has_second)
        .whole("a.bin", "lower@t", DATA)
        .whole("sample.par2", "index@t", &index)
}

#[tokio::test]
async fn a_complete_download_with_colliding_names_finishes_with_a_warning() {
    let dir = tempfile::tempdir().unwrap();
    let mut post = colliding(true);
    post.options
        .insert("usenet-cleanup-mode".into(), json!("delete-par2"));

    let output = post.run(dir.path()).await.output();

    assert_eq!(output.warning, Some("par2-unverified"));
    assert_eq!(output.outputs.len(), 3);
    assert!(dir.path().join("sample.par2").exists());
}

#[tokio::test]
async fn an_incomplete_download_with_colliding_names_still_fails() {
    let dir = tempfile::tempdir().unwrap();

    let error = colliding(false).run(dir.path()).await.error();

    assert!(
        error.contains("collides on case-insensitive filesystems"),
        "{error}"
    );
}

#[tokio::test]
async fn files_are_fetched_from_one_window() {
    let dir = tempfile::tempdir().unwrap();
    let post = Post::default()
        .whole("one.bin", "one@t", DATA)
        .whole("two.bin", "two@t", DATA)
        .whole("three.bin", "three@t", DATA);
    // No article is answered before the next file's article has been asked for
    let (listener, port) = listen().await;
    let server = tokio::spawn(async move {
        let mut stream = greet(&listener, "200 ready").await;
        for _ in 0..3 {
            read_command(&mut stream).await;
        }
        for name in ["one.bin", "two.bin", "three.bin"] {
            send_article(&mut stream, &yenc_article(name, DATA, None)).await;
        }
        stream
    });
    let options = json!({ "usenet-profiles": [profile("primary", port, 0)] });
    let job = Job::new(
        Vec::new(),
        &dir.path().to_string_lossy(),
        options.as_object().unwrap().clone(),
    );
    let metadata = UsenetTaskData {
        files: post.files,
        ..Default::default()
    };
    let run = run_usenet_download(
        &job,
        &metadata,
        Arc::default(),
        Arc::new(NoCredentials),
        Arc::default(),
        None,
    );

    let output = tokio::time::timeout(Duration::from_secs(20), run).await;

    assert_eq!(
        output.expect("one file at a time").unwrap().outputs.len(),
        3
    );
    server.await.unwrap();
}
