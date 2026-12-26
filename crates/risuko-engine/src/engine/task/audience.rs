use std::borrow::Cow;

use super::{DownloadFile, FileUri, MirrorStat};
use crate::engine::util::{link_without_login, url_without_login};

const BAN_HELPER_FIELDS: [&str; 16] = [
    "gid",
    "status",
    "totalLength",
    "completedLength",
    "uploadLength",
    "downloadSpeed",
    "uploadSpeed",
    "connections",
    "numSeeders",
    "seeder",
    "infoHash",
    "pieceLength",
    "numPieces",
    "errorCode",
    "errorMessage",
    "bittorrent",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Audience {
    App,
    // Links are shown without the login they may carry
    RpcClient,
    // Of a torrent only the name, because its trackers can hold the user's passkey
    PeerBanHelper,
}

fn hide_login(link: &mut String) {
    if let Some(clean) = link_without_login(link) {
        *link = clean;
    }
}

impl Audience {
    pub(super) fn may_read(self, field: &str) -> bool {
        self != Self::PeerBanHelper || BAN_HELPER_FIELDS.contains(&field)
    }

    pub fn link(self, link: &str) -> Cow<'_, str> {
        let clean = (self != Self::App).then(|| link_without_login(link));
        clean.flatten().map_or(Cow::Borrowed(link), Cow::Owned)
    }

    pub fn links(self, mut links: Vec<FileUri>) -> Vec<FileUri> {
        if self != Self::App {
            links.iter_mut().for_each(|link| hide_login(&mut link.uri));
        }
        links
    }

    pub fn files(self, files: &[DownloadFile]) -> Cow<'_, [DownloadFile]> {
        let may_hold_login = |file: &DownloadFile| {
            file.path.contains('@') || file.uris.iter().any(|link| link.uri.contains('@'))
        };
        if self == Self::App || !files.iter().any(may_hold_login) {
            return Cow::Borrowed(files);
        }
        let mut files = files.to_vec();
        for file in &mut files {
            // A local file path only counts when it is a whole URL
            if let Some(clean) = url_without_login(&file.path) {
                file.path = clean;
            }
            file.uris = self.links(std::mem::take(&mut file.uris));
        }
        Cow::Owned(files)
    }

    pub(super) fn mirrors(self, mirrors: &[MirrorStat]) -> Cow<'_, [MirrorStat]> {
        if self == Self::App || !mirrors.iter().any(|mirror| mirror.uri.contains('@')) {
            return Cow::Borrowed(mirrors);
        }
        let mut mirrors = mirrors.to_vec();
        mirrors
            .iter_mut()
            .for_each(|mirror| hide_login(&mut mirror.uri));
        Cow::Owned(mirrors)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{DownloadTask, StatusKeys, StatusView, TaskKind};
    use super::*;

    fn shown_to(audience: Audience, task: &DownloadTask) -> String {
        let keys = &StatusKeys::new(&[]);
        let view = StatusView {
            task,
            keys,
            audience,
        };
        serde_json::to_string(&view).unwrap()
    }

    #[test]
    fn a_login_leaves_every_address_of_a_task_but_not_a_file_name() {
        let link = "https://alice:pw@files.example/a.bin".to_string();
        let mut task = DownloadTask {
            kind: TaskKind::M3u8,
            uris: vec![link.clone()],
            files: vec![DownloadFile::only(
                "/dl/me@home.bin".into(),
                1,
                std::slice::from_ref(&link),
            )],
            ..DownloadTask::default()
        };
        task.mirror_progress = vec![MirrorStat {
            uri: link,
            ..MirrorStat::default()
        }];
        let shown = shown_to(Audience::RpcClient, &task);
        assert!(
            !shown.contains("alice") && !shown.contains("pw@"),
            "{shown}"
        );
        assert!(shown.contains("/dl/me@home.bin"), "{shown}");
        assert!(shown_to(Audience::App, &task).contains("alice:pw@"));
    }

    #[test]
    fn a_ban_helper_reads_no_trackers_or_files() {
        let task = DownloadTask {
            kind: TaskKind::Torrent,
            bt_name: Some("Show".into()),
            bt_announce_list: vec![vec!["https://t.example/passkey/announce".into()]],
            files: vec![DownloadFile::default()],
            ..DownloadTask::default()
        };
        let shown = shown_to(Audience::PeerBanHelper, &task);
        assert!(shown.contains(r#""bittorrent":{"info":{"name":"Show"}}"#));
        assert!(!shown.contains("passkey") && !shown.contains("files"));
    }
}
