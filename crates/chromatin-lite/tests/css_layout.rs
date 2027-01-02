use chromatin_lite::css::{matches_selector, StyleSheet};
use chromatin_lite::dom_arena::DomDocument;
use chromatin_lite::layout::{compute_layout, compute_styles};
use chromatin_lite::render::render_pdf;

#[test]
fn mixed_descendant_and_child_combinators_match_correctly() {
    let html = r#"<!doctype html><html><head><style>
        div span > em { color: #ff0000; }
    </style></head><body>
        <div><section><span><em id="match">MATCH</em></span></section></div>
        <div><em id="other">OTHER</em></div>
    </body></html>"#;
    let doc = DomDocument::parse(html, 1);
    let body = doc.body().unwrap();
    let style = StyleSheet::parse(&doc);
    let match_id = doc.query_selector(doc.root, "#match").unwrap();
    let other_id = doc.query_selector(doc.root, "#other").unwrap();
    let sheet_rule = style.rules.first().unwrap();
    assert!(matches_selector(&doc, match_id, &sheet_rule.selectors[0]));
    assert!(!matches_selector(&doc, other_id, &sheet_rule.selectors[0]));
    let map = compute_styles(&doc);
    assert_eq!(map[&match_id].color, "#ff0000");
    assert_eq!(map[&other_id].color, "#000000");
    let _ = body;
}

#[test]
fn box_shorthands_and_ua_defaults_apply() {
    let html = r#"<!doctype html><html><body>
        <div id="x" style="margin: 1px 2px 3px 4px; padding: 5px 6px 7px"></div>
        <div id="y" style="margin: 9px 10px"></div>
        <h1 id="h">Heading</h1>
        <p id="p">Paragraph</p>
    </body></html>"#;
    let doc = DomDocument::parse(html, 1);
    let map = compute_styles(&doc);
    let body = doc.body().unwrap();
    assert_eq!(map[&body].margin_top, 8.0);
    assert_eq!(map[&body].margin_left, 8.0);
    let x = doc.query_selector(doc.root, "#x").unwrap();
    assert_eq!((map[&x].margin_top, map[&x].margin_right, map[&x].margin_bottom, map[&x].margin_left), (1.0, 2.0, 3.0, 4.0));
    assert_eq!((map[&x].padding_top, map[&x].padding_right, map[&x].padding_bottom, map[&x].padding_left), (5.0, 6.0, 7.0, 6.0));
    let y = doc.query_selector(doc.root, "#y").unwrap();
    assert_eq!((map[&y].margin_top, map[&y].margin_right, map[&y].margin_bottom, map[&y].margin_left), (9.0, 10.0, 9.0, 10.0));
    let h = doc.query_selector(doc.root, "#h").unwrap();
    assert_eq!(map[&h].font_size, 32.0);
    assert_eq!(map[&h].font_weight, "700");
    assert!((map[&h].margin_top - 21.44).abs() < 0.01);
    let p = doc.query_selector(doc.root, "#p").unwrap();
    assert_eq!(map[&p].margin_top, 16.0);
    assert_eq!(map[&p].margin_bottom, 16.0);
}

#[test]
fn hidden_media_is_skipped_and_visible_media_fails_explicitly() {
    let hidden = r#"<!doctype html><html><body>
        <div style="display: none"><svg></svg><table><tr><td>hidden</td></tr></table><video></video></div>
        <p>VISIBLE_TEXT</p>
    </body></html>"#;
    let doc = DomDocument::parse(hidden, 1);
    let layout = compute_layout(&doc, 800.0).unwrap();
    assert!(layout.items.iter().any(|item| item.text.as_deref() == Some("VISIBLE_TEXT")));

    let video = r#"<!doctype html><html><body><video></video></body></html>"#;
    let err = compute_layout(&DomDocument::parse(video, 1), 800.0).unwrap_err();
    assert_eq!(err.code, "unsupported_capability");
    assert!(err.message.contains("video"), "{}", err.message);
}

#[test]
fn table_rows_cells_and_colspan_layout() {
    let html = r#"<!doctype html><html><head><style>
        body { margin: 0px; }
        #t { width: 300px; }
        td, th { padding: 2px; border: 1px solid #000000; }
        #wide { }
    </style></head><body>
        <table id="t">
            <thead><tr><th id="h1">A</th><th id="h2">B</th></tr></thead>
            <tbody>
                <tr><td id="c1">one</td><td id="c2">two</td></tr>
                <tr id="r3"><td id="wide" colspan="2">spanning cell</td></tr>
            </tbody>
        </table>
    </body></html>"#;
    let doc = DomDocument::parse(html, 1);
    let layout = compute_layout(&doc, 800.0).unwrap();
    let box_of = |selector: &str| {
        let node = doc.query_selector(doc.root, selector).unwrap();
        layout.box_for(node).unwrap_or_else(|| panic!("missing box for {selector}"))
    };
    let table = box_of("#t");
    let h1 = box_of("#h1");
    let h2 = box_of("#h2");
    let c1 = box_of("#c1");
    let c2 = box_of("#c2");
    let wide = box_of("#wide");
    assert!((table.width - 300.0).abs() < 0.01, "table width: {}", table.width);
    assert!((h1.x - table.x).abs() < 0.01 && (h2.x - table.x - 150.0).abs() < 0.01, "header columns: {:?}", (h1.x, h2.x));
    assert!((h1.width - 150.0).abs() < 0.01 && (h2.width - 150.0).abs() < 0.01, "equalized columns: {:?}", (h1.width, h2.width));
    assert!(c1.y > h1.y && c2.y == c1.y, "body row below header: {:?}", (c1.y, h1.y, c2.y));
    assert!((wide.x - table.x).abs() < 0.01 && (wide.width - 300.0).abs() < 0.01, "colspan cell spans both columns: {:?}", (wide.x, wide.width));
    assert!(wide.y >= c1.y + c1.height - 0.01, "colspan row below previous row: {:?}", (wide.y, c1.y, c1.height));
}

#[test]
fn text_align_offsets_lines_and_bold_uses_bold_pdf_font() {
    let html = r#"<!doctype html><html><head><style>
        body { margin: 0px; }
        .left { width: 400px; }
        .center { width: 400px; text-align: center; }
        .right { width: 400px; text-align: right; }
    </style></head><body>
        <div class="left">AB</div>
        <div class="center">AB</div>
        <div class="right">AB</div>
        <p style="font-weight: 700">BOLD_TEXT</p>
    </body></html>"#;
    let doc = DomDocument::parse(html, 1);
    let layout = compute_layout(&doc, 800.0).unwrap();
    let text_x: Vec<f64> = layout
        .items
        .iter()
        .filter(|item| item.text.as_deref() == Some("AB"))
        .map(|item| item.x)
        .collect();
    let advance = 12.0 * 2.0;
    assert_eq!(text_x.len(), 3, "{text_x:?}");
    assert!((text_x[0] - 0.0).abs() < 0.01, "{text_x:?}");
    assert!((text_x[1] - (400.0 - advance) / 2.0).abs() < 0.01, "{text_x:?}");
    assert!((text_x[2] - (400.0 - advance)).abs() < 0.01, "{text_x:?}");
    let (pdf, _) = render_pdf(&doc, 800.0).unwrap();
    let pdf_text = String::from_utf8_lossy(&pdf);
    assert!(pdf_text.contains("Helvetica-Bold"), "PDF missing bold font resource");
    assert!(pdf_text.contains("/F2 16 Tf"), "bold text did not select bold font");
    assert!(pdf_text.contains("BOLD_TEXT"), "bold text missing from PDF");
}

#[test]
fn bold_text_renders_more_glyph_pixels_in_png() {
    fn non_white_pixels(weight: &str) -> usize {
        let html = format!(
            r#"<!doctype html><html><head><style>body {{ margin: 0px; }} div {{ font-size: 8px; color: #000000; font-weight: {weight}; }}</style></head><body><div>I</div></body></html>"#
        );
        let doc = DomDocument::parse(&html, 1);
        let (png, _) = chromatin_lite::render::render_png(&doc, 800.0).unwrap();
        let decoder = png::Decoder::new(std::io::Cursor::new(&png));
        let mut reader = decoder.read_info().unwrap();
        let mut buffer = vec![0u8; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buffer).unwrap();
        let channels = info.color_type.samples();
        let mut count = 0;
        for pixel in buffer[..info.buffer_size()].chunks_exact(channels) {
            if pixel[0] != 255 || pixel[1] != 255 || pixel[2] != 255 {
                count += 1;
            }
        }
        count
    }
    let normal = non_white_pixels("400");
    let bold = non_white_pixels("700");
    assert!(normal > 0, "normal glyph did not render");
    assert!(bold > normal, "bold glyph pixels ({bold}) should exceed normal ({normal})");
}

#[test]
fn box_sizing_percent_max_width_and_auto_margins_apply() {
    let html = r#"<!doctype html><html><head><style>
        body { margin: 0px; }
        #content { width: 100px; padding: 10px; border: 1px solid #000000; }
        #borderbox { width: 100px; height: 50px; padding: 10px; box-sizing: border-box; }
        #pct { width: 50%; }
        #max { max-width: 300px; }
        #center { width: 200px; margin: 0 auto; }
        #sp { display: inline-block; width: 40px; padding: 5px; }
    </style></head><body>
        <div id="content">x</div>
        <div id="borderbox">x</div>
        <div id="pct">x</div>
        <div id="max">x</div>
        <div id="center">x</div>
        <span id="sp">x</span>
    </body></html>"#;
    let doc = DomDocument::parse(html, 1);
    let layout = compute_layout(&doc, 800.0).unwrap();
    let box_of = |selector: &str| {
        let node = doc.query_selector(doc.root, selector).unwrap();
        layout.box_for(node).unwrap_or_else(|| panic!("missing box for {selector}"))
    };
    let content = box_of("#content");
    assert!((content.width - 122.0).abs() < 0.01, "content-box width: {}", content.width);
    let borderbox = box_of("#borderbox");
    assert!((borderbox.width - 100.0).abs() < 0.01, "border-box width: {}", borderbox.width);
    assert!((borderbox.height - 50.0).abs() < 0.01, "border-box height: {}", borderbox.height);
    let pct = box_of("#pct");
    assert!((pct.width - 400.0).abs() < 0.01, "percent width: {}", pct.width);
    let max = box_of("#max");
    assert!((max.width - 300.0).abs() < 0.01, "max-width: {}", max.width);
    let center = box_of("#center");
    assert!((center.x - 300.0).abs() < 0.01, "centered x: {}", center.x);
    let sp = box_of("#sp");
    assert!((sp.width - 50.0).abs() < 0.01, "inline-block width: {}", sp.width);
    let map = compute_styles(&doc);
    let pct_node = doc.query_selector(doc.root, "#pct").unwrap();
    assert_eq!(map[&pct_node].width_percent, Some(50.0));
    let border_node = doc.query_selector(doc.root, "#borderbox").unwrap();
    assert_eq!(map[&border_node].box_sizing, "border-box");
}

#[test]
fn ancestor_display_none_hides_descendants_but_visibility_can_be_overridden() {
    let html = r#"<!doctype html><html><head><style>
        body { margin: 0px; }
        .hidden-parent { visibility: hidden; }
        .hidden-parent .shown { visibility: visible; }
        .invisible-parent { display: none; }
    </style></head><body>
        <div class="hidden-parent"><span id="shown" class="shown">VISIBLE_CHILD</span></div>
        <div class="invisible-parent"><button id="gone">GONE</button></div>
    </body></html>"#;
    let doc = DomDocument::parse(html, 1);
    let layout = compute_layout(&doc, 800.0).unwrap();
    let styles = compute_styles(&doc);
    let shown = doc.query_selector(doc.root, "#shown").unwrap();
    let gone = doc.query_selector(doc.root, "#gone").unwrap();
    assert!(layout.box_for(shown).map(|item| item.visible).unwrap_or(false), "visibility:visible child should render inside visibility:hidden parent");
    assert!(layout.box_for(gone).is_none(), "display:none ancestor should remove descendant boxes");
    let (code, _) = chromatin_lite::layout::check_visibility(&doc, gone, &styles);
    assert_eq!(code, "element_hidden", "ancestor display:none must hide descendant from interaction");
}

#[test]
fn em_rem_and_percent_font_and_box_lengths_resolve() {
    let html = r#"<!doctype html><html><head><style>
        html { font-size: 20px; }
        .em { font-size: 1.5em; margin-top: 1em; width: 10em; padding-left: 0.5rem; }
        .rem { font-size: 2rem; }
        .percent { font-size: 150%; margin-top: 2em; }
    </style></head><body>
        <div class="em" id="em">x</div>
        <div class="rem" id="rem">x</div>
        <div class="percent" id="percent">x</div>
    </body></html>"#;
    let doc = DomDocument::parse(html, 1);
    let map = compute_styles(&doc);
    let em = doc.query_selector(doc.root, "#em").unwrap();
    assert_eq!(map[&em].font_size, 30.0);
    assert_eq!(map[&em].margin_top, 30.0);
    assert_eq!(map[&em].width, Some(300.0));
    assert_eq!(map[&em].padding_left, 10.0);
    let rem = doc.query_selector(doc.root, "#rem").unwrap();
    assert_eq!(map[&rem].font_size, 40.0);
    let percent = doc.query_selector(doc.root, "#percent").unwrap();
    assert_eq!(map[&percent].font_size, 30.0);
    assert_eq!(map[&percent].margin_top, 60.0);
}

#[test]
fn important_declarations_and_comments_cascade_correctly() {
    let html = r#"<!doctype html><html><head><style>
        .x { color: #ff0000 !important; /* inline rule */ }
        .x { color: #0000ff; }
        .c { /* leading comment */ background-color: #112233; }
        .imp { background-color: #445566 !important; }
    </style></head><body>
        <div id="a" class="x" style="color: #00ff00">A</div>
        <div id="b" class="x" style="color: #00ff00 !important">B</div>
        <div id="c" class="c">C</div>
        <div id="d" class="imp" style="background-color: #778899">D</div>
    </body></html>"#;
    let doc = DomDocument::parse(html, 1);
    let map = compute_styles(&doc);
    let a = doc.query_selector(doc.root, "#a").unwrap();
    let b = doc.query_selector(doc.root, "#b").unwrap();
    let c = doc.query_selector(doc.root, "#c").unwrap();
    let d = doc.query_selector(doc.root, "#d").unwrap();
    assert_eq!(map[&a].color, "#ff0000", "stylesheet !important must beat normal inline style");
    assert_eq!(map[&b].color, "#00ff00", "inline !important must beat stylesheet !important");
    assert_eq!(map[&c].background_color, "#112233", "comments inside rule bodies must be ignored");
    assert_eq!(map[&d].background_color, "#445566", "stylesheet !important must beat normal inline background");
}

#[test]
fn relative_position_offsets_visual_boxes_without_moving_flow() {
    let html = r#"<!doctype html><html><head><style>
        body { margin: 0px; }
        .rel { position: relative; top: 10px; left: 25px; width: 100px; height: 20px; }
        .child { width: 20px; height: 10px; }
        .after { width: 100px; height: 30px; }
    </style></head><body>
        <div id="rel" class="rel"><div class="child"></div></div>
        <div id="after" class="after"></div>
    </body></html>"#;
    let doc = DomDocument::parse(html, 1);
    let layout = compute_layout(&doc, 800.0).unwrap();
    let rel = doc.query_selector(doc.root, "#rel").unwrap();
    let child = doc.query_selector(doc.root, ".child").unwrap();
    let after = doc.query_selector(doc.root, "#after").unwrap();
    let rel_box = layout.box_for(rel).unwrap();
    assert!((rel_box.x - 25.0).abs() < 0.01 && (rel_box.y - 10.0).abs() < 0.01, "relative box offset: {:?}", (rel_box.x, rel_box.y));
    let child_box = layout.box_for(child).unwrap();
    assert!((child_box.x - 25.0).abs() < 0.01 && (child_box.y - 10.0).abs() < 0.01, "descendant should move with relative ancestor: {:?}", (child_box.x, child_box.y));
    let after_box = layout.box_for(after).unwrap();
    assert!((after_box.x - 0.0).abs() < 0.01 && (after_box.y - 20.0).abs() < 0.01, "following flow must ignore relative offset: {:?}", (after_box.x, after_box.y));
    let hit = layout.hit_test(30.0, 15.0);
    assert_eq!(hit, Some(child), "hit test should use shifted boxes");
}

#[test]
fn absolute_and_fixed_positioning_anchor_to_containing_blocks() {
    let html = r#"<!doctype html><html><head><style>
        body { margin: 0px; }
        #parent { position: relative; width: 400px; height: 300px; }
        #abs { position: absolute; top: 20px; left: 30px; width: 100px; height: 40px; }
        #stretch { position: absolute; left: 10px; right: 10px; top: 100px; height: 20px; }
        #br { position: absolute; right: 5px; bottom: 5px; width: 50px; height: 30px; }
        #fixed { position: fixed; right: 10px; bottom: 10px; width: 20px; height: 20px; }
        #after { width: 100px; height: 20px; }
    </style></head><body>
        <div id="parent">
            <div id="abs"></div>
            <div id="stretch"></div>
            <div id="br"></div>
            <div id="fixed"></div>
        </div>
        <div id="after"></div>
    </body></html>"#;
    let doc = DomDocument::parse(html, 1);
    let layout = compute_layout(&doc, 800.0).unwrap();
    let box_of = |selector: &str| {
        let node = doc.query_selector(doc.root, selector).unwrap();
        layout.box_for(node).unwrap_or_else(|| panic!("missing box for {selector}"))
    };
    let abs = box_of("#abs");
    assert!((abs.x - 30.0).abs() < 0.01 && (abs.y - 20.0).abs() < 0.01, "absolute top/left: {:?}", (abs.x, abs.y));
    assert!((abs.width - 100.0).abs() < 0.01 && (abs.height - 40.0).abs() < 0.01);
    let stretch = box_of("#stretch");
    assert!((stretch.width - 380.0).abs() < 0.01, "left+right stretch width: {}", stretch.width);
    let br = box_of("#br");
    assert!((br.x - 345.0).abs() < 0.01 && (br.y - 265.0).abs() < 0.01, "absolute right/bottom: {:?}", (br.x, br.y));
    let fixed = box_of("#fixed");
    assert!((fixed.x - 770.0).abs() < 0.01 && (fixed.y - 570.0).abs() < 0.01, "fixed viewport right/bottom: {:?}", (fixed.x, fixed.y));
    let after = box_of("#after");
    assert!((after.y - 300.0).abs() < 0.01, "absolute/fixed children must not affect sibling flow: {:?}", (after.x, after.y));
    let abs_node = doc.query_selector(doc.root, "#abs").unwrap();
    assert_eq!(layout.hit_test(40.0, 25.0), Some(abs_node), "hit test should hit absolute child");
}

#[test]
fn flex_row_order_grow_align_justify_and_wrap() {
    let html = r#"<!doctype html><html><head><style>
        body { margin: 0px; }
        #row { display: flex; width: 400px; height: 100px; gap: 10px; align-items: center; }
        #first { order: 2; width: 50px; height: 20px; flex-grow: 1; }
        #second { order: 1; width: 50px; height: 40px; }
        #third { order: 0; width: 50px; height: 30px; flex-grow: 1; }
        #between { display: flex; width: 300px; height: 100px; gap: 10px; justify-content: space-between; align-items: flex-end; }
        #between > div { width: 50px; }
        #b1 { height: 10px; } #b2 { height: 20px; } #b3 { height: 30px; }
        #wrap { display: flex; width: 200px; gap: 10px; flex-wrap: wrap; }
        #w1 { width: 80px; } #w2 { width: 80px; height: 40px; } #w3 { width: 80px; height: 15px; }
    </style></head><body>
        <div id="row"><div id="first"></div><div id="second"></div><div id="third"></div></div>
        <div id="between"><div id="b1"></div><div id="b2"></div><div id="b3"></div></div>
        <div id="wrap"><div id="w1"></div><div id="w2"></div><div id="w3"></div></div>
    </body></html>"#;
    let doc = DomDocument::parse(html, 1);
    let layout = compute_layout(&doc, 800.0).unwrap();
    let box_of = |selector: &str| {
        let node = doc.query_selector(doc.root, selector).unwrap();
        layout.box_for(node).unwrap_or_else(|| panic!("missing box for {selector}"))
    };
    let third = box_of("#third");
    assert!((third.width - 165.0).abs() < 0.01 && (third.x - 0.0).abs() < 0.01, "third: {:?}", (third.x, third.width));
    let second = box_of("#second");
    assert!((second.width - 50.0).abs() < 0.01 && (second.x - 175.0).abs() < 0.01, "second: {:?}", (second.x, second.width));
    let first = box_of("#first");
    assert!((first.width - 165.0).abs() < 0.01 && (first.x - 235.0).abs() < 0.01, "first: {:?}", (first.x, first.width));
    assert!((third.y - 35.0).abs() < 0.01 && (second.y - 30.0).abs() < 0.01 && (first.y - 40.0).abs() < 0.01, "align center y: {:?}", (third.y, second.y, first.y));

    let between_y = box_of("#row").y + box_of("#row").height;
    let b1 = box_of("#b1");
    let b2 = box_of("#b2");
    let b3 = box_of("#b3");
    assert!((b1.x - 0.0).abs() < 0.01 && (b2.x - 125.0).abs() < 0.01 && (b3.x - 250.0).abs() < 0.01, "space-between x: {:?}", (b1.x, b2.x, b3.x));
    assert_eq!((b1.y - between_y).round(), 90.0);
    assert_eq!((b2.y - between_y).round(), 80.0);
    assert_eq!((b3.y - between_y).round(), 70.0);

    let w1 = box_of("#w1");
    let w2 = box_of("#w2");
    let w3 = box_of("#w3");
    let wrap_y = box_of("#wrap").y;
    assert!((w1.x - 0.0).abs() < 0.01 && (w2.x - 90.0).abs() < 0.01 && (w1.y - wrap_y).abs() < 0.01, "wrap line1: {:?}", (w1.x, w2.x, w1.y));
    assert!((w3.x - 0.0).abs() < 0.01 && (w3.y - (wrap_y + 50.0)).abs() < 0.01, "wrap line2: {:?}", (w3.x, w3.y));
    assert!((w1.height - 40.0).abs() < 0.01 && (w2.height - 40.0).abs() < 0.01, "stretch line1 heights: {:?}", (w1.height, w2.height));
}

#[test]
fn flex_column_justify_align_and_unsupported_variants() {
    let html = r#"<!doctype html><html><head><style>
        body { margin: 0px; }
        #column { display: flex; flex-direction: column; width: 200px; height: 160px; gap: 10px; justify-content: space-between; align-items: center; }
        #c1 { width: 50px; height: 40px; }
        #c2 { width: 100px; height: 40px; }
        #c3 { width: 50px; height: 40px; }
    </style></head><body><div id="column"><div id="c1"></div><div id="c2"></div><div id="c3"></div></div></body></html>"#;
    let doc = DomDocument::parse(html, 1);
    let layout = compute_layout(&doc, 800.0).unwrap();
    let box_of = |selector: &str| {
        let node = doc.query_selector(doc.root, selector).unwrap();
        layout.box_for(node).unwrap()
    };
    let c1 = box_of("#c1");
    let c2 = box_of("#c2");
    let c3 = box_of("#c3");
    assert!((c1.y - 0.0).abs() < 0.01 && (c2.y - 60.0).abs() < 0.01 && (c3.y - 120.0).abs() < 0.01, "column justify y: {:?}", (c1.y, c2.y, c3.y));
    assert!((c1.x - 75.0).abs() < 0.01 && (c2.x - 50.0).abs() < 0.01 && (c3.x - 75.0).abs() < 0.01, "column align center x: {:?}", (c1.x, c2.x, c3.x));

    let unsupported_display = r#"<!doctype html><html><body><div style="display: inline-table; width: 10px; height: 10px"></div></body></html>"#;
    let err = compute_layout(&DomDocument::parse(unsupported_display, 1), 800.0).unwrap_err();
    assert_eq!(err.code, "unsupported_capability");
    assert!(err.message.contains("inline-table"), "{}", err.message);

    let reverse_wrap = r#"<!doctype html><html><body><div style="display: flex; flex-direction: column-reverse; flex-wrap: wrap; height: 50px"><div style="height: 10px">x</div></div></body></html>"#;
    let err = compute_layout(&DomDocument::parse(reverse_wrap, 1), 800.0).unwrap_err();
    assert_eq!(err.code, "unsupported_capability");
    assert!(err.message.contains("column-reverse"), "{}", err.message);
}

#[test]
fn flex_column_wrap_flows_items_into_columns() {
    let html = r#"<!doctype html><html><head><style>
        body { margin: 0px; }
        #wrapcol { display: flex; flex-direction: column; flex-wrap: wrap; width: 220px; height: 100px; gap: 10px; }
        #a { width: 40px; height: 40px; }
        #b { width: 60px; height: 40px; }
        #c { width: 30px; height: 40px; }
    </style></head><body><div id="wrapcol"><div id="a"></div><div id="b"></div><div id="c"></div></div></body></html>"#;
    let doc = DomDocument::parse(html, 1);
    let layout = compute_layout(&doc, 800.0).unwrap();
    let box_of = |selector: &str| {
        let node = doc.query_selector(doc.root, selector).unwrap();
        layout.box_for(node).unwrap()
    };
    let a = box_of("#a");
    let b = box_of("#b");
    let c = box_of("#c");
    assert!((a.x - 0.0).abs() < 0.01 && (a.y - 0.0).abs() < 0.01 && (a.width - 40.0).abs() < 0.01, "column wrap a: {:?}", (a.x, a.y, a.width));
    assert!((b.x - 0.0).abs() < 0.01 && (b.y - 50.0).abs() < 0.01 && (b.width - 60.0).abs() < 0.01, "column wrap b: {:?}", (b.x, b.y, b.width));
    assert!((c.x - 70.0).abs() < 0.01 && (c.y - 0.0).abs() < 0.01 && (c.width - 30.0).abs() < 0.01, "column wrap c: {:?}", (c.x, c.y, c.width));
}

#[test]
fn grid_columns_gap_stretch_placement_and_unsupported_properties() {
    let html = r#"<!doctype html><html><head><style>
        body { margin: 0px; }
        #grid { display: grid; width: 320px; grid-template-columns: repeat(3, 1fr); gap: 10px; }
        #g1 { } #g2 { height: 40px; } #g3 { }
        #g4 { width: 50px; height: 10px; justify-self: center; }
    </style></head><body>
        <div id="grid"><div id="g1"></div><div id="g2"></div><div id="g3"></div><div id="g4"></div></div>
    </body></html>"#;
    let doc = DomDocument::parse(html, 1);
    let layout = compute_layout(&doc, 800.0).unwrap();
    let box_of = |selector: &str| {
        let node = doc.query_selector(doc.root, selector).unwrap();
        layout.box_for(node).unwrap_or_else(|| panic!("missing box for {selector}"))
    };
    let g1 = box_of("#g1");
    let g2 = box_of("#g2");
    let g3 = box_of("#g3");
    let g4 = box_of("#g4");
    assert!((g1.x - 0.0).abs() < 0.01 && (g2.x - 110.0).abs() < 0.01 && (g3.x - 220.0).abs() < 0.01, "grid columns x: {:?}", (g1.x, g2.x, g3.x));
    assert!((g1.width - 100.0).abs() < 0.01 && (g2.width - 100.0).abs() < 0.01 && (g3.width - 100.0).abs() < 0.01, "1fr columns widths: {:?}", (g1.width, g2.width, g3.width));
    assert!((g1.height - 40.0).abs() < 0.01 && (g2.height - 40.0).abs() < 0.01 && (g3.height - 40.0).abs() < 0.01, "grid row stretch heights: {:?}", (g1.height, g2.height, g3.height));
    assert!((g4.y - 50.0).abs() < 0.01, "second row y: {}", g4.y);
    assert!((g4.x - 25.0).abs() < 0.01 && (g4.width - 50.0).abs() < 0.01 && (g4.height - 10.0).abs() < 0.01, "justify-self center: {:?}", (g4.x, g4.width, g4.height));

    let auto_rows = r#"<!doctype html><html><body><div style="display: grid; grid-auto-rows: min-content"><div>x</div></div></body></html>"#;
    let err = compute_layout(&DomDocument::parse(auto_rows, 1), 800.0).unwrap_err();
    assert_eq!(err.code, "unsupported_capability");
    assert!(err.message.contains("grid-auto-rows"), "{}", err.message);

    let auto_columns = r#"<!doctype html><html><body><div style="display: grid; grid-auto-columns: max-content"><div>x</div></div></body></html>"#;
    let err = compute_layout(&DomDocument::parse(auto_columns, 1), 800.0).unwrap_err();
    assert_eq!(err.code, "unsupported_capability");
    assert!(err.message.contains("grid-auto-columns"), "{}", err.message);
}

#[test]
fn grid_auto_flow_dense_and_auto_implicit_tracks() {
    let html = r#"<!doctype html><html><head><style>
        body { margin: 0px; }
        #rows { display: grid; width: 200px; grid-template-columns: 100px 100px; grid-auto-rows: 30px; }
        #cols { display: grid; width: 260px; grid-template-columns: 80px; grid-template-rows: 40px 40px; grid-auto-columns: 80px; grid-auto-flow: column; gap: 10px; }
        #dense { display: grid; width: 150px; grid-template-columns: 50px 50px 50px; grid-auto-flow: row dense; }
        #d1 { grid-column: span 2; height: 10px; }
        #d2 { grid-column: span 2; height: 10px; }
        #d3 { height: 10px; }
    </style></head><body>
        <div id="rows"><div id="r1"></div><div id="r2"></div><div id="r3"></div></div>
        <div id="cols"><div id="c1"></div><div id="c2"></div><div id="c3"></div><div id="c4"></div><div id="c5"></div></div>
        <div id="dense"><div id="d1"></div><div id="d2"></div><div id="d3"></div></div>
    </body></html>"#;
    let doc = DomDocument::parse(html, 1);
    let layout = compute_layout(&doc, 800.0).unwrap();
    let box_of = |selector: &str| {
        let node = doc.query_selector(doc.root, selector).unwrap();
        layout.box_for(node).unwrap_or_else(|| panic!("missing box for {selector}"))
    };
    let r1 = box_of("#r1");
    let r2 = box_of("#r2");
    let r3 = box_of("#r3");
    assert!((r1.x - 0.0).abs() < 0.01 && (r2.x - 100.0).abs() < 0.01 && (r3.y - 30.0).abs() < 0.01, "auto rows placement: {:?}", (r1.x, r2.x, r3.y));
    assert!((r1.height - 30.0).abs() < 0.01 && (r3.height - 30.0).abs() < 0.01, "auto row heights: {:?}", (r1.height, r3.height));
    let cols_box = box_of("#cols");
    let c1 = box_of("#c1");
    let c2 = box_of("#c2");
    let c3 = box_of("#c3");
    let c4 = box_of("#c4");
    let c5 = box_of("#c5");
    assert!((c1.x - cols_box.x - 0.0).abs() < 0.01 && (c1.y - cols_box.y - 0.0).abs() < 0.01, "column flow c1: {:?}", (c1.x, c1.y));
    assert!((c2.x - cols_box.x - 0.0).abs() < 0.01 && (c2.y - cols_box.y - 50.0).abs() < 0.01, "column flow c2: {:?}", (c2.x, c2.y));
    assert!((c3.x - cols_box.x - 90.0).abs() < 0.01 && (c3.y - cols_box.y - 0.0).abs() < 0.01, "column flow c3: {:?}", (c3.x, c3.y));
    assert!((c4.x - cols_box.x - 90.0).abs() < 0.01 && (c4.y - cols_box.y - 50.0).abs() < 0.01, "column flow c4: {:?}", (c4.x, c4.y));
    assert!((c5.x - cols_box.x - 180.0).abs() < 0.01 && (c5.y - cols_box.y - 0.0).abs() < 0.01, "column flow c5: {:?}", (c5.x, c5.y));
    let dense_box = box_of("#dense");
    let d3 = box_of("#d3");
    assert!((d3.x - dense_box.x - 100.0).abs() < 0.01 && (d3.y - dense_box.y - 0.0).abs() < 0.01, "dense placement should fill earlier gap: {:?}", (d3.x, d3.y));
}

#[test]
fn grid_template_areas_and_named_area_placement() {
    let html = r#"<!doctype html><html><head><style>
        body { margin: 0px; }
        #layout { display: grid; width: 300px; grid-template-columns: 100px 1fr; grid-template-rows: 40px 100px; gap: 10px; grid-template-areas: "header header" "side main"; }
        #header { grid-area: header; }
        #side { grid-area: side; }
        #main { grid-area: main; }
        #slash { grid-area: 2 / 2 / 3 / 3; height: 20px; }
    </style></head><body>
        <div id="layout"><div id="header"></div><div id="side"></div><div id="main"></div><div id="slash"></div></div>
    </body></html>"#;
    let doc = DomDocument::parse(html, 1);
    let layout = compute_layout(&doc, 800.0).unwrap();
    let box_of = |selector: &str| {
        let node = doc.query_selector(doc.root, selector).unwrap();
        layout.box_for(node).unwrap_or_else(|| panic!("missing box for {selector}"))
    };
    let header = box_of("#header");
    assert!((header.x - 0.0).abs() < 0.01 && (header.y - 0.0).abs() < 0.01 && (header.width - 300.0).abs() < 0.01 && (header.height - 40.0).abs() < 0.01, "header area: {:?}", (header.x, header.y, header.width, header.height));
    let side = box_of("#side");
    assert!((side.x - 0.0).abs() < 0.01 && (side.y - 50.0).abs() < 0.01 && (side.width - 100.0).abs() < 0.01 && (side.height - 100.0).abs() < 0.01, "side area: {:?}", (side.x, side.y, side.width, side.height));
    let main = box_of("#main");
    assert!((main.x - 110.0).abs() < 0.01 && (main.y - 50.0).abs() < 0.01 && (main.width - 190.0).abs() < 0.01 && (main.height - 100.0).abs() < 0.01, "main area: {:?}", (main.x, main.y, main.width, main.height));
    let slash = box_of("#slash");
    assert!((slash.x - 110.0).abs() < 0.01 && (slash.y - 50.0).abs() < 0.01 && (slash.width - 190.0).abs() < 0.01 && (slash.height - 20.0).abs() < 0.01, "slash grid-area: {:?}", (slash.x, slash.y, slash.width, slash.height));
}

#[test]
fn grid_template_rows_and_item_spans_place_items() {
    let html = r#"<!doctype html><html><head><style>
        body { margin: 0px; }
        #grid { display: grid; width: 320px; height: 200px; grid-template-columns: repeat(3, 1fr); grid-template-rows: 50px 1fr; gap: 10px; }
        #wide { grid-column: 1 / 3; grid-row: 1; height: 20px; }
        #third { grid-column: 3; grid-row: 1; height: 20px; }
        #tall { grid-column: 1; grid-row: 2 / span 2; height: 20px; }
        #last { grid-column: 2 / span 2; grid-row: 3; height: 15px; }
    </style></head><body>
        <div id="grid"><div id="wide"></div><div id="third"></div><div id="tall"></div><div id="last"></div></div>
    </body></html>"#;
    let doc = DomDocument::parse(html, 1);
    let layout = compute_layout(&doc, 800.0).unwrap();
    let box_of = |selector: &str| {
        let node = doc.query_selector(doc.root, selector).unwrap();
        layout.box_for(node).unwrap_or_else(|| panic!("missing box for {selector}"))
    };
    let wide = box_of("#wide");
    let third = box_of("#third");
    let tall = box_of("#tall");
    let last = box_of("#last");
    assert!((wide.x - 0.0).abs() < 0.01 && (wide.width - 210.0).abs() < 0.01, "wide: {:?}", (wide.x, wide.width));
    assert!((third.x - 220.0).abs() < 0.01 && (third.width - 100.0).abs() < 0.01, "third: {:?}", (third.x, third.width));
    assert!((wide.y - 0.0).abs() < 0.01 && (third.y - 0.0).abs() < 0.01, "row1 y: {:?}", (wide.y, third.y));
    assert!((tall.x - 0.0).abs() < 0.01 && (tall.y - 60.0).abs() < 0.01, "tall: {:?}", (tall.x, tall.y));
    assert!((last.x - 110.0).abs() < 0.01 && (last.y - 185.0).abs() < 0.01 && (last.width - 210.0).abs() < 0.01, "last: {:?}", (last.x, last.y, last.width));

    let autos = r#"<!doctype html><html><head><style>
        body { margin: 0px; }
        #span { display: grid; width: 190px; grid-template-columns: 60px 60px 60px; gap: 5px; }
        #s1, #s2, #s3 { height: 10px; }
        #s2 { grid-column: span 2; }
        #s3 { grid-column: span 2; }
    </style></head><body><div id="span"><div id="s1"></div><div id="s2"></div><div id="s3"></div></div></body></html>"#;
    let doc = DomDocument::parse(autos, 1);
    let layout = compute_layout(&doc, 800.0).unwrap();
    let box_of = |selector: &str| {
        let node = doc.query_selector(doc.root, selector).unwrap();
        layout.box_for(node).unwrap()
    };
    let s1 = box_of("#s1");
    let s2 = box_of("#s2");
    let s3 = box_of("#s3");
    assert!((s1.x - 0.0).abs() < 0.01 && (s2.x - 65.0).abs() < 0.01 && (s2.width - 125.0).abs() < 0.01, "auto span row: {:?}", (s1.x, s2.x, s2.width));
    assert!((s3.x - 0.0).abs() < 0.01 && (s3.y - 15.0).abs() < 0.01 && (s3.width - 125.0).abs() < 0.01, "auto span wrap: {:?}", (s3.x, s3.y, s3.width));
}

#[test]
fn inline_flex_and_inline_grid_share_inline_flow_with_intrinsic_width() {
    let html = r#"<!doctype html><html><head><style>
        body { margin: 0px; }
        #line { width: 400px; }
        #iflex { display: inline-flex; gap: 4px; padding: 2px; }
        #iflex > span:first-child { width: 20px; height: 10px; }
        #iflex > span:last-child { width: 30px; height: 20px; }
        #igrid { display: inline-grid; grid-template-columns: 40px 20px; gap: 5px; }
        #igrid > span { height: 10px; }
        #after { display: inline-block; width: 10px; height: 10px; }
    </style></head><body>
        <div id="line">
            <span id="iflex"><span id="f1"></span><span id="f2"></span></span>
            <span id="igrid"><span id="g1"></span><span id="g2"></span><span id="g3"></span></span>
            <span id="after"></span>
        </div>
    </body></html>"#;
    let doc = DomDocument::parse(html, 1);
    let layout = compute_layout(&doc, 800.0).unwrap();
    let box_of = |selector: &str| {
        let node = doc.query_selector(doc.root, selector).unwrap();
        layout.box_for(node).unwrap_or_else(|| panic!("missing box for {selector}"))
    };
    let iflex = box_of("#iflex");
    assert!((iflex.width - 58.0).abs() < 0.01 && (iflex.height - 24.0).abs() < 0.01, "inline-flex intrinsic size: {:?}", (iflex.width, iflex.height));
    assert!((iflex.x - 0.0).abs() < 0.01 && (iflex.y - 0.0).abs() < 0.01, "inline-flex origin: {:?}", (iflex.x, iflex.y));
    let f1 = box_of("#f1");
    let f2 = box_of("#f2");
    assert!((f1.x - 2.0).abs() < 0.01 && (f2.x - 26.0).abs() < 0.01, "inline-flex child x: {:?}", (f1.x, f2.x));
    assert!((f1.y - 2.0).abs() < 0.01 && (f2.y - 2.0).abs() < 0.01, "inline-flex child y: {:?}", (f1.y, f2.y));

    let igrid = box_of("#igrid");
    assert!((igrid.width - 65.0).abs() < 0.01 && (igrid.height - 25.0).abs() < 0.01, "inline-grid intrinsic size: {:?}", (igrid.width, igrid.height));
    assert!((igrid.x - 58.0).abs() < 0.01, "inline-grid x after inline-flex: {}", igrid.x);
    let g1 = box_of("#g1");
    let g2 = box_of("#g2");
    let g3 = box_of("#g3");
    assert!((g1.width - 40.0).abs() < 0.01 && (g2.width - 20.0).abs() < 0.01, "inline-grid track stretch widths: {:?}", (g1.width, g2.width));
    assert!((g2.x - 103.0).abs() < 0.01 && (g3.y - 15.0).abs() < 0.01, "inline-grid placement: {:?}", (g2.x, g3.y));
    let after = box_of("#after");
    assert!((after.x - 123.0).abs() < 0.01 && (after.y - 0.0).abs() < 0.01, "inline flow continuation after inline-grid: {:?}", (after.x, after.y));
}


#[test]
fn grid_minmax_and_fit_content_tracks_resolve() {
    let html = r#"<!doctype html><html><head><style>
        body { margin: 0px; }
        #fr { display: grid; width: 300px; grid-template-columns: minmax(100px, 1fr) minmax(50px, 1fr); gap: 10px; }
        #fr > div { height: 10px; }
        #fit { display: grid; width: 300px; grid-template-columns: fit-content(80px) 1fr; gap: 10px; }
        #fit2 { height: 10px; }
        #rows { display: grid; width: 200px; height: 200px; grid-template-rows: minmax(50px, auto) 1fr; gap: 10px; }
    </style></head><body>
        <div id="fr"><div id="f1"></div><div id="f2"></div></div>
        <div id="fit"><div id="fit1">LONG_TEXT_FIT</div><div id="fit2"></div></div>
        <div id="rows"><div id="rr1"></div><div id="rr2"></div></div>
    </body></html>"#;
    let doc = DomDocument::parse(html, 1);
    let layout = compute_layout(&doc, 800.0).unwrap();
    let box_of = |selector: &str| {
        let node = doc.query_selector(doc.root, selector).unwrap();
        layout.box_for(node).unwrap_or_else(|| panic!("missing box for {selector}"))
    };
    let f1 = box_of("#f1");
    let f2 = box_of("#f2");
    assert!((f1.width - 145.0).abs() < 0.01 && (f2.x - 155.0).abs() < 0.01 && (f2.width - 145.0).abs() < 0.01, "minmax fr tracks: {:?}", (f1.width, f2.x, f2.width));
    let fit = box_of("#fit");
    let fit1 = box_of("#fit1");
    let fit2 = box_of("#fit2");
    assert!((fit1.width - 80.0).abs() < 0.01 && (fit1.x - fit.x).abs() < 0.01, "fit-content clamp: {:?}", (fit1.x, fit1.width));
    assert!((fit2.x - fit.x - 90.0).abs() < 0.01 && (fit2.width - 210.0).abs() < 0.01, "remaining fr track after fit-content: {:?}", (fit2.x, fit2.width));
    let rows = box_of("#rows");
    let rr1 = box_of("#rr1");
    let rr2 = box_of("#rr2");
    assert!((rr1.y - rows.y).abs() < 0.01 && (rr1.height - 50.0).abs() < 0.01, "minmax auto row floor: {:?}", (rr1.y, rr1.height));
    assert!((rr2.y - rows.y - 60.0).abs() < 0.01 && (rr2.height - 140.0).abs() < 0.01, "fr row remaining height: {:?}", (rr2.y, rr2.height));
}

#[test]
fn image_elements_layout_as_placeholder_boxes() {
    let html = r#"<!doctype html><html><head><style>
        body { margin: 0px; }
        #pic { border: 2px solid #000000; }
        #pic2 { width: 50px; height: 30px; }
    </style></head><body>
        <img id="pic" width="120" height="60" />
        <img id="pic2" width="500" height="500" />
        <picture id="picwrap"><img id="inner" width="20" height="10" /></picture>
    </body></html>"#;
    let doc = DomDocument::parse(html, 1);
    let layout = compute_layout(&doc, 800.0).unwrap();
    let box_of = |selector: &str| {
        let node = doc.query_selector(doc.root, selector).unwrap();
        layout.box_for(node).unwrap_or_else(|| panic!("missing box for {selector}"))
    };
    let pic = box_of("#pic");
    assert!((pic.width - 124.0).abs() < 0.01 && (pic.height - 64.0).abs() < 0.01, "img attributes + border box: {:?}", (pic.width, pic.height));
    let pic2 = box_of("#pic2");
    assert!((pic2.width - 50.0).abs() < 0.01 && (pic2.height - 30.0).abs() < 0.01, "CSS width/height override: {:?}", (pic2.width, pic2.height));
    let inner = box_of("#inner");
    assert!((inner.width - 20.0).abs() < 0.01 && (inner.height - 10.0).abs() < 0.01, "picture child img box: {:?}", (inner.width, inner.height));
    let (png, _) = chromatin_lite::render::render_png(&doc, 800.0).unwrap();
    let decoder = png::Decoder::new(std::io::Cursor::new(&png));
    let mut reader = decoder.read_info().unwrap();
    let mut buffer = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buffer).unwrap();
    let channels = info.color_type.samples();
    let offset = (10 * info.width as usize + 10) * channels;
    assert_eq!((buffer[offset], buffer[offset + 1], buffer[offset + 2]), (238, 238, 238), "img placeholder background not rendered");
}

#[test]
fn svg_elements_layout_as_placeholder_boxes() {
    let html = r#"<!doctype html><html><head><style>
        body { margin: 0px; }
        #css-svg { width: 40px; height: 20px; }
    </style></head><body>
        <svg id="icon" width="24" height="24"></svg>
        <svg id="css-svg"></svg>
    </body></html>"#;
    let doc = DomDocument::parse(html, 1);
    let layout = compute_layout(&doc, 800.0).unwrap();
    let box_of = |selector: &str| {
        let node = doc.query_selector(doc.root, selector).unwrap();
        layout.box_for(node).unwrap_or_else(|| panic!("missing box for {selector}"))
    };
    let icon = box_of("#icon");
    assert!((icon.width - 24.0).abs() < 0.01 && (icon.height - 24.0).abs() < 0.01, "svg attribute size: {:?}", (icon.width, icon.height));
    let css_svg = box_of("#css-svg");
    assert!((css_svg.width - 40.0).abs() < 0.01 && (css_svg.height - 20.0).abs() < 0.01, "svg CSS size: {:?}", (css_svg.width, css_svg.height));
    let (png, _) = chromatin_lite::render::render_png(&doc, 800.0).unwrap();
    let decoder = png::Decoder::new(std::io::Cursor::new(&png));
    let mut reader = decoder.read_info().unwrap();
    let mut buffer = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buffer).unwrap();
    let channels = info.color_type.samples();
    let offset = (5 * info.width as usize + 5) * channels;
    assert_eq!((buffer[offset], buffer[offset + 1], buffer[offset + 2]), (238, 238, 238), "svg placeholder background not rendered");
}
