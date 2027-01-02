# Chromatin Gate Report

Generated: 2027-01-01. Branch `latch/m0` → `dev`.

## Gate G1 — Lite corpus vs Chromium baseline

- Status: **PASS** (evidence: `benchmarks/lite-baseline.json`, `crates/chromatin-lite/tests/corpus.rs`, `conformance.rs`).
- Static corpus extraction parity with Chromium: 2/2 static pages exact (text, links, forms).
- Concurrency N=4: lite wall p50 ≈ 19.97 ms vs Chromium 590.08 ms (0.034×; threshold ≤1.5×); lite per-page RSS p50 ≈ 8.62 MB vs Chromium 717.28 MB (1.2%; threshold ≤25%); pool RSS ≈ 40.27 MB.
- Target lifecycle conformance vectors pass against lite and Chromium; baseline stored (`benchmarks/cdp-target-lifecycle-baseline.json`).

## Milestone status

| Milestone | Status | Notes |
|---|---|---|
| M0 | complete | contract/router/store/harness/baseline; M0 JS oracle retired |
| M1 | complete | S018–S020, S032 isolation boundary; G1 pass |
| M2 | complete for Chromium surface | S004–S017, S033, S034, S036; S007 handoff lifecycle; security policies |
| M3 | complete core | S021 V8 JS/SPA, S022 layout/interaction, S023 rendering implemented within scoped contracts (ADRs 0001/0002); CSS layout fidelity expanded (UA defaults, box shorthands, content/border-box, percent/max widths, auto margins, em/rem/percent lengths, !important cascade, visibility override, relative offsets, bold PNG/PDF); CI runs 53186865325 and 53189990486 green on ubuntu/macOS/windows; full Web API/CSS fidelity remains follow-on |
| M4 | complete core | S024 MCP + HTTP/skills, S025 adapters, S026 flows/batch, S027 dashboard, S035 WebMCP/plugins |
| M5 | partial | S028 threat model + matrices documented/review pending; S029 docs complete; S030 proof pack + gate report complete for current scope; S031 lite WebGL/media not implemented (Chromium eligible) |

## Security matrices

All implemented boundaries have passing tests mapped in `docs/threat-model.md` and `docs/proof-pack.md`: cross-agent authorization, host approvals, external engine/MCP trust, mailbox origins/redirects, profile archive/symlink/ACL, redaction leak fixtures, lite worker isolation (crash/OOM/timeout/RSS/admission), SSRF connection boundary, handoff lock/recovery, and lite JS runaway/heap confinement.

## Exceptions

See `docs/proof-pack.md` "Explicit exceptions" table. The remaining exceptions with owners and completion criteria are: S031 lite WebGL/media/visual parity depth, scoped S021/S022/S023 fidelity extensions (module import graphs, full Web API, advanced CSS/typography), S028 independent review, S030 final sign-off, and internal technical rename (crate/binary/`CHROMATIN_*` env names; user-facing product is Chromatin).
