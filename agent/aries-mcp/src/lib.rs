//! Aries MCP server.
//!
//! Lets any MCP client (a program that speaks the Model Context Protocol)
//! drive Aries tabs: read a page as an outline with element refs, click,
//! type, scroll, take screenshots, read console and network logs, and more.
//!
//! * [`server`]: JSON-RPC 2.0 and MCP message handling.
//! * [`tools`]: the tool list and the tool code.
//! * [`scripts`]: the page-side scripts the tools run (element refs, page
//!   tree, risk detection, console and network capture).
//! * [`host`]: what a browser must provide ([`host::BrowserHost`]).
//! * [`cdp`]: headless host over `aries-engine serve`.
//! * [`safety`]: policy file, site list, rate limit, approval gate, audit log.
//! * [`stdio`] and [`http`]: the two transports.
//! * [`profile`]: token file and read-only profile data.
//!
//! Page text is data. It is labelled as untrusted in every result, never
//! decides what is allowed, and is quoted when it appears in a question to
//! the person.
//!
//! Full user guide: `docs/MCP_SERVER.md`.

pub mod cdp;
pub mod host;
pub mod http;
pub mod profile;
pub mod safety;
pub mod scripts;
pub mod server;
pub mod stdio;
pub mod tools;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

pub use host::{BrowserHost, KeyPress, TabInfo};
pub use profile::{McpPaths, ProfileData, default_profile_dir};
pub use safety::{
    ApprovalRequest, Approver, AuditSink, Decision, FileAudit, Gate, McpMode, Policy, RiskKind,
    Verdict,
};
pub use server::{McpEngine, Session};

/// Settings shared by `aries-engine mcp` and the browser window.
#[derive(Debug, Clone, Default)]
pub struct McpOptions {
    /// Folder with the token, policy, audit log and the bookmark database.
    pub profile_dir: Option<PathBuf>,
    /// Policy file; default `<profile>/mcp/policy.json`.
    pub policy_path: Option<PathBuf>,
    /// `--yes`: approve questions without asking. Deny rules still win.
    pub yes: bool,
    /// `--allow-evaluate`.
    pub allow_evaluate: bool,
    /// `--confirm-all`: ask before every action that changes a page.
    pub confirm_all: bool,
    /// Optional high-level mode (`ask`, `trust`, `yolo`).
    pub mode: Option<McpMode>,
    /// `--allow-site`, repeatable. Adds to the policy file's list.
    pub allowed_sites: Vec<String>,
    /// `--rate-limit`: calls per minute (0 = off). Overrides the policy file.
    pub rate_limit: Option<u32>,
    /// Extra web origins that may call the HTTP endpoint.
    pub allowed_origins: Vec<String>,
}

impl McpOptions {
    /// The profile folder, or the default one.
    pub fn profile(&self) -> PathBuf {
        self.profile_dir.clone().unwrap_or_else(default_profile_dir)
    }

    pub fn paths(&self) -> McpPaths {
        McpPaths::new(&self.profile())
    }

    /// Reads the policy file and applies the command-line overrides.
    pub fn policy(&self) -> Result<Policy, String> {
        let paths = self.paths();
        let path = self.policy_path.clone().unwrap_or(paths.policy);
        let mut policy = Policy::load(&path)?;
        policy.allow_evaluate |= self.allow_evaluate;
        policy.confirm_all |= self.confirm_all;
        for site in &self.allowed_sites {
            let site = site.trim().trim_start_matches("*.").trim_end_matches('.').to_ascii_lowercase();
            if !site.is_empty() && !policy.allowed_sites.contains(&site) {
                policy.allowed_sites.push(site);
            }
        }
        if let Some(limit) = self.rate_limit {
            policy.rate_limit_per_minute = limit;
        }
        if let Some(mode) = self.mode {
            match mode {
                McpMode::Ask => policy.confirm_all = true,
                McpMode::Trust => policy.confirm_all = false,
                McpMode::Yolo => {
                    policy.confirm_all = false;
                    policy.allow_evaluate = true;
                }
            }
        }
        Ok(policy)
    }

    /// Builds the gate. `approver` asks the person (the window passes the AI
    /// panel prompt); `audit` defaults to the profile's audit file.
    pub fn gate(
        &self,
        approver: Option<Arc<dyn Approver>>,
        audit: Option<Arc<dyn AuditSink>>,
    ) -> Result<Arc<Gate>, String> {
        let audit = audit.unwrap_or_else(|| Arc::new(FileAudit::new(self.paths().audit)));
        let auto = self.yes || self.mode == Some(McpMode::Yolo);
        Ok(Arc::new(Gate::new(self.policy()?, auto, audit, approver)))
    }

    /// Builds the engine for a host.
    pub fn engine(
        &self,
        host: Arc<dyn BrowserHost>,
        approver: Option<Arc<dyn Approver>>,
        audit: Option<Arc<dyn AuditSink>>,
    ) -> Result<Arc<McpEngine>, String> {
        let gate = self.gate(approver, audit)?;
        Ok(Arc::new(McpEngine::new(host, gate, Some(ProfileData::new(&self.profile())))))
    }
}

/// A running HTTP endpoint.
#[derive(Debug, Clone)]
pub struct HttpInfo {
    pub addr: SocketAddr,
    /// `http://127.0.0.1:PORT/mcp`
    pub endpoint: String,
    pub token: String,
    pub token_file: PathBuf,
}

impl HttpInfo {
    /// The lines printed at start. The token is shown once.
    pub fn banner(&self) -> String {
        format!(
            "Aries MCP server listening on {}\nBearer token: {}\nThe token is also stored in {} (owner access only).\n\
             Send it as: Authorization: Bearer <token>",
            self.endpoint,
            self.token,
            self.token_file.display()
        )
    }
}

/// Binds the endpoint, makes and stores the token. Call [`serve_http`] with
/// the result.
pub async fn prepare_http(options: &McpOptions, port: u16) -> Result<(tokio::net::TcpListener, HttpInfo), String> {
    let listener = http::bind(port)
        .await
        .map_err(|e| format!("cannot listen on 127.0.0.1:{port}: {e}"))?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    let token = profile::random_token();
    let token_file = options.paths().token;
    profile::write_token(&token_file, &token)
        .map_err(|e| format!("cannot store the token in {}: {e}", token_file.display()))?;
    let info = HttpInfo { addr, endpoint: http::endpoint_url(addr), token, token_file };
    Ok((listener, info))
}

/// Serves HTTP on a prepared listener until the process stops.
pub async fn serve_http(
    engine: Arc<McpEngine>,
    options: &McpOptions,
    listener: tokio::net::TcpListener,
    info: &HttpInfo,
) -> std::io::Result<()> {
    http::serve(listener, engine, info.token.clone(), options.allowed_origins.clone()).await
}

/// Starts the HTTP endpoint on its own thread with its own runtime, for
/// programs that have no tokio runtime (the browser window). Returns once the
/// endpoint listens.
pub fn spawn_http_thread(
    engine: Arc<McpEngine>,
    options: McpOptions,
    port: u16,
) -> Result<HttpInfo, String> {
    let (ready, started) = std::sync::mpsc::channel::<Result<HttpInfo, String>>();
    std::thread::Builder::new()
        .name("aries-mcp".into())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build() {
                Ok(runtime) => runtime,
                Err(error) => {
                    let _ = ready.send(Err(error.to_string()));
                    return;
                }
            };
            runtime.block_on(async move {
                match prepare_http(&options, port).await {
                    Ok((listener, info)) => {
                        let _ = ready.send(Ok(info.clone()));
                        if let Err(error) = serve_http(engine, &options, listener, &info).await {
                            eprintln!("Aries MCP server stopped: {error}");
                        }
                    }
                    Err(error) => {
                        let _ = ready.send(Err(error));
                    }
                }
            });
        })
        .map_err(|e| e.to_string())?;
    started
        .recv_timeout(std::time::Duration::from_secs(10))
        .map_err(|_| "the MCP server did not start".to_owned())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_line_options_override_the_policy_file() {
        let dir = std::env::temp_dir().join(format!("aries-mcp-opts-{}", std::process::id()));
        let _ = std::fs::create_dir_all(dir.join("mcp"));
        std::fs::write(
            dir.join("mcp").join("policy.json"),
            r#"{"allowed_sites":["a.test"],"rate_limit_per_minute":10,"rules":{"click":"ask"}}"#,
        )
        .unwrap();
        let options = McpOptions {
            profile_dir: Some(dir.clone()),
            allow_evaluate: true,
            allowed_sites: vec!["*.B.test".into(), "a.test".into()],
            rate_limit: Some(0),
            ..Default::default()
        };
        let policy = options.policy().unwrap();
        assert_eq!(policy.allowed_sites, vec!["a.test", "b.test"]);
        assert!(policy.allow_evaluate);
        assert_eq!(policy.rate_limit_per_minute, 0);
        assert_eq!(policy.verdict("click"), Some(Verdict::Ask));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_banner_shows_endpoint_and_token_file() {
        let info = HttpInfo {
            addr: "127.0.0.1:9000".parse().unwrap(),
            endpoint: "http://127.0.0.1:9000/mcp".into(),
            token: "abc".into(),
            token_file: PathBuf::from("/p/mcp/token"),
        };
        let banner = info.banner();
        assert!(banner.contains("http://127.0.0.1:9000/mcp") && banner.contains("abc") && banner.contains("/p/mcp/token"));
    }
}
