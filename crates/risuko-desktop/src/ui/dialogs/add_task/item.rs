use std::path::{Path, PathBuf};

use gpui_kit::component::select::SelectState;
use gpui_kit::{App, Entity};
use risuko_core::parsers::batch_links::{
    detect_uri_protocol_opt, is_media_uri, split_task_links_with_renames,
};
use risuko_core::parsers::curl::ParsedCurlCommand;
use risuko_core::parsers::mirrors::{is_mirror_url, parse_mirror_list, MirrorList};
use serde_json::{Map, Value};
use tokio::task::AbortHandle;

use crate::ui::files::FilePicker;
use crate::ui::kit::Choice;

pub type Formats = Entity<SelectState<Vec<Choice<String>>>>;

// Looking something up stops with the item or the dialog that asked for it
pub struct Running {
    _task: AbortHandle,
}

impl Running {
    pub fn new(handle: AbortHandle) -> Self {
        Self { _task: handle }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self._task.abort();
    }
}

pub enum Lookup {
    Off,
    // Waits for its turn to be looked up
    Pending,
    Running { _stop: Running },
    Files(Entity<FilePicker>),
    Formats(Formats),
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Torrent,
    Nzb,
    Metalink,
}

impl FileKind {
    pub fn of(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?.to_ascii_lowercase();
        match extension.as_str() {
            "torrent" => Some(Self::Torrent),
            "nzb" => Some(Self::Nzb),
            "meta4" | "metalink" => Some(Self::Metalink),
            _ => None,
        }
    }
}

pub enum Source {
    // The options are what a pasted cURL command brought, for this link alone
    Link {
        uri: String,
        own: Map<String, Value>,
    },
    File {
        path: PathBuf,
        kind: FileKind,
    },
}

pub struct Item {
    pub id: u64,
    pub source: Source,
    // The name typed for this item
    pub name: String,
    // What a torrent or a page calls itself
    pub title: Option<String>,
    pub lookup: Lookup,
    pub mirrors: String,
    pub force_ytdlp: bool,
    pub error: Option<String>,
}

pub fn is_magnet(uri: &str) -> bool {
    uri.get(..7)
        .is_some_and(|start| start.eq_ignore_ascii_case("magnet:"))
}

fn curl_options(curl: &ParsedCurlCommand) -> Map<String, Value> {
    let mut own = Map::new();
    let headers = &curl.headers;
    let mut put = |key: &str, value: &Option<String>| {
        if let Some(value) = value {
            own.insert(key.to_string(), Value::from(value.as_str()));
        }
    };
    put("user-agent", &headers.user_agent);
    put("referer", &headers.referer);
    put("cookie", &headers.cookie);
    put("all-proxy", &curl.proxy);
    let lines = [
        ("Cookie", &headers.cookie),
        ("Authorization", &headers.authorization),
    ];
    let lines: Vec<Value> = lines
        .into_iter()
        .filter_map(|(name, value)| Some(format!("{name}: {}", value.as_ref()?).into()))
        .collect();
    if !lines.is_empty() {
        own.insert("header".to_string(), lines.into());
    }
    own
}

// The links of pasted or typed text, each with the name and options it came with
pub fn links_of(text: &str) -> Vec<(Source, String)> {
    let parsed = split_task_links_with_renames(text.trim()).into_iter();
    parsed
        .filter(|link| !link.uri.trim().is_empty())
        .map(|link| {
            let own = link.curl.as_ref().map(curl_options).unwrap_or_default();
            let uri = link.uri.trim().to_string();
            (Source::Link { uri, own }, link.out.unwrap_or_default())
        })
        .collect()
}

// What a line was recognised as, or nothing when no engine takes it
pub fn kind_of(source: &Source) -> Option<&'static str> {
    match source {
        Source::Link { own, .. } if !own.is_empty() => Some("cURL"),
        Source::Link { uri, .. } => detect_uri_protocol_opt(uri),
        Source::File { kind, .. } => Some(match kind {
            FileKind::Torrent => "Torrent",
            FileKind::Nzb => "NZB",
            FileKind::Metalink => "Metalink",
        }),
    }
}

impl Item {
    pub fn new(id: u64, source: Source, name: String) -> Self {
        let lookup = match &source {
            Source::Link { uri, .. } if is_magnet(uri) => Lookup::Pending,
            Source::File {
                kind: FileKind::Torrent,
                ..
            } => Lookup::Pending,
            Source::Link { .. } | Source::File { .. } => Lookup::Off,
        };
        Self {
            id,
            source,
            name,
            title: None,
            lookup,
            mirrors: String::new(),
            force_ytdlp: false,
            error: None,
        }
    }

    pub fn link(&self) -> Option<&str> {
        match &self.source {
            Source::Link { uri, .. } => Some(uri),
            Source::File { .. } => None,
        }
    }

    pub fn is_magnet(&self) -> bool {
        self.link().is_some_and(is_magnet)
    }

    pub fn is_torrent(&self) -> bool {
        let is_file = matches!(
            self.source,
            Source::File {
                kind: FileKind::Torrent,
                ..
            }
        );
        is_file || self.is_magnet()
    }

    // A link that yt-dlp reads as a page, or may be told to
    pub fn is_media(&self) -> bool {
        self.link().is_some_and(is_media_uri)
    }

    pub fn can_force_ytdlp(&self) -> bool {
        let is_web = |uri: &str| uri.starts_with("http://") || uri.starts_with("https://");
        self.link().is_some_and(is_web) && !self.is_media()
    }

    pub fn takes_mirrors(&self) -> bool {
        self.link().is_some_and(is_mirror_url) && !self.is_media() && !self.force_ytdlp
    }

    pub fn mirror_list(&self) -> MirrorList {
        let text = if self.takes_mirrors() {
            self.mirrors.as_str()
        } else {
            ""
        };
        parse_mirror_list(text)
    }

    pub fn label(&self) -> String {
        if !self.name.is_empty() {
            return self.name.clone();
        }
        if let Some(title) = &self.title {
            return title.clone();
        }
        match &self.source {
            Source::Link { uri, .. } => uri.clone(),
            Source::File { path, .. } => {
                let name = path.file_name().unwrap_or(path.as_os_str());
                name.to_string_lossy().into_owned()
            }
        }
    }

    pub fn format(&self, cx: &App) -> Option<String> {
        let Lookup::Formats(formats) = &self.lookup else {
            return None;
        };
        let chosen = formats.read(cx).selected_value().cloned();
        chosen.filter(|format| !format.is_empty())
    }
}
