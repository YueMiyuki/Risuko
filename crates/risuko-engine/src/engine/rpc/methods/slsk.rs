use std::time::Duration;

use serde_json::{json, Value};

use super::{Params, Reply, RpcError, RpcState};
use crate::engine::rpc::guard;
use crate::engine::task::TaskKind;

fn search_text(params: &Params) -> Result<&str, RpcError> {
    params
        .str(0)
        .ok_or_else(|| RpcError::invalid_params("Search text required"))
}

fn search_id(params: &Params) -> Result<u64, RpcError> {
    params
        .u64(0)
        .ok_or_else(|| RpcError::invalid_params("Search id required"))
}

fn task_ids(gids: Vec<String>) -> Reply {
    Ok(gids.into_iter().map(Value::String).collect())
}

pub(super) async fn search(state: &RpcState, params: Params) -> Reply {
    let query = search_text(&params)?;
    let setting = |name: &str| params.object(1)?.get(name)?.as_u64();
    let seconds = setting("timeout").unwrap_or(10).clamp(1, 60);
    let limit = setting("limit").unwrap_or(500) as usize;
    let wait = Duration::from_secs(seconds);
    Ok(state.manager.slsk_search(query, wait, limit).await?)
}

pub(super) async fn search_start(state: &RpcState, params: Params) -> Reply {
    let id = state
        .manager
        .slsk_search_start(search_text(&params)?)
        .await?;
    Ok(json!({ "id": id }))
}

pub(super) fn search_poll(state: &RpcState, params: Params) -> Reply {
    let id = search_id(&params)?;
    let cursor = params.u64(1).unwrap_or(0) as usize;
    Ok(state.manager.slsk_search_poll(id, cursor)?)
}

pub(super) fn search_stop(state: &RpcState, params: Params) -> Reply {
    let id = search_id(&params)?;
    let remove = params.get(1).and_then(Value::as_bool).unwrap_or(false);
    Ok(Value::Bool(state.manager.slsk_search_stop(id, remove)))
}

pub(super) async fn download_files(state: &RpcState, params: Params) -> Reply {
    let user = params.text(0);
    let wanted = |item: &Value| {
        let path = item.get("path")?.as_str()?.to_string();
        let size = item.get("size").and_then(Value::as_u64).unwrap_or(0);
        Some((path, size))
    };
    let files: Vec<(String, u64)> = params
        .get(1)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(wanted)
        .collect();
    if user.is_empty() || files.is_empty() {
        return Err(RpcError::invalid_params(
            "Soulseek user and at least one file required",
        ));
    }
    let folder = params.str(2).filter(|folder| !folder.is_empty());
    let options = guard::task_options(state, &params.0, 3).await?;
    task_ids(
        state
            .manager
            .slsk_download_files(user, files, folder, options)
            .await?,
    )
}

pub(super) async fn browse(state: &RpcState, params: Params) -> Reply {
    let user = params
        .str(0)
        .ok_or_else(|| RpcError::invalid_params("Soulseek user required"))?;
    Ok(state.manager.slsk_browse(user).await?)
}

pub(super) async fn add(state: &RpcState, params: Params) -> Reply {
    let (user, path) = (params.text(0), params.text(1));
    if user.is_empty() || path.is_empty() {
        return Err(RpcError::invalid_params(
            "Soulseek user and file path required",
        ));
    }
    let options = guard::task_options(state, &params.0, 3).await?;
    let uri = risuko_slsk::SlskTarget {
        username: user.to_string(),
        path: path.to_string(),
        size: params.u64(2),
    }
    .to_uri();
    risuko_slsk::parse_slsk_uri(&uri).map_err(|e| RpcError::invalid_params(e.to_string()))?;
    let gid = state
        .manager
        .add_legacy_p2p_task(TaskKind::Slsk, &uri, options)
        .await?;
    Ok(Value::String(gid))
}

pub(super) async fn download_folder(state: &RpcState, params: Params) -> Reply {
    let (user, folder) = (params.text(0), params.text(1));
    if user.is_empty() || folder.is_empty() {
        return Err(RpcError::invalid_params(
            "Soulseek user and folder required",
        ));
    }
    let options = guard::task_options(state, &params.0, 2).await?;
    task_ids(
        state
            .manager
            .slsk_download_folder(user, folder, options)
            .await?,
    )
}

pub(super) async fn cancel_upload(state: &RpcState, params: Params) -> Reply {
    let cancelled = state
        .manager
        .slsk_cancel_upload(params.text(0), params.text(1))
        .await;
    Ok(Value::Bool(cancelled))
}
