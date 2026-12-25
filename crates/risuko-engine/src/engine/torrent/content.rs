use super::bt;

pub struct TorrentFileInfo {
    pub index: usize,
    pub torrent_index: usize,
    pub path: String,
    pub length: u64,
}

pub struct TorrentContent {
    pub name: String,
    pub is_single_file: bool,
    pub files: Vec<TorrentFileInfo>,
}

impl TorrentContent {
    pub(super) fn of(info: &bt::ValidatedTorrentMetaV1Info) -> Self {
        Self {
            name: info.name.clone(),
            is_single_file: info.single_file_mode,
            files: file_details(info),
        }
    }
}

pub(crate) fn parse_torrent_file(data: &[u8]) -> Result<bt::TorrentMeta, String> {
    bt::parse_torrent(data).map_err(|e| format!("Failed to add torrent: parse torrent: {e}"))
}

pub fn read_torrent(data: &[u8]) -> Result<TorrentContent, String> {
    parse_torrent_file(data).map(|meta| TorrentContent::of(&meta.info))
}

pub(super) fn file_details(info: &bt::ValidatedTorrentMetaV1Info) -> Vec<TorrentFileInfo> {
    info.iter_file_details()
        .enumerate()
        .filter(|(_, d)| !d.padding)
        .enumerate()
        .map(|(index, (torrent_index, d))| TorrentFileInfo {
            index,
            torrent_index,
            path: d.filename.to_string(),
            length: d.len,
        })
        .collect()
}
