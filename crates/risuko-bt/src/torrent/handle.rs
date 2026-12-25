use super::*;
use crate::{conn_budget, create, dht, peer};

pub struct TorrentInit {
    pub meta: Arc<TorrentMeta>,
    pub lengths: Lengths,
    pub root_dir: PathBuf,
    pub only_files: Option<Vec<usize>>,
    pub known_files: KnownFiles,
    pub allow_existing_files: bool,
    pub initial_owned_files: Vec<usize>,
    pub keep_files: bool,
    pub max_outstanding_per_peer: Option<usize>,
    pub max_peers: Option<usize>,
    pub hash_fail_ban_strikes: Option<u8>,
    pub encryption: peer::EncryptionPolicy,
    pub advertise_v2: bool,
    pub verifier: PieceVerifier,
    pub create_subfolder: bool,
    pub utp: Option<Arc<UtpSocket>>,
    pub limits: TorrentLimits,
    pub dht: Option<Arc<dht::Dht>>,
    pub p2p_proxy: Option<risuko_http::ProxyConnector>,
    pub p2p_proxy_is_task_override: bool,
    pub tracker_source_addr: Option<SocketAddr>,
    pub blocklist: Arc<RwLock<BlockList>>,
    pub conn_budget: Arc<conn_budget::ConnBudget>,
    pub finished_signal: Option<Arc<tokio::sync::Notify>>,
    pub previous_removal: Option<watch::Receiver<()>>,
}

#[derive(Debug)]
pub struct InboundPeer {
    pub addr: SocketAddr,
    pub cmd_tx: mpsc::Sender<PeerCommand>,
    pub piece_tx: mpsc::Sender<Message>,
    pub bind: oneshot::Sender<PeerEventSink>,
    pub reserved: [u8; 8],
    pub peer_id: Id20,
    pub io_abort: AbortHandle,
    pub encrypted: bool,
    pub utp: bool,
}

#[derive(Debug)]
pub enum TorrentCommand {
    AddPeer(PeerCandidate),
    AddInboundPeer(InboundPeer),
    AddTrackers {
        urls: Vec<String>,
        ack: oneshot::Sender<usize>,
    },
    SetOnlyFiles {
        files: Option<Vec<usize>>,
        ack: oneshot::Sender<Result<(), String>>,
    },
    Pause(oneshot::Sender<()>),
    PauseIfHalted(oneshot::Sender<()>),
    Unpause(oneshot::Sender<()>),
    ReconfigureP2p {
        proxy: Option<risuko_http::ProxyConnector>,
        replace_proxy: bool,
        dht: Option<Arc<dht::Dht>>,
        ack: oneshot::Sender<()>,
    },
    ApplyBlocklist {
        ack: oneshot::Sender<(u32, u32)>,
    },
    FileStamps(oneshot::Sender<Option<Vec<create::FileStamp>>>),
    Pieces(oneshot::Sender<Vec<u8>>),
    Stop {
        record: bool,
        ack: oneshot::Sender<Option<ResumeRecord>>,
    },
    Remove(oneshot::Sender<()>, watch::Sender<()>),
}

pub struct MetadataSlot(Option<Arc<TorrentMeta>>);

impl MetadataSlot {
    pub fn new(meta: Option<Arc<TorrentMeta>>) -> Self {
        Self(meta)
    }

    pub fn load(&self) -> &Option<Arc<TorrentMeta>> {
        &self.0
    }

    pub fn load_full(&self) -> Option<Arc<TorrentMeta>> {
        self.0.clone()
    }
}

pub struct ManagedTorrent {
    pub id: usize,
    pub info_hash: Id20,
    pub name: Option<String>,
    pub metadata: MetadataSlot,
    pub create_subfolder: bool,
    pub root_dir: PathBuf,
    pub advertise_v2: Arc<AtomicBool>,
    pub ext_handshake_builder: crate::peer::ExtHandshakeBuilder,
    pub p2p_proxy_is_task_override: bool,
    pub(crate) cmd_tx: mpsc::Sender<TorrentCommand>,
    pub(crate) stats: Arc<Mutex<TorrentStats>>,
    pub(crate) owned_files: Arc<Mutex<Vec<bool>>>,
    #[cfg(test)]
    pub(crate) upload_read_failures: Arc<AtomicU32>,
    pub(crate) limits: TorrentLimits,
}

impl ManagedTorrent {
    pub fn info_hash(&self) -> Id20 {
        self.info_hash
    }
    pub fn set_download_limit(&self, bps: u64) {
        self.limits.down.task().set_limit(bps);
    }
    pub fn set_upload_limit(&self, bps: u64) {
        self.limits.up.task().set_limit(bps);
    }
    pub fn info_hash_v2(&self) -> Option<crate::core::hash::Id32> {
        self.metadata.load().as_ref().and_then(|m| m.info_hash_v2)
    }
    pub fn meta_version(&self) -> Option<&'static str> {
        self.metadata
            .load()
            .as_ref()
            .map(|m| m.meta_version.as_str())
    }
    pub fn name(&self) -> Option<String> {
        self.name.clone()
    }
    pub fn stats(&self) -> TorrentStats {
        let mut stats = self.stats.lock().clone();
        stats.owned_files = owned_file_indices_from(&self.owned_files);
        stats
    }
    pub fn with_metadata<T>(&self, f: impl FnOnce(&TorrentMeta) -> T) -> Result<T, &'static str> {
        match self.metadata.load().as_ref() {
            Some(m) => Ok(f(m.as_ref())),
            None => Err("metadata not yet available"),
        }
    }
    pub(crate) fn cmd_tx(&self) -> mpsc::Sender<TorrentCommand> {
        self.cmd_tx.clone()
    }

    pub async fn set_only_files(&self, files: Option<Vec<usize>>) -> Result<(), String> {
        let (ack, done) = oneshot::channel();
        self.cmd_tx
            .send(TorrentCommand::SetOnlyFiles { files, ack })
            .await
            .map_err(|e| e.to_string())?;
        done.await.map_err(|e| e.to_string())?
    }

    pub async fn complete_file_stamps(&self) -> Option<Vec<create::FileStamp>> {
        let (ack, reply) = oneshot::channel();
        self.cmd_tx
            .send(TorrentCommand::FileStamps(ack))
            .await
            .ok()?;
        reply.await.ok().flatten()
    }

    pub async fn pieces(&self) -> Option<Vec<u8>> {
        let (ack, reply) = oneshot::channel();
        self.cmd_tx.send(TorrentCommand::Pieces(ack)).await.ok()?;
        reply.await.ok()
    }
}

pub async fn spawn(
    id: usize,
    init: TorrentInit,
    our_peer_id: Id20,
    listen_port: u16,
) -> std::io::Result<Arc<ManagedTorrent>> {
    let info_hash = init.meta.info_hash;
    let name = Some(init.meta.info.name.clone());
    let (cmd_tx, cmd_rx) = mpsc::channel::<TorrentCommand>(64);
    let file_lens: Vec<u64> = init.meta.info.iter_file_details().map(|f| f.len).collect();
    let owned_files = Arc::new(Mutex::new(initial_owned_flags(
        &init.initial_owned_files,
        file_lens.len(),
    )));
    let wanted = wanted_pieces(
        &FileSet::from_meta(&init.meta.info, &init.root_dir),
        &init.lengths,
        init.only_files.as_deref(),
    );
    let left_bytes = PieceTracker::bytes_of(&init.lengths, |i| wanted[i]);
    let mut initial = TorrentStats::initial(init.lengths.total_length(), left_bytes, file_lens);
    initial.owned_files = owned_file_indices_from(&owned_files);
    initial.finished_signal = init.finished_signal.clone();
    let stats = Arc::new(Mutex::new(initial));
    let metadata_swap = MetadataSlot::new(Some(Arc::clone(&init.meta)));
    let upload_only_flag = Arc::new(AtomicBool::new(false));
    let our_ext = OurExtHandshake {
        listen_port,
        metadata_size: init.meta.info_bytes.len() as u64,
        private: init.meta.info.private,
        holepunch: holepunch_supported(init.meta.info.private, init.utp.as_ref(), listen_port),
        prefers_encryption: init.encryption != peer::EncryptionPolicy::PlaintextOnly,
    };
    let ext_handshake_builder: crate::peer::ExtHandshakeBuilder = {
        let ext = our_ext;
        let upload_only_flag = Arc::clone(&upload_only_flag);
        std::sync::Arc::new(move |peer_ip: std::net::IpAddr| {
            let hs = ext.build(
                peer_ip,
                upload_only_flag.load(Ordering::Relaxed).then_some(true),
            );
            MessageEncoder::encode(&Message::Extended {
                ext_id: EXT_HANDSHAKE_ID,
                payload: hs.encode(),
            })
        })
    };
    let advertise_v2_flag = Arc::new(AtomicBool::new(init.advertise_v2));
    let upload_read_failures = Arc::new(AtomicU32::new(0));
    let handle = Arc::new(ManagedTorrent {
        id,
        info_hash,
        name,
        metadata: metadata_swap,
        create_subfolder: init.create_subfolder,
        root_dir: init.root_dir.clone(),
        advertise_v2: Arc::clone(&advertise_v2_flag),
        ext_handshake_builder,
        p2p_proxy_is_task_override: init.p2p_proxy_is_task_override,
        cmd_tx,
        stats: stats.clone(),
        owned_files: Arc::clone(&owned_files),
        #[cfg(test)]
        upload_read_failures: Arc::clone(&upload_read_failures),
        limits: init.limits.clone(),
    });
    let shared = Shared {
        stats,
        owned_files,
        upload_read_failures,
        advertise_v2: advertise_v2_flag,
        upload_only: upload_only_flag,
        our_ext,
        ext_handshake_builder: handle.ext_handshake_builder.clone(),
    };
    tokio::spawn(async move {
        Actor::new(id, init, our_peer_id, listen_port, shared)
            .await
            .run(cmd_rx)
            .await;
    });
    Ok(handle)
}
