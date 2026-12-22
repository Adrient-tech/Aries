//! Starting helper processes and talking to one of them request by request.

use std::{
    io,
    os::unix::{io::AsRawFd, net::UnixStream},
    process::{Child, Command, Stdio},
    sync::{Mutex, OnceLock, mpsc},
    time::Duration,
};

use aries_ipc::{Channel, Wire};

/// Descriptor number a helper finds its socket at.
pub const HELPER_FD: i32 = 3;

/// A running helper and the parent's end of its socket. Dropping it kills the helper.
pub struct HelperProcess {
    pub child: Child,
    pub channel: Channel,
}

/// Starts `aries --aries-helper=<kind> <extra_args>` with one end of a socket
/// pair at descriptor 3. The helper dies with the parent (`PR_SET_PDEATHSIG`).
pub fn spawn_helper(
    kind: &str,
    extra_args: &[String],
    timeout: Option<Duration>,
) -> io::Result<HelperProcess> {
    let (parent, child_end) = UnixStream::pair()?;
    let mut command = Command::new(std::env::current_exe()?);
    command
        .arg(format!("--aries-helper={kind}"))
        .args(extra_args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    aries_sandbox::configure_helper_child(&mut command, child_end.as_raw_fd(), HELPER_FD);
    let child = spawn_on_long_lived_thread(command)?;
    // The parent's copy of the child's end must close, or EOF never reaches the helper.
    drop(child_end);
    let channel = Channel::new(parent);
    channel.set_timeouts(timeout)?;
    Ok(HelperProcess { child, channel })
}

type SpawnJob = (Command, mpsc::Sender<io::Result<Child>>);
type Spawner = Result<Mutex<mpsc::Sender<SpawnJob>>, String>;

static SPAWNER: OnceLock<Spawner> = OnceLock::new();

/// Starts the thread that starts helper processes (called by `spawn_helper`
/// when needed). Call it explicitly in the browser process BEFORE the sandbox
/// is applied: Landlock and seccomp rules follow the thread that starts a
/// child, so helpers started from a sandboxed thread could not get more
/// access than the browser has (the process for local files reads the user's
/// folders, and the network helper must not inherit a TCP-connect ban).
/// Every helper applies its own, narrower policy as its first act.
pub fn start_spawner() {
    let _ = spawner();
}

fn spawner() -> &'static Spawner {
    SPAWNER.get_or_init(|| {
        let (jobs, inbox) = mpsc::channel::<SpawnJob>();
        std::thread::Builder::new()
            .name("aries-spawner".into())
            .spawn(move || {
                for (mut command, reply) in inbox {
                    let _ = reply.send(command.spawn());
                }
            })
            .map(|_| Mutex::new(jobs))
            .map_err(|error| error.to_string())
    })
}

/// `PR_SET_PDEATHSIG` fires when the *thread* that started the child exits,
/// not when the process does. A helper started from a short-lived thread (a
/// tab or fetch worker) would be killed with it, so every helper is started
/// from one thread that lives as long as the process.
fn spawn_on_long_lived_thread(command: Command) -> io::Result<Child> {
    let jobs = match spawner() {
        Ok(jobs) => jobs,
        Err(error) => return Err(io::Error::other(format!("spawner thread: {error}"))),
    };
    let (reply, answer) = mpsc::channel();
    jobs.lock()
        .map_err(|_| io::Error::other("spawner lock poisoned"))?
        .send((command, reply))
        .map_err(|_| io::Error::other("spawner thread ended"))?;
    answer
        .recv()
        .map_err(|_| io::Error::other("spawner thread ended"))?
}

impl Drop for HelperProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A helper that answers one request at a time (the image decoder). It starts
/// on first use, restarts after a failure, and gives up after `max_failures`
/// failures in a row so the caller keeps doing the work in process.
pub struct RpcHelper {
    kind: &'static str,
    timeout: Duration,
    max_failures: u32,
    state: Mutex<RpcState>,
}

#[derive(Default)]
struct RpcState {
    helper: Option<HelperProcess>,
    failures: u32,
}

/// The helper could not answer; do the work in this process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unavailable;

impl RpcHelper {
    pub const fn new(kind: &'static str, timeout: Duration, max_failures: u32) -> Self {
        Self {
            kind,
            timeout,
            max_failures,
            state: Mutex::new(RpcState {
                helper: None,
                failures: 0,
            }),
        }
    }

    /// True when no call is running on this helper right now.
    pub fn is_idle(&self) -> bool {
        self.state.try_lock().is_ok()
    }

    /// True when the helper failed too often and is no longer used.
    pub fn given_up(&self) -> bool {
        self.state
            .try_lock()
            .is_ok_and(|state| state.failures >= self.max_failures)
    }

    /// Sends `request` and waits for the reply, which may be at most
    /// `max_response` bytes. Any error kills the helper and counts as a failure.
    pub fn call<Req: Wire, Resp: Wire>(
        &self,
        request: &Req,
        max_response: usize,
    ) -> Result<Resp, Unavailable> {
        let mut state = self.state.lock().map_err(|_| Unavailable)?;
        if state.failures >= self.max_failures {
            return Err(Unavailable);
        }
        if state.helper.is_none() {
            match spawn_helper(self.kind, &[], Some(self.timeout)) {
                Ok(helper) => state.helper = Some(helper),
                Err(error) => {
                    state.failures += 1;
                    eprintln!("aries: {} helper did not start: {error}", self.kind);
                    return Err(Unavailable);
                }
            }
        }
        let helper = state.helper.as_mut().ok_or(Unavailable)?;
        helper.channel.set_max_frame(max_response);
        let result = helper
            .channel
            .send(request)
            .and_then(|()| helper.channel.recv::<Resp>());
        match result {
            Ok(response) => {
                state.failures = 0;
                Ok(response)
            }
            Err(error) => {
                state.failures += 1;
                eprintln!("aries: {} helper failed: {error}", self.kind);
                // Dropping the handle kills the process; the next call starts a new one.
                state.helper = None;
                Err(Unavailable)
            }
        }
    }
}
