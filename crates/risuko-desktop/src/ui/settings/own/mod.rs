mod account;
mod category_folders;
mod download_folder;
mod engine_overrides;
mod font;
mod layout_preset;
mod parts;
mod protocols;
mod proxy;
mod reset;
mod routing_rules;
mod rpc_link;
mod saved_cookies;
mod saved_logins;
mod script;
mod sinks;
mod slsk_password;
mod sync_categories;
mod theme;
mod trackers;
mod updates;
mod upload_jobs;
mod upload_rules;
mod usenet_limits;
mod usenet_profiles;
mod user_agent;

use gpui_kit::{AnyView, App, AppContext as _, Context, Render, Window};
use risuko_core::settings::{Own, Setting};

fn made<V: Render>(
    new: fn(&'static Setting, &mut Window, &mut Context<V>) -> V,
    setting: &'static Setting,
    window: &mut Window,
    cx: &mut App,
) -> AnyView {
    cx.new(|cx| new(setting, window, cx)).into()
}

pub fn view(own: Own, setting: &'static Setting, window: &mut Window, cx: &mut App) -> AnyView {
    match own {
        Own::Updates => made(updates::Updates::new, setting, window, cx),
        Own::Theme => made(theme::Theme::new, setting, window, cx),
        Own::LayoutPreset => made(layout_preset::LayoutPresetPicker::new, setting, window, cx),
        Own::Font => made(font::Font::new, setting, window, cx),
        Own::DownloadFolder => made(download_folder::DownloadFolder::new, setting, window, cx),
        Own::CategoryFolders => made(category_folders::CategoryFolders::new, setting, window, cx),
        Own::RoutingRules => made(routing_rules::RoutingRules::new, setting, window, cx),
        Own::Script => made(script::Script::new, setting, window, cx),
        Own::Proxy => made(proxy::Proxy::new, setting, window, cx),
        Own::UserAgent => made(user_agent::UserAgent::new, setting, window, cx),
        Own::SavedCookies => made(saved_cookies::SavedCookies::new, setting, window, cx),
        Own::SavedLogins => made(saved_logins::SavedLogins::new, setting, window, cx),
        Own::Trackers => made(trackers::Trackers::new, setting, window, cx),
        Own::SlskPassword => made(slsk_password::SlskPassword::new, setting, window, cx),
        Own::UsenetProfiles => made(usenet_profiles::UsenetProfiles::new, setting, window, cx),
        Own::UsenetLimits => made(usenet_limits::UsenetLimits::new, setting, window, cx),
        Own::Sinks => made(sinks::Sinks::new, setting, window, cx),
        Own::UploadRules => made(upload_rules::UploadRules::new, setting, window, cx),
        Own::UploadJobs => made(upload_jobs::UploadJobs::new, setting, window, cx),
        Own::Account => made(account::Account::new, setting, window, cx),
        Own::SyncCategories => made(sync_categories::SyncCategories::new, setting, window, cx),
        Own::RpcLink => made(rpc_link::RpcLink::new, setting, window, cx),
        Own::Protocols => made(protocols::Protocols::new, setting, window, cx),
        Own::EngineOverrides => made(engine_overrides::EngineOverrides::new, setting, window, cx),
        Own::Reset => made(reset::Reset::new, setting, window, cx),
    }
}
