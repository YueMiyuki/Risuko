use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use risuko_engine::standalone::{
    gui_config_dir, load_engine_options, standalone_config_dir, StandaloneConfig, StandaloneEngine,
};

use crate::args::RpcArgs;
use crate::rpc_client::{EngineStatus, RpcClient};
use crate::{note, CliResult};

const NOT_RUNNING: &str = "No Risuko instance running. Start the app or use `risuko serve` first.";

pub struct EngineHost {
    pub config_dir: PathBuf,
    pub needs_download_dir: bool,
}

impl EngineHost {
    pub fn standalone() -> Self {
        Self {
            config_dir: standalone_config_dir(),
            needs_download_dir: false,
        }
    }

    pub fn app() -> Self {
        Self {
            config_dir: gui_config_dir(),
            needs_download_dir: true,
        }
    }

    pub async fn connect(&self, rpc: &RpcArgs) -> CliResult<RpcClient> {
        self.find(rpc).await?.ok_or_else(|| NOT_RUNNING.into())
    }

    async fn find(&self, rpc: &RpcArgs) -> CliResult<Option<RpcClient>> {
        let options = load_engine_options(&self.config_dir);
        let host = options.rpc_host();
        let given = rpc.rpc_secret.clone().filter(|secret| !secret.is_empty());
        let saved = Some(options.rpc_secret()).filter(|secret| !secret.is_empty());
        let mut client = RpcClient::new(&host, rpc.rpc_port, given.clone().or(saved));
        let mut status = client.status().await;
        // With both config folders present the app may use the other one's secret
        let app_dir = gui_config_dir();
        if matches!(status, EngineStatus::AuthFailed(_))
            && given.is_none()
            && app_dir != self.config_dir
        {
            let secret = load_engine_options(&app_dir).rpc_secret();
            let other = RpcClient::new(&host, rpc.rpc_port, Some(secret));
            if other.status().await == EngineStatus::Running {
                (client, status) = (other, EngineStatus::Running);
            }
        }
        match status {
            EngineStatus::Running => Ok(Some(client)),
            EngineStatus::NotRunning => Ok(None),
            EngineStatus::AuthFailed(e) => Err(format!(
                "A Risuko instance is running but rejected the RPC secret ({e}); pass --rpc-secret or check rpc-secret in system.json"
            )
            .into()),
            EngineStatus::Unreachable(e) => Err(format!(
                "A Risuko instance is listening but did not answer the RPC request: {e}"
            )
            .into()),
        }
    }

    pub async fn start(&self, rpc_port: u16) -> CliResult<StandaloneEngine> {
        tracing::info!("Starting Risuko engine on port {}", rpc_port);
        Ok(StandaloneEngine::start(StandaloneConfig {
            config_dir: self.config_dir.clone(),
            rpc_port: Some(rpc_port),
            enable_rpc: true,
            require_download_dir: self.needs_download_dir,
            headless_policies: true,
        })
        .await?)
    }

    pub async fn connect_or_start(
        &self,
        rpc: &RpcArgs,
        own_dir: Option<&str>,
    ) -> CliResult<(RpcClient, Option<StandaloneEngine>)> {
        if let Some(client) = self.find(rpc).await? {
            return Ok((client, None));
        }
        note!("No running Risuko instance found. Starting headless engine...");
        let engine = self.start(rpc.rpc_port).await?;
        if let Some(dir) = own_dir {
            engine
                .manager
                .change_global_option(own_engine_options(dir))
                .await;
        }
        // The new engine knows only the secret on disk, whatever was typed
        let host = load_engine_options(&self.config_dir).rpc_host();
        let client = RpcClient::new(&host, rpc.rpc_port, engine.rpc_secret.clone());
        Ok((client, Some(engine)))
    }
}

pub fn absolute_dir(dir: &str) -> String {
    if Path::new(dir).is_absolute() {
        return dir.to_string();
    }
    std::path::absolute(dir)
        .ok()
        .and_then(|path| path.into_os_string().into_string().ok())
        .unwrap_or_else(|| dir.to_string())
}

fn own_engine_options(dir: &str) -> Map<String, Value> {
    Map::from_iter([
        ("dir".to_string(), json!(absolute_dir(dir))),
        // A folder named on the command line must beat routing rules and category folders
        ("file-category-dirs".to_string(), json!({})),
        ("task-routing-rules".to_string(), json!([])),
    ])
}

#[cfg(test)]
mod tests;
