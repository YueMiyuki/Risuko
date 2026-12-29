use std::sync::Arc;

use super::*;

struct Dirs {
    own: tempfile::TempDir,
    old: tempfile::TempDir,
}

impl Dirs {
    fn new() -> Self {
        Self {
            own: tempfile::tempdir().unwrap(),
            old: tempfile::tempdir().unwrap(),
        }
    }

    fn file(&self) -> PathBuf {
        self.own.path().join(FILE_NAME)
    }

    fn legacy(&self) -> PathBuf {
        self.old.path().join(FILE_NAME)
    }

    async fn hosts(&self) -> KnownHosts {
        let hosts = KnownHosts::new(self.legacy(), self.legacy());
        hosts.use_dir(self.own.path()).await;
        hosts
    }
}

#[tokio::test]
async fn the_first_key_of_a_host_is_pinned_and_another_one_refused() {
    let dirs = Dirs::new();
    let hosts = dirs.hosts().await;
    assert!(hosts.accepts("a:22", "SHA256:one".into()).await);
    assert!(hosts.accepts("a:22", "SHA256:one".into()).await);
    assert!(!hosts.accepts("a:22", "SHA256:two".into()).await);
}

#[tokio::test]
async fn the_file_counts_as_it_is_now() {
    let dirs = Dirs::new();
    let hosts = dirs.hosts().await;
    assert!(hosts.accepts("a:22", "SHA256:one".into()).await);
    std::fs::write(dirs.file(), r#"{"b:22":"SHA256:theirs"}"#).unwrap();
    assert!(hosts.accepts("a:22", "SHA256:two".into()).await);
    assert!(!hosts.accepts("b:22", "SHA256:other".into()).await);
}

#[tokio::test]
async fn a_damaged_file_refuses_every_host_and_stays_as_it_is() {
    for legacy_only in [false, true] {
        let dirs = Dirs::new();
        let damaged = if legacy_only {
            dirs.legacy()
        } else {
            dirs.file()
        };
        std::fs::write(&damaged, r#"{"a:22":"#).unwrap();
        let hosts = dirs.hosts().await;
        assert!(!hosts.accepts("new:22", "SHA256:one".into()).await);
        assert_eq!(std::fs::read(&damaged).unwrap(), br#"{"a:22":"#);
        assert_eq!(dirs.file().exists(), !legacy_only);
    }
}

#[tokio::test]
async fn old_pins_move_over_unless_there_is_a_file_already() {
    let dirs = Dirs::new();
    std::fs::write(dirs.legacy(), r#"{"a:22":"SHA256:old"}"#).unwrap();
    let hosts = dirs.hosts().await;
    assert!(dirs.file().exists());
    assert!(!hosts.accepts("a:22", "SHA256:other".into()).await);

    std::fs::write(dirs.file(), r#"{"b:22":"SHA256:new"}"#).unwrap();
    hosts.use_dir(dirs.own.path()).await;
    assert!(hosts.accepts("a:22", "SHA256:other".into()).await);
}

#[tokio::test]
async fn first_connections_at_once_neither_lose_pins_nor_both_win() {
    let dirs = Dirs::new();
    let hosts = Arc::new(dirs.hosts().await);
    let pins = (0..8).map(|i| {
        let hosts = hosts.clone();
        tokio::spawn(async move { hosts.accepts(&format!("h{i}:22"), "SHA256:x".into()).await })
    });
    for pin in pins.collect::<Vec<_>>() {
        assert!(pin.await.unwrap());
    }
    let (first, second) = tokio::join!(
        hosts.accepts("race:22", "SHA256:real".into()),
        hosts.accepts("race:22", "SHA256:mitm".into()),
    );
    assert_ne!(first, second);
    assert_eq!(read(&dirs.file()).unwrap().unwrap().len(), 9);
}
