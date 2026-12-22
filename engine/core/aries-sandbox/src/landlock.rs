//! Landlock filesystem restrictions through raw syscalls (Linux 5.13+).
//!
//! Landlock lets an unprivileged process give up filesystem access for itself
//! and every child it starts later. Rules are an allow-list: whatever no rule
//! names is denied. The restriction is per thread and inherited, so it must be
//! installed before the process starts other threads.

use std::{ffi::CString, io, mem, os::unix::ffi::OsStrExt, path::Path};

use crate::policy::Policy;

// Syscall numbers are the same on every architecture Aries targets.
const SYS_LANDLOCK_CREATE_RULESET: libc::c_long = 444;
const SYS_LANDLOCK_ADD_RULE: libc::c_long = 445;
const SYS_LANDLOCK_RESTRICT_SELF: libc::c_long = 446;

const CREATE_RULESET_VERSION: u32 = 1 << 0;
const RULE_PATH_BENEATH: u32 = 1;

const EXECUTE: u64 = 1 << 0;
const WRITE_FILE: u64 = 1 << 1;
const READ_FILE: u64 = 1 << 2;
const READ_DIR: u64 = 1 << 3;
const REMOVE_DIR: u64 = 1 << 4;
const REMOVE_FILE: u64 = 1 << 5;
const MAKE_CHAR: u64 = 1 << 6;
const MAKE_DIR: u64 = 1 << 7;
const MAKE_REG: u64 = 1 << 8;
const MAKE_SOCK: u64 = 1 << 9;
const MAKE_FIFO: u64 = 1 << 10;
const MAKE_BLOCK: u64 = 1 << 11;
const MAKE_SYM: u64 = 1 << 12;
/// ABI 2: moving or linking files between directories.
const REFER: u64 = 1 << 13;
/// ABI 3: truncating files.
const TRUNCATE: u64 = 1 << 14;
// ABI 5 adds IOCTL_DEV. It is deliberately not handled: GPU drivers issue
// device ioctls on /dev/dri and the NVIDIA nodes, and those must keep working.

const READ: u64 = READ_FILE | READ_DIR;
const WRITE: u64 = READ
    | WRITE_FILE
    | REMOVE_DIR
    | REMOVE_FILE
    | MAKE_CHAR
    | MAKE_DIR
    | MAKE_REG
    | MAKE_SOCK
    | MAKE_FIFO
    | MAKE_BLOCK
    | MAKE_SYM
    | REFER
    | TRUNCATE;
/// Rights that make sense on a file (the rest only apply to directories).
const FILE_RIGHTS: u64 = EXECUTE | WRITE_FILE | READ_FILE | TRUNCATE;

#[repr(C)]
struct RulesetAttr {
    handled_access_fs: u64,
}

/// ABI 4 adds network rules: the attribute grows by one field.
#[repr(C)]
struct RulesetAttrNet {
    handled_access_fs: u64,
    handled_access_net: u64,
}

/// ABI 4: connecting TCP sockets. Handled without any rule means "never".
const NET_CONNECT_TCP: u64 = 1 << 1;

#[repr(C, packed)]
struct PathBeneathAttr {
    allowed_access: u64,
    parent_fd: i32,
}

/// The newest Landlock ABI the running kernel supports.
/// `ENOSYS` means the kernel is too old, `EOPNOTSUPP` that Landlock is disabled.
pub fn abi_version() -> io::Result<i64> {
    // SAFETY: a null attribute with the VERSION flag only queries the ABI.
    let result = unsafe {
        libc::syscall(
            SYS_LANDLOCK_CREATE_RULESET,
            std::ptr::null::<RulesetAttr>(),
            0usize,
            CREATE_RULESET_VERSION,
        )
    };
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(i64::from(result))
    }
}

/// Everything this ABI can restrict. Rights the kernel does not know are left out
/// so the same policy runs on older kernels.
fn handled_rights(abi: i64) -> u64 {
    let mut rights = EXECUTE | WRITE | READ;
    if abi < 3 {
        rights &= !TRUNCATE;
    }
    if abi < 2 {
        rights &= !REFER;
    }
    rights
}

struct Fd(i32);

impl Drop for Fd {
    fn drop(&mut self) {
        // SAFETY: the descriptor is owned by this wrapper and closed once.
        unsafe { libc::close(self.0) };
    }
}

fn open_path(path: &Path) -> io::Result<Fd> {
    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // O_PATH: only names the location, grants no access by itself. Symlinks are followed.
    // SAFETY: c_path is a valid NUL-terminated string.
    let fd = unsafe { libc::open(c_path.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(Fd(fd))
    }
}

fn is_directory(fd: &Fd) -> bool {
    // SAFETY: stat is plain data and fd is open.
    unsafe {
        let mut stat: libc::stat = mem::zeroed();
        libc::fstat(fd.0, &mut stat) == 0 && (stat.st_mode & libc::S_IFMT) == libc::S_IFDIR
    }
}

fn add_rule(ruleset: &Fd, path: &Path, access: u64, handled: u64) -> io::Result<()> {
    let target = open_path(path)?;
    let mut access = access & handled;
    if !is_directory(&target) {
        access &= FILE_RIGHTS;
    }
    if access == 0 {
        return Ok(());
    }
    let attr = PathBeneathAttr {
        allowed_access: access,
        parent_fd: target.0,
    };
    // SAFETY: attr is a valid path_beneath_attr for the duration of the call.
    let result = unsafe {
        libc::syscall(
            SYS_LANDLOCK_ADD_RULE,
            ruleset.0,
            RULE_PATH_BENEATH,
            &attr as *const PathBeneathAttr,
            0u32,
        )
    };
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Restrict this thread (and later children) to the paths in `policy`.
/// Paths that do not exist are skipped. Returns how many rules were added.
pub fn restrict(policy: &Policy, abi: i64) -> io::Result<usize> {
    let handled = handled_rights(abi);
    // With `deny_tcp_connect` on a kernel with Landlock ABI 4+, TCP connect is
    // handled with no rule allowing it: the process (and its children) can
    // only reach the network through the network helper's socket.
    let raw = if policy.deny_tcp_connect && abi >= 4 {
        let attr = RulesetAttrNet {
            handled_access_fs: handled,
            handled_access_net: NET_CONNECT_TCP,
        };
        // SAFETY: attr is a valid ABI 4 ruleset_attr and the size matches it.
        unsafe {
            libc::syscall(
                SYS_LANDLOCK_CREATE_RULESET,
                &attr as *const RulesetAttrNet,
                mem::size_of::<RulesetAttrNet>(),
                0u32,
            )
        }
    } else {
        let attr = RulesetAttr {
            handled_access_fs: handled,
        };
        // SAFETY: attr is a valid ruleset_attr and the size matches it.
        unsafe {
            libc::syscall(
                SYS_LANDLOCK_CREATE_RULESET,
                &attr as *const RulesetAttr,
                mem::size_of::<RulesetAttr>(),
                0u32,
            )
        }
    };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    let ruleset = Fd(raw as i32);

    let mut added = 0;
    let groups: [(&[std::path::PathBuf], u64); 3] = [
        (policy.read.as_slice(), READ),
        (policy.exec.as_slice(), READ | EXECUTE),
        (policy.write.as_slice(), WRITE),
    ];
    for (paths, access) in groups {
        for path in paths {
            match add_rule(&ruleset, path, access, handled) {
                Ok(()) => added += 1,
                // Missing or unreadable paths simply stay denied.
                Err(error) if is_skippable(&error) => {}
                Err(error) => return Err(error),
            }
        }
    }

    // Required before restrict_self for an unprivileged process.
    // SAFETY: plain prctl with integer arguments.
    if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1 as libc::c_ulong, 0 as libc::c_ulong, 0 as libc::c_ulong, 0 as libc::c_ulong) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: ruleset is a valid Landlock ruleset descriptor.
    if unsafe { libc::syscall(SYS_LANDLOCK_RESTRICT_SELF, ruleset.0, 0u32) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(added)
}

fn is_skippable(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(libc::ENOENT | libc::EACCES | libc::ENOTDIR | libc::ELOOP | libc::ENAMETOOLONG | libc::EPERM)
    )
}
