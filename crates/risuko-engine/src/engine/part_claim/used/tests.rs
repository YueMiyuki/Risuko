use super::*;

#[test]
fn a_claim_covers_a_file_its_partial_file_or_both() {
    let claims = PathClaims::new(UsedPaths {
        finished: vec!["/dl/c/done.bin".into()],
        unfinished: vec!["/dl/whole.bin".into(), "/dl/other.bin.part".into()],
        parts: vec!["/dl/a/film.mkv".into(), "/dl/a/song.mp3.part".into()],
    });
    let claimed = |path: &str| claims.claims(Path::new(path));
    assert!(claimed("/dl/whole.bin") && claimed("/dl/whole.bin.part"));
    assert!(claimed("/dl/other.bin") && claimed("/dl/other.bin.part"));
    assert!(claimed("/dl/a/film.mkv.part") && !claimed("/dl/a/film.mkv"));
    assert!(claimed("/dl/a/song.mp3.part") && !claimed("/dl/a/song.mp3"));
    assert!(claimed("/dl/c/done.bin") && !claimed("/dl/c/done.bin.part"));
    for folder in ["/dl/a", "/dl/c"] {
        assert!(claims.claims_within(Path::new(folder)), "{folder}");
    }
    assert!(!claims.claims_within(Path::new("/dl/b")));
}

fn kept_of(kind: TaskKind, status: TaskStatus, bytes: u64, path: &str) -> PathClaims {
    let task = DownloadTask {
        gid: "other".into(),
        kind,
        status,
        completed_length: bytes,
        files: vec![DownloadFile {
            index: 1,
            path: path.into(),
            length: 10,
            completed_length: bytes,
            selected: true,
            uris: Vec::new(),
        }],
        ..Default::default()
    };
    let deleted = DeletedTasks {
        gids: Vec::new(),
        downloads: vec![DeletedDownload {
            replaces_files: false,
            created_at: 1,
            info_hash: None,
            paths: vec![path.into()],
        }],
    };
    PathClaims::new(deleted.paths_still_used(&[task]))
}

#[test]
fn seeding_ed2k_holds_its_finished_file_until_removed() {
    for status in [TaskStatus::Active, TaskStatus::Paused] {
        let mut task = DownloadTask {
            gid: "ed2k-seeder".into(),
            kind: TaskKind::Ed2k,
            status,
            seeder: true,
            completed_length: 10,
            files: vec![DownloadFile {
                index: 1,
                path: "/dl/shared.iso".into(),
                length: 10,
                completed_length: 10,
                selected: true,
                uris: Vec::new(),
            }],
            ..Default::default()
        };
        let deleted = DeletedTasks {
            gids: Vec::new(),
            downloads: vec![DeletedDownload {
                replaces_files: false,
                created_at: 1,
                info_hash: None,
                paths: vec!["/dl/shared.iso".into()],
            }],
        };
        let claims = PathClaims::new(deleted.paths_still_used(&[task.clone()]));
        assert!(claims.claims(Path::new("/dl/shared.iso")), "{status:?}");
        assert!(
            !claims.claims(Path::new("/dl/shared.iso.part")),
            "{status:?}"
        );

        task.status = TaskStatus::Removed;
        let claims = PathClaims::new(deleted.paths_still_used(&[task]));
        assert!(!claims.claims(Path::new("/dl/shared.iso")));
    }
}

#[test]
fn deleting_a_torrent_does_not_treat_a_non_torrent_file_as_replaced() {
    let http_done = DownloadTask {
        gid: "http".into(),
        kind: TaskKind::Http,
        status: TaskStatus::Complete,
        created_at: 5,
        completed_length: 10,
        files: vec![DownloadFile {
            index: 1,
            path: "/dl/pack.bin".into(),
            length: 10,
            completed_length: 10,
            selected: true,
            uris: Vec::new(),
        }],
        ..Default::default()
    };
    let bt_done = DownloadTask {
        gid: "bt".into(),
        kind: TaskKind::Torrent,
        status: TaskStatus::Complete,
        created_at: 5,
        info_hash: Some("aa".repeat(20)),
        completed_length: 10,
        files: vec![DownloadFile {
            index: 1,
            path: "/dl/bt.bin".into(),
            length: 10,
            completed_length: 10,
            selected: true,
            uris: Vec::new(),
        }],
        ..Default::default()
    };
    let deleted_bt = DeletedDownload {
        replaces_files: true,
        created_at: 10,
        info_hash: Some("bb".repeat(20)),
        paths: vec!["/dl/pack.bin".into()],
    };
    let deleted_http = DeletedDownload {
        replaces_files: true,
        created_at: 10,
        info_hash: None,
        paths: vec!["/dl/bt.bin".into()],
    };
    assert!(!deleted_bt.replaced_the_file_of(&http_done));
    assert!(!deleted_http.replaced_the_file_of(&bt_done));
}

#[test]
fn soulseek_tasks_hold_their_hashed_part_file_by_status() {
    let uri = "slsk://alice/Music/Album/01.flac?size=1024";
    let part = slsk::partial_path_for_uri(uri, "/dl").unwrap();
    let part_str = part.to_string_lossy().into_owned();
    let make = |status| DownloadTask {
        gid: "slsk-1".into(),
        kind: TaskKind::Slsk,
        status,
        dir: "/dl".into(),
        uris: vec![uri.into()],
        files: vec![DownloadFile {
            index: 1,
            path: "/dl/custom-name.flac".into(),
            length: 1024,
            completed_length: 512,
            selected: true,
            uris: Vec::new(),
        }],
        ..Default::default()
    };
    let unrelated = DeletedTasks {
        gids: Vec::new(),
        downloads: vec![DeletedDownload {
            replaces_files: false,
            created_at: 1,
            info_hash: None,
            paths: vec!["/dl/other.bin".into()],
        }],
    };
    let matching = DeletedTasks {
        gids: Vec::new(),
        downloads: vec![DeletedDownload {
            replaces_files: false,
            created_at: 1,
            info_hash: None,
            paths: vec![part_str.clone()],
        }],
    };

    for status in [TaskStatus::Active, TaskStatus::Waiting, TaskStatus::Paused] {
        let claims = PathClaims::new(unrelated.paths_still_used(&[make(status)]));
        assert!(claims.claims(&part), "{status:?}");
    }

    let err_unrelated = PathClaims::new(unrelated.paths_still_used(&[make(TaskStatus::Error)]));
    assert!(!err_unrelated.claims(&part));
    let err_matching = PathClaims::new(matching.paths_still_used(&[make(TaskStatus::Error)]));
    assert!(err_matching.claims(&part));

    for status in [TaskStatus::Complete, TaskStatus::Removed] {
        let claims = PathClaims::new(matching.paths_still_used(&[make(status)]));
        assert!(!claims.claims(&part), "{status:?}");
    }
}

#[test]
fn a_task_keeps_only_what_it_has_written() {
    use TaskKind::{Adc, Ed2k, Ftp, Gnutella, Http, M3u8, Media, Metalink, Torrent, Usenet, G2};
    use TaskStatus::{Active, Complete, Error, Paused, Removed, Scheduled, Waiting};
    const NOTHING: [bool; 2] = [false, false];
    const FILE: [bool; 2] = [true, false];
    const PART: [bool; 2] = [false, true];
    const BOTH: [bool; 2] = [true, true];
    let kept = |kind, status, bytes| {
        let claims = kept_of(kind, status, bytes, "/dl/film.mkv");
        ["/dl/film.mkv", "/dl/film.mkv.part"].map(|path| claims.claims(Path::new(path)))
    };

    for kind in [
        Http, Ftp, M3u8, Metalink, Ed2k, Adc, Gnutella, G2, Usenet, Media, Torrent,
    ] {
        assert_eq!(kept(kind, Complete, 10), FILE, "{kind:?}");
        assert_eq!(kept(kind, Removed, 5), NOTHING, "{kind:?}");
        for status in [Active, Waiting, Paused, Scheduled, Error] {
            let is_active = status == Active;
            let expected = match kind {
                Torrent if status == Error => [NOTHING, BOTH],
                Torrent => [BOTH, BOTH],
                Media if is_active => [BOTH, BOTH],
                Media => [NOTHING, BOTH],
                Http | Ftp | M3u8 | Metalink if !is_active => [NOTHING, PART],
                _ => [PART, PART],
            };
            let found = [0, 5].map(|bytes| kept(kind, status, bytes));
            assert_eq!(found, expected, "{kind:?} {status:?}");
        }
    }
    for kind in [Metalink, Usenet] {
        assert_eq!(kept(kind, Paused, 10), FILE, "{kind:?}");
    }
}

#[test]
fn a_usenet_part_is_kept_under_the_name_it_has_on_disk() {
    let kept = kept_of(TaskKind::Usenet, TaskStatus::Paused, 5, "/dl/README");
    assert!(kept.claims(Path::new("/dl/README.download.part")));
    assert!(!kept.claims(Path::new("/dl/README")));
}
