# lens-lite CDP-compatible protocol subset (v0.1)

Pinned upstream reference: Chrome DevTools Protocol 1.3 schema (`devtools-protocol-1.3`).
Interoperability is claimed only for the commands and events enumerated below; anything
else returns JSON-RPC error `-32601`.

Transport: WebSocket at `ws://127.0.0.1:<port>/devtools/browser`, newline-free
JSON-RPC 2.0 objects (`id`, `method`, `params`, optional `sessionId`; responses `id`, `result` or `error`).

## Targets and sessions

| Method | Params | Result |
|---|---|---|
| `Target.createTarget` | `{url, tenant?, timeoutMs?}` | `{targetId}` (admission queue returns `overloaded` on saturation/timeout) |
| `Target.attachToTarget` | `{targetId, flatten:true}` | `{sessionId}` = `S_<targetId>` |
| `Target.closeTarget` | `{targetId}` | `{success}` |
| `Target.getTargets` | `{}` | `{targetInfos:[{targetId,type:"page",title,url,attached,workerPid,workerAlive,workerError,tenant}]}` |

## Page

| Method | Params | Result |
|---|---|---|
| `Page.enable` | `{}` | `{}` |
| `Page.navigate` | `{url}` (requires `sessionId`) | `{frameId}` |

## Runtime

| Method | Params | Result |
|---|---|---|
| `Runtime.evaluate` | `{expression, returnByValue?}` (session optional) | `{result:{type,value?}}` |
| `LP.getText` | `{}` (session required) | `{text}` extracted visible text |
| `LP.getMarkdown` | `{}` | `{markdown}` |
| `LP.getLinks` | `{}` | `{links:[{text,href}]}` |
| `LP.getForms` | `{}` | `{forms:[{role,type,name,id,placeholder,label,value,text}]}` |
| `LP.getSnapshot` | `{}` | `{tree,refs:{eN:{role,name,tag}}}` |

`Page.navigate` fetches `http(s)` URLs inside the target's page worker through the S019 HTTP core
(per-target cookie jar persists across navigations), parses the response with html5ever, and stores the
document in the worker for LP extraction. `Runtime.evaluate` supports `document.title` and `innerText`
expressions in v0.1; full evaluation lands with the DOM/JS milestone.

## Browser and runtime manifest

| Method | Result |
|---|---|
| `Browser.getVersion` | `{protocolVersion:"1.3", product:"LensLite/<version>", revision:"devtools-protocol-1.3", userAgent}` |
| `Browser.close` | `{}` and shuts the server down after stopping every page worker |
| `Lens.getManifest` | The versioned `EngineManifest` JSON (runtime API), identical to `lens-lite manifest` |

## Worker isolation boundary

Every target owns a separate `lens-lite __worker` process. The worker performs parsing, fetching,
cookies and extraction; the server only routes commands and metadata. Worker limits are enforced by
platform primitives plus an in-process allocation cap:

- macOS: Seatbelt sandbox profile (`sandbox_init`, default-deny except file reads, sysctl, mach lookup,
  outbound network, self signals) plus `RLIMIT_CPU` / `RLIMIT_CORE`.
- Linux: seccomp-BPF deny filter for shell/namespace/module/key/ptrace syscalls after startup, plus
  `RLIMIT_AS`, `RLIMIT_CPU` and `RLIMIT_CORE`.
- Windows: Job Object with process/job memory, process/job user-time limits, active-process limit 1,
  kill-on-close and die-on-unhandled-exception; the worker also applies dynamic-code process mitigation.
- All platforms: a global-allocator heap cap aborts the worker on breach; the parent enforces a per-command
  deadline, per-worker RSS cap and aggregate RSS/CPU ceilings, marks the target failed and releases its slot.

A platform that cannot install its primitive causes the worker to fail closed (exit before processing
commands), so the target operation fails instead of parsing untrusted content unsandboxed.

Admission control is per server: `--max-workers`, `--max-workers-per-tenant`, `--max-queue`,
`--aggregate-rss-bytes`, `--aggregate-cpu-ms`, `--worker-time-ms`, `--worker-rss-bytes`,
`--worker-heap-bytes`. Requests beyond worker limits queue in a bounded FIFO with round-robin tenant
fairness and deadline cancellation; a full queue or expired waiter returns `overloaded`.

## Events

None emitted in v0.1. Event ordering and session/context semantics are pinned in the
full protocol document as capability milestones land.

## Conformance

Pinned vectors live in `conformance/cdp-target-lifecycle.json`; the stored baseline across the lite
endpoint and the pinned Chromium build is `benchmarks/cdp-target-lifecycle-baseline.json`. Each later
capability story (S019–S023) must pass its conformance vectors against the same baseline. Parity is
claimed only for the enumerated subset above; all other methods return `-32601`.
