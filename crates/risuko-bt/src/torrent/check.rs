use super::*;

pub(super) struct FileCheck {
    task: Option<tokio::task::JoinHandle<Prepared>>,
    pub(super) found: Option<mpsc::Receiver<Vec<u32>>>,
    hold: watch::Sender<bool>,
    selection: Arc<Mutex<Option<HashSet<usize>>>>,
}

pub(super) struct ScanInput {
    pub(super) verifier: PieceVerifier,
    pub(super) storage: Arc<FilesystemStorage>,
    pub(super) lengths: Lengths,
    pub(super) stats: Arc<Mutex<TorrentStats>>,
}

impl FileCheck {
    pub(super) fn new(only_files: Option<&[usize]>) -> Self {
        Self {
            task: None,
            found: None,
            hold: watch::channel(false).0,
            selection: Arc::new(Mutex::new(selected_file_set(only_files))),
        }
    }

    pub(super) fn is_running(&self) -> bool {
        self.found.is_some()
    }

    pub(super) fn set_held(&self, held: bool) {
        self.hold.send_replace(held);
    }

    pub(super) fn select(&self, only_files: Option<&[usize]>) {
        *self.selection.lock() = selected_file_set(only_files);
    }

    pub(super) fn start_first(
        &mut self,
        input: ScanInput,
        meta: Arc<TorrentMeta>,
        known: KnownFiles,
    ) {
        let (found, rx) = mpsc::channel(16);
        self.found = Some(rx);
        let selection = Arc::clone(&self.selection);
        let hold = self.hold.subscribe();
        self.task = Some(tokio::spawn(async move {
            // The torrent stays scanning until this closes, after the files are prepared
            let open = found.clone();
            let ScanInput {
                verifier,
                storage,
                lengths,
                stats,
            } = input;
            let mut complete = false;
            if storage.allows_existing_files() || storage.has_any_owned_files() {
                let known = known_pieces(&storage, &meta.info, &lengths, known).await;
                complete = known.len() == lengths.total_pieces() as usize;
                mark_pieces_found(&known, &found).await;
                if !complete && storage.has_existing_payload_files().await {
                    scan_existing_pieces(
                        &SCAN_BUDGET,
                        &verifier,
                        &storage,
                        &lengths,
                        &known,
                        hold.clone(),
                        &stats,
                        found,
                    )
                    .await;
                }
            }
            let prepared = prepare_files(&storage, &selection, complete, hold).await;
            drop(open);
            prepared
        }));
    }

    // Reads every piece again, without trusting anything known about the files
    pub(super) async fn restart(&mut self, input: ScanInput) {
        self.abort(&input.storage).await;
        input.storage.watch_files();
        let (found, rx) = mpsc::channel(16);
        self.found = Some(rx);
        let selection = Arc::clone(&self.selection);
        let hold = self.hold.subscribe();
        self.task = Some(tokio::spawn(async move {
            let open = found.clone();
            let ScanInput {
                verifier,
                storage,
                lengths,
                stats,
            } = input;
            scan_existing_pieces(
                &SCAN_BUDGET,
                &verifier,
                &storage,
                &lengths,
                &[],
                hold.clone(),
                &stats,
                found,
            )
            .await;
            let prepared = prepare_files(&storage, &selection, false, hold).await;
            drop(open);
            prepared
        }));
    }

    // Collects the finished task; None when the files were prepared for another selection
    pub(super) async fn finish(
        &mut self,
        storage: &Arc<FilesystemStorage>,
        only_files: Option<&[usize]>,
        only_empty: bool,
    ) -> Option<Option<Result<(), StorageError>>> {
        self.found = None;
        let prepared = match self.task.take() {
            Some(task) => task
                .await
                .map_err(|e| tracing::warn!("file check failed: {e}"))
                .ok(),
            None => None,
        };
        let Some((used, result)) = prepared else {
            return Some(None);
        };
        if used == selected_file_set(only_files) {
            return Some(Some(result));
        }
        let (open, rx) = mpsc::channel(1);
        self.found = Some(rx);
        let storage = Arc::clone(storage);
        let selection = Arc::clone(&self.selection);
        let hold = self.hold.subscribe();
        self.task = Some(tokio::spawn(async move {
            let prepared = prepare_files(&storage, &selection, only_empty, hold).await;
            drop(open);
            prepared
        }));
        None
    }

    pub(super) async fn abort(&mut self, storage: &FilesystemStorage) {
        if let Some(task) = self.task.take() {
            task.abort();
            let _ = task.await;
            storage.stop_preparing().await;
        }
    }
}
