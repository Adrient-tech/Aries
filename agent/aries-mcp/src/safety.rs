//! Safety for the MCP server: policy file, per-site allow list, rate limit,
//! approval gate and audit log.
//!
//! Rules (same ideas as the AI panel, see `docs/AI_AGENT.md`):
//!
//! * Page text is data. Nothing read from a page decides what is allowed.
//! * An action that logs in, pays, downloads or sends a form needs approval
//!   (Allow, Always allow, Deny). `Deny` rules are final, even with `--yes`.
//! * The person can restrict the server to a list of sites.
//! * Calls are rate limited and every call is written to the audit log.

use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde_json::{Value, json};

/// Boxed future, so the traits stay object safe.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What an action would do, as far as the server can tell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RiskKind {
    /// Nothing sensitive found.
    None,
    /// Sends a form (any form).
    FormSubmit,
    /// Starts a file download.
    Download,
    /// Signs in (password field, sign-in button).
    Login,
    /// Pays (card field, pay or buy button).
    Payment,
    /// Runs a script the client wrote (`evaluate`).
    Script,
    /// An ordinary action that the person asked to confirm (`confirm_all`).
    Action,
}

impl RiskKind {
    /// Word used in policy keys, prompts and the audit log.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::FormSubmit => "form_submit",
            Self::Download => "download",
            Self::Login => "login",
            Self::Payment => "payment",
            Self::Script => "script",
            Self::Action => "action",
        }
    }

    /// Reads the word the page-side script reports. Unknown words are
    /// treated as the most careful kind that is not a payment.
    pub fn from_script_word(word: &str) -> Self {
        match word {
            "none" => Self::None,
            "form_submit" => Self::FormSubmit,
            "download" => Self::Download,
            "login" => Self::Login,
            "payment" => Self::Payment,
            _ => Self::FormSubmit,
        }
    }

    /// True for kinds that always need approval.
    pub fn is_sensitive(self) -> bool {
        !matches!(self, Self::None | Self::Action)
    }
}

/// High-level autonomous mode for the MCP server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpMode {
    /// Ask before every page-changing action (`confirm_all`).
    Ask,
    /// Normal actions run; sensitive actions (login, payment, download, form submit, replay, evaluate) ask.
    Trust,
    /// Autonomous mode: approves non-denied actions and enables `evaluate`/`http_replay`.
    /// Explicit `deny` rules and internal `aries://` pages remain blocked.
    Yolo,
}

impl McpMode {
    pub fn parse(word: &str) -> Option<Self> {
        match word.trim().to_ascii_lowercase().as_str() {
            "ask" => Some(Self::Ask),
            "trust" => Some(Self::Trust),
            "yolo" => Some(Self::Yolo),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Trust => "trust",
            Self::Yolo => "yolo",
        }
    }
}

/// What to do with a tool or an action kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    Ask,
    Deny,
}

impl Verdict {
    pub fn parse(word: &str) -> Option<Self> {
        match word {
            "allow" => Some(Self::Allow),
            "ask" => Some(Self::Ask),
            "deny" => Some(Self::Deny),
            _ => None,
        }
    }
}

/// The answer of the person to an approval question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Run this one action.
    Allow,
    /// Run it and every later action without asking (auto mode).
    AlwaysAllow,
    /// Refuse.
    Deny,
}

/// One question for the person.
#[derive(Debug, Clone)]
pub struct ApprovalRequest {
    pub tool: String,
    pub kind: RiskKind,
    /// One line, built by the server. Page-provided words are quoted and cut.
    pub description: String,
    /// Host name of the page, or empty.
    pub site: String,
}

/// Something that can ask the person. Implemented by the browser window
/// (the AI panel prompt) and by the stdio transport (MCP elicitation).
pub trait Approver: Send + Sync {
    fn ask(&self, request: ApprovalRequest) -> BoxFuture<'_, Decision>;
}

/// Where audit lines go.
pub trait AuditSink: Send + Sync {
    /// `kind` is `tool`, `approval` or `policy`; `outcome` is `ok`, `failed`,
    /// `allowed`, `denied` or `asked`. Never put secrets in `detail`.
    fn record(&self, kind: &str, tool: &str, detail: &str, outcome: &str);
}

/// Audit sink that drops everything (tests).
pub struct NoAudit;

impl AuditSink for NoAudit {
    fn record(&self, _kind: &str, _tool: &str, _detail: &str, _outcome: &str) {}
}

const AUDIT_MAX_BYTES: u64 = 2 * 1024 * 1024;
const AUDIT_MAX_DETAIL: usize = 400;

/// JSON-lines audit file, rotated once past 2 MB. Same line format as the
/// AI panel's audit log (`at_ms`, `kind`, `tool`, `detail`, `outcome`).
pub struct FileAudit {
    path: PathBuf,
    write: Mutex<()>,
}

impl FileAudit {
    pub fn new(path: PathBuf) -> Self {
        Self { path, write: Mutex::new(()) }
    }
}

impl AuditSink for FileAudit {
    fn record(&self, kind: &str, tool: &str, detail: &str, outcome: &str) {
        let _guard = self.write.lock();
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0) > AUDIT_MAX_BYTES {
            let _ = std::fs::rename(&self.path, self.path.with_extension("jsonl.1"));
        }
        let detail: String = detail.chars().take(AUDIT_MAX_DETAIL).collect();
        let at_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let line = json!({"at_ms": at_ms, "kind": kind, "tool": tool, "detail": detail, "outcome": outcome});
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        if let Ok(mut file) = options.open(&self.path) {
            #[cfg(unix)]
            {
                // mode() only applies at creation; a pre-existing looser file is
                // tightened here so the audit log is always owner-only.
                use std::os::unix::fs::PermissionsExt;
                let _ = file
                    .metadata()
                    .map(|m| {
                        if m.permissions().mode() & 0o777 != 0o600 {
                            let mut perms = m.permissions();
                            perms.set_mode(0o600);
                            file.set_permissions(perms)
                        } else {
                            Ok(())
                        }
                    })
                    .unwrap_or(Ok(()));
            }
            let _ = writeln!(file, "{line}");
        }
    }
}

/// Builds the audit detail for a tool call. Typed text, field values and
/// selected values are replaced by their length so secrets never reach the log.
pub fn audit_detail(tool: &str, args: &Value) -> String {
    let mut shown = serde_json::Map::new();
    if let Some(map) = args.as_object() {
        for (key, value) in map {
            match (key.as_str(), value) {
                ("text" | "value", Value::String(s)) => {
                    shown.insert(key.clone(), json!(format!("<{} chars>", s.chars().count())));
                }
                ("values", Value::Array(items)) => {
                    shown.insert(key.clone(), json!(format!("<{} values>", items.len())));
                }
                ("fields", Value::Array(items)) => {
                    let names: Vec<Value> = items
                        .iter()
                        .map(|f| {
                            let target = f
                                .get("ref")
                                .or_else(|| f.get("selector"))
                                .and_then(Value::as_str)
                                .unwrap_or("?");
                            json!(target)
                        })
                        .collect();
                    shown.insert(key.clone(), Value::Array(names));
                }
                ("script", Value::String(s)) => {
                    let cut: String = s.chars().take(200).collect();
                    shown.insert(key.clone(), json!(cut));
                }
                _ => {
                    shown.insert(key.clone(), value.clone());
                }
            }
        }
    }
    format!("{tool} {}", Value::Object(shown))
}

/// The settings that restrict the server. Loaded from a JSON file:
///
/// ```json
/// {
///   "rules": { "click": "allow", "evaluate": "ask", "approve:payment": "deny" },
///   "allowed_sites": ["example.com", "*.example.org"],
///   "allow_evaluate": false,
///   "confirm_all": false,
///   "rate_limit_per_minute": 120
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    /// Tool name (or `approve:<kind>`) to verdict.
    pub rules: BTreeMap<String, Verdict>,
    /// Empty means every http or https site. Otherwise only these hosts and
    /// their subdomains.
    pub allowed_sites: Vec<String>,
    /// `evaluate` is off unless this is true.
    pub allow_evaluate: bool,
    /// Ask before every action that changes a page, not only sensitive ones.
    pub confirm_all: bool,
    pub mode: Option<McpMode>,
    /// Calls per minute over all tools; 0 turns the limit off.
    pub rate_limit_per_minute: u32,
}

/// Default calls per minute.
pub const DEFAULT_RATE_LIMIT: u32 = 120;

impl Default for Policy {
    fn default() -> Self {
        Self {
            rules: BTreeMap::new(),
            allowed_sites: Vec::new(),
            allow_evaluate: false,
            confirm_all: false,
            mode: None,
            rate_limit_per_minute: DEFAULT_RATE_LIMIT,
        }
    }
}

impl Policy {
    /// Reads the policy JSON. Bad or unknown fields keep their defaults.
    pub fn from_json(value: &Value) -> Self {
        let mut policy = Self::default();
        if let Some(Value::Object(map)) = value.get("rules") {
            for (key, word) in map {
                if let Some(verdict) = word.as_str().and_then(Verdict::parse) {
                    policy.rules.insert(key.clone(), verdict);
                }
            }
        }
        if let Some(Value::Array(sites)) = value.get("allowed_sites") {
            policy.allowed_sites = sites
                .iter()
                .filter_map(Value::as_str)
                .map(normalize_site_entry)
                .filter(|s| !s.is_empty())
                .collect();
        }
        if let Some(flag) = value.get("allow_evaluate").and_then(Value::as_bool) {
            policy.allow_evaluate = flag;
        }
        if let Some(flag) = value.get("confirm_all").and_then(Value::as_bool) {
            policy.confirm_all = flag;
        }
        if let Some(mode) = value.get("mode").and_then(Value::as_str).and_then(McpMode::parse) {
            policy.mode = Some(mode);
            match mode {
                McpMode::Ask => policy.confirm_all = true,
                McpMode::Trust => policy.confirm_all = false,
                McpMode::Yolo => {
                    policy.confirm_all = false;
                    policy.allow_evaluate = true;
                }
            }
        }
        if let Some(limit) = value.get("rate_limit_per_minute").and_then(Value::as_u64) {
            policy.rate_limit_per_minute = limit.min(100_000) as u32;
        }
        policy
    }

    /// Loads the file; a missing file gives the defaults. A file that exists
    /// but is not valid JSON is an error, so a typo cannot silently open
    /// the server up.
    pub fn load(path: &Path) -> Result<Self, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let value: Value = serde_json::from_str(&text)
                    .map_err(|e| format!("policy file {} is not valid JSON: {e}", path.display()))?;
                Ok(Self::from_json(&value))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("cannot read policy file {}: {e}", path.display())),
        }
    }

    pub fn verdict(&self, key: &str) -> Option<Verdict> {
        self.rules.get(key).copied()
    }

    /// True if a page on `host` may be used.
    pub fn site_allowed(&self, host: &str) -> bool {
        if self.allowed_sites.is_empty() {
            return true;
        }
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        self.allowed_sites
            .iter()
            .any(|entry| host == *entry || host.ends_with(&format!(".{entry}")))
    }
}

fn normalize_site_entry(entry: &str) -> String {
    entry
        .trim()
        .trim_start_matches("*.")
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

/// Sliding window of calls per minute.
pub struct RateLimiter {
    window: Mutex<VecDeque<Instant>>,
}

impl RateLimiter {
    pub fn new() -> Self {
        Self { window: Mutex::new(VecDeque::new()) }
    }

    /// Counts one call. `Err` holds the milliseconds until a call is allowed.
    pub fn check(&self, limit_per_minute: u32, now: Instant) -> Result<(), u64> {
        if limit_per_minute == 0 {
            return Ok(());
        }
        let mut window = self.window.lock();
        let minute = Duration::from_secs(60);
        while let Some(front) = window.front() {
            if now.duration_since(*front) >= minute {
                window.pop_front();
            } else {
                break;
            }
        }
        if window.len() >= limit_per_minute as usize {
            let oldest = window.front().copied().unwrap_or(now);
            let wait = minute.saturating_sub(now.duration_since(oldest));
            return Err(wait.as_millis() as u64 + 1);
        }
        window.push_back(now);
        Ok(())
    }
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self::new()
    }
}

/// Host name of an address, lower case, or `None` when it has none.
pub fn host_of(url: &str) -> Option<String> {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
}

/// Pages the server never touches: the browser's own pages.
pub fn is_internal_page(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("aries:") || lower.starts_with("devtools:")
}

/// Decides every call. One gate is shared by all sessions of a server.
pub struct Gate {
    policy: Mutex<Policy>,
    auto: AtomicBool,
    limiter: RateLimiter,
    audit: Arc<dyn AuditSink>,
    approver: Option<Arc<dyn Approver>>,
}

impl Gate {
    /// `auto` is `--yes`: approve questions without asking (deny rules still win).
    pub fn new(
        policy: Policy,
        auto: bool,
        audit: Arc<dyn AuditSink>,
        approver: Option<Arc<dyn Approver>>,
    ) -> Self {
        let auto = auto || policy.mode == Some(McpMode::Yolo);
        Self {
            policy: Mutex::new(policy),
            auto: AtomicBool::new(auto),
            limiter: RateLimiter::new(),
            audit,
            approver,
        }
    }

    pub fn audit(&self) -> &Arc<dyn AuditSink> {
        &self.audit
    }

    pub fn policy(&self) -> Policy {
        self.policy.lock().clone()
    }

    pub fn is_auto(&self) -> bool {
        self.auto.load(Ordering::Relaxed)
    }

    /// Turns auto mode on or off ("Always allow" and the panel's Auto badge).
    pub fn set_auto(&self, on: bool) {
        self.auto.store(on, Ordering::Relaxed);
    }

    /// Current high-level mode (`ask`, `trust`, or `yolo`).
    pub fn mode(&self) -> McpMode {
        if self.is_auto() {
            McpMode::Yolo
        } else if self.policy.lock().confirm_all {
            McpMode::Ask
        } else {
            McpMode::Trust
        }
    }

    /// Switches the server between `ask`, `trust`, and `yolo` modes.
    pub fn set_mode(&self, mode: McpMode) {
        let mut policy = self.policy.lock();
        match mode {
            McpMode::Ask => {
                policy.confirm_all = true;
                self.auto.store(false, Ordering::Relaxed);
            }
            McpMode::Trust => {
                policy.confirm_all = false;
                self.auto.store(false, Ordering::Relaxed);
            }
            McpMode::Yolo => {
                policy.confirm_all = false;
                policy.allow_evaluate = true;
                self.auto.store(true, Ordering::Relaxed);
            }
        }
    }

    /// Counts a call against the rate limit.
    pub fn rate_check(&self) -> Result<(), String> {
        let limit = self.policy.lock().rate_limit_per_minute;
        self.limiter
            .check(limit, Instant::now())
            .map_err(|ms| format!("rate limit reached ({limit} calls per minute); retry in {ms} ms"))
    }

    /// Checks that a page address may be used.
    pub fn check_site(&self, url: &str) -> Result<(), String> {
        if url.is_empty() || url == "about:blank" {
            return Ok(());
        }
        if is_internal_page(url) {
            return Err("the browser's own pages are off limits to the MCP server".to_owned());
        }
        let policy = self.policy.lock();
        if policy.allowed_sites.is_empty() {
            return Ok(());
        }
        match host_of(url) {
            Some(host) if policy.site_allowed(&host) => Ok(()),
            Some(host) => Err(format!("site {host} is not in the allowed site list")),
            None => Err("this address has no host and the allowed site list is set".to_owned()),
        }
    }

    /// Checks the rule for a tool before it runs. `Deny` is final.
    pub fn check_tool(&self, tool: &str) -> Result<(), String> {
        if self.policy.lock().verdict(tool) == Some(Verdict::Deny) {
            return Err(format!("tool {tool} is denied by the policy file"));
        }
        Ok(())
    }

    /// True when `evaluate` may run at all.
    pub fn evaluate_enabled(&self) -> bool {
        self.policy.lock().allow_evaluate
    }

    /// Decides whether an action may run, asking the person when needed.
    /// `mutating` is true for tools that change a page or the browser.
    pub async fn authorize(
        &self,
        tool: &str,
        kind: RiskKind,
        mutating: bool,
        description: &str,
        site: &str,
        session_approver: Option<&Arc<dyn Approver>>,
    ) -> Result<(), String> {
        let (tool_rule, kind_rule, confirm_all) = {
            let policy = self.policy.lock();
            (
                policy.verdict(tool),
                policy.verdict(&format!("approve:{}", kind.as_str())),
                policy.confirm_all,
            )
        };
        if tool_rule == Some(Verdict::Deny) {
            self.audit.record("policy", tool, description, "denied");
            return Err(format!("tool {tool} is denied by the policy file"));
        }
        if kind != RiskKind::None && kind_rule == Some(Verdict::Deny) {
            self.audit.record("policy", tool, description, "denied");
            return Err(format!("{} actions are denied by the policy file", kind.as_str()));
        }
        let needs_question = if kind.is_sensitive() {
            kind_rule != Some(Verdict::Allow)
        } else {
            tool_rule == Some(Verdict::Ask)
                || (mutating && confirm_all && tool_rule != Some(Verdict::Allow))
        };
        if !needs_question {
            return Ok(());
        }
        if self.is_auto() {
            self.audit.record("approval", tool, description, "allowed");
            return Ok(());
        }
        let approver = self.approver.as_ref().or(session_approver);
        let Some(approver) = approver else {
            self.audit.record("approval", tool, description, "denied");
            return Err(format!(
                "approval needed ({}): {description}. This server cannot ask the person. \
                 Start it with --yes, or set \"approve:{}\": \"allow\" in the policy file.",
                kind.as_str(),
                kind.as_str()
            ));
        };
        self.audit.record("approval", tool, description, "asked");
        let request = ApprovalRequest {
            tool: tool.to_owned(),
            kind,
            description: description.to_owned(),
            site: site.to_owned(),
        };
        match approver.ask(request).await {
            Decision::Allow => {
                self.audit.record("approval", tool, description, "allowed");
                Ok(())
            }
            Decision::AlwaysAllow => {
                self.set_auto(true);
                self.audit.record("approval", tool, description, "allowed");
                Ok(())
            }
            Decision::Deny => {
                self.audit.record("approval", tool, description, "denied");
                Err("The user declined this action.".to_owned())
            }
        }
    }
}

/// Cuts and quotes text that came from a page before it goes into a prompt.
pub fn quote_page_text(text: &str, max: usize) -> String {
    let clean: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(max)
        .collect();
    format!("\"{}\"", clean.replace('"', "'"))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Always(Decision);
    impl Approver for Always {
        fn ask(&self, _request: ApprovalRequest) -> BoxFuture<'_, Decision> {
            let decision = self.0;
            Box::pin(async move { decision })
        }
    }

    fn gate(policy: Policy, auto: bool, approver: Option<Arc<dyn Approver>>) -> Gate {
        Gate::new(policy, auto, Arc::new(NoAudit), approver)
    }

    #[test]
    fn policy_reads_rules_and_sites() {
        let value = json!({
            "rules": {"click": "allow", "approve:payment": "deny", "bad": "maybe"},
            "allowed_sites": ["*.Example.com", " other.org. "],
            "allow_evaluate": true,
            "confirm_all": true,
            "rate_limit_per_minute": 5
        });
        let policy = Policy::from_json(&value);
        assert_eq!(policy.verdict("click"), Some(Verdict::Allow));
        assert_eq!(policy.verdict("approve:payment"), Some(Verdict::Deny));
        assert_eq!(policy.verdict("bad"), None);
        assert_eq!(policy.allowed_sites, vec!["example.com", "other.org"]);
        assert!(policy.allow_evaluate && policy.confirm_all);
        assert_eq!(policy.rate_limit_per_minute, 5);
    }

    #[test]
    fn site_list_matches_host_and_subdomains_only() {
        let policy = Policy::from_json(&json!({"allowed_sites": ["example.com"]}));
        assert!(policy.site_allowed("example.com"));
        assert!(policy.site_allowed("www.example.com"));
        assert!(policy.site_allowed("EXAMPLE.COM."));
        assert!(!policy.site_allowed("badexample.com"));
        assert!(!policy.site_allowed("example.com.evil.test"));
        assert!(Policy::default().site_allowed("anything.test"));
    }

    #[test]
    fn rate_limit_blocks_then_recovers() {
        let limiter = RateLimiter::new();
        let start = Instant::now();
        assert!(limiter.check(2, start).is_ok());
        assert!(limiter.check(2, start).is_ok());
        let wait = limiter.check(2, start).unwrap_err();
        assert!(wait > 0 && wait <= 60_001);
        assert!(limiter.check(2, start + Duration::from_secs(61)).is_ok());
        assert!(limiter.check(0, start).is_ok());
    }

    #[test]
    fn gate_site_check_blocks_internal_pages_and_unlisted_hosts() {
        let open = gate(Policy::default(), false, None);
        assert!(open.check_site("https://example.com/").is_ok());
        assert!(open.check_site("about:blank").is_ok());
        assert!(open.check_site("aries://settings/").is_err());
        let limited = gate(Policy::from_json(&json!({"allowed_sites": ["example.com"]})), false, None);
        assert!(limited.check_site("https://a.example.com/x").is_ok());
        assert!(limited.check_site("https://other.test/").is_err());
    }

    #[tokio::test]
    async fn sensitive_action_without_approver_is_refused() {
        let gate = gate(Policy::default(), false, None);
        let result = gate
            .authorize("click", RiskKind::Payment, true, "Click \"Pay\"", "shop.test", None)
            .await;
        assert!(result.unwrap_err().contains("approval needed"));
    }

    #[tokio::test]
    async fn yes_flag_allows_but_deny_rule_still_wins() {
        let policy = Policy::from_json(&json!({"rules": {"approve:login": "deny"}}));
        let gate = gate(policy, true, None);
        assert!(gate.authorize("click", RiskKind::Download, true, "d", "s", None).await.is_ok());
        assert!(gate.authorize("click", RiskKind::Login, true, "l", "s", None).await.is_err());
    }

    #[tokio::test]
    async fn approver_decisions_are_applied() {
        let deny: Arc<dyn Approver> = Arc::new(Always(Decision::Deny));
        let g = gate(Policy::default(), false, Some(deny));
        assert!(g.authorize("click", RiskKind::FormSubmit, true, "x", "s", None).await.is_err());

        let always: Arc<dyn Approver> = Arc::new(Always(Decision::AlwaysAllow));
        let g = gate(Policy::default(), false, Some(always));
        assert!(!g.is_auto());
        assert!(g.authorize("click", RiskKind::FormSubmit, true, "x", "s", None).await.is_ok());
        assert!(g.is_auto());
    }

    #[tokio::test]
    async fn plain_actions_run_unless_confirm_all() {
        let g = gate(Policy::default(), false, None);
        assert!(g.authorize("scroll", RiskKind::None, true, "scroll", "s", None).await.is_ok());
        let strict = Policy::from_json(&json!({"confirm_all": true}));
        let g = gate(strict, false, None);
        assert!(g.authorize("scroll", RiskKind::None, true, "scroll", "s", None).await.is_err());
        // A read-only tool is never asked about.
        assert!(g.authorize("get_text", RiskKind::None, false, "read", "s", None).await.is_ok());
    }

    #[test]
    fn audit_detail_hides_typed_values() {
        let detail = audit_detail("type", &json!({"ref": "e3", "text": "hunter2"}));
        assert!(detail.contains("<7 chars>"));
        assert!(!detail.contains("hunter2"));
        let detail = audit_detail("fill_form", &json!({"fields": [{"ref": "e1", "value": "secret"}]}));
        assert!(!detail.contains("secret"));
        assert!(detail.contains("e1"));
    }

    #[test]
    fn page_text_is_quoted_and_cut() {
        let quoted = quote_page_text("Pay \"now\"\nplease", 8);
        assert_eq!(quoted, "\"Pay 'now\"");
        assert!(!quote_page_text("a\u{0}b", 10).contains('\u{0}'));
    }

    #[test]
    fn unknown_script_risk_words_are_still_gated() {
        assert!(RiskKind::from_script_word("whatever").is_sensitive());
        assert_eq!(RiskKind::from_script_word("none"), RiskKind::None);
    }

    #[test]
    fn audit_log_is_tightened_when_it_already_exists() {
        let dir = std::env::temp_dir().join(format!("aries-mcp-audit-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("audit.jsonl");
        let _ = std::fs::remove_file(&path);
        std::fs::write(&path, "").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        let sink = FileAudit::new(path.clone());
        sink.record("tool", "navigate", "https://example.test", "ok");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "pre-existing audit log must be tightened to 0600");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_policy_file_gives_defaults_and_bad_file_errors() {
        let dir = std::env::temp_dir().join(format!("aries-mcp-policy-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let missing = dir.join("none.json");
        assert_eq!(Policy::load(&missing).unwrap(), Policy::default());
        let bad = dir.join("bad.json");
        std::fs::write(&bad, "{not json").unwrap();
        assert!(Policy::load(&bad).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
