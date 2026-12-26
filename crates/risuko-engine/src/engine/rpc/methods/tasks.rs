use serde_json::{Map, Value};

use super::{ok, Body, Params, Reply, RpcError, RpcState};
use crate::engine::manager::{Listed, Page};
use crate::engine::rpc::{guard, pbh, redact, Listener};
use crate::engine::task::{Audience, DownloadTask, StatusKeys, StatusView, TaskKind, TaskPatch};

const DEFAULT_PAGE: u64 = 5000;

// Resuming or retargeting one of these uses the saved Soulseek account
async fn keep_websites_off_slsk(state: &RpcState, gid: &str) -> Result<(), RpcError> {
    if state.from_website && state.manager.is_slsk_task(gid).await {
        return Err(RpcError::failed(
            "Websites cannot change or resume Soulseek downloads",
        ));
    }
    Ok(())
}

pub(super) async fn remove(state: &RpcState, params: Params) -> Reply {
    let gid = params.gid(state).await?;
    state.manager.remove(&gid).await?;
    Ok(Value::String(gid))
}

pub(super) async fn pause(state: &RpcState, params: Params) -> Reply {
    let gid = params.gid(state).await?;
    state.manager.pause(&gid).await?;
    Ok(Value::String(gid))
}

pub(super) async fn pause_all(state: &RpcState) -> Reply {
    state.manager.pause_all().await;
    ok()
}

pub(super) async fn unpause(state: &RpcState, params: Params) -> Reply {
    let gid = params.gid(state).await?;
    keep_websites_off_slsk(state, &gid).await?;
    state.manager.unpause(&gid).await?;
    Ok(Value::String(gid))
}

pub(super) async fn unpause_all(state: &RpcState) -> Reply {
    let skipped = state.from_website.then_some(TaskKind::Slsk);
    state.manager.unpause_all_but(skipped).await;
    ok()
}

type Shown = Result<Body, RpcError>;

pub(super) async fn tell_status(state: &RpcState, params: Params) -> Shown {
    let gid = params.gid(state).await?;
    let keys = params.strings(1);
    let shown = state.manager.read_task(&gid, |task| {
        Body::text(&StatusView {
            task,
            keys: &StatusKeys::new(&keys),
            audience: Audience::RpcClient,
        })
    });
    shown
        .await
        .ok_or_else(|| RpcError::failed(format!("GID {gid} not found")))?
}

async fn list(state: &RpcState, listed: Listed, keys: Vec<String>) -> Shown {
    let keys = StatusKeys::new(&keys);
    let audience = match state.listener {
        Listener::PeerBanHelper => Audience::PeerBanHelper,
        Listener::Standard => Audience::RpcClient,
    };
    let write = |tasks: &[&DownloadTask]| {
        let views: Vec<_> = tasks
            .iter()
            .map(|task| StatusView {
                task,
                keys: &keys,
                audience,
            })
            .collect();
        Body::text(&views)
    };
    state.manager.read_listed(listed, write).await
}

pub(super) async fn tell_active(state: &RpcState, params: Params) -> Shown {
    list(state, Listed::Active, params.strings(0)).await
}

fn page(params: &Params) -> Page {
    let count = params.u64(1).unwrap_or(DEFAULT_PAGE);
    Page {
        offset: params.i64(0).unwrap_or(0),
        count: usize::try_from(count).unwrap_or(usize::MAX),
    }
}

pub(super) async fn tell_waiting(state: &RpcState, params: Params) -> Shown {
    list(state, Listed::Waiting(page(&params)), params.strings(2)).await
}

pub(super) async fn tell_stopped(state: &RpcState, params: Params) -> Shown {
    list(state, Listed::Stopped(page(&params)), params.strings(2)).await
}

pub(super) async fn options(state: &RpcState, params: Params) -> Reply {
    let gid = params.gid(state).await?;
    let options = state.manager.get_option(&gid).await?;
    Ok(redact::options(options))
}

pub(super) async fn change_option(state: &RpcState, params: Params) -> Reply {
    let gid = params.gid(state).await?;
    keep_websites_off_slsk(state, &gid).await?;
    let options = guard::task_options(state, &params.0, 1).await?;
    state.manager.change_option(&gid, options).await?;
    ok()
}

pub(super) async fn update(state: &RpcState, params: Params) -> Reply {
    let gid = params.gid(state).await?;
    keep_websites_off_slsk(state, &gid).await?;
    let patch = params.get(1).cloned();
    let patch = patch.unwrap_or_else(|| Value::Object(Map::new()));
    let mut patch: TaskPatch = serde_json::from_value(patch)
        .map_err(|e| RpcError::failed(format!("Invalid task patch: {e}")))?;
    guard::task_patch(state, &mut patch).await?;
    let outcome = state.manager.update_task(&gid, patch).await?;
    serde_json::to_value(outcome).map_err(|e| RpcError::failed(e.to_string()))
}

pub(super) async fn change_position(state: &RpcState, params: Params) -> Reply {
    let gid = params.gid(state).await?;
    let position = params.i64(1).unwrap_or(0);
    let how = params.str(2).unwrap_or("POS_SET");
    Ok(state.manager.change_position(&gid, position, how).await?)
}

pub(super) async fn peers(state: &RpcState, params: Params) -> Reply {
    let gid = params.gid(state).await?;
    let peers = state.manager.get_peers(&gid).await;
    Ok(match state.listener {
        Listener::PeerBanHelper => pbh::stringify_peer_speeds(peers),
        Listener::Standard => peers,
    })
}

pub(super) async fn uris(state: &RpcState, params: Params) -> Reply {
    let gid = params.gid(state).await?;
    Ok(state.manager.get_uris(&gid, Audience::RpcClient).await?)
}

pub(super) async fn files(state: &RpcState, params: Params) -> Reply {
    let gid = params.gid(state).await?;
    Ok(state.manager.get_files(&gid, Audience::RpcClient).await?)
}

pub(super) async fn servers(state: &RpcState, params: Params) -> Reply {
    let gid = params.gid(state).await?;
    let audience = Audience::RpcClient;
    Ok(state.manager.get_servers(&gid, audience).await?)
}

pub(super) async fn purge_results(state: &RpcState) -> Reply {
    state.manager.purge_download_result().await;
    ok()
}

pub(super) async fn remove_result(state: &RpcState, params: Params) -> Reply {
    let gid = params.gid(state).await?;
    state.manager.remove_download_result(&gid).await?;
    ok()
}
