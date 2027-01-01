# ADR 0001: V8 embedding approach for the lite engine

- Status: Accepted; implemented in S021 with the `v8` crate (rusty_v8)
- Date: 2027-01-01

## Context

The lite engine needs JavaScript execution with Chromium semantics (S021). Candidates:
`rusty_v8` (direct V8 bindings) and `deno_core` (V8 plus an ops layer, module loader, and
task scheduling). Both are permissively licensed and neither is Obscura or agent-browser.

## Decision

Use `rusty_v8` directly behind a thin engine-owned runtime (isolate lifecycle, context,
script execution, microtask/timer queue integration with our event loop). Do not adopt
`deno_core`'s full runtime: we need explicit control over page worker processes, memory
accounting, and deterministic teardown for the S032 isolation boundary, and we already
own the DOM/Web API contract in Rust.

## Consequences

- We implement our own module/timer/event-loop glue and worker lifecycle.
- V8 platform initialization and snapshot caching are our responsibility; CI caches
  `rusty_v8` builds.
- If S021 measurements show the glue cost dominates, the ADR may be revisited with
  `deno_core` as the fallback; the capability contract is unaffected.
