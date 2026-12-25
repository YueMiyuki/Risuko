use super::*;
use futures_util::future::BoxFuture;

#[derive(Default)]
pub(super) struct MediaRunner {
    report: Arc<media::MediaReport>,
}

impl Runner for MediaRunner {
    fn label(&self) -> &'static str {
        "media"
    }

    fn run(self: Arc<Self>, job: Job) -> BoxFuture<'static, Ended> {
        Box::pin(async move { Ok(media::run_media_download(&job, &self.report).await?) })
    }

    fn show(&self, job: &Job, task: &mut DownloadTask) {
        show_numbers(&job.progress, task);
        // Kept across a pause: yt-dlp does not report the part again when it resumes
        task.missing_parts |= self.report.missing_parts.load(Ordering::Relaxed);
        let destination = self.report.destination.lock().clone();
        if let Some(file) = task.files.first_mut().filter(|_| !destination.is_empty()) {
            file.path = destination;
        }
        show_file(job, task);
    }

    fn complete(&self, task: &mut DownloadTask, path: &Path) {
        // yt-dlp only estimates the size of a stream
        if let Some(file) = std::fs::metadata(path).ok().filter(|file| file.is_file()) {
            task.completed_length = file.len();
            task.total_length = file.len();
        }
        task.files = single_file(task, path);
    }
}

pub(super) struct HlsRunner;

impl Runner for HlsRunner {
    fn label(&self) -> &'static str {
        "m3u8"
    }

    fn run(self: Arc<Self>, job: Job) -> BoxFuture<'static, Ended> {
        Box::pin(async move { Ok(crate::engine::m3u8::run_m3u8_download(&job).await?) })
    }
}
