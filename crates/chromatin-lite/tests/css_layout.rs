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
fn hidden_media_and_tables_are_skipped_but_visible_ones_fail_explicitly() {
    let hidden = r#"<!doctype html><html><body>
        <div style="display: none"><img src="x"><table><tr><td>hidden</td></tr></table><video></video></div>
        <p>VISIBLE_TEXT</p>
    </body></html>"#;
    let doc = DomDocument::parse(hidden, 1);
    let layout = compute_layout(&doc, 800.0).unwrap();
    assert!(layout.items.iter().any(|item| item.text.as_deref() == Some("VISIBLE_TEXT")));

    let img = r#"<!doctype html><html><body><img src="x"></body></html>"#;
    let err = compute_layout(&DomDocument::parse(img, 1), 800.0).unwrap_err();
    assert_eq!(err.code, "unsupported_capability");
    assert!(err.message.contains("img"), "{}", err.message);

    let table = r#"<!doctype html><html><body><table><tr><td>cell</td></tr></table></body></html>"#;
    let err = compute_layout(&DomDocument::parse(table, 1), 800.0).unwrap_err();
    assert_eq!(err.code, "unsupported_capability");
    assert!(err.message.contains("table"), "{}", err.message);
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
