//! Owned Linux sync_file fences. `None` represents Vulkan's already-signalled FD -1.
use crate::{Error, ErrorKind, Result};
use ash::vk;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd};

#[derive(Debug)]
pub struct SyncFile(Option<OwnedFd>);

impl SyncFile {
    /// Takes ownership of a Linux sync_file FD. Rejects non-sync_file descriptors.
    pub fn from_owned_fd(fd: OwnedFd) -> Result<Self> {
        Self::status(fd.as_fd())?;
        Ok(Self(Some(fd)))
    }

    // A fence with an error is also readable. Check its status before reuse.
    fn status(fd: BorrowedFd<'_>) -> Result<bool> {
        // Linux uapi/linux/sync_file.h: SYNC_IOC_FILE_INFO, without fence details.
        #[repr(C)]
        struct FileInfo {
            name: [u8; 32],
            status: i32,
            flags: u32,
            num_fences: u32,
            pad: u32,
            sync_fence_info: u64,
        }
        let mut info = FileInfo {
            name: [0; 32],
            status: 0,
            flags: 0,
            num_fences: 0,
            pad: 0,
            sync_fence_info: 0,
        };
        let request = 0xc038_3e04 as libc::c_ulong;
        if unsafe { libc::ioctl(fd.as_raw_fd(), request, &mut info) } < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        if info.status < 0 {
            return Err(Error::with_source(
                ErrorKind::RecoveryRequired,
                std::io::Error::from_raw_os_error(-info.status),
            ));
        }
        Ok(info.status > 0)
    }

    pub fn signalled() -> Self {
        Self(None)
    }
    /// Register this FD with an event loop for readability. `None` is already complete.
    pub fn fd(&self) -> Option<BorrowedFd<'_>> {
        self.0.as_ref().map(AsFd::as_fd)
    }
    pub fn into_owned_fd(self) -> Option<OwnedFd> {
        self.0
    }
    pub fn try_clone(&self) -> Result<Self> {
        Ok(Self(self.0.as_ref().map(OwnedFd::try_clone).transpose()?))
    }
    /// Checks readiness once, without waiting. Failed fences are errors, not completion.
    pub fn is_signalled(&self) -> Result<bool> {
        self.fd().map_or(Ok(true), Self::status)
    }

    pub(crate) unsafe fn export(
        api: &ash::khr::external_semaphore_fd::Device,
        semaphore: vk::Semaphore,
    ) -> Result<Self> {
        let fd = unsafe {
            api.get_semaphore_fd(
                &vk::SemaphoreGetFdInfoKHR::default()
                    .semaphore(semaphore)
                    .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD),
            )
        }?;
        Ok(if fd == -1 {
            Self::signalled()
        } else {
            Self(Some(unsafe { OwnedFd::from_raw_fd(fd) }))
        })
    }
    pub(crate) unsafe fn import(
        self,
        api: &ash::khr::external_semaphore_fd::Device,
        semaphore: vk::Semaphore,
    ) -> Result<()> {
        let fd = self.0.as_ref().map_or(-1, AsRawFd::as_raw_fd);
        unsafe {
            api.import_semaphore_fd(
                &vk::ImportSemaphoreFdInfoKHR::default()
                    .semaphore(semaphore)
                    .flags(vk::SemaphoreImportFlags::TEMPORARY)
                    .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD)
                    .fd(fd),
            )
        }?;
        // Vulkan consumes the FD only when import succeeds.
        if let Some(fd) = self.0 {
            let _ = fd.into_raw_fd();
        }
        Ok(())
    }
}
