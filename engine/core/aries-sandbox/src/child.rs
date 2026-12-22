//! Small unsafe helpers for starting and running helper processes, so the
//! browser crate does not need its own libc dependency.

use std::{
    io,
    os::unix::{io::{FromRawFd, RawFd}, net::UnixStream, process::CommandExt},
    process::Command,
};

/// Make `fd` appear as descriptor `target` in the child, and have the kernel
/// kill the child when the parent dies (so helpers never outlive the browser).
pub fn configure_helper_child(command: &mut Command, fd: RawFd, target: RawFd) {
    // SAFETY: the closure runs between fork and exec and only calls
    // async-signal-safe functions (dup2, fcntl, prctl).
    unsafe {
        command.pre_exec(move || {
            if fd == target {
                // Already in place: just keep it open across exec.
                let flags = libc::fcntl(fd, libc::F_GETFD);
                if flags < 0 || libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                    return Err(io::Error::last_os_error());
                }
            } else if libc::dup2(fd, target) < 0 {
                return Err(io::Error::last_os_error());
            }
            libc::prctl(
                libc::PR_SET_PDEATHSIG,
                libc::SIGKILL as libc::c_ulong,
                0 as libc::c_ulong,
                0 as libc::c_ulong,
                0 as libc::c_ulong,
            );
            Ok(())
        });
    }
}

/// Take ownership of the socket the parent left at descriptor `fd`.
///
/// Call once, at the start of a helper process. Descriptor `fd` must be the
/// socket passed by `configure_helper_child`; a wrong number would take over an
/// unrelated descriptor.
pub fn helper_socket(fd: RawFd) -> io::Result<UnixStream> {
    // Check it is open before taking ownership.
    // SAFETY: F_GETFD only reads descriptor flags.
    if unsafe { libc::fcntl(fd, libc::F_GETFD) } < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the descriptor is open and, by contract, handed to this process alone.
    Ok(unsafe { UnixStream::from_raw_fd(fd) })
}
