//! A message channel over a Unix stream socket, with file descriptor passing.

use std::{
    fmt, io,
    io::{Read, Write},
    mem,
    os::unix::{
        io::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        net::UnixStream,
    },
    ptr,
    time::Duration,
};

use crate::codec::{DecodeError, Encoder, Wire};

/// Default largest message body a channel accepts (64 MiB).
pub const DEFAULT_MAX_FRAME: usize = 64 * 1024 * 1024;
/// Most descriptors accepted with one message.
const MAX_FDS: usize = 4;

#[derive(Debug)]
pub enum IpcError {
    Io(io::Error),
    Decode(DecodeError),
    /// A frame is larger than the channel's limit.
    TooLarge(usize),
    /// The peer closed the socket between messages.
    Closed,
    /// The kernel cut the ancillary data short.
    FdsTruncated,
}

impl fmt::Display for IpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "ipc i/o: {error}"),
            Self::Decode(error) => write!(f, "ipc decode: {error}"),
            Self::TooLarge(size) => write!(f, "ipc frame of {size} bytes is over the limit"),
            Self::Closed => write!(f, "ipc peer closed"),
            Self::FdsTruncated => write!(f, "ipc descriptors truncated"),
        }
    }
}

impl std::error::Error for IpcError {}

impl From<io::Error> for IpcError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<DecodeError> for IpcError {
    fn from(error: DecodeError) -> Self {
        Self::Decode(error)
    }
}

/// One end of a helper connection.
pub struct Channel {
    stream: UnixStream,
    max_frame: usize,
}

impl Channel {
    pub fn new(stream: UnixStream) -> Self {
        Self {
            stream,
            max_frame: DEFAULT_MAX_FRAME,
        }
    }

    /// Two connected channels (tests and in-process use).
    pub fn pair() -> io::Result<(Self, Self)> {
        let (a, b) = UnixStream::pair()?;
        Ok((Self::new(a), Self::new(b)))
    }

    /// Another handle to the same socket, so one thread can read while another writes.
    pub fn try_clone(&self) -> io::Result<Self> {
        Ok(Self {
            stream: self.stream.try_clone()?,
            max_frame: self.max_frame,
        })
    }

    pub fn set_max_frame(&mut self, bytes: usize) {
        self.max_frame = bytes;
    }

    pub fn set_timeouts(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.stream.set_read_timeout(timeout)?;
        self.stream.set_write_timeout(timeout)
    }

    pub fn stream(&self) -> &UnixStream {
        &self.stream
    }

    pub fn into_stream(self) -> UnixStream {
        self.stream
    }

    pub fn send<M: Wire>(&mut self, message: &M) -> Result<(), IpcError> {
        self.send_with_fds(message, &[])
    }

    /// Sends one message; `fds` are duplicated into the peer by the kernel.
    pub fn send_with_fds<M: Wire>(&mut self, message: &M, fds: &[RawFd]) -> Result<(), IpcError> {
        let mut out = Encoder::framed();
        message.encode(&mut out);
        let frame = out.finish_framed();
        if frame.len() - 4 > self.max_frame {
            return Err(IpcError::TooLarge(frame.len() - 4));
        }
        let mut sent = 0;
        if !fds.is_empty() {
            assert!(fds.len() <= MAX_FDS, "too many descriptors for one message");
            // The descriptors ride on the first bytes of the frame.
            sent = send_with_rights(self.stream.as_raw_fd(), &frame, fds)?;
        }
        self.stream.write_all(&frame[sent..])?;
        Ok(())
    }

    pub fn recv<M: Wire>(&mut self) -> Result<M, IpcError> {
        // Descriptors the caller did not ask for are closed when dropped.
        self.recv_with_fds().map(|(message, _fds)| message)
    }

    pub fn recv_with_fds<M: Wire>(&mut self) -> Result<(M, Vec<OwnedFd>), IpcError> {
        let mut header = [0u8; 4];
        let mut fds = Vec::new();
        let mut got = 0;
        while got < 4 {
            let count = recv_with_rights(self.stream.as_raw_fd(), &mut header[got..], &mut fds)?;
            if count == 0 {
                return Err(if got == 0 {
                    IpcError::Closed
                } else {
                    IpcError::Io(io::ErrorKind::UnexpectedEof.into())
                });
            }
            got += count;
        }
        let length = u32::from_le_bytes(header) as usize;
        if length > self.max_frame {
            return Err(IpcError::TooLarge(length));
        }
        // Grow while reading, so a lying length cannot reserve memory the
        // peer never sends.
        let mut body = Vec::with_capacity(length.min(64 * 1024));
        (&self.stream).take(length as u64).read_to_end(&mut body)?;
        if body.len() != length {
            return Err(IpcError::Io(io::ErrorKind::UnexpectedEof.into()));
        }
        Ok((M::from_bytes(&body)?, fds))
    }
}

fn send_with_rights(socket: RawFd, data: &[u8], fds: &[RawFd]) -> io::Result<usize> {
    let fd_bytes = mem::size_of_val(fds);
    // u64 elements keep the control buffer aligned for `cmsghdr`.
    // SAFETY: CMSG_SPACE is a pure size computation.
    let space = unsafe { libc::CMSG_SPACE(fd_bytes as u32) } as usize;
    let mut control = vec![0u64; space.div_ceil(8)];
    let mut iov = libc::iovec {
        iov_base: data.as_ptr() as *mut libc::c_void,
        iov_len: data.len(),
    };
    // SAFETY: an all-zero msghdr is valid; fields are set below.
    let mut message: libc::msghdr = unsafe { mem::zeroed() };
    message.msg_iov = &mut iov;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = space as _;
    // SAFETY: msg_control points at `space` zeroed, aligned bytes, enough for one header
    // plus the descriptors that are copied in.
    unsafe {
        let header = libc::CMSG_FIRSTHDR(&message);
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = libc::CMSG_LEN(fd_bytes as u32) as _;
        ptr::copy_nonoverlapping(fds.as_ptr().cast::<u8>(), libc::CMSG_DATA(header), fd_bytes);
    }
    loop {
        // SAFETY: `message` and the buffers it points to live across the call.
        let result = unsafe { libc::sendmsg(socket, &message, libc::MSG_NOSIGNAL) };
        if result >= 0 {
            return Ok(result as usize);
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

fn recv_with_rights(socket: RawFd, buffer: &mut [u8], fds: &mut Vec<OwnedFd>) -> Result<usize, IpcError> {
    // SAFETY: CMSG_SPACE is a pure size computation.
    let space = unsafe { libc::CMSG_SPACE((MAX_FDS * mem::size_of::<RawFd>()) as u32) } as usize;
    let mut control = vec![0u64; space.div_ceil(8)];
    let mut iov = libc::iovec {
        iov_base: buffer.as_mut_ptr().cast(),
        iov_len: buffer.len(),
    };
    // SAFETY: an all-zero msghdr is valid; fields are set below.
    let mut message: libc::msghdr = unsafe { mem::zeroed() };
    message.msg_iov = &mut iov;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = space as _;
    let count = loop {
        // SAFETY: buffers outlive the call; MSG_CMSG_CLOEXEC keeps received descriptors
        // from leaking into programs this process starts later.
        let result = unsafe { libc::recvmsg(socket, &mut message, libc::MSG_CMSG_CLOEXEC) };
        if result >= 0 {
            break result as usize;
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error.into());
        }
    };
    // Take ownership of every descriptor first, so none leaks on an error path.
    // SAFETY: the kernel filled the control buffer; the walk follows the CMSG macros.
    unsafe {
        let mut header = libc::CMSG_FIRSTHDR(&message);
        while !header.is_null() {
            if (*header).cmsg_level == libc::SOL_SOCKET && (*header).cmsg_type == libc::SCM_RIGHTS {
                let data_len = (*header).cmsg_len as usize - libc::CMSG_LEN(0) as usize;
                let data = libc::CMSG_DATA(header);
                for index in 0..data_len / mem::size_of::<RawFd>() {
                    let fd = ptr::read_unaligned(data.cast::<RawFd>().add(index));
                    fds.push(OwnedFd::from_raw_fd(fd));
                }
            }
            header = libc::CMSG_NXTHDR(&message, header);
        }
    }
    if message.msg_flags & libc::MSG_CTRUNC != 0 {
        return Err(IpcError::FdsTruncated);
    }
    if fds.len() > MAX_FDS {
        fds.clear();
        return Err(IpcError::FdsTruncated);
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::Bytes;

    #[test]
    fn sends_a_message_and_a_descriptor() {
        let (mut a, mut b) = Channel::pair().unwrap();
        let (left, _right) = UnixStream::pair().unwrap();
        a.send_with_fds(&("hello".to_string(), Bytes(vec![1, 2, 3])), &[left.as_raw_fd()])
            .unwrap();
        let ((text, bytes), fds): ((String, Bytes), _) = b.recv_with_fds().unwrap();
        assert_eq!(text, "hello");
        assert_eq!(bytes.0, vec![1, 2, 3]);
        assert_eq!(fds.len(), 1);
    }

    #[test]
    fn refuses_oversized_frames_and_reports_close() {
        let (mut a, mut b) = Channel::pair().unwrap();
        b.set_max_frame(8);
        a.send(&Bytes(vec![0; 64])).unwrap();
        assert!(matches!(b.recv::<Bytes>(), Err(IpcError::TooLarge(_))));
        let (a, mut b) = Channel::pair().unwrap();
        drop(a);
        assert!(matches!(b.recv::<u32>(), Err(IpcError::Closed)));
    }
}
