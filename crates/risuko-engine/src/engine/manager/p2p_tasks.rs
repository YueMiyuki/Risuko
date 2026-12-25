use super::*;
use futures_util::future::BoxFuture;

pub(super) struct P2pRunner {
    pub(super) kind: TaskKind,
    pub(super) tasks: Arc<RevLock>,
    pub(super) slsk: Arc<crate::engine::slsk::SlskRuntime>,
}

impl Runner for P2pRunner {
    fn label(&self) -> &'static str {
        self.kind.as_str()
    }

    fn run(self: Arc<Self>, job: Job) -> BoxFuture<'static, Ended> {
        Box::pin(async move {
            let _claim =
                claim_legacy_part(&self.tasks, &job.gid, job.uri(), &job.dir, &job.cancel).await?;
            let ended = match self.kind {
                TaskKind::Adc => crate::engine::adc::run_adc_download(&job).await,
                TaskKind::Gnutella => crate::engine::gnutella::run_gnutella_download(&job).await,
                TaskKind::G2 => crate::engine::g2::run_g2_download(&job)
                    .await
                    .map_err(|error| error.to_string()),
                TaskKind::Slsk => self.slsk.download(&job).await,
                TaskKind::Http
                | TaskKind::Media
                | TaskKind::Torrent
                | TaskKind::Ed2k
                | TaskKind::M3u8
                | TaskKind::Ftp
                | TaskKind::Metalink
                | TaskKind::Usenet => Err("Unsupported protocol".to_string()),
            };
            Ok(ended?)
        })
    }

    fn complete(&self, task: &mut DownloadTask, path: &Path) {
        complete_under_new_name(task, path);
    }
}
