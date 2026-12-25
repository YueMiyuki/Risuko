use super::*;

#[tokio::test]
async fn files_whose_part_file_data_cannot_move_stay_unselected() {
    let info = ValidatedTorrentMetaV1Info {
        name: "root".into(),
        piece_length: 10,
        pieces: vec![0; 20 * 3].into(),
        private: false,
        files: vec![
            TorrentMetaInfo {
                path: vec!["a".into()],
                length: 15,
                padding: false,
                executable: false,
            },
            TorrentMetaInfo {
                path: vec!["sub".into(), "b".into()],
                length: 15,
                padding: false,
                executable: false,
            },
        ],
        single_file_mode: false,
    };
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let storage = FilesystemStorage::new(&info, &root)
        .with_parts_dir(crate::storage::parts_dir_for(&root, "abcd"));
    let (in_effect, applied, promoted) = apply_storage_selection(&storage, Some(vec![0])).await;
    assert_eq!(in_effect, Some(vec![0]));
    assert!(applied.is_ok());
    assert!(promoted.is_empty());

    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("sub"), b"").unwrap();
    let (in_effect, applied, promoted) = apply_storage_selection(&storage, None).await;
    assert_eq!(in_effect, Some(vec![0]));
    assert!(promoted.is_empty());
    let err = applied.unwrap_err();
    assert!(
        err.contains(&root.join("sub").join("b").display().to_string()),
        "error names the file path: {err}"
    );
    let lengths = Lengths::new(30, 10).unwrap();
    assert_eq!(
        wanted_pieces(storage.layout(), &lengths, in_effect.as_deref()),
        vec![true, true, false]
    );

    std::fs::remove_file(root.join("sub")).unwrap();
    let (in_effect, applied, promoted) = apply_storage_selection(&storage, None).await;
    assert_eq!(in_effect, None);
    assert!(applied.is_ok());
    assert_eq!(promoted, vec![1]);
}

#[test]
fn pex_flags_describe_the_connection() {
    let (tx, _rx) = mpsc::channel(1);
    let mut peer = Peer::connected(
        test_peer(14_020),
        tx,
        test_piece_lane(),
        1,
        1,
        1,
        true,
        false,
        None,
    );
    assert_eq!(peer.pex_flags(8), pex_flag::REACHABLE);
    peer.link = PeerLink {
        encrypted: true,
        utp: true,
    };
    peer.their_ut_holepunch_id = Some(5);
    peer.bitfield = vec![0xff];
    assert_eq!(
        peer.pex_flags(8),
        pex_flag::ENCRYPTION
            | pex_flag::SEED
            | pex_flag::UTP
            | pex_flag::HOLEPUNCH
            | pex_flag::REACHABLE
    );
    let (tx, _rx) = mpsc::channel(1);
    let mut inbound = Peer::connected(
        test_peer(14_021),
        tx,
        test_piece_lane(),
        1,
        1,
        1,
        false,
        false,
        None,
    );
    inbound.prefers_encryption = true;
    inbound.upload_only = true;
    assert_eq!(inbound.pex_flags(8), pex_flag::ENCRYPTION | pex_flag::SEED);
}
