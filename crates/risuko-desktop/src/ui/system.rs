use std::path::{Path, PathBuf};

use gpui_kit::{App, ClipboardItem, PathPromptOptions, Window};

use super::kit::toast;
use super::shared::{core, i18n, tr};
use crate::shell::os_services;

pub fn copy(text: String, told: &str, window: &Window, cx: &mut App) {
    core(cx).mark_clipboard_self_write(text.clone());
    cx.write_to_clipboard(ClipboardItem::new_string(text));
    toast::success(tr(told, cx), window, cx);
}

pub fn in_background(
    work: impl FnOnce() -> Result<(), String> + Send + 'static,
    window: &Window,
    cx: &mut App,
) {
    let done = cx.background_executor().spawn(async move { work() });
    window
        .spawn(cx, async move |cx| {
            if let Err(err) = done.await {
                let _ = cx.update(|window, cx| toast::error(err, window, cx));
            }
        })
        .detach();
}

pub fn open_url(url: &str, window: &Window, cx: &mut App) {
    let url = url.to_string();
    let failed = tr("app.open-url-failed", cx);
    in_background(
        move || os_services::open_url(&url).map_err(|_| failed),
        window,
        cx,
    );
}

pub fn open_file(path: &str, name: &str, window: &Window, cx: &mut App) {
    let path = PathBuf::from(path.trim());
    let t = i18n(cx);
    toast::info(
        t.t_args("task.opening-task-message", &[("taskName", name)]),
        window,
        cx,
    );
    let missing = t.t("task.file-not-exist");
    in_background(
        move || {
            if !path.exists() {
                return Err(missing);
            }
            os_services::open_path(&path)
        },
        window,
        cx,
    );
}

pub fn open_log_folder(window: &Window, cx: &mut App) {
    let folder = core(cx).log_dir.clone();
    in_background(move || os_services::open_path(&folder), window, cx);
}

fn reveal_first(places: &[PathBuf]) -> bool {
    let can_show = |place: &&PathBuf| {
        place.is_absolute() && (place.exists() || place.parent().is_some_and(Path::exists))
    };
    let mut places = places.iter().filter(can_show);
    places.any(|place| os_services::reveal_in_folder(place).is_ok())
}

pub fn reveal(path: &str, folder: &str, window: &Window, cx: &mut App) {
    let places = [path, folder].map(|place| PathBuf::from(place.trim()));
    let missing = tr("task.file-not-exist", cx);
    in_background(
        move || match &places {
            [path, folder] if path == folder => os_services::open_path(folder).map_err(|_| missing),
            _ => reveal_first(&places).then_some(()).ok_or(missing),
        },
        window,
        cx,
    );
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    Folder,
    File,
    Files,
}

pub fn pick(
    what: Pick,
    window: &Window,
    cx: &mut App,
    then: impl FnOnce(Vec<PathBuf>, &mut Window, &mut App) + 'static,
) {
    let picked = cx.prompt_for_paths(PathPromptOptions {
        files: what != Pick::Folder,
        directories: what == Pick::Folder,
        multiple: what == Pick::Files,
        prompt: None,
    });
    window
        .spawn(cx, async move |cx| {
            let picked = picked.await;
            let _ = cx.update(|window, cx| match picked {
                Ok(Ok(Some(paths))) if !paths.is_empty() => then(paths, window, cx),
                Ok(Ok(_)) | Err(_) => {}
                Ok(Err(err)) => toast::error(err.to_string(), window, cx),
            });
        })
        .detach();
}
