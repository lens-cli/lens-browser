# Chromatin Proof Pack (current scope)

Captured on 2027-01-02 on branch `latch/m0` (Mac host, Chromium available). CI runs the Rust workspace suite on `ubuntu-latest`, `macos-latest`, and `windows-latest` (Rust-only; the legacy Node oracle is retired). Re-run commands from the repo root; browser-dependent tests skip cleanly when Chromium is absent.

## Suite results

| Check | Command | Result |
|---|---|---|
| Rust workspace | `cargo test --workspace` | all tests pass (see per-crate suites below) |
| CI matrix | GitHub Actions `.github/workflows/ci.yml` | Rust-only matrix; green on ubuntu/macOS/windows for V8/lite engine commits (runs 53186865325, 53189990486, 53251066717 for final closeout commit 49f7f52) |

Per-crate Rust suites (counts from latest local run):
- `chromatin-core`: `auth` 6, `browser` 2, `core` 4, `doctor` 1, `mailbox` 6, `profile_archive` 4, `router` 15 (including hit-rate report), `setup` 1, `vault` 5, unit (`gif` LZW round-trip) 1 — 45 tests.
- `chromatin`: 28 integration binaries / 30 default tests + 1 ignored generator covering adapters, daemon lifecycle, engine runtime, lite sessions/features, handoff lifecycle, interactions, locators/is, capture/redaction, network/routes/dialogs/clipboard/download, frames/debug tools, flows/batch, plugins/WebMCP, record GIF, MCP stdio/HTTP, dashboard, challenge, targeting/help, `media_webgl` (2), and `visual_parity` (ignored generator).
- `chromatin-lite`: `cdp` 2, `conformance` 1, `corpus` 1, `css_layout` 23, `dom` 5, `http` 12, `isolation` 8, `js` 15, unit module scanner 1 — 68 tests.
- Total Rust tests: 143 default tests + 1 ignored visual parity generator.

## Gate G1 — lite corpus vs Chromium baseline

Reproduce:

```bash
cargo test -p chromatin-lite --test conformance
CHROMATIN_BENCH_LITE_OUT=$PWD/benchmarks/lite-baseline.json cargo test -p chromatin-lite --test corpus
cat benchmarks/lite-baseline.json
```

Captured results (`benchmarks/lite-baseline.json`, Chromium parity verified `true`):
- Text, links, and forms extraction match Chromium headless on `static.html` and `static-form.html`; both static corpus pages carry expected tokens.
- Concurrency 4: lite wall p50 ≈ 19.97 ms, p95 ≈ 20.03 ms, max ≈ 20.03 ms; per-page RSS p50 ≈ 8.62 MB; pool RSS ≈ 40.27 MB.
- Chromium baseline medians (`benchmarks/chromium-headless-baseline.json`): wall 590.08 ms, RSS 717.28 MB, CPU 565 ms.
- G1 thresholds: lite RSS p50 ≤ 25% Chromium → 1.20% (pass); lite wall p50 ≤ 1.5× Chromium → 0.034× (pass).

## S018/S019/S020 — lite engine contract, HTTP core, extraction

Reproduce: `cargo test -p chromatin-lite`, `cargo test -p chromatin --test engine_runtime --test lite_session`.
- Runtime starts `chromatin-lite`, completes `Lens.getManifest` handshake (`manifestVersion 1`, engine `lite`, protocol `cdp-subset 0.1`, `devtools-protocol-1.3`), shuts down cleanly with `forced: false`; stdin-EOF watchdog covers runtime crash teardown (`engine_runtime.rs`).
- Target-lifecycle conformance vectors (`conformance/cdp-target-lifecycle.json`) pass against lite and Chromium; baseline stored at `benchmarks/cdp-target-lifecycle-baseline.json` (lite 27 ms, Chromium 383 ms).
- HTTP tests cover redirects (relative+absolute chain), cookie round-trip and per-target persistence, gzip/brotli decode, timeout, proxy forwarding, proxy SSRF policy, wire/decompressed caps, SSRF private/metadata IPv4/IPv6/NAT64/IPv4-mapped, and resolver DNS-rebinding rejection.
- Lite ephemeral `session.create --ephemeral --engine lite` → `session.start` → `page.open/text/inspect/get/eval/find/reload --session` routes through lite; Chromium-only commands return `unsupported_capability` (exit 3).

## S032 — isolation boundary

Reproduce: `cargo test -p chromatin-lite --test isolation` and `cargo test -p chromatin --test engine_runtime`.
- Per-page worker processes: crash-contained (kill worker; sibling survives; dead target reports `worker_crashed`/`resource_limit_exceeded`), timeout kills only hung worker, heap cap aborts oversized parse with `resource_limit_exceeded` and sibling survives, per-worker RSS cap kills over-budget worker, aggregate RSS ceiling kills heavy worker and releases slot, admission rejects overload/queue full/deadline timeout, per-tenant fairness rotates slots, max workers frees on close.
- Platform primitives: macOS Seatbelt profile + rlimits; Linux seccomp-BPF + RLIMIT_CPU/CORE (V8 Oilpan cage needs large virtual reservation; memory bounded by allocator/V8 heap/RSS monitor); Windows Job Object memory/time/active-process + extension-point-disable mitigation (CI `windows-latest` green); failure to apply sandbox exits worker (fail closed).

## Chromium command surface (S006, S007, S012–S017, S033)

Reproduce: `cargo test --workspace` (browser tests require Chromium).
- Sessions/daemon: singleton endpoint, private perms, token/UID checks, idle save/restore, crash cleanup, Windows named pipe ACL; `daemon.rs`, `browser_daemon.rs`, `core.rs`.
- Handoff (S007): lock stays held across swaps; `--detach`, blocking stderr progress, timeout, cancel, journal recovery after daemon crash; cookies/localStorage survive resume (`handoff.rs`, `handoff_lifecycle.rs`).
- Read/snapshot (S012): deterministic semantic snapshot with stable refs, stale-ref guidance, semantic locators (role/text/label/CSS/XPath) with unique refs, `page.is` states (`page_commands.rs`, `locators_is.rs`).
- Interaction (S013): click/dblclick/fill/type/focus/press/keyboard chords/hover/select/check/uncheck/scroll/drag/mouse/upload; actionable `element_hidden`/`element_disabled`/`element_covered`/`element_offscreen` errors (`interaction*.rs`, `interaction_actions.rs`).
- Capture/media (S014): screenshot/PDF with sensitive-content blackout overlays (screenshot diff verifies redacted secret pixels unchanged), animated GIF recording (`record_video.rs` + LZW round-trip unit test), visual diff, download fixture (`capture_state.rs`, `network_capture_features.rs`).
- Network/storage (S015): fetch interception block/mock, response/request capture with extra headers, clipboard write/read, pushState, cookies/storage persistence (`network_capture_features.rs`, `capture_state.rs`).
- Tabs/frames/dialogs/waits (S016): multi-tab, iframe frame-text/frame-eval isolated worlds, dialog accept/dismiss/prompt policy with event capture, selector/text/network waits with timeout (`tabs_console.rs`, `frames_debug_tools.rs`, `wait_network_diff.rs`).
- Debug/perf (S017): console/errors redaction, trace JSON, CPU profile JSON, vitals, a11y report, overlay highlight, React fiber tree, redaction of all outputs (`frames_debug_tools.rs`).
- Challenge (S033): Turnstile/reCAPTCHA/hCaptcha/Arkose/Cloudflare interstitial/generic detection with normalized origin (no query secrets), auto-pass path, bounded agent attempt cap, timeout/handoff fallback, persisted redacted events (`challenge.rs`).

## Integrations and UI (S024–S027, S035)

- MCP stdio: initialize/ping/tools/list/tools/call + `chromatin://skills/chromatin` resource; snapshot→act→verify loop (`mcp_server.rs`, `mcp_http.rs`).
- MCP HTTP: loopback default; refuses non-loopback bind; missing/wrong bearer 401/403; agent token authorized only for owned profiles; hostile Host/Origin 403; oversized body 413; request read timeouts; same command implementation as CLI (`mcp_http.rs`).
- Skills bundle: `skills/chromatin/SKILL.md`, `chromatin skills`, MCP resource; version matches CLI (`0.0.0`) (`mcp_http.rs`).
- WebMCP: page `navigator.modelContext.provideContext` tools discovered via `webmcp.tools`/`chromatin_webmcp_list` and called via `webmcp.call`/`chromatin_webmcp_call`; results redacted (`plugins_webmcp.rs`).
- Plugins: opt-in load logged; undeclared permission denied; unknown command denied; failing/timing-out plugin contained with clean errors and runtime survives (`plugins_webmcp.rs`).
- Flows/batch: record/replay reproduces result; fail-fast vs continue tested; batch per-item isolation (no shared cookies), per-item failure reporting, fail-fast stops, URLs redacted (`flows_batch.rs`).
- Dashboard: loopback-only, Host/Origin checks, CSRF header; lists profiles/sessions mode/engine/state; live frame endpoint reflects navigation; handoff visible and complete action resumes headless (`dashboard.rs`).
- External/cloud adapters: external CDP smoke against lite, cloud adapter with vault credential and full trust command allowlist (createTarget/navigate), inline credential rejected, plaintext non-loopback rejected, private/metadata/unlisted rejected, read-only scope violation rejected, missing credential rejected, TLS-to-plaintext fails cleanly, credentials absent from config/list (`adapters.rs`).


## S021–S023 — lite JS, layout/interaction, rendering

Reproduce: `cargo test -p chromatin-lite --test js` and `cargo test -p chromatin --test lite_engine_features` (also covered by the workspace suite in CI).

- **S021 (V8 JS + SPA)**: `v8` (rusty_v8) behind an engine-owned runtime in each page worker. Canonical DOM is a Rust arena; V8 wrappers hold `(epoch, nodeId)` handles and mutate it through the native bridge. Tests cover DOM mutation from JS, `document.open/write/close` document replacement invalidating old handles (`stale_document`), document navigation dropping old JS context/globals, teardown (`ownership_lifetime_*`), corpus `js-xhr.html` + `spa.html` + `interaction.html` rendering expected tokens, `<script type="module">` static import graphs (`es_module_import_graph_executes_relative_imports_and_singletons`: nested relative imports, re-exports, duplicate-import singleton, live bindings, inline module), XHR, timers, same-origin/cross-origin CORS + preflight + credentials + cookie behavior (`cors_cookie_origin_and_xhr_contract_on_fixtures`), runaway script timeout (`js_timeout`) killing only that worker with sibling alive, Web API breadth (`web_api_url_events_raf_and_history_work_in_lite`: URL/URLSearchParams, Event/CustomEvent dispatch and cancelation, requestAnimationFrame, performance.now, same-origin history.pushState with cross-origin rejection), DOM geometry/matching (`dom_geometry_matching_and_element_from_point_work`: getBoundingClientRect, offset/client/scroll sizes, elementFromPoint, matches/closest, element children/siblings, inner viewport metrics), FormData + multipart/urlencoded request bodies (`formdata_and_request_body_serialization_work`; iterators fixed with regression assertions), MutationObserver (`mutation_observer_reports_child_attributes_and_subtree`: childList, subtree, attributes with oldValue, takeRecords, async callback), and V8 heap/OOM breach contained to the worker. Module loader adversarial coverage (`module_loader_rejects_file_cross_origin_and_dynamic_imports`) proves `file://` specifiers and dynamic import cannot read host files, and cross-origin imports are rejected before any fetch (hit counter stays false). Build constraints: classic scripts and same-origin static ES module import graphs; cross-origin/dynamic import and top-level await unsupported; Web API contract documented in `docs/cdp-protocol.md`.
- **S022 (layout + interaction)**: CSS parser/cascade + block/inline layout with visibility/hit-testing; stylesheet `display:none` elements are absent from the snapshot tree; `LP.click`/`LP.fill`/`LP.type` succeed on interaction fixtures through V8 events; unsupported CSS (`display:grid` / `inline-flex`, etc.) returns `unsupported_capability` (exit 3) with no automatic migration, and a new Chromium task handles the same page (`lite_engine_features`). `css_layout.rs` covers mixed combinators, 1-4 value box shorthands, UA block defaults, hidden media/table skipping, visible table/media explicit failures, `text-align` line offsets, percent/max widths, content-box/border-box sizing, auto-margin centering, em/rem/percent lengths, visibility overrides, ancestor hiding, `!important`/comment cascade, relative/absolute/fixed positioning, flexbox row/column layout (order, grow/shrink, gaps, row and column wrapping, alignment, justify), and basic grid layout (repeat/fr/percent/px/auto columns and rows, gaps, row-major auto placement with line/span spans, stretch/alignment), template areas with named grid-area placement, auto-flow row/column/dense and implicit auto rows/columns, minmax()/fit-content() tracks, img/picture/svg placeholder boxes (not decoded), inline-flex/inline-grid intrinsic-width containers, and basic HTML table rows/cells/colspan layout; column-reverse wrap, min-content/max-content track keywords, and table rowspan/border-collapse fidelity explicit unsupported.
- **S023 (rendering spike + screenshots/PDF)**: ADR `docs/adr/0002-rendering.md` records architecture, supported CSS corpus (`corpus/render-basic.html`, `corpus/render-unsupported.html`), raster/text/PDF choices, estimates, and unsupported behavior. `Page.captureScreenshot`/`Page.printToPDF` produce PNG/PDF for the supported corpus (pixel checks for red/blue boxes, Helvetica text in PDF, valid trailers, bold font selection and faux-bold PNG glyphs) and redact sensitive DOM/text (`sensitive nodes` blacked out, secrets absent from PDF stream). Unsupported CSS rendering returns `unsupported_capability`. Visual parity tracking lives in `benchmarks/visual-parity.json`.

## S031 — engine depth: WebGL, media, visual parity, hardening

Reproduce:
```bash
cargo test -p chromatin --test media_webgl -- --test-threads=1
cargo test -p chromatin-lite --test js -- --test-threads=1
CHROMATIN_VISUAL_PARITY_OUT=$PWD/benchmarks/visual-parity.json \
  cargo test -p chromatin --test visual_parity -- --ignored --test-threads=1
```

- **WebGL/media fixtures pass on Chromium**: `media_webgl.rs` serves a canvas WebGL context (clears to green, reads back pixel `0,255,0,255`, checks `getError()==0`) and a real 64×64 WebM video clip (`corpus/media.webm`) that reaches `loadeddata` at 64×64 and advances playback (`PLAYED_YES`). Production Chromium launch args include `--disable-gpu --enable-unsafe-swiftshader`, so headless WebGL works via SwiftShader without extra caller flags.
- **Lite boundary is explicit**: `chromatin-lite manifest` reports `js.constraints.webgl=unsupported`, `media=unsupported`, and `layout.constraints.unsupportedElements` contains `canvas`, `video`, `audio`; layout/render/click paths return `unsupported_capability` (exit 3), and callers start Chromium as a new task (`lite_engine_features.rs`, `media_webgl.rs`).
- **Visual parity report tracked per corpus page**: `benchmarks/visual-parity.json` (schemaVersion 2) compares lite PNG screenshots to Chromium headless at 800×600 (deviceScaleFactor 1) with per-page pixel diff ratio and mean absolute channel difference: static 1.65% (3.73), static-form 0.56% (1.08), auth 2.10% (4.91), interaction 4.46% (11.10), js-xhr 5.61% (14.19), spa 5.38% (13.62), render-basic 0.51% (0.95); render-unsupported is Chromium-only. Differences are dominated by the built-in bitmap font versus Chromium antialiased system fonts; the generator is the ignored `visual_parity.rs` test.
- **Hardening/adversarial**: module loader rejects `file://`, cross-origin (fetch counter stays false), dynamic import and top-level await; worker runaway/OOM/heap/RSS/crash/timeout/admission remain confined (`js.rs`, `isolation.rs`); SSRF private/metadata/redirect/DNS-rebind tests remain green (`http.rs`).

## Real-page lite audit (2027-01-02)

Reproduce: `CHROMATIN_AUDIT_OUT=benchmarks/lite-page-audit.json cargo test -p chromatin --test lite_page_audit -- --ignored --test-threads=1` (optional `CHROMATIN_AUDIT_URLS` overrides the default 5-URL sample).

- Latest refresh after image/SVG placeholder and table layout support: sample = example.com, IANA example-domains, MDN Web Docs home, Hacker News, python.org. Chromium opened 5/5; lite opened 5/5; titles matched 5/5.
- Lite layout: **5 ok, 0 unsupported, 0 errors** (previous blockers `<img>`, `<table>`, and `<svg>` are resolved through placeholder boxes and basic table layout).
- Text parity (word-set Jaccard vs Chromium innerText over all 5): IANA 1.0, MDN 0.7653, python.org 0.6074, example.com 0.1818, Hacker News 0.0157 (mean 0.514).
- Text-sample diagnosis (captured `liteTextHead`/`chromiumTextHead` in the report): Hacker News parity is low because Chromium itself received the rate-limit page (`Sorry, we're not able to serve your requests this quickly`), not a lite extraction failure; example.com’s Chromium `innerText` included additional translation paragraphs absent from the lite extraction; python.org’s lite text still includes the `#nojs` fallback because its main linked stylesheet (~350 KiB) exceeds the 128 KiB lite external stylesheet cap; smaller same-origin linked stylesheets are now loaded and cached.
- Follow-ups from data: raise/stream large external stylesheet handling safely (main python.org CSS exceeds the cap), continue refreshing this audit as CSS/Web APIs expand.

## S028 security matrices

See `docs/threat-model.md` for the matrices, expected deny outcomes, controls, and test mapping. Every named matrix has passing tests, including lite untrusted-JS/module-loader escape attempts (`module_loader_rejects_file_cross_origin_and_dynamic_imports`, `module_loader_enforces_top_level_await_and_graph_limit`), cookie isolation (`cookies_respect_httponly_domain_path_and_credentials_omit`), worker runaway/OOM/isolation (`js.rs`, `isolation.rs`), SSRF (`http.rs`), cross-agent authorization/approvals, external/MCP trust, mailbox origins, ACL/symlink checks, secret redaction, and handoff recovery.

Independent review 2027-01-02: @Hawk and a separate Codex read-only review both returned changes requested for (a) `--no-sandbox` on Chromium launch contradicting the sandbox claim, and (b) lite cookie handling exposing `HttpOnly` cookies via `document.cookie` and accepting non-host-matching `Domain` values. Resolution: removed `--no-sandbox` from Chromium launch args; cookie jar now enforces HttpOnly/domain/path/Secure and `credentials:"omit"`, with dedicated tests; module loader redirect lock, 64-module cap, top-level-await rejection and dynamic-import rejection tests added; lite media/canvas operations assert `unsupported_capability` across layout/screenshot/PDF/click. Re-review verdict: **LGTM** by @Hawk (read-only source inspection), with host-only vs Domain cookie scoping and HttpOnly overwrite protection verified by `cookie_jar_enforces_host_only_domain_and_httponly_overwrite`; no remaining blocking findings in reviewed scope.

## S029 docs/CLI contract

- README, CONTEXT, CLI help (`--help` accepted by every command including `mcp`, `mcp.http`, `dashboard`), skill bundle, protocol doc, ADR, threat model, proof pack.
- Targeting resolution tested: explicit flags > `CHROMATIN_SESSION`/`CHROMATIN_PROFILE` > single active session > `ambiguous_target` candidates / `no_active_session`; exit codes 0/1/2/3/4; JSON stdout carries `details`; progress on stderr.

## Explicit exceptions (S030 completion rule)

| Story | Status | Owner | Rationale | Completion criterion |
|---|---|---|---|---|
| S021 JS execution (V8) — scoped Web API | complete for AC; Web API breadth scoped | @Latch | V8 runtime, DOM ownership/epochs, timers/events, fetch/XHR/CORS/cookies, same-origin static ES module graphs, inline modules, live bindings and singletons are implemented; full browser Web API breadth (canvas/WebGL, media, storage breadth) remains intentionally outside lite and satisfied by Chromium | Add Web APIs as needed; keep DOM ownership/epoch tests, module graph tests, and worker-boundary timeout/OOM tests passing |
| S022 Layout/interaction — CSS subset | complete for AC; CSS subset scoped | @Latch | Supported-CSS subset documented in `docs/adr/0002-rendering.md` (UA block defaults, 1-4 value box shorthands, content/border-box, percent/max widths, auto margins, em/rem/percent lengths, text-align, font-weight/bold, !important cascade, visibility overrides, relative/absolute/fixed positioning, flexbox row/column with order/grow/shrink/gap/row and column wrap/alignment/justify, basic grid with template columns/rows, auto placement with line/span spans, gaps/alignment, inline-flex/inline-grid); column-reverse wrap/min-content-max-content grid keywords/sticky/transform/float fail as `unsupported_capability`; table rowspan/border-collapse fidelity remain limited; hidden media/tables are skipped | Extend layout model (grid track keywords, table rowspan/border-collapse) and CSS corpus; keep unsupported-capability routing behavior |
| S023 Rendering — fidelity subset | complete for AC; typography scoped | @Latch | Built-in bitmap font for PNG and Type1 Helvetica/Helvetica-Bold for PDF; no shaping/bidi/web fonts; supported corpus only; per-page pixel parity report committed | Add parley/tiny-skia shaping/raster path when fidelity requirements expand; track per-page visual parity |
| S031 Engine depth (WebGL/media/fidelity/hardening) | complete | @Latch | Chromium is the eligible engine for WebGL/media; fixtures pass on Chromium (`media_webgl.rs`), lite fails explicitly with `unsupported_capability`; `benchmarks/visual-parity.json` records per-page pixel diff vs Chromium; worker hardening and module-loader adversarial tests pass | Met 2027-01-02: WebGL/media fixtures pass on supported platform matrix; pixel visual parity report per supported corpus page; adversarial suite extended to module graph/native surfaces |
| S028 threat model review | complete | @Hawk/@Latch | Independent reviews completed 2027-01-02 (@Hawk session and Codex read-only); blocking findings (`--no-sandbox`, cookie HttpOnly/domain/path, TLA/64-cap test gaps) resolved and covered by tests | Reviewed threat model linked from spec; adversarial results attached; no open blocking findings |
| S030 proof pack completion | complete | @Hawk/@Latch | Current-scope proof pack captures every feature-level AC with reproducible commands/results; gate report signed with recommendation | All feature-level AC proofs captured; gate report signed |
| Legacy JS oracle retirement | complete | @Latch | M0 JavaScript reference modules/tests and npm tooling removed; CI runs Rust-only | Superseded by Rust workspace tests and committed Rust baselines |
| Recording format (`page.record`, Chromium only) | GIF (playable) | @Latch | Lite does not implement `page.record` (returns `unsupported_capability`, exit 3); Chromium records CDP screencast frames and the core pure-Rust encoder writes animated GIF, avoiding external codec dependencies | If WebM/MP4 output is required, add an in-process codec and playable-file fixture |


Gate summary: `docs/gate-report.md`.
