use std::fs::File;
use std::io::{self, Read};
use std::path::PathBuf;

const READ_BYTES: u64 = 256 * 1024;

pub(super) struct Files<'a> {
    paths: std::slice::Iter<'a, PathBuf>,
    file: Option<File>,
    window: Vec<u8>,
    at: usize,
}

impl<'a> Files<'a> {
    pub fn new(paths: &'a [PathBuf]) -> Self {
        Self {
            paths: paths.iter(),
            file: None,
            window: Vec::new(),
            at: 0,
        }
    }

    pub fn open_next(&mut self) -> io::Result<bool> {
        self.window.clear();
        self.at = 0;
        self.file = self.paths.next().map(File::open).transpose()?;
        Ok(self.file.is_some())
    }

    // Fewer than wanted only where the file ends
    pub fn ahead(&mut self, wanted: usize) -> io::Result<&[u8]> {
        if self.window.len() - self.at < wanted {
            self.window.drain(..self.at);
            self.at = 0;
        }
        while self.window.len() - self.at < wanted {
            let Some(file) = &mut self.file else { break };
            if file.take(READ_BYTES).read_to_end(&mut self.window)? == 0 {
                self.file = None;
            }
        }
        Ok(&self.window[self.at..])
    }

    pub fn skip(&mut self, count: usize) {
        self.at = (self.at + count).min(self.window.len());
    }
}
