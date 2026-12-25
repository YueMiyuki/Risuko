use serde_json::{Map, Value};

use super::{ok, Params, Reply, RpcError, RpcState};
use crate::engine::rpc::{guard, pbh, redact, Listener};
use crate::engine::task::{TaskKind, TaskPatch};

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

fn shown_list(state: &RpcState, tasks: Value) -> Reply {
    let tasks = redact::task(tasks);
    Ok(match state.listener {
        Listener::PeerBanHelper => pbh::filter_tasks(tasks),
        Listener::Standard => tasks,
    })
}

pub(super) async fn tell_status(state: &RpcState, params: Params) -> Reply {
    let gid = params.gid(state).await?;
    let status = state.manager.tell_status(&gid, &params.strings(1)).await?;
    Ok(redact::task(status))
}

pub(super) async fn tell_active(state: &RpcState, params: Params) -> Reply {
    let tasks = state.manager.tell_active(&params.strings(0)).await;
    shown_list(state, tasks)
}

fn page(params: &Params) -> (i64, usize, Vec<String>) {
    let offset = params.i64(0).unwrap_or(0);
    let count = params.u64(1).unwrap_or(DEFAULT_PAGE);
    let count = usize::try_from(count).unwrap_or(usize::MAX);
    (offset, count, params.strings(2))
}

pub(super) async fn tell_waiting(state: &RpcState, params: Params) -> Reply {
    let (offset, count, keys) = page(&params);
    let tasks = state.manager.tell_waiting(offset, count, &keys).await;
    shown_list(state, tasks)
}

pub(super) async fn tell_stopped(state: &RpcState, params: Params) -> Reply {
    let (offset, count, keys) = page(&params);
    let tasks = state.manager.tell_stopped(offset, count, &keys).await;
    shown_list(state, tasks)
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
    Ok(redact::task(state.manager.get_uris(&gid).await?))
}

pub(super) async fn files(state: &RpcState, params: Params) -> Reply {
    let gid = params.gid(state).await?;
    Ok(redact::task(state.manager.get_files(&gid).await?))
}

pub(super) async fn servers(state: &RpcState, params: Params) -> Reply {
    let gid = params.gid(state).await?;
    Ok(redact::task(state.manager.get_servers(&gid).await?))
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
