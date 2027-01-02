use std::collections::HashMap;

use crate::css::{ComputedStyle, StyleSheet};
use crate::dom_arena::{DomDocument, NodeKind};

#[derive(Clone, Debug)]
pub struct LayoutItem {
    pub node: usize,
    pub parent_node: Option<usize>,
    pub tag: String,
    pub text: Option<String>,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub style: ComputedStyle,
    pub visible: bool,
}

#[derive(Clone, Debug)]
pub struct LayoutResult {
    pub viewport_width: f64,
    pub viewport_height: f64,
    pub items: Vec<LayoutItem>,
}

#[derive(Clone, Debug)]
pub struct LayoutFailure {
    pub code: String,
    pub message: String,
}

impl LayoutFailure {
    fn unsupported(message: impl Into<String>) -> Self {
        Self {
            code: "unsupported_capability".to_string(),
            message: message.into(),
        }
    }
    fn failed(message: impl Into<String>) -> Self {
        Self {
            code: "layout_error".to_string(),
            message: message.into(),
        }
    }
}

pub fn glyph_scale(font_size: f64) -> u32 {
    ((font_size / 8.0).round() as u32).max(1)
}

fn char_advance(font_size: f64) -> f64 {
    6.0 * glyph_scale(font_size) as f64
}

fn text_width(text: &str, font_size: f64) -> f64 {
    text.chars().count() as f64 * char_advance(font_size)
}

fn default_control_size(doc: &DomDocument, node: usize, tag: &str, font_size: f64) -> (f64, f64) {
    match tag {
        "input" => {
            let kind = doc.attr(node, "type").unwrap_or("text").to_ascii_lowercase();
            if matches!(kind.as_str(), "checkbox" | "radio") {
                (16.0, 16.0)
            } else {
                (177.0, 24.0)
            }
        }
        "textarea" => (200.0, 60.0),
        "select" => (120.0, 24.0),
        "button" => (text_width(&doc.text_content(node), font_size) + 20.0, 26.0),
        "img" => {
            let width = doc.attr(node, "width").and_then(|value| value.parse().ok()).unwrap_or(100.0);
            let height = doc.attr(node, "height").and_then(|value| value.parse().ok()).unwrap_or(100.0);
            (width, height)
        }
        _ => (0.0, font_size * 1.3),
    }
}

fn check_unsupported(styles: &HashMap<usize, ComputedStyle>, node: usize) -> Result<(), LayoutFailure> {
    if let Some(style) = styles.get(&node) {
        if let Some(reason) = &style.unsupported {
            return Err(LayoutFailure::unsupported(reason.clone()));
        }
    }
    Ok(())
}

struct Placer<'a> {
    doc: &'a DomDocument,
    styles: &'a HashMap<usize, ComputedStyle>,
    items: Vec<LayoutItem>,
    boxes: HashMap<usize, (f64, f64, f64, f64, bool)>,
    containing_blocks: Vec<(f64, f64, f64, f64)>,
}

impl<'a> Placer<'a> {
    fn style(&self, node: usize) -> &ComputedStyle {
        self.styles.get(&node).unwrap_or_else(|| unreachable!("style missing"))
    }

    fn record_box(&mut self, node: usize, x: f64, y: f64, width: f64, height: f64, visible: bool) {
        let style = self.style(node).clone();
        let tag = self.doc.tag_name(node).unwrap_or("").to_string();
        self.boxes.insert(node, (x, y, width, height, visible));
        self.items.push(LayoutItem {
            node,
            parent_node: None,
            tag,
            text: None,
            x,
            y,
            width,
            height,
            style,
            visible,
        });
    }

    fn record_text(&mut self, node: usize, parent: usize, text: &str, x: f64, y: f64, width: f64, height: f64, parent_visible: bool) {
        let style = self.style(parent).clone();
        let tag = self.doc.tag_name(parent).unwrap_or("").to_string();
        self.items.push(LayoutItem {
            node,
            parent_node: Some(parent),
            tag,
            text: Some(text.to_string()),
            x,
            y,
            width,
            height,
            style: ComputedStyle {
                background_color: "transparent".to_string(),
                ..style
            },
            visible: parent_visible,
        });
    }

    fn layout_element(
        &mut self,
        node: usize,
        available_width: f64,
        cursor: &mut (f64, f64),
        line: &mut (f64, f64),
        parent_x: f64,
        _parent_visible: bool,
        viewport_width: f64,
    ) -> Result<f64, LayoutFailure> {
        let style = self.style(node).clone();
        if style.display == "none" {
            return Ok(0.0);
        }
        if let Some(reason) = &style.unsupported {
            return Err(LayoutFailure::unsupported(reason.clone()));
        }
        if style.position == "absolute" || style.position == "fixed" {
            return self.layout_out_of_flow(node, &style, *cursor, viewport_width);
        }
        self.layout_element_inner(node, style, available_width, cursor, line, parent_x, viewport_width)
    }

    fn layout_out_of_flow(
        &mut self,
        node: usize,
        style: &ComputedStyle,
        static_pos: (f64, f64),
        viewport_width: f64,
    ) -> Result<f64, LayoutFailure> {
        let (cb_x, cb_y, cb_w, cb_h) = if style.position == "fixed" {
            (0.0, 0.0, viewport_width, 600.0)
        } else if let Some(&(x, y, w, h)) = self.containing_blocks.last() {
            (x, y, w, h)
        } else {
            (0.0, 0.0, viewport_width, 600.0)
        };
        let border = style.border_width;
        let extras_w = style.padding_left + style.padding_right + 2.0 * border;
        let extras_h = style.padding_top + style.padding_bottom + 2.0 * border;
        let border_box = style.box_sizing == "border-box";
        let left = style.left;
        let right = style.right;
        let top = style.top;
        let bottom = style.bottom;
        let explicit_width = style.width.or_else(|| style.width_percent.map(|percent| cb_w * percent / 100.0));
        let mut content_width = match explicit_width {
            Some(width) if border_box => (width - extras_w).max(0.0),
            Some(width) => width.max(0.0),
            None if left.is_some() && right.is_some() => {
                (cb_w - left.unwrap_or(0.0) - right.unwrap_or(0.0) - style.margin_left - style.margin_right - extras_w).max(0.0)
            }
            None => {
                let tag = self.doc.tag_name(node).unwrap_or("").to_string();
                let (default_w, _) = default_control_size(self.doc, node, &tag, style.font_size);
                let is_control = matches!(tag.as_str(), "button" | "input" | "select" | "textarea");
                let text_content = self.doc.text_content(node);
                let intrinsic = if is_control {
                    (default_w - extras_w).max(0.0)
                } else if !text_content.trim().is_empty() {
                    text_width(text_content.trim(), style.font_size)
                } else {
                    0.0
                };
                let available = (cb_w - left.unwrap_or(0.0) - right.unwrap_or(0.0) - style.margin_left - style.margin_right - extras_w).max(0.0);
                intrinsic.min(available)
            }
        };
        if let Some(limit) = style.max_width.or_else(|| style.max_width_percent.map(|percent| cb_w * percent / 100.0)) {
            let max_content = if border_box { (limit - extras_w).max(0.0) } else { limit.max(0.0) };
            content_width = content_width.min(max_content);
        }
        let outer_width = content_width + extras_w;
        let x = if let Some(left) = left {
            cb_x + left + style.margin_left
        } else if let Some(right) = right {
            cb_x + cb_w - right - outer_width - style.margin_right
        } else {
            static_pos.0 + style.margin_left
        };
        let content_height = match style.height {
            Some(height) if border_box => Some((height - extras_h).max(0.0)),
            Some(height) => Some(height.max(0.0)),
            None if top.is_some() && bottom.is_some() => Some(
                (cb_h - top.unwrap_or(0.0) - bottom.unwrap_or(0.0) - style.margin_top - style.margin_bottom - extras_h).max(0.0),
            ),
            None => None,
        };
        let initial_y = if let Some(top) = top {
            cb_y + top + style.margin_top
        } else if bottom.is_none() {
            static_pos.1 + style.margin_top
        } else {
            0.0
        };
        let mut placed = style.clone();
        placed.position = "relative".to_string();
        placed.top = None;
        placed.right = None;
        placed.bottom = None;
        placed.left = None;
        placed.display = "block".to_string();
        placed.width = Some(content_width);
        placed.width_percent = None;
        placed.height = content_height;
        placed.box_sizing = "content-box".to_string();
        placed.margin_top = 0.0;
        placed.margin_bottom = 0.0;
        placed.margin_left = 0.0;
        placed.margin_right = 0.0;
        placed.margin_left_auto = false;
        placed.margin_right_auto = false;
        let item_start = self.items.len();
        let mut temp_cursor = (x, initial_y);
        let mut temp_line = (0.0, 0.0);
        self.layout_element_inner(node, placed, content_width, &mut temp_cursor, &mut temp_line, x, viewport_width)?;
        if top.is_none() {
            if let Some(bottom) = bottom {
                let actual_height = self.boxes.get(&node).map(|entry| entry.3).unwrap_or(0.0);
                let target_y = cb_y + cb_h - bottom - style.margin_bottom - actual_height;
                let dy = target_y - initial_y;
                if dy != 0.0 {
                    for item in &mut self.items[item_start..] {
                        item.y += dy;
                    }
                    let moved: Vec<usize> = self.items[item_start..].iter().map(|item| item.node).collect();
                    for moved_node in moved {
                        if let Some(entry) = self.boxes.get_mut(&moved_node) {
                            entry.1 += dy;
                        }
                    }
                }
            }
        }
        Ok(outer_width)
    }

    fn layout_element_inner(
        &mut self,
        node: usize,
        style: ComputedStyle,
        available_width: f64,
        cursor: &mut (f64, f64),
        line: &mut (f64, f64),
        parent_x: f64,
        viewport_width: f64,
    ) -> Result<f64, LayoutFailure> {
        let visible = style.visibility != "hidden" && style.visibility != "collapse";
        let tag = self.doc.tag_name(node).unwrap_or("").to_string();
        let item_start = self.items.len();
        let relative_dx = if style.position == "relative" {
            style.left.or_else(|| style.right.map(|value| -value)).unwrap_or(0.0)
        } else {
            0.0
        };
        let relative_dy = if style.position == "relative" {
            style.top.or_else(|| style.bottom.map(|value| -value)).unwrap_or(0.0)
        } else {
            0.0
        };
        let border = style.border_width;
        let extras_w = style.padding_left + style.padding_right + 2.0 * border;
        let extras_h = style.padding_top + style.padding_bottom + 2.0 * border;
        let border_box = style.box_sizing == "border-box";
        if style.display == "block" {
            if line.1 > 0.0 {
                cursor.1 += line.1.max(style.font_size * 1.2);
                cursor.0 = parent_x;
                *line = (0.0, 0.0);
            }
            let mut margin_left = style.margin_left;
            let margin_right = style.margin_right;
            let explicit_width = style
                .width
                .or_else(|| style.width_percent.map(|percent| available_width * percent / 100.0));
            let mut content_width = match explicit_width {
                Some(width) if border_box => (width - extras_w).max(0.0),
                Some(width) => width.max(0.0),
                None => (available_width - margin_left - margin_right - extras_w).max(0.0),
            };
            let max_content = style
                .max_width
                .or_else(|| style.max_width_percent.map(|percent| available_width * percent / 100.0))
                .map(|limit| if border_box { (limit - extras_w).max(0.0) } else { limit.max(0.0) });
            if let Some(limit) = max_content {
                content_width = content_width.min(limit);
            }
            let outer_width = content_width + extras_w;
            if style.margin_left_auto || style.margin_right_auto {
                let remaining = (available_width - outer_width - margin_left - margin_right).max(0.0);
                match (style.margin_left_auto, style.margin_right_auto) {
                    (true, true) => margin_left = remaining / 2.0,
                    (true, false) => margin_left = remaining,
                    (false, _) => {}
                }
            }
            let x = parent_x + margin_left;
            let y = cursor.1 + style.margin_top;
            let inner_x = x + border + style.padding_left;
            let inner_y = y + border + style.padding_top;
            let positioned = style.position != "static";
            if positioned {
                let cb_height = match style.height {
                    Some(height) if border_box => (height - 2.0 * border).max(0.0),
                    Some(height) => height + style.padding_top + style.padding_bottom,
                    None => 0.0,
                };
                self.containing_blocks.push((x + border, y + border, (outer_width - 2.0 * border).max(0.0), cb_height));
            }
            self.record_box(node, x, y, outer_width, style.height.unwrap_or(0.0), visible);
            let mut content_cursor = (inner_x, inner_y);
            let mut content_line = (0.0, 0.0);
            let children = self.doc.node(node).map(|item| item.children.clone()).unwrap_or_default();
            for child in children {
                self.layout_child(child, content_width, &mut content_cursor, &mut content_line, inner_x, visible, viewport_width)?;
            }
            if positioned {
                self.containing_blocks.pop();
            }
            let auto_content_height = (content_cursor.1 + content_line.1 - inner_y).max(0.0);
            let content_height = match style.height {
                Some(height) if border_box => (height - extras_h).max(0.0),
                Some(height) => height.max(0.0),
                None => auto_content_height,
            };
            let height = content_height + extras_h;
            if let Some(entry) = self.boxes.get_mut(&node) {
                entry.3 = height;
            }
            for item in self.items.iter_mut().rev() {
                if item.node == node && item.text.is_none() {
                    item.height = height;
                    break;
                }
            }
            cursor.0 = parent_x;
            cursor.1 = y + height + style.margin_bottom;
            *line = (0.0, 0.0);
            self.apply_relative_offset(item_start, relative_dx, relative_dy);
            return Ok(outer_width);
        }
        // Inline / inline-block element.
        let (default_w, default_h) = default_control_size(self.doc, node, &tag, style.font_size);
        let text_content = self.doc.text_content(node);
        let is_control = matches!(tag.as_str(), "button" | "input" | "select" | "textarea");
        let default_content_w = if is_control {
            (default_w - extras_w).max(0.0)
        } else if default_w > 0.0 {
            default_w
        } else if !text_content.trim().is_empty() {
            text_width(text_content.trim(), style.font_size)
        } else {
            0.0
        };
        let default_content_h = if is_control {
            (default_h - extras_h).max(0.0)
        } else {
            style.font_size * 1.3
        };
        let explicit_width = style
            .width
            .or_else(|| style.width_percent.map(|percent| available_width * percent / 100.0));
        let mut content_w = match explicit_width {
            Some(width) if border_box => (width - extras_w).max(0.0),
            Some(width) => width.max(0.0),
            None => default_content_w,
        };
        if style.display == "inline-block" || is_control {
            if let Some(limit) = style.max_width.or_else(|| style.max_width_percent.map(|percent| available_width * percent / 100.0)) {
                let max_content = if border_box { (limit - extras_w).max(0.0) } else { limit.max(0.0) };
                content_w = content_w.min(max_content);
            }
        }
        let content_h = match style.height {
            Some(height) if border_box => (height - extras_h).max(0.0),
            Some(height) => height.max(0.0),
            None => default_content_h,
        };
        let mut width = content_w + extras_w;
        let mut height = content_h + extras_h;
        if is_control {
            width = width.max(16.0);
            height = height.max(16.0);
        }
        if cursor.0 > parent_x && cursor.0 + width > parent_x + available_width {
            cursor.1 += line.1.max(style.font_size * 1.2);
            cursor.0 = parent_x;
            *line = (0.0, 0.0);
        }
        let x = cursor.0 + style.margin_left;
        let y = cursor.1 + style.margin_top;
        let positioned = style.position != "static";
        if positioned {
            self.containing_blocks.push((x + border, y + border, (width - 2.0 * border).max(0.0), (height - 2.0 * border).max(0.0)));
        }
        self.record_box(node, x, y, width, height, visible);
        if style.display == "inline-block" || is_control {
            let inner_x = x + border + style.padding_left;
            let inner_y = y + border + style.padding_top;
            let inner_width = content_w;
            let mut inner_cursor = (inner_x, inner_y);
            let mut inner_line = (0.0, 0.0);
            let children = self.doc.node(node).map(|item| item.children.clone()).unwrap_or_default();
            for child in children {
                self.layout_child(child, inner_width, &mut inner_cursor, &mut inner_line, inner_x, visible, viewport_width)?;
            }
            if style.height.is_none() {
                let children_height = (inner_cursor.1 + inner_line.1 - inner_y).max(0.0);
                if children_height > content_h {
                    height = children_height + extras_h;
                    if let Some(entry) = self.boxes.get_mut(&node) {
                        entry.3 = height;
                    }
                    for item in self.items.iter_mut().rev() {
                        if item.node == node && item.text.is_none() {
                            item.height = height;
                            break;
                        }
                    }
                }
            }
        } else {
            let children = self.doc.node(node).map(|item| item.children.clone()).unwrap_or_default();
            for child in children {
                self.layout_child(child, available_width - (cursor.0 - parent_x), cursor, line, parent_x, visible, viewport_width)?;
            }
        }
        if positioned {
            self.containing_blocks.pop();
        }
        cursor.0 = x + width + style.margin_right;
        line.1 = line.1.max(height + style.margin_top + style.margin_bottom);
        line.0 = line.0.max(cursor.0 - parent_x);
        self.apply_relative_offset(item_start, relative_dx, relative_dy);
        Ok(width)
    }

    fn apply_relative_offset(&mut self, item_start: usize, dx: f64, dy: f64) {
        if dx == 0.0 && dy == 0.0 {
            return;
        }
        for item in &mut self.items[item_start..] {
            item.x += dx;
            item.y += dy;
        }
        let moved: Vec<usize> = self.items[item_start..].iter().map(|item| item.node).collect();
        for node in moved {
            if let Some(entry) = self.boxes.get_mut(&node) {
                entry.0 += dx;
                entry.1 += dy;
            }
        }
    }

    fn layout_child(
        &mut self,
        node: usize,
        available_width: f64,
        cursor: &mut (f64, f64),
        line: &mut (f64, f64),
        parent_x: f64,
        parent_visible: bool,
        viewport_width: f64,
    ) -> Result<f64, LayoutFailure> {
        let Some(current) = self.doc.node(node) else { return Ok(0.0) };
        if let NodeKind::Text(text) = &current.kind {
            let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
            if normalized.is_empty() {
                return Ok(0.0);
            }
            let parent_style = self
                .styles
                .get(&current.parent.unwrap_or(self.doc.root))
                .cloned()
                .unwrap_or_default();
            let font_size = if parent_style.font_size <= 0.0 { 16.0 } else { parent_style.font_size };
            let words: Vec<&str> = normalized.split(' ').collect();
            let mut placed: Vec<String> = Vec::new();
            let mut current_line = String::new();
            for word in words {
                let candidate = if current_line.is_empty() {
                    word.to_string()
                } else {
                    format!("{current_line} {word}")
                };
                let width = text_width(&candidate, font_size);
                if !current_line.is_empty() && cursor.0 + width > parent_x + available_width {
                    placed.push(std::mem::take(&mut current_line));
                }
                current_line = candidate;
            }
            if !current_line.is_empty() {
                placed.push(current_line);
            }
            let height = (7.0 * glyph_scale(font_size) as f64).max(font_size * 1.25);
            let align = if matches!(parent_style.display.as_str(), "block" | "inline-block") {
                parent_style.text_align.as_str()
            } else {
                "left"
            };
            let mut total_width = 0.0;
            for (index, chunk) in placed.iter().enumerate() {
                let width = text_width(chunk, font_size);
                let overflow = cursor.0 > parent_x && cursor.0 + width > parent_x + available_width;
                if index > 0 || overflow {
                    cursor.1 += line.1.max(height);
                    cursor.0 = parent_x;
                    *line = (0.0, 0.0);
                }
                let at_line_start = (cursor.0 - parent_x).abs() < 0.001;
                let offset = if at_line_start {
                    match align {
                        "center" => ((available_width - width) / 2.0).max(0.0),
                        "right" | "end" => (available_width - width).max(0.0),
                        _ => 0.0,
                    }
                } else {
                    0.0
                };
                let x = cursor.0 + offset;
                let y = cursor.1;
                self.record_text(node, current.parent.unwrap_or(self.doc.root), chunk, x, y, width, height, parent_visible);
                cursor.0 = x + width;
                line.0 = line.0.max(cursor.0 - parent_x);
                line.1 = line.1.max(height);
                total_width += width;
            }
            return Ok(total_width);
        }
        if !matches!(current.kind, NodeKind::Element { .. }) {
            return Ok(0.0);
        }
        self.layout_element(node, available_width, cursor, line, parent_x, parent_visible, viewport_width)
    }
}

pub fn compute_layout(doc: &DomDocument, viewport_width: f64) -> Result<LayoutResult, LayoutFailure> {
    let sheet = StyleSheet::parse(doc);
    let styles = sheet.compute_tree(doc);
    let mut placer = Placer {
        doc,
        styles: &styles,
        items: Vec::new(),
        boxes: HashMap::new(),
        containing_blocks: Vec::new(),
    };
    fn hidden_in_tree(doc: &DomDocument, styles: &HashMap<usize, ComputedStyle>, node: usize) -> bool {
        let mut current = Some(node);
        while let Some(id) = current {
            if styles.get(&id).map(|style| style.display == "none").unwrap_or(false) {
                return true;
            }
            current = doc.node(id).and_then(|item| item.parent);
        }
        false
    }
    let mut unsupported_element: Option<String> = None;
    doc.walk_elements(doc.root, &mut |id| {
        if unsupported_element.is_some() || hidden_in_tree(doc, &styles, id) {
            return;
        }
        if let Some(tag) = doc.tag_name(id) {
            if matches!(tag, "canvas" | "video" | "audio" | "iframe" | "img" | "picture" | "svg" | "object" | "embed") {
                unsupported_element = Some(format!("unsupported element <{tag}> for lite layout/rendering"));
            }
        }
    });
    if let Some(message) = unsupported_element {
        return Err(LayoutFailure::unsupported(message));
    }
    let mut cursor = (0.0, 0.0);
    let mut line = (0.0, 0.0);
    let html = doc.document_element().ok_or_else(|| LayoutFailure::failed("Document has no root element"))?;
    let body = doc.body().unwrap_or(html);
    check_unsupported(&styles, html)?;
    check_unsupported(&styles, body)?;
    // Lay out body as a block filling the viewport.
    placer.layout_element(body, viewport_width, &mut cursor, &mut line, 0.0, true, viewport_width)?;
    let height = (cursor.1 + line.1).max(1.0);
    let mut items = placer.items;
    // Record html root box for completeness.
    items.insert(
        0,
        LayoutItem {
            node: html,
            parent_node: Some(doc.root),
            tag: "html".to_string(),
            text: None,
            x: 0.0,
            y: 0.0,
            width: viewport_width,
            height: height.max(1.0),
            style: styles.get(&html).cloned().unwrap_or_default(),
            visible: true,
        },
    );
    Ok(LayoutResult {
        viewport_width,
        viewport_height: 600.0_f64.max(height.min(4000.0)),
        items,
    })
}

impl LayoutResult {
    pub fn box_for(&self, node: usize) -> Option<&LayoutItem> {
        self.items
            .iter()
            .find(|item| item.node == node && item.text.is_none())
    }

    pub fn hit_test(&self, x: f64, y: f64) -> Option<usize> {
        let mut hit = None;
        for item in &self.items {
            if item.text.is_some() || !item.visible {
                continue;
            }
            if x >= item.x && x <= item.x + item.width && y >= item.y && y <= item.y + item.height {
                hit = Some(item.node);
            }
        }
        hit
    }
}

pub fn check_visibility(doc: &DomDocument, node: usize, styles: &HashMap<usize, ComputedStyle>) -> (&'static str, String) {
    if !doc.is_connected(node) {
        return ("element_detached", "Element is no longer attached to the document.".to_string());
    }
    let Some(style) = styles.get(&node) else {
        return ("element_hidden", "Element has no layout box (display:none or detached).".to_string());
    };
    let mut ancestor = Some(node);
    while let Some(id) = ancestor {
        let hidden_attr = doc.has_attr(id, "hidden");
        let display_none = styles.get(&id).map(|value| value.display == "none").unwrap_or(false);
        if hidden_attr || display_none {
            return ("element_hidden", "Element is hidden (display:none or hidden attribute).".to_string());
        }
        ancestor = doc.node(id).and_then(|item| item.parent);
    }
    if style.visibility == "hidden" || style.visibility == "collapse" {
        return ("element_hidden", "Element has visibility:hidden.".to_string());
    }
    if doc.tag_name(node) == Some("input") {
        let kind = doc.attr(node, "type").unwrap_or("text").to_ascii_lowercase();
        if kind == "hidden" {
            return ("element_hidden", "Hidden input has no interactive box.".to_string());
        }
    }
    if doc.has_attr(node, "disabled") || doc.attr(node, "aria-disabled") == Some("true") {
        return ("element_disabled", "Element is disabled.".to_string());
    }
    ("ok", String::new())
}

pub fn compute_styles(doc: &DomDocument) -> HashMap<usize, ComputedStyle> {
    StyleSheet::parse(doc).compute_tree(doc)
}
