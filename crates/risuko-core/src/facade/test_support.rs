use super::*;

pub(super) async fn core_open_to_websites(tmp: &tempfile::TempDir) -> (Arc<RisukoCore>, u16) {
    let core =
        RisukoCore::boot_with_paths(AppPaths::with_root(tmp.path().to_path_buf()), false).unwrap();
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let free_port = free.local_addr().unwrap().port();
    drop(free);
    let opened = json!({
        "rpc-secret": "",
        "rpc-allow-origin-all": true,
        "rpc-listen-port": free_port,
    });
    core.save_preference(opened, true).await.unwrap();
    (core, free_port)
}
