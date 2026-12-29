use serde_json::{Map, Value};

use super::{DownloadFile, DownloadTask, TaskKind, UsenetTaskData};
use crate::engine::part_file::without_part_suffix;
use crate::engine::util::now_ms;

impl DownloadTask {
    fn blank(
        gid: String,
        kind: TaskKind,
        dir: String,
        tag: Option<String>,
        options: Map<String, Value>,
    ) -> Self {
        Self {
            gid,
            kind,
            dir,
            tag,
            options,
            created_at: now_ms(),
            ..Default::default()
        }
    }

    fn named_by_options(mut self) -> Self {
        let out = self.options.get("out").and_then(Value::as_str);
        self.out = out.unwrap_or_default().to_string();
        self
    }

    fn listing(mut self, path: String) -> Self {
        if !self.uris.is_empty() {
            self.files = vec![DownloadFile::only(path, self.total_length, &self.uris)];
        }
        self
    }

    fn path_or_link(&self, name: &str) -> String {
        if name.is_empty() {
            self.uris.first().cloned().unwrap_or_default()
        } else {
            format!("{}/{name}", self.dir)
        }
    }

    pub(crate) fn final_path_or_link(&self) -> String {
        self.path_or_link(without_part_suffix(&self.out))
    }

    pub fn new_http(
        gid: String,
        uris: Vec<String>,
        dir: String,
        tag: Option<String>,
        options: Map<String, Value>,
    ) -> Self {
        Self::new_file_download(gid, TaskKind::Http, uris, dir, tag, options)
    }

    pub fn new_ftp(
        gid: String,
        uri: String,
        dir: String,
        tag: Option<String>,
        options: Map<String, Value>,
    ) -> Self {
        Self::new_file_download(gid, TaskKind::Ftp, vec![uri], dir, tag, options)
    }

    fn new_file_download(
        gid: String,
        kind: TaskKind,
        uris: Vec<String>,
        dir: String,
        tag: Option<String>,
        options: Map<String, Value>,
    ) -> Self {
        let mut task = Self::blank(gid, kind, dir, tag, options).named_by_options();
        task.uris = uris;
        let path = task.final_path_or_link();
        task.listing(path)
    }

    pub fn new_media(
        gid: String,
        uri: String,
        dir: String,
        tag: Option<String>,
        options: Map<String, Value>,
    ) -> Self {
        let mut task = Self::blank(gid, TaskKind::Media, dir, tag, options).named_by_options();
        task.uris = vec![uri];
        let path = task.path_or_link(&task.out);
        task.listing(path)
    }

    pub fn new_torrent(
        gid: String,
        dir: String,
        tag: Option<String>,
        options: Map<String, Value>,
    ) -> Self {
        Self::blank(gid, TaskKind::Torrent, dir, tag, options).named_by_options()
    }

    pub fn new_metalink(
        gid: String,
        dir: String,
        tag: Option<String>,
        options: Map<String, Value>,
        files: Vec<DownloadFile>,
    ) -> Self {
        Self {
            files,
            ..Self::blank(gid, TaskKind::Metalink, dir, tag, options)
        }
    }

    pub fn new_usenet(
        gid: String,
        dir: String,
        tag: Option<String>,
        title: Option<String>,
        options: Map<String, Value>,
        files: Vec<DownloadFile>,
    ) -> Self {
        Self {
            out: title.unwrap_or_default(),
            files,
            ..Self::blank(gid, TaskKind::Usenet, dir, tag, options)
        }
    }

    pub fn new_simple_protocol(
        gid: String,
        kind: TaskKind,
        uri: String,
        out_hint: String,
        size_hint: u64,
        dir: String,
        tag: Option<String>,
        options: Map<String, Value>,
    ) -> Self {
        let mut task = Self::blank(gid, kind, dir, tag, options);
        if out_hint.is_empty() {
            task = task.named_by_options();
        } else {
            task.out = out_hint;
        }
        let path = task.path_or_link(&task.out);
        task.uris = vec![uri];
        task.total_length = size_hint;
        task.listing(path)
    }

    pub fn with_usenet_data(mut self, usenet: UsenetTaskData) -> Self {
        self.usenet = Some(usenet);
        self
    }
}

pub fn generate_gid() -> String {
    use rand::RngExt;
    format!("{:016x}", rand::rng().random::<u64>())
}
