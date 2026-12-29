use std::time::{Duration, Instant};

use gpui_kit::{Context, Task, Window};

use super::Workspace;
use crate::shell::windows::release_spare_picture;

const QUIET: Duration = Duration::from_secs(2);

#[derive(Default)]
pub struct Rest {
    drawn: Option<Instant>,
    watch: Option<Task<()>>,
}

impl Workspace {
    // Gives memory back once nothing has been drawn for a while
    pub(super) fn drawn(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.rest.drawn = Some(Instant::now());
        if self.rest.watch.is_some() {
            return;
        }
        let watch = cx.spawn_in(window, async move |workspace, cx| loop {
            cx.background_executor().timer(QUIET).await;
            let is_quiet = workspace.update_in(cx, |workspace, window, _| {
                let drawn = workspace.rest.drawn;
                let is_quiet = drawn.is_none_or(|at| at.elapsed() >= QUIET);
                if is_quiet {
                    release_spare_picture(window);
                    workspace.rest.watch = None;
                }
                is_quiet
            });
            if is_quiet.unwrap_or(true) {
                return;
            }
        });
        self.rest.watch = Some(watch);
    }
}
