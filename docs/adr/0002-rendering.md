# ADR 0002: Lite engine layout and rendering architecture

- Status: Accepted
- Date: 2027-01-01

## Context

S022 needs computed visibility, hit-test rects, and ref-based click/type without Chromium. S023 requires a layout/rendering architecture and feasibility spike plus a supported-CSS corpus before promising visual rendering. The renderer must run inside the S032 per-page worker process, stay pure Rust (no external browser process or native font stack requirement), and fail explicitly with `unsupported_capability` outside its supported subset.

## Decision

1. **Canonical DOM**: Rust owns a node arena (`dom_arena.rs`) parsed via html5ever. V8 (S021) wraps node ids plus a document epoch and mutates the arena through native bridge calls; document replacement bumps the epoch so stale wrappers fail safely.
2. **CSS subset** (`css.rs`): stylesheet `<style>` rules plus inline `style` declarations, descendant/child/adjacent/general sibling combinators (including mixed combinations such as `div span > em`), IDs/classes/attributes/pseudo-classes (`:first-child`, `:last-child`), CSS comment stripping, and cascade by specificity/order with `!important` (stylesheet and inline importance ranking). Lengths accept px, em, and rem (em relative to the element's computed font size, rem to the root element font size); percentage widths/max-widths are relative to the containing block. Supported properties: `display` (block, inline, inline-block, none), `visibility` (descendants may override `hidden` with `visible`; `display:none` hides the subtree), `position: static`/`relative` (relative treated as static), `width` in px/em/rem or percent, `height` in px/em/rem, `max-width` in px/em/rem or percent, `box-sizing: content-box` (default) / `border-box`, `margin`/`padding` shorthands (1-4 values) and longhands, `margin: auto` horizontal centering for explicit-width blocks, `border`/`border-width`/`border-color`, `color`, `background`/`background-color`, `font-size` in px/em/rem/percent or size keywords, `font-weight` (numeric 600+ or `bold` selects bold rendering), `text-align` (`left`/`center`/`right`/`end`). User-agent defaults approximate Chromium for `body` (8 px margin), `p` (1em block margins), `h1`-`h6` (sizes, bold, block margins), `ul`/`ol` (block margins and 40 px left padding), and bold tags.
3. **Layout** (`layout.rs`): single-pass block/inline flow layout at a fixed 800 px viewport; block children stack vertically, inline/text flow and wrap horizontally, inline-block controls get UA default sizes, boxes record node id + rect + computed style. Text metrics share the renderer's bitmap glyph advance so layout wrapping and rendered glyphs agree. Text lines honor `text-align` when they start at the block's content edge. Hit testing selects the topmost visible box containing a point, and click/type validate connectivity, visibility, disabled state, coverage, viewport bounds, and editability with structured error codes.
4. **Unsupported CSS contract**: `display: flex|inline-flex|grid|inline-grid|table|table-cell`, `position: absolute|fixed|sticky`, `transform`, `float`, `animation`, and `transition` mark the element unsupported. HTML tables (`table`/`tr`/`td`/`th`/`thead`/`tbody`/`tfoot`/`caption`) also fail layout explicitly, as do rendered media/embed elements (`canvas`, `video`, `audio`, `iframe`, `img`, `picture`, `svg`, `object`, `embed`); elements hidden by `display:none` or an ancestor are skipped. Extraction/reading still succeeds; layout-dependent commands (click/type/fill/hit-test/screenshot/PDF) return `unsupported_capability` (exit 3), and the caller starts a new task on an eligible engine such as Chromium (no automatic migration).
5. **Rendering** (`render.rs`): pure-Rust RGBA rasterizer (`png` crate for PNG encoding) drawing backgrounds, borders, and text; PDF 1.4 writer using vector rectangles and the standard Type1 Helvetica/Helvetica-Bold fonts for text. No external Shaping/Raster crate is introduced for this spike: PNG uses a built-in 5×7 bitmap glyph atlas scaled by font size (ASCII; lowercase folds in the bitmap font), while PDF text uses Helvetica so text remains selectable/searchable. Estimated future fidelity upgrade: `parley` (text shaping) + `tiny-skia` (vector raster) behind the same layout box interface.
6. **Redaction**: renderers collect sensitive nodes (`input[type=password]`, `[data-sensitive]`, `[data-private]`, token/secret/password patterns in text) and paint black boxes over them in PNG and PDF; sensitive text is not emitted into PDF content streams.
7. **Media/WebGL**: not implemented in the lite renderer; manifest constraints declare `webgl: unsupported`, `media: unsupported`. Chromium remains the eligible engine for those capabilities.

## Supported CSS corpus

- `corpus/render-basic.html` — body margin 0, block boxes with explicit width/height/background, colored text, heading and paragraph flow.
- `crates/lens-lite/tests/css_layout.rs` — mixed combinator matching, 1-4 value box shorthands, UA defaults, hidden media/table skipping, visible table/media explicit failures, text-align offsets, bold PNG/PDF font selection, percent/max-width, border-box/content-box sizing, auto-margin centering, em/rem/percent units, visibility overrides, ancestor hiding, and `!important`/comment cascade.
- `corpus/render-unsupported.html` — `display: flex` fixture that must report `unsupported_capability` for layout/render and still extract text.
- Interaction/visibility fixtures in `crates/lens-lite/tests/js.rs` (stylesheet `.hide { display:none }`, inputs, buttons, inline event handlers, redaction elements).

## Estimates and feasibility

- Current implementation: ~1,100 lines across `css.rs`, `layout.rs`, `render.rs`, `dom_arena.rs`; no new native dependencies beyond the existing `png` crate.
- Formatting/typography is intentionally limited (no shaping, bidi, web fonts, or subpixel metrics); the supported corpus is small and deterministic, adequate for box/text fixtures and agent screenshots, not for pixel-accurate web rendering.
- Visual parity with Chromium is tracked per corpus page in `benchmarks/visual-parity.json`; extraction parity is exact on the static corpus.
- Explicit unsupported behavior is tested (`display:flex` click/layout/screenshot all return `unsupported_capability`).
