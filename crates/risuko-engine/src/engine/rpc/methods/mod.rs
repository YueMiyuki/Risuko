mod add;
mod slsk;
mod system;
mod tasks;

use serde_json::{Map, Value};

use super::protocol::{self, Body, Reply, RpcError};
use super::{pbh, Listener, RpcState};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Needs {
    Read,
    Change,
    // The App ones are also closed to websites that call without a secret
    AppRead,
    AppChange,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Call {
    AddUri,
    AddMedia,
    AddTorrent,
    AddMetalink,
    AddNzb,
    AddEd2k,
    Remove,
    Pause,
    PauseAll,
    Unpause,
    UnpauseAll,
    TellStatus,
    TellActive,
    TellWaiting,
    TellStopped,
    GetGlobalStat,
    ChangeOption,
    UpdateTask,
    ChangeGlobalOption,
    GetOption,
    GetGlobalOption,
    ChangePosition,
    GetPeers,
    SetBtPeerBlocklist,
    GetUris,
    GetFiles,
    GetServers,
    GetSessionInfo,
    Shutdown,
    ForceShutdown,
    SaveSession,
    PurgeDownloadResult,
    RemoveDownloadResult,
    GetVersion,
    ListRoutingRules,
    AddRoutingRule,
    UpdateRoutingRule,
    RemoveRoutingRule,
    ResolveRouting,
    SlskStatus,
    SlskSearch,
    SlskSearchStart,
    SlskSearchPoll,
    SlskSearchStop,
    SlskDownloadFiles,
    SlskBrowse,
    AddSlsk,
    SlskDownloadFolder,
    SlskCancelUpload,
    Multicall,
    ListMethods,
    ListNotifications,
}

pub(super) struct Method {
    pub(super) name: &'static str,
    pub(super) call: Call,
    pub(super) needs: Needs,
}

const fn method(name: &'static str, call: Call, needs: Needs) -> Method {
    Method { name, call, needs }
}

use Needs::{AppChange, AppRead, Change, Read};

// system.listMethods answers in this order
#[rustfmt::skip]
pub(super) const METHODS: &[Method] = &[
    method("risuko.addUri", Call::AddUri, Change),
    method("risuko.addMedia", Call::AddMedia, Change),
    method("risuko.addTorrent", Call::AddTorrent, Change),
    method("risuko.addMetalink", Call::AddMetalink, Change),
    method("risuko.addNzb", Call::AddNzb, Change),
    method("risuko.addEd2k", Call::AddEd2k, Change),
    method("risuko.remove", Call::Remove, Change),
    method("risuko.forceRemove", Call::Remove, Change),
    method("risuko.pause", Call::Pause, Change),
    method("risuko.forcePause", Call::Pause, Change),
    method("risuko.pauseAll", Call::PauseAll, Change),
    method("risuko.forcePauseAll", Call::PauseAll, Change),
    method("risuko.unpause", Call::Unpause, Change),
    method("risuko.unpauseAll", Call::UnpauseAll, Change),
    method("risuko.tellStatus", Call::TellStatus, Read),
    method("risuko.tellActive", Call::TellActive, Read),
    method("risuko.tellWaiting", Call::TellWaiting, Read),
    method("risuko.tellStopped", Call::TellStopped, Read),
    method("risuko.getGlobalStat", Call::GetGlobalStat, Read),
    method("risuko.changeOption", Call::ChangeOption, Change),
    method("risuko.updateTask", Call::UpdateTask, Change),
    method("risuko.changeGlobalOption", Call::ChangeGlobalOption, Change),
    method("risuko.getOption", Call::GetOption, Read),
    method("risuko.getGlobalOption", Call::GetGlobalOption, Read),
    method("risuko.changePosition", Call::ChangePosition, Change),
    method("risuko.getPeers", Call::GetPeers, Read),
    method("risuko.setBtPeerBlocklist", Call::SetBtPeerBlocklist, AppChange),
    method("risuko.getUris", Call::GetUris, Read),
    method("risuko.getFiles", Call::GetFiles, Read),
    method("risuko.getServers", Call::GetServers, Read),
    method("risuko.getSessionInfo", Call::GetSessionInfo, Read),
    method("risuko.shutdown", Call::Shutdown, AppChange),
    method("risuko.forceShutdown", Call::ForceShutdown, AppChange),
    method("risuko.saveSession", Call::SaveSession, Change),
    method("risuko.purgeDownloadResult", Call::PurgeDownloadResult, Change),
    method("risuko.removeDownloadResult", Call::RemoveDownloadResult, Change),
    method("risuko.getVersion", Call::GetVersion, Read),
    method("risuko.listRoutingRules", Call::ListRoutingRules, Read),
    method("risuko.addRoutingRule", Call::AddRoutingRule, AppChange),
    method("risuko.updateRoutingRule", Call::UpdateRoutingRule, AppChange),
    method("risuko.removeRoutingRule", Call::RemoveRoutingRule, AppChange),
    method("risuko.resolveRouting", Call::ResolveRouting, Read),
    method("risuko.slskStatus", Call::SlskStatus, AppRead),
    method("risuko.slskSearch", Call::SlskSearch, AppChange),
    method("risuko.slskSearchStart", Call::SlskSearchStart, AppChange),
    method("risuko.slskSearchPoll", Call::SlskSearchPoll, AppChange),
    method("risuko.slskSearchStop", Call::SlskSearchStop, AppChange),
    method("risuko.slskDownloadFiles", Call::SlskDownloadFiles, AppChange),
    method("risuko.slskBrowse", Call::SlskBrowse, AppChange),
    method("risuko.addSlsk", Call::AddSlsk, AppChange),
    method("risuko.slskDownloadFolder", Call::SlskDownloadFolder, AppChange),
    method("risuko.slskCancelUpload", Call::SlskCancelUpload, AppChange),
    method(protocol::MULTICALL, Call::Multicall, Change),
    method("system.listMethods", Call::ListMethods, Read),
    method("system.listNotifications", Call::ListNotifications, Read),
];

const NOTIFICATIONS: [&str; 6] = [
    "onDownloadStart",
    "onDownloadPause",
    "onDownloadStop",
    "onDownloadComplete",
    "onDownloadError",
    "onBtDownloadComplete",
];

pub(super) fn find(name: &str) -> Option<&'static Method> {
    METHODS.iter().find(|method| method.name == name)
}

pub(super) struct Params(pub(super) Vec<Value>);

impl Params {
    fn get(&self, index: usize) -> Option<&Value> {
        self.0.get(index)
    }

    fn str(&self, index: usize) -> Option<&str> {
        self.get(index)?.as_str()
    }

    fn text(&self, index: usize) -> &str {
        self.str(index).unwrap_or_default()
    }

    fn u64(&self, index: usize) -> Option<u64> {
        self.get(index)?.as_u64()
    }

    fn i64(&self, index: usize) -> Option<i64> {
        self.get(index)?.as_i64()
    }

    fn strings(&self, index: usize) -> Vec<String> {
        strings(self.get(index).and_then(Value::as_array))
    }

    fn object(&self, index: usize) -> Option<&Map<String, Value>> {
        self.get(index)?.as_object()
    }

    fn require_str(&self, index: usize, missing: &str) -> Result<&str, RpcError> {
        self.str(index).ok_or_else(|| RpcError::failed(missing))
    }

    async fn gid(&self, state: &RpcState) -> Result<String, RpcError> {
        let prefix = self.require_str(0, "GID required")?;
        Ok(state.manager.resolve_gid(prefix).await?)
    }
}

fn strings(items: Option<&Vec<Value>>) -> Vec<String> {
    items
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect()
}

fn ok() -> Reply {
    Ok(Value::String("OK".into()))
}

fn list_names(names: impl Iterator<Item = &'static str>) -> Value {
    let both = |name: &'static str| {
        let alias = name
            .strip_prefix("risuko.")
            .map(|rest| format!("aria2.{rest}"));
        alias.into_iter().chain([name.to_string()])
    };
    names.flat_map(both).map(Value::String).collect()
}

fn notifications() -> Value {
    NOTIFICATIONS
        .iter()
        .flat_map(|name| [format!("aria2.{name}"), format!("risuko.{name}")])
        .map(Value::String)
        .collect()
}

pub(super) async fn call(state: &RpcState, call: Call, params: Params) -> Result<Body, RpcError> {
    let reply = match call {
        Call::AddUri => add::uri(state, params).await,
        Call::AddMedia => add::media(state, params).await,
        Call::AddTorrent => add::torrent(state, params).await,
        Call::AddMetalink => add::metalink(state, params).await,
        Call::AddNzb => add::nzb(state, params).await,
        Call::AddEd2k => add::ed2k(state, params).await,
        Call::Remove => tasks::remove(state, params).await,
        Call::Pause => tasks::pause(state, params).await,
        Call::PauseAll => tasks::pause_all(state).await,
        Call::Unpause => tasks::unpause(state, params).await,
        Call::UnpauseAll => tasks::unpause_all(state).await,
        Call::TellStatus => return tasks::tell_status(state, params).await,
        Call::TellActive => return tasks::tell_active(state, params).await,
        Call::TellWaiting => return tasks::tell_waiting(state, params).await,
        Call::TellStopped => return tasks::tell_stopped(state, params).await,
        Call::GetGlobalStat => Ok(state.manager.get_global_stat().await),
        Call::ChangeOption => tasks::change_option(state, params).await,
        Call::UpdateTask => tasks::update(state, params).await,
        Call::ChangeGlobalOption => system::change_options(state, params).await,
        Call::GetOption => tasks::options(state, params).await,
        Call::GetGlobalOption => system::options(state).await,
        Call::ChangePosition => tasks::change_position(state, params).await,
        Call::GetPeers => tasks::peers(state, params).await,
        Call::SetBtPeerBlocklist => system::set_peer_blocklist(state, params).await,
        Call::GetUris => tasks::uris(state, params).await,
        Call::GetFiles => tasks::files(state, params).await,
        Call::GetServers => tasks::servers(state, params).await,
        Call::GetSessionInfo => system::session_info(state),
        Call::Shutdown => system::shutdown(state).await,
        Call::ForceShutdown => system::force_shutdown(state).await,
        Call::SaveSession => system::save_session(state).await,
        Call::PurgeDownloadResult => tasks::purge_results(state).await,
        Call::RemoveDownloadResult => tasks::remove_result(state, params).await,
        Call::GetVersion => Ok(system::version(state)),
        Call::ListRoutingRules => system::routing_rules(state).await,
        Call::AddRoutingRule => system::add_routing_rule(state, params).await,
        Call::UpdateRoutingRule => system::update_routing_rule(state, params).await,
        Call::RemoveRoutingRule => system::remove_routing_rule(state, params).await,
        Call::ResolveRouting => system::resolve_routing(state, params).await,
        Call::SlskStatus => Ok(state.manager.slsk_status().await),
        Call::SlskSearch => slsk::search(state, params).await,
        Call::SlskSearchStart => slsk::search_start(state, params).await,
        Call::SlskSearchPoll => slsk::search_poll(state, params),
        Call::SlskSearchStop => slsk::search_stop(state, params),
        Call::SlskDownloadFiles => slsk::download_files(state, params).await,
        Call::SlskBrowse => slsk::browse(state, params).await,
        Call::AddSlsk => slsk::add(state, params).await,
        Call::SlskDownloadFolder => slsk::download_folder(state, params).await,
        Call::SlskCancelUpload => slsk::cancel_upload(state, params).await,
        Call::Multicall => return Ok(Box::pin(protocol::multicall(state, params.0)).await),
        Call::ListMethods => Ok(match state.listener {
            Listener::Standard => list_names(METHODS.iter().map(|m| m.name)),
            Listener::PeerBanHelper => list_names(pbh::method_names()),
        }),
        Call::ListNotifications => Ok(notifications()),
    };
    reply.map(Body::Value)
}
