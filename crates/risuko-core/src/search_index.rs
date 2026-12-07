use serde::{Deserialize, Serialize};

use crate::i18n::I18n;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PreferenceTab {
    Basic,
    Appearance,
    Advanced,
    Usenet,
    CloudSinks,
    Sync,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreferenceSearchEntry {
    pub id: String,
    pub tab: PreferenceTab,
    pub section: String,
    pub label: String,
    pub keywords: Vec<String>,
    pub desktop_only: bool,
}

struct RawEntry {
    id: &'static str,
    tab: PreferenceTab,
    section: &'static str,
    label_key: &'static str,
    keywords: &'static [&'static str],
    desktop_only: bool,
}

const RAW_ENTRIES: &[RawEntry] = &[
    RawEntry {
        id: "locale",
        tab: PreferenceTab::Basic,
        section: "startup",
        label_key: "preferences.language",
        keywords: &["language", "locale", "i18n"],
        desktop_only: false,
    },
    RawEntry {
        id: "run-mode",
        tab: PreferenceTab::Basic,
        section: "startup",
        label_key: "preferences.run-mode",
        keywords: &["tray", "dock", "macos"],
        desktop_only: true,
    },
    RawEntry {
        id: "open-at-login",
        tab: PreferenceTab::Basic,
        section: "startup",
        label_key: "preferences.open-at-login",
        keywords: &["autostart", "boot", "startup"],
        desktop_only: true,
    },
    RawEntry {
        id: "resume-all-when-app-launched",
        tab: PreferenceTab::Basic,
        section: "startup",
        label_key: "preferences.auto-resume-all",
        keywords: &["resume", "launch"],
        desktop_only: false,
    },
    RawEntry {
        id: "purge-record-on-start",
        tab: PreferenceTab::Basic,
        section: "startup",
        label_key: "preferences.purge-record-on-start",
        keywords: &["purge", "clear", "history"],
        desktop_only: false,
    },
    RawEntry {
        id: "dir",
        tab: PreferenceTab::Basic,
        section: "directories",
        label_key: "preferences.default-dir",
        keywords: &["folder", "path", "save", "download"],
        desktop_only: false,
    },
    RawEntry {
        id: "file-category-dirs",
        tab: PreferenceTab::Basic,
        section: "directories",
        label_key: "preferences.file-category-dirs",
        keywords: &["category", "video", "music", "image"],
        desktop_only: false,
    },
    RawEntry {
        id: "task-routing-rules",
        tab: PreferenceTab::Basic,
        section: "directories",
        label_key: "preferences.task-routing-rules",
        keywords: &["routing", "rule", "domain", "glob"],
        desktop_only: false,
    },
    RawEntry {
        id: "max-overall-download-limit",
        tab: PreferenceTab::Basic,
        section: "transfer",
        label_key: "preferences.transfer-speed-download",
        keywords: &["speed", "limit", "bandwidth", "throttle"],
        desktop_only: false,
    },
    RawEntry {
        id: "max-overall-upload-limit",
        tab: PreferenceTab::Basic,
        section: "transfer",
        label_key: "preferences.transfer-speed-upload",
        keywords: &["upload", "speed", "limit"],
        desktop_only: false,
    },
    RawEntry {
        id: "keep-seeding",
        tab: PreferenceTab::Basic,
        section: "bt",
        label_key: "preferences.keep-seeding",
        keywords: &["torrent", "seed", "ratio", "bittorrent"],
        desktop_only: false,
    },
    RawEntry {
        id: "max-concurrent-downloads",
        tab: PreferenceTab::Basic,
        section: "task",
        label_key: "preferences.max-concurrent-downloads",
        keywords: &["concurrent", "parallel"],
        desktop_only: false,
    },
    RawEntry {
        id: "split",
        tab: PreferenceTab::Basic,
        section: "task",
        label_key: "preferences.connections-per-task",
        keywords: &["split", "threads", "connections"],
        desktop_only: false,
    },
    RawEntry {
        id: "auto-retry",
        tab: PreferenceTab::Basic,
        section: "task",
        label_key: "preferences.auto-retry",
        keywords: &["retry", "backoff", "failed"],
        desktop_only: false,
    },
    RawEntry {
        id: "auto-detect-low-speed-tasks",
        tab: PreferenceTab::Basic,
        section: "task",
        label_key: "preferences.auto-detect-low-speed-tasks",
        keywords: &["low-speed", "stalled", "slow"],
        desktop_only: false,
    },
    RawEntry {
        id: "clipboard-watch",
        tab: PreferenceTab::Basic,
        section: "task",
        label_key: "preferences.clipboard-watch",
        keywords: &["clipboard", "monitor", "paste"],
        desktop_only: true,
    },
    RawEntry {
        id: "prevent-sleep-while-downloading",
        tab: PreferenceTab::Basic,
        section: "task",
        label_key: "preferences.prevent-sleep-while-downloading",
        keywords: &["sleep", "caffeinate", "inhibit"],
        desktop_only: true,
    },
    RawEntry {
        id: "shutdown-when-complete",
        tab: PreferenceTab::Basic,
        section: "task",
        label_key: "preferences.shutdown-when-complete",
        keywords: &["shutdown", "poweroff"],
        desktop_only: true,
    },
    RawEntry {
        id: "task-notification",
        tab: PreferenceTab::Basic,
        section: "task",
        label_key: "preferences.task-completed-notify",
        keywords: &["notification", "toast"],
        desktop_only: false,
    },
    RawEntry {
        id: "theme",
        tab: PreferenceTab::Appearance,
        section: "theme",
        label_key: "preferences.appearance",
        keywords: &["dark", "light", "auto", "theme"],
        desktop_only: false,
    },
    RawEntry {
        id: "font-family",
        tab: PreferenceTab::Appearance,
        section: "typography",
        label_key: "preferences.font-family",
        keywords: &["font", "serif", "mono", "rounded"],
        desktop_only: true,
    },
    RawEntry {
        id: "font-size",
        tab: PreferenceTab::Appearance,
        section: "typography",
        label_key: "preferences.font-size",
        keywords: &["size", "text", "scale"],
        desktop_only: false,
    },
    RawEntry {
        id: "task-list-style",
        tab: PreferenceTab::Appearance,
        section: "list",
        label_key: "preferences.task-list-style",
        keywords: &["compact", "card", "layout"],
        desktop_only: false,
    },
    RawEntry {
        id: "tray-speedometer",
        tab: PreferenceTab::Appearance,
        section: "window",
        label_key: "preferences.tray-speedometer",
        keywords: &["tray", "menubar", "speedometer"],
        desktop_only: true,
    },
    RawEntry {
        id: "sidebar-collapsed",
        tab: PreferenceTab::Appearance,
        section: "window",
        label_key: "preferences.sidebar-collapsed",
        keywords: &["sidebar", "collapse", "compact", "icons"],
        desktop_only: true,
    },
    RawEntry {
        id: "completion-script-enabled",
        tab: PreferenceTab::Advanced,
        section: "script",
        label_key: "preferences.completion-script",
        keywords: &["script", "hook", "command"],
        desktop_only: true,
    },
    RawEntry {
        id: "proxy",
        tab: PreferenceTab::Advanced,
        section: "proxy",
        label_key: "preferences.proxy",
        keywords: &["http", "socks5", "p2p", "proxy", "bypass"],
        desktop_only: false,
    },
    RawEntry {
        id: "doh-enable",
        tab: PreferenceTab::Advanced,
        section: "doh",
        label_key: "preferences.doh-enable",
        keywords: &["dns", "doh", "cloudflare", "quad9"],
        desktop_only: false,
    },
    RawEntry {
        id: "bt-tracker",
        tab: PreferenceTab::Advanced,
        section: "trackers",
        label_key: "preferences.bt-tracker",
        keywords: &["tracker", "bittorrent", "sync"],
        desktop_only: false,
    },
    RawEntry {
        id: "ed2k-server",
        tab: PreferenceTab::Advanced,
        section: "ed2k",
        label_key: "preferences.ed2k-server",
        keywords: &["ed2k", "kad", "emule"],
        desktop_only: false,
    },
    RawEntry {
        id: "ftp-user",
        tab: PreferenceTab::Advanced,
        section: "ftp",
        label_key: "preferences.ftp-sftp-settings",
        keywords: &["ftp", "sftp", "ssh", "key"],
        desktop_only: false,
    },
    RawEntry {
        id: "rpc-listen-port",
        tab: PreferenceTab::Advanced,
        section: "rpc",
        label_key: "preferences.rpc-listen-port",
        keywords: &["rpc", "jsonrpc", "secret", "aria2", "pbh"],
        desktop_only: false,
    },
    RawEntry {
        id: "rpc-host",
        tab: PreferenceTab::Advanced,
        section: "rpc",
        label_key: "preferences.rpc-host",
        keywords: &["rpc", "localhost", "network", "listen", "lan"],
        desktop_only: true,
    },
    RawEntry {
        id: "rpc-allow-any-dir",
        tab: PreferenceTab::Advanced,
        section: "rpc",
        label_key: "preferences.rpc-allow-any-dir",
        keywords: &["rpc", "path", "security"],
        desktop_only: false,
    },
    RawEntry {
        id: "listen-port",
        tab: PreferenceTab::Advanced,
        section: "ports",
        label_key: "preferences.bt-port",
        keywords: &["port", "dht", "bt", "ed2k"],
        desktop_only: false,
    },
    RawEntry {
        id: "default-protocol-clients",
        tab: PreferenceTab::Advanced,
        section: "protocols",
        label_key: "preferences.protocols-default-client",
        keywords: &["magnet", "thunder", "ed2k", "protocol", "handler"],
        desktop_only: true,
    },
    RawEntry {
        id: "user-agent",
        tab: PreferenceTab::Advanced,
        section: "http",
        label_key: "preferences.user-agent",
        keywords: &["ua", "cookies", "netrc", "browser"],
        desktop_only: false,
    },
    RawEntry {
        id: "app-log-path",
        tab: PreferenceTab::Advanced,
        section: "developer",
        label_key: "preferences.app-log-path",
        keywords: &["log", "debug", "overrides", "reset"],
        desktop_only: false,
    },
    RawEntry {
        id: "usenet-profiles",
        tab: PreferenceTab::Usenet,
        section: "usenet",
        label_key: "preferences.usenet-profiles",
        keywords: &["usenet", "nntp", "nzb", "par2", "archive"],
        desktop_only: false,
    },
    RawEntry {
        id: "cloud-sinks",
        tab: PreferenceTab::CloudSinks,
        section: "sinks",
        label_key: "preferences.cloudSinks",
        keywords: &["webdav", "s3", "sftp", "ftp", "upload", "sink"],
        desktop_only: false,
    },
    RawEntry {
        id: "cloud-sync",
        tab: PreferenceTab::Sync,
        section: "sync",
        label_key: "sync.cloud-sync",
        keywords: &["cloud", "sync", "account", "login", "github"],
        desktop_only: false,
    },
];

pub fn search_preferences(
    query: &str,
    i18n: &I18n,
    is_desktop: bool,
) -> Vec<PreferenceSearchEntry> {
    let q = query.trim().to_ascii_lowercase();
    let mut results = Vec::new();
    for raw in RAW_ENTRIES {
        if raw.desktop_only && !is_desktop {
            continue;
        }
        let label = i18n.t(raw.label_key);
        let matches = q.is_empty()
            || raw.id.contains(&q)
            || raw.section.contains(&q)
            || label.to_ascii_lowercase().contains(&q)
            || raw.keywords.iter().any(|k| k.contains(&q));
        if matches {
            results.push(PreferenceSearchEntry {
                id: raw.id.to_string(),
                tab: raw.tab,
                section: raw.section.to_string(),
                label,
                keywords: raw.keywords.iter().map(|s| (*s).to_string()).collect(),
                desktop_only: raw.desktop_only,
            });
        }
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_desktop_only_settings_on_mobile() {
        let i18n = I18n::new("en-US");
        let desktop = search_preferences("clipboard", &i18n, true);
        let android = search_preferences("clipboard", &i18n, false);
        assert!(!desktop.is_empty());
        assert!(android.is_empty());
    }

    #[test]
    fn all_search_index_label_keys_exist() {
        let en = I18n::new("en-US");
        let zh = I18n::new("zh-CN");
        for entry in RAW_ENTRIES {
            assert!(
                en.raw(entry.label_key).is_some(),
                "missing en-US key {}",
                entry.label_key
            );
            assert!(
                zh.raw(entry.label_key).is_some(),
                "missing zh-CN key {}",
                entry.label_key
            );
        }
    }
}
