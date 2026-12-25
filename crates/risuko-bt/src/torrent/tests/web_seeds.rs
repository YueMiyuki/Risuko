use super::*;

#[tokio::test]
async fn failed_webseed_result_keeps_peer_progress_on_the_piece() {
    let piece_length = 2 * crate::core::CHUNK_SIZE;
    let info = ValidatedTorrentMetaV1Info {
        name: "w.bin".into(),
        piece_length,
        pieces: vec![0; 20],
        private: false,
        files: vec![TorrentMetaInfo {
            path: vec!["w.bin".into()],
            length: piece_length as u64,
            padding: false,
            executable: false,
        }],
        single_file_mode: true,
    };
    let tmp = tempfile::tempdir().unwrap();
    let storage = Arc::new(FilesystemStorage::new(&info, tmp.path()));
    let lengths = Lengths::new(piece_length as u64, piece_length).unwrap();
    let piece = lengths.validate_piece(0).unwrap();
    let mut pieces = PieceTracker::new(lengths);
    let mut chunks = ChunkTracker::new(lengths);
    let first = chunks.next_chunk(piece, 7).unwrap();
    let _second = chunks.next_chunk(piece, 7).unwrap();
    chunks.mark_received(first.info);
    let mut assemblies = HashMap::from([(
        0,
        PieceAssembly {
            buf: vec![0; piece_length as usize],
            sources: vec![Some(ChunkSource::Peer("192.0.2.9".parse().unwrap())), None],
            completed: false,
        },
    )]);
    let stats = Arc::new(Mutex::new(TorrentStats::initial(
        piece_length as u64,
        piece_length as u64,
        vec![piece_length as u64],
    )));
    let mut peers = HashMap::new();
    let failed = |from_webseed| VerifyResult {
        piece_index: 0,
        write_error: None,
        verify_ok: false,
        from_webseed,
        hash_conflict: false,
        contributors: vec!["192.0.2.9".parse().unwrap()],
        failed_copy: None,
        culprits: Vec::new(),
    };
    let mut corruption = CorruptionTracker::new(Some(1));
    let blocklist = RwLock::new(BlockList::default());

    process_verify_result(
        failed(true),
        &lengths,
        &mut pieces,
        &mut chunks,
        &mut peers,
        &storage,
        &stats,
        &mut assemblies,
        &mut corruption,
        &blocklist,
        false,
    )
    .await;
    assert!(assemblies.contains_key(&0));
    assert_eq!(chunks.contested_pieces().collect::<Vec<_>>(), vec![0]);
    assert!(!chunks.has_missing(piece));

    process_verify_result(
        failed(false),
        &lengths,
        &mut pieces,
        &mut chunks,
        &mut peers,
        &storage,
        &stats,
        &mut assemblies,
        &mut corruption,
        &blocklist,
        false,
    )
    .await;
    assert!(!assemblies.contains_key(&0));
    assert!(chunks.has_missing(piece));
    assert!(blocklist.read().contains("192.0.2.9".parse().unwrap()));
}

#[test]
fn webseed_scheduler_groups_bounded_contiguous_piece_jobs() {
    let jobs = contiguous_webseed_batches(&[0, 1, 2, 3, 5, 6, 9], 3);
    assert_eq!(jobs, vec![vec![0, 1, 2], vec![3], vec![5, 6], vec![9]]);
}

#[test]
fn webseed_batch_maps_one_contiguous_range_across_files() {
    let info = ValidatedTorrentMetaV1Info {
        name: "bundle".into(),
        piece_length: 4,
        pieces: vec![0; 60],
        private: false,
        files: vec![
            TorrentMetaInfo {
                path: vec!["first.bin".into()],
                length: 5,
                padding: false,
                executable: false,
            },
            TorrentMetaInfo {
                path: vec!["second.bin".into()],
                length: 7,
                padding: false,
                executable: false,
            },
        ],
        single_file_mode: false,
    };
    let layout = FileSet::from_meta(&info, Path::new("/tmp/risuko-webseed-test"));
    assert_eq!(
        webseed_piece_spans(&layout, 0, 12),
        vec![(0, 0, 5), (1, 0, 7)]
    );
}

fn meta_of(info: &ValidatedTorrentMetaV1Info) -> Arc<TorrentMeta> {
    Arc::new(TorrentMeta {
        info: info.clone(),
        announce: None,
        announce_list: Vec::new(),
        obfuscate_announce_list: Vec::new(),
        url_list: Vec::new(),
        bootstrap_nodes: Vec::new(),
        bootstrap_hosts: Vec::new(),
        comment: None,
        creation_date: None,
        info_hash: Id20::new([0; 20]),
        info_v2: None,
        info_hash_v2: None,
        meta_version: crate::core::MetaVersion::V1,
        piece_layers: Default::default(),
        info_bytes: Vec::new(),
    })
}

fn four_byte_piece_info(payload: &[u8]) -> (Arc<ValidatedTorrentMetaV1Info>, Vec<u8>) {
    let mut piece_hashes = Vec::new();
    for piece in payload.chunks(4) {
        piece_hashes.extend_from_slice(crate::core::hash::sha1(piece).as_bytes());
    }
    let info = Arc::new(ValidatedTorrentMetaV1Info {
        name: "payload.bin".into(),
        piece_length: 4,
        pieces: piece_hashes.clone(),
        private: false,
        files: vec![TorrentMetaInfo {
            path: vec!["payload.bin".into()],
            length: payload.len() as u64,
            padding: false,
            executable: false,
        }],
        single_file_mode: true,
    });
    (info, piece_hashes)
}

#[tokio::test]
async fn webseed_batch_fetches_adjacent_pieces_in_one_http_range() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let payload = b"abcdefghijkl";
    let (info, piece_hashes) = four_byte_piece_info(payload);
    let tmp = tempfile::tempdir().unwrap();
    let storage = Arc::new(FilesystemStorage::new(&info, tmp.path()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let mut buf = [0u8; 1024];
        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = socket.read(&mut buf).await.unwrap();
            assert_ne!(read, 0);
            request.extend_from_slice(&buf[..read]);
        }
        let request = String::from_utf8(request).unwrap();
        assert!(request.starts_with("GET /payload.bin HTTP/1.1\r\n"));
        assert!(request.contains("range: bytes=0-11\r\n"), "{request:?}");
        socket
            .write_all(
                b"HTTP/1.1 206 Partial Content\r\nContent-Length: 12\r\nContent-Range: bytes 0-11/12\r\nETag: \"batch-v1\"\r\nConnection: close\r\n\r\nabcdefghijkl",
            )
            .await
            .unwrap();
    });

    let lengths = Lengths::new(payload.len() as u64, 4).unwrap();
    let ctx = WebSeedContext::new(
        build_webseed_client(None).unwrap(),
        vec![format!("http://{addr}/")],
        meta_of(&info),
        Arc::clone(&storage),
        PieceVerifier::V1Sha1 {
            pieces: Arc::new(piece_hashes),
        },
        lengths,
        GenerationToken::new(),
        Throttle::unlimited(),
    );

    let result = fetch_webseed_batch(ctx, vec![0, 1, 2]).await;
    assert_eq!(result.pieces.len(), 3);
    assert!(result
        .pieces
        .iter()
        .all(|piece| piece.verify_ok && piece.write_error.is_none()));
    server.await.unwrap();
    let mut stored = [0u8; 12];
    storage.read_at(0, &mut stored).await.unwrap();
    assert_eq!(&stored, payload);
}

#[tokio::test]
async fn webseed_mirror_survives_a_changing_etag() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    tokio::time::timeout(Duration::from_secs(20), async {
        let payload = b"abcdefgh";
        let (info, piece_hashes) = four_byte_piece_info(payload);
        let tmp = tempfile::tempdir().unwrap();
        let storage = Arc::new(FilesystemStorage::new(&info, tmp.path()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for (round, etag) in ["\"node-a\"", "\"node-b\""].into_iter().enumerate() {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut buf = [0u8; 1024];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    let read = socket.read(&mut buf).await.unwrap();
                    assert_ne!(read, 0);
                    request.extend_from_slice(&buf[..read]);
                }
                let (start, end) = if round == 0 { (0, 3) } else { (4, 7) };
                let reply = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Length: 4\r\nContent-Range: bytes {start}-{end}/8\r\nETag: {etag}\r\nConnection: close\r\n\r\n"
                );
                socket.write_all(reply.as_bytes()).await.unwrap();
                socket.write_all(&payload[start..=end]).await.unwrap();
            }
        });
        let ctx = WebSeedContext::new(build_webseed_client(None).unwrap(), vec![format!("http://{addr}/")], meta_of(&info), Arc::clone(&storage), PieceVerifier::V1Sha1 { pieces: Arc::new(piece_hashes) }, Lengths::new(payload.len() as u64, 4).unwrap(), GenerationToken::new(), Throttle::unlimited());

        let first = fetch_webseed_batch(ctx.clone(), vec![0]).await;
        let second = fetch_webseed_batch(ctx.clone(), vec![1]).await;

        assert!(first.pieces.iter().all(|piece| piece.verify_ok));
        assert!(second.pieces.iter().all(|piece| piece.verify_ok));
        assert_eq!(second.pieces.len(), 1);
        assert!(ctx.mirror_usable(0));
        server.await.unwrap();
    })
    .await
    .expect("webseed ETag test timed out");
}

#[tokio::test]
async fn mirror_missing_one_file_keeps_serving_the_others() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let a = b"aaaaaaaa";
    let b = b"bbbbbbbb";
    let mut piece_hashes = Vec::new();
    piece_hashes.extend_from_slice(crate::core::hash::sha1(a).as_bytes());
    piece_hashes.extend_from_slice(crate::core::hash::sha1(b).as_bytes());
    let file = |name: &str| TorrentMetaInfo {
        path: vec![name.into()],
        length: 8,
        padding: false,
        executable: false,
    };
    let info = Arc::new(ValidatedTorrentMetaV1Info {
        name: "root".into(),
        piece_length: 8,
        pieces: piece_hashes.clone(),
        private: false,
        files: vec![file("a"), file("b")],
        single_file_mode: false,
    });
    let tmp = tempfile::tempdir().unwrap();
    let storage = Arc::new(FilesystemStorage::new(&info, tmp.path()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut buf = [0u8; 2048];
            let n = socket.read(&mut buf).await.unwrap_or(0);
            let request = String::from_utf8_lossy(&buf[..n]).to_string();
            let reply: &[u8] = if request.starts_with("GET /root/a ") {
                b"HTTP/1.1 206 Partial Content\r\nContent-Length: 8\r\nContent-Range: bytes 0-7/8\r\nConnection: close\r\n\r\naaaaaaaa"
            } else {
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            };
            let _ = socket.write_all(reply).await;
        }
    });
    let ctx = WebSeedContext::new(
        build_webseed_client(None).unwrap(),
        vec![format!("http://{addr}/")],
        meta_of(&info),
        Arc::clone(&storage),
        PieceVerifier::V1Sha1 {
            pieces: Arc::new(piece_hashes),
        },
        Lengths::new(16, 8).unwrap(),
        GenerationToken::new(),
        Throttle::unlimited(),
    );

    assert!(ctx.pieces_servable(&[1]));
    let missing = fetch_webseed_batch(ctx.clone(), vec![1]).await;
    assert!(!missing.pieces[0].verify_ok);
    assert!(
        ctx.mirror_usable(0),
        "one missing file must not retire the mirror"
    );
    assert!(!ctx.pieces_servable(&[1]));
    assert!(!ctx.pieces_servable(&[0, 1]));
    assert!(ctx.pieces_servable(&[0]));
    let served = fetch_webseed_batch(ctx, vec![0]).await;
    assert!(served.pieces[0].verify_ok);
    server.abort();
}

#[test]
fn webseed_status_classes() {
    for status in [403, 500, 503, 507, 509, 522, 429] {
        assert!(crate::webseed::is_retryable_status(status));
    }
    for status in [400, 401, 404, 410, 416] {
        assert!(!crate::webseed::is_retryable_status(status));
    }
}
