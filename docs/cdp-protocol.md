# chromatin-lite CDP-compatible protocol subset (v0.1)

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
| `Runtime.evaluate` | `{expression, returnByValue?}` (session optional) | `{result:{type,value?}}` (V8 page context when JS runtime is active) |
| `LP.getText` | `{}` (session required) | `{text}` extracted visible text |
| `LP.getMarkdown` | `{}` | `{markdown}` |
| `LP.getLinks` | `{}` | `{links:[{text,href}]}` |
| `LP.getForms` | `{}` | `{forms:[{role,type,name,id,placeholder,label,value,text}]}` |
| `LP.getSnapshot` | `{}` | `{tree,refs:{eN:{role,name,tag,selector}}}` |
| `LP.click` | `{selector}` | `{clicked,nodeId,tag}` (visits DOM, checks visibility/disabled/covered/offscreen, dispatches click through V8) |
| `LP.fill` | `{selector,value}` | `{filled,value,nodeId}` (sets value, dispatches input/change) |
| `LP.type` | `{selector,text}` | `{filled,value,nodeId}` (append text, dispatches input/change) |
| `LP.layout` | `{}` | `{viewportWidth,viewportHeight,items:[{node,parent,tag,text,x,y,width,height,visible}]}` |
| `LP.getComputedStyle` | `{selector}` | computed style subset `{display,visibility,position,color,backgroundColor,width,height,fontSize,padding,margin,borderWidth,borderColor}` |

`Page.navigate` fetches `http(s)` URLs inside the target's page worker through the S019 HTTP core
(per-target cookie jar persists across navigations), parses the response with html5ever into the Rust
canonical DOM arena, executes scripts in a page-local V8 isolate (classic scripts and simple
classic and same-origin static ES module graphs), runs timers/fetch/XHR under an 800 ms settlement
window, and stores the resulting DOM in the worker for LP extraction. `Runtime.evaluate` evaluates in
the V8 page context (awaiting promises up to the script deadline) and falls back to read-only DOM
evaluation when no script runtime is needed.

`Page.captureScreenshot` (PNG) and `Page.printToPDF` render the supported-CSS layout in the worker
using the built-in rasterizer (see `docs/adr/0002-rendering.md`) and return base64 data plus the count
of redacted sensitive nodes. Layout/render paths outside the supported CSS subset return
`unsupported_capability`.

The V8 DOM bridge keeps node handles as `(document epoch, node id)` pairs: document navigation or
`document.open()/close()` bumps the epoch and stale wrappers throw a stale-document error instead of
accessing the new document. The isolate is created with a heap limit derived from the worker heap
budget, scripts run under a watchdog that terminates execution after `--worker-script-time-ms`
(default 1000 ms), and a timeout or OOM terminates the page worker while sibling pages continue.
Lite also applies same-origin external `<link rel="stylesheet">` CSS (capped at 8 sheets / 128 KiB each, cached per DOM revision). The JS Web API contract is explicitly scoped: DOM wrappers, DOM geometry (`getBoundingClientRect`, offset/client/scroll sizes, `document.elementFromPoint`), selector matching (`matches`, `closest`, element children/siblings), MutationObserver (`childList`, `attributes`, `characterData`, `subtree`, attribute filters/old values), Event/CustomEvent dispatch and
preventDefault/stopPropagation, timers, requestAnimationFrame, Promise/microtasks, performance.now,
fetch (with CORS + credentials + preflight semantics, FormData multipart bodies, URLSearchParams urlencoded bodies), XMLHttpRequest, localStorage/sessionStorage,
document.cookie, console, location, same-origin history.pushState/replaceState, URL and
URLSearchParams, navigator; no Node/process/filesystem APIs, no canvas/WebGL or
media playback, dynamic import, and top-level await. Static same-origin ES module imports/exports execute with V8 module resolution; cross-origin module scripts/imports are blocked.

## Browser and runtime manifest

| Method | Result |
|---|---|
| `Browser.getVersion` | `{protocolVersion:"1.3", product:"ChromatinLite/<version>", revision:"devtools-protocol-1.3", userAgent}` |
| `Browser.close` | `{}` and shuts the server down after stopping every page worker |
| `Lens.getManifest` | The versioned `EngineManifest` JSON (runtime API), identical to `chromatin-lite manifest` |

## Worker isolation boundary

Every target owns a separate `chromatin-lite __worker` process. The worker performs parsing, fetching,
cookies and extraction; the server only routes commands and metadata. Worker limits are enforced by
platform primitives plus an in-process allocation cap:

- macOS: Seatbelt sandbox profile (`sandbox_init`, default-deny except file reads, sysctl, mach lookup,
  outbound network, self signals) plus `RLIMIT_CPU` / `RLIMIT_CORE`.
- Linux: seccomp-BPF deny filter for shell/namespace/module/key/ptrace syscalls after startup, plus
  `RLIMIT_AS`, `RLIMIT_CPU` and `RLIMIT_CORE`.
- Windows: Job Object with process/job memory, process/job user-time limits, active-process limit 1,
  kill-on-close and die-on-unhandled-exception; the worker also applies extension-point-disable process mitigation (V8 JIT compatible).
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


## Manifest and capability scope

`Lens.getManifest` advertises `fetch` (`navigate`, `request`), `dom` (`parse`,
`extract.text`, `extract.links`, `extract.forms`, `a11y.tree`), `cookies`, `js` (`execute`),
`layout` (`compute`, `hitTest`, `visibility`), `input` (`click`, `type`, `fill`),
`screenshots` (`capture`), and `pdf` (`render`). Constraints explicitly mark WebGL and media
unsupported and list the CSS features outside the supported rendering subset.
