use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use serde_json::Value;

use super::{Params, Reply, RpcError, RpcState};
use crate::engine::manager::{uri_kind, UriKind};
use crate::engine::media::{is_force_ytdlp, is_http_media_url, is_media_uri};
use crate::engine::rpc::guard;
use crate::engine::task::TaskKind;

const NOT_A_MEDIA_ADDRESS: &str = "Media URL must use http or https";

pub(super) async fn uri(state: &RpcState, params: Params) -> Reply {
    let uris = params.strings(0);
    if uris.is_empty() {
        return Err(RpcError::failed("URI required"));
    }
    let options = guard::task_options(state, &params.0, 1).await?;
    let manager = &state.manager;
    let gid = if let [uri] = uris.as_slice() {
        match uri_kind(uri, &options) {
            UriKind::Media if !is_http_media_url(uri) => {
                return Err(RpcError::invalid_params(NOT_A_MEDIA_ADDRESS));
            }
            UriKind::LegacyP2p(TaskKind::Slsk) if !state.from_website => {
                risuko_slsk::parse_slsk_uri(uri)
                    .map_err(|e| RpcError::invalid_params(e.to_string()))?;
            }
            UriKind::LegacyP2p(_) => {
                return Err(RpcError::failed(
                    "This kind of link cannot be added over RPC",
                ));
            }
            _ => {}
        }
        manager.add_link(uri, options).await?
    } else if uris.iter().all(|u| uri_kind(u, &options) == UriKind::Http) {
        manager.add_http_task(uris, options).await?
    } else {
        return Err(RpcError::failed(
            "Several addresses in one addUri call are mirrors of one file and must all be http or https",
        ));
    };
    Ok(Value::String(gid))
}

pub(super) async fn media(state: &RpcState, params: Params) -> Reply {
    let uri = params.text(0).trim();
    if uri.is_empty() {
        return Err(RpcError::failed("Media URL required"));
    }
    let options = guard::task_options(state, &params.0, 1).await?;
    if !is_http_media_url(uri) {
        return Err(RpcError::invalid_params(NOT_A_MEDIA_ADDRESS));
    }
    if !is_media_uri(uri) && !is_force_ytdlp(&options) {
        return Err(RpcError::failed("Not a supported media URL"));
    }
    Ok(Value::String(
        state.manager.add_media_task(uri, options).await?,
    ))
}

fn decoded(params: &Params, missing: &str) -> Result<Vec<u8>, RpcError> {
    let data = params.require_str(0, missing)?;
    STANDARD
        .decode(data)
        .map_err(|e| RpcError::failed(format!("Invalid base64: {e}")))
}

pub(super) async fn torrent(state: &RpcState, params: Params) -> Reply {
    let data = decoded(&params, "Torrent data required")?;
    // The second parameter holds aria2's web seed list, which is not used
    let options = guard::task_options(state, &params.0, 2).await?;
    Ok(Value::String(
        state.manager.add_torrent_task(data, options).await?,
    ))
}

pub(super) async fn metalink(state: &RpcState, params: Params) -> Reply {
    let data = decoded(&params, "Metalink data required")?;
    let options = guard::task_options(state, &params.0, 1).await?;
    Ok(Value::String(
        state.manager.add_metalink_task(data, options).await?,
    ))
}

pub(super) async fn nzb(state: &RpcState, params: Params) -> Reply {
    let data = decoded(&params, "NZB data required")?;
    let options = guard::task_options(state, &params.0, 1).await?;
    Ok(Value::String(
        state.manager.add_nzb_task(data, options).await?,
    ))
}

pub(super) async fn ed2k(state: &RpcState, params: Params) -> Reply {
    let uri = params.require_str(0, "ed2k URI required")?;
    let options = guard::task_options(state, &params.0, 1).await?;
    Ok(Value::String(
        state.manager.add_ed2k_task(uri, options).await?,
    ))
}
