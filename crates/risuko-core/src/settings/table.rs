use super::Kind::{
    Choice, Decimal, Either, Extensions, Folders, Language, Lines, LowestSpeed, Number, Path, Port,
    Ports, Secret, Speed, Switch, Text, Url,
};
use super::Place::{Desktop, Everywhere, Mac, NotMac};
use super::{Kind, Own, Place, Section, Setting, Tab};

const SECONDS: &str = "preferences.unit-seconds";

const fn set(key: &'static str, label: &'static str, kind: Kind) -> Setting {
    Setting {
        key,
        label,
        hint: "",
        kind,
        when: &[],
        place: Everywhere,
        fallback: "",
        words: &[],
    }
}

const fn own(
    key: &'static str,
    own: Own,
    label: &'static str,
    words: &'static [&'static str],
) -> Setting {
    let mut setting = set(key, label, Kind::Own { own });
    setting.words = words;
    setting
}

const fn number(
    key: &'static str,
    label: &'static str,
    range: (u64, u64),
    unit: &'static str,
) -> Setting {
    let (min, max) = range;
    set(key, label, Number { min, max, unit })
}

impl Setting {
    const fn hint(mut self, hint: &'static str) -> Self {
        self.hint = hint;
        self
    }

    // What counts when the engine's defaults do not name the setting
    const fn or(mut self, fallback: &'static str) -> Self {
        self.fallback = fallback;
        self
    }

    const fn on(mut self, place: Place) -> Self {
        self.place = place;
        self
    }

    const fn when(mut self, when: &'static [(&'static str, &'static str)]) -> Self {
        self.when = when;
        self
    }
}

pub const SECTIONS: &[Section] = &[
    Section {
        tab: Tab::General,
        title: "",
        settings: &[
            set("locale", "preferences.language", Language),
            set(
                "run-mode",
                "preferences.run-mode",
                Choice {
                    options: &[
                        ("1", "preferences.run-mode-standard"),
                        ("2", "preferences.run-mode-tray"),
                    ],
                },
            )
            .on(Mac),
        ],
    },
    Section {
        tab: Tab::General,
        title: "preferences.startup",
        settings: &[
            set("open-at-login", "preferences.open-at-login", Switch).on(Desktop),
            set(
                "resume-all-when-app-launched",
                "preferences.auto-resume-all",
                Switch,
            ),
            set(
                "purge-record-on-start",
                "preferences.purge-record-on-start",
                Switch,
            ),
        ],
    },
    Section {
        tab: Tab::General,
        title: "preferences.task-manage",
        settings: &[
            set(
                "new-task-show-downloading",
                "preferences.new-task-show-downloading",
                Switch,
            )
            .on(Desktop),
            set(
                "task-notification",
                "preferences.task-completed-notify",
                Switch,
            ),
            set(
                "no-confirm-before-delete-task",
                "preferences.no-confirm-before-delete-task",
                Switch,
            ),
            set("clipboard-watch", "preferences.clipboard-watch", Switch).on(Desktop),
            set(
                "clipboard-watch-extensions",
                "preferences.clipboard-watch-ext",
                Extensions,
            )
            .hint("preferences.clipboard-watch-ext-tips")
            .when(&[("clipboard-watch", "true")])
            .on(Desktop),
            set(
                "prevent-sleep-while-downloading",
                "preferences.prevent-sleep-while-downloading",
                Switch,
            ),
            set(
                "shutdown-when-complete",
                "preferences.shutdown-when-complete",
                Switch,
            )
            .hint("preferences.shutdown-when-complete-tips")
            .on(Desktop),
        ],
    },
    Section {
        tab: Tab::General,
        title: "preferences.auto-update",
        settings: &[own(
            "auto-check-update",
            Own::Updates,
            "preferences.auto-check-update",
            &["preferences.last-check-update-time"],
        )
        .on(Desktop)],
    },
    Section {
        tab: Tab::Appearance,
        title: "preferences.appearance-theme",
        settings: &[own(
            "theme",
            Own::Theme,
            "preferences.appearance-theme",
            &[
                "preferences.theme-auto",
                "preferences.theme-light",
                "preferences.theme-dark",
                "preferences.color-scheme",
                "preferences.color-scheme-custom",
                "preferences.color-scheme-accent",
                "catppuccin mocha macchiato frappe latte",
                "tokyo night day storm nord gruvbox rose pine dawn oled",
            ],
        )],
    },
    Section {
        tab: Tab::Appearance,
        title: "preferences.appearance-typography",
        settings: &[
            own(
                "font-family",
                Own::Font,
                "preferences.font-family",
                &[
                    "preferences.font-family-system",
                    "preferences.font-family-rounded",
                    "preferences.font-family-serif",
                    "preferences.font-family-mono",
                ],
            )
            .on(Desktop),
            set(
                "font-size",
                "preferences.font-size",
                Choice {
                    options: &[
                        ("small", "preferences.font-size-small"),
                        ("default", "preferences.font-size-default"),
                        ("large", "preferences.font-size-large"),
                        ("extra-large", "preferences.font-size-extra-large"),
                    ],
                },
            ),
        ],
    },
    Section {
        tab: Tab::Appearance,
        title: "preferences.appearance-layout",
        settings: &[
            own(
                "ui-layout-preset",
                Own::LayoutPreset,
                "preferences.layout-preset",
                &[
                    "preferences.layout-preset-default",
                    "preferences.layout-preset-classic",
                    "preferences.layout-preset-custom",
                ],
            )
            .on(Desktop),
            set(
                "ui-sidebar-style",
                "preferences.ui-sidebar-style",
                Choice {
                    options: &[
                        ("modern", "preferences.ui-style-modern"),
                        ("classic", "preferences.ui-style-classic"),
                    ],
                },
            )
            .or("modern")
            .on(Desktop),
            set(
                "ui-task-toolbar",
                "preferences.ui-task-toolbar",
                Choice {
                    options: &[
                        ("inline", "preferences.ui-task-toolbar-inline"),
                        ("classic", "preferences.ui-task-toolbar-classic"),
                    ],
                },
            )
            .or("inline")
            .on(Desktop),
            set(
                "ui-task-row-layout",
                "preferences.ui-task-row-layout",
                Choice {
                    options: &[
                        ("modern", "preferences.ui-style-modern"),
                        ("classic", "preferences.ui-style-classic"),
                    ],
                },
            )
            .or("modern")
            .on(Desktop),
            set(
                "task-list-style",
                "preferences.task-list-style",
                Choice {
                    options: &[
                        ("card", "preferences.task-list-style-card"),
                        ("compact", "preferences.task-list-style-compact"),
                    ],
                },
            )
            .or("card")
            .on(Desktop),
            set(
                "ui-task-pagination",
                "preferences.ui-task-pagination",
                Switch,
            )
            .on(Desktop),
            set(
                "ui-task-page-size",
                "preferences.ui-task-page-size",
                Choice {
                    options: &[
                        ("10", "10"),
                        ("20", "20"),
                        ("30", "30"),
                        ("40", "40"),
                        ("50", "50"),
                    ],
                },
            )
            .or("20")
            .when(&[("ui-task-pagination", "true")])
            .on(Desktop),
            set(
                "ui-settings-nav",
                "preferences.ui-settings-nav",
                Choice {
                    options: &[
                        ("sidebar", "preferences.ui-settings-nav-sidebar"),
                        ("tabs", "preferences.ui-settings-nav-tabs"),
                    ],
                },
            )
            .or("sidebar")
            .on(Desktop),
            set("ui-chrome-borders", "preferences.ui-chrome-borders", Switch).on(Desktop),
        ],
    },
    Section {
        tab: Tab::Appearance,
        title: "preferences.appearance-window",
        settings: &[
            set("sidebar-collapsed", "preferences.sidebar-collapsed", Switch).on(Desktop),
            set(
                "refresh-in-background",
                "preferences.refresh-in-background",
                Switch,
            )
            .hint("preferences.refresh-in-background-description")
            .on(Desktop),
            set("hide-app-menu", "preferences.hide-app-menu", Switch).on(NotMac),
            set("tray-speedometer", "preferences.tray-speedometer", Switch).on(Mac),
        ],
    },
    Section {
        tab: Tab::Downloads,
        title: "sync.category-directories",
        settings: &[
            own(
                "dir",
                Own::DownloadFolder,
                "preferences.default-dir",
                &[
                    "preferences.history-directories",
                    "preferences.favorite-directory",
                ],
            ),
            own(
                "file-category-dirs",
                Own::CategoryFolders,
                "preferences.file-category-dirs",
                &[
                    "preferences.file-category-music",
                    "preferences.file-category-video",
                    "preferences.file-category-image",
                    "preferences.file-category-document",
                    "preferences.file-category-compressed",
                    "preferences.file-category-program",
                ],
            )
            .hint("preferences.file-category-dirs-tips"),
            own(
                "task-routing-rules",
                Own::RoutingRules,
                "preferences.task-routing-rules",
                &["preferences.task-routing-rule-add"],
            )
            .hint("preferences.task-routing-rules-tips"),
        ],
    },
    Section {
        tab: Tab::Downloads,
        title: "preferences.task-manage",
        settings: &[
            number(
                "max-concurrent-downloads",
                "preferences.max-concurrent-downloads",
                (1, 100),
                "",
            ),
            number("split", "preferences.connections-per-task", (1, 128), ""),
            set("auto-retry", "preferences.auto-retry", Switch),
            number(
                "auto-retry-interval",
                "preferences.auto-retry-interval",
                (1, 300),
                SECONDS,
            )
            .when(&[("auto-retry", "true")]),
            set(
                "auto-retry-strategy",
                "preferences.auto-retry-strategy",
                Choice {
                    options: &[
                        ("static", "preferences.auto-retry-strategy-static"),
                        ("exponential", "preferences.auto-retry-strategy-exponential"),
                    ],
                },
            )
            .when(&[("auto-retry", "true")]),
            number(
                "auto-retry-max-attempts",
                "preferences.auto-retry-max-attempts",
                (0, 1000),
                "",
            )
            .when(&[("auto-retry", "true")]),
            number(
                "max-worker-retries",
                "preferences.worker-max-retries",
                (1, 20),
                "",
            )
            .or("5"),
            set(
                "auto-detect-low-speed-tasks",
                "preferences.auto-detect-low-speed-tasks",
                Switch,
            )
            .hint("preferences.auto-detect-low-speed-tasks-tips"),
            number(
                "low-speed-threshold",
                "preferences.low-speed-threshold",
                (1, 10240),
                "preferences.low-speed-threshold-unit",
            )
            .when(&[("auto-detect-low-speed-tasks", "true")]),
        ],
    },
    Section {
        tab: Tab::Downloads,
        title: "preferences.transfer-settings",
        settings: &[
            set(
                "engine-mode",
                "preferences.speed-limit-enabled",
                Either {
                    on: "LIMIT",
                    off: "MAX",
                },
            ),
            set(
                "max-overall-download-limit",
                "preferences.transfer-speed-download",
                Speed,
            )
            .when(&[("engine-mode", "true")]),
            set(
                "max-overall-upload-limit",
                "preferences.transfer-speed-upload",
                Speed,
            )
            .when(&[("engine-mode", "true")]),
        ],
    },
    Section {
        tab: Tab::Downloads,
        title: "preferences.storage",
        settings: &[
            set(
                "auto-file-renaming",
                "preferences.auto-file-renaming",
                Switch,
            )
            .hint("preferences.auto-file-renaming-tips"),
            set(
                "use-remote-file-time",
                "preferences.use-remote-file-time",
                Switch,
            ),
            set(
                "file-allocation",
                "preferences.file-allocation",
                Choice {
                    options: &[
                        ("falloc", "preferences.file-allocation-falloc"),
                        ("trunc", "preferences.file-allocation-trunc"),
                        ("none", "preferences.file-allocation-none"),
                    ],
                },
            ),
        ],
    },
    Section {
        tab: Tab::Downloads,
        title: "preferences.media-settings",
        settings: &[
            set(
                "media-format",
                "preferences.media-format",
                Text {
                    placeholder: "bestvideo+bestaudio/best",
                },
            )
            .hint("preferences.media-format-tips"),
            set(
                "m3u8-output-format",
                "preferences.m3u8-output-format",
                Choice {
                    options: &[("ts", ".ts"), ("mp4", ".mp4")],
                },
            ),
        ],
    },
    Section {
        tab: Tab::Downloads,
        title: "preferences.completion-script",
        settings: &[own(
            "completion-script-enabled",
            Own::Script,
            "preferences.completion-script-enabled",
            &[
                "preferences.completion-script-command",
                "preferences.completion-script-args",
                "preferences.completion-script-timeout",
            ],
        )
        .on(Desktop)],
    },
    Section {
        tab: Tab::Network,
        title: "preferences.proxy",
        settings: &[own(
            "proxy",
            Own::Proxy,
            "preferences.proxy",
            &[
                "preferences.proxy-http-profile",
                "preferences.proxy-p2p-profile",
                "preferences.proxy-p2p-tcp-bypass",
                "preferences.proxy-p2p-udp-server",
                "preferences.proxy-scope-label",
                "socks5",
            ],
        )],
    },
    Section {
        tab: Tab::Network,
        title: "preferences.doh",
        settings: &[
            set("doh-enable", "preferences.doh-enable", Switch).hint("preferences.doh-tips"),
            set(
                "doh-provider",
                "preferences.doh-provider",
                Choice {
                    options: &[
                        ("cloudflare", "preferences.doh-provider-cloudflare"),
                        ("google", "preferences.doh-provider-google"),
                        ("quad9", "preferences.doh-provider-quad9"),
                        ("custom", "preferences.doh-provider-custom"),
                    ],
                },
            )
            .when(&[("doh-enable", "true")]),
            set(
                "doh-url",
                "preferences.doh-url",
                Url {
                    placeholder: "preferences.doh-url-placeholder",
                    problem: "preferences.doh-url-invalid",
                },
            )
            .when(&[("doh-enable", "true"), ("doh-provider", "custom")]),
            set(
                "doh-bootstrap",
                "preferences.doh-bootstrap",
                Text {
                    placeholder: "preferences.doh-bootstrap-placeholder",
                },
            )
            .when(&[("doh-enable", "true")]),
            set("doh-fallback", "preferences.doh-fallback", Switch)
                .hint("preferences.doh-fallback-tips")
                .when(&[("doh-enable", "true")]),
        ],
    },
    Section {
        tab: Tab::Network,
        title: "preferences.http-reliability",
        settings: &[
            number(
                "connect-timeout",
                "preferences.connect-timeout",
                (1, 600),
                SECONDS,
            )
            .or("60"),
            set(
                "lowest-speed-limit",
                "preferences.lowest-speed-limit",
                LowestSpeed { max: 1_048_576 },
            )
            .hint("preferences.lowest-speed-limit-help"),
            number(
                "lowest-speed-limit-timeout",
                "preferences.lowest-speed-limit-timeout",
                (1, 3600),
                SECONDS,
            )
            .or("30"),
            set(
                "uri-selector",
                "preferences.uri-selector",
                Choice {
                    options: &[
                        ("feedback", "preferences.uri-selector-feedback"),
                        ("inorder", "preferences.uri-selector-inorder"),
                        ("adaptive", "preferences.uri-selector-adaptive"),
                    ],
                },
            )
            .or("feedback"),
            set(
                "send-auth-to-all-mirrors",
                "preferences.send-auth-to-all-mirrors",
                Switch,
            )
            .hint("preferences.send-auth-to-all-mirrors-tips"),
        ],
    },
    Section {
        tab: Tab::Network,
        title: "preferences.cookies",
        settings: &[
            own(
                "user-agent",
                Own::UserAgent,
                "preferences.user-agent",
                &["preferences.mock-user-agent"],
            ),
            set(
                "load-cookies",
                "preferences.cookies",
                Path {
                    is_folder: false,
                    placeholder: "preferences.load-cookies-placeholder",
                },
            )
            .hint("preferences.cookies-tips"),
            own(
                "saved-cookies",
                Own::SavedCookies,
                "preferences.saved-cookies",
                &["preferences.saved-cookies-browser"],
            )
            .on(Desktop),
        ],
    },
    Section {
        tab: Tab::Network,
        title: "preferences.saved-credentials",
        settings: &[
            set(
                "ftp-user",
                "preferences.ftp-username",
                Text { placeholder: "" },
            ),
            set(
                "ftp-passwd",
                "preferences.ftp-password",
                Secret {
                    can_generate: false,
                },
            ),
            set(
                "sftp-private-key",
                "preferences.sftp-private-key",
                Path {
                    is_folder: false,
                    placeholder: "",
                },
            ),
            set(
                "sftp-private-key-passphrase",
                "preferences.sftp-key-passphrase",
                Secret {
                    can_generate: false,
                },
            ),
            set("no-netrc", "preferences.no-netrc", Switch),
            set(
                "netrc-path",
                "preferences.netrc",
                Path {
                    is_folder: false,
                    placeholder: "preferences.netrc-path-placeholder",
                },
            )
            .hint("preferences.netrc-tips")
            .when(&[("no-netrc", "false")]),
            own(
                "saved-logins",
                Own::SavedLogins,
                "preferences.saved-credentials",
                &[],
            )
            .on(Desktop),
        ],
    },
    Section {
        tab: Tab::P2p,
        title: "preferences.bt-settings",
        settings: &[
            set("enable-seeding", "preferences.enable-seeding", Switch),
            set("keep-seeding", "preferences.keep-seeding", Switch)
                .when(&[("enable-seeding", "true")]),
            set("seed-ratio", "preferences.seed-ratio", Decimal { max: 100 })
                .when(&[("enable-seeding", "true"), ("keep-seeding", "false")]),
            number(
                "seed-time",
                "preferences.seed-time",
                (0, 525_600),
                "preferences.seed-time-unit",
            )
            .hint("preferences.seeding-limits-hint")
            .when(&[("enable-seeding", "true"), ("keep-seeding", "false")]),
            set(
                "bt-upload-rate-limit",
                "preferences.bt-upload-rate-limit",
                Speed,
            )
            .when(&[("engine-mode", "true")]),
            set("bt-save-metadata", "preferences.bt-save-metadata", Switch),
            set(
                "bt-create-subfolder",
                "preferences.bt-create-subfolder",
                Switch,
            ),
            set(
                "bt-encryption-policy",
                "preferences.bt-encryption-policy",
                Choice {
                    options: &[
                        ("prefer", "preferences.bt-encryption-prefer"),
                        ("require", "preferences.bt-encryption-require"),
                        ("plaintext", "preferences.bt-encryption-plaintext"),
                    ],
                },
            ),
        ],
    },
    Section {
        tab: Tab::P2p,
        title: "preferences.bt-tracker",
        settings: &[own(
            "bt-tracker",
            Own::Trackers,
            "preferences.bt-tracker",
            &["preferences.auto-sync-tracker", "ngosang XIU2"],
        )],
    },
    Section {
        tab: Tab::P2p,
        title: "preferences.port",
        settings: &[
            set(
                "listen-port",
                "preferences.bt-port",
                Ports {
                    random: (20000, 24999),
                    problem: "preferences.listen-port-invalid",
                },
            ),
            set(
                "dht-listen-port",
                "preferences.dht-port",
                Ports {
                    random: (25000, 29999),
                    problem: "preferences.dht-listen-port-invalid",
                },
            ),
            set("bt-listen-v6", "preferences.bt-listen-v6", Switch),
            set("bt-enable-lsd", "preferences.bt-enable-lsd", Switch)
                .hint("preferences.bt-enable-lsd-tips"),
            set("bt-enable-upnp", "preferences.bt-enable-upnp", Switch)
                .hint("preferences.bt-enable-upnp-tips"),
            number(
                "bt-upnp-lease",
                "preferences.bt-upnp-lease",
                (60, 86400),
                "",
            )
            .when(&[("bt-enable-upnp", "true")]),
        ],
    },
    Section {
        tab: Tab::P2p,
        title: "task.detail-tab-peers",
        settings: &[
            number(
                "bt-max-connections",
                "preferences.bt-max-connections",
                (20, 5000),
                "",
            )
            .hint("preferences.bt-max-connections-tips"),
            number(
                "bt-max-peers-per-torrent",
                "preferences.bt-max-peers-per-torrent",
                (10, 500),
                "",
            ),
            number(
                "bt-max-outstanding-per-peer",
                "preferences.bt-max-outstanding-per-peer",
                (0, 500),
                "",
            )
            .hint("preferences.bt-max-outstanding-per-peer-tips"),
            set(
                "bt-ban-corrupt-peers",
                "preferences.bt-ban-corrupt-peers",
                Switch,
            )
            .hint("preferences.bt-ban-corrupt-peers-tips"),
            number(
                "bt-ban-corrupt-strikes",
                "preferences.bt-ban-corrupt-strikes",
                (1, 100),
                "",
            )
            .when(&[("bt-ban-corrupt-peers", "true")]),
        ],
    },
    Section {
        tab: Tab::P2p,
        title: "eD2K",
        settings: &[
            set(
                "ed2k-enable-upload",
                "preferences.ed2k-enable-upload",
                Switch,
            )
            .hint("preferences.ed2k-enable-upload-tips"),
            set(
                "ed2k-port",
                "preferences.ed2k-port",
                Port {
                    random: (30000, 34999),
                    problem: "preferences.ed2k-port-invalid",
                },
            )
            .or("4662"),
            set("ed2k-enable-kad", "preferences.ed2k-enable-kad", Switch),
            set(
                "ed2k-kad-port",
                "preferences.ed2k-kad-port",
                Port {
                    random: (35000, 39999),
                    problem: "preferences.ed2k-kad-port-invalid",
                },
            )
            .when(&[("ed2k-enable-kad", "true")]),
            set("ed2k-server", "preferences.ed2k-server", Lines)
                .hint("preferences.ed2k-server-input-tips"),
        ],
    },
    Section {
        tab: Tab::P2p,
        title: "preferences.slsk",
        settings: &[
            set("slsk-enable", "preferences.slsk-enable", Switch)
                .hint("preferences.slsk-enable-tips"),
            set(
                "slsk-username",
                "preferences.slsk-username",
                Text { placeholder: "" },
            )
            .when(&[("slsk-enable", "true")]),
            own(
                "slsk-password",
                Own::SlskPassword,
                "preferences.slsk-password",
                &[],
            )
            .hint("preferences.slsk-password-tips")
            .when(&[("slsk-enable", "true")]),
            set(
                "slsk-server",
                "preferences.slsk-server",
                Text {
                    placeholder: "server.slsknet.org:2242",
                },
            )
            .hint("preferences.slsk-server-tips")
            .when(&[("slsk-enable", "true")]),
            set(
                "slsk-listen-port",
                "preferences.slsk-listen-port",
                Port {
                    random: (40000, 44999),
                    problem: "preferences.slsk-listen-port-invalid",
                },
            )
            .hint("preferences.slsk-listen-port-tips")
            .when(&[("slsk-enable", "true")]),
            set(
                "slsk-download-dir",
                "preferences.slsk-download-dir",
                Path {
                    is_folder: true,
                    placeholder: "preferences.slsk-download-dir-input-tips",
                },
            )
            .when(&[("slsk-enable", "true")]),
            set(
                "slsk-file-in-parent-folder",
                "preferences.slsk-file-in-parent-folder",
                Switch,
            )
            .hint("preferences.slsk-file-in-parent-folder-tips")
            .when(&[("slsk-enable", "true")]),
            set("slsk-share-enable", "preferences.slsk-share-enable", Switch)
                .hint("preferences.slsk-share-enable-tips")
                .when(&[("slsk-enable", "true")]),
            set("slsk-share-dirs", "preferences.slsk-share-dirs", Folders)
                .hint("preferences.slsk-share-dirs-tips")
                .when(&[("slsk-enable", "true"), ("slsk-share-enable", "true")]),
            number(
                "slsk-upload-slots",
                "preferences.slsk-upload-slots",
                (1, 64),
                "",
            )
            .when(&[("slsk-enable", "true"), ("slsk-share-enable", "true")]),
            number(
                "slsk-max-queued-per-user",
                "preferences.slsk-max-queued-per-user",
                (1, 1000),
                "",
            )
            .when(&[("slsk-enable", "true"), ("slsk-share-enable", "true")]),
        ],
    },
    Section {
        tab: Tab::Usenet,
        title: "preferences.usenet-profiles",
        settings: &[own(
            "usenet-profiles",
            Own::UsenetProfiles,
            "preferences.usenet-profiles",
            &["preferences.usenet-add-profile", "nntp nzb"],
        )],
    },
    Section {
        tab: Tab::Usenet,
        title: "preferences.usenet-cleanup",
        settings: &[
            set(
                "usenet-cleanup-mode",
                "preferences.usenet-cleanup-action",
                Choice {
                    options: &[
                        ("keep-all", "preferences.usenet-cleanup-keep"),
                        ("delete-par2", "preferences.usenet-cleanup-par2"),
                    ],
                },
            )
            .hint("preferences.usenet-cleanup-tips")
            .or("keep-all"),
            number(
                "nzb-body-timeout",
                "preferences.nzb-body-timeout",
                (1, 3600),
                SECONDS,
            )
            .or("30"),
        ],
    },
    Section {
        tab: Tab::Usenet,
        title: "preferences.usenet-archive-safety",
        settings: &[own(
            "usenet-archive-limits",
            Own::UsenetLimits,
            "preferences.usenet-archive-safety",
            &[
                "preferences.usenet-max-entries",
                "preferences.usenet-max-expanded",
                "preferences.usenet-max-entry",
                "preferences.usenet-max-ratio",
                "preferences.usenet-free-space-reserve",
                "preferences.usenet-max-active-time",
            ],
        )],
    },
    Section {
        tab: Tab::CloudSinks,
        title: "cloudSinks.sinks",
        settings: &[own(
            "cloud-sinks",
            Own::Sinks,
            "cloudSinks.sinks",
            &["webdav s3 sftp ftp bucket"],
        )],
    },
    Section {
        tab: Tab::CloudSinks,
        title: "cloudSinks.rules",
        settings: &[own(
            "upload-rules",
            Own::UploadRules,
            "cloudSinks.rules",
            &["cloudSinks.ruleCategories", "cloudSinks.ruleExtensions"],
        )],
    },
    Section {
        tab: Tab::CloudSinks,
        title: "cloudSinks.recentJobs",
        settings: &[own(
            "upload-jobs",
            Own::UploadJobs,
            "cloudSinks.recentJobs",
            &[],
        )],
    },
    Section {
        tab: Tab::Sync,
        title: "sync.cloud-sync",
        settings: &[own(
            "cloud-sync",
            Own::Account,
            "sync.cloud-sync",
            &["sync.cloud-sync-server-url", "sync.cloud-sync-auto"],
        )],
    },
    Section {
        tab: Tab::Sync,
        title: "sync.cloud-sync-categories",
        settings: &[own(
            "cloud-sync-categories",
            Own::SyncCategories,
            "sync.cloud-sync-categories",
            &[],
        )],
    },
    Section {
        tab: Tab::Advanced,
        title: "preferences.rpc",
        settings: &[
            set(
                "rpc-host",
                "preferences.rpc-host",
                Choice {
                    options: &[
                        ("127.0.0.1", "preferences.rpc-host-local"),
                        ("0.0.0.0", "preferences.rpc-host-all"),
                    ],
                },
            ),
            set(
                "rpc-listen-port",
                "preferences.rpc-listen-port",
                Port {
                    random: (16800, 20000),
                    problem: "preferences.usenet-validation-port",
                },
            ),
            set(
                "rpc-secret",
                "preferences.rpc-secret",
                Secret { can_generate: true },
            ),
            own(
                "rpc-link",
                Own::RpcLink,
                "preferences.rpc-address",
                &["json-rpc aria2"],
            ),
            set(
                "rpc-allow-origin-all",
                "preferences.rpc-allow-origin-all",
                Switch,
            )
            .hint("preferences.rpc-allow-origin-all-tips"),
            set("rpc-allow-any-dir", "preferences.rpc-allow-any-dir", Switch)
                .hint("preferences.rpc-allow-any-dir-tips"),
        ],
    },
    Section {
        tab: Tab::Advanced,
        title: "preferences.pbh",
        settings: &[
            set("pbh-enable", "preferences.pbh-enable", Switch).hint("preferences.pbh-enable-tips"),
            set(
                "pbh-listen-port",
                "preferences.pbh-listen-port",
                Port {
                    random: (16801, 20000),
                    problem: "preferences.usenet-validation-port",
                },
            )
            .hint("preferences.pbh-endpoint-hint")
            .when(&[("pbh-enable", "true")]),
            set(
                "pbh-rpc-secret",
                "preferences.pbh-rpc-secret",
                Secret { can_generate: true },
            )
            .when(&[("pbh-enable", "true")]),
        ],
    },
    Section {
        tab: Tab::Advanced,
        title: "preferences.download-protocol",
        settings: &[own(
            "protocols",
            Own::Protocols,
            "preferences.protocols-default-client",
            &["magnet thunder ed2k adc gnutella g2"],
        )
        .on(Desktop)],
    },
    Section {
        tab: Tab::Advanced,
        title: "preferences.developer",
        settings: &[
            set(
                "log-level",
                "app.mobile.log-level",
                Choice {
                    options: &[
                        ("error", "health.log-levels.error"),
                        ("warn", "health.log-levels.warn"),
                        ("info", "health.log-levels.info"),
                        ("debug", "health.log-levels.debug"),
                    ],
                },
            )
            .hint("preferences.after-next-start"),
            set(
                "log-dir-override",
                "preferences.app-log-path",
                Path {
                    is_folder: true,
                    placeholder: "",
                },
            )
            .hint("preferences.after-next-start")
            .on(Desktop),
            own(
                "engine-overrides",
                Own::EngineOverrides,
                "preferences.engine-overrides",
                &["json"],
            )
            .hint("preferences.engine-overrides-tips"),
            own(
                "reset",
                Own::Reset,
                "preferences.factory-reset",
                &["preferences.session-reset"],
            ),
        ],
    },
];
