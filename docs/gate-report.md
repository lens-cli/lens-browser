# Chromatin Gate Report

Generated: 2027-01-02. Branch `latch/m0` → `dev`.

## Written recommendation

**PASS for F013 current scope.** Every surface-table operation passes on at least one advertised engine: Chromium covers the full browser surface (including WebGL and media fixtures, with SwiftShader software WebGL enabled), while the lite engine covers its documented anonymous read/interaction/rendering subset and returns explicit `unsupported_capability` outside it (callers start Chromium as a new task; no automatic migration). S028–S030 are closed with recorded adversarial evidence and independent review. Remaining scoped exceptions (lite CSS subset beyond the supported corpus, bitmap/Helvetica typography, Chromium-only `page.record` animated-GIF output) have named owners, rationale, linked stories, and completion criteria in `docs/proof-pack.md`.

## Gate G1 — Lite corpus vs Chromium baseline

- Status: **PASS** (evidence: `benchmarks/lite-baseline.json`, `crates/chromatin-lite/tests/corpus.rs`, `conformance.rs`).
- Static corpus extraction parity with Chromium: 2/2 static pages exact (text, links, forms).
- Concurrency N=4: lite wall p50 ≈ 19.97 ms vs Chromium 590.08 ms (0.034×; threshold ≤1.5×); lite per-page RSS p50 ≈ 8.62 MB vs Chromium 717.28 MB (1.2%; threshold ≤25%); pool RSS ≈ 40.27 MB.
- Target lifecycle conformance vectors pass against lite and Chromium; baseline stored (`benchmarks/cdp-target-lifecycle-baseline.json`).
- Final closeout commit `49f7f52`: CI run `53251066717` green on ubuntu-latest, macos-latest, and windows-latest (rename, module graph, WebGL/media fixtures, visual parity, cookie isolation, Chromium sandbox deletion, and docs closeout included).

## Milestone status

| Milestone | Status | Notes |
|---|---|---|
| M0 | complete | contract/router/store/harness/baseline; M0 JS oracle retired |
| M1 | complete | S018–S020, S032 isolation boundary; G1 pass |
| M2 | complete | S004–S017, S033, S034, S036; S007 handoff lifecycle; security policies; Chromium sandbox enabled (`--no-sandbox` removed) |
| M3 | complete | S021 V8 JS/SPA + same-origin static ES module graphs (relative imports/exports, live bindings, singletons, 64-module cap, cross-origin redirect lock), S021 Web API additions (URL/URLSearchParams, Event/CustomEvent, requestAnimationFrame, performance.now, same-origin history.pushState, DOM geometry/matching/elementFromPoint, FormData multipart and URLSearchParams body serialization, MutationObserver); S022 layout/interaction with widened CSS subset (absolute/fixed positioning, flexbox row/column and inline-flex, basic grid and inline-grid with template rows/item line/span/area placement, auto-flow dense and automatic tracks, minmax()/fit-content() tracks, image/SVG placeholder layout/rendering, basic table rows/cells/colspan layout, cached capped same-origin external stylesheets, column flex wrapping, CSS pseudo-class parsing fix; lite Web API additions), S023 rendering (ADR 0001/0002, PNG/PDF redaction, per-page visual parity report) |
| M4 | complete | S024 MCP + HTTP/skills (Chromatin tool names and `chromatin://skills/chromatin` URI), S025 adapters, S026 flows/batch, S027 dashboard, S035 WebMCP/plugins |
| M5 | complete | S028 threat model + adversarial suite independently reviewed and closed; S029 docs complete; S030 proof pack + gate report complete; S031 WebGL/media fixtures, visual parity report, and module-loader/native adversarial coverage complete; technical rename to Chromatin complete |

## Gate M5 / F013 closeout

- **S031**: Chromium WebGL and media fixtures pass (`crates/chromatin/tests/media_webgl.rs`: WebGL green pixel readback with `getError()==0`, WebM `loadeddata` 64×64 and playback progress; SwiftShader enabled in production launch args). Lite declares `webgl/media: unsupported` and returns `unsupported_capability` for layout/screenshot/PDF/click on canvas/media. `benchmarks/visual-parity.json` (schemaVersion 2) records per-corpus-page screenshot pixel diffs against Chromium at 800×600: static 1.65%, static-form 0.56%, auth 2.10%, interaction 4.46%, js-xhr 5.61%, spa 5.38%, render-basic 0.51%; render-unsupported is Chromium-only. Adversarial extensions cover module-loader `file://`/dynamic-import/cross-origin/redirect/cap/TLA rejection plus worker runaway/OOM/RSS/timeout/admission isolation.
- **S028**: `docs/threat-model.md` matrices and test mapping cover all named adversarial categories (cross-agent, approvals/prompt injection, external/MCP trust, mailbox redirects/lookalikes, Windows ACL/symlink, secret redaction, lite isolation/admission, SSRF, module loader, cookies, handoff). Independent reviews on 2027-01-02 by @Hawk and a separate Codex read-only review initially returned changes requested; findings were fixed and re-reviewed: (1) removed Chromium `--no-sandbox` so the browser sandbox claim is true; (2) cookie jar enforces HttpOnly (sent on HTTP, hidden from `document.cookie`, cannot be overwritten by scripts), host-only vs Domain scoping, path boundaries, Secure, and `credentials: "omit"`; (3) direct tests added for TLA rejection, 64-module graph cap, dynamic-import rejection, cross-origin module redirect blocking, cookie isolation, and lite canvas/media unsupported outcomes. Final re-review: **LGTM** by read-only source inspection with no remaining blocking findings in reviewed scope.
- **S030**: proof pack records reproducible commands and captured results for feature-level ACs; security matrices captured above; gate recommendation recorded; exceptions carry owner/rationale/linked story/completion criterion; technical rename (crates `chromatin-core`/`chromatin`/`chromatin-lite`, binaries `chromatin`/`chromatin-lite`, `CHROMATIN_*` env vars, default `~/.chromatin`, MCP `chromatin_*` tools, dashboard CSRF header) complete.

## Security matrices summary

All implemented boundaries have passing tests mapped in `docs/threat-model.md` and `docs/proof-pack.md`: cross-agent authorization, host approvals, external engine/MCP trust, mailbox origins/redirects, profile archive/symlink/ACL, redaction leak fixtures, lite worker isolation (crash/OOM/timeout/RSS/admission), SSRF connection boundary, lite cookie isolation, module-loader escape/redirect rejection, and JS runaway/heap confinement.

## Exceptions

See `docs/proof-pack.md` "Explicit exceptions" table. Remaining scoped exceptions with owners and completion criteria: lite CSS subset beyond the supported corpus (column-reverse wrap, min-content/max-content grid track keywords, table rowspan/border-collapse fidelity, sticky/transform/float route to Chromium), lite typography fidelity (bitmap/Helvetica; add shaping/raster when fidelity requirements expand), and Chromium-only `page.record` animated-GIF output (lite does not implement recording). S028 independent review, S030 final proof pack, S031 engine-depth evidence, module import graphs, and the Chromatin technical rename are closed.

## Sign-off

- Implementation and proof pack: @Latch, 2027-01-02.
- Independent security review: @Hawk (re-review: LGTM) and Codex read-only review, 2027-01-02.
- Closure directive: Isaac requested closing all open items, 2027-01-02.
