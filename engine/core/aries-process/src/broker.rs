//! Network broker: the network helper owns every TCP connection and DNS
//! lookup of the processes that use it.
//!
//! The browser (before its sandbox is applied) creates a Unix listening socket
//! in a private folder, starts the network helper and hands it the listener.
//! The helper answers SOCKS5 CONNECT on it: it resolves the host name, opens the
//! TCP connection and relays bytes. Every libcurl user in the browser and its
//! renderer processes is pointed at it through the standard proxy variables
//! (`socks5h://localhost/<socket path>`, a libcurl Unix-socket SOCKS proxy), and
//! Landlock can then forbid TCP connect in those processes altogether.
//!
//! TLS and HTTP stay in the process that made the request; see the design note.

use std::{
    io::{self, Read, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpStream, ToSocketAddrs},
    os::unix::{
        fs::PermissionsExt,
        io::{AsRawFd, OwnedFd},
        net::{UnixListener, UnixStream},
    },
    path::Path,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use crate::{
    net::ToHelper,
    spawn::{HelperProcess, spawn_helper},
};

/// Most relayed connections at once; more are refused.
const MAX_CONNECTIONS: usize = 768;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// Relay threads only copy bytes; a small stack keeps them light.
const RELAY_STACK: usize = 64 * 1024;

static BROKER: OnceLock<Mutex<Option<HelperProcess>>> = OnceLock::new();
static PROXY_URL: OnceLock<String> = OnceLock::new();
/// The listening socket stays open in the browser, so a restarted helper can
/// take over the same address and connections that arrived meanwhile wait in
/// the kernel's queue.
static LISTENER: OnceLock<OwnedFd> = OnceLock::new();

/// The proxy URL of the running broker, if this process started one or
/// inherited `ARIES_NET_BROKER` from its parent.
pub fn proxy_url() -> Option<String> {
    PROXY_URL
        .get()
        .cloned()
        .or_else(|| std::env::var("ARIES_NET_BROKER").ok().filter(|value| !value.is_empty()))
}

/// Whether the user already configured a proxy. The broker then stays off,
/// so the user's proxy keeps working unchanged.
fn user_proxy_configured() -> bool {
    ["http_proxy", "https_proxy", "HTTPS_PROXY", "all_proxy", "ALL_PROXY"]
        .iter()
        .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
}

fn percent_encode_path(path: &Path) -> String {
    let mut out = String::new();
    for byte in path.as_os_str().as_encoded_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char)
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// Starts the broker and points this process's proxy variables at it.
/// Must run before threads start (it changes the environment) and before
/// the sandbox (the helper must not inherit a TCP-connect ban).
/// Returns the proxy URL, or `None` when the broker could not start or a user
/// proxy is configured (then nothing changes).
pub fn start(dir: &Path) -> Option<String> {
    if user_proxy_configured() {
        eprintln!("aries: a proxy is configured; the network broker stays off");
        return None;
    }
    match start_inner(dir) {
        Ok(url) => Some(url),
        Err(error) => {
            eprintln!("aries: network broker did not start: {error}");
            None
        }
    }
}

fn start_inner(dir: &Path) -> io::Result<String> {
    std::fs::create_dir_all(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    let path = dir.join(format!("net-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    let mut helper = spawn_helper("network", &[], Some(Duration::from_secs(10)))?;
    helper
        .channel
        .send_with_fds(&ToHelper::ServeBroker, &[listener.as_raw_fd()])
        .map_err(|error| io::Error::other(error.to_string()))?;
    // The helper holds its own copy of the listener now; keep ours for restarts.
    let _ = LISTENER.set(OwnedFd::from(listener));
    let url = format!("socks5h://localhost{}", percent_encode_path(&path));
    // SAFETY: called before the browser starts any thread (see the doc comment),
    // so no other thread reads the environment concurrently.
    unsafe {
        for name in ["http_proxy", "https_proxy", "HTTPS_PROXY", "all_proxy", "ALL_PROXY"] {
            std::env::set_var(name, &url);
        }
        // Everything goes through the broker, loopback included (the internal
        // pages server is reached through it too).
        std::env::remove_var("no_proxy");
        std::env::remove_var("NO_PROXY");
        std::env::set_var("ARIES_NET_BROKER", &url);
    }
    let _ = BROKER.set(Mutex::new(Some(helper)));
    let _ = PROXY_URL.set(url.clone());
    // A renderer or the browser cannot open TCP connections itself once the
    // sandbox is on, so a dead broker would cut every page off: restart it.
    if let Err(error) = std::thread::Builder::new()
        .name("aries-net-broker-watch".into())
        .spawn(watch_broker)
    {
        eprintln!("aries: broker watcher did not start: {error}");
    }
    Ok(url)
}

/// Restarts the network helper when it exits, with a growing pause between
/// quick failures (1 s up to 10 s) and a reset once it has run for a while.
fn watch_broker() {
    let mut pause = Duration::from_secs(1);
    let mut started = std::time::Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(250));
        let Some(cell) = BROKER.get() else { return };
        let Ok(mut guard) = cell.lock() else { return };
        let dead = match guard.as_mut() {
            Some(helper) => matches!(helper.child.try_wait(), Ok(Some(_)) | Err(_)),
            None => true,
        };
        if !dead {
            continue;
        }
        eprintln!("aries: network helper exited; restarting it");
        *guard = None;
        drop(guard);
        if started.elapsed() > Duration::from_secs(60) {
            pause = Duration::from_secs(1);
        }
        std::thread::sleep(pause);
        pause = (pause * 2).min(Duration::from_secs(10));
        let Some(listener) = LISTENER.get() else { return };
        let restarted = spawn_helper("network", &[], Some(Duration::from_secs(10)))
            .and_then(|mut helper| {
                helper
                    .channel
                    .send_with_fds(&ToHelper::ServeBroker, &[listener.as_raw_fd()])
                    .map_err(|error| io::Error::other(error.to_string()))?;
                Ok(helper)
            });
        match restarted {
            Ok(helper) => {
                started = std::time::Instant::now();
                if let Ok(mut guard) = cell.lock() {
                    *guard = Some(helper);
                }
            }
            Err(error) => eprintln!("aries: network helper restart failed: {error}"),
        }
    }
}

// ---- Helper side ------------------------------------------------------------------

/// Serves SOCKS5 on `listener` until the process ends. Runs on its own thread.
pub(crate) fn serve(listener: OwnedFd) {
    let listener = UnixListener::from(listener);
    let active = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        if active.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
            active.fetch_sub(1, Ordering::SeqCst);
            continue;
        }
        let counter = active.clone();
        let spawned = std::thread::Builder::new()
            .name("aries-net-socks".into())
            .stack_size(RELAY_STACK * 2)
            .spawn(move || {
                let _ = handle(stream);
                counter.fetch_sub(1, Ordering::SeqCst);
            });
        if spawned.is_err() {
            // The thread never ran, so its slot is released here.
            active.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// SOCKS5 reply codes (RFC 1928).
const REPLY_OK: u8 = 0;
const REPLY_FAILURE: u8 = 1;
const REPLY_HOST_UNREACHABLE: u8 = 4;
const REPLY_REFUSED: u8 = 5;
const REPLY_COMMAND_UNSUPPORTED: u8 = 7;
const REPLY_ADDRESS_UNSUPPORTED: u8 = 8;

fn reply(stream: &mut UnixStream, code: u8) -> io::Result<()> {
    stream.write_all(&[5, code, 0, 1, 0, 0, 0, 0, 0, 0])
}

fn handle(mut client: UnixStream) -> io::Result<()> {
    client.set_read_timeout(Some(Duration::from_secs(30)))?;
    // Greeting: version, method count, methods. Only "no authentication" is
    // offered: the socket lives in a 0700 folder of this user.
    let mut head = [0u8; 2];
    client.read_exact(&mut head)?;
    if head[0] != 5 {
        return Ok(());
    }
    let mut methods = vec![0u8; usize::from(head[1])];
    client.read_exact(&mut methods)?;
    if !methods.contains(&0) {
        client.write_all(&[5, 0xff])?;
        return Ok(());
    }
    client.write_all(&[5, 0])?;
    // Request: version, command, reserved, address type, address, port.
    let mut request = [0u8; 4];
    client.read_exact(&mut request)?;
    if request[0] != 5 {
        return Ok(());
    }
    if request[1] != 1 {
        return reply(&mut client, REPLY_COMMAND_UNSUPPORTED);
    }
    let target = match request[3] {
        1 => {
            let mut octets = [0u8; 4];
            client.read_exact(&mut octets)?;
            Target::Ip(IpAddr::V4(Ipv4Addr::from(octets)))
        }
        3 => {
            let mut length = [0u8; 1];
            client.read_exact(&mut length)?;
            let mut name = vec![0u8; usize::from(length[0])];
            client.read_exact(&mut name)?;
            match String::from_utf8(name) {
                Ok(name) if !name.is_empty() => Target::Name(name),
                _ => return reply(&mut client, REPLY_ADDRESS_UNSUPPORTED),
            }
        }
        4 => {
            let mut octets = [0u8; 16];
            client.read_exact(&mut octets)?;
            Target::Ip(IpAddr::V6(Ipv6Addr::from(octets)))
        }
        _ => return reply(&mut client, REPLY_ADDRESS_UNSUPPORTED),
    };
    let mut port = [0u8; 2];
    client.read_exact(&mut port)?;
    let port = u16::from_be_bytes(port);
    if port == 0 {
        return reply(&mut client, REPLY_ADDRESS_UNSUPPORTED);
    }
    let addresses: Vec<SocketAddr> = match &target {
        Target::Ip(ip) => vec![SocketAddr::new(*ip, port)],
        Target::Name(name) => match (name.as_str(), port).to_socket_addrs() {
            Ok(found) => found.collect(),
            Err(_) => return reply(&mut client, REPLY_HOST_UNREACHABLE),
        },
    };
    let mut last = REPLY_HOST_UNREACHABLE;
    let mut upstream = None;
    for address in addresses {
        match TcpStream::connect_timeout(&address, CONNECT_TIMEOUT) {
            Ok(stream) => {
                upstream = Some(stream);
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => last = REPLY_REFUSED,
            Err(_) => last = REPLY_FAILURE,
        }
    }
    let Some(upstream) = upstream else {
        return reply(&mut client, last);
    };
    let _ = upstream.set_nodelay(true);
    reply(&mut client, REPLY_OK)?;
    client.set_read_timeout(None)?;
    relay(client, upstream)
}

enum Target {
    Ip(IpAddr),
    Name(String),
}

/// Copies both ways until both sides are done. One extra thread per connection.
fn relay(client: UnixStream, upstream: TcpStream) -> io::Result<()> {
    let mut client_read = client.try_clone()?;
    let mut upstream_write = upstream.try_clone()?;
    let upload = std::thread::Builder::new()
        .name("aries-net-relay".into())
        .stack_size(RELAY_STACK)
        .spawn(move || {
            let _ = io::copy(&mut client_read, &mut upstream_write);
            let _ = upstream_write.shutdown(Shutdown::Write);
        })?;
    let mut upstream_read = upstream;
    let mut client_write = client;
    let _ = io::copy(&mut upstream_read, &mut client_write);
    let _ = client_write.shutdown(Shutdown::Write);
    let _ = upload.join();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_paths_are_percent_encoded() {
        assert_eq!(
            percent_encode_path(Path::new("/run/user/1000/aries net/x.sock")),
            "/run/user/1000/aries%20net/x.sock"
        );
    }

    #[test]
    fn broker_relays_to_a_local_server() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut stream, _) = server.accept().unwrap();
            stream.write_all(b"hi").unwrap();
        });
        let (mut client, broker_end) = UnixStream::pair().unwrap();
        std::thread::spawn(move || handle(broker_end));
        client.write_all(&[5, 1, 0]).unwrap();
        let mut answer = [0u8; 2];
        client.read_exact(&mut answer).unwrap();
        assert_eq!(answer, [5, 0]);
        let mut request = vec![5, 1, 0, 1, 127, 0, 0, 1];
        request.extend_from_slice(&port.to_be_bytes());
        client.write_all(&request).unwrap();
        let mut reply = [0u8; 10];
        client.read_exact(&mut reply).unwrap();
        assert_eq!(reply[1], REPLY_OK);
        let mut greeting = [0u8; 2];
        client.read_exact(&mut greeting).unwrap();
        assert_eq!(&greeting, b"hi");
    }
}
