use std::net::IpAddr;

use serde_json::{Map, Value};

use super::protocol::RpcError;
use super::{redact, RpcState, ALLOW_ORIGIN_ALL_KEY};
use crate::engine::options::EngineOptions;
use crate::engine::task::TaskPatch;
use crate::engine::{rpc_paths, saved_login};

const BLOCKED_OPTION_STEM: &str = "risukocompletionscript";
const BLOCKED_OPTION_NAMES: [&str; 6] = [
    "usenetprofiles",
    "uploadsinkid",
    "risukoseedinplace",
    "risukorpcuntrusted",
    "risukoresumed",
    "risukocookiemirrors",
];
const NEEDS_SECRET_TO_CHANGE: [&str; 15] = [
    "doh-enable",
    "doh-url",
    "doh-bootstrap",
    "doh-fallback",
    "proxy",
    "all-proxy",
    "http-proxy",
    "https-proxy",
    "ftp-proxy",
    "p2p-proxy",
    "p2p-udp-proxy",
    "no-proxy",
    "p2p-no-proxy",
    "p2p-udp-no-proxy",
    "ed2k-server",
];

pub(super) fn is_app_only(key: &str) -> bool {
    key.starts_with("slsk-")
}

// Case and punctuation do not count, so that a blocked key cannot be respelled
fn is_blocked(key: &str) -> bool {
    if !key.is_ascii() {
        return true;
    }
    let folded: String = key
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    folded.starts_with(BLOCKED_OPTION_STEM) || BLOCKED_OPTION_NAMES.contains(&folded.as_str())
}

fn sanitize(options: &mut Map<String, Value>) {
    options.retain(|key, value| !is_blocked(key) && !redact::is_masked_secret(key, value));
}

pub(super) fn sanitized(params: &[Value], index: usize) -> Map<String, Value> {
    let mut options = params
        .get(index)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    sanitize(&mut options);
    options
}

struct Caller<'a> {
    state: &'a RpcState,
    settings: EngineOptions,
}

impl<'a> Caller<'a> {
    async fn new(state: &'a RpcState) -> Self {
        let global = match state.manager.get_global_option().await {
            Value::Object(global) => global,
            _ => Map::new(),
        };
        Self {
            state,
            settings: EngineOptions { global },
        }
    }

    // "Let RPC clients use any local path" trusts local apps, never websites
    fn may_use_any_dir(&self) -> bool {
        !self.state.from_website && rpc_paths::allows_any_dir(&self.settings)
    }

    fn check(&self, options: &Map<String, Value>) -> Result<(), RpcError> {
        refuse_app_only(options)?;
        let may_use_any_dir = self.may_use_any_dir();
        check_network(options, self.state.secret.is_empty(), may_use_any_dir)?;
        let names_a_path = ["dir", "out"]
            .into_iter()
            .chain(rpc_paths::FILE_OPTIONS)
            .any(|key| options.contains_key(key));
        if !names_a_path || may_use_any_dir {
            return Ok(());
        }
        rpc_paths::check_file_options(options).map_err(RpcError::invalid_params)?;
        rpc_paths::check_task_options(options, &rpc_paths::allowed_roots(&self.settings))
            .map_err(RpcError::invalid_params)
    }

    fn mark_untrusted(&self, options: &mut Map<String, Value>) {
        if !self.may_use_any_dir() {
            options.insert("risuko-rpc-untrusted".into(), Value::Bool(true));
        }
    }
}

pub(super) async fn task_options(
    state: &RpcState,
    params: &[Value],
    index: usize,
) -> Result<Map<String, Value>, RpcError> {
    let mut options = sanitized(params, index);
    let caller = Caller::new(state).await;
    caller.check(&options)?;
    caller.mark_untrusted(&mut options);
    Ok(options)
}

pub(super) async fn task_patch(state: &RpcState, patch: &mut TaskPatch) -> Result<(), RpcError> {
    if let Some(options) = patch.options.as_mut() {
        sanitize(options);
    }
    let caller = Caller::new(state).await;
    let folder_and_name = [("dir", &patch.dir), ("out", &patch.out)]
        .into_iter()
        .filter_map(|(key, value)| Some((key.to_string(), Value::String(value.clone()?))))
        .collect();
    caller.check(&folder_and_name)?;
    if let Some(options) = &patch.options {
        caller.check(options)?;
    }

    let adds_trackers = patch
        .trackers
        .as_ref()
        .is_some_and(|t| t.iter().any(|s| !s.trim().is_empty()));
    let changes_something = patch.uris.is_some()
        || patch.dir.is_some()
        || patch.out.is_some()
        || adds_trackers
        || patch.options.as_ref().is_some_and(|o| !o.is_empty());
    if changes_something {
        let mut options = patch.options.take().unwrap_or_default();
        caller.mark_untrusted(&mut options);
        patch.options = (!options.is_empty()).then_some(options);
    }
    Ok(())
}

pub(super) async fn global_options(
    state: &RpcState,
    options: &Map<String, Value>,
) -> Result<(), RpcError> {
    refuse_app_only(options)?;
    let may_use_any_dir = Caller::new(state).await.may_use_any_dir();
    rpc_paths::check_global_options(options, may_use_any_dir).map_err(RpcError::invalid_params)?;
    check_network(options, state.secret.is_empty(), may_use_any_dir)
}

pub(super) async fn rule_folder(state: &RpcState, dir: &str) -> Result<(), RpcError> {
    let caller = Caller::new(state).await;
    if caller.may_use_any_dir() {
        return Ok(());
    }
    rpc_paths::check_save_dir(dir, &rpc_paths::download_roots(&caller.settings))
        .map_err(RpcError::invalid_params)
}

// Soulseek settings and saved logins are the user's to hand out, never an RPC client's
fn refuse_app_only(options: &Map<String, Value>) -> Result<(), RpcError> {
    if let Some(key) = options.keys().find(|key| is_app_only(key)) {
        return Err(RpcError::invalid_params(format!(
            "{key} can only be changed from the app"
        )));
    }
    if options.contains_key(saved_login::OPTION) {
        return Err(RpcError::invalid_params(format!(
            "{} can only be set from the app",
            saved_login::OPTION
        )));
    }
    Ok(())
}

fn check_network(
    options: &Map<String, Value>,
    is_without_secret: bool,
    may_use_any_dir: bool,
) -> Result<(), RpcError> {
    if options.contains_key(ALLOW_ORIGIN_ALL_KEY) {
        return Err(RpcError::invalid_params(format!(
            "{ALLOW_ORIGIN_ALL_KEY} can only be changed in the app's settings or the settings file, not over RPC"
        )));
    }
    if is_without_secret {
        if let Some(key) = options
            .keys()
            .find(|key| NEEDS_SECRET_TO_CHANGE.contains(&key.as_str()))
        {
            return Err(RpcError::invalid_params(format!(
                "Changing {key} over RPC requires rpc-secret to be configured"
            )));
        }
    }
    if may_use_any_dir {
        return Ok(());
    }
    check_public_endpoints(options).map_err(RpcError::invalid_params)
}

fn text_setting<'a>(options: &'a Map<String, Value>, key: &str) -> Result<Option<&'a str>, String> {
    options
        .get(key)
        .map(|value| {
            let text = value.as_str().ok_or(format!("{key} must be a string"))?;
            Ok(text.trim())
        })
        .transpose()
}

fn entries<'a>(list: &'a str, separators: &'a [char]) -> impl Iterator<Item = &'a str> {
    list.split(separators)
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
}

// Without the switch, a client must not point the engine at this computer or its network
fn check_public_endpoints(options: &Map<String, Value>) -> Result<(), String> {
    if let Some(url) = text_setting(options, "doh-url")?.filter(|url| !url.is_empty()) {
        let parsed = url::Url::parse(url).map_err(|e| format!("Invalid doh-url: {e}"))?;
        if parsed.scheme() != "https" || !risuko_bt::webseed::is_allowed_webseed_url(&parsed) {
            return Err("doh-url must be a public https:// endpoint".into());
        }
    }
    if let Some(list) = text_setting(options, "doh-bootstrap")? {
        for entry in entries(list, &[',', ' ', '\t', '\r', '\n']) {
            let ip: IpAddr = entry
                .parse()
                .map_err(|_| format!("Invalid doh-bootstrap IP entry: {entry}"))?;
            if !risuko_bt::webseed::is_allowed_destination(ip) {
                return Err(format!("doh-bootstrap entry must be a public IP: {entry}"));
            }
        }
    }
    if let Some(list) = text_setting(options, "ed2k-server")? {
        for entry in entries(list, &[',', '\r', '\n']) {
            let parsed = url::Url::parse(&format!("http://{entry}"))
                .map_err(|_| format!("Invalid ed2k-server entry: {entry}"))?;
            if !risuko_bt::webseed::is_allowed_webseed_url(&parsed) {
                return Err(format!("ed2k-server entry must be a public host: {entry}"));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn kept(options: Value) -> Vec<String> {
        sanitized(&[options], 0).keys().cloned().collect()
    }

    #[test]
    fn respelled_completion_script_keys_are_dropped() {
        let options = json!({
            "dir": "/tmp",
            "out": "a.bin",
            "risuko-cookie-host": "example.com",
            "risuko-completion-script-enabled": true,
            "risuko_completion_script_command": "sh",
            "Risuko-Completion-Script-Args": "{path}",
            "RISUKO-COMPLETION-SCRIPT-ENABLED": "true",
            "risuko completion script timeout ms": "1000",
            "risuko.completion.script.command": "sh",
            "risukoCompletionScriptCommand": "sh",
            "risuko-completion'script-command": "sh",
            "r\u{00ed}suko-completion-script-command": "sh",
            "risuko-completion-script-command\u{200b}": "sh",
        });
        assert_eq!(kept(options), ["dir", "out", "risuko-cookie-host"]);
    }

    #[test]
    fn usenet_provider_lists_are_dropped_but_usenet_settings_stay() {
        for spelling in [
            "usenet-profiles",
            "usenetProfiles",
            "usenet_profiles",
            "USENET-PROFILES",
        ] {
            let mut options = Map::from_iter([("dir".to_string(), json!("/tmp"))]);
            options.insert(spelling.into(), json!([{"id": "a"}]));
            assert_eq!(kept(Value::Object(options)), ["dir"], "{spelling}");
        }
        let settings = json!({"usenet-archive-limits": "{}", "usenet-cleanup-mode": "all"});
        assert_eq!(kept(settings).len(), 2);
    }
}
