use std::collections::HashSet;

use gpui_kit::component::native_menu::NativeMenu;
use gpui_kit::{Action, Context, Pixels, Point, Window};

use super::model::{base_name, parent_folder};
use super::results::SortKey;
use super::transfers::UploadSort;
use super::SoulseekPage;
use crate::ui::kit::toast;
use crate::ui::shared::{i18n, tr, AskCore as _};
use crate::ui::system;

#[derive(Debug, Clone, PartialEq, Action)]
#[action(namespace = soulseek, no_json)]
pub enum Act {
    DownloadChosen,
    DownloadFile {
        user: String,
        path: String,
        size: u64,
    },
    DownloadFolder {
        user: String,
        folder: String,
    },
    Browse(String),
    CopyLink {
        user: String,
        path: String,
        size: u64,
    },
    CopyPath(String),
    SortResults(SortKey),
    SortUploads(UploadSort),
}

pub enum Target {
    File {
        user: String,
        path: String,
        size: u64,
    },
    Folder {
        user: String,
        folder: String,
    },
    User(String),
}

#[derive(Debug, Clone, Copy)]
pub enum Source {
    Row,
    Search(u64),
    Library(u64),
}

pub struct Batch {
    pub user: String,
    pub files: Vec<(String, u64)>,
    pub ids: Vec<usize>,
}

impl SoulseekPage {
    pub(super) fn run(&mut self, act: Act, window: &mut Window, cx: &mut Context<Self>) {
        match act {
            Act::DownloadChosen => self.download_chosen(window, cx),
            Act::DownloadFile { user, path, size } => {
                self.download_file(user, path, size, window, cx);
            }
            Act::DownloadFolder { user, folder } => {
                self.download_folder(user, folder, window, cx);
            }
            Act::Browse(user) => self.browse(&user, window, cx),
            Act::CopyLink { user, path, size } => {
                let link = risuko_core::slsk_ops::link(&user, &path, Some(size));
                system::copy(link, "app.soulseek-copied", window, cx);
            }
            Act::CopyPath(path) => system::copy(path, "app.soulseek-copied", window, cx),
            Act::SortResults(sort) => self.sort_results(sort, cx),
            Act::SortUploads(sort) => self.sort_uploads(sort, cx),
        }
    }

    pub(super) fn show_menu(
        &self,
        target: Target,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let t = i18n(cx);
        let item = |menu: NativeMenu, key: &str, act: Act| menu.menu(t.t(key), Box::new(act));
        let browse = |menu, user| item(menu, "app.soulseek-menu-browse", Act::Browse(user));
        let copy_path = |menu, path| item(menu, "app.soulseek-menu-copy-path", Act::CopyPath(path));
        let whole = |menu, user, folder| {
            let act = Act::DownloadFolder { user, folder };
            item(menu, "app.soulseek-download-folder", act)
        };
        let mut menu = NativeMenu::new();
        match target {
            Target::File { user, path, size } => {
                let chosen = self.chosen_count();
                if chosen > 1 {
                    let count = chosen.to_string();
                    let label = t.t_args("app.soulseek-download-selected", &[("count", &count)]);
                    menu = menu.menu(label, Box::new(Act::DownloadChosen));
                }
                let download = Act::DownloadFile {
                    user: user.clone(),
                    path: path.clone(),
                    size,
                };
                menu = item(menu, "app.soulseek-download", download);
                menu = whole(menu, user.clone(), parent_folder(&path).to_string());
                menu = browse(menu, user.clone());
                let link = Act::CopyLink {
                    user,
                    path: path.clone(),
                    size,
                };
                menu = item(menu, "app.soulseek-menu-copy-link", link);
                menu = copy_path(menu, path);
            }
            Target::Folder { user, folder } => {
                menu = whole(menu, user.clone(), folder.clone());
                menu = browse(menu, user);
                menu = copy_path(menu, folder);
            }
            Target::User(user) => menu = browse(menu, user),
        }
        cx.notify();
        window.defer(cx, move |window, cx| menu.show(at, window, cx));
    }

    pub(super) fn download_file(
        &mut self,
        user: String,
        path: String,
        size: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let batch = Batch {
            user,
            files: vec![(path, size)],
            ids: Vec::new(),
        };
        self.download(vec![batch], None, Source::Row, window, cx);
    }

    pub(super) fn download(
        &mut self,
        batches: Vec<Batch>,
        folder: Option<String>,
        source: Source,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let single = match batches.as_slice() {
            [batch] if batch.files.len() == 1 => {
                batch.files.first().map(|f| base_name(&f.0).to_string())
            }
            _ => None,
        };
        if batches.is_empty() {
            return;
        }
        cx.ask(
            window,
            move |core| async move {
                let (mut count, mut done, mut error) = (0, HashSet::new(), None);
                for batch in batches {
                    let folder = folder.as_deref();
                    match core
                        .slsk_download_files(&batch.user, batch.files, folder)
                        .await
                    {
                        Ok(added) => {
                            count += added;
                            done.extend(batch.ids);
                        }
                        Err(failed) => error = Some(failed),
                    }
                }
                (count, done, error)
            },
            move |page, (count, done, error), window, cx| {
                if count > 0 {
                    page.unchoose(source, &done);
                    let t = i18n(cx);
                    let message = match single {
                        Some(name) if count == 1 => {
                            t.t_args("app.soulseek-added", &[("name", &name)])
                        }
                        _ => t.t_args(
                            "app.soulseek-folder-added",
                            &[("count", &count.to_string())],
                        ),
                    };
                    toast::success(message, window, cx);
                    page.ask_status(window, cx);
                    cx.notify();
                }
                if let Some(error) = error {
                    toast::error(error, window, cx);
                }
            },
        );
    }

    // A browsed list has the files already, otherwise the engine asks the user for the folder
    pub(super) fn download_folder(
        &mut self,
        user: String,
        folder: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(library) = self.browse.library_of(&user) {
            let files: Vec<_> = library
                .subtree(&folder)
                .map(|file| (file.path.clone(), file.size))
                .collect();
            if files.is_empty() {
                toast::info(tr("app.soulseek-folder-empty", cx), window, cx);
                return;
            }
            let batch = Batch {
                user,
                files,
                ids: Vec::new(),
            };
            self.download(vec![batch], Some(folder), Source::Row, window, cx);
            return;
        }
        toast::info(tr("app.soulseek-folder-requesting", cx), window, cx);
        cx.try_ask(
            window,
            move |core| async move { core.slsk_download_folder(&user, &folder).await },
            |page, count: usize, window, cx| {
                let count = count.to_string();
                let message = i18n(cx).t_args("app.soulseek-folder-added", &[("count", &count)]);
                toast::success(message, window, cx);
                page.ask_status(window, cx);
            },
        );
    }
}
