//! Bounded, versioned Linux Unix-seqpacket DMA-BUF transport.
//!
//! Use a private socketpair or an authenticated connected socket. UID checks are
//! not a sandbox: peers must be trusted to honor GPU ownership and fence rules.
//! No wire validation can prove that a peer submitted the work it claims.
//! Disconnect drops outstanding producer leases into quarantine, never reuse.
use crate::{
    Error, ErrorKind, Result,
    native::{ExportLease, FrameDescriptor, FrameInfo},
    sync_file::SyncFile,
};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    net::{
        self, AddressFamily, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags,
        SendAncillaryBuffer, SendAncillaryMessage, SendFlags, SocketFlags, SocketType,
    },
};
use std::{
    io::{IoSlice, IoSliceMut},
    mem::MaybeUninit,
    os::fd::{AsFd, BorrowedFd, OwnedFd},
    time::{Duration, Instant},
};

const SIZE: usize = 88;
const MAGIC: &[u8; 8] = b"DMABUF01";

#[derive(Default)]
struct Rights {
    slots: [Option<OwnedFd>; 2],
    len: usize,
}
impl Rights {
    fn push(&mut self, fd: OwnedFd) -> Result<()> {
        let slot = self
            .slots
            .get_mut(self.len)
            .ok_or("too many received FDs")?;
        *slot = Some(fd);
        self.len += 1;
        Ok(())
    }
    fn pop(&mut self) -> Option<OwnedFd> {
        self.len = self.len.checked_sub(1)?;
        self.slots[self.len].take()
    }
    fn len(&self) -> usize {
        self.len
    }
}

/// Local admission limits; never supplied by the remote peer.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub width: u32,
    pub height: u32,
    pub slots: usize,
    pub storage_bytes: u64,
}
impl Limits {
    fn validate(self, info: FrameInfo) -> Result<()> {
        let minimum = u64::from(info.offset)
            .checked_add(
                u64::from(info.stride)
                    .checked_mul(u64::from(info.height))
                    .ok_or("storage size overflow")?,
            )
            .ok_or("storage size overflow")?;
        if self.slots == 0
            || self.slots > 64
            || info.slot >= self.slots
            || info.width == 0
            || info.height == 0
            || info.width > self.width
            || info.height > self.height
            || u64::from(info.stride) < u64::from(info.width) * 4
            || info.stride % 4 != 0
            || info.offset % 4 != 0
            || minimum > self.storage_bytes
            || info.fourcc != u32::from_le_bytes(*b"AR24")
            || info.modifier != 0
        {
            return Err("frame exceeds negotiated linear AR24 bounds".into());
        }
        Ok(())
    }
}

/// Polls once per readiness event with one absolute deadline, including EINTR.
pub fn wait_readable(fd: BorrowedFd<'_>, timeout: Duration) -> Result<()> {
    let deadline = Instant::now()
        .checked_add(timeout)
        .ok_or("transport deadline exceeds the clock range")?;
    wait(fd, PollFlags::IN, deadline)
}
fn wait(fd: BorrowedFd<'_>, events: PollFlags, deadline: Instant) -> Result<()> {
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(|| Error::new(ErrorKind::Timeout, "transport deadline exceeded"))?;
        let timeout = Timespec::try_from(remaining)?;
        let mut fds = [PollFd::new(&fd, events)];
        match poll(&mut fds, Some(&timeout)) {
            Ok(0) => {
                return Err(Error::new(
                    ErrorKind::Timeout,
                    "transport deadline exceeded",
                ));
            }
            Ok(_) => return Ok(()), // recv/send reports EOF or socket error precisely.
            Err(rustix::io::Errno::INTR) => continue,
            Err(error) => return Err(error.into()),
        }
    }
}

/// An owned connected SOCK_SEQPACKET endpoint. Each operation has a deadline.
pub struct Channel {
    fd: OwnedFd,
    uuid: [u8; 16],
    limits: Limits,
    timeout: Duration,
}
impl Channel {
    pub fn pair(uuid: [u8; 16], limits: Limits, timeout: Duration) -> Result<(Self, Self)> {
        let (a, b) = net::socketpair(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
            None,
        )?;
        Ok((
            Self::new(a, uuid, limits, timeout)?,
            Self::new(b, uuid, limits, timeout)?,
        ))
    }
    /// The caller authenticates the socket's provenance, not only its UID.
    pub fn new(fd: OwnedFd, uuid: [u8; 16], limits: Limits, timeout: Duration) -> Result<Self> {
        if net::sockopt::socket_type(&fd)? != SocketType::SEQPACKET
            || net::sockopt::socket_domain(&fd)? != AddressFamily::UNIX
        {
            return Err("expected connected Unix seqpacket socket".into());
        }
        if net::sockopt::socket_peercred(&fd)?.uid != rustix::process::geteuid() {
            return Err("transport peer UID differs".into());
        }
        if limits.slots == 0
            || limits.slots > 64
            || timeout.is_zero()
            || timeout > Duration::from_secs(60)
        {
            return Err("invalid transport limits/deadline".into());
        }
        Ok(Self {
            fd,
            uuid,
            limits,
            timeout,
        })
    }
    pub fn fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
    pub fn into_fd(self) -> OwnedFd {
        self.fd
    }
    fn header(&self, kind: u32, info: FrameInfo, fence: bool) -> [u8; SIZE] {
        let mut bytes = [0; SIZE];
        bytes[..8].copy_from_slice(MAGIC);
        bytes[8..24].copy_from_slice(&self.uuid);
        for (offset, value) in [
            (24, kind),
            (28, u32::from(fence)),
            (32, info.width),
            (36, info.height),
            (40, info.stride),
            (44, info.offset),
            (48, info.fourcc),
            (52, info.slot as u32),
        ] {
            bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        bytes[56..64].copy_from_slice(&info.modifier.to_le_bytes());
        bytes[64..72].copy_from_slice(&info.revision.to_le_bytes());
        bytes
    }
    fn send(&self, bytes: &[u8; SIZE], fds: &[BorrowedFd<'_>]) -> Result<()> {
        let deadline = Instant::now() + self.timeout;
        loop {
            let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(2))];
            let mut ancillary = SendAncillaryBuffer::new(&mut space);
            if !fds.is_empty() && !ancillary.push(SendAncillaryMessage::ScmRights(fds)) {
                return Err("ancillary buffer too small".into());
            }
            match net::sendmsg(
                &self.fd,
                &[IoSlice::new(bytes)],
                &mut ancillary,
                SendFlags::NOSIGNAL | SendFlags::DONTWAIT,
            ) {
                Ok(SIZE) => return Ok(()),
                Ok(_) => return Err("short seqpacket send".into()),
                Err(rustix::io::Errno::AGAIN) => wait(self.fd(), PollFlags::OUT, deadline)?,
                Err(rustix::io::Errno::INTR) => {
                    if Instant::now() >= deadline {
                        return Err(Error::new(
                            ErrorKind::Timeout,
                            "transport deadline exceeded",
                        ));
                    }
                }
                Err(error) => return Err(error.into()),
            }
        }
    }
    fn receive(&self) -> Result<(u32, FrameInfo, Rights)> {
        let deadline = Instant::now() + self.timeout;
        loop {
            let mut bytes = [0; SIZE];
            let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(2))];
            let mut ancillary = RecvAncillaryBuffer::new(&mut space);
            let result = match net::recvmsg(
                &self.fd,
                &mut [IoSliceMut::new(&mut bytes)],
                &mut ancillary,
                RecvFlags::CMSG_CLOEXEC | RecvFlags::DONTWAIT,
            ) {
                Ok(result) => result,
                Err(rustix::io::Errno::AGAIN) => {
                    wait(self.fd(), PollFlags::IN, deadline)?;
                    continue;
                }
                Err(rustix::io::Errno::INTR) => {
                    if Instant::now() >= deadline {
                        return Err(Error::new(
                            ErrorKind::Timeout,
                            "transport deadline exceeded",
                        ));
                    }
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            // Drain first: every received FD closes even when validation fails.
            let mut fds = Rights::default();
            for message in ancillary.drain() {
                match message {
                    RecvAncillaryMessage::ScmRights(rights) => {
                        for fd in rights {
                            fds.push(fd)?;
                        }
                    }
                    _ => return Err("unexpected ancillary data".into()),
                }
            }
            if result.bytes != SIZE
                || result
                    .flags
                    .intersects(ReturnFlags::TRUNC | ReturnFlags::CTRUNC)
                || bytes[..8] != *MAGIC
                || bytes[8..24] != self.uuid
                || bytes[72..].iter().any(|b| *b != 0)
            {
                return Err("truncated, disconnected, foreign-device, or invalid packet".into());
            }
            let u32_at = |n| u32::from_le_bytes(bytes[n..n + 4].try_into().unwrap());
            let u64_at = |n| u64::from_le_bytes(bytes[n..n + 8].try_into().unwrap());
            let kind = u32_at(24);
            let has_fence = u32_at(28);
            let info = FrameInfo {
                width: u32_at(32),
                height: u32_at(36),
                stride: u32_at(40),
                offset: u32_at(44),
                fourcc: u32_at(48),
                slot: u32_at(52) as usize,
                modifier: u64_at(56),
                revision: u64_at(64),
            };
            self.limits.validate(info)?;
            if has_fence > 1
                || !matches!(kind, 1 | 2)
                || fds.len() != usize::from(kind == 1) + has_fence as usize
            {
                return Err("invalid descriptor count/message type".into());
            }
            return Ok((kind, info, fds));
        }
    }
}

/// Owns leases until an exact slot/revision release arrives. Drop quarantines all.
pub struct Producer {
    channel: Channel,
    pending: Vec<Option<ExportLease>>,
    revisions: Vec<Option<u64>>,
    count: usize,
}
impl Producer {
    pub fn new(channel: Channel) -> Self {
        let slots = channel.limits.slots;
        Self {
            channel,
            pending: (0..slots).map(|_| None).collect(),
            revisions: vec![None; slots],
            count: 0,
        }
    }
    pub fn pending(&self) -> usize {
        self.count
    }
    pub fn fd(&self) -> BorrowedFd<'_> {
        self.channel.fd()
    }
    /// # Safety
    /// The authenticated peer must obey the consumer ownership/release contract.
    pub unsafe fn send(&mut self, lease: ExportLease) -> Result<()> {
        let info = lease.info();
        self.channel.limits.validate(info)?;
        if self.pending[info.slot].is_some()
            || self.revisions[info.slot].is_some_and(|r| r >= info.revision)
        {
            return Err("duplicate/stale frame identity".into());
        }
        let bytes = self
            .channel
            .header(1, info, lease.acquire_fence().fd().is_some());
        if let Some(fence) = lease.acquire_fence().fd() {
            self.channel.send(&bytes, &[lease.dmabuf_fd(), fence])?;
        } else {
            self.channel
                .send(&bytes, std::slice::from_ref(&lease.dmabuf_fd()))?;
        }
        self.revisions[info.slot] = Some(info.revision);
        self.pending[info.slot] = Some(lease);
        self.count += 1;
        Ok(())
    }
    /// Receives one matching release. An invalid peer cannot release another slot.
    pub fn receive_release(&mut self) -> Result<FrameInfo> {
        let (kind, info, mut fds) = self.channel.receive()?;
        if kind != 2 {
            return Err("expected consumer release".into());
        }
        let lease = self.pending[info.slot]
            .as_ref()
            .ok_or("release for unleased slot")?;
        if lease.info() != info {
            return Err("stale or altered release identity".into());
        }
        let fence = fds
            .pop()
            .map(SyncFile::from_owned_fd)
            .transpose()?
            .unwrap_or_else(SyncFile::signalled);
        let lease = self.pending[info.slot].take().ok_or("missing lease")?;
        self.count -= 1;
        // send's unsafe contract establishes trust in the peer's release operation.
        unsafe { lease.release_after(fence) }?;
        Ok(info)
    }
}

/// Consumer admission state. Revision history stays bounded by the slot limit.
pub struct Consumer {
    channel: Channel,
    active: Vec<Option<FrameInfo>>,
    revisions: Vec<Option<u64>>,
}
impl Consumer {
    pub fn new(channel: Channel) -> Self {
        let slots = channel.limits.slots;
        Self {
            channel,
            active: vec![None; slots],
            revisions: vec![None; slots],
        }
    }
    pub fn fd(&self) -> BorrowedFd<'_> {
        self.channel.fd()
    }
    pub fn receive(&mut self) -> Result<FrameDescriptor> {
        let (kind, info, mut fds) = self.channel.receive()?;
        if kind != 1
            || self.active[info.slot].is_some()
            || self.revisions[info.slot].is_some_and(|r| r >= info.revision)
        {
            return Err("unexpected, duplicate, or stale frame".into());
        }
        let acquire = if fds.len() == 2 {
            SyncFile::from_owned_fd(fds.pop().unwrap())?
        } else {
            SyncFile::signalled()
        };
        let dmabuf = fds.pop().ok_or("missing DMA-BUF")?;
        // DMA-BUF implements llseek for its allocation size. fstat may report zero.
        let length = rustix::fs::seek(&dmabuf, rustix::fs::SeekFrom::End(0))?;
        let minimum = u64::from(info.offset) + u64::from(info.stride) * u64::from(info.height);
        if length < minimum || length > self.channel.limits.storage_bytes {
            return Err("DMA-BUF storage outside negotiated bounds".into());
        }
        self.active[info.slot] = Some(info);
        self.revisions[info.slot] = Some(info.revision);
        Ok(FrameDescriptor {
            info,
            dmabuf,
            acquire,
        })
    }
    /// # Safety
    /// The fence must follow final GPU use and external ownership release. Never
    /// access this imported frame again. All duplicated descriptors obey this rule.
    pub unsafe fn release(&mut self, info: FrameInfo, fence: &SyncFile) -> Result<()> {
        if self.active.get(info.slot).copied().flatten() != Some(info) {
            return Err("release does not match active frame".into());
        }
        let bytes = self.channel.header(2, info, fence.fd().is_some());
        if let Some(fd) = fence.fd() {
            self.channel.send(&bytes, std::slice::from_ref(&fd))?;
        } else {
            self.channel.send(&bytes, &[])?;
        }
        self.active[info.slot] = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn info() -> FrameInfo {
        FrameInfo {
            width: 4,
            height: 2,
            stride: 16,
            offset: 0,
            fourcc: u32::from_le_bytes(*b"AR24"),
            modifier: 0,
            revision: 1,
            slot: 0,
        }
    }
    fn pair() -> (Channel, Channel) {
        Channel::pair(
            [1; 16],
            Limits {
                width: 4,
                height: 2,
                slots: 3,
                storage_bytes: 4096,
            },
            Duration::from_millis(30),
        )
        .unwrap()
    }
    fn storage() -> OwnedFd {
        let fd =
            rustix::fs::memfd_create(c"transport-test", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
        rustix::fs::ftruncate(&fd, 4096).unwrap();
        fd
    }
    #[test]
    fn bounded_admission_and_stale_revision() {
        let (sender, receiver) = pair();
        let fd = storage();
        let mut consumer = Consumer::new(receiver);
        let frame = info();
        sender
            .send(&sender.header(1, frame, false), &[fd.as_fd()])
            .unwrap();
        let received = consumer.receive().unwrap();
        assert_eq!(received.info, frame);
        let mut wrong = frame;
        wrong.revision += 1;
        assert!(unsafe { consumer.release(wrong, &SyncFile::signalled()) }.is_err());
        unsafe { consumer.release(frame, &SyncFile::signalled()) }.unwrap();
        assert_eq!(sender.receive().unwrap().1, frame);
        sender
            .send(&sender.header(1, frame, false), &[fd.as_fd()])
            .unwrap();
        assert!(consumer.receive().is_err());
        wrong = frame;
        wrong.stride = 4;
        sender
            .send(&sender.header(1, wrong, false), &[fd.as_fd()])
            .unwrap();
        assert!(consumer.receive().is_err());
    }
    #[test]
    fn rejects_foreign_uuid_truncation_and_wrong_fds() {
        let (sender, receiver) = pair();
        let fd = storage();
        let mut bytes = sender.header(1, info(), false);
        bytes[8] ^= 1;
        sender.send(&bytes, &[fd.as_fd()]).unwrap();
        assert!(receiver.receive().is_err());
        sender.send(&sender.header(1, info(), false), &[]).unwrap();
        assert!(receiver.receive().is_err());
        sender
            .send(&sender.header(1, info(), false), &[fd.as_fd(), fd.as_fd()])
            .unwrap();
        assert!(receiver.receive().is_err());
        net::sendmsg(
            &sender.fd,
            &[IoSlice::new(&[0; SIZE + 1])],
            &mut SendAncillaryBuffer::default(),
            SendFlags::NOSIGNAL,
        )
        .unwrap();
        assert!(receiver.receive().is_err());
    }
    #[test]
    fn rejects_undersized_storage_and_has_deadline() {
        let (sender, receiver) = pair();
        let fd = storage();
        rustix::fs::ftruncate(&fd, 1).unwrap();
        sender
            .send(&sender.header(1, info(), false), &[fd.as_fd()])
            .unwrap();
        assert!(Consumer::new(receiver).receive().is_err());
        let (_sender, receiver) = pair();
        let start = Instant::now();
        assert_eq!(receiver.receive().err().unwrap().kind(), ErrorKind::Timeout);
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn unrepresentable_read_deadline_is_an_error() {
        let (channel, _peer) = pair();
        assert!(wait_readable(channel.fd(), Duration::MAX).is_err());
    }
}
