mod add;
mod content;
mod control;
mod engine;
mod layout;
mod links;
mod magnet_cache;
mod metadata_file;
mod resolve;
mod selection;
mod stats;
#[cfg(test)]
mod test_torrents;
mod tuning;

pub(crate) use add::OnDisk;
pub use add::TorrentHandle;
pub use bt::PeerSnapshot;
pub(crate) use content::parse_torrent_file;
pub use content::{read_torrent, TorrentContent, TorrentFileInfo};
pub use engine::{BtHealthSnapshot, StoppedTorrents, TorrentEngine};
pub(crate) use layout::in_subfolder;
pub use layout::{adopt_legacy_disk_names, adopt_stripped_v2_layout, disk_component, disk_path};
pub use links::{decode_thunder_uri, inspect_magnet, is_magnet_uri, is_thunder_uri, MagnetInfo};
pub(crate) use magnet_cache::MAGNET_ROUTE_CHANGED;
pub(crate) use resolve::FoundMagnet;
pub(crate) use selection::{parse_select_file, selection_within};
pub(crate) use stats::announce_list;
pub use stats::TorrentStats;
#[cfg(test)]
pub(crate) use stats::FORCED_ERRORS;
pub(crate) use tuning::p2p_proxy_from_options;
pub use tuning::{task_limit, BtTuning, DHT_ROUTING_STATE_FILENAME};

use risuko_bt as bt;
