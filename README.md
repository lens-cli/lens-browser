# Lens Browser

An agent-first browser: durable per-agent identities on real Chromium plus an in-repo lightweight headless engine for anonymous work, behind one engine contract.

Rust workspace: `crates/lens-core` (runtime core) and `crates/lens-browser` (CLI). The M0 JavaScript under `src/` + `test/` is a temporary reference implementation being ported to Rust; TypeScript is reserved for the later dashboard UI.

Feature spec lives in the local `.claude/work/features/full-lens-browser/spec/SPEC.md` (gitignored squad infrastructure).
