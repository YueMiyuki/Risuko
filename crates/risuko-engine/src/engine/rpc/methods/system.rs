use serde_json::{json, Value};

use super::{ok, strings, Params, Reply, RpcError, RpcState};
use crate::engine::routing::TaskRoutingRule;
use crate::engine::rpc::{enabled_features, guard, pbh, redact, Listener};

const ENGINE_VERSION: &str = concat!("risuko-engine/", env!("CARGO_PKG_VERSION"));

pub(super) fn version(state: &RpcState) -> Value {
    match state.listener {
        Listener::PeerBanHelper => pbh::version(),
        Listener::Standard => {
            json!({ "version": ENGINE_VERSION, "enabledFeatures": enabled_features() })
        }
    }
}

pub(super) async fn options(state: &RpcState) -> Reply {
    let options = state.manager.get_global_option().await;
    if state.listener == Listener::PeerBanHelper {
        return Ok(pbh::readable_options(options));
    }
    let mut shown = redact::options(options);
    if state.from_website {
        if let Value::Object(map) = &mut shown {
            map.retain(|key, _| !guard::is_app_only(key));
        }
    }
    Ok(shown)
}

pub(super) async fn change_options(state: &RpcState, params: Params) -> Reply {
    let options = guard::sanitized(&params.0, 0);
    if state.listener == Listener::PeerBanHelper {
        pbh::check_writable(&options)?;
    }
    guard::global_options(state, &options).await?;
    if let Err(key) = state.manager.change_global_option_over_rpc(options).await {
        return Err(RpcError::invalid_params(format!(
            "{key} can only be changed from the app while Soulseek is set up"
        )));
    }
    ok()
}

pub(super) async fn set_peer_blocklist(state: &RpcState, params: Params) -> Reply {
    let Some(entries) = params.get(0).and_then(Value::as_array) else {
        return Err(RpcError::invalid_params(
            "setBtPeerBlocklist requires an array of IP/CIDR strings",
        ));
    };
    let applied = state
        .manager
        .set_bt_peer_blocklist(strings(Some(entries)))
        .await?;
    Ok(json!({
        "revision": applied.revision,
        "ruleCount": applied.rule_count,
        "disconnectedPeers": applied.disconnected_peers,
        "removedPeers": applied.removed_peers,
    }))
}

pub(super) fn session_info(state: &RpcState) -> Reply {
    Ok(json!({ "sessionId": state.session_id }))
}

pub(super) async fn shutdown(state: &RpcState) -> Reply {
    if let Err(e) = state.manager.save_session().await {
        tracing::error!("save_session failed during shutdown: {e}");
    }
    force_shutdown(state).await
}

pub(super) async fn force_shutdown(state: &RpcState) -> Reply {
    state
        .shutdown_requests
        .send(())
        .await
        .map_err(|_| RpcError::failed("Failed to signal shutdown"))?;
    ok()
}

pub(super) async fn save_session(state: &RpcState) -> Reply {
    state.manager.save_session().await?;
    ok()
}

fn serialized(value: impl serde::Serialize) -> Reply {
    Ok(serde_json::to_value(value).unwrap_or_default())
}

pub(super) async fn routing_rules(state: &RpcState) -> Reply {
    serialized(state.manager.list_routing_rules().await)
}

// The flag tells a label left out from a label cleared
fn parse_rule(params: Params) -> Result<(TaskRoutingRule, bool), RpcError> {
    let Some(value) = params.0.into_iter().next() else {
        return Err(RpcError::failed("Invalid routing rule"));
    };
    let has_label = value.get("label").is_some();
    let rule = serde_json::from_value(value)
        .map_err(|e| RpcError::failed(format!("Invalid routing rule: {e}")))?;
    Ok((rule, has_label))
}

pub(super) async fn add_routing_rule(state: &RpcState, params: Params) -> Reply {
    let (rule, _) = parse_rule(params)?;
    guard::rule_folder(state, &rule.dir).await?;
    serialized(state.manager.add_routing_rule(rule).await?)
}

pub(super) async fn update_routing_rule(state: &RpcState, params: Params) -> Reply {
    let (mut rule, has_label) = parse_rule(params)?;
    let rules = state.manager.list_routing_rules().await;
    let stored = rules.into_iter().find(|stored| stored.id == rule.id);
    // A folder the user chose in the app stays editable while it does not change
    if stored.as_ref().is_none_or(|stored| stored.dir != rule.dir) {
        guard::rule_folder(state, &rule.dir).await?;
    }
    if let Some(stored) = stored.filter(|_| !has_label) {
        rule.label = stored.label;
    }
    state.manager.update_routing_rule(rule).await?;
    ok()
}

pub(super) async fn remove_routing_rule(state: &RpcState, params: Params) -> Reply {
    let id = params.require_str(0, "Rule ID required")?;
    state.manager.remove_routing_rule(id).await?;
    ok()
}

pub(super) async fn resolve_routing(state: &RpcState, params: Params) -> Reply {
    let filename = params.require_str(0, "Filename required")?;
    serialized(state.manager.preview_routing(filename).await)
}
