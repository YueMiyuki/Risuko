use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    point, px, size, AnyWindowHandle, App, AppContext as _, Bounds, ExternalPaths, FileDropEvent,
    Pixels, PlatformInput, TestAppContext, Window,
};
use risuko_core::paths::AppPaths;
use risuko_core::RisukoCore;
use serde_json::{json, Map, Value};

use super::kit::toast;
use crate::shell::{app_menu, events, windows, Outside};

// One engine runs per process
static ENGINE: Mutex<()> = Mutex::new(());

// The real main window with its own core and data folder, for tests
pub struct Stage<'a> {
    pub core: Arc<RisukoCore>,
    cx: &'a mut TestAppContext,
    window: AnyWindowHandle,
    dir: tempfile::TempDir,
    _engine: MutexGuard<'static, ()>,
}

impl<'a> Stage<'a> {
    pub fn new(prefs: &Value, width: f32, cx: &'a mut TestAppContext) -> Self {
        let engine = ENGINE.lock().unwrap_or_else(PoisonError::into_inner);
        let dir = tempfile::tempdir().expect("data folder");
        let paths = AppPaths::with_root(dir.path().to_path_buf());
        let core = RisukoCore::boot_with_paths(paths, false).expect("boot");
        let free = std::net::TcpListener::bind("127.0.0.1:0").expect("free port");
        let port = free.local_addr().expect("free port").port();
        drop(free);
        let mut patch = json!({ "legal-accepted": true, "rpc-listen-port": port });
        let given = prefs.as_object().cloned().unwrap_or_default();
        patch.as_object_mut().expect("object").extend(given);
        let saved = core.runtime_handle().block_on(async {
            core.save_preference(patch, true).await?;
            core.start_engine().await
        });
        saved.expect("start");
        cx.executor().allow_parking();
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(width), px(800.)));
        let window = cx.update(|cx| {
            crate::prepare_ui(core.clone(), cx);
            cx.set_reduce_motion(true);
            cx.set_global(Outside::new().0);
            app_menu::install(cx);
            events::listen(core.subscribe(), cx);
            windows::make_main(bounds, cx)
        });
        Self {
            core,
            cx,
            window: window.expect("window"),
            dir,
            _engine: engine,
        }
    }

    pub fn dir(&self) -> &std::path::Path {
        self.dir.path()
    }

    pub fn app<T>(&mut self, act: impl FnOnce(&mut App) -> T) -> T {
        self.cx.update(act)
    }

    pub fn draw<T>(&mut self, act: impl FnOnce(&mut Window, &mut App) -> T) -> T {
        self.cx.run_until_parked();
        let done = self.cx.update_window(self.window, |_, window, cx| {
            window.render_frame(cx);
            let done = act(window, cx);
            window.render_frame(cx);
            done
        });
        self.cx.run_until_parked();
        done.expect("open window")
    }

    pub fn find(&mut self, id: &str) -> Option<Bounds<Pixels>> {
        self.draw(|window, _| window.try_find(id.to_string()).map(|found| found.bounds()))
    }

    // The core answers from its own threads
    pub fn until(&mut self, what: &str, is_done: impl Fn(&mut Self) -> bool) {
        for _ in 0..400 {
            if is_done(self) {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let told = self.last_toast();
        panic!("waited too long for {what}, the last message was {told:?}");
    }

    pub fn wait_for(&mut self, id: &str) -> Bounds<Pixels> {
        self.until(id, |stage| stage.find(id).is_some());
        self.find(id).expect("element")
    }

    pub fn click(&mut self, id: &str) {
        self.wait_for(id);
        self.draw(|window, cx| window.click(id.to_string(), cx));
    }

    pub fn press(&mut self, key: &str) {
        self.draw(|window, cx| window.press(key, cx));
    }

    pub fn drop_file(&mut self, path: std::path::PathBuf) {
        let position = point(px(500.), px(300.));
        let paths = ExternalPaths([path].into_iter().collect());
        let entered = FileDropEvent::Entered { position, paths };
        for step in [entered, FileDropEvent::Submit { position }] {
            self.draw(|window, cx| window.dispatch_event(PlatformInput::FileDrop(step), cx));
        }
    }

    pub fn input(&mut self, text: &str) {
        self.draw(|window, cx| window.input(text, cx));
    }

    pub fn last_toast(&mut self) -> Option<(toast::Kind, String)> {
        let last = self.draw(|window, cx| toast::latest(window, cx));
        last.map(|(kind, text)| (kind, text.to_string()))
    }

    pub fn setting(&self, key: &str) -> Value {
        let all = self.core.get_config().unwrap_or_default();
        all.get(key).cloned().unwrap_or_default()
    }

    // Paused downloads from a server that is not there
    pub fn add_paused(&mut self, names: &[&str]) -> Vec<String> {
        let links = names
            .iter()
            .map(|name| format!("http://127.0.0.1:9/{name}"));
        let options = Map::from_iter([("pause".to_string(), Value::from("true"))]);
        let added =
            self.core
                .runtime_handle()
                .block_on(self.core.add_links(links.collect(), &[], options));
        added.expect("added")
    }
}
