//! An independent bounded observation of a record in an already open journal.

use std::io::{self, Read};

use super::File;

pub(super) struct Record<'a> {
    file: &'a File,
    offset: u64,
    remaining: usize,
}

impl<'a> Record<'a> {
    pub(super) fn new(file: &'a File, offset: u64, remaining: usize) -> Self {
        Self {
            file,
            offset,
            remaining,
        }
    }
}

impl Read for Record<'_> {
    fn read(&mut self, destination: &mut [u8]) -> io::Result<usize> {
        let length = destination.len().min(self.remaining);
        if length == 0 {
            return Ok(0);
        }
        #[cfg(unix)]
        let count = std::os::unix::fs::FileExt::read_at(
            self.file,
            &mut destination[..length],
            self.offset,
        )?;
        #[cfg(windows)]
        let count = std::os::windows::fs::FileExt::seek_read(
            self.file,
            &mut destination[..length],
            self.offset,
        )?;
        if count == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.offset += count as u64;
        self.remaining -= count;
        Ok(count)
    }
}
