use super::*;

#[derive(Clone)]
pub(super) enum UploadRuntime {
    Disabled,
    Running(Arc<Ed2kUploader>),
    Failed(String),
}

impl UploadRuntime {
    pub(super) fn uploader(&self) -> Option<Arc<Ed2kUploader>> {
        match self {
            Self::Running(uploader) => Some(uploader.clone()),
            Self::Disabled | Self::Failed(_) => None,
        }
    }

    pub(super) async fn build(
        user_hash: [u8; 16],
        options: &EngineOptions,
        kad: Option<Arc<KadService>>,
        registry: Arc<ShareRegistry>,
        upload_limit: Arc<SpeedLimiter>,
    ) -> Self {
        if !options.ed2k_enable_upload() {
            return Self::Disabled;
        }
        let proxy = match options.p2p_proxy_connector() {
            Ok(proxy) => proxy,
            Err(error) => {
                tracing::warn!("[ed2k] Uploads disabled, invalid P2P proxy: {error}");
                return Self::Failed(format!("invalid P2P proxy: {error}"));
            }
        };
        let mut config = UploadConfig::new(user_hash, options.ed2k_port());
        config.servers = crate::engine::ed2k::server_list::server_list(&options.ed2k_servers());
        config.kad = kad;
        config.proxy = proxy;
        config.upload_limit = upload_limit;
        config.registry = registry;
        match Ed2kUploader::bind(config).await {
            Ok(uploader) => Self::Running(uploader),
            Err(error) => {
                let reason = format!("cannot listen on TCP port {}: {error}", options.ed2k_port());
                tracing::warn!("[ed2k] Uploads disabled, {reason}");
                Self::Failed(reason)
            }
        }
    }

    pub(super) fn port_mapper(
        &self,
        options: &EngineOptions,
        kad: &KadRuntime,
        previous: Option<risuko_bt::session::PortMapper>,
    ) -> Option<risuko_bt::session::PortMapper> {
        let uploader = self.uploader()?;
        if !options.bt_enable_upnp() {
            return None;
        }
        let mut ports = vec![(uploader.port(), risuko_bt::upnp::MapProto::Tcp)];
        if let Some(port) = kad.udp_port() {
            ports.push((port, risuko_bt::upnp::MapProto::Udp));
        }
        Some(risuko_bt::session::PortMapper::spawn(
            ports,
            options.bt_upnp_lease(),
            previous,
        ))
    }
}

#[derive(Clone)]
pub(super) enum KadRuntime {
    Disabled { port: u16 },
    Running(Arc<KadService>),
    Failed { port: u16, error: String },
}

impl KadRuntime {
    pub(super) async fn start(
        config_dir: &Path,
        options: &EngineOptions,
        connector: Result<risuko_http::ProxyConnector, String>,
    ) -> Self {
        let port = match options.ed2k_kad_port_checked() {
            Ok(port) => port,
            Err(error) => {
                let port = options.ed2k_kad_port();
                return Self::Failed { port, error };
            }
        };
        if !options.ed2k_enable_kad() {
            return Self::Disabled { port };
        }
        let connector = match connector {
            Ok(connector) => connector,
            Err(error) => return Self::Failed { port, error },
        };
        let config = KadConfig::new(config_dir.to_path_buf(), port, options.ed2k_port())
            .with_proxy(connector.has_proxy().then_some(connector));
        match KadService::bind(config).await {
            Ok(service) => Self::Running(service),
            Err(error) => Self::Failed {
                port,
                error: error.to_string(),
            },
        }
    }

    pub(super) fn service(&self) -> Option<Arc<KadService>> {
        match self {
            Self::Running(service) => Some(service.clone()),
            Self::Disabled { .. } | Self::Failed { .. } => None,
        }
    }

    pub(super) fn udp_port(&self) -> Option<u16> {
        match self {
            Self::Running(service) => service.advertised_udp_port(),
            Self::Disabled { .. } | Self::Failed { .. } => None,
        }
    }

    pub(super) fn initial_status(&self) -> KadLookupStatus {
        let (state, error) = match self {
            Self::Running(_) => return KadLookupStatus::default(),
            Self::Disabled { .. } => (KadState::Disabled, None),
            Self::Failed { error, .. } => (KadState::Error, Some(error.clone())),
        };
        KadLookupStatus {
            state,
            error,
            ..KadLookupStatus::default()
        }
    }
}

impl TaskManager {
    pub(super) async fn stop_uploader(&self) -> Option<risuko_bt::session::PortMapper> {
        let mapper = self.ed2k_port_mapper.lock().take();
        let old = std::mem::replace(&mut *self.ed2k_upload.write(), UploadRuntime::Disabled);
        if let UploadRuntime::Running(uploader) = old {
            uploader.shutdown().await;
        }
        mapper
    }

    pub(super) async fn rebuild_upload_runtime(&self, options: &EngineOptions) {
        let previous_mapper = self.stop_uploader().await;
        let kad = self.kad_runtime.read().clone();
        let next = UploadRuntime::build(
            self.ed2k_user_hash,
            options,
            kad.service(),
            self.ed2k_shares.clone(),
            self.global_upload_limiter.clone(),
        )
        .await;
        let needs_ports = previous_mapper.is_some() || !self.ed2k_shares.is_empty();
        *self.ed2k_port_mapper.lock() = needs_ports
            .then(|| next.port_mapper(options, &kad, previous_mapper))
            .flatten();
        *self.ed2k_upload.write() = next;
    }
}
