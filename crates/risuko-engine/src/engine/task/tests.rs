use super::*;
use serde_json::{json, Map};

#[test]
fn a_task_can_be_started_only_once_it_has_what_its_kind_downloads_from() {
    for kind in [
        TaskKind::Http,
        TaskKind::Media,
        TaskKind::M3u8,
        TaskKind::Ed2k,
        TaskKind::Ftp,
        TaskKind::Adc,
        TaskKind::Gnutella,
        TaskKind::G2,
    ] {
        let mut task = DownloadTask {
            kind,
            ..Default::default()
        };
        assert!(!task.can_be_started(), "{kind:?} without uris");
        task.uris = vec!["http://example.com/f".into()];
        assert!(task.can_be_started(), "{kind:?} with uris");
    }

    let mut metalink = DownloadTask {
        kind: TaskKind::Metalink,
        uris: vec!["http://example.com/f".into()],
        ..Default::default()
    };
    assert!(!metalink.can_be_started());
    metalink.files = vec![DownloadFile {
        index: 1,
        path: "/dl/f".into(),
        length: 0,
        completed_length: 0,
        selected: true,
        uris: Vec::new(),
    }];
    assert!(metalink.can_be_started());

    let mut usenet = DownloadTask {
        kind: TaskKind::Usenet,
        files: metalink.files.clone(),
        ..Default::default()
    };
    assert!(!usenet.can_be_started());
    usenet.usenet = Some(UsenetTaskData::default());
    assert!(usenet.can_be_started());

    let torrent = DownloadTask {
        kind: TaskKind::Torrent,
        ..Default::default()
    };
    assert!(torrent.can_be_started());
}

#[test]
fn rpc_status_lists_mirrors_only_when_known() {
    let mut task = DownloadTask {
        gid: "g".into(),
        ..Default::default()
    };
    assert!(task.to_rpc_status(&[]).get("mirrors").is_none());
    task.mirror_progress = vec![MirrorStat {
        uri: "https://a.test/f".into(),
        completed: 1024,
        speed: 512,
        connections: 3,
        state: MirrorState::Active,
    }];
    let status = task.to_rpc_status(&["mirrors".to_string()]);
    assert_eq!(
        status["mirrors"],
        json!([{
            "uri": "https://a.test/f",
            "completedLength": "1024",
            "downloadSpeed": "512",
            "connections": "3",
            "status": "active"
        }])
    );
}

#[test]
fn missing_parts_are_saved_and_listed_only_when_there_are_some() {
    let mut task = DownloadTask::default();
    assert!(task.to_rpc_status(&[]).get("missingParts").is_none());
    assert!(!serde_json::to_string(&task)
        .unwrap()
        .contains("missing_parts"));

    task.missing_parts = true;
    let saved = serde_json::to_string(&task).unwrap();
    let restored: DownloadTask = serde_json::from_str(&saved).unwrap();
    let status = restored.to_rpc_status(&["missingParts".to_string()]);
    assert_eq!(status, json!({ "missingParts": true }));
}

#[test]
fn gid_is_16_hex_chars() {
    let gid = generate_gid();
    assert_eq!(gid.len(), 16);
    assert!(gid.chars().all(|c| c.is_ascii_hexdigit()));
}

#[test]
fn gid_is_unique() {
    let a = generate_gid();
    let b = generate_gid();
    assert_ne!(a, b);
}

#[test]
fn peer_info_serializes_aria2next_fields() {
    let peer = PeerInfo {
        ip: "1.2.3.4".into(),
        port: 6881,
        percent: 50,
        am_choking: true,
        peer_choking: false,
        seeder: false,
        peer_id: "%2DRS0001%2D0123456789ab".into(),
        peer_client_name: "risuko-bt".into(),
        am_interested: true,
        peer_interested: false,
        download_speed: 1024,
        upload_speed: 512,
        downloaded: 4096,
        uploaded: 2048,
        progress: 0.5,
        incoming: true,
        snubbed: false,
        handshaking: false,
        optimistic_unchoke: true,
        bitfield: std::sync::Arc::from([0xff, 0].as_slice()),
    };
    let value = serde_json::to_value(&peer).unwrap();
    assert_eq!(value["peerId"], "%2DRS0001%2D0123456789ab");
    assert_eq!(value["peerClientName"], "risuko-bt");
    assert_eq!(value["amInterested"], "true");
    assert_eq!(value["peerInterested"], "false");
    assert_eq!(value["downloadSpeed"], 1024);
    assert_eq!(value["uploadSpeed"], 512);
    assert_eq!(value["downloaded"], 4096);
    assert_eq!(value["uploaded"], 2048);
    assert_eq!(value["progress"], 0.5);
    assert_eq!(value["incoming"], true);
    assert_eq!(value["snubbed"], false);
    assert_eq!(value["handshaking"], false);
    assert_eq!(value["optimisticUnchoke"], true);
    assert_eq!(value["bitfield"], "ff00");
    assert_eq!(value["amChoking"], "true");
}

#[test]
fn status_as_str() {
    assert_eq!(TaskStatus::Active.as_str(), "active");
    assert_eq!(TaskStatus::Waiting.as_str(), "waiting");
    assert_eq!(TaskStatus::Paused.as_str(), "paused");
    assert_eq!(TaskStatus::Scheduled.as_str(), "scheduled");
    assert_eq!(TaskStatus::Complete.as_str(), "complete");
    assert_eq!(TaskStatus::Error.as_str(), "error");
    assert_eq!(TaskStatus::Removed.as_str(), "removed");
}

#[test]
fn status_is_stopped() {
    assert!(TaskStatus::Complete.is_stopped());
    assert!(TaskStatus::Error.is_stopped());
    assert!(TaskStatus::Removed.is_stopped());
    assert!(!TaskStatus::Active.is_stopped());
    assert!(!TaskStatus::Waiting.is_stopped());
    assert!(!TaskStatus::Paused.is_stopped());
}

#[test]
fn status_display() {
    assert_eq!(format!("{}", TaskStatus::Active), "active");
    assert_eq!(format!("{}", TaskStatus::Complete), "complete");
}

#[test]
fn new_http_basic() {
    let opts = Map::new();
    let uris = vec!["http://example.com/file.zip".to_string()];
    let task = DownloadTask::new_http("gid1".into(), uris.clone(), "/tmp".into(), None, opts);

    assert_eq!(task.gid, "gid1");
    assert_eq!(task.status, TaskStatus::Waiting);
    assert_eq!(task.kind, TaskKind::Http);
    assert_eq!(task.uris, uris);
    assert_eq!(task.dir, "/tmp");
    assert_eq!(task.total_length, 0);
    assert_eq!(task.files.len(), 1);
    assert_eq!(task.files[0].uris.len(), 1);
}

#[test]
fn new_http_strips_part_from_display_path() {
    let mut opts = Map::new();
    opts.insert("out".into(), json!("file.zip.part"));
    let uris = vec!["http://example.com/file.zip".to_string()];
    let task = DownloadTask::new_http("gid1".into(), uris, "/dl".into(), None, opts);

    assert_eq!(task.out, "file.zip.part");
    assert_eq!(task.files[0].path, "/dl/file.zip");
}

#[test]
fn new_torrent_basic() {
    let opts = Map::new();
    let task = DownloadTask::new_torrent("gid2".into(), "/dl".into(), None, opts);

    assert_eq!(task.kind, TaskKind::Torrent);
    assert_eq!(task.status, TaskStatus::Waiting);
    assert!(task.files.is_empty());
    assert!(task.info_hash.is_none());
}

#[test]
fn new_ed2k_sets_file_size() {
    let opts = Map::new();
    let task = DownloadTask::new_simple_protocol(
        "gid3".into(),
        TaskKind::Ed2k,
        "ed2k://|file|test.bin|1024|hash|/".into(),
        "test.bin".into(),
        1024,
        "/dl".into(),
        None,
        opts,
    );

    assert_eq!(task.kind, TaskKind::Ed2k);
    assert_eq!(task.total_length, 1024);
    assert_eq!(task.out, "test.bin");
    assert_eq!(task.files[0].length, 1024);
    assert_eq!(task.files[0].path, "/dl/test.bin");
}

#[test]
fn new_m3u8_basic() {
    let opts = Map::new();
    let task = DownloadTask::new_simple_protocol(
        "gid4".into(),
        TaskKind::M3u8,
        "http://example.com/stream.m3u8".into(),
        "stream.ts".into(),
        0,
        "/dl".into(),
        None,
        opts,
    );

    assert_eq!(task.kind, TaskKind::M3u8);
    assert_eq!(task.out, "stream.ts");
    assert_eq!(task.files[0].path, "/dl/stream.ts");
}

#[test]
fn new_ftp_basic() {
    let opts = Map::new();
    let task = DownloadTask::new_ftp(
        "gid5".into(),
        "ftp://files.example.com/data.csv".into(),
        "/dl".into(),
        None,
        opts,
    );

    assert_eq!(task.kind, TaskKind::Ftp);
    assert_eq!(task.status, TaskStatus::Waiting);
    assert_eq!(task.uris[0], "ftp://files.example.com/data.csv");
}

#[test]
fn new_usenet_sets_kind_and_file_metadata() {
    let files = vec![DownloadFile {
        index: 1,
        path: "/dl/archive.part01.rar".into(),
        length: 42,
        completed_length: 0,
        selected: true,
        uris: Vec::new(),
    }];
    let metadata = UsenetTaskData {
        options: UsenetTaskOptions {
            profile_id: Some("provider-main".into()),
            ..Default::default()
        },
        files: vec![UsenetTaskFile {
            name: "archive.part01.rar".into(),
            subject: "archive.part01.rar yEnc".into(),
            groups: vec!["alt.binaries.example".into()],
            segments: vec![UsenetTaskSegment {
                number: 1,
                bytes: 42,
                message_id: "<part-1@example>".into(),
            }],
        }],
    };

    let task = DownloadTask::new_usenet(
        "ugid".into(),
        "/dl".into(),
        None,
        Some("Release".into()),
        Map::new(),
        files,
    )
    .with_usenet_data(metadata.clone());

    assert_eq!(task.kind, TaskKind::Usenet);
    assert_eq!(task.out, "Release");
    assert_eq!(task.files.len(), 1);
    assert_eq!(task.usenet, Some(metadata));
}

#[test]
fn usenet_metadata_round_trips_without_credentials() {
    let task = DownloadTask::new_usenet(
        "ugid".into(),
        "/dl".into(),
        None,
        None,
        Map::new(),
        Vec::new(),
    )
    .with_usenet_data(UsenetTaskData {
        options: UsenetTaskOptions {
            profile_id: Some("provider-main".into()),
            ..Default::default()
        },
        files: vec![UsenetTaskFile {
            name: "file.bin".into(),
            subject: "file.bin yEnc".into(),
            groups: vec!["alt.binaries.example".into()],
            segments: vec![UsenetTaskSegment {
                number: 1,
                bytes: 7,
                message_id: "<one@example>".into(),
            }],
        }],
    });

    let encoded = serde_json::to_string(&task).unwrap();
    assert!(encoded.contains("profileId"));
    assert!(encoded.contains("messageId"));
    assert!(!encoded.contains("password"));

    let restored: DownloadTask = serde_json::from_str(&encoded).unwrap();
    assert_eq!(restored.kind, TaskKind::Usenet);
    assert_eq!(restored.usenet, task.usenet);
}

#[test]
fn usenet_repair_failure_round_trips_as_non_secret_task_metadata() {
    let mut task = DownloadTask::new_usenet(
        "ugid".into(),
        "/dl".into(),
        None,
        None,
        Map::new(),
        Vec::new(),
    );
    task.usenet_repair_failure = Some(UsenetRepairFailure {
        needed_blocks: 184,
        available_blocks: 62,
        partials_retained: true,
    });

    let encoded = serde_json::to_string(&task).unwrap();
    let restored: DownloadTask = serde_json::from_str(&encoded).unwrap();

    assert_eq!(restored.usenet_repair_failure, task.usenet_repair_failure);
}

#[test]
fn usenet_repair_failure_defaults_when_absent_from_legacy_task_data() {
    let mut task = DownloadTask::new_usenet(
        "ugid".into(),
        "/dl".into(),
        None,
        None,
        Map::new(),
        Vec::new(),
    );
    task.usenet_repair_failure = Some(UsenetRepairFailure {
        needed_blocks: 184,
        available_blocks: 62,
        partials_retained: true,
    });
    let mut encoded = serde_json::to_value(task).unwrap();
    let removed = encoded
        .as_object_mut()
        .unwrap()
        .remove("usenet_repair_failure");

    assert!(
        removed.is_some(),
        "repair failure must be serialized with task data"
    );

    let restored: DownloadTask = serde_json::from_value(encoded).unwrap();

    assert_eq!(restored.usenet_repair_failure, None);
}

fn bt_stamp(path: &[&str], modified: std::time::SystemTime) -> risuko_bt::create::FileStamp {
    risuko_bt::create::FileStamp {
        path: path.iter().map(|part| part.to_string()).collect(),
        length: 4096,
        modified,
    }
}

#[test]
fn file_stamps_round_trip_to_the_nanosecond() {
    // SystemTime on Windows counts in 100 ns steps
    let nanos = if cfg!(windows) {
        123_456_700
    } else {
        123_456_789
    };
    let modified = std::time::UNIX_EPOCH + std::time::Duration::new(1_794_000_000, nanos);
    let stamps = vec![bt_stamp(&["pack", "a.bin"], modified)];
    let stored = TaskFileStamp::from_stamps(&stamps);
    assert_eq!(
        stored,
        [TaskFileStamp {
            path: vec!["pack".into(), "a.bin".into()],
            length: 4096,
            modified_secs: 1_794_000_000,
            modified_nanos: nanos,
        }]
    );
    let task = DownloadTask {
        bt_file_stamps: stored,
        ..Default::default()
    };
    assert_eq!(task.verified_files(), stamps);
}

#[test]
fn a_stamp_before_the_epoch_stores_no_stamps_at_all() {
    let stamps = vec![
        bt_stamp(
            &["a"],
            std::time::UNIX_EPOCH + std::time::Duration::from_secs(5),
        ),
        bt_stamp(
            &["b"],
            std::time::UNIX_EPOCH - std::time::Duration::from_secs(5),
        ),
    ];
    assert!(TaskFileStamp::from_stamps(&stamps).is_empty());
}

#[test]
fn stamps_with_an_impossible_time_convert_to_none_without_panicking() {
    let valid = TaskFileStamp {
        path: vec!["a".into()],
        length: 1,
        modified_secs: 1,
        modified_nanos: 0,
    };
    for broken in [
        TaskFileStamp {
            modified_nanos: 1_000_000_000,
            ..valid.clone()
        },
        TaskFileStamp {
            modified_secs: u64::MAX,
            modified_nanos: 999_999_999,
            ..valid.clone()
        },
    ] {
        let task = DownloadTask {
            bt_file_stamps: vec![valid.clone(), broken],
            ..Default::default()
        };
        assert!(task.verified_files().is_empty());
    }
}

#[test]
fn file_stamps_survive_the_session_file_and_old_entries_load_without_them() {
    let mut task = DownloadTask::new_torrent("tgid".into(), "/dl".into(), None, Map::new());
    let plain = serde_json::to_value(&task).unwrap();
    assert!(plain.get("bt_file_stamps").is_none());

    task.bt_file_stamps = vec![TaskFileStamp {
        path: vec!["a".into()],
        length: 7,
        modified_secs: 3,
        modified_nanos: 4,
    }];
    let encoded = serde_json::to_value(&task).unwrap();
    assert_eq!(
        encoded["bt_file_stamps"],
        json!([{"path": ["a"], "length": 7, "modifiedSecs": 3, "modifiedNanos": 4}])
    );
    let restored: DownloadTask = serde_json::from_value(encoded.clone()).unwrap();
    assert_eq!(restored.bt_file_stamps, task.bt_file_stamps);

    let mut legacy = encoded;
    assert!(legacy
        .as_object_mut()
        .unwrap()
        .remove("bt_file_stamps")
        .is_some());
    let restored: DownloadTask = serde_json::from_value(legacy).unwrap();
    assert!(restored.bt_file_stamps.is_empty());
}

#[test]
fn a_resume_record_survives_the_session_file_and_a_broken_one_counts_as_none() {
    use risuko_bt::{KnownFiles, ResumeRecord};
    let mut task = DownloadTask::new_torrent("tgid".into(), "/dl".into(), None, Map::new());
    assert!(serde_json::to_value(&task)
        .unwrap()
        .get("bt_resume")
        .is_none());

    let record = ResumeRecord {
        pieces: vec![0xff, 0x81, 0],
        disk_state: std::array::from_fn(|i| i as u8),
    };
    task.bt_resume = Some(TaskResumeRecord::from_record(&record));
    let encoded = serde_json::to_string(&task).unwrap();
    let mut restored: DownloadTask = serde_json::from_str(&encoded).unwrap();
    assert_eq!(restored.known_files(), KnownFiles::Resumed(record));

    for (pieces, disk_state) in [("/4EA", "00".repeat(31)), ("*", "00".repeat(32))] {
        restored.bt_resume = Some(TaskResumeRecord {
            pieces: pieces.into(),
            disk_state,
        });
        assert_eq!(restored.known_files(), KnownFiles::Unchecked);
    }
}

#[test]
fn what_is_known_about_the_files_is_not_sent_to_clients() {
    let mut task = DownloadTask::new_torrent("tgid".into(), "/dl".into(), None, Map::new());
    task.bt_file_stamps = vec![TaskFileStamp::default()];
    task.bt_resume = Some(TaskResumeRecord {
        pieces: "marked-pieces".into(),
        disk_state: "marked-state".into(),
    });
    let status = serde_json::to_string(&task.to_rpc_status(&[])).unwrap();
    for hidden in ["modifiedSecs", "bt_file_stamps", "bt_resume", "marked"] {
        assert!(!status.contains(hidden), "{hidden}");
    }
}

#[test]
fn rpc_status_all_keys() {
    let task = DownloadTask::new_http(
        "test_gid".into(),
        vec!["http://example.com/f.bin".into()],
        "/tmp".into(),
        None,
        Map::new(),
    );
    let status = task.to_rpc_status(&[]);
    let obj = status.as_object().unwrap();

    assert_eq!(obj.get("gid").unwrap(), "test_gid");
    assert_eq!(obj.get("status").unwrap(), "waiting");
    assert!(obj.contains_key("totalLength"));
    assert!(obj.contains_key("files"));
    assert!(obj.contains_key("dir"));
}

#[test]
fn rpc_status_filtered_keys() {
    let task = DownloadTask::new_http(
        "test_gid".into(),
        vec!["http://example.com/f.bin".into()],
        "/tmp".into(),
        None,
        Map::new(),
    );
    let keys = vec!["gid".to_string(), "status".to_string()];
    let status = task.to_rpc_status(&keys);
    let obj = status.as_object().unwrap();

    assert_eq!(obj.len(), 2);
    assert!(obj.contains_key("gid"));
    assert!(obj.contains_key("status"));
}

fn usenet_task_with_segments() -> DownloadTask {
    let file = |name: &str, count: u32| UsenetTaskFile {
        name: name.into(),
        subject: format!("{name} yEnc"),
        groups: vec!["alt.binaries.example".into()],
        segments: (1..=count)
            .map(|number| UsenetTaskSegment {
                number,
                bytes: 10,
                message_id: format!("<{name}-{number}@example>"),
            })
            .collect(),
    };
    DownloadTask::new_usenet(
        "ugid".into(),
        "/dl".into(),
        None,
        None,
        Map::new(),
        Vec::new(),
    )
    .with_usenet_data(UsenetTaskData {
        options: UsenetTaskOptions::default(),
        files: vec![file("one.bin", 3), file("two.bin", 2)],
    })
}

#[test]
fn dropping_usenet_articles_keeps_file_names() {
    let mut task = usenet_task_with_segments();
    let before = task.usenet.clone().unwrap();

    task.drop_usenet_articles();

    let after = task.usenet.as_ref().unwrap();
    assert_eq!(after.options, before.options);
    assert_eq!(after.files.len(), 2);
    for (kept, original) in after.files.iter().zip(&before.files) {
        assert_eq!(kept.name, original.name);
        assert_eq!(kept.subject, original.subject);
        assert_eq!(kept.groups, original.groups);
        assert!(kept.segments.is_empty());
        assert_eq!(kept.segments.capacity(), 0);
    }

    let mut plain = DownloadTask::default();
    plain.drop_usenet_articles();
    assert!(plain.usenet.is_none());
}

#[test]
fn usenet_articles_dropped_only_when_files_exist_without_segments() {
    let mut task = usenet_task_with_segments();
    assert!(!task.usenet_articles_dropped());

    task.drop_usenet_articles();
    assert!(task.usenet_articles_dropped());

    assert!(!DownloadTask::default().usenet_articles_dropped());

    task.usenet.as_mut().unwrap().files.clear();
    assert!(!task.usenet_articles_dropped());
}

#[test]
fn rpc_status_stage_request_skips_usenet_manifest() {
    let mut task = DownloadTask::new_usenet(
        "ugid".into(),
        "/dl".into(),
        None,
        None,
        Map::new(),
        Vec::new(),
    )
    .with_usenet_data(UsenetTaskData {
        options: UsenetTaskOptions::default(),
        files: vec![UsenetTaskFile {
            name: "large.nzb.file".into(),
            subject: "large.nzb.file".into(),
            groups: vec!["alt.binaries.example".into()],
            segments: vec![UsenetTaskSegment {
                number: 1,
                bytes: 1,
                message_id: "example".into(),
            }],
        }],
    });
    task.usenet_stage = Some("assembling".into());

    let status = task.to_rpc_status(&["usenetStage".to_string()]);
    let object = status.as_object().unwrap();
    assert_eq!(
        object.get("usenetStage"),
        Some(&Value::String("assembling".into()))
    );
    assert!(!object.contains_key("usenet"));
}

#[test]
fn rpc_status_torrent_has_bittorrent_field() {
    let mut task = DownloadTask::new_torrent("tgid".into(), "/dl".into(), None, Map::new());
    task.info_hash = Some("abc123".into());
    task.bt_name = Some("My Torrent".into());

    let status = task.to_rpc_status(&[]);
    let obj = status.as_object().unwrap();

    assert!(obj.contains_key("bittorrent"));
    assert!(obj.contains_key("seeder"));
    let bt = obj.get("bittorrent").unwrap().as_object().unwrap();
    assert_eq!(bt.get("infoHash").unwrap(), "abc123");
}

#[test]
fn rpc_status_reports_tracker_swarm_counts_once_known() {
    let mut task = DownloadTask::new_torrent("tgid".into(), "/dl".into(), None, Map::new());
    task.status = TaskStatus::Active;
    let status = task.to_rpc_status(&[]);
    assert!(status.get("swarmSeeders").is_none());
    assert!(status.get("swarmLeechers").is_none());

    task.swarm_seeders = Some(7);
    task.swarm_leechers = Some(3);
    let status = task.to_rpc_status(&[]);
    assert_eq!(status.get("swarmSeeders"), Some(&json!("7")));
    assert_eq!(status.get("swarmLeechers"), Some(&json!("3")));

    task.status = TaskStatus::Paused;
    let status = task.to_rpc_status(&[]);
    assert!(status.get("swarmSeeders").is_none());
    assert!(status.get("swarmLeechers").is_none());
}

#[test]
fn rpc_status_reports_verified_length_only_while_a_torrent_is_checked() {
    let mut task = DownloadTask::new_torrent("tgid".into(), "/dl".into(), None, Map::new());
    task.status = TaskStatus::Active;
    let verified = |task: &DownloadTask| {
        let keys = ["verifiedLength".to_string()];
        let asked = task.to_rpc_status(&keys).get("verifiedLength").cloned();
        assert_eq!(
            task.to_rpc_status(&[]).get("verifiedLength"),
            asked.as_ref()
        );
        asked
    };
    assert_eq!(verified(&task), None);
    task.verified_length = Some(42);
    assert_eq!(verified(&task), Some(json!("42")));

    let mut saved = serde_json::to_value(&task).unwrap();
    assert!(saved.get("verified_length").is_none());
    saved["bt_recheck"] = json!({ "status": "paused", "seeding": true });
    let mut task: DownloadTask = serde_json::from_value(saved).unwrap();
    assert!(task.rechecks_finished_files());
    assert_eq!(verified(&task), Some(json!("0")));
    task.status = TaskStatus::Paused;
    assert_eq!(verified(&task), None);
}

#[test]
fn rpc_status_emits_usenet_repair_failure_for_usenet_tasks() {
    let mut task = DownloadTask::new_usenet(
        "ugid".into(),
        "/dl".into(),
        None,
        None,
        Map::new(),
        Vec::new(),
    );
    task.usenet_repair_failure = Some(UsenetRepairFailure {
        needed_blocks: 184,
        available_blocks: 62,
        partials_retained: true,
    });

    let status = task.to_rpc_status(&[]);

    assert_eq!(
        status.get("usenetRepairFailure"),
        Some(&json!({
            "neededBlocks": 184,
            "availableBlocks": 62,
            "partialsRetained": true,
        }))
    );
}

#[test]
fn test_info_hash_v2_and_meta_version_emitted_both_places() {
    let mut task = DownloadTask::new_torrent("tgid".into(), "/dl".into(), None, Map::new());
    task.info_hash = Some("aabbccdd".into());
    task.info_hash_v2 = Some("deadbeef".into());
    task.meta_version = Some("hybrid".into());

    let status = task.to_rpc_status(&[]);
    let obj = status.as_object().unwrap();

    assert_eq!(
        obj.get("infoHashV2").unwrap(),
        "deadbeef",
        "infoHashV2 must be present at RPC root"
    );
    assert_eq!(
        obj.get("metaVersion").unwrap(),
        "hybrid",
        "metaVersion must be present at RPC root"
    );

    let bt = obj.get("bittorrent").unwrap().as_object().unwrap();
    assert_eq!(
        bt.get("infoHashV2").unwrap(),
        "deadbeef",
        "infoHashV2 must be present inside bittorrent"
    );
    assert_eq!(
        bt.get("metaVersion").unwrap(),
        "hybrid",
        "metaVersion must be present inside bittorrent"
    );
}

#[test]
fn rpc_status_ed2k_has_ed2k_link() {
    let task = DownloadTask::new_simple_protocol(
        "egid".into(),
        TaskKind::Ed2k,
        "ed2k://|file|test|100|hash|/".into(),
        "test".into(),
        100,
        "/dl".into(),
        None,
        Map::new(),
    );
    let status = task.to_rpc_status(&[]);
    let obj = status.as_object().unwrap();
    assert!(obj.contains_key("ed2kLink"));
    assert_eq!(obj["seeder"], "false");
    assert!(!obj.contains_key("bittorrent"));
}

#[test]
fn a_seeding_task_reports_how_long_it_has_seeded() {
    let ed2k = DownloadTask::new_simple_protocol(
        "egid".into(),
        TaskKind::Ed2k,
        "ed2k://|file|test|100|hash|/".into(),
        "test".into(),
        100,
        "/dl".into(),
        None,
        Map::new(),
    );
    assert_eq!(ed2k.to_rpc_status(&[])["seedingTime"], "0");

    let mut torrent = DownloadTask::new_torrent("tgid".into(), "/dl".into(), None, Map::new());
    torrent.seeder = true;
    torrent.seeded_ms = 5000;
    assert_eq!(torrent.to_rpc_status(&[])["seedingTime"], "5000");

    torrent.seeding_since = now_ms() - 60_000;
    let reported: u64 = torrent.to_rpc_status(&[])["seedingTime"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((65_000..70_000).contains(&reported), "{reported}");

    let http = DownloadTask::new_http(
        "hgid".into(),
        vec!["http://example.com/f.bin".into()],
        "/dl".into(),
        None,
        Map::new(),
    );
    assert!(http.to_rpc_status(&[]).get("seedingTime").is_none());
}

#[test]
fn rpc_status_ed2k_includes_kad_status_and_filtered_status() {
    let mut task = DownloadTask::new_simple_protocol(
        "egid".into(),
        TaskKind::Ed2k,
        "ed2k://|file|test|100|hash|/".into(),
        "test".into(),
        100,
        "/dl".into(),
        None,
        Map::new(),
    );
    task.ed2k_kad = Some(Ed2kKadTaskStatus {
        state: "searching".into(),
        queried_nodes: 3,
        discovered_sources: 7,
        error: None,
    });

    let full = task.to_rpc_status(&[]);
    assert_eq!(
        full.get("ed2kKad"),
        Some(&json!({
            "state": "searching",
            "queriedNodes": 3,
            "discoveredSources": 7,
        }))
    );

    let filtered = task.to_rpc_status(&["ed2kKad".into()]);
    assert_eq!(filtered.get("ed2kKad"), full.get("ed2kKad"));
}

#[test]
fn new_media_with_out() {
    let mut opts = Map::new();
    opts.insert("out".into(), json!("video.mp4"));
    let uri = "https://www.youtube.com/watch?v=test123".to_string();
    let task = DownloadTask::new_media("ygid1".into(), uri.clone(), "/dl".into(), None, opts);

    assert_eq!(task.kind, TaskKind::Media);
    assert_eq!(task.status, TaskStatus::Waiting);
    assert_eq!(task.uris, vec![uri.clone()]);
    assert_eq!(task.files[0].path, "/dl/video.mp4");
    assert_eq!(task.files[0].uris[0].uri, uri);
    assert_eq!(task.files[0].uris[0].status, UriStatus::Waiting);
}

#[test]
fn new_media_without_out() {
    let opts = Map::new();
    let uri = "https://www.youtube.com/watch?v=abc".to_string();
    let task = DownloadTask::new_media("ygid2".into(), uri.clone(), "/dl".into(), None, opts);

    assert_eq!(task.kind, TaskKind::Media);
    assert_eq!(task.status, TaskStatus::Waiting);
    assert_eq!(task.uris, vec![uri.clone()]);
    assert_eq!(task.files[0].path, uri);
    assert_eq!(task.files[0].uris[0].status, UriStatus::Waiting);
}
