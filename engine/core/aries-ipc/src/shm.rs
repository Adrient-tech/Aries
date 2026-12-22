//! Shared memory backed by `memfd_create`, passed between processes as a descriptor.

use std::{
    ffi::CString,
    io, ptr,
    os::unix::io::{AsRawFd, FromRawFd, OwnedFd, RawFd},
};

/// A mapped memfd. The creator maps it read-write and sends [`SharedBuffer::fd`]
/// to the peer, which maps it with [`SharedBuffer::open_readonly`].
pub struct SharedBuffer {
    fd: OwnedFd,
    ptr: *mut u8,
    len: usize,
    writable: bool,
}

// SAFETY: the mapping is plain memory owned by this value; access rules are
// documented on the accessors.
unsafe impl Send for SharedBuffer {}
unsafe impl Sync for SharedBuffer {}

impl SharedBuffer {
    /// Creates a zeroed buffer of `len` bytes. The size is sealed, so a peer
    /// cannot shrink the file and make reads fault.
    pub fn create(name: &str, len: usize) -> io::Result<Self> {
        if len == 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty shared buffer"));
        }
        let name = CString::new(name).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        // SAFETY: valid NUL-terminated name; the flags are plain integers.
        let raw = unsafe {
            libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING)
        };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: memfd_create returned a fresh descriptor that nothing else owns.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        // SAFETY: plain syscalls on our own descriptor.
        if unsafe { libc::ftruncate(raw, len as libc::off_t) } < 0 {
            return Err(io::Error::last_os_error());
        }
        // Sealing is best effort (kernel 3.17+), but a failure is worth knowing.
        if unsafe { libc::fcntl(raw, libc::F_ADD_SEALS, libc::F_SEAL_SHRINK | libc::F_SEAL_GROW) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Self::map(fd, len, true)
    }

    /// Maps a descriptor received from a peer, read-only. The length comes
    /// from the file itself, and must be at least `min_len` and at most `max_len`.
    pub fn open_readonly(fd: OwnedFd, min_len: usize, max_len: usize) -> io::Result<Self> {
        // SAFETY: an all-zero stat is valid and fstat fills it in.
        let mut stat: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd.as_raw_fd(), &mut stat) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let len = stat.st_size as usize;
        if len < min_len || len > max_len || len == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("shared buffer has {len} bytes, expected {min_len}..={max_len}"),
            ));
        }
        Self::map(fd, len, false)
    }

    fn map(fd: OwnedFd, len: usize, writable: bool) -> io::Result<Self> {
        let prot = if writable {
            libc::PROT_READ | libc::PROT_WRITE
        } else {
            libc::PROT_READ
        };
        // SAFETY: mapping a descriptor we own; the result is checked below.
        let address = unsafe {
            libc::mmap(ptr::null_mut(), len, prot, libc::MAP_SHARED, fd.as_raw_fd(), 0)
        };
        if address == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            fd,
            ptr: address.cast(),
            len,
            writable,
        })
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Descriptor to send to the peer with `Channel::send_with_fds`.
    pub fn fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    /// The bytes. The other process may write while this is read, so treat the
    /// content as untrusted pixels or data, never as something to parse unchecked.
    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: the mapping is `len` bytes long for the life of `self`.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }

    /// Writable view. Panics on a read-only mapping.
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        assert!(self.writable, "shared buffer is mapped read-only");
        // SAFETY: as above, and `&mut self` makes this the only local writer.
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }
}

impl Drop for SharedBuffer {
    fn drop(&mut self) {
        // SAFETY: ptr and len came from a successful mmap.
        unsafe {
            libc::munmap(self.ptr.cast(), self.len);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_sees_writes() {
        let mut writer = SharedBuffer::create("aries-test", 4096).unwrap();
        writer.as_mut_slice()[10] = 42;
        // SAFETY: dup of a live descriptor.
        let duplicate = unsafe { OwnedFd::from_raw_fd(libc::dup(writer.fd())) };
        let reader = SharedBuffer::open_readonly(duplicate, 4096, 1 << 20).unwrap();
        assert_eq!(reader.as_slice()[10], 42);
    }
}
