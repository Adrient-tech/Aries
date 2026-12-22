//! Process sandbox for Aries.
//!
//! Two layers, both installed with plain syscalls and both optional:
//! - Landlock limits which files the process may open (needs Linux 5.13+).
//! - seccomp removes dangerous syscalls (ptrace, mount, bpf, keyctl, new
//!   user namespaces, ...).
//!
//! If the kernel lacks a layer, `apply` reports it and carries on with the
//! other one. `ARIES_SANDBOX=0` turns the whole thing off.
//!
//! Call `apply` before starting threads: Landlock is per thread and inherited
//! by children, so threads that already exist would stay unrestricted.

mod policy;

#[cfg(target_os = "linux")]
mod landlock;
#[cfg(target_os = "linux")]
mod seccomp;
#[cfg(target_os = "linux")]
mod child;

pub use policy::{
    BrowserPaths, Policy, browser_policy, helper_policy, network_helper_policy, renderer_policy,
};

#[cfg(target_os = "linux")]
pub use child::{configure_helper_child, helper_socket};

/// What happened to the filesystem layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LandlockStatus {
    /// Rules are active. `abi` is the kernel's Landlock version, `rules` the number of paths allowed.
    Enforced { abi: i64, rules: usize },
    /// The kernel cannot do it (too old, disabled, or not Linux).
    Unavailable(String),
    /// Turned off with `ARIES_SANDBOX=0`.
    Disabled,
    /// The kernel supports it but installing the rules failed.
    Failed(String),
}

/// What happened to the syscall filter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeccompStatus {
    Enforced,
    Unavailable(String),
    Disabled,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub landlock: LandlockStatus,
    pub seccomp: SeccompStatus,
}

impl Report {
    /// One line for the log.
    pub fn summary(&self) -> String {
        format!("landlock: {:?}; seccomp: {:?}", self.landlock, self.seccomp)
    }
}

/// True unless `ARIES_SANDBOX=0` is set.
pub fn enabled() -> bool {
    !std::env::var_os("ARIES_SANDBOX").is_some_and(|value| value == "0")
}

/// Install the sandbox for the current process (and every thread and child
/// that follows). Never fails the caller: problems come back in the report.
pub fn apply(policy: &Policy) -> Report {
    if !enabled() {
        return Report {
            landlock: LandlockStatus::Disabled,
            seccomp: SeccompStatus::Disabled,
        };
    }
    apply_platform(policy)
}

#[cfg(target_os = "linux")]
fn apply_platform(policy: &Policy) -> Report {
    // Filesystem rules first, so a seccomp filter never has to allow the
    // landlock syscalls themselves.
    let landlock = match landlock::abi_version() {
        Err(error) => LandlockStatus::Unavailable(error.to_string()),
        Ok(abi) => match landlock::restrict(policy, abi) {
            Ok(rules) => LandlockStatus::Enforced { abi, rules },
            Err(error) => LandlockStatus::Failed(error.to_string()),
        },
    };
    let seccomp = match seccomp::install(policy) {
        Ok(()) => SeccompStatus::Enforced,
        Err(error) => SeccompStatus::Failed(error.to_string()),
    };
    Report { landlock, seccomp }
}

#[cfg(not(target_os = "linux"))]
fn apply_platform(_policy: &Policy) -> Report {
    Report {
        landlock: LandlockStatus::Unavailable("not Linux".into()),
        seccomp: SeccompStatus::Unavailable("not Linux".into()),
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn browser_policy_names_the_profile_and_tmp() {
        let paths = BrowserPaths {
            profile_dir: Some("/home/a/profile".into()),
            ..BrowserPaths::default()
        };
        let policy = browser_policy(&paths);
        assert!(policy.write.iter().any(|path| path.ends_with("profile")));
        assert!(policy.write.iter().any(|path| path == std::path::Path::new("/tmp")));
        assert!(!policy.strict);
    }

    #[test]
    fn network_helper_keeps_sockets_but_not_the_profile() {
        let policy = network_helper_policy(Some(std::path::Path::new("/tmp/aries-cache")));
        assert!(policy.strict && policy.network);
        assert!(policy.write.iter().all(|path| path.starts_with("/tmp") || path == std::path::Path::new("/dev/null")));
    }

    #[test]
    fn renderer_policy_drops_downloads() {
        let paths = BrowserPaths {
            downloads_dir: Some("/home/a/Downloads".into()),
            ..BrowserPaths::default()
        };
        let policy = renderer_policy(&paths);
        assert!(!policy.write.iter().any(|path| path.ends_with("Downloads")));
    }

    #[test]
    fn helper_policy_is_strict_and_tiny() {
        let policy = helper_policy("test");
        assert!(policy.strict);
        assert!(policy.write.len() <= 1);
    }
}
