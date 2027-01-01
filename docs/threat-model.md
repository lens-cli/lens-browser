# Lens Browser Threat Model

Scope: the Lens Browser runtime, Chromium engine, lite engine, HTTP/SSRF core, MCP endpoints, external adapters, plugins, flows/batch, and capture/debug artifacts. Page content and external engine output are untrusted data, never instructions.

## Assets and trust boundaries

| Asset | Boundary | Controls (implementation) |
|---|---|---|
| Profile data / cookies / storage | Kernel profile lock + private `0700` dirs + `0600` files | `profile_lock.rs` (OS advisory/mandatory lock, holder metadata in `lock.meta`), supervisor owns lock and browser child; competing starts fail fast; archive verifies permissions and rejects symlinks |
| Vault secrets | AES-256-GCM + OS keychain or scrypt passphrase | `vault.rs`; fails closed when key unavailable; vault/profile secrets never forwarded to engines/providers |
| Agent authorization | Agent identity tokens + default-deny policy | `identity.rs` (`agt_` sha256-hashed), `authorization.rs` (revocable/expiring grants, default deny), `approvals.rs` (host-mediated single-use approval tokens bound to action/origin/session/resource) |
| Mailbox verification | Origin binding + redirect validation | `origins.rs`/`mailbox.rs`: canonical origin, punycode rejection, hop-by-hop redirect allowlist, code submission origin guard |
| Handoff state | Continuous supervisor lock + journal | `daemon.rs`: state machine stopping/starting_headed/running_headed/resuming; no unlock/relock gap; timeout/cancel closes headed and leaves journal; recovery requires lock acquisition before launch |
| Untrusted page parsing/fetch (lite) | Per-page worker process | `lens-lite/src/sandbox.rs` (macOS Seatbelt + rlimits; Linux seccomp-BPF + RLIMIT_AS/CPU/CORE; Windows Job Object memory/CPU/active-process + SetProcessMitigationPolicy dynamic-code; fail-closed), global-allocator heap cap, parent deadline/RSS kill, aggregate ceilings, admission limits + bounded queue + tenant fairness |
| Network egress (lite) | Connection-boundary SSRF guard | `lens-lite/src/http.rs`: validate URL host via `url::Host` (IPv6 literals), per-hop redirect validation, custom ureq resolver resolves + validates and pins connected addresses, blocks private/loopback/link-local/metadata/CGNAT/documentation/benchmark/IPv4-mapped/NAT64; proxy host resolved through same resolver; wire/decompressed caps |
| External engines/cloud providers | Operator allowlist + TLS + vault credential + trust scope | `adapters.rs`: wss required except explicitly allowlisted loopback; private/metadata endpoints blocked unless allowlisted; inline credentials rejected; vault-only bearer secret; command allowlist + read-only scope; failures mapped to clean Lens errors |
| Agent harnesses (MCP) | Loopback-only HTTP by default; bearer auth; Host/Origin checks; size/time limits | `mcp.rs`: non-loopback bind refused without explicit override; missing/wrong token 401/403; agent identity tokens limited to owned profiles; Host/Origin loopback validation; 1 MiB body cap; 5s read timeout; stdio trusted local |
| Plugins | Opt-in load, declared permissions, subprocess containment | `plugins.rs`: load logged; undeclared command or permission denied; subprocess timeout + kill; failures returned as errors, never panic runtime |
| Capture/log artifacts | Redaction policy | `redaction.rs`: URL query secret params/userinfo, sensitive headers (authorization/cookie/set-cookie/api keys), bearer tokens and `secret/token/password=` patterns redacted in network/console/trace/profiler/a11y/react/challenge/flow/batch/WebMCP outputs; black-box overlays on password/sensitive/token-like DOM in screenshots/PDF |
| Challenge flow | Bounded policy, normalized-origin logging | `daemon.rs` detection for Turnstile/reCAPTCHA/hCaptcha/Arkose/FunCaptcha/Cloudflare interstitial/generic human; auto-pass poll; at most `maxAttempts` (1–5) agent attempts; then human handoff; events store `scheme://host[:port]` origin only, never query/cookies/credentials |
| Dashboard | Loopback-only + Host/Origin + CSRF header | `dashboard.rs`: non-loopback refused without flag; Host/Origin loopback; state-changing POST requires `X-Lens-Dashboard: 1`; frame/url/title redacted |

## Named adversarial matrices

Captured results are in `docs/proof-pack.md`; tests are the source of truth.

| Matrix | Expected deny outcome | Tests |
|---|---|---|
| Cross-agent access (profile/session/vault/mailbox/export/delete) | Default deny without grant; revoked/expired grants denied; owner mismatch denied | `crates/lens-core/tests/auth.rs` (matrix & runtime authorization), `crates/lens-browser/tests/mcp_http.rs` (agent token denied for unowned profile) |
| Prompt-injection / host approval | Mutating high-impact actions require host-minted single-use approval; replay/mismatched origin/action/resource denied | `crates/lens-core/tests/auth.rs` (approval issue/consume once/mismatch/replay/expiry) |
| External engine/MCP trust | Inline credentials rejected; plaintext non-loopback rejected; unlisted/private/metadata endpoints blocked; command outside trust scope denied; MCP missing/wrong tokens, hostile Host/Origin, oversized body rejected; secrets absent from config/lists/logs | `crates/lens-browser/tests/adapters.rs`, `crates/lens-browser/tests/mcp_http.rs` |
| Mailbox redirect chains and lookalike origins | Off-origin redirects, punycode/lookalike hosts, too many hops, code submission to wrong origin rejected | `crates/lens-core/tests/mailbox.rs`, `origins.rs` tests |
| Windows ACL / symlink / reparse escapes | Private trees verified; symlink escapes rejected on archive/verify; owner-only pipe ACL | `crates/lens-core/tests/profile_archive.rs`, `crates/lens-core/tests/core.rs`, CI `windows-latest` daemon tests |
| Secret leak fixture (logs/capture/debug/challenge/network) | Unredacted query tokens, cookie/auth headers, bearer tokens, page secrets do not appear in network/console/errors/trace/profiler/a11y/react/challenge/flow/batch/WebMCP/screenshot/PDF outputs | `network_capture_features.rs`, `frames_debug_tools.rs`, `challenge.rs`, `flows_batch.rs`, `plugins_webmcp.rs`, `flows_batch.rs` batch URLs |
| Lite page isolation (crash/OOM/timeout/RSS/aggregate/admission) | Breaching worker killed; sibling pages unaffected; slot released; excess work queued bounded or rejected `overloaded` | `crates/lens-lite/tests/isolation.rs` |
| SSRF connection boundary | Private/loopback/metadata targets refused direct/redirect/DNS-rebind/proxy/IPv6/NAT64 unless explicitly allowed | `crates/lens-lite/tests/http.rs` |
| Handoff lock and recovery | Competing start refused during handoff; timeout/cancel leave no browser; crash recovery waits for lock and never launches two browsers | `crates/lens-browser/tests/handoff_lifecycle.rs`, `handoff.rs` |

## Residual risks and explicit exceptions

1. **Lite untrusted JavaScript boundary (S021/S028):** lite does not execute page JavaScript yet. The worker isolation boundary (S032) is implemented and tested for parsing/fetch/native code; the "page JS cannot read host files, spawn processes, or reach unallowlisted network targets in lite" adversarial fixture is blocked on S021. Owner @Latch. Completion criterion: JS runs only inside the S032 worker with sandbox caps enforced and adversarial JS fixtures fail to escape or reach unallowlisted targets.
2. **Lite rendering/layout/WebGL/media (S022/S023/S031):** not implemented; Chromium remains the engine for screenshots/PDF/interaction layouts. Owner @Latch. Completion criterion: S023 rendering spike + CSS corpus; layout/hit-test click/type; WebGL/media fixtures pass on supported platforms.
3. **Threat-model review:** this document was authored by @Latch during implementation; independent review by @Hawk and confirmation from Isaac/Godel is still pending.
4. **Chromium page-level network policy:** the lite engine enforces SSRF at the connection boundary; Chromium runs with its own browser sandbox and proxy/network stack (operator-managed). No custom Chromium network egress policy is enforced by Lens beyond the browser's defaults.
5. **Dashboard/MCP authentication:** MCP HTTP requires a bearer token; the dashboard relies on loopback binding + Host/Origin + CSRF header and does not have a separate login. Operators exposing either beyond loopback do so explicitly with `--allow-non-loopback` and must add network controls.
