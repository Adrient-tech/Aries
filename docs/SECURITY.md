# Aries security

How Aries protects you and your computer, and how to report a vulnerability.

## Contents

1. [Report a vulnerability](#1-report-a-vulnerability)
2. [Process model](#2-process-model)
3. [Sandbox](#3-sandbox)
4. [Network process](#4-network-process)
5. [Certificate checks](#5-certificate-checks)
6. [Signed updates](#6-signed-updates)
7. [Local access: MCP and automation](#7-local-access-mcp-and-automation)
8. [The AI agent](#8-the-ai-agent)
9. [Stored data](#9-stored-data)

## 1. Report a vulnerability

Email **info@adrient.com**. Do not open a public issue for a security problem.

Please include:

- the Aries version and your Linux distribution;
- what you found and what an attacker gains;
- steps to reproduce, or a small test page or script;
- whether the problem is already public.

We confirm receipt, investigate, and tell you what we decide. Please give us a reasonable time to ship a fix before you publish details.

## 2. Process model

Aries separates risky work from the main process. By default on Linux:

| Process | What it does |
|---|---|
| Browser | The window, tabs, settings, downloads, profile. |
| Renderer, one per tab and site | Parses the page, runs its scripts, lays it out and paints it. A page from one site cannot share a process with a page from another site. |
| Network | Sockets and, in full mode, the fetch service: HTTP, TLS, cookies, cache and CORS. |
| Image decode | Decodes images from the network. |
| Media | Decodes audio and video. |

Each helper is the same `aries` executable started with an internal `--aries-helper=<kind>` argument. The parent gives it one end of a Unix socket pair and asks the kernel to kill it if the parent dies. A helper applies its own, tighter sandbox policy as its first act.

The parent treats every byte from a helper as untrusted:

- messages are framed, and lengths are checked against the channel's frame limit and the bytes present;
- sizes are checked against limits the parent chose, and timeouts are enforced;
- a helper that misbehaves is killed and restarted;
- after three failures in a row the parent stops using that helper and does the work in its own process.

A renderer that crashes shows "This page crashed. Reload to try again." in its tab. Reload starts a new process.

Panics in page-facing code unwind. Guards at the V8 callback boundary and on the engine's worker threads turn a fault reached by page content into a thrown script error or a skipped task, so one page cannot end the browser.

## 3. Sandbox

The sandbox is on by default on Linux and installed right after argument parsing, before any thread starts.

- **Landlock** limits which files the process can open. The browser may read system libraries, fonts, GPU paths, `/etc/ssl`, `/proc/self`, and its profile, cache and download folders. Only the executable and system library folders can be executed. Landlock needs Linux 5.13 or newer.
- **seccomp** removes dangerous system calls: `ptrace`, `mount`, `kexec`, `bpf`, `keyctl`, `add_key`, `personality`, `unshare`, `setns`, `io_uring` and `clone` with namespace flags fail with `EPERM`.
- **Renderer processes** use a tighter policy than the browser. They cannot write to the download folder.
- **The image-decode helper** can open no files except `/proc/self`, `/dev/null` and `/dev/urandom`, and seccomp also blocks `socket`, `connect`, `bind`, `listen`, `accept` and `execve`. It can only read and write its one socket.
- **The network helper** has a policy that allows network sockets and writes only to its cache and temporary folders.

If the kernel has no Landlock or seccomp, Aries says so on standard error and keeps running without that layer.

## 4. Network process

In full mode the network process owns HTTP, TLS, cookies, the HTTP cache and CORS checks, so a compromised renderer cannot read the cookie database or open sockets itself. Renderers ask it for resources through the framed channel in section 2.

Related protections in the network stack:

- Content Security Policy, CORP, CORB/ORB and CORS checks run in the fetch layer.
- URL scheme capability checks live in `aries-url-policy`.
- The ad and tracker blocker (`aries-content-blocker`) is on by default.
- `aries-engine` can refuse connections to private, link-local and loopback ranges (`--block-private-networks`, `--block-cidrs`) and block `file:` access (`--block-host-file-access`).
- Proxy settings, a pinned CA bundle (`--ca-cert`) and client certificates are available. TLS verification stays on unless you pass `--insecure-disable-tls-host-verification`.
- The TLS library is built into the binary.

## 5. Certificate checks

After the TLS library validates the certificate chain, Aries runs further checks on every HTTPS handshake (`engine/net/aries-fetch/src/revocation/`):

| Check | What it does |
|---|---|
| Pushed revocation list | A signed list of blocked public keys and revoked serial numbers per issuer, checked for the leaf and every intermediate certificate. The list is downloaded from the address in the setting `crlset_url`. |
| OCSP stapling | The server's stapled OCSP response is parsed and its signature is verified with the issuer key or a delegated responder. A verified "revoked" answer fails the connection. |
| Certificate Transparency | Signed certificate timestamps from the certificate, the TLS extension and the OCSP response are verified against known log keys. The log list is signed and refreshed from `ct_log_list_url`; Certificate Transparency stops being enforced when the log list is older than 70 days, so each release ships a fresh one. |
| HSTS preload | A built-in list of hosts that must use HTTPS. Aries rewrites `http` and `ws` requests for those hosts to `https` and `wss`. |

The revocation list and the log list are signed with the release key (section 6). A downloaded list that fails the signature check is ignored.

## 6. Signed updates

Updates, the revocation list and the log list are signed with one ed25519 release key. The public key is compiled into the browser. The private key stays on the release machine, outside the repository (`scripts/release/gen-update-key.sh`; see [BUILD.md](BUILD.md#16-signing-releases)).

The browser installs an update only when:

- the manifest signature and the signature of each archive match the compiled-in key;
- the manifest has not expired;
- the manifest version is not lower than the running version or any manifest accepted before (rollback protection);
- the archive SHA-256 matches, and the unpacked binary is unchanged before the swap.

Signatures are domain-separated, so a signature made for one purpose cannot be used for another. The new binary is put in place with one rename, the previous binary and resources are kept, and the update can be rolled back.

## 7. Local access: MCP and automation

The Aries MCP server lets an AI program drive the browser. Access is local only ([MCP_SERVER.md](MCP_SERVER.md)).

- **Standard input and output.** Only the program that started the server can talk to it. The operating system process boundary is the authorization.
- **Local HTTP.** The server binds to `127.0.0.1` only. Every request needs `Authorization: Bearer <token>`. The token is 32 random bytes (64 hex digits), new at every start, compared in constant time, printed only on standard error and stored in an owner-only file (mode 0600 in a 0700 folder).
- **Host and Origin checks.** `Host` must be `localhost`, `127.0.0.1` or `[::1]` with the server's port, which stops DNS rebinding. `Origin`, when present, must be the server's own or listed with `--allow-origin`, so a web page cannot call the endpoint. Limits exist for body size, session count and call rate.
- **In the browser window** the MCP server is off unless you pass `--mcp-server` or set the `mcp_server` setting.
- **Approval.** Logins, payments, downloads, form sends, request replay and script evaluation need the person's answer. A site allow list, per-tool rules and a rate limit (120 calls a minute by default) apply. Deny rules always win.
- **Page text is data.** Results that carry page text are labelled as untrusted, and no page text decides what is allowed.
- **Audit log.** Every call is written to `audit.jsonl` with typed text redacted to lengths.
- `navigate` and `tab_new` accept only `http` and `https`.

`aries-engine serve` binds to `127.0.0.1` by default and checks the `Host` and `Origin` headers of every request. Whoever can open a connection to its port controls that engine, so keep the default address and do not expose the port to a network.

## 8. The AI agent

The built-in agent ([AI_AGENT.md](AI_AGENT.md)) treats page text as untrusted data and asks before it clicks, types, scrolls or navigates, unless you turn on auto mode or set an `allow` rule. `deny` rules always win. Provider keys are held in the desktop keyring or in a 0600 file, zeroed in memory, never written to settings or logs, and sent only over HTTPS or to a loopback address. Redirects are never followed on provider calls.

## 9. Stored data

- The password vault (logins, passkeys, addresses, payment details) is encrypted with XChaCha20-Poly1305. The vault key is held in the desktop keyring, with a private 0600 file as the fallback. Nothing readable is written to disk: the vault is sealed in memory and saved through a temporary file and a rename.
- Profile, token and audit files are created owner-only.
- Secrets never appear in logs. Error messages from the vault and key store never contain secrets.

[Back to README](../README.md)

Security contact: info@adrient.com
