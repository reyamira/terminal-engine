use super::*;
use crate::artifact::{Id, Kind, MAX_SIZE, Manifest, Range, digest};
use std::{
    fs::File,
    io::{self, BufWriter, Read, Seek, SeekFrom, Write},
};
use terminal_engine::recording::Recording;

mod worker;
pub(super) use worker::Worker;

const MAX_CACHE_BYTES: u64 = 128 * 1024 * 1024;
const MAX_EXPORTS: usize = 32;

enum RecordingExport {
    Pending(Recording),
    Sealed(Id),
}

struct Export {
    manifest: Manifest,
    file: File,
}

struct Store {
    exports: LruCache<(SessionId, Id), Export>,
    bytes: u64,
}

impl Default for Store {
    fn default() -> Self {
        Self {
            exports: LruCache::unbounded(),
            bytes: 0,
        }
    }
}

impl Store {
    fn insert(
        &mut self,
        session: SessionId,
        kind: Kind,
        write: impl FnOnce(&mut dyn Write) -> Result<()>,
    ) -> Result<Manifest> {
        // Anonymous private files disappear with the host. Never expose a store
        // or an independent ALPN that treats knowledge of a hash as permission.
        let mut file = tempfile::tempfile()?;
        {
            let mut writer = BufWriter::with_capacity(
                crate::CHUNK,
                LimitedWriter {
                    file: &mut file,
                    bytes: 0,
                },
            );
            write(&mut writer)?;
            writer.flush()?;
        }
        let size = file.stream_position()?;
        if size == 0 {
            return Err(invalid("empty artifact"));
        }
        file.seek(SeekFrom::Start(0))?;
        let mut content = blake3::Hasher::new();
        let mut chunks = Vec::with_capacity(size.div_ceil(crate::CHUNK as u64) as usize);
        let mut buffer = [0; crate::CHUNK];
        let mut remaining = size;
        while remaining != 0 {
            let length = remaining.min(buffer.len() as u64) as usize;
            file.read_exact(&mut buffer[..length])?;
            content.update(&buffer[..length]);
            chunks.push(digest(&buffer[..length]));
            remaining -= length as u64;
        }
        let manifest = Manifest {
            session,
            kind,
            id: Id(*content.finalize().as_bytes()),
            size,
            chunks,
        };
        let key = (session, manifest.id);
        if let Some(existing) = self.exports.get(&key) {
            return Ok(existing.manifest.clone());
        }
        while self.bytes + size > MAX_CACHE_BYTES || self.exports.len() >= MAX_EXPORTS {
            let (_, removed) = self.exports.pop_lru().expect("cache has an export");
            self.bytes -= removed.manifest.size;
        }
        self.bytes += size;
        self.exports.put(
            key,
            Export {
                manifest: manifest.clone(),
                file,
            },
        );
        Ok(manifest)
    }

    fn manifest(&mut self, session: SessionId, id: Id) -> Result<Manifest> {
        self.exports
            .get(&(session, id))
            .map(|export| export.manifest.clone())
            .ok_or_else(|| invalid("artifact expired or is not in this session"))
    }

    fn range(&mut self, session: SessionId, id: Id, offset: u64) -> Result<Range> {
        let export = self
            .exports
            .get_mut(&(session, id))
            .ok_or_else(|| invalid("artifact expired or is not in this session"))?;
        if offset >= export.manifest.size || offset % crate::CHUNK as u64 != 0 {
            return Err(invalid("artifact offset must name an aligned range"));
        }
        let length = (export.manifest.size - offset).min(crate::CHUNK as u64) as usize;
        let mut bytes = vec![0; length];
        export.file.seek(SeekFrom::Start(offset))?;
        export.file.read_exact(&mut bytes)?;
        let range = Range { id, offset, bytes };
        export.manifest.verify_range(&range)?;
        Ok(range)
    }
}

/// Bound serialization while writing, not after creating a large buffer.
struct LimitedWriter<'a> {
    file: &'a mut File,
    bytes: u64,
}
impl Write for LimitedWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() as u64 > MAX_SIZE - self.bytes {
            return Err(io::Error::other("artifact exceeds maximum serialized size"));
        }
        let count = self.file.write(bytes)?;
        self.bytes += count as u64;
        Ok(count)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl<S: HostedSessions> HostOwner<S> {
    pub(super) fn export(
        &mut self,
        session: SessionId,
        kind: Kind,
    ) -> Result<oneshot::Receiver<Result<Response>>> {
        if kind == Kind::Recording && !self.recording_allowed(session) {
            return Err(invalid(
                "recording export requires the session owner's permission",
            ));
        }
        // Reserve before native capture so saturation cannot discard a recording.
        let pending = self.artifacts.reserve()?;
        let capture = match kind {
            Kind::Checkpoint => Some(worker::Capture::Checkpoint(self.checkpoint(session)?)),
            Kind::Recording if !self.recordings.contains(&session) => {
                let recording = self
                    .scheduler
                    .with_session(session, |session| session.stop_recording())
                    .expect("attached session exists")
                    .1
                    .ok_or_else(|| invalid("recording capture is disabled"))?;
                self.recordings.insert(session);
                Some(worker::Capture::Recording(recording))
            }
            Kind::Recording => None,
        };
        Ok(pending.export(session, kind, capture))
    }
}
