use std::sync::Arc;

use gpui_kit::{
    point, px, size, AnyWindowHandle, App, AppContext as _, Bounds, Global, WindowBounds,
    WindowDecorations, WindowKind, WindowOptions,
};
use risuko_core::RisukoCore;

use crate::ui::clip_prompt_view::ClipPromptView;
use crate::ui::flyout_view::FlyoutView;
use crate::ui::workspace_view::WorkspaceView;

#[derive(Default)]
pub struct WindowRegistry {
    pub main: Option<AnyWindowHandle>,
    pub flyout: Option<AnyWindowHandle>,
    pub clip_prompt: Option<AnyWindowHandle>,
}

impl Global for WindowRegistry {}

pub fn open_or_focus_main(core: Arc<RisukoCore>, cx: &mut App) {
    if let Some(handle) = cx.try_global::<WindowRegistry>().and_then(|r| r.main) {
        let alive = cx
            .update_window(handle, |_, window, _| {
                window.activate_window();
            })
            .is_ok();
        if alive {
            let run_mode = core
                .get_config()
                .ok()
                .and_then(|c| c.get("run-mode").and_then(|v| v.as_i64()))
                .unwrap_or(1);
            super::os_services::set_macos_activation_policy(run_mode, true);
            return;
        }
    }

    let bounds = Bounds::centered(None, size(px(1120.), px(740.)), cx);
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(860.), px(560.))),
        titlebar: Some(gpui_kit::TitlebarOptions {
            title: Some("Risuko".into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(14.), px(14.))),
        }),
        ..Default::default()
    };

    if let Ok((handle, _)) = gpui_kit::open_window(opts, cx, |window, cx| {
        cx.new(|cx| WorkspaceView::new(core.clone(), window, cx))
    }) {
        if !cx.has_global::<WindowRegistry>() {
            cx.set_global(WindowRegistry::default());
        }
        cx.global_mut::<WindowRegistry>().main = Some(handle);
    }
}

pub fn toggle_flyout(core: Arc<RisukoCore>, cx: &mut App) {
    if let Some(handle) = cx.try_global::<WindowRegistry>().and_then(|r| r.flyout) {
        let closed = cx
            .update_window(handle, |_, window, _| {
                window.remove_window();
            })
            .is_ok();
        if let Some(reg) = cx.try_global::<WindowRegistry>() {
            let _ = reg;
        }
        if cx.has_global::<WindowRegistry>() {
            cx.global_mut::<WindowRegistry>().flyout = None;
        }
        if closed {
            return;
        }
    }

    let origin = super::tray::last_tray_anchor(cx)
        .map(|a| {
            point(
                px((a.x as f32 - 190.0).max(12.0)),
                px((a.y as f32 + a.height as f32 + 6.0).max(28.0)),
            )
        })
        .unwrap_or_else(|| point(px(800.), px(36.)));
    let bounds = Bounds::new(origin, size(px(396.), px(540.)));
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_decorations: Some(WindowDecorations::Client),
        kind: WindowKind::PopUp,
        titlebar: None,
        is_resizable: false,
        ..Default::default()
    };

    if let Ok((handle, _)) = gpui_kit::open_window(opts, cx, |window, cx| {
        cx.new(|cx| FlyoutView::new(core.clone(), window, cx))
    }) {
        if !cx.has_global::<WindowRegistry>() {
            cx.set_global(WindowRegistry::default());
        }
        cx.global_mut::<WindowRegistry>().flyout = Some(handle);
    }
}

pub fn close_flyout(cx: &mut App) {
    if let Some(handle) = cx.try_global::<WindowRegistry>().and_then(|r| r.flyout) {
        let _ = cx.update_window(handle, |_, window, _| {
            window.remove_window();
        });
        cx.global_mut::<WindowRegistry>().flyout = None;
    }
}

pub fn show_clip_prompt(core: Arc<RisukoCore>, uri: String, cx: &mut App) {
    close_clip_prompt(cx);
    let bounds = Bounds::centered(None, size(px(384.), px(156.)), cx);
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_decorations: Some(WindowDecorations::Client),
        kind: WindowKind::PopUp,
        titlebar: None,
        is_resizable: false,
        ..Default::default()
    };
    if let Ok((handle, _)) = gpui_kit::open_window(opts, cx, |window, cx| {
        cx.new(|cx| ClipPromptView::new(core.clone(), uri.clone(), window, cx))
    }) {
        if !cx.has_global::<WindowRegistry>() {
            cx.set_global(WindowRegistry::default());
        }
        cx.global_mut::<WindowRegistry>().clip_prompt = Some(handle);
    }
}

pub fn close_clip_prompt(cx: &mut App) {
    if let Some(handle) = cx
        .try_global::<WindowRegistry>()
        .and_then(|r| r.clip_prompt)
    {
        let _ = cx.update_window(handle, |_, window, _| {
            window.remove_window();
        });
        cx.global_mut::<WindowRegistry>().clip_prompt = None;
    }
}
