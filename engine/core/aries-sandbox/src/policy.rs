//! What a sandboxed process may touch. Plain data; `landlock.rs` and
//! `seccomp.rs` enforce it.

use std::path::{Path, PathBuf};

/// A set of filesystem rules plus the syscall-filter strictness.
#[derive(Debug, Clone, Default)]
pub struct Policy {
    /// Name used in log lines.
    pub name: &'static str,
    /// Read files and list directories.
    pub read: Vec<PathBuf>,
    /// Read, and also execute or map as executable code (libraries, helper binaries).
    pub exec: Vec<PathBuf>,
    /// Read, create, write, remove and rename. Never executable.
    pub write: Vec<PathBuf>,
    /// Also block creating sockets, listening and exec. For helper processes
    /// that only talk over a socket they were handed at start.
    pub strict: bool,
    /// With `strict`: still allow creating sockets and connecting (the network
    /// helper). Listening, accepting and exec stay blocked.
    pub network: bool,
    /// Refuse TCP connect for this process and its children (Landlock ABI 4+,
    /// Linux 6.7+). Used when all traffic goes through the network helper.
    pub deny_tcp_connect: bool,
}

impl Policy {
    pub fn new(name: &'static str) -> Self {
        Self {
            name,
            ..Self::default()
        }
    }

    pub fn allow_read(&mut self, path: impl Into<PathBuf>) -> &mut Self {
        self.read.push(path.into());
        self
    }

    pub fn allow_exec(&mut self, path: impl Into<PathBuf>) -> &mut Self {
        self.exec.push(path.into());
        self
    }

    pub fn allow_write(&mut self, path: impl Into<PathBuf>) -> &mut Self {
        self.write.push(path.into());
        self
    }
}

/// Directories the browser process already knows when it starts.
#[derive(Debug, Clone, Default)]
pub struct BrowserPaths {
    /// `--profile-dir`, when given.
    pub profile_dir: Option<PathBuf>,
    /// `~/.cache/aries`.
    pub cache_dir: Option<PathBuf>,
    /// `~/.config/aries`.
    pub config_dir: Option<PathBuf>,
    /// The downloads folder.
    pub downloads_dir: Option<PathBuf>,
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn env_path_list(name: &str) -> Vec<PathBuf> {
    std::env::var_os(name)
        .map(|value| std::env::split_paths(&value).collect())
        .unwrap_or_default()
}

/// The policy for the main browser process (window, GPU, engine threads).
///
/// The browser needs the display server, GPU drivers and fonts, so this is a
/// filesystem allow-list, not a jail: it keeps the user's documents, SSH keys
/// and browser-unrelated dotfiles out of reach of a compromised renderer or
/// script engine. Extra paths can be added with `ARIES_SANDBOX_EXTRA_READ` and
/// `ARIES_SANDBOX_EXTRA_WRITE` (colon-separated), and `ARIES_SANDBOX_READ_HOME=1`
/// allows reading the whole home folder (for file:// pages and uploads).
pub fn browser_policy(paths: &BrowserPaths) -> Policy {
    let mut policy = Policy::new("browser");
    let home = env_path("HOME");

    // Programs and libraries: this executable, system libraries, GPU drivers
    // (they live under /usr/lib, /usr/lib64 and /opt), helper tools such as xdg-open.
    for dir in ["/usr", "/lib", "/lib32", "/lib64", "/bin", "/sbin", "/opt", "/snap"] {
        policy.allow_exec(dir);
    }
    if let Ok(executable) = std::env::current_exe() {
        if let Some(dir) = executable.parent() {
            policy.allow_exec(dir);
        }
        policy.allow_exec(executable);
    }

    // System configuration, TLS roots, fonts, GPU and device information.
    for path in [
        "/etc",
        "/etc/ssl",
        "/usr/share/fonts",
        "/usr/share/vulkan",
        "/usr/share/glvnd",
        "/usr/share/drirc.d",
        "/usr/share/X11",
        "/usr/share/icons",
        "/usr/share/zoneinfo",
        "/sys",
        "/run",
        "/var/lib",
        "/var/cache/fontconfig",
        "/dev/dri",
    ] {
        policy.allow_read(path);
    }

    // /proc/self plus the few global files libc, V8 and the allocator read.
    // Not the whole of /proc: other processes' environment stays hidden.
    for path in [
        "/proc/self",
        "/proc/thread-self",
        "/proc/cpuinfo",
        "/proc/meminfo",
        "/proc/stat",
        "/proc/version",
        "/proc/loadavg",
        "/proc/uptime",
        "/proc/filesystems",
        "/proc/sys",
        "/proc/pressure",
    ] {
        policy.allow_read(path);
    }

    // Device nodes: /dev/null, /dev/urandom, /dev/shm (shared memory), GPU
    // render nodes and NVIDIA nodes. Opening needs read and write; creating
    // new nodes is not granted.
    policy.allow_write("/dev/shm");
    for device in ["/dev/null", "/dev/zero", "/dev/full", "/dev/tty"] {
        policy.allow_write(device);
    }
    policy.allow_read("/dev/random");
    policy.allow_read("/dev/urandom");
    policy.allow_write("/dev/dri");
    for entry in std::fs::read_dir("/dev").into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        // GPU nodes, sound (ALSA when there is no sound server socket) and
        // capture devices (cameras). Opening a camera still goes through the
        // page's permission prompt.
        if name.starts_with("nvidia")
            || name.starts_with("kfd")
            || name == "snd"
            || name.starts_with("video")
            || name.starts_with("media")
            || name.starts_with("v4l-subdev")
        {
            policy.allow_write(entry.path());
        }
    }

    // Writable scratch space. Not executable.
    policy.allow_write("/tmp");
    policy.allow_write("/var/tmp");
    if let Some(tmpdir) = env_path("TMPDIR") {
        // A custom TMPDIR must stay writable, or temporary storage fails.
        policy.allow_write(tmpdir);
    }
    if let Some(runtime) = env_path("XDG_RUNTIME_DIR") {
        // Wayland, PipeWire and D-Bus sockets live here.
        policy.allow_write(runtime);
    }

    // Aries's own data.
    for dir in [
        &paths.profile_dir,
        &paths.cache_dir,
        &paths.config_dir,
        &paths.downloads_dir,
    ]
    .into_iter()
    .flatten()
    {
        policy.allow_write(dir);
    }

    // GPU shader caches and font caches that drivers write next to the
    // browser's own cache folder.
    if let Some(cache_home) = paths.cache_dir.as_deref().and_then(Path::parent) {
        for name in [
            "mesa_shader_cache",
            "mesa_shader_cache_db",
            "radv_builtin_shaders",
            "nvidia",
            "AMD",
            "fontconfig",
        ] {
            policy.allow_write(cache_home.join(name));
        }
    }

    if let Some(home) = &home {
        for relative in [
            ".nv",
            ".local/share/fonts",
            ".fonts",
            ".config/fontconfig",
            ".local/share/icons",
            ".icons",
            ".config/user-dirs.dirs",
            ".config/user-dirs.locale",
            ".config/gtk-3.0",
            ".config/gtk-4.0",
            ".Xauthority",
        ] {
            // ~/.nv holds the NVIDIA shader cache, which the driver writes.
            if relative == ".nv" {
                policy.allow_write(home.join(relative));
            } else {
                policy.allow_read(home.join(relative));
            }
        }
    }
    if let Some(authority) = env_path("XAUTHORITY") {
        policy.allow_read(authority);
    }
    for dir in env_path_list("XCURSOR_PATH") {
        policy.allow_read(dir);
    }
    for dir in env_path_list("XDG_DATA_DIRS") {
        policy.allow_read(dir);
    }
    if let Some(dir) = env_path("XDG_DATA_HOME") {
        policy.allow_read(dir.join("fonts"));
        policy.allow_read(dir.join("icons"));
    }

    if std::env::var_os("ARIES_SANDBOX_READ_HOME").is_some_and(|value| value == "1")
        && let Some(home) = &home
    {
        policy.allow_read(home);
    }
    for dir in env_path_list("ARIES_SANDBOX_EXTRA_READ") {
        policy.allow_read(dir);
    }
    for dir in env_path_list("ARIES_SANDBOX_EXTRA_WRITE") {
        policy.allow_write(dir);
    }
    policy
}

/// The policy for a decode helper: no files at all, no new sockets, no exec.
/// It reads encoded bytes from, and writes pixels to, the socket it inherited.
pub fn helper_policy(name: &'static str) -> Policy {
    let mut policy = Policy::new(name);
    policy.strict = true;
    // /proc/self lets the allocator and libc read their own limits.
    policy.allow_read("/proc/self");
    policy.allow_write("/dev/null");
    policy.allow_read("/dev/urandom");
    policy
}

/// The policy for the network helper (RequestServer-like process): it may open
/// sockets and connect, read TLS roots and resolver files, and write only its
/// own cache folder. No profile, downloads, display server or GPU paths, no
/// listening sockets and no exec.
pub fn network_helper_policy(cache_dir: Option<&Path>) -> Policy {
    let mut policy = helper_policy("network");
    policy.network = true;
    // System libraries: glibc loads name-service plugins at run time.
    for dir in ["/usr/lib", "/usr/lib64", "/lib", "/lib64", "/usr/libexec"] {
        policy.allow_exec(dir);
    }
    for path in [
        "/etc/ssl",
        "/etc/pki",
        "/etc/ca-certificates",
        "/usr/share/ca-certificates",
        "/etc/resolv.conf",
        // resolv.conf is usually a link into one of these.
        "/run/systemd/resolve",
        "/run/NetworkManager",
        "/run/resolvconf",
        "/etc/hosts",
        "/etc/nsswitch.conf",
        "/etc/host.conf",
        "/etc/gai.conf",
        "/etc/services",
        "/etc/protocols",
        "/etc/ld.so.cache",
        "/etc/localtime",
        "/proc/sys/net",
        "/proc/meminfo",
        "/proc/cpuinfo",
    ] {
        policy.allow_read(path);
    }
    if let Some(dir) = cache_dir {
        policy.allow_write(dir);
    }
    for dir in env_path_list("ARIES_SANDBOX_EXTRA_READ") {
        policy.allow_read(dir);
    }
    policy
}

/// The policy for a renderer process (one site). It runs the same engine as
/// the browser process, so it is the browser policy minus the user's
/// downloads folder: a compromised page cannot drop files there. Network
/// access stays allowed because the engine fetches its own subresources today.
pub fn renderer_policy(paths: &BrowserPaths) -> Policy {
    let mut paths = paths.clone();
    paths.downloads_dir = None;
    let mut policy = browser_policy(&paths);
    policy.name = "renderer";
    policy
}
