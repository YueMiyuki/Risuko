use serde_json::{json, Map, Value};

pub const DEFAULT_SEED_RATIO: f64 = 1.0;
pub const DEFAULT_CONCURRENT_DOWNLOADS: u16 = 5;
pub const DEFAULT_RPC_PORT: u16 = 16800;
pub const DEFAULT_RPC_HOST: &str = "127.0.0.1";
pub const DEFAULT_PBH_LISTEN_PORT: u16 = 16801;
pub const DEFAULT_ED2K_PORT: u16 = 4662;
pub const DEFAULT_ED2K_KAD_PORT: u16 = 4672;
pub const DEFAULT_SLSK_SERVER: &str = "server.slsknet.org:2242";
pub const DEFAULT_SLSK_PORT: u16 = 2234;
pub const DEFAULT_SLSK_SLOTS: u16 = 2;
pub const DEFAULT_SLSK_QUEUE_PER_USER: u16 = 50;
pub const DEFAULT_BT_CONNECTIONS: u16 = 400;

pub fn system_defaults() -> Map<String, Value> {
    let downloads_dir = default_download_dir().to_string_lossy().to_string();
    let file_allocation = if cfg!(target_os = "android") {
        "none"
    } else {
        "falloc"
    };

    let mut m = Map::new();
    m.insert("all-proxy".into(), json!(""));
    m.insert("p2p-proxy".into(), json!(""));
    m.insert("p2p-udp-proxy".into(), json!(""));
    m.insert("auto-file-renaming".into(), json!(true));
    m.insert("bt-force-encryption".into(), json!(false));
    m.insert("bt-load-saved-metadata".into(), json!(true));
    m.insert("bt-save-metadata".into(), json!(true));
    m.insert("bt-create-subfolder".into(), json!(true));
    m.insert("bt-tracker".into(), json!(""));
    m.insert("bt-max-peers-per-torrent".into(), json!(100));
    m.insert("bt-max-outstanding-per-peer".into(), json!(0));
    m.insert("bt-max-connections".into(), json!(DEFAULT_BT_CONNECTIONS));
    m.insert("bt-ban-corrupt-peers".into(), json!(true));
    m.insert("bt-ban-corrupt-strikes".into(), json!(3));
    m.insert("bt-upload-rate-limit".into(), json!(0));
    m.insert("bt-enable-upnp".into(), json!(true));
    m.insert("bt-upnp-lease".into(), json!(300));
    m.insert("bt-enable-lsd".into(), json!(true));
    m.insert("bt-encryption-policy".into(), json!("prefer"));
    m.insert("bt-listen-v6".into(), json!(false));
    m.insert("dht-listen-port".into(), json!(26701));
    m.insert("dir".into(), json!(downloads_dir));
    m.insert("doh-enable".into(), json!(false));
    m.insert("doh-url".into(), json!(""));
    m.insert("doh-bootstrap".into(), json!(""));
    m.insert("doh-fallback".into(), json!(true));
    m.insert("ed2k-enable-kad".into(), json!(true));
    m.insert("ed2k-enable-upload".into(), json!(true));
    m.insert("ed2k-kad-port".into(), json!(DEFAULT_ED2K_KAD_PORT));
    m.insert("ed2k-server".into(), json!("176.123.5.89:4725,45.82.80.155:5687,85.239.33.123:4232,91.208.162.87:4232,145.239.2.134:4661"));
    m.insert("slsk-enable".into(), json!(false));
    m.insert("slsk-username".into(), json!(""));
    m.insert("slsk-server".into(), json!(DEFAULT_SLSK_SERVER));
    m.insert("slsk-listen-port".into(), json!(DEFAULT_SLSK_PORT));
    m.insert("slsk-download-dir".into(), json!(""));
    m.insert("slsk-file-in-parent-folder".into(), json!(false));
    m.insert("slsk-share-enable".into(), json!(false));
    m.insert("slsk-share-dirs".into(), json!([]));
    m.insert("slsk-upload-slots".into(), json!(DEFAULT_SLSK_SLOTS));
    m.insert(
        "slsk-max-queued-per-user".into(),
        json!(DEFAULT_SLSK_QUEUE_PER_USER),
    );
    m.insert("file-allocation".into(), json!(file_allocation));
    m.insert("listen-port".into(), json!(21301));
    m.insert(
        "max-concurrent-downloads".into(),
        json!(DEFAULT_CONCURRENT_DOWNLOADS),
    );
    m.insert("max-download-limit".into(), json!(0));
    m.insert("max-overall-download-limit".into(), json!(0));
    m.insert("max-overall-upload-limit".into(), json!(0));
    m.insert("no-proxy".into(), json!(""));
    m.insert("p2p-no-proxy".into(), json!(""));
    m.insert("p2p-udp-no-proxy".into(), json!(""));
    m.insert("rpc-listen-port".into(), json!(DEFAULT_RPC_PORT));
    m.insert("rpc-secret".into(), json!(""));
    m.insert("rpc-secret-initialized".into(), json!(false));
    m.insert("pbh-enable".into(), json!(false));
    m.insert("pbh-listen-port".into(), json!(DEFAULT_PBH_LISTEN_PORT));
    m.insert("pbh-rpc-secret".into(), json!(""));
    m.insert("remote-time".into(), json!(false));
    m.insert("rpc-allow-any-dir".into(), json!(false));
    m.insert("rpc-allow-origin-all".into(), json!(false));
    m.insert("seed-ratio".into(), json!(DEFAULT_SEED_RATIO));
    m.insert("seed-time".into(), json!(0));
    m.insert("split".into(), json!(16));
    m.insert(
        "user-agent".into(),
        json!("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36"),
    );
    m
}

fn default_download_dir() -> std::path::PathBuf {
    #[cfg(target_os = "android")]
    {
        let public_downloads = std::path::PathBuf::from("/storage/emulated/0/Download/Risuko");
        if let Some(parent) = public_downloads.parent() {
            if is_writable_dir(parent) {
                return public_downloads;
            }
        }
        let app_external = std::path::PathBuf::from(
            "/storage/emulated/0/Android/data/app.risuko.mobile/files/Download",
        );
        if let Some(parent) = app_external.parent() {
            if is_writable_dir(parent) {
                return app_external;
            }
        }
        if let Some(home) = dirs::home_dir() {
            return home.join("Download");
        }
    }

    dirs::download_dir()
        .or_else(|| dirs::home_dir().map(|p| p.join("Downloads")))
        .or_else(|| std::env::current_dir().ok().map(|p| p.join("Downloads")))
        .unwrap_or_else(|| std::env::temp_dir().join("Downloads"))
}

#[cfg(target_os = "android")]
fn is_writable_dir(path: &std::path::Path) -> bool {
    if !path.is_dir() {
        return false;
    }
    let probe = path.join(".risuko-write-test");
    match std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&probe)
    {
        Ok(_) => {
            let _ = std::fs::remove_file(probe);
            true
        }
        Err(_) => false,
    }
}

pub fn user_defaults() -> Map<String, Value> {
    let is_macos = cfg!(target_os = "macos");
    let is_not_macos = !is_macos;

    let mut m = Map::new();
    m.insert("auto-detect-low-speed-tasks".into(), json!(false));
    m.insert("auto-check-update".into(), json!(false));
    m.insert("auto-retry".into(), json!(false));
    m.insert("auto-retry-interval".into(), json!(5));
    m.insert("auto-retry-max-attempts".into(), json!(5));
    m.insert("auto-retry-strategy".into(), json!("static"));
    m.insert("auto-sync-tracker".into(), json!(true));
    m.insert("doh-provider".into(), json!("cloudflare"));
    m.insert("favorite-directories".into(), json!([]));
    m.insert("font-family".into(), json!("system"));
    m.insert("font-size".into(), json!("default"));
    m.insert("hide-app-menu".into(), json!(is_not_macos));
    m.insert("history-directories".into(), json!([]));
    m.insert("enable-seeding".into(), json!(false));
    m.insert("keep-seeding".into(), json!(false));
    m.insert("last-check-update-time".into(), json!(0));
    m.insert("last-sync-tracker-time".into(), json!(0));
    m.insert("locale".into(), json!("auto"));
    m.insert("log-dir-override".into(), json!(""));
    m.insert("log-level".into(), json!("warn"));
    m.insert("low-speed-threshold".into(), json!(20));
    m.insert("new-task-show-downloading".into(), json!(true));
    m.insert("no-confirm-before-delete-task".into(), json!(false));
    m.insert("open-at-login".into(), json!(false));
    m.insert("prevent-sleep-while-downloading".into(), json!(true));
    m.insert("default-client-off".into(), json!([]));
    m.insert(
        "proxy".into(),
        json!({
            "http": {
                "enable": false,
                "server": "",
                "bypass": "",
                "scope": ["download", "update-app", "update-trackers"]
            },
            "p2p": {
                "enable": false,
                "server": "",
                "bypass": "",
                "udp": {
                    "server": "",
                    "bypass": ""
                }
            }
        }),
    );
    m.insert("rpc-host".into(), json!(DEFAULT_RPC_HOST));
    m.insert("purge-record-on-start".into(), json!(false));
    m.insert("refresh-in-background".into(), json!(false));
    m.insert("resume-all-when-app-launched".into(), json!(false));
    m.insert("run-mode".into(), json!(1));
    m.insert("show-progress-bar".into(), json!(true));
    m.insert("task-notification".into(), json!(true));
    m.insert("legal-accepted".into(), json!(false));
    #[cfg(not(target_os = "android"))]
    {
        m.insert("clipboard-watch".into(), json!(true));
        m.insert("clipboard-watch-notice-seen".into(), json!(false));
        m.insert(
            "clipboard-watch-extensions".into(),
            json!([
                "zip", "7z", "rar", "tar", "gz", "tgz", "bz2", "xz", "zst", "iso", "img", "dmg",
                "pkg", "exe", "msi", "apk", "apks", "xapk", "deb", "rpm", "appimage", "bin", "mp4",
                "mkv", "avi", "mov", "webm", "flv", "wmv", "m4v", "mp3", "flac", "wav", "m4a",
                "aac", "ogg", "opus", "pdf", "epub", "mobi", "azw3", "docx", "xlsx", "pptx", "odt",
                "jar", "torrent", "meta4", "metalink"
            ]),
        );
    }
    m.insert("theme".into(), json!("auto"));
    m.insert("ui-sidebar-style".into(), json!("modern"));
    m.insert("ui-task-toolbar".into(), json!("inline"));
    m.insert("ui-task-row-layout".into(), json!("modern"));
    m.insert("ui-task-pagination".into(), json!(false));
    m.insert("ui-task-page-size".into(), json!(20));
    m.insert("ui-settings-nav".into(), json!("sidebar"));
    m.insert("ui-chrome-borders".into(), json!(false));
    m.insert("color-scheme-light".into(), json!("default"));
    m.insert("color-scheme-dark".into(), json!("default"));
    m.insert(
        "tracker-source".into(),
        json!([
            "https://cdn.jsdelivr.net/gh/ngosang/trackerslist/trackers_best_ip.txt",
            "https://cdn.jsdelivr.net/gh/ngosang/trackerslist/trackers_best.txt"
        ]),
    );
    m.insert("tray-speedometer".into(), json!(is_macos));
    m.insert("m3u8-output-format".into(), json!("ts"));
    m
}
