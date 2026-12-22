//! A seccomp-BPF syscall filter written by hand (no extra crates).
//!
//! It is a deny-list on top of "allow everything else": the browser needs a
//! wide set of syscalls (threads, sockets, memfd, mmap with PROT_EXEC for the
//! V8 JIT, GPU ioctls), so the filter removes the ones that only help an
//! attacker escape or take over the machine. Denied calls fail with `EPERM`
//! and do not kill the process, so a library probing a feature keeps working.

use std::io;

use crate::policy::Policy;

// BPF opcodes (linux/bpf_common.h).
const LD_W_ABS: u16 = 0x20;
const JEQ_K: u16 = 0x15;
const JGE_K: u16 = 0x35;
const JSET_K: u16 = 0x45;
const RET_K: u16 = 0x06;

// seccomp return values (linux/seccomp.h).
const RET_ALLOW: u32 = 0x7fff_0000;
const RET_KILL_PROCESS: u32 = 0x8000_0000;
const RET_ERRNO: u32 = 0x0005_0000;

// struct seccomp_data offsets.
const OFFSET_NR: u32 = 0;
const OFFSET_ARCH: u32 = 4;
const OFFSET_ARG0_LOW: u32 = 16;

#[cfg(target_arch = "x86_64")]
const AUDIT_ARCH: u32 = 0xC000_003E;
#[cfg(target_arch = "aarch64")]
const AUDIT_ARCH: u32 = 0xC000_00B7;

/// clone() flags that create new namespaces. A new user namespace gives the
/// caller fake root, which widens the kernel attack surface.
const CLONE_NAMESPACE_FLAGS: u32 = 0x0002_0000 // NEWNS
    | 0x0200_0000 // NEWCGROUP
    | 0x0400_0000 // NEWUTS
    | 0x0800_0000 // NEWIPC
    | 0x1000_0000 // NEWUSER
    | 0x2000_0000 // NEWPID
    | 0x4000_0000; // NEWNET

#[repr(C)]
#[derive(Clone, Copy)]
struct SockFilter {
    code: u16,
    jt: u8,
    jf: u8,
    k: u32,
}

#[repr(C)]
struct SockFprog {
    len: u16,
    filter: *const SockFilter,
}

#[derive(Clone, Copy)]
enum Jump {
    /// Continue with the next instruction.
    Next,
    Allow,
    Deny,
    NoSys,
    Kill,
}

struct Ins {
    code: u16,
    jt: Jump,
    jf: Jump,
    k: u32,
}

fn load(offset: u32) -> Ins {
    Ins { code: LD_W_ABS, jt: Jump::Next, jf: Jump::Next, k: offset }
}

fn jump_if(code: u16, k: u32, yes: Jump, no: Jump) -> Ins {
    Ins { code, jt: yes, jf: no, k }
}

/// Syscalls refused for every Aries process.
fn denied_syscalls() -> Vec<libc::c_long> {
    let mut list = vec![
        // Debugging and reading other processes' memory.
        libc::SYS_ptrace,
        libc::SYS_process_vm_readv,
        libc::SYS_process_vm_writev,
        libc::SYS_kcmp,
        // Mounts, root changes, namespaces.
        libc::SYS_mount,
        libc::SYS_umount2,
        libc::SYS_pivot_root,
        libc::SYS_chroot,
        libc::SYS_unshare,
        libc::SYS_setns,
        // Kernel image, modules, system state.
        libc::SYS_kexec_load,
        libc::SYS_kexec_file_load,
        libc::SYS_init_module,
        libc::SYS_finit_module,
        libc::SYS_delete_module,
        libc::SYS_reboot,
        libc::SYS_swapon,
        libc::SYS_swapoff,
        libc::SYS_acct,
        libc::SYS_quotactl,
        libc::SYS_syslog,
        libc::SYS_vhangup,
        libc::SYS_settimeofday,
        libc::SYS_clock_settime,
        libc::SYS_clock_adjtime,
        libc::SYS_adjtimex,
        // Kernel attack surface a browser has no use for.
        libc::SYS_bpf,
        libc::SYS_perf_event_open,
        libc::SYS_userfaultfd,
        libc::SYS_open_by_handle_at,
        libc::SYS_name_to_handle_at,
        // Kernel keyring.
        libc::SYS_keyctl,
        libc::SYS_add_key,
        libc::SYS_request_key,
        // Changing the execution domain (legacy personalities weaken ASLR).
        libc::SYS_personality,
        // Newer syscalls by number (identical on x86_64 and aarch64).
        425, // io_uring_setup
        426, // io_uring_enter
        427, // io_uring_register
        428, // open_tree
        429, // move_mount
        430, // fsopen
        431, // fsconfig
        432, // fsmount
        433, // fspick
        438, // pidfd_getfd
        442, // mount_setattr
    ];
    #[cfg(target_arch = "x86_64")]
    list.extend([libc::SYS_iopl, libc::SYS_ioperm, libc::SYS_modify_ldt]);
    list
}

/// Extra syscalls refused for helper processes that only use a socket they
/// were handed: no new sockets, no connecting, no starting programs.
fn strict_syscalls(network: bool) -> Vec<libc::c_long> {
    let mut list = vec![
        libc::SYS_bind,
        libc::SYS_listen,
        libc::SYS_execve,
        libc::SYS_execveat,
    ];
    // The network helper accepts connections on the listening socket the
    // browser made for it; it may not create a listener itself.
    if !network {
        list.extend([
            libc::SYS_socket,
            libc::SYS_connect,
            libc::SYS_accept,
            libc::SYS_accept4,
        ]);
    }
    list
}

fn build(policy: &Policy) -> io::Result<Vec<SockFilter>> {
    let mut program = vec![
        // Wrong architecture (32-bit compat on x86_64): the number tables differ, so refuse.
        load(OFFSET_ARCH),
        jump_if(JEQ_K, AUDIT_ARCH, Jump::Next, Jump::Kill),
        load(OFFSET_NR),
    ];
    // x32 ABI syscalls have bit 30 set and reuse other numbers.
    #[cfg(target_arch = "x86_64")]
    program.push(jump_if(JGE_K, 0x4000_0000, Jump::Deny, Jump::Next));

    let mut denied = denied_syscalls();
    if policy.strict {
        denied.extend(strict_syscalls(policy.network));
    }
    for number in denied {
        program.push(jump_if(JEQ_K, number as u32, Jump::Deny, Jump::Next));
    }
    // clone3 takes its flags through a pointer the filter cannot read. Answer
    // ENOSYS so glibc falls back to clone(), whose flags are checked below.
    program.push(jump_if(JEQ_K, libc::SYS_clone3 as u32, Jump::NoSys, Jump::Next));
    // clone with namespace flags is denied; every other call is allowed.
    program.push(jump_if(JEQ_K, libc::SYS_clone as u32, Jump::Next, Jump::Allow));
    program.push(load(OFFSET_ARG0_LOW));
    program.push(jump_if(JSET_K, CLONE_NAMESPACE_FLAGS, Jump::Deny, Jump::Allow));

    // Return instructions that the jumps above point to.
    let allow_at = program.len();
    let deny_at = allow_at + 1;
    let nosys_at = allow_at + 2;
    let kill_at = allow_at + 3;
    let target = |jump: Jump, from: usize| -> io::Result<u8> {
        let to = match jump {
            Jump::Next => return Ok(0),
            Jump::Allow => allow_at,
            Jump::Deny => deny_at,
            Jump::NoSys => nosys_at,
            Jump::Kill => kill_at,
        };
        u8::try_from(to - from - 1)
            .map_err(|_| io::Error::other("seccomp program too long for one jump"))
    };

    let mut filters = Vec::with_capacity(program.len() + 4);
    for (index, ins) in program.iter().enumerate() {
        filters.push(SockFilter {
            code: ins.code,
            jt: target(ins.jt, index)?,
            jf: target(ins.jf, index)?,
            k: ins.k,
        });
    }
    let ret = |k| SockFilter { code: RET_K, jt: 0, jf: 0, k };
    filters.push(ret(RET_ALLOW));
    filters.push(ret(RET_ERRNO | libc::EPERM as u32));
    filters.push(ret(RET_ERRNO | libc::ENOSYS as u32));
    filters.push(ret(RET_KILL_PROCESS));
    Ok(filters)
}

/// Install the filter on every thread of the process.
pub fn install(policy: &Policy) -> io::Result<()> {
    let filters = build(policy)?;
    let program = SockFprog {
        len: u16::try_from(filters.len()).map_err(|_| io::Error::other("seccomp program too long"))?,
        filter: filters.as_ptr(),
    };
    // Required before installing a filter without CAP_SYS_ADMIN.
    // SAFETY: plain prctl with integer arguments.
    if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1 as libc::c_ulong, 0 as libc::c_ulong, 0 as libc::c_ulong, 0 as libc::c_ulong) } != 0 {
        return Err(io::Error::last_os_error());
    }
    const SECCOMP_SET_MODE_FILTER: libc::c_ulong = 1;
    const SECCOMP_FILTER_FLAG_TSYNC: libc::c_ulong = 1;
    // SAFETY: program points at a valid filter array that outlives the call.
    let result = unsafe {
        libc::syscall(
            libc::SYS_seccomp,
            SECCOMP_SET_MODE_FILTER,
            SECCOMP_FILTER_FLAG_TSYNC,
            &program as *const SockFprog,
        )
    };
    if result == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if result > 0 {
        // TSYNC returns the id of a thread that could not be synchronized.
        return Err(io::Error::other("a thread could not take the seccomp filter"));
    }
    if matches!(error.raw_os_error(), Some(libc::ENOSYS | libc::EINVAL)) {
        // Older kernel without the seccomp syscall: use prctl (this thread only).
        // SAFETY: same filter program, passed as the prctl argument.
        let result = unsafe {
            libc::prctl(
                libc::PR_SET_SECCOMP,
                2 as libc::c_ulong, // SECCOMP_MODE_FILTER
                &program as *const SockFprog,
            )
        };
        if result == 0 {
            return Ok(());
        }
        return Err(io::Error::last_os_error());
    }
    Err(error)
}
