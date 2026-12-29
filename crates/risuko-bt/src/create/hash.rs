use std::fs::File;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::SystemTime;

use risuko_util::sync::Mutex;
use sha1::{Digest, Sha1};

use super::super::core::hash::Id32;
use super::super::core::merkle::{blocks_root, piece_root, BLOCK_SIZE};
use super::super::core::metainfo::MetaVersion;
use super::collect::SourceFile;
use super::{padding_after, CreateError, Plan};

const MAX_HASH_THREADS: usize = 8;
const HASH_BYTES_IN_FLIGHT: usize = 64 * 1024 * 1024;

pub(super) struct Hashes {
    pub(super) v1_pieces: Vec<u8>,
    pub(super) files: Vec<FileHashes>,
}

pub(super) struct FileHashes {
    pub(super) v2_roots: Vec<Id32>,
    pub(super) modified: Option<SystemTime>,
}

pub(super) fn hash_threads() -> usize {
    std::thread::available_parallelism()
        .map_or(1, |n| n.get().saturating_sub(1))
        .clamp(1, MAX_HASH_THREADS)
}

// One reader, so that a file changed meanwhile is noticed, and `threads` hashers
pub(super) fn hash_files(
    plan: &Plan,
    version: MetaVersion,
    threads: usize,
    mut progress: impl FnMut(u64, u64),
    cancel: &AtomicBool,
) -> Result<Hashes, CreateError> {
    let blocks_per_piece = plan.piece_length / BLOCK_SIZE;
    let threads = threads.max(1);
    progress(0, plan.total_length);
    let (job_tx, job_rx) = mpsc::channel::<HashJob>();
    let (done_tx, done_rx) = mpsc::channel::<Hashed>();
    let job_rx = Mutex::new(job_rx);
    std::thread::scope(|scope| {
        for _ in 0..threads {
            let job_rx = &job_rx;
            let done_tx = done_tx.clone();
            scope.spawn(move || loop {
                let job = job_rx.lock().recv();
                let Ok(job) = job else { break };
                if done_tx.send(job.hash(blocks_per_piece)).is_err() {
                    break;
                }
            });
        }
        drop(done_tx);
        let piece_length = plan.piece_length as usize;
        let mut reading = Reading {
            piece_length,
            version,
            cancel,
            pipeline: Pipeline {
                jobs: job_tx,
                done: done_rx,
                limit: (HASH_BYTES_IN_FLIGHT / piece_length).clamp(1, 2 * threads),
                pending: 0,
                results: Vec::new(),
                spare: Vec::new(),
                hashed: 0,
                total: plan.total_length,
                progress: &mut progress,
            },
            stream: Vec::new(),
        };
        let mut read = Vec::with_capacity(plan.files.len());
        for (index, file) in plan.files.iter().enumerate() {
            let first = reading.pipeline.results.len();
            let is_last = index + 1 == plan.files.len();
            let modified = reading.file(file, is_last)?;
            read.push((first..reading.pipeline.results.len(), modified));
        }
        if !reading.stream.is_empty() {
            let stream = std::mem::take(&mut reading.stream);
            reading.pipeline.submit(HashJob::v1(stream));
        }
        let pieces = reading.pipeline.finish();
        Ok(Hashes {
            v1_pieces: pieces.iter().filter_map(|(v1, _)| *v1).flatten().collect(),
            files: read
                .into_iter()
                .map(|(jobs, modified)| FileHashes {
                    v2_roots: pieces[jobs].iter().filter_map(|(_, v2)| *v2).collect(),
                    modified,
                })
                .collect(),
        })
    })
}

struct Reading<'a, P> {
    piece_length: usize,
    version: MetaVersion,
    cancel: &'a AtomicBool,
    pipeline: Pipeline<'a, P>,
    // Data of a v1 only torrent runs on from file to file until it fills a piece
    stream: Vec<u8>,
}

impl<P: FnMut(u64, u64)> Reading<'_, P> {
    fn file(
        &mut self,
        file: &SourceFile,
        is_last: bool,
    ) -> Result<Option<SystemTime>, CreateError> {
        let io_err = |source| CreateError::Io {
            path: file.path.clone(),
            source,
        };
        let has_v2 = self.version.has_v2();
        let mut reader = File::open(&file.path).map_err(io_err)?;
        let modified = reader.metadata().and_then(|m| m.modified()).ok();
        let small = file.length <= self.piece_length as u64;
        let pad = match self.version == MetaVersion::Hybrid && !is_last {
            true => padding_after(file.length, self.piece_length as u32),
            false => 0,
        };
        let mut remaining = file.length;
        while remaining > 0 {
            if self.cancel.load(Ordering::Relaxed) {
                return Err(CreateError::Cancelled);
            }
            let mut buf = if has_v2 {
                self.pipeline.buffer()
            } else {
                std::mem::take(&mut self.stream)
            };
            let start = buf.len();
            let want = remaining.min((self.piece_length - start) as u64) as usize;
            buf.resize(start + want, 0);
            reader.read_exact(&mut buf[start..]).map_err(|e| {
                if e.kind() == std::io::ErrorKind::UnexpectedEof {
                    CreateError::Changed(file.path.clone())
                } else {
                    io_err(e)
                }
            })?;
            remaining -= want as u64;
            if has_v2 {
                self.pipeline.submit(HashJob {
                    seq: 0,
                    data: buf,
                    v1: self.version.has_v1(),
                    v1_pad: if remaining == 0 { pad } else { 0 },
                    v2: Some(small),
                });
            } else if buf.len() == self.piece_length {
                self.pipeline.submit(HashJob::v1(buf));
                self.stream = self.pipeline.buffer();
            } else {
                self.stream = buf;
            }
        }
        if reader.read(&mut [0u8; 1]).map_err(io_err)? != 0
            || reader.metadata().and_then(|m| m.modified()).ok() != modified
        {
            return Err(CreateError::Changed(file.path.clone()));
        }
        Ok(modified)
    }
}

struct HashJob {
    seq: usize,
    data: Vec<u8>,
    v1: bool,
    v1_pad: u64,
    v2: Option<bool>,
}

type PieceHashes = (Option<[u8; 20]>, Option<Id32>);

struct Hashed {
    seq: usize,
    hashes: PieceHashes,
    data: Vec<u8>,
}

impl HashJob {
    fn v1(data: Vec<u8>) -> Self {
        Self {
            seq: 0,
            data,
            v1: true,
            v1_pad: 0,
            v2: None,
        }
    }

    fn hash(self, blocks_per_piece: u32) -> Hashed {
        let v1 = self.v1.then(|| {
            let mut hasher = Sha1::new();
            hasher.update(&self.data);
            let zeros = [0u8; 16 * 1024];
            let mut pad = self.v1_pad;
            while pad > 0 {
                let take = pad.min(zeros.len() as u64) as usize;
                hasher.update(&zeros[..take]);
                pad -= take as u64;
            }
            hasher.finalize().into()
        });
        let v2 = self.v2.map(|small| {
            if small {
                blocks_root(&self.data)
            } else {
                piece_root(&self.data, blocks_per_piece)
            }
        });
        Hashed {
            seq: self.seq,
            hashes: (v1, v2),
            data: self.data,
        }
    }
}

struct Pipeline<'p, P> {
    jobs: mpsc::Sender<HashJob>,
    done: mpsc::Receiver<Hashed>,
    limit: usize,
    pending: usize,
    results: Vec<Option<PieceHashes>>,
    spare: Vec<Vec<u8>>,
    hashed: u64,
    total: u64,
    progress: &'p mut P,
}

impl<P: FnMut(u64, u64)> Pipeline<'_, P> {
    fn buffer(&mut self) -> Vec<u8> {
        self.spare.pop().unwrap_or_default()
    }

    fn submit(&mut self, mut job: HashJob) {
        while self.pending >= self.limit {
            self.collect();
        }
        job.seq = self.results.len();
        self.results.push(None);
        self.pending += 1;
        self.jobs.send(job).expect("hash workers stopped");
    }

    fn collect(&mut self) {
        let mut done = self.done.recv().expect("hash workers stopped");
        self.pending -= 1;
        self.hashed += done.data.len() as u64;
        (self.progress)(self.hashed, self.total);
        self.results[done.seq] = Some(done.hashes);
        done.data.clear();
        self.spare.push(done.data);
    }

    fn finish(mut self) -> Vec<PieceHashes> {
        while self.pending > 0 {
            self.collect();
        }
        self.results.into_iter().flatten().collect()
    }
}
