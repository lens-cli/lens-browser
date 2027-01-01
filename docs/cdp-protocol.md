# lens-lite CDP-compatible protocol subset (v0.1)

Pinned upstream reference: Chrome DevTools Protocol 1.3 schema (`devtools-protocol-1.3`).
Interoperability is claimed only for the commands and events enumerated below; anything
else returns JSON-RPC error `-32601`.

Transport: WebSocket at `ws://127.0.0.1:<port>/devtools/browser`, newline-free
JSON-RPC 2.0 objects (`id`, `method`, `params`, optional `sessionId`; responses `id`, `result` or `error`).

## Targets and sessions

| Method | Params | Result |
|---|---|---|
| `Target.createTarget` | `{url}` | `{targetId}` |
| `Target.attachToTarget` | `{targetId, flatten:true}` | `{sessionId}` = `S_<targetId>` |
| `Target.closeTarget` | `{targetId}` | `{success}` |
| `Target.getTargets` | `{}` | `{targetInfos:[{targetId,type:"page",title,url,attached}]}` |

## Page

| Method | Params | Result |
|---|---|---|
| `Page.enable` | `{}` | `{}` |
| `Page.navigate` | `{url}` (requires `sessionId`) | `{frameId}` |

## Runtime

| Method | Params | Result |
|---|---|---|
| `Runtime.evaluate` | `{expression, returnByValue?}` (session optional) | `{result:{type,value?}}` |

v0.1 supports `document.title` evaluation only; full evaluation lands with the DOM/JS milestone.

## Browser

| Method | Result |
|---|---|
| `Browser.getVersion` | `{protocolVersion:"1.3", product:"LensLite/<version>", revision:"devtools-protocol-1.3", userAgent}` |
| `Browser.close` | `{}` and shuts the server down |

## Events

None emitted in v0.1. Event ordering and session/context semantics are pinned in the
full protocol document as capability milestones land.

## Conformance

S018 carries the pinned schema revision and target-lifecycle vectors. Each later capability
story (S019–S023) must pass its conformance vectors against the same baseline.
