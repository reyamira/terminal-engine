use super::CHUNK_BYTES;
use std::{
    collections::VecDeque,
    fs::File,
    io::{self, Read},
    os::unix::fs::FileExt,
};

pub(super) const SEGMENT_BYTES: usize = CHUNK_BYTES * 16;

struct Segment {
    file: File,
    len: u64,
}

#[derive(Default)]
pub(super) struct Queue {
    segments: VecDeque<Segment>,
    head_offset: u64,
    unread: u64,
}

pub(super) struct Checkpoint {
    segments: usize,
    tail_len: u64,
    unread: u64,
}

impl Queue {
    pub(super) fn len(&self) -> u64 {
        self.unread
    }

    pub(super) fn checkpoint(&self) -> Checkpoint {
        Checkpoint {
            segments: self.segments.len(),
            tail_len: self.segments.back().map_or(0, |segment| segment.len),
            unread: self.unread,
        }
    }

    pub(super) fn append(&mut self, mut bytes: &[u8]) -> io::Result<()> {
        while !bytes.is_empty() {
            if self
                .segments
                .back()
                .is_none_or(|segment| segment.len == SEGMENT_BYTES as u64)
            {
                self.segments.push_back(Segment {
                    file: crate::session::temporary_file()?,
                    len: 0,
                });
            }
            let segment = self.segments.back_mut().unwrap();
            let count = bytes.len().min(SEGMENT_BYTES - segment.len as usize);
            segment.file.write_all_at(&bytes[..count], segment.len)?;
            segment.len += count as u64;
            self.unread += count as u64;
            bytes = &bytes[count..];
        }
        Ok(())
    }

    pub(super) fn rollback(&mut self, checkpoint: Checkpoint) -> io::Result<()> {
        // Closing new files reclaims their bytes without copying the backlog.
        self.segments.truncate(checkpoint.segments);
        if let Some(segment) = self.segments.back_mut() {
            // A failed write can extend the file without updating segment.len.
            segment.file.set_len(checkpoint.tail_len)?;
            segment.len = checkpoint.tail_len;
        }
        self.unread = checkpoint.unread;
        Ok(())
    }

    pub(super) fn reader(&self, remaining: u64) -> impl Read + '_ {
        self.reader_at(0, self.head_offset, remaining)
    }

    pub(super) fn staged_reader(&self, checkpoint: &Checkpoint, remaining: u64) -> impl Read + '_ {
        self.reader_at(
            checkpoint.segments.saturating_sub(1),
            checkpoint.tail_len,
            remaining,
        )
    }

    fn reader_at(&self, index: usize, mut offset: u64, remaining: u64) -> SpoolReader<'_> {
        let mut segments = self.segments.range(index..);
        let mut current = segments.next();
        while let Some(segment) = current {
            if offset < segment.len {
                break;
            }
            offset -= segment.len;
            current = segments.next();
        }
        SpoolReader {
            segments,
            current,
            offset,
            remaining,
        }
    }

    /// Release only whole files: a consumed prefix still occupies spool capacity.
    pub(super) fn consume(&mut self, mut count: u64) -> u64 {
        self.unread -= count;
        let mut reclaimed = 0;
        while count != 0 {
            let segment = self.segments.front().unwrap();
            let available = segment.len - self.head_offset;
            if count < available {
                self.head_offset += count;
                break;
            }
            count -= available;
            // Keep one empty file for interactive input instead of creating a
            // new anonymous file for every key. Close it if truncation fails.
            reclaimed += segment.len;
            if self.segments.len() == 1 && segment.file.set_len(0).is_ok() {
                self.segments.front_mut().unwrap().len = 0;
            } else {
                self.segments.pop_front();
            }
            self.head_offset = 0;
        }
        reclaimed
    }

    pub(super) fn clear(&mut self) {
        self.segments.clear();
        self.head_offset = 0;
        self.unread = 0;
    }

    #[cfg(test)]
    pub(super) fn file_lengths(&self) -> Vec<u64> {
        self.segments
            .iter()
            .map(|segment| segment.file.metadata().unwrap().len())
            .collect()
    }

    #[cfg(test)]
    pub(super) fn replace_tail(&mut self, file: File) {
        self.segments.back_mut().unwrap().file = file;
    }
}

struct SpoolReader<'a> {
    segments: std::collections::vec_deque::Iter<'a, Segment>,
    current: Option<&'a Segment>,
    offset: u64,
    remaining: u64,
}

impl Read for SpoolReader<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let allowed = self.remaining.min(buffer.len() as u64);
        if allowed == 0 {
            return Ok(0);
        }
        let segment = self.current.ok_or(io::ErrorKind::UnexpectedEof)?;
        let allowed = allowed.min(segment.len - self.offset) as usize;
        let count = segment.file.read_at(&mut buffer[..allowed], self.offset)?;
        if count == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.offset += count as u64;
        self.remaining -= count as u64;
        if self.offset == segment.len {
            self.current = self.segments.next();
            self.offset = 0;
        }
        Ok(count)
    }
}
