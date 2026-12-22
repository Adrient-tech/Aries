# Security audit: agent control surface and engine transports

Date: 2026-12-10. Scope: `agent/aries-mcp` (stdio and loopback HTTP transports, policy,
audit), `engine/aries-engine` startup, `engine/net/aries-curl` TLS tests,
`engine/net/aries-url-policy`, `engine/net/aries-cookie-*`.

## Threat model

Assets: the user's browsing profile (cookies, storage, history, downloads), the agent
token, the audit log, and the machine the browser runs on.

Trust boundaries:

| Boundary | Entry point | Spoofing / tampering risk |
|---|---|---|
| Agent to browser | MCP stdio (any local process with the user's UID) | a hostile local process speaks MCP if it can reach stdin |
| Network to loopback server | `POST /mcp` on 127.0.0.1 | DNS rebinding, cross-origin browser fetch, token theft |
| Browser to network | fetch, WebSocket, WebTransport, WebRTC DTLS | SSRF into private ranges, redirect to new hosts, TLS downgrade |
| Web content to engine | pages, CSP, cookies | script injection into the agent's DOM reads, cookie exfiltration |
| Profile on disk | token, policy, audit log, cookie DB | local file disclosure |

Decisions:

- Transport auth: HTTP requires a 256-bit random bearer token regenerated at every
  start, compared in constant time, plus Host and Origin checks (loopback names and
  configured allowed origins only). Stdio has no token by design: the OS process
  boundary is the authorization.
- Browser control: the agent drives the engine in-process over CDP; nothing is
  exposed on a TCP port for control, and no third-party driver is needed.
- Tool policy: per-tool allow/deny/ask from `policy.json`, per-site allow list, rate
  limit, approval gate; `evaluate` is denied by default. Deny wins over allow.
- Audit: every call is written to the profile audit log with typed text redacted;
  profile directory `0700`, token and audit files `0600`.

## Findings

### F-1 High, fixed: rustls has no process default, so TLS setup panics

`engine/media/aries-webrtc` pulls `dtls 0.17.3`, which depends on rustls with the
`ring` feature hard-coded (`dtls-0.17.3/Cargo.toml`, `features = ["std", "ring"]`),
while `aries-webtransport` selects `wtransport` with `aws-lc-rs`. The shipped
`aries-engine` binary therefore contains both providers, and rustls refuses to pick a
default (`rustls-0.23.45/src/crypto/mod.rs:249`). Every `ServerConfig::builder()` or
`ClientConfig::builder()` in that process panics before any certificate work.

Evidence: a combined `cargo test -p aries-curl -p aries-protocol-server ...` run made
`websocket::tests::native_wss_configuration_validates_chain_and_hostname` and
`websocket::tests::readiness::native_wss_buffered_frames_resume_after_backpressure`
panic in `rustls::crypto`; both pass when the crate is built alone, which is the
feature-unification symptom.

Fix:
- `engine/aries-engine/src/tls.rs` installs the aws-lc-rs provider once at startup
  (idempotent, ignores an already installed provider); called from
  `aries-engine/src/app.rs` before any TLS code runs.
- The WebSocket TLS test servers (`aries-curl/src/websocket/tests.rs`,
  `tests/readiness.rs`) and the owner probe example now select the provider
  explicitly instead of relying on the process default.
- Regression test: `aries-engine/src/tls.rs::a_rustls_default_provider_is_available_after_startup`
  builds `ServerConfig`/`ClientConfig` after startup and fails with the old panic if
  the installer is removed.

### F-2 Low, fixed: audit log permissions are only enforced at creation

`FileAudit::record` opened the log with `OpenOptions::mode(0o600)`, which only applies
when the file is created; a pre-existing log with looser permissions kept them.
Fixed: after opening, the file's mode is checked and tightened to `0600` on every
write on Unix (`agent/aries-mcp/src/safety.rs`). Exposure was bounded because the
profile directory is `0700`.

### F-3 Informational, accepted: Origin may be absent on `/mcp`

`origin_ok` (`agent/aries-mcp/src/http.rs`) accepts requests without an `Origin`
header, which non-browser MCP clients send. A malicious web page always sends
`Origin`, and a rebinding attack fails the loopback `Host` check, so this is accepted
and documented rather than tightened.

## Controls verified in code

- MCP HTTP binds `127.0.0.1` only; body size, session count and rate limits exist.
- Token is 32 random bytes hex, compared without early exit, printed only on stderr.
- `navigate` accepts `http`/`https` only (`is_web_url`); `file:` and `javascript:`
  URLs are rejected.
- Egress policy (`aries-curl/src/network_policy.rs`) refuses private, link-local and
  loopback targets unless explicitly allowed, with tests.
- URL scheme capability checks live in `aries-url-policy` with tests.

## Scanner status

Not run in this environment: `cargo-audit`, `cargo-deny`, `gitleaks`, `trivy` and
`semgrep` are not installed, and installing system packages was not authorized. Run
`cargo install cargo-audit && cargo audit` on the workspace to cover dependency
advisories before release.

## Release blockers

- F-1 must stay fixed (regression test in the suite).
- Dependency advisories must be triaged once a scanner is available.
