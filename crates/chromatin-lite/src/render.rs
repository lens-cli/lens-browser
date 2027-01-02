use std::collections::HashSet;

use crate::css::parse_color;
use crate::dom_arena::{DomDocument, NodeKind};
use crate::layout::{compute_layout, glyph_scale, LayoutFailure};

const FONT: &[(char, [u8; 7])] = &[
    ('A', [0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001]),
    ('B', [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110]),
    ('C', [0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110]),
    ('D', [0b11110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11110]),
    ('E', [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111]),
    ('F', [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000]),
    ('G', [0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01110]),
    ('H', [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001]),
    ('I', [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110]),
    ('J', [0b00111, 0b00010, 0b00010, 0b00010, 0b00010, 0b10010, 0b01100]),
    ('K', [0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001]),
    ('L', [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111]),
    ('M', [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001]),
    ('N', [0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001]),
    ('O', [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110]),
    ('P', [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000]),
    ('Q', [0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101]),
    ('R', [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001]),
    ('S', [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110]),
    ('T', [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100]),
    ('U', [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110]),
    ('V', [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100]),
    ('W', [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b10101, 0b01010]),
    ('X', [0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001]),
    ('Y', [0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100]),
    ('Z', [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111]),
    ('0', [0b01110, 0b10011, 0b10101, 0b10101, 0b11001, 0b10001, 0b01110]),
    ('1', [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110]),
    ('2', [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111]),
    ('3', [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110]),
    ('4', [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010]),
    ('5', [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110]),
    ('6', [0b01110, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b01110]),
    ('7', [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000]),
    ('8', [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110]),
    ('9', [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00001, 0b01110]),
    (' ', [0, 0, 0, 0, 0, 0, 0]),
    ('.', [0, 0, 0, 0, 0, 0b00100, 0b00100]),
    (',', [0, 0, 0, 0, 0, 0b00100, 0b01000]),
    ('!', [0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0, 0b00100]),
    ('?', [0b01110, 0b10001, 0b00001, 0b00110, 0b00100, 0, 0b00100]),
    ('-', [0, 0, 0, 0b11111, 0, 0, 0]),
    ('_', [0, 0, 0, 0, 0, 0, 0b11111]),
    (':', [0, 0b00100, 0b00100, 0, 0b00100, 0b00100, 0]),
    ('/', [0b00001, 0b00010, 0b00010, 0b00100, 0b01000, 0b01000, 0b10000]),
    ('=', [0, 0, 0b11111, 0, 0b11111, 0, 0]),
    ('@', [0b01110, 0b10001, 0b10111, 0b10101, 0b10111, 0b10000, 0b01110]),
];

fn glyph(ch: char) -> [u8; 7] {
    let upper = ch.to_ascii_uppercase();
    FONT.iter().find(|(candidate, _)| *candidate == upper).map(|(_, bits)| *bits).unwrap_or([0b11111, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11111])
}

fn is_bold(weight: &str) -> bool {
    match weight.trim().to_ascii_lowercase().as_str() {
        "bold" | "bolder" => true,
        "normal" | "lighter" | "" => false,
        other => other.parse::<u32>().map(|value| value >= 600).unwrap_or(false),
    }
}

fn blend(buffer: &mut [u8], width: u32, height: u32, x: i32, y: i32, rect_w: i32, rect_h: i32, color: (u8, u8, u8, u8)) {
    let (r, g, b, a) = color;
    if a == 0 {
        return;
    }
    let x0 = x.max(0);
    let y0 = y.max(0);
    let x1 = (x + rect_w).min(width as i32);
    let y1 = (y + rect_h).min(height as i32);
    for py in y0..y1 {
        for px in x0..x1 {
            let index = ((py as u32 * width + px as u32) * 4) as usize;
            let alpha = a as u32;
            buffer[index] = ((r as u32 * alpha + buffer[index] as u32 * (255 - alpha)) / 255) as u8;
            buffer[index + 1] = ((g as u32 * alpha + buffer[index + 1] as u32 * (255 - alpha)) / 255) as u8;
            buffer[index + 2] = ((b as u32 * alpha + buffer[index + 2] as u32 * (255 - alpha)) / 255) as u8;
            buffer[index + 3] = 255;
        }
    }
}

fn stroke(buffer: &mut [u8], width: u32, height: u32, x: f64, y: f64, w: f64, h: f64, color: (u8, u8, u8, u8)) {
    let x = x.round() as i32;
    let y = y.round() as i32;
    let w = w.round() as i32;
    let h = h.round() as i32;
    blend(buffer, width, height, x, y, w, 1, color);
    blend(buffer, width, height, x, y + h - 1, w, 1, color);
    blend(buffer, width, height, x, y, 1, h, color);
    blend(buffer, width, height, x + w - 1, y, 1, h, color);
}

fn default_background(tag: &str) -> Option<(u8, u8, u8, u8)> {
    match tag {
        "button" => Some((239, 239, 239, 255)),
        "input" | "textarea" | "select" => Some((255, 255, 255, 255)),
        "img" | "svg" => Some((238, 238, 238, 255)),
        _ => None,
    }
}

fn is_sensitive_element(doc: &DomDocument, node: usize) -> bool {
    let Some(current) = doc.node(node) else { return false };
    let NodeKind::Element { tag, .. } = &current.kind else { return false };
    if tag == "input" && doc.attr(node, "type").map(|value| value.eq_ignore_ascii_case("password")).unwrap_or(false) {
        return true;
    }
    doc.has_attr(node, "data-sensitive") || doc.has_attr(node, "data-private")
}

fn sensitive_text(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("secret")
        || lower.contains("token=")
        || lower.contains("password=")
        || lower.contains("api_key=")
        || lower.contains("apikey=")
        || lower.contains("authorization:")
        || lower.contains("bearer ")
}

fn node_or_ancestor_sensitive(doc: &DomDocument, node: usize, sensitive: &HashSet<usize>) -> bool {
    let mut current = Some(node);
    while let Some(id) = current {
        if sensitive.contains(&id) {
            return true;
        }
        current = doc.node(id).and_then(|item| item.parent);
    }
    false
}

fn sensitive_nodes(doc: &DomDocument) -> HashSet<usize> {
    let mut set = HashSet::new();
    doc.walk_elements(doc.root, &mut |id| {
        if is_sensitive_element(doc, id) {
            set.insert(id);
        }
    });
    set
}

pub fn render_png(doc: &DomDocument, viewport_width: f64) -> Result<(Vec<u8>, usize), LayoutFailure> {
    let layout = compute_layout(doc, viewport_width)?;
    let width = viewport_width.max(1.0) as u32;
    let height = layout.viewport_height.max(1.0).min(4000.0) as u32;
    let mut buffer = vec![255u8; (width * height * 4) as usize];
    let sensitive = sensitive_nodes(doc);
    let mut overlays: Vec<(f64, f64, f64, f64)> = Vec::new();
    for item in &layout.items {
        if !item.visible {
            continue;
        }
        if node_or_ancestor_sensitive(doc, item.node, &sensitive) {
            if item.text.is_none() {
                overlays.push((item.x, item.y, item.width, item.height));
            }
            continue;
        }
        if let Some(text) = &item.text {
            if sensitive_text(text) {
                overlays.push((item.x, item.y, item.width, item.height));
                continue;
            }
            let color = parse_color(&item.style.color).unwrap_or((0, 0, 0, 255));
            let scale = glyph_scale(item.style.font_size) as i32;
            let bold = is_bold(&item.style.font_weight);
            let mut cursor_x = item.x.round() as i32;
            let cursor_y = item.y.round() as i32;
            for ch in text.chars() {
                let bits = glyph(ch);
                for (row, bits_row) in bits.iter().enumerate() {
                    for col in 0..5u8 {
                        if bits_row & (1 << (4 - col)) != 0 {
                            for pass in 0..if bold { 2 } else { 1 } {
                                blend(
                                    &mut buffer,
                                    width,
                                    height,
                                    cursor_x + (col as i32 * scale) + pass * scale,
                                    cursor_y + (row as i32 * scale),
                                    scale,
                                    scale,
                                    color,
                                );
                            }
                        }
                    }
                }
                cursor_x += 6 * scale;
            }
            continue;
        }
        let x = item.x.round() as i32;
        let y = item.y.round() as i32;
        let w = item.width.round() as i32;
        let h = item.height.round() as i32;
        let background = parse_color(&item.style.background_color)
            .filter(|color| color.3 > 0)
            .or_else(|| default_background(&item.tag));
        if let Some(color) = background {
            blend(&mut buffer, width, height, x, y, w, h, color);
        }
        if item.style.border_width >= 1.0 {
            let color = parse_color(&item.style.border_color).unwrap_or((0, 0, 0, 255));
            stroke(&mut buffer, width, height, item.x, item.y, item.width, item.height, color);
        } else if matches!(item.tag.as_str(), "button" | "input" | "textarea" | "select") {
            stroke(&mut buffer, width, height, item.x, item.y, item.width, item.height, (118, 118, 118, 255));
        } else if item.tag == "img" || item.tag == "svg" {
            stroke(&mut buffer, width, height, item.x, item.y, item.width, item.height, (180, 180, 180, 255));
        }
    }
    for (x, y, w, h) in &overlays {
        blend(
            &mut buffer,
            width,
            height,
            x.round() as i32,
            y.round() as i32,
            w.round() as i32,
            h.round() as i32,
            (0, 0, 0, 255),
        );
    }
    let redacted = overlays.len();
    let mut encoded = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut encoded, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().map_err(|err| LayoutFailure { code: "render_error".into(), message: err.to_string() })?;
        writer.write_image_data(&buffer).map_err(|err| LayoutFailure { code: "render_error".into(), message: err.to_string() })?;
    }
    Ok((encoded, redacted))
}

fn pdf_escape(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        match ch {
            '(' | ')' | '\\' => {
                out.push('\\');
                out.push(ch);
            }
            ch if ch.is_ascii() && !ch.is_ascii_control() => out.push(ch),
            _ => out.push('?'),
        }
    }
    out
}

pub fn render_pdf(doc: &DomDocument, viewport_width: f64) -> Result<(Vec<u8>, usize), LayoutFailure> {
    let layout = compute_layout(doc, viewport_width)?;
    let width = viewport_width.max(1.0);
    let height = layout.viewport_height.max(1.0).min(4000.0);
    let sensitive = sensitive_nodes(doc);
    let mut overlays: Vec<(f64, f64, f64, f64)> = Vec::new();
    let mut content = String::new();
    let to_pdf_y = |y: f64, h: f64| height - y - h;
    for item in &layout.items {
        if !item.visible {
            continue;
        }
        if node_or_ancestor_sensitive(doc, item.node, &sensitive) {
            if item.text.is_none() {
                overlays.push((item.x, item.y, item.width, item.height));
            }
            continue;
        }
        if let Some(text) = &item.text {
            if sensitive_text(text) {
                overlays.push((item.x, item.y, item.width, item.height));
                continue;
            }
            let (r, g, b, _) = parse_color(&item.style.color).unwrap_or((0, 0, 0, 255));
            let font = if is_bold(&item.style.font_weight) { "/F2" } else { "/F1" };
            content.push_str(&format!(
                "BT {} {} Tf {:.4} {:.4} {:.4} rg {:.2} {:.2} Td ({}) Tj ET\n",
                font,
                item.style.font_size.max(4.0),
                r as f64 / 255.0,
                g as f64 / 255.0,
                b as f64 / 255.0,
                item.x,
                height - item.y - item.style.font_size * 0.8,
                pdf_escape(text)
            ));
            continue;
        }
        let background = parse_color(&item.style.background_color)
            .filter(|color| color.3 > 0)
            .or_else(|| default_background(&item.tag));
        if let Some((r, g, b, a)) = background {
            if a > 0 {
                content.push_str(&format!(
                    "{:.4} {:.4} {:.4} rg {:.2} {:.2} {:.2} {:.2} re f\n",
                    r as f64 / 255.0,
                    g as f64 / 255.0,
                    b as f64 / 255.0,
                    item.x,
                    to_pdf_y(item.y, item.height),
                    item.width,
                    item.height
                ));
            }
        }
        if item.style.border_width >= 1.0 {
            let (r, g, b, _) = parse_color(&item.style.border_color).unwrap_or((0, 0, 0, 255));
            content.push_str(&format!(
                "{:.4} {:.4} {:.4} RG {:.2} w {:.2} {:.2} {:.2} {:.2} re S\n",
                r as f64 / 255.0,
                g as f64 / 255.0,
                b as f64 / 255.0,
                item.style.border_width.max(1.0),
                item.x + 0.5,
                to_pdf_y(item.y, item.height) + 0.5,
                (item.width - 1.0).max(0.0),
                (item.height - 1.0).max(0.0)
            ));
        } else if matches!(item.tag.as_str(), "button" | "input" | "textarea" | "select") {
            content.push_str(&format!(
                "0.4630 0.4630 0.4630 RG 1 w {:.2} {:.2} {:.2} {:.2} re S\n",
                item.x + 0.5,
                to_pdf_y(item.y, item.height) + 0.5,
                (item.width - 1.0).max(0.0),
                (item.height - 1.0).max(0.0)
            ));
        } else if item.tag == "img" || item.tag == "svg" {
            content.push_str(&format!(
                "0.7059 0.7059 0.7059 RG 1 w {:.2} {:.2} {:.2} {:.2} re S\n",
                item.x + 0.5,
                to_pdf_y(item.y, item.height) + 0.5,
                (item.width - 1.0).max(0.0),
                (item.height - 1.0).max(0.0)
            ));
        }
    }
    for (x, y, w, h) in &overlays {
        content.push_str(&format!(
            "0 0 0 rg {:.2} {:.2} {:.2} {:.2} re f\n",
            x,
            to_pdf_y(*y, *h),
            w,
            h
        ));
    }
    let redacted = overlays.len();
    let objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {:.2} {:.2}] /Resources << /Font << /F1 4 0 R /F2 6 0 R >> >> /Contents 5 0 R >>",
            width, height
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        format!("<< /Length {} >>\nstream\n{}\nendstream", content.len(), content),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold >>".to_string(),
    ];
    let mut pdf = String::from("%PDF-1.4\n");
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.push_str(&format!("{} 0 obj\n{}\nendobj\n", index + 1, object));
    }
    let xref_offset = pdf.len();
    pdf.push_str(&format!("xref\n0 {}\n", objects.len() + 1));
    pdf.push_str("0000000000 65535 f \n");
    for offset in &offsets {
        pdf.push_str(&format!("{:010} 00000 n \n", offset));
    }
    pdf.push_str(&format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{}\n%%EOF\n",
        objects.len() + 1,
        xref_offset
    ));
    Ok((pdf.into_bytes(), redacted))
}
