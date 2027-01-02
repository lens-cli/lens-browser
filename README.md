# Chromatin

> Formerly Lens Browser. The product, crates, binaries, and environment variables are now named Chromatin.

An agent-first browser: durable per-agent identities on real Chromium plus an in-repo lightweight Rust headless engine for anonymous work, behind one engine contract.

- **Chromium engine** — persistent profiles (`--profile`), headed/headless operation, human handoff, full automation surface.
- **Lite engine (`chromatin-lite`)** — in-repo Rust engine for cheap anonymous page reads. Each page runs in its own worker process with platform sandboxing, heap/time/RSS caps, SSRF-guarded HTTP, cookie jar, HTML extraction, accessibility snapshots, V8 JavaScript execution (DOM, events, timers, fetch/XHR with CORS/cookies), supported-CSS layout/click/type, and PNG/PDF rendering with sensitive-content redaction. See `docs/adr/0002-rendering.md` and `docs/cdp-protocol.md` for the exact supported contract.
- **Runtime** — a singleton local daemon owning profiles, sessions, supervisors, locks, engine handshakes, and the command surface. Every CLI and MCP command shares this implementation.

The full feature spec lives in the squad workspace (`.claude/work/features/full-lens-browser/spec/SPEC.md`). Architecture notes are in `CONTEXT.md`, the security boundary in `docs/threat-model.md`, and captured proof results in `docs/proof-pack.md`. The Rust implementation is authoritative; the M0 JavaScript reference implementation has been retired.

## Build and test

```bash
cargo build --workspace
cargo test --workspace
```

Binaries are `target/debug/chromatin` and `target/debug/chromatin-lite`. Set `CHROMATIN_HOME` to isolate profiles, sessions, vaults, flows, plugins, and adapters (defaults to `~/.chromatin`). Chromium is discovered via `CHROMIUM_PATH`, `CHROME_PATH`, or standard install locations.

## Quick start

```bash
# Persistent Chromium profile (identity)
chromatin profile.create work
chromatin page.open https://example.com --profile work
chromatin page.inspect --profile work        # deterministic semantic tree + refs e1..eN
chromatin page.click e3 --profile work
chromatin page.text --profile work

# Anonymous read on the lite engine
chromatin session.create --ephemeral --engine lite
chromatin session.start <sessionId>
chromatin page.open https://example.com --session <sessionId>
chromatin page.text --session <sessionId>

# Starting a profile visibly for a human
chromatin browser.start --profile work --mode headed
chromatin browser.handoff --profile work --mode headed --detach
chromatin handoff.status --profile work
chromatin handoff.complete --profile work
```

## Targeting rule

Every engine-facing command accepts `--profile <name>`, `--session <id>`, and `--engine`. Resolution order is:

1. explicit `--profile` or `--session` flag;
2. `CHROMATIN_SESSION` environment variable (session id), then `CHROMATIN_PROFILE` (profile name);
3. if exactly one active session exists, use it;
4. otherwise fail with `ambiguous_target` (listing candidate sessions) or `no_active_session`.

Lite sessions are anonymous: `session.create --ephemeral --engine lite` is required; binding lite to a profile is rejected (`invalid_session`). Profile sessions always stay on Chromium.

## CLI contract

- With `--json`, stdout is machine-readable JSON only (`{"ok":true,...}` or `{"ok":false,"error":{"code","message","details"}}`); progress and diagnostics go to stderr. No interactive prompts on non-TTY.
- Exit codes: `0` success, `1` runtime/command failure, `2` usage/validation error, `3` unsupported capability/engine, `4` timeout/unknown outcome.
- Errors carry recovery hints and structured details (e.g., stale refs tell you to take a fresh `page.inspect`).
- `--help` works on every command.

## Command reference

**Profiles and sessions**
- `profile.create|list|show|delete <name> [--yes]`
- `session.create [--profile <name> | --ephemeral] [--engine auto|lite|chromium] [--mode headless|headed]`
- `session.list|show <id>|start <id>|stop <id>|delete <id> --yes`
- `browser.start --profile <name> [--mode headed|headless]`, `browser.stop --profile <name>`
- `browser.handoff --profile <name> [--mode headed|headless] [--detach] [--timeout <ms>]`, `handoff.status|complete|cancel --profile <name>`

Handoff blocks by default with stderr progress, checkpoints state, and keeps the supervisor's kernel profile lock across transitions. `--detach` returns a handoff id immediately. Timeout (default 10 minutes) and cancellation close the headed window and leave a journal for recovery on the next start; normal completion resumes headless with cookies/localStorage intact.

**Engine lifecycle and adapters**
- `engine.start [--allow-private-network]`, `engine.stop`, `engine.list`
- `engine.install|upgrade --source <path> --version <v> [--engine lite] [--sha256 <hex>] [--api-version 1]`
- `adapter.load <config.json>`, `adapter.list`, `adapter.remove <name>`, `adapter.smoke <name>`, `adapter.call <name> <method> [paramsJson] [--session <cdpSession>]`

External and cloud CDP adapters require an operator allowlist, enforce `wss://` with certificate verification (plaintext `ws://` only for explicitly allowlisted loopback), block private/metadata addresses unless explicitly allowlisted, load provider tokens from the vault (`credentialKey`), reject inline credentials, and reject commands outside the configured trust scope (`read-only` restricts to read commands; full requires an explicit command list).

**Navigation, reading, snapshots**
- `page.open <url>`, `page.text`, `page.inspect`, `page.find <query>`, `page.get <url|title|ready|state|scrollY>`
- `page.locate <role|text|label|css|xpath> <value>`, `page.is <ref> <visible|hidden|enabled|disabled|checked|focused|attached|editable>`
- `page.back`, `page.forward`, `page.reload`, `page.frames`, `page.frame-text <frame>`, `page.frame-eval <frame> <expr>`

**Interaction**
- `page.click|dblclick <ref>`, `page.fill <ref> <value>`, `page.type <ref> <text>`, `page.focus <ref>`
- `page.press <key>`, `page.keyboard <combo>` (e.g. `Control+A`), `page.hover <ref>`
- `page.select <ref> <value>`, `page.check|uncheck <ref>`, `page.scroll <up|down|top|bottom> [amount]`
- `page.drag <from-ref> <to-ref>`, `page.mouse <x> <y>`, `page.upload <ref> <file>`

Action failures report specific causes: `element_hidden`, `element_disabled`, `element_covered`, `element_offscreen`, `stale_ref`, `unknown_ref`.

**Capture, state, debug**
- `page.screenshot <file.png>`, `page.pdf <file.pdf>`, `page.record <file.gif> [durationMs]`, `page.diff <a> <b>`
- `page.eval <expr>`, `page.storage.get|set`, `page.cookies.get|set`, `page.clipboard-write|read`, `page.pushstate <url>`, `page.download <ref> <dir>`
- `page.console`, `page.errors`, `page.network`, `page.wait <selector>`, `page.wait-text <text>`, `page.wait-network <pattern>`
- `page.route <pattern> block|mock [status] [body]`, `page.unroute [pattern]`, `page.routes`
- `page.dialog-policy accept|dismiss|clear [promptText]`, `page.dialogs`
- `page.trace <file>`, `page.profiler <file> [durationMs]`, `page.vitals`, `page.a11y`, `page.highlight <ref>`, `page.react`
- `page.challenge`, `challenge.handle --profile <name> [--max-attempts N] [--mode ...] [--timeout ms] [--agent-eval expr] [--auto-pass-ms ms]`, `challenge.events --profile <name>`
- `tab.list`, `tab.new [url]`, `tab.switch <targetId>`, `tab.close [targetId]`

Screenshot, PDF, network, console, trace, profiler, a11y, React, WebMCP, flow/batch, and challenge outputs pass through the redaction policy: URL query secrets and sensitive headers are `[REDACTED]`, token/secret/password assignments and bearer credentials are redacted, and sensitive page fields (`input[type=password]`, `[data-sensitive]`, `[data-private]`, token-like text) are blacked out in screenshot/PDF captures.

`page.record` is Chromium-only: it captures CDP screencast frames and writes a playable animated GIF (`GIF89a`, loop extension, LZW-encoded frames) so recording works without external tools or codecs. Lite sessions do not implement `page.record` and return `unsupported_capability` (exit 3); the output format is animated GIF only (no WebM/MP4).

**Flows and batch**
- `flow.record <name>`, `flow.stop`, `flow.run <name> [--continue]`, `flow.list|show <name>|delete <name>`
- `batch.text <url>... [--fail-fast]`

Flow replay uses the same daemon command path; default stops on first failure, `--continue` runs remaining steps. `batch.text` runs each URL in an isolated lite worker and reports per-item success/failure; default continues, `--fail-fast` stops on first failure, URLs are redacted in results.

**Lite engine capabilities**
- `page.open`/`page.text`/`page.inspect`/`page.find`/`page.get`/`page.eval` on a lite session run V8 scripts, timers, fetch/XHR and CSS-aware extraction; `page.click`, `page.fill`, `page.type` use lite layout/hit-testing and dispatch DOM events; `page.screenshot` and `page.pdf` render the supported-CSS subset and redact sensitive fields. Unsupported CSS/WebGL/media return `unsupported_capability` (exit 3) so callers can start a new Chromium task; pages stay pinned to their engine.
- Lite manifest advertises `js.execute`, `layout.compute/hitTest/visibility`, `input.click/type/fill`, `screenshots.capture`, `pdf.render` with explicit constraints (`modules: static-imports-same-origin`, `dynamicImport/topLevelAwait: unsupported`, `webgl/media: unsupported`, supported CSS list).

**MCP, skills, WebMCP, plugins**
- `mcp` — stdio MCP server (protocol `2025-03-26`) exposing the command surface as tools plus the `chromatin://skills/chromatin` resource.
- `mcp.http [--bind 127.0.0.1] [--port 8765] [--token-file path] [--allow-non-loopback]` — loopback HTTP MCP requiring `Authorization: Bearer <token>` (operator token or agent identity token restricted to owned profiles), with Host/Origin checks, 1 MiB body limit, and read/write timeouts.
- `skills [--out <path>]` — versioned agent skill bundle matching the CLI version.
- `webmcp.tools`, `webmcp.call <tool> [argsJson]` — discover and invoke WebMCP tools provided by the current page through `navigator.modelContext`; results are redacted.
- `plugin.load <manifest.json>`, `plugin.list`, `plugin.run <plugin> <command> [input] [--timeout <ms>]` — opt-in plugin interface with declared permissions (denied otherwise), logged loads/runs, subprocess containment and timeouts; failing plugins cannot crash the runtime.

**Dashboard**
- `dashboard [--bind 127.0.0.1] [--port 8766] [--allow-non-loopback]` — loopback web dashboard listing profiles/sessions with mode, engine, and state, streaming live session frames, and showing/actioning human handoff requests (complete/cancel). Host/Origin checked, CSRF header required for state-changing actions, non-loopback bind refused without explicit override.

## Engines and routing

Engines advertise a versioned capability manifest. The runtime registry/ router matches operation requirements against manifests, records routing decisions, pins pages after state, and never hard-codes engine names per command. `engine.list` reports registered engines plus loaded adapters. Lite session reads route to the lite engine; Chromium-only operations on a lite session return `unsupported_capability` (exit 3), never a silent engine switch.

Lite protocol subset: `docs/cdp-protocol.md`, pinned to `devtools-protocol-1.3`. Conformance vectors: `conformance/cdp-target-lifecycle.json`; baselines: `benchmarks/cdp-target-lifecycle-baseline.json`, `benchmarks/chromium-headless-baseline.json`, `benchmarks/lite-baseline.json`.

## Security model

- Profiles are private `0700` directories with kernel-held exclusive locks owned by supervisors; competing starts are refused before any browser launches.
- Handoff keeps the same supervisor lock across transitions and recovers from a journal only after confirming the previous browser is gone.
- Vault uses AES-256-GCM with OS keychain or scrypt passphrase (`CHROMATIN_VAULT_PASSPHRASE`); it fails closed when the key is unavailable.
- External adapters and MCP have explicit trust boundaries (`docs/threat-model.md`).
- Lite workers are sandboxed per page: macOS Seatbelt profile + resource limits; Linux seccomp-BPF deny filter + `RLIMIT_AS`/`RLIMIT_CPU`/`RLIMIT_CORE`; Windows Job Object memory/CPU limits + active-process limit + dynamic-code mitigation; global-allocator heap cap; parent-enforced per-command deadline and RSS/aggregate ceilings; platforms that cannot enforce the boundary fail closed. Admission is bounded with per-tenant fairness, backpressure queue, deadline cancellation, and `overloaded` errors.
- HTTP SSRF guard validates every redirect hop and the connected resolved address (pinned resolver), covering IPv4/IPv6 private, loopback, link-local, metadata, CGNAT, documentation/benchmark ranges, IPv4-mapped, and NAT64 addresses; proxy host resolution follows the same policy.

## Milestones and state

- **M0** (contract, protocol, corpus baseline, profile store) — complete.
- **M1** (lite boundary, HTTP, DOM extraction, runtime lifecycle, G1 gate) — complete: static corpus parity with Chromium, concurrency-4 G1 metrics pass (lite p50 RSS ~1.2% of Chromium, wall ~3.4% of Chromium).
- **M2** (full Chromium command surface, vault/mailbox, sessions/state, challenge handling, security policies) — largely implemented; see `docs/proof-pack.md` for per-story status and explicit exceptions.
- **M3+** (lite JS/V8, layout/interaction, rendering, integrations depth, engine hardening, closeout) — tracked in the spec and sprint plan; waiting items are listed with owners and completion criteria in `docs/proof-pack.md`.

## Provenance and license

MIT licensed. The architecture studies public projects (Obscura, agent-browser, Lightpanda, Cloudflare Kitesurf, Lens Tab) for ideas only; none are dependencies or vendored code. Rust dependencies are crates.io packages pinned in `Cargo.lock`; no third-party captcha-solver integrations are included.
