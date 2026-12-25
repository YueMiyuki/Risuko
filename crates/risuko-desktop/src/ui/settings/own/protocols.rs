use std::collections::BTreeMap;

use gpui_kit::component::Disableable as _;
use gpui_kit::{
    App, AppContext as _, Context, IntoElement, ParentElement as _, Render, SharedString, Window,
};
use risuko_core::settings::Setting;

use crate::shell::protocol_handlers::{self, DefaultProtocolClients, PROTOCOL_GROUPS};
use crate::ui::kit::{switch, toast, Group, Row};
use crate::ui::settings::change_one;
use crate::ui::shared::{prefs, tr};

// The link types that the user turned off, applied again after an installer claims them
const TURNED_OFF: &str = "default-client-off";

pub struct Protocols {
    is_supported: bool,
    // Empty until the system has answered
    defaults: BTreeMap<String, bool>,
    // Changes to the system's file run one after the other
    is_changing: bool,
}

impl Protocols {
    pub fn new(_: &'static Setting, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            is_supported: DefaultProtocolClients::unqueried().supported,
            defaults: BTreeMap::new(),
            is_changing: false,
        };
        view.query(window, cx);
        view
    }

    fn query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_supported {
            return;
        }
        let asked = cx.background_spawn(async { protocol_handlers::query_default_clients() });
        cx.spawn_in(window, async move |view, cx| {
            let found = asked.await;
            let _ = view.update(cx, |view, cx| {
                view.defaults = found.groups;
                view.is_changing = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn turn(&mut self, group: &'static str, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.is_changing = true;
        cx.notify();
        let changed =
            cx.background_spawn(async move { protocol_handlers::set_default_client(group, on) });
        cx.spawn_in(window, async move |view, cx| {
            let changed = changed.await;
            // Also when the user has left, or an installer would claim the type again
            if changed.is_ok() {
                let _ = cx.update(|_, cx| remember(group, on, cx));
            }
            let _ = view.update_in(cx, |view, window, cx| match changed {
                Ok(now) => {
                    view.defaults = now.groups;
                    view.is_changing = false;
                    cx.notify();
                }
                Err(err) => {
                    let key = if err.starts_with("preferences.") {
                        err.as_str()
                    } else {
                        "preferences.protocols-change-failed"
                    };
                    toast::error(tr(key, cx), window, cx);
                    view.query(window, cx);
                }
            });
        })
        .detach();
    }
}

fn remember(group: &str, on: bool, cx: &mut App) {
    let mut off = prefs(cx).list(TURNED_OFF);
    off.retain(|other| other != group);
    if !on {
        off.push(group.to_string());
    }
    change_one(TURNED_OFF, off, cx);
}

impl Render for Protocols {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.is_supported {
            let elsewhere = tr("preferences.protocols-unsupported", cx);
            return Group::new().child(Row::new(elsewhere));
        }
        let rows = PROTOCOL_GROUPS.map(|(group, _)| {
            let label = tr(&format!("preferences.protocols-{group}"), cx);
            let view = cx.weak_entity();
            let found = self.defaults.get(group).copied();
            let control = switch(
                SharedString::from(format!("protocol-{group}")),
                found == Some(true),
                label.clone(),
                move |on, window, cx| {
                    let _ = view.update(cx, |view, cx| view.turn(group, on, window, cx));
                },
            );
            let waits = found.is_none() || self.is_changing;
            Row::new(label).control(control.disabled(waits))
        });
        Group::new().children(rows)
    }
}
