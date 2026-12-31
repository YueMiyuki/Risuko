mod search;
mod table;
mod value;

use serde::Serialize;

pub use search::search;
pub use table::SECTIONS;
pub use value::{join_speed, speed_limit, split_speed, Refused};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Tab {
    General,
    Appearance,
    Downloads,
    Network,
    P2p,
    Usenet,
    CloudSinks,
    Sync,
    Advanced,
}

impl Tab {
    pub const ALL: [Self; 9] = [
        Self::General,
        Self::Appearance,
        Self::Downloads,
        Self::Network,
        Self::P2p,
        Self::Usenet,
        Self::CloudSinks,
        Self::Sync,
        Self::Advanced,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::General => "preferences.basic",
            Self::Appearance => "preferences.appearance",
            Self::Downloads => "preferences.proxy-scope-download",
            Self::Network => "sync.category-network",
            Self::P2p => "P2P",
            Self::Usenet => "preferences.usenet",
            Self::CloudSinks => "preferences.cloudSinks",
            Self::Sync => "subnav.sync",
            Self::Advanced => "preferences.advanced",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Everywhere,
    Desktop,
    Mac,
    NotMac,
}

impl Place {
    pub const fn is_here(self) -> bool {
        let android = cfg!(target_os = "android");
        let mac = cfg!(target_os = "macos");
        match self {
            Self::Everywhere => true,
            Self::Desktop => !android,
            Self::Mac => mac,
            Self::NotMac => !android && !mac,
        }
    }
}

// Settings that need more than one plain control; each app draws the ones it supports
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Own {
    Updates,
    Theme,
    LayoutPreset,
    Font,
    DownloadFolder,
    CategoryFolders,
    RoutingRules,
    Script,
    Proxy,
    UserAgent,
    SavedCookies,
    SavedLogins,
    Trackers,
    SlskPassword,
    UsenetProfiles,
    UsenetLimits,
    Sinks,
    UploadRules,
    UploadJobs,
    Account,
    SyncCategories,
    RpcLink,
    Protocols,
    EngineOverrides,
    Reset,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Kind {
    Switch,
    // A switch stored as one of two texts
    Either {
        on: &'static str,
        off: &'static str,
    },
    Choice {
        options: &'static [(&'static str, &'static str)],
    },
    Language,
    Number {
        min: u64,
        max: u64,
        unit: &'static str,
    },
    Decimal {
        max: u32,
    },
    // Shown in KiB/s, stored in bytes per second
    LowestSpeed {
        max: u64,
    },
    Speed,
    Port {
        random: (u16, u16),
        problem: &'static str,
    },
    Ports {
        random: (u16, u16),
        problem: &'static str,
    },
    Text {
        placeholder: &'static str,
    },
    Url {
        placeholder: &'static str,
        problem: &'static str,
    },
    Secret {
        can_generate: bool,
    },
    Path {
        is_folder: bool,
        placeholder: &'static str,
    },
    // One entry per line, stored with commas
    Lines,
    // One entry per line, stored as a list
    Folders,
    // Entries with spaces between them, stored as a list
    Extensions,
    Own {
        own: Own,
    },
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Setting {
    pub key: &'static str,
    pub label: &'static str,
    #[serde(skip_serializing_if = "str::is_empty")]
    pub hint: &'static str,
    #[serde(flatten)]
    pub kind: Kind,
    // Every named setting must have this value, or the setting stays hidden
    #[serde(skip)]
    pub when: &'static [(&'static str, &'static str)],
    #[serde(skip)]
    pub place: Place,
    #[serde(skip)]
    fallback: &'static str,
    #[serde(skip)]
    words: &'static [&'static str],
}

impl Setting {
    pub fn is_here(&self) -> bool {
        self.place.is_here()
    }

    pub fn find(key: &str) -> Option<&'static Self> {
        let mut all = SECTIONS.iter().flat_map(|section| section.settings);
        all.find(|setting| setting.key == key)
    }

    pub fn is_shown(&self, all: &serde_json::Value) -> bool {
        self.when.iter().all(|(key, wanted)| {
            Self::find(key).is_some_and(|setting| setting.text(all) == *wanted)
        })
    }

    // How many settings of its own group this one waits for
    pub fn level(&self, group: &[&Self]) -> usize {
        let is_here = |key: &str| group.iter().any(|other| other.key == key);
        self.when.iter().filter(|(key, _)| is_here(key)).count()
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Section {
    pub tab: Tab,
    pub title: &'static str,
    pub settings: &'static [Setting],
}

#[derive(Debug, Serialize)]
pub struct SettingState {
    #[serde(flatten)]
    setting: &'static Setting,
    text: String,
    shown: bool,
    level: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsSection {
    tab: Tab,
    tab_label: &'static str,
    title: &'static str,
    settings: Vec<SettingState>,
}

pub fn sections(all: &serde_json::Value) -> Vec<SettingsSection> {
    let here = SECTIONS.iter().map(|section| {
        let settings = section.settings.iter().filter(|setting| setting.is_here());
        let settings: Vec<&'static Setting> = settings.collect();
        let state = |setting: &&'static Setting| SettingState {
            setting,
            text: setting.text(all),
            shown: setting.is_shown(all),
            level: setting.level(&settings),
        };
        SettingsSection {
            tab: section.tab,
            tab_label: section.tab.label(),
            title: section.title,
            settings: settings.iter().map(state).collect(),
        }
    });
    here.filter(|section| !section.settings.is_empty())
        .collect()
}
