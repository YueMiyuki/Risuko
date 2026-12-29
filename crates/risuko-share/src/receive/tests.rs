use super::*;
use crate::{
    test_support::{files_under, meta, wait_for_outcome, wait_until_gone},
    FileMeta, ShareEvent, ShareManager,
};
use std::path::PathBuf;

#[test]
fn rel_path_neutralises_device_names() {
    assert_eq!(sanitize_rel_path("a/CON.txt"), PathBuf::from("a/_CON.txt"));
    assert_eq!(sanitize_rel_path("../x/y"), PathBuf::from("x/y"));
}

#[test]
fn rel_path_keeps_components_with_reserved_characters() {
    assert_eq!(
        sanitize_rel_path("logs/run-12:30:01.txt"),
        PathBuf::from("logs/run-12_30_01.txt")
    );
    assert_eq!(sanitize_rel_path("a:b.txt"), PathBuf::from("a_b.txt"));
    assert_eq!(
        sanitize_rel_path("C:\\x\\y?.txt"),
        PathBuf::from("C_/x/y_.txt")
    );
}

#[test]
fn rel_path_replaces_invisible_format_chars() {
    let spoofed = sanitize_rel_path("invoice\u{202E}fdp.exe");
    let spoofed = spoofed.to_string_lossy();
    assert!(!spoofed.chars().any(risuko_util::is_invisible_format_char));
    assert!(spoofed.ends_with(".exe"));

    let hidden = sanitize_rel_path("a\u{200B}b\u{2066}c.txt");
    assert!(!hidden
        .to_string_lossy()
        .chars()
        .any(risuko_util::is_invisible_format_char));

    assert_eq!(
        sanitize_rel_path("レポート.pdf"),
        PathBuf::from("レポート.pdf")
    );
}

#[test]
fn announced_size_allowance() {
    let allowance = 1000 / 8 + ANNOUNCED_SLACK + 1 + COLLECTION_ENTRY_OVERHEAD;
    assert_eq!(announced_limit(&[meta("a", 1000)]), 1000 + allowance);
    assert_eq!(announced_limit(&[meta("a", u64::MAX)]), u64::MAX);
    assert!(announced_limit(&[meta("empty", 0)]) < 10 * 1024 * 1024);
}

#[test]
fn announced_limit_covers_collection_metadata_of_many_files() {
    let name = "photos/2024/holiday/IMG_000000.jpg";
    let files: Vec<FileMeta> = (0..200_000).map(|_| meta(name, 0)).collect();
    let count = files.len() as u64;
    let hash_seq = 32 * (count + 1);
    let names = 13 + 3 + count * (name.len() as u64 + 1);
    assert!(hash_seq + names > ANNOUNCED_SLACK);
    assert!(hash_seq + names <= announced_limit(&files));
}

#[tokio::test]
async fn a_received_collection_lands_in_the_destination_with_safe_names() {
    let sending = tempfile::tempdir().unwrap();
    let receiving = tempfile::tempdir().unwrap();
    let src = sending.path().join("src");
    std::fs::create_dir_all(src.join("album/inner")).unwrap();
    std::fs::write(src.join("plain.txt"), b"incoming plain").unwrap();
    std::fs::write(src.join("album/inner/deep.txt"), b"deep").unwrap();
    std::fs::write(src.join("re\u{200B}port.txt"), b"report").unwrap();
    let dest = receiving.path().join("dest");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dest.join("plain.txt"), b"already here").unwrap();
    let data = receiving.path().join("data");

    let (send_tx, _send_rx) = tokio::sync::mpsc::unbounded_channel();
    let sender = ShareManager::new(sending.path().join("data"), send_tx);
    let info = sender
        .start_send(
            "t1".to_string(),
            vec![
                src.join("plain.txt"),
                src.join("album"),
                src.join("re\u{200B}port.txt"),
            ],
        )
        .await
        .unwrap();

    let (recv_tx, mut recv_rx) = tokio::sync::mpsc::unbounded_channel();
    let receiver = ShareManager::new(data.clone(), recv_tx);
    receiver
        .start_receive("t1".to_string(), info.ticket, dest.clone(), info.files)
        .unwrap();

    let outcome = wait_for_outcome(&mut recv_rx, "t1").await;
    assert!(matches!(outcome, ShareEvent::Completed), "{outcome:?}");
    wait_until_gone(&data.join("recv-t1")).await;

    assert_eq!(
        std::fs::read(dest.join("plain.txt")).unwrap(),
        b"already here"
    );
    assert_eq!(
        std::fs::read(dest.join("plain (1).txt")).unwrap(),
        b"incoming plain"
    );
    assert_eq!(
        std::fs::read(dest.join("album/inner/deep.txt")).unwrap(),
        b"deep"
    );
    assert_eq!(std::fs::read(dest.join("re_port.txt")).unwrap(), b"report");
    assert_eq!(
        files_under(receiving.path()),
        [
            "dest/album/inner/deep.txt",
            "dest/plain (1).txt",
            "dest/plain.txt",
            "dest/re_port.txt",
        ]
        .map(PathBuf::from)
    );
    sender.cancel("t1").await;
}

#[tokio::test]
async fn a_transfer_larger_than_announced_is_aborted() {
    let sending = tempfile::tempdir().unwrap();
    let receiving = tempfile::tempdir().unwrap();
    let big = sending.path().join("big.bin");
    let sent = 6 * 1024 * 1024;
    std::fs::write(&big, vec![7u8; sent]).unwrap();
    let dest = receiving.path().join("dest");
    let data = receiving.path().join("data");

    let (send_tx, _send_rx) = tokio::sync::mpsc::unbounded_channel();
    let sender = ShareManager::new(sending.path().join("data"), send_tx);
    let info = sender
        .start_send("t2".to_string(), vec![big])
        .await
        .unwrap();
    let announced: Vec<FileMeta> = info.files.iter().map(|f| meta(&f.name, 1024)).collect();
    assert!(sent as u64 > announced_limit(&announced));

    let (recv_tx, mut recv_rx) = tokio::sync::mpsc::unbounded_channel();
    let receiver = ShareManager::new(data.clone(), recv_tx);
    receiver
        .start_receive("t2".to_string(), info.ticket, dest.clone(), announced)
        .unwrap();

    match wait_for_outcome(&mut recv_rx, "t2").await {
        ShareEvent::Error { message } => {
            assert_eq!(message, "sender sent more data than it announced")
        }
        other => panic!("{other:?}"),
    }
    wait_until_gone(&data.join("recv-t2")).await;
    assert_eq!(files_under(receiving.path()), Vec::<PathBuf>::new());
    sender.cancel("t2").await;
}

#[tokio::test]
async fn a_received_collection_with_identical_non_inline_files_exports_all_copies() {
    let sending = tempfile::tempdir().unwrap();
    let receiving = tempfile::tempdir().unwrap();
    let src = sending.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    // Exceed iroh-blobs' 16 KiB inline threshold so TryReference moves owned blob files
    let identical = vec![0x42u8; 64 * 1024];
    let distinct = vec![0x24u8; 64 * 1024];
    std::fs::write(src.join("copy1.bin"), &identical).unwrap();
    std::fs::write(src.join("copy2.bin"), &identical).unwrap();
    std::fs::write(src.join("copy3.bin"), &identical).unwrap();
    std::fs::write(src.join("other.bin"), &distinct).unwrap();
    let dest = receiving.path().join("dest");
    let data = receiving.path().join("data");

    let (send_tx, _send_rx) = tokio::sync::mpsc::unbounded_channel();
    let sender = ShareManager::new(sending.path().join("data"), send_tx);
    let info = sender
        .start_send(
            "t4".to_string(),
            vec![
                src.join("copy1.bin"),
                src.join("copy2.bin"),
                src.join("copy3.bin"),
                src.join("other.bin"),
            ],
        )
        .await
        .unwrap();

    let (recv_tx, mut recv_rx) = tokio::sync::mpsc::unbounded_channel();
    let receiver = ShareManager::new(data.clone(), recv_tx);
    receiver
        .start_receive("t4".to_string(), info.ticket, dest.clone(), info.files)
        .unwrap();

    let outcome = wait_for_outcome(&mut recv_rx, "t4").await;
    assert!(matches!(outcome, ShareEvent::Completed), "{outcome:?}");
    wait_until_gone(&data.join("recv-t4")).await;

    assert_eq!(std::fs::read(dest.join("copy1.bin")).unwrap(), identical);
    assert_eq!(std::fs::read(dest.join("copy2.bin")).unwrap(), identical);
    assert_eq!(std::fs::read(dest.join("copy3.bin")).unwrap(), identical);
    assert_eq!(std::fs::read(dest.join("other.bin")).unwrap(), distinct);
    assert_eq!(
        std::fs::read_dir(&dest).unwrap().count(),
        4,
        "staging directory should be removed after publication"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m1 = std::fs::metadata(dest.join("copy1.bin")).unwrap();
        let m2 = std::fs::metadata(dest.join("copy2.bin")).unwrap();
        let m3 = std::fs::metadata(dest.join("copy3.bin")).unwrap();
        assert_ne!(m1.ino(), m2.ino());
        assert_ne!(m2.ino(), m3.ino());
        assert_ne!(m1.ino(), m3.ino());
        assert_eq!(m1.nlink(), 1);
        assert_eq!(m2.nlink(), 1);
        assert_eq!(m3.nlink(), 1);
    }

    // Mutating one copy in place must not mutate sibling copies (not hard-linked together)
    {
        use std::io::Write;
        let mut copy1 = std::fs::OpenOptions::new()
            .write(true)
            .open(dest.join("copy1.bin"))
            .unwrap();
        copy1.write_all(b"MUTATED!").unwrap();
    }
    assert_eq!(std::fs::read(dest.join("copy2.bin")).unwrap(), identical);
    assert_eq!(std::fs::read(dest.join("copy3.bin")).unwrap(), identical);
    sender.cancel("t4").await;
}

#[tokio::test]
async fn a_received_single_file_publishes_without_clobbering_existing_file() {
    let sending = tempfile::tempdir().unwrap();
    let receiving = tempfile::tempdir().unwrap();
    let src = sending.path().join("single.bin");
    let payload = vec![0x5Au8; 64 * 1024];
    std::fs::write(&src, &payload).unwrap();
    let dest = receiving.path().join("dest");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dest.join("single.bin"), b"existing single").unwrap();
    let data = receiving.path().join("data");

    let (send_tx, _send_rx) = tokio::sync::mpsc::unbounded_channel();
    let sender = ShareManager::new(sending.path().join("data"), send_tx);
    let info = sender
        .start_send("t5".to_string(), vec![src])
        .await
        .unwrap();

    let (recv_tx, mut recv_rx) = tokio::sync::mpsc::unbounded_channel();
    let receiver = ShareManager::new(data.clone(), recv_tx);
    receiver
        .start_receive("t5".to_string(), info.ticket, dest.clone(), info.files)
        .unwrap();

    let outcome = wait_for_outcome(&mut recv_rx, "t5").await;
    assert!(matches!(outcome, ShareEvent::Completed), "{outcome:?}");
    wait_until_gone(&data.join("recv-t5")).await;

    assert_eq!(
        std::fs::read(dest.join("single.bin")).unwrap(),
        b"existing single"
    );
    assert_eq!(std::fs::read(dest.join("single (1).bin")).unwrap(), payload);
    assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 2);
    sender.cancel("t5").await;
}

#[tokio::test]
async fn a_received_collection_dedupes_colliding_entries_without_clobbering() {
    let sending = tempfile::tempdir().unwrap();
    let receiving = tempfile::tempdir().unwrap();
    let src_a = sending.path().join("a");
    let src_b = sending.path().join("b");
    std::fs::create_dir_all(&src_a).unwrap();
    std::fs::create_dir_all(&src_b).unwrap();
    std::fs::write(src_a.join("dup.txt"), b"first").unwrap();
    std::fs::write(src_b.join("dup.txt"), b"second").unwrap();
    let dest = receiving.path().join("dest");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dest.join("dup.txt"), b"already here").unwrap();
    let data = receiving.path().join("data");

    let (send_tx, _send_rx) = tokio::sync::mpsc::unbounded_channel();
    let sender = ShareManager::new(sending.path().join("data"), send_tx);
    let info = sender
        .start_send(
            "t3".to_string(),
            vec![src_a.join("dup.txt"), src_b.join("dup.txt")],
        )
        .await
        .unwrap();

    let (recv_tx, mut recv_rx) = tokio::sync::mpsc::unbounded_channel();
    let receiver = ShareManager::new(data.clone(), recv_tx);
    receiver
        .start_receive("t3".to_string(), info.ticket, dest.clone(), info.files)
        .unwrap();

    let outcome = wait_for_outcome(&mut recv_rx, "t3").await;
    assert!(matches!(outcome, ShareEvent::Completed), "{outcome:?}");
    wait_until_gone(&data.join("recv-t3")).await;

    assert_eq!(
        std::fs::read(dest.join("dup.txt")).unwrap(),
        b"already here"
    );
    assert_eq!(std::fs::read(dest.join("dup (1).txt")).unwrap(), b"first");
    assert_eq!(std::fs::read(dest.join("dup (2).txt")).unwrap(), b"second");
    sender.cancel("t3").await;
}

#[tokio::test]
async fn a_cancelled_receive_leaves_nothing_behind() {
    let sending = tempfile::tempdir().unwrap();
    let receiving = tempfile::tempdir().unwrap();
    let src = sending.path().join("file.bin");
    std::fs::write(&src, vec![1u8; 64 * 1024]).unwrap();
    let dest = receiving.path().join("dest");
    let data = receiving.path().join("data");

    let (send_tx, _send_rx) = tokio::sync::mpsc::unbounded_channel();
    let sender = ShareManager::new(sending.path().join("data"), send_tx);
    let info = sender.start_send("t6".into(), vec![src]).await.unwrap();
    // With the sender gone, the receive hangs until it is cancelled
    sender.cancel("t6").await;

    let (recv_tx, mut recv_rx) = tokio::sync::mpsc::unbounded_channel();
    let receiver = ShareManager::new(data.clone(), recv_tx);
    receiver
        .start_receive("t6".into(), info.ticket.clone(), dest.clone(), info.files)
        .unwrap();
    let duplicate = receiver.start_receive("t6".into(), info.ticket, dest, Vec::new());
    assert!(duplicate
        .unwrap_err()
        .to_string()
        .contains("already active"));
    loop {
        let envelope = recv_rx.recv().await.unwrap();
        if matches!(envelope.event, ShareEvent::Connected) {
            break;
        }
    }
    receiver.cancel("t6").await;

    assert_eq!(files_under(receiving.path()), Vec::<PathBuf>::new());
    assert!(!data.join("recv-t6").exists());
    assert_eq!(
        std::fs::read_dir(receiving.path().join("dest"))
            .unwrap()
            .count(),
        0
    );
    assert!(crate::lock(&receiver.transfers).is_empty());
    while let Ok(envelope) = recv_rx.try_recv() {
        assert!(!matches!(envelope.event, ShareEvent::Error { .. }));
    }
}

#[tokio::test]
async fn one_file_where_two_were_announced_is_refused() {
    let sending = tempfile::tempdir().unwrap();
    let receiving = tempfile::tempdir().unwrap();
    let src = sending.path().join("one.bin");
    std::fs::write(&src, b"payload").unwrap();

    let (send_tx, _send_rx) = tokio::sync::mpsc::unbounded_channel();
    let sender = ShareManager::new(sending.path().join("data"), send_tx);
    let info = sender.start_send("t7".into(), vec![src]).await.unwrap();
    let announced = vec![meta("one.bin", 7), meta("two.bin", 7)];

    let (recv_tx, mut recv_rx) = tokio::sync::mpsc::unbounded_channel();
    let receiver = ShareManager::new(receiving.path().join("data"), recv_tx);
    let dest = receiving.path().join("dest");
    receiver
        .start_receive("t7".into(), info.ticket, dest, announced)
        .unwrap();

    match wait_for_outcome(&mut recv_rx, "t7").await {
        ShareEvent::Error { message } => assert!(message.contains("entry count"), "{message}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(files_under(receiving.path()), Vec::<PathBuf>::new());
    sender.cancel("t7").await;
}
