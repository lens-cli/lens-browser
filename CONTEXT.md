# Lens Browser — Context

An agent-first browser runtime in Rust:
- `crates/lens-core` — profile/session stores, kernel locks, supervisor + daemon RPC, vault, mailbox verification, authorization/approvals, CDP client/launcher/page automation, router/registry, flows, plugins, adapters, GIF encoder, redaction.
- `crates/lens-browser` — `lens-browser` CLI, stdio/HTTP MCP server, dashboard server (HTML/JS embedded), agent skills bundle.
- `crates/lens-lite` — `lens-lite` binary: HTTP core (redirects, cookies, SSRF-pinned resolver, caps), html5ever DOM arena, per-page worker isolation (sandbox primitives + allocator/time/RSS caps + V8 heap/script caps), admission control, CDP-subset WebSocket server, V8 JS runtime (`js.rs`) with DOM event/fetch/XHR/CORS/cookie contract, supported-CSS layout (`css.rs`/`layout.rs`), PNG/PDF renderer (`render.rs`) with redaction, conformance corpus tests.
- `conformance/` — pinned CDP target-lifecycle vectors.
- `benchmarks/` — Chromium baseline, lite G1 baseline, conformance baseline.
- `docs/` — protocol subset, ADR (V8 embedding), threat model, proof pack.
- `skills/lens-browser/SKILL.md` — agent harness skill bundle.
- `legacy/` + `src/` + `test/` — M0 JavaScript reference/oracle, still run by `npm test`; Rust is authoritative.

## Testing

- `cargo test --workspace` — unit/integration across macOS/Linux/Windows (GitHub Actions).
- `npm test` — legacy JS oracle tests (95 passing as of last run).
- Corpus parity/metrics: `cargo test -p lens-lite --test corpus` (set `LENS_BENCH_LITE_OUT` to regenerate `benchmarks/lite-baseline.json`).
- CDP conformance: `cargo test -p lens-lite --test conformance` (set `LENS_CDP_BASELINE_OUT` to regenerate baseline).
- Browser tests require Chromium (`CHROMIUM_PATH`/`CHROME_PATH` or installed Chrome); they skip when absent. CI runs on all three OS.

## Runtime model

- One daemon per user runtime dir; token + peer UID (Unix) or owner-only pipe ACL (Windows); idle timeout stops sessions with state save.
- Sessions: persistent profile-bound Chromium (one supervisor per profile holding kernel lock + Chromium child, child-swap for handoff) or ephemeral lite (`--ephemeral --engine lite`, one target/worker).
- Lite page JS/DOM: Rust owns the canonical arena; V8 wrappers carry `(epoch, nodeId)`; document replacement bumps epoch and rejects stale handles; script watchdog terminates runaway loops and kills the page worker; fetch always goes through Rust HTTP/CORS/SSRF controls.
- Handoff states: `stopping → starting_headed → running_headed → resuming → completed`, terminal `handoff_timeout` / `handoff_cancelled`, journal at `<profile>/handoff.json`, recovery on next start only after lock is acquirable.
- Targeting: `--profile`/`--session` → `LENS_SESSION`/`LENS_PROFILE` → single active session → else `ambiguous_target`/`no_active_session`.
- CLI errors: JSON with `code`, `message`, `details`; exit codes 0/1/2/3/4.

## Key rules

- Do not weaken the boundary enforcement in `lens-lite/src/sandbox.rs`, `admission.rs`, or `daemon.rs` handoff/locking without updating threat-model/proof tests.
- Redaction policy lives in `crates/lens-core/src/redaction.rs`; capture/network/console/trace/debug outputs must pass through it.
- External adapter configs never store credentials; credentials come from the vault (`providers` vault profile) via `credentialKey`.
- No story references or descriptive comments in shipped code; comments only for non-obvious constraints.
