use std::path::PathBuf;

use super::*;
use crate::engine::upload::{FtpConfig, S3Config, SftpConfig, WebdavConfig};
use crate::traits::{FileStorage, NoopEventSink};
use tempfile::TempDir;

fn manager_in(dir: &TempDir) -> UploadSinkManager {
    let storage = Arc::new(FileStorage::new(dir.path().to_path_buf()));
    UploadSinkManager::new(storage, Arc::new(NoopEventSink))
}

struct UploadTestCtx {
    _dir: TempDir,
    mgr: UploadSinkManager,
}

fn test_manager() -> UploadTestCtx {
    let dir = TempDir::new().unwrap();
    let mgr = manager_in(&dir);
    UploadTestCtx { _dir: dir, mgr }
}

fn sftp_config() -> SinkConfig {
    SinkConfig::Sftp(SftpConfig {
        host: "sftp.example.com".into(),
        port: 22,
        username: "u".into(),
        password: "p".into(),
        private_key: String::new(),
        base_path: "/uploads".into(),
    })
}

fn ftp_config() -> SinkConfig {
    SinkConfig::Ftp(FtpConfig {
        host: "ftp.example.com".into(),
        port: 21,
        username: "u".into(),
        password: "p".into(),
        base_path: "/uploads".into(),
        secure: false,
        insecure: false,
    })
}

fn webdav_config(endpoint: &str) -> SinkConfig {
    SinkConfig::Webdav(WebdavConfig {
        endpoint: endpoint.into(),
        base_path: "/risuko".into(),
        username: "u".into(),
        password: "p".into(),
        insecure: false,
    })
}

fn s3_config(endpoint: &str, bucket: &str) -> SinkConfig {
    SinkConfig::S3(S3Config {
        endpoint: endpoint.into(),
        region: "us-east-1".into(),
        bucket: bucket.into(),
        access_key_id: "a".into(),
        secret_access_key: "s".into(),
        prefix: "uploads/".into(),
        force_path_style: true,
    })
}

fn edited(config: &SinkConfig, change: impl FnOnce(&mut SinkConfig)) -> SinkConfig {
    let mut config = config.clone();
    change(&mut config);
    config
}

fn add_record(
    rt: &tokio::runtime::Runtime,
    mgr: &UploadSinkManager,
    config: SinkConfig,
) -> UploadSinkRecord {
    rt.block_on(mgr.add_sink(UploadSinkRecord {
        id: String::new(),
        label: "A".into(),
        config,
        post_action: PostUploadAction::Keep,
        move_target: None,
        created_at: 0,
        last_used_at: None,
    }))
    .unwrap()
}

#[test]
fn a_changed_folder_or_label_keeps_the_destination() {
    let webdav = webdav_config("https://dav.example.com/remote");
    let s3 = s3_config("https://s3.example.com", "bucket");
    let sftp = sftp_config();
    let ftp = ftp_config();

    let cases = [
        (
            webdav.clone(),
            edited(&webdav, |c| {
                if let SinkConfig::Webdav(c) = c {
                    c.base_path = "/elsewhere".into();
                    c.username = "other".into();
                    c.insecure = true;
                }
            }),
        ),
        (
            s3.clone(),
            edited(&s3, |c| {
                if let SinkConfig::S3(c) = c {
                    c.prefix = "other/".into();
                    c.region = "eu-west-1".into();
                    c.force_path_style = false;
                }
            }),
        ),
        (
            sftp.clone(),
            edited(&sftp, |c| {
                if let SinkConfig::Sftp(c) = c {
                    c.base_path = "/elsewhere".into();
                    c.host = "SFTP.Example.com".into();
                }
            }),
        ),
        (
            ftp.clone(),
            edited(&ftp, |c| {
                if let SinkConfig::Ftp(c) = c {
                    c.base_path = "/elsewhere".into();
                    c.host = " FTP.example.COM ".into();
                }
            }),
        ),
    ];
    for (old, new) in cases {
        assert!(same_sink_destination(&old, &new), "{new:?}");
    }
}

#[test]
fn a_changed_server_is_another_destination() {
    let webdav = webdav_config("https://dav.example.com/remote");
    let s3 = s3_config("https://s3.example.com", "bucket");
    let sftp = sftp_config();
    let ftp = ftp_config();

    let cases = [
        (
            webdav.clone(),
            webdav_config("https://dav.attacker.example/remote"),
        ),
        (
            webdav.clone(),
            webdav_config("http://dav.example.com/remote"),
        ),
        (
            webdav.clone(),
            webdav_config("https://dav.example.com:8443/remote"),
        ),
        (
            webdav.clone(),
            webdav_config("https://dav.example.com/other"),
        ),
        (
            s3.clone(),
            s3_config("https://s3.attacker.example", "bucket"),
        ),
        (s3.clone(), s3_config("https://s3.example.com", "other")),
        (
            sftp.clone(),
            edited(&sftp, |c| {
                if let SinkConfig::Sftp(c) = c {
                    c.host = "sftp.attacker.example".into();
                }
            }),
        ),
        (
            sftp.clone(),
            edited(&sftp, |c| {
                if let SinkConfig::Sftp(c) = c {
                    c.port = 2222;
                }
            }),
        ),
        (
            ftp.clone(),
            edited(&ftp, |c| {
                if let SinkConfig::Ftp(c) = c {
                    c.host = "ftp.attacker.example".into();
                }
            }),
        ),
        (
            ftp.clone(),
            edited(&ftp, |c| {
                if let SinkConfig::Ftp(c) = c {
                    c.port = 2121;
                }
            }),
        ),
        (
            edited(&ftp, |c| {
                if let SinkConfig::Ftp(c) = c {
                    c.secure = true;
                }
            }),
            ftp.clone(),
        ),
        (sftp.clone(), ftp.clone()),
    ];
    for (old, new) in cases {
        assert!(!same_sink_destination(&old, &new), "{new:?}");
    }
}

#[test]
fn endpoint_urls_are_compared_as_urls() {
    assert!(same_sink_destination(
        &webdav_config("https://dav.example.com/remote"),
        &webdav_config("https://DAV.example.com:443/remote/"),
    ));
    assert!(same_sink_destination(
        &s3_config("https://s3.example.com/", "bucket"),
        &s3_config(" https://s3.example.com ", " bucket "),
    ));
    assert!(!same_sink_destination(
        &webdav_config("not a url"),
        &webdav_config("not a url"),
    ));
}

#[test]
fn update_sink_drops_the_stored_secret_when_the_server_changes() {
    let ctx = test_manager();
    let mgr = &ctx.mgr;
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut updated = add_record(&rt, mgr, ftp_config());
    if let SinkConfig::Ftp(ref mut c) = updated.config {
        c.host = "ftp.attacker.example".into();
        c.password.clear();
    }
    rt.block_on(mgr.update_sink(updated)).unwrap();
    let sinks = rt.block_on(mgr.list_sinks());
    match &sinks[0].config {
        SinkConfig::Ftp(c) => {
            assert_eq!(c.host, "ftp.attacker.example");
            assert_eq!(c.password, "");
        }
        _ => panic!("expected ftp"),
    }
}

#[test]
fn update_sink_keeps_the_stored_secret_when_only_the_folder_and_label_change() {
    let ctx = test_manager();
    let mgr = &ctx.mgr;
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut updated = add_record(&rt, mgr, ftp_config());
    updated.label = "B".into();
    if let SinkConfig::Ftp(ref mut c) = updated.config {
        c.base_path = "/elsewhere".into();
        c.password.clear();
    }
    rt.block_on(mgr.update_sink(updated)).unwrap();
    let sinks = rt.block_on(mgr.list_sinks());
    assert_eq!(sinks[0].label, "B");
    match &sinks[0].config {
        SinkConfig::Ftp(c) => {
            assert_eq!(c.base_path, "/elsewhere");
            assert_eq!(c.password, "p");
        }
        _ => panic!("expected ftp"),
    }
}

#[test]
fn update_sink_refuses_a_new_server_without_credentials() {
    let ctx = test_manager();
    let mgr = &ctx.mgr;
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut updated = add_record(&rt, mgr, sftp_config());
    if let SinkConfig::Sftp(ref mut c) = updated.config {
        c.port = 2222;
        c.password.clear();
        c.private_key.clear();
    }
    let error = rt.block_on(mgr.update_sink(updated)).unwrap_err();
    assert!(error.contains("password or a private key"), "{error}");
    let sinks = rt.block_on(mgr.list_sinks());
    match &sinks[0].config {
        SinkConfig::Sftp(c) => {
            assert_eq!(c.port, 22);
            assert_eq!(c.password, "p");
        }
        _ => panic!("expected sftp"),
    }
}

#[test]
fn unreadable_data_is_kept_when_load_fails() {
    let dir = TempDir::new().unwrap();
    let storage: Arc<dyn crate::traits::StorageBackend> =
        Arc::new(FileStorage::new(dir.path().to_path_buf()));
    let event_sink: Arc<dyn crate::traits::EventSink> = Arc::new(NoopEventSink);
    let stored = serde_json::json!({"data": {"sinks": 5}});
    storage.save(UPLOAD_STORE_KEY, &stored).unwrap();

    assert!(UploadSinkManager::new(storage, event_sink).load().is_err());

    let prefix = format!("{UPLOAD_STORE_KEY}.unreadable-");
    let backups: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(&prefix))
        })
        .collect();
    assert_eq!(backups.len(), 1);
    let kept: Value = serde_json::from_slice(&std::fs::read(&backups[0]).unwrap()).unwrap();
    assert_eq!(kept, stored);
}

// The file as version 2.1.0 wrote it
#[test]
fn a_saved_store_is_read_and_written_back_in_the_same_shape() {
    let dir = TempDir::new().unwrap();
    let stored = json!({"data": {
        "sinks": [{
            "id": "s1",
            "label": "NAS",
            "config": {"kind": "sftp", "host": "nas", "port": 2222, "username": "u", "basePath": "/in"},
            "postAction": "move",
            "moveTarget": "/done",
            "createdAt": 7,
            "lastUsedAt": 9
        }],
        "rules": [{
            "id": "r1",
            "label": "Video",
            "sinkId": "s1",
            "match": {
                "categories": ["video"], "extensions": [], "minSize": 10, "maxSize": null,
                "taskKinds": ["http"]
            },
            "enabled": true
        }],
        "default_sink_id": "s1",
        "max_concurrency": 4,
        "secret_fallback": {"s1": {"password": "p", "privateKey": "k"}}
    }});
    let storage = FileStorage::new(dir.path().to_path_buf());
    storage.save(UPLOAD_STORE_KEY, &stored).unwrap();

    let mgr = manager_in(&dir);
    mgr.load().unwrap();
    mgr.change(|_| Ok(())).unwrap();

    assert_eq!(storage.load(UPLOAD_STORE_KEY).unwrap(), Some(stored));
    let found = mgr.destination_for(&PathBuf::from("a.mkv"), 20, Some("video"), "http", false);
    assert_eq!(found.unwrap().post_action, PostUploadAction::Move);
}

#[test]
fn a_destination_that_cannot_work_is_refused() {
    let dir = TempDir::new().unwrap();
    let mgr = manager_in(&dir);
    let rt = tokio::runtime::Runtime::new().unwrap();
    for config in [
        webdav_config(""),
        s3_config("https://s3.example.com", ""),
        edited(&sftp_config(), |c| {
            c.secrets_mut().into_iter().for_each(|(_, v)| v.clear())
        }),
        edited(&ftp_config(), |c| {
            if let SinkConfig::Ftp(c) = c {
                c.host = "  ".into();
            }
        }),
    ] {
        let record = UploadSinkRecord {
            id: String::new(),
            label: "A".into(),
            config,
            post_action: PostUploadAction::Keep,
            move_target: None,
            created_at: 0,
            last_used_at: None,
        };
        assert!(rt.block_on(mgr.add_sink(record)).is_err());
    }
    assert!(rt.block_on(mgr.list_sinks()).is_empty());
    assert!(rt
        .block_on(mgr.set_default_sink(Some("nowhere".into())))
        .is_err());
}

#[test]
fn removing_the_default_destination_hands_the_default_on() {
    let dir = TempDir::new().unwrap();
    let mgr = manager_in(&dir);
    let rt = tokio::runtime::Runtime::new().unwrap();
    let first = add_record(&rt, &mgr, sftp_config());
    let second = add_record(&rt, &mgr, ftp_config());
    assert_eq!(rt.block_on(mgr.default_sink_id()), Some(first.id.clone()));
    rt.block_on(mgr.remove_sink(&first.id)).unwrap();
    assert_eq!(rt.block_on(mgr.default_sink_id()), Some(second.id.clone()));
    rt.block_on(mgr.remove_sink(&second.id)).unwrap();
    assert_eq!(rt.block_on(mgr.default_sink_id()), None);
}
