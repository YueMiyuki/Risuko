pub mod dispatch;
#[cfg(target_os = "android")]
pub mod jni_bridge;

#[cfg(any(target_os = "android", test))]
pub(crate) async fn ensure_warm_engine(
    core: &std::sync::Arc<risuko_core::RisukoCore>,
    opened: bool,
) -> Result<(), String> {
    if opened {
        core.release_resume().await
    } else if risuko_core::engine::get_manager().await.is_none() {
        core.hold_resume();
        core.start_engine().await
    } else {
        Ok(())
    }
}

#[cfg(test)]
pub(crate) static ENGINE_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;
    use risuko_core::paths::AppPaths;
    use risuko_core::RisukoCore;
    use serde_json::json;

    #[test]
    fn warm_init_restarts_stopped_engine_with_resume_held_when_not_opened() {
        let _guard = ENGINE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().expect("tempdir");
        let core =
            RisukoCore::boot_with_paths(AppPaths::with_root(tmp.path().to_path_buf()), false)
                .expect("boot core");
        let free = std::net::TcpListener::bind("127.0.0.1:0").expect("free port");
        let port = free.local_addr().expect("address").port();
        drop(free);

        core.runtime_handle().block_on(async {
            core.save_preference(
                json!({
                    "rpc-listen-port": port,
                    "resume-all-when-app-launched": true,
                }),
                true,
            )
            .await
            .expect("save prefs");
            core.start_engine().await.expect("initial start");

            let options = json!({
                "pause": "true",
                "dir": tmp.path().to_string_lossy(),
            });
            core.add_uri(
                vec!["http://127.0.0.1:1/a.bin".to_string()],
                None,
                Some(options),
            )
            .await
            .expect("add paused task");

            let paused_count = || async {
                let mgr = risuko_core::engine::get_manager().await.expect("manager");
                mgr.get_global_stat()
                    .await
                    .get("numPaused")
                    .and_then(|v| v.as_str()?.parse::<u64>().ok().or_else(|| v.as_u64()))
                    .unwrap_or(0)
            };
            assert_eq!(paused_count().await, 1);

            core.stop_engine().await.expect("stop");
            assert!(risuko_core::engine::get_manager().await.is_none());

            ensure_warm_engine(&core, false)
                .await
                .expect("alarm warm start");
            assert!(risuko_core::engine::get_manager().await.is_some());
            assert_eq!(paused_count().await, 1);

            ensure_warm_engine(&core, false)
                .await
                .expect("alarm while running");
            assert_eq!(paused_count().await, 1);

            ensure_warm_engine(&core, true).await.expect("opened warm");
            assert_eq!(paused_count().await, 0);

            let _ = core.stop_engine().await;
        });
    }
}
