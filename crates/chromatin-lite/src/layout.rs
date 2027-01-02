use std::collections::{HashMap, HashSet};

use crate::css::{ComputedStyle, GridTrack, StyleSheet};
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
        "svg" => {
            let width = doc.attr(node, "width").and_then(|value| value.trim().trim_end_matches("px").parse().ok()).unwrap_or(300.0);
            let height = doc.attr(node, "height").and_then(|value| value.trim().trim_end_matches("px").parse().ok()).unwrap_or(150.0);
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

#[derive(Clone)]
struct FlexItem {
    node: usize,
    is_text: bool,
    text: String,
    style: ComputedStyle,
}

enum TrackSizing {
    Fixed(f64),
    Flex { weight: f64, min: f64 },
    Content { min: f64, max: Option<f64> },
}

fn classify_grid_track(track: &GridTrack, basis: Option<f64>) -> TrackSizing {
    match track {
        GridTrack::Px(value) => TrackSizing::Fixed((*value).max(0.0)),
        GridTrack::Percent(percent) => basis
            .map(|basis| TrackSizing::Fixed((basis * percent / 100.0).max(0.0)))
            .unwrap_or(TrackSizing::Content { min: 0.0, max: None }),
        GridTrack::Fr(weight) => {
            if basis.is_some() {
                TrackSizing::Flex { weight: weight.max(0.0), min: 0.0 }
            } else {
                TrackSizing::Content { min: 0.0, max: None }
            }
        }
        GridTrack::Auto => TrackSizing::Content { min: 0.0, max: None },
        GridTrack::FitContent(inner) => {
            let max = match inner.as_ref() {
                GridTrack::Px(value) => Some((*value).max(0.0)),
                GridTrack::Percent(percent) => basis.map(|basis| (basis * percent / 100.0).max(0.0)),
                _ => None,
            };
            TrackSizing::Content { min: 0.0, max }
        }
        GridTrack::MinMax { min, max } => {
            let min_value = match min.as_ref() {
                GridTrack::Px(value) => (*value).max(0.0),
                GridTrack::Percent(percent) => basis.map(|basis| (basis * percent / 100.0).max(0.0)).unwrap_or(0.0),
                _ => 0.0,
            };
            match max.as_ref() {
                GridTrack::Fr(weight) => {
                    if basis.is_some() {
                        TrackSizing::Flex { weight: weight.max(0.0), min: min_value }
                    } else {
                        TrackSizing::Content { min: min_value, max: None }
                    }
                }
                GridTrack::Auto => TrackSizing::Content { min: min_value, max: None },
                GridTrack::Px(value) => TrackSizing::Content { min: min_value, max: Some((*value).max(min_value)) },
                GridTrack::Percent(percent) => basis
                    .map(|basis| TrackSizing::Content { min: min_value, max: Some((basis * percent / 100.0).max(min_value)) })
                    .unwrap_or(TrackSizing::Content { min: min_value, max: None }),
                _ => TrackSizing::Content { min: min_value, max: None },
            }
        }
    }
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
        if style.display == "flex" || style.display == "inline-flex" {
            return self.layout_flex_container(node, style, available_width, cursor, line, parent_x, viewport_width);
        }
        if style.display == "grid" || style.display == "inline-grid" {
            return self.layout_grid_container(node, style, available_width, cursor, line, parent_x, viewport_width);
        }
        if style.display == "table" {
            return self.layout_table_container(node, style, available_width, cursor, line, parent_x, viewport_width);
        }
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
        let is_replaced = matches!(tag.as_str(), "img" | "svg");
        let default_content_w = if is_control {
            (default_w - extras_w).max(0.0)
        } else if is_replaced {
            default_w.max(0.0)
        } else if default_w > 0.0 {
            default_w
        } else if !text_content.trim().is_empty() {
            text_width(text_content.trim(), style.font_size)
        } else {
            0.0
        };
        let default_content_h = if is_control {
            (default_h - extras_h).max(0.0)
        } else if is_replaced {
            default_h.max(0.0)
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

    fn layout_flex_container(
        &mut self,
        node: usize,
        style: ComputedStyle,
        available_width: f64,
        cursor: &mut (f64, f64),
        line: &mut (f64, f64),
        parent_x: f64,
        viewport_width: f64,
    ) -> Result<f64, LayoutFailure> {
        let inline = style.display == "inline-flex";
        let visible = style.visibility != "hidden" && style.visibility != "collapse";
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
        if !inline && line.1 > 0.0 {
            cursor.1 += line.1.max(style.font_size * 1.2);
            cursor.0 = parent_x;
            *line = (0.0, 0.0);
        }
        let mut margin_left = style.margin_left;
        let margin_right = style.margin_right;
        let explicit_width = style.width.or_else(|| style.width_percent.map(|percent| available_width * percent / 100.0));
        let auto_width = if inline {
            let available_content = (available_width - margin_left - margin_right - extras_w).max(0.0);
            self.flex_intrinsic_container_width(node, &style, available_width).min(available_content)
        } else {
            (available_width - margin_left - margin_right - extras_w).max(0.0)
        };
        let mut content_width = match explicit_width {
            Some(width) if border_box => (width - extras_w).max(0.0),
            Some(width) => width.max(0.0),
            None => auto_width,
        };
        if let Some(limit) = style.max_width.or_else(|| style.max_width_percent.map(|percent| available_width * percent / 100.0)) {
            let max_content = if border_box { (limit - extras_w).max(0.0) } else { limit.max(0.0) };
            content_width = content_width.min(max_content);
        }
        let outer_width = content_width + extras_w;
        if !inline && (style.margin_left_auto || style.margin_right_auto) {
            let remaining = (available_width - outer_width - margin_left - margin_right).max(0.0);
            match (style.margin_left_auto, style.margin_right_auto) {
                (true, true) => margin_left = remaining / 2.0,
                (true, false) => margin_left = remaining,
                (false, _) => {}
            }
        }
        let x = if inline { cursor.0 + margin_left } else { parent_x + margin_left };
        let y = cursor.1 + style.margin_top;
        let inner_x = x + border + style.padding_left;
        let inner_y = y + border + style.padding_top;
        let explicit_content_height = match style.height {
            Some(height) if border_box => Some((height - extras_h).max(0.0)),
            Some(height) => Some(height.max(0.0)),
            None => None,
        };
        let positioned = style.position != "static";
        if positioned {
            self.containing_blocks.push((
                x + border,
                y + border,
                (outer_width - 2.0 * border).max(0.0),
                explicit_content_height.map(|height| height + style.padding_top + style.padding_bottom).unwrap_or(0.0),
            ));
        }
        self.record_box(node, x, y, outer_width, style.height.unwrap_or(0.0), visible);
        let used_content_height = self.layout_flex_children(node, &style, inner_x, inner_y, content_width, explicit_content_height, visible, viewport_width)?;
        if positioned {
            self.containing_blocks.pop();
        }
        let content_height = explicit_content_height.unwrap_or(used_content_height);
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
        if inline {
            if cursor.0 > parent_x && cursor.0 + outer_width > parent_x + available_width {
                cursor.1 += line.1.max(style.font_size * 1.2);
                cursor.0 = parent_x;
                *line = (0.0, 0.0);
            }
            let inline_x = cursor.0 + margin_left;
            let inline_y = cursor.1 + style.margin_top;
            let dx = inline_x - x;
            let dy = inline_y - y;
            if dx != 0.0 || dy != 0.0 {
                for item in &mut self.items[item_start..] {
                    item.x += dx;
                    item.y += dy;
                }
                let moved: Vec<usize> = self.items[item_start..].iter().map(|item| item.node).collect();
                for moved_node in moved {
                    if let Some(entry) = self.boxes.get_mut(&moved_node) {
                        entry.0 += dx;
                        entry.1 += dy;
                    }
                }
            }
            cursor.0 = inline_x + outer_width + margin_right;
            line.1 = line.1.max(height + style.margin_top + style.margin_bottom);
            line.0 = line.0.max(cursor.0 - parent_x);
        } else {
            cursor.0 = parent_x;
            cursor.1 = y + height + style.margin_bottom;
            *line = (0.0, 0.0);
        }
        self.apply_relative_offset(item_start, relative_dx, relative_dy);
        Ok(outer_width)
    }

    fn flex_intrinsic_container_width(&self, node: usize, style: &ComputedStyle, available_width: f64) -> f64 {
        let (items, _) = self.collect_flex_items(node, style);
        if items.is_empty() {
            return 0.0;
        }
        if style.flex_direction.starts_with("row") {
            let mut total = 0.0;
            let mut count = 0usize;
            for item in &items {
                let (extras_w, _) = Self::flex_item_extras(item);
                let content = if let Some(basis) = self.flex_item_basis_width(item, available_width) {
                    basis
                } else if let Some(explicit) = self.flex_item_content_width(item, available_width) {
                    explicit
                } else {
                    self.flex_intrinsic_content_width(item)
                };
                let (m_left, m_right, _, _) = Self::flex_item_margins(item);
                total += content + extras_w + m_left + m_right;
                count += 1;
            }
            if count > 1 {
                total += style.gap_column * (count - 1) as f64;
            }
            total
        } else {
            let mut max_width = 0.0f64;
            for item in &items {
                let (extras_w, _) = Self::flex_item_extras(item);
                let content = if let Some(explicit) = self.flex_item_content_width(item, available_width) {
                    explicit
                } else {
                    self.flex_intrinsic_content_width(item)
                };
                let (m_left, m_right, _, _) = Self::flex_item_margins(item);
                max_width = max_width.max(content + extras_w + m_left + m_right);
            }
            max_width
        }
    }

    fn collect_flex_items(&self, node: usize, container_style: &ComputedStyle) -> (Vec<FlexItem>, Vec<usize>) {
        let mut items = Vec::new();
        let mut absolute = Vec::new();
        let children = self.doc.node(node).map(|item| item.children.clone()).unwrap_or_default();
        for child in children {
            let Some(current) = self.doc.node(child) else { continue };
            match &current.kind {
                NodeKind::Text(text) => {
                    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
                    if normalized.is_empty() {
                        continue;
                    }
                    let mut style = container_style.clone();
                    style.display = "block".to_string();
                    style.position = "relative".to_string();
                    style.order = 0;
                    style.grid_column_start = None;
                    style.grid_column_end = None;
                    style.grid_column_span = 1;
                    style.grid_row_start = None;
                    style.grid_row_end = None;
                    style.grid_row_span = 1;
                    items.push(FlexItem {
                        node: child,
                        is_text: true,
                        text: normalized,
                        style,
                    });
                }
                NodeKind::Element { .. } => {
                    let style = self.style(child).clone();
                    if style.display == "none" {
                        continue;
                    }
                    if style.position == "absolute" || style.position == "fixed" {
                        absolute.push(child);
                        continue;
                    }
                    items.push(FlexItem {
                        node: child,
                        is_text: false,
                        text: String::new(),
                        style,
                    });
                }
                _ => {}
            }
        }
        items.sort_by_key(|item| item.style.order);
        (items, absolute)
    }

    fn flex_text_height(&self, item: &FlexItem) -> f64 {
        (7.0 * glyph_scale(item.style.font_size) as f64).max(item.style.font_size * 1.25)
    }

    fn flex_intrinsic_content_width(&self, item: &FlexItem) -> f64 {
        if item.is_text {
            return text_width(&item.text, item.style.font_size);
        }
        let tag = self.doc.tag_name(item.node).unwrap_or("");
        let extras_w = item.style.padding_left + item.style.padding_right + 2.0 * item.style.border_width;
        let (default_w, _) = default_control_size(self.doc, item.node, tag, item.style.font_size);
        if matches!(tag, "button" | "input" | "select" | "textarea") {
            (default_w - extras_w).max(0.0)
        } else {
            let text = self.doc.text_content(item.node);
            if text.trim().is_empty() {
                0.0
            } else {
                text_width(text.trim(), item.style.font_size)
            }
        }
    }

    fn flex_item_content_width(&self, item: &FlexItem, container_content_width: f64) -> Option<f64> {
        let style = &item.style;
        let extras_w = style.padding_left + style.padding_right + 2.0 * style.border_width;
        let explicit = style.width.or_else(|| style.width_percent.map(|percent| container_content_width * percent / 100.0))?;
        Some(if style.box_sizing == "border-box" {
            (explicit - extras_w).max(0.0)
        } else {
            explicit.max(0.0)
        })
    }

    fn flex_item_content_height(&self, item: &FlexItem) -> Option<f64> {
        let style = &item.style;
        let extras_h = style.padding_top + style.padding_bottom + 2.0 * style.border_width;
        let height = style.height?;
        Some(if style.box_sizing == "border-box" {
            (height - extras_h).max(0.0)
        } else {
            height.max(0.0)
        })
    }

    fn flex_item_basis_width(&self, item: &FlexItem, container_content_width: f64) -> Option<f64> {
        let style = &item.style;
        let extras_w = style.padding_left + style.padding_right + 2.0 * style.border_width;
        let basis = style.flex_basis.or_else(|| style.flex_basis_percent.map(|percent| container_content_width * percent / 100.0))?;
        Some(if style.box_sizing == "border-box" {
            (basis - extras_w).max(0.0)
        } else {
            basis.max(0.0)
        })
    }

    fn flex_item_basis_height(&self, item: &FlexItem, container_content_height: Option<f64>) -> Option<f64> {
        let style = &item.style;
        let extras_h = style.padding_top + style.padding_bottom + 2.0 * style.border_width;
        let basis = if let Some(basis) = style.flex_basis {
            Some(basis)
        } else {
            match (style.flex_basis_percent, container_content_height) {
                (Some(percent), Some(height)) => Some(height * percent / 100.0),
                _ => None,
            }
        }?;
        Some(if style.box_sizing == "border-box" {
            (basis - extras_h).max(0.0)
        } else {
            basis.max(0.0)
        })
    }

    fn flex_item_extras(item: &FlexItem) -> (f64, f64) {
        if item.is_text {
            return (0.0, 0.0);
        }
        let style = &item.style;
        (
            style.padding_left + style.padding_right + 2.0 * style.border_width,
            style.padding_top + style.padding_bottom + 2.0 * style.border_width,
        )
    }

    fn flex_item_margins(item: &FlexItem) -> (f64, f64, f64, f64) {
        if item.is_text {
            return (0.0, 0.0, 0.0, 0.0);
        }
        let style = &item.style;
        (style.margin_left, style.margin_right, style.margin_top, style.margin_bottom)
    }

    fn place_flex_child(
        &mut self,
        item: &FlexItem,
        content_w: f64,
        content_h: Option<f64>,
        x: f64,
        y: f64,
        viewport_width: f64,
    ) -> Result<f64, LayoutFailure> {
        if item.is_text {
            let height = content_h.unwrap_or_else(|| self.flex_text_height(item));
            let parent = self.doc.node(item.node).and_then(|node| node.parent).unwrap_or(self.doc.root);
            self.record_text(item.node, parent, &item.text, x, y, content_w, height, true);
            return Ok(height);
        }
        if let Some(reason) = &item.style.unsupported {
            return Err(LayoutFailure::unsupported(reason.clone()));
        }
        let mut placed = item.style.clone();
        placed.position = "relative".to_string();
        placed.top = None;
        placed.right = None;
        placed.bottom = None;
        placed.left = None;
        if placed.display != "flex" {
            placed.display = "block".to_string();
        }
        placed.width = Some(content_w.max(0.0));
        placed.width_percent = None;
        placed.height = content_h;
        placed.box_sizing = "content-box".to_string();
        placed.margin_top = 0.0;
        placed.margin_bottom = 0.0;
        placed.margin_left = 0.0;
        placed.margin_right = 0.0;
        placed.margin_left_auto = false;
        placed.margin_right_auto = false;
        let mut temp_cursor = (x, y);
        let mut temp_line = (0.0, 0.0);
        self.layout_element_inner(item.node, placed, content_w, &mut temp_cursor, &mut temp_line, x, viewport_width)?;
        Ok(self.boxes.get(&item.node).map(|entry| entry.3).unwrap_or(0.0))
    }

    fn measure_flex_item_height(
        &self,
        item: &FlexItem,
        content_w: f64,
        content_h: Option<f64>,
        viewport_width: f64,
    ) -> Result<f64, LayoutFailure> {
        if item.is_text {
            return Ok(content_h.unwrap_or_else(|| self.flex_text_height(item)));
        }
        let mut temp = Placer {
            doc: self.doc,
            styles: self.styles,
            items: Vec::new(),
            boxes: HashMap::new(),
            containing_blocks: Vec::new(),
        };
        temp.place_flex_child(item, content_w, content_h, 0.0, 0.0, viewport_width)
    }

    fn flex_distribute_grow_shrink(items: &[FlexItem], indices: &[usize], bases: &mut [f64], available: f64, gap: f64, main_height: bool) {
        let gaps = if indices.len() > 1 { gap * (indices.len() - 1) as f64 } else { 0.0 };
        let mut total = gaps;
        for (position, &index) in indices.iter().enumerate() {
            let (m_left, m_right, _, _) = Self::flex_item_margins(&items[index]);
            total += bases[position] + m_left + m_right;
        }
        let free = available - total;
        if free > 0.0 {
            let total_grow: f64 = indices.iter().map(|&index| items[index].style.flex_grow).sum();
            if total_grow > 0.0 {
                for (position, &index) in indices.iter().enumerate() {
                    bases[position] += free * (items[index].style.flex_grow / total_grow);
                }
            }
        } else if free < 0.0 {
            let mut total_weight = 0.0;
            for (position, &index) in indices.iter().enumerate() {
                total_weight += items[index].style.flex_shrink * bases[position];
            }
            if total_weight > 0.0 {
                for (position, &index) in indices.iter().enumerate() {
                    let weight = items[index].style.flex_shrink * bases[position];
                    let (extras_w, extras_h) = Self::flex_item_extras(&items[index]);
                    let min_outer = if items[index].is_text {
                        0.0
                    } else if main_height {
                        extras_h
                    } else {
                        extras_w
                    };
                    let reduction = (-free) * (weight / total_weight);
                    let max_reduction = (bases[position] - min_outer).max(0.0);
                    bases[position] = (bases[position] - reduction.min(max_reduction)).max(min_outer);
                }
            }
        }
    }

    fn flex_justify(justify: &str, free: f64, count: usize) -> (f64, f64) {
        if free <= 0.0 {
            return (0.0, 0.0);
        }
        match justify {
            "flex-end" => (free, 0.0),
            "center" => (free / 2.0, 0.0),
            "space-between" if count > 1 => (0.0, free / (count - 1) as f64),
            "space-around" => {
                let gap = free / count as f64;
                (gap / 2.0, gap)
            }
            "space-evenly" => {
                let gap = free / (count + 1) as f64;
                (gap, gap)
            }
            _ => (0.0, 0.0),
        }
    }

    fn layout_flex_children(
        &mut self,
        node: usize,
        container_style: &ComputedStyle,
        content_x: f64,
        content_y: f64,
        content_width: f64,
        explicit_content_height: Option<f64>,
        container_visible: bool,
        viewport_width: f64,
    ) -> Result<f64, LayoutFailure> {
        let (items, absolute_children) = self.collect_flex_items(node, container_style);
        let row_axis = container_style.flex_direction.starts_with("row");
        let reverse = container_style.flex_direction.ends_with("reverse");
        let wrap = container_style.flex_wrap == "wrap";
        let used_height = if row_axis {
            self.layout_flex_row(&items, container_style, content_x, content_y, content_width, explicit_content_height, reverse, wrap, container_visible, viewport_width)?
        } else {
            self.layout_flex_column(&items, container_style, content_x, content_y, content_width, explicit_content_height, reverse, wrap, container_visible, viewport_width)?
        };
        for child in absolute_children {
            let style = self.style(child).clone();
            self.layout_out_of_flow(child, &style, (content_x, content_y), viewport_width)?;
        }
        Ok(used_height)
    }

    #[allow(clippy::too_many_arguments)]
    fn layout_flex_row(
        &mut self,
        items: &[FlexItem],
        container_style: &ComputedStyle,
        content_x: f64,
        content_y: f64,
        content_width: f64,
        explicit_content_height: Option<f64>,
        reverse: bool,
        wrap: bool,
        _container_visible: bool,
        viewport_width: f64,
    ) -> Result<f64, LayoutFailure> {
        if items.is_empty() {
            return Ok(explicit_content_height.unwrap_or(0.0));
        }
        let mut base_outer = Vec::with_capacity(items.len());
        for item in items {
            let (extras_w, _) = Self::flex_item_extras(item);
            let mut content_w = if let Some(basis) = self.flex_item_basis_width(item, content_width) {
                basis
            } else if let Some(explicit) = self.flex_item_content_width(item, content_width) {
                explicit
            } else {
                self.flex_intrinsic_content_width(item)
            };
            if let Some(limit) = item.style.max_width.or_else(|| item.style.max_width_percent.map(|percent| content_width * percent / 100.0)) {
                let border_box = item.style.box_sizing == "border-box";
                let max_content = if border_box { (limit - extras_w).max(0.0) } else { limit.max(0.0) };
                content_w = content_w.min(max_content);
            }
            base_outer.push(content_w.max(0.0) + extras_w);
        }
        let mut lines: Vec<Vec<usize>> = Vec::new();
        if wrap {
            let mut current = Vec::new();
            let mut line_width = 0.0;
            for index in 0..items.len() {
                let (m_left, m_right, _, _) = Self::flex_item_margins(&items[index]);
                let margin = m_left + m_right;
                let gap = if current.is_empty() { 0.0 } else { container_style.gap_column };
                if !current.is_empty() && line_width + gap + base_outer[index] + margin > content_width + 0.01 {
                    lines.push(std::mem::take(&mut current));
                    line_width = 0.0;
                }
                let gap = if current.is_empty() { 0.0 } else { container_style.gap_column };
                line_width += gap + base_outer[index] + margin;
                current.push(index);
            }
            if !current.is_empty() {
                lines.push(current);
            }
        } else {
            lines.push((0..items.len()).collect());
        }
        let mut line_y = 0.0;
        for line in &lines {
            let mut line_bases: Vec<f64> = line.iter().map(|&index| base_outer[index]).collect();
            Self::flex_distribute_grow_shrink(items, line, &mut line_bases, content_width, container_style.gap_column, false);
            let mut measured = Vec::with_capacity(line.len());
            let mut content_widths = Vec::with_capacity(line.len());
            for (position, &index) in line.iter().enumerate() {
                let (extras_w, _) = Self::flex_item_extras(&items[index]);
                let content_w = (line_bases[position] - extras_w).max(0.0);
                content_widths.push(content_w);
                let explicit_h = self.flex_item_content_height(&items[index]);
                measured.push(self.measure_flex_item_height(&items[index], content_w, explicit_h, viewport_width)?);
            }
            let mut cross = 0.0f64;
            for (position, &index) in line.iter().enumerate() {
                let (_, _, m_top, m_bottom) = Self::flex_item_margins(&items[index]);
                cross = cross.max(measured[position] + m_top + m_bottom);
            }
            if lines.len() == 1 {
                if let Some(height) = explicit_content_height {
                    cross = height;
                }
            }
            cross = cross.max(1.0);
            let gaps = if line.len() > 1 { container_style.gap_column * (line.len() - 1) as f64 } else { 0.0 };
            let used: f64 = line.iter().enumerate().map(|(position, &index)| {
                let (m_left, m_right, _, _) = Self::flex_item_margins(&items[index]);
                line_bases[position] + m_left + m_right
            }).sum::<f64>() + gaps;
            let (start, extra_gap) = Self::flex_justify(&container_style.justify_content, content_width - used, line.len());
            let mut pos = start;
            for (position, &index) in line.iter().enumerate() {
                let item = &items[index];
                let (extras_h, _) = Self::flex_item_extras(item);
                let (m_left, m_right, m_top, m_bottom) = Self::flex_item_margins(item);
                let align = item.style.align_self.as_deref().unwrap_or(container_style.align_items.as_str());
                let explicit_h = self.flex_item_content_height(item);
                let (content_h, outer_h) = if align == "stretch" && explicit_h.is_none() {
                    let content_h = (cross - m_top - m_bottom - extras_h).max(0.0);
                    (Some(content_h), content_h + extras_h)
                } else {
                    (explicit_h, measured[position])
                };
                let cross_offset = match align {
                    "flex-end" => (cross - (outer_h + m_top + m_bottom)).max(0.0),
                    "center" => ((cross - (outer_h + m_top + m_bottom)) / 2.0).max(0.0),
                    _ => 0.0,
                };
                let box_rel = if reverse {
                    content_width - (pos + m_left) - line_bases[position]
                } else {
                    pos + m_left
                };
                let x = content_x + box_rel;
                let y = content_y + line_y + m_top + cross_offset;
                let content_w = content_widths[position];
                if item.is_text {
                    let parent = self.doc.node(item.node).and_then(|node| node.parent).unwrap_or(self.doc.root);
                    self.record_text(item.node, parent, &item.text, x, y, content_w, content_h.unwrap_or(outer_h), true);
                } else {
                    self.place_flex_child(item, content_w, content_h, x, y, viewport_width)?;
                }
                pos += line_bases[position] + m_left + m_right + container_style.gap_column + extra_gap;
            }
            line_y += cross + container_style.gap_row;
        }
        let total = if lines.is_empty() { 0.0 } else { line_y - container_style.gap_row };
        Ok(explicit_content_height.unwrap_or(total))
    }

    #[allow(clippy::too_many_arguments)]
    fn layout_flex_column(
        &mut self,
        items: &[FlexItem],
        container_style: &ComputedStyle,
        content_x: f64,
        content_y: f64,
        content_width: f64,
        explicit_content_height: Option<f64>,
        reverse: bool,
        wrap: bool,
        _container_visible: bool,
        viewport_width: f64,
    ) -> Result<f64, LayoutFailure> {
        if items.is_empty() {
            return Ok(explicit_content_height.unwrap_or(0.0));
        }
        if wrap && explicit_content_height.is_some() {
            if reverse {
                return Err(LayoutFailure::unsupported("flex-wrap: wrap with column-reverse is not supported in lite".to_string()));
            }
            return self.layout_flex_column_wrap(items, container_style, content_x, content_y, content_width, explicit_content_height.unwrap_or(0.0), viewport_width);
        }
        struct ColumnEntry {
            content_w: f64,
            outer_w: f64,
            outer_h: f64,
            explicit_h: Option<f64>,
            align: String,
            margins: (f64, f64, f64, f64),
            extras_h: f64,
        }
        let mut entries = Vec::with_capacity(items.len());
        for item in items {
            let (extras_w, extras_h) = Self::flex_item_extras(item);
            let margins = Self::flex_item_margins(item);
            let align = item.style.align_self.as_deref().unwrap_or(container_style.align_items.as_str()).to_string();
            let content_w = if let Some(explicit) = self.flex_item_content_width(item, content_width) {
                explicit
            } else if align == "stretch" {
                ((content_width - margins.0 - margins.1).max(0.0) - extras_w).max(0.0)
            } else {
                let mut width = self.flex_intrinsic_content_width(item);
                if let Some(limit) = item.style.max_width.or_else(|| item.style.max_width_percent.map(|percent| content_width * percent / 100.0)) {
                    let border_box = item.style.box_sizing == "border-box";
                    let max_content = if border_box { (limit - extras_w).max(0.0) } else { limit.max(0.0) };
                    width = width.min(max_content);
                }
                width
            };
            let outer_w = content_w + extras_w;
            let (outer_h, explicit_h) = if let Some(basis) = self.flex_item_basis_height(item, explicit_content_height) {
                (basis + extras_h, Some(basis))
            } else if let Some(explicit) = self.flex_item_content_height(item) {
                (explicit + extras_h, Some(explicit))
            } else {
                let measured = self.measure_flex_item_height(item, content_w, None, viewport_width)?;
                (measured, None)
            };
            entries.push(ColumnEntry { content_w, outer_w, outer_h, explicit_h, align, margins, extras_h });
        }
        let indices: Vec<usize> = (0..items.len()).collect();
        let mut bases: Vec<f64> = entries.iter().map(|entry| entry.outer_h).collect();
        let gaps = if items.len() > 1 { container_style.gap_row * (items.len() - 1) as f64 } else { 0.0 };
        let total_base: f64 = entries.iter().enumerate().map(|(index, entry)| bases[index] + entry.margins.2 + entry.margins.3).sum::<f64>() + gaps;
        let available_main = explicit_content_height.unwrap_or(total_base);
        Self::flex_distribute_grow_shrink(items, &indices, &mut bases, available_main, container_style.gap_row, true);
        let total_after: f64 = entries.iter().enumerate().map(|(index, entry)| bases[index] + entry.margins.2 + entry.margins.3).sum::<f64>() + gaps;
        let free = explicit_content_height.unwrap_or(total_after) - total_after;
        let (start, extra_gap) = Self::flex_justify(&container_style.justify_content, free, items.len());
        let extent = explicit_content_height.unwrap_or(total_after);
        let mut pos = start;
        for (index, item) in items.iter().enumerate() {
            let entry = &entries[index];
            let outer_h = bases[index];
            let content_h = Some((outer_h - entry.extras_h).max(0.0));
            let y_rel = pos + entry.margins.2;
            let final_y_rel = if reverse {
                extent - (y_rel + outer_h)
            } else {
                y_rel
            };
            let x_offset = match entry.align.as_str() {
                "center" => entry.margins.0 + ((content_width - entry.margins.0 - entry.margins.1 - entry.outer_w) / 2.0).max(0.0),
                "flex-end" => content_width - entry.margins.1 - entry.outer_w,
                _ => entry.margins.0,
            };
            let x = content_x + x_offset;
            let y = content_y + final_y_rel;
            if item.is_text {
                let parent = self.doc.node(item.node).and_then(|node| node.parent).unwrap_or(self.doc.root);
                self.record_text(item.node, parent, &item.text, x, y, entry.content_w, content_h.unwrap_or(outer_h), true);
            } else {
                self.place_flex_child(item, entry.content_w, content_h, x, y, viewport_width)?;
            }
            let _ = entry.explicit_h;
            pos += outer_h + entry.margins.2 + entry.margins.3 + container_style.gap_row + extra_gap;
        }
        Ok(extent)
    }

    fn layout_grid_container(
        &mut self,
        node: usize,
        style: ComputedStyle,
        available_width: f64,
        cursor: &mut (f64, f64),
        line: &mut (f64, f64),
        parent_x: f64,
        viewport_width: f64,
    ) -> Result<f64, LayoutFailure> {
        let inline = style.display == "inline-grid";
        let visible = style.visibility != "hidden" && style.visibility != "collapse";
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
        if !inline && line.1 > 0.0 {
            cursor.1 += line.1.max(style.font_size * 1.2);
            cursor.0 = parent_x;
            *line = (0.0, 0.0);
        }
        let mut margin_left = style.margin_left;
        let margin_right = style.margin_right;
        let explicit_width = style.width.or_else(|| style.width_percent.map(|percent| available_width * percent / 100.0));
        let auto_width = if inline {
            let available_content = (available_width - margin_left - margin_right - extras_w).max(0.0);
            self.grid_intrinsic_container_width(node, &style, available_width).min(available_content)
        } else {
            (available_width - margin_left - margin_right - extras_w).max(0.0)
        };
        let mut content_width = match explicit_width {
            Some(width) if border_box => (width - extras_w).max(0.0),
            Some(width) => width.max(0.0),
            None => auto_width,
        };
        if let Some(limit) = style.max_width.or_else(|| style.max_width_percent.map(|percent| available_width * percent / 100.0)) {
            let max_content = if border_box { (limit - extras_w).max(0.0) } else { limit.max(0.0) };
            content_width = content_width.min(max_content);
        }
        let outer_width = content_width + extras_w;
        if !inline && (style.margin_left_auto || style.margin_right_auto) {
            let remaining = (available_width - outer_width - margin_left - margin_right).max(0.0);
            match (style.margin_left_auto, style.margin_right_auto) {
                (true, true) => margin_left = remaining / 2.0,
                (true, false) => margin_left = remaining,
                (false, _) => {}
            }
        }
        let x = if inline { cursor.0 + margin_left } else { parent_x + margin_left };
        let y = cursor.1 + style.margin_top;
        let inner_x = x + border + style.padding_left;
        let inner_y = y + border + style.padding_top;
        let explicit_content_height = match style.height {
            Some(height) if border_box => Some((height - extras_h).max(0.0)),
            Some(height) => Some(height.max(0.0)),
            None => None,
        };
        let positioned = style.position != "static";
        if positioned {
            self.containing_blocks.push((
                x + border,
                y + border,
                (outer_width - 2.0 * border).max(0.0),
                explicit_content_height.map(|height| height + style.padding_top + style.padding_bottom).unwrap_or(0.0),
            ));
        }
        self.record_box(node, x, y, outer_width, style.height.unwrap_or(0.0), visible);
        let used_content_height = self.layout_grid_children(node, &style, inner_x, inner_y, content_width, explicit_content_height, visible, viewport_width)?;
        if positioned {
            self.containing_blocks.pop();
        }
        let content_height = explicit_content_height.unwrap_or(used_content_height);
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
        if inline {
            if cursor.0 > parent_x && cursor.0 + outer_width > parent_x + available_width {
                cursor.1 += line.1.max(style.font_size * 1.2);
                cursor.0 = parent_x;
                *line = (0.0, 0.0);
            }
            let inline_x = cursor.0 + margin_left;
            let inline_y = cursor.1 + style.margin_top;
            let dx = inline_x - x;
            let dy = inline_y - y;
            if dx != 0.0 || dy != 0.0 {
                for item in &mut self.items[item_start..] {
                    item.x += dx;
                    item.y += dy;
                }
                let moved: Vec<usize> = self.items[item_start..].iter().map(|item| item.node).collect();
                for moved_node in moved {
                    if let Some(entry) = self.boxes.get_mut(&moved_node) {
                        entry.0 += dx;
                        entry.1 += dy;
                    }
                }
            }
            cursor.0 = inline_x + outer_width + margin_right;
            line.1 = line.1.max(height + style.margin_top + style.margin_bottom);
            line.0 = line.0.max(cursor.0 - parent_x);
        } else {
            cursor.0 = parent_x;
            cursor.1 = y + height + style.margin_bottom;
            *line = (0.0, 0.0);
        }
        self.apply_relative_offset(item_start, relative_dx, relative_dy);
        Ok(outer_width)
    }

    fn grid_intrinsic_container_width(&self, node: usize, style: &ComputedStyle, available_width: f64) -> f64 {
        let (items, _) = self.collect_flex_items(node, style);
        if items.is_empty() {
            return 0.0;
        }
        let tracks: Vec<GridTrack> = if style.grid_template_columns.is_empty() {
            vec![GridTrack::Auto]
        } else {
            style.grid_template_columns.clone()
        };
        let columns = tracks.len().max(1);
        let mut widths = vec![0.0f64; columns];
        for (index, item) in items.iter().enumerate() {
            let col = index % columns;
            let (extras_w, _) = Self::flex_item_extras(item);
            let (m_left, m_right, _, _) = Self::flex_item_margins(item);
            let content = if let Some(explicit) = self.flex_item_content_width(item, available_width) {
                explicit
            } else {
                self.flex_intrinsic_content_width(item)
            };
            widths[col] = widths[col].max(content + extras_w + m_left + m_right);
        }
        for (index, track) in tracks.iter().enumerate() {
            match classify_grid_track(track, Some(available_width)) {
                TrackSizing::Fixed(value) => widths[index] = value,
                TrackSizing::Flex { min, .. } => widths[index] = widths[index].max(min),
                TrackSizing::Content { min, max } => {
                    widths[index] = widths[index].max(min);
                    if let Some(limit) = max {
                        widths[index] = widths[index].min(limit.max(min));
                    }
                }
            }
        }
        let gaps = if columns > 1 { style.gap_column * (columns - 1) as f64 } else { 0.0 };
        widths.iter().sum::<f64>() + gaps
    }

    fn layout_grid_children(
        &mut self,
        node: usize,
        container_style: &ComputedStyle,
        content_x: f64,
        content_y: f64,
        content_width: f64,
        explicit_content_height: Option<f64>,
        _container_visible: bool,
        viewport_width: f64,
    ) -> Result<f64, LayoutFailure> {
        let (items, absolute_children) = self.collect_flex_items(node, container_style);
        let mut used = explicit_content_height.unwrap_or(0.0);
        if !items.is_empty() {
            let area_template = &container_style.grid_template_areas;
            let area_rows_count = area_template.len();
            let area_cols_count = area_template.iter().map(Vec::len).max().unwrap_or(0);
            let mut tracks: Vec<GridTrack> = if container_style.grid_template_columns.is_empty() {
                if area_cols_count > 0 {
                    vec![GridTrack::Auto; area_cols_count]
                } else {
                    vec![GridTrack::Auto]
                }
            } else {
                container_style.grid_template_columns.clone()
            };
            let mut columns = tracks.len().max(area_cols_count).max(1);
            let column_gap = container_style.gap_column;
            let row_gap = container_style.gap_row;
            let area_bounds = |name: &str| -> Option<(usize, usize, usize, usize)> {
                let mut min_row = usize::MAX;
                let mut min_col = usize::MAX;
                let mut max_row = 0usize;
                let mut max_col = 0usize;
                for (row_index, row) in area_template.iter().enumerate() {
                    for (col_index, cell) in row.iter().enumerate() {
                        if cell == name {
                            min_row = min_row.min(row_index);
                            min_col = min_col.min(col_index);
                            max_row = max_row.max(row_index);
                            max_col = max_col.max(col_index);
                        }
                    }
                }
                if min_row == usize::MAX {
                    None
                } else {
                    Some((min_row, min_col, max_row - min_row + 1, max_col - min_col + 1))
                }
            };
            let mut item_spans: Vec<(usize, usize, Option<usize>, Option<usize>)> = Vec::with_capacity(items.len());
            for item in &items {
                let mut col_span = match (item.style.grid_column_start, item.style.grid_column_end) {
                    (Some(start), Some(end)) if end > start => (end - start) as usize,
                    _ => item.style.grid_column_span.max(1),
                };
                let mut row_span = match (item.style.grid_row_start, item.style.grid_row_end) {
                    (Some(start), Some(end)) if end > start => (end - start) as usize,
                    _ => item.style.grid_row_span.max(1),
                };
                let mut col_start = item.style.grid_column_start.and_then(|line| if line >= 1 { Some((line - 1) as usize) } else { None });
                let mut row_start = item.style.grid_row_start.and_then(|line| if line >= 1 { Some((line - 1) as usize) } else { None });
                if let Some(name) = &item.style.grid_area {
                    if let Some((row, col, rows, cols)) = area_bounds(name) {
                        row_start = Some(row);
                        col_start = Some(col);
                        row_span = rows;
                        col_span = cols;
                    }
                }
                item_spans.push((col_span, row_span, col_start, row_start));
            }
            for &(col_span, _, col_start, _) in &item_spans {
                columns = columns.max(col_span);
                if let Some(start) = col_start {
                    columns = columns.max(start + col_span);
                }
            }
            let column_flow = container_style.grid_auto_flow.starts_with("column");
            let dense = container_style.grid_auto_flow.contains("dense");
            let initial_columns = columns;
            let fit_limit = if column_flow { 64usize } else { columns };
            let mut occupied: HashSet<(usize, usize)> = HashSet::new();
            let mut placements: Vec<(usize, usize, usize, usize)> = vec![(0, 0, 1, 1); items.len()];
            let fits = |occupied: &HashSet<(usize, usize)>, row: usize, col: usize, row_span: usize, col_span: usize| -> bool {
                if col + col_span > fit_limit {
                    return false;
                }
                for dr in 0..row_span {
                    for dc in 0..col_span {
                        if occupied.contains(&(row + dr, col + dc)) {
                            return false;
                        }
                    }
                }
                true
            };
            let mark = |occupied: &mut HashSet<(usize, usize)>, row: usize, col: usize, row_span: usize, col_span: usize| {
                for dr in 0..row_span {
                    for dc in 0..col_span {
                        occupied.insert((row + dr, col + dc));
                    }
                }
            };
            // Definite row + column placements first (explicit overlap allowed).
            for index in 0..items.len() {
                let (col_span, row_span, col_start, row_start) = item_spans[index];
                if let (Some(col), Some(row)) = (col_start, row_start) {
                    placements[index] = (row, col, row_span, col_span);
                    mark(&mut occupied, row, col, row_span, col_span);
                }
            }
            // Definite row only.
            for index in 0..items.len() {
                let (col_span, row_span, col_start, row_start) = item_spans[index];
                if col_start.is_some() || row_start.is_none() {
                    continue;
                }
                let row = row_start.unwrap_or(0);
                let mut col = 0;
                while col + col_span <= fit_limit && !fits(&occupied, row, col, row_span, col_span) {
                    col += 1;
                }
                if col + col_span > fit_limit {
                    return Err(LayoutFailure::unsupported("grid item span exceeds explicit columns in lite".to_string()));
                }
                placements[index] = (row, col, row_span, col_span);
                mark(&mut occupied, row, col, row_span, col_span);
            }
            // Definite column only.
            for index in 0..items.len() {
                let (col_span, row_span, col_start, row_start) = item_spans[index];
                if col_start.is_none() || row_start.is_some() {
                    continue;
                }
                let col = col_start.unwrap_or(0);
                let mut row = 0;
                while !fits(&occupied, row, col, row_span, col_span) {
                    row += 1;
                }
                placements[index] = (row, col, row_span, col_span);
                mark(&mut occupied, row, col, row_span, col_span);
            }
            // Auto placement cursor.
            let mut cursor_row = 0usize;
            let mut cursor_col = 0usize;
            let boundary_rows = if column_flow {
                let mut boundary = container_style.grid_template_rows.len().max(area_rows_count).max(1);
                for &(_, row_span, _, row_start) in &item_spans {
                    boundary = boundary.max(row_span);
                    if let Some(row) = row_start {
                        boundary = boundary.max(row + row_span);
                    }
                }
                boundary
            } else {
                0
            };
            for index in 0..items.len() {
                let (col_span, row_span, col_start, row_start) = item_spans[index];
                if col_start.is_some() || row_start.is_some() {
                    continue;
                }
                if dense {
                    cursor_row = 0;
                    cursor_col = 0;
                }
                if column_flow {
                    loop {
                        if cursor_row + row_span > boundary_rows {
                            cursor_row = 0;
                            cursor_col += 1;
                        }
                        if cursor_col + col_span > 64 {
                            return Err(LayoutFailure::unsupported("grid item span exceeds supported columns in lite".to_string()));
                        }
                        if fits(&occupied, cursor_row, cursor_col, row_span, col_span) {
                            placements[index] = (cursor_row, cursor_col, row_span, col_span);
                            mark(&mut occupied, cursor_row, cursor_col, row_span, col_span);
                            cursor_row += row_span;
                            break;
                        }
                        cursor_row += 1;
                    }
                } else {
                    if col_span > columns {
                        return Err(LayoutFailure::unsupported("grid item span exceeds explicit columns in lite".to_string()));
                    }
                    loop {
                        if cursor_col + col_span > columns {
                            cursor_col = 0;
                            cursor_row += 1;
                        }
                        if fits(&occupied, cursor_row, cursor_col, row_span, col_span) {
                            placements[index] = (cursor_row, cursor_col, row_span, col_span);
                            mark(&mut occupied, cursor_row, cursor_col, row_span, col_span);
                            cursor_col += col_span;
                            break;
                        }
                        cursor_col += 1;
                    }
                }
            }
            let final_columns = placements
                .iter()
                .map(|(_, col, _, col_span)| col + col_span)
                .max()
                .unwrap_or(0);
            columns = initial_columns.max(final_columns);
            let base_tracks_len = tracks.len();
            while tracks.len() < columns {
                let index = tracks.len() - base_tracks_len;
                let track = if container_style.grid_auto_columns.is_empty() {
                    GridTrack::Auto
                } else {
                    container_style.grid_auto_columns[index % container_style.grid_auto_columns.len()].clone()
                };
                tracks.push(track);
            }
            let rows = placements
                .iter()
                .map(|(row, _, row_span, _)| row + row_span)
                .max()
                .unwrap_or(0)
                .max(area_rows_count)
                .max(1);
            let gaps_width = if columns > 1 { column_gap * (columns - 1) as f64 } else { 0.0 };
            let mut column_widths = vec![0.0f64; columns];
            let mut fixed_sum = 0.0;
            let mut flex_columns: Vec<(usize, f64, f64)> = Vec::new();
            let mut content_columns: Vec<(usize, f64, Option<f64>)> = Vec::new();
            for (index, track) in tracks.iter().enumerate() {
                match classify_grid_track(track, Some(content_width)) {
                    TrackSizing::Fixed(value) => {
                        column_widths[index] = value;
                        fixed_sum += value;
                    }
                    TrackSizing::Flex { weight, min } => flex_columns.push((index, weight, min)),
                    TrackSizing::Content { min, max } => content_columns.push((index, min, max)),
                }
            }
            if !content_columns.is_empty() {
                let mut intrinsic = vec![0.0f64; content_columns.len()];
                for (item_index, item) in items.iter().enumerate() {
                    let (_, col, _, col_span) = placements[item_index];
                    if col_span != 1 {
                        continue;
                    }
                    if let Some(position) = content_columns.iter().position(|&(index, _, _)| index == col) {
                        let (extras_w, _) = Self::flex_item_extras(item);
                        let (m_left, m_right, _, _) = Self::flex_item_margins(item);
                        intrinsic[position] = intrinsic[position]
                            .max(self.flex_intrinsic_content_width(item) + extras_w + m_left + m_right);
                    }
                }
                for (position, &(col, min, max)) in content_columns.iter().enumerate() {
                    let mut width = intrinsic[position].max(min);
                    if let Some(limit) = max {
                        width = width.min(limit.max(min));
                    }
                    column_widths[col] = width;
                    fixed_sum += width;
                }
            }
            let remaining = (content_width - gaps_width - fixed_sum).max(0.0);
            if !flex_columns.is_empty() {
                let total_fr: f64 = flex_columns.iter().map(|(_, weight, _)| *weight).sum();
                if total_fr > 0.0 {
                    for &(index, weight, min) in &flex_columns {
                        column_widths[index] = (remaining * (weight / total_fr)).max(min);
                    }
                } else {
                    for &(index, _, min) in &flex_columns {
                        column_widths[index] = min;
                    }
                }
            } else if !content_columns.is_empty() && remaining > 0.0 {
                let mut leftover = remaining;
                let mut active: Vec<usize> = (0..content_columns.len()).collect();
                for _ in 0..content_columns.len() + 2 {
                    if leftover <= 0.001 || active.is_empty() {
                        break;
                    }
                    let share = leftover / active.len() as f64;
                    let mut used = 0.0;
                    let mut next_active = Vec::new();
                    for &position in &active {
                        let (col, min, max) = content_columns[position];
                        let current = column_widths[col];
                        let cap = max.map(|limit| limit.max(min));
                        let add = match cap {
                            Some(limit) => (limit - current).max(0.0).min(share),
                            None => share,
                        };
                        if add > 0.0 {
                            column_widths[col] += add;
                            used += add;
                        }
                        if cap.map(|limit| column_widths[col] < limit - 0.001).unwrap_or(true) {
                            next_active.push(position);
                        }
                    }
                    if used <= 0.001 {
                        break;
                    }
                    leftover -= used;
                    active = next_active;
                }
            }
            struct GridCell {
                content_w: f64,
                outer_w: f64,
                content_h: Option<f64>,
                outer_h: f64,
                justify: String,
                align: String,
                margins: (f64, f64, f64, f64),
                extras_w: f64,
                extras_h: f64,
                col_span_width: f64,
            }
            let mut cells: Vec<GridCell> = Vec::with_capacity(items.len());
            for (item_index, item) in items.iter().enumerate() {
                let (_, col, _, col_span) = placements[item_index];
                let col_span_width = column_widths[col..(col + col_span).min(columns)].iter().sum::<f64>()
                    + column_gap * (col_span.saturating_sub(1)) as f64;
                let (extras_w, extras_h) = Self::flex_item_extras(item);
                let margins = Self::flex_item_margins(item);
                let justify = item.style.justify_self.as_deref().unwrap_or(container_style.justify_items.as_str()).to_string();
                let align = item.style.align_self.as_deref().unwrap_or(container_style.align_items.as_str()).to_string();
                let content_w = if let Some(explicit) = self.flex_item_content_width(item, content_width) {
                    explicit
                } else if justify == "stretch" {
                    ((col_span_width - margins.0 - margins.1).max(0.0) - extras_w).max(0.0)
                } else {
                    let mut width = self.flex_intrinsic_content_width(item);
                    if let Some(limit) = item.style.max_width.or_else(|| item.style.max_width_percent.map(|percent| content_width * percent / 100.0)) {
                        let border_box = item.style.box_sizing == "border-box";
                        let max_content = if border_box { (limit - extras_w).max(0.0) } else { limit.max(0.0) };
                        width = width.min(max_content);
                    }
                    width
                };
                let outer_w = content_w + extras_w;
                let explicit_h = self.flex_item_content_height(item);
                let outer_h = if let Some(height) = explicit_h {
                    height + extras_h
                } else {
                    self.measure_flex_item_height(item, content_w, None, viewport_width)?
                };
                cells.push(GridCell {
                    content_w,
                    outer_w,
                    content_h: explicit_h,
                    outer_h,
                    justify,
                    align,
                    margins,
                    extras_w,
                    extras_h,
                    col_span_width,
                });
            }
            let mut row_tracks: Vec<GridTrack> = container_style.grid_template_rows.clone();
            let base_rows_len = row_tracks.len();
            while row_tracks.len() < rows {
                let index = row_tracks.len() - base_rows_len;
                let track = if container_style.grid_auto_rows.is_empty() {
                    GridTrack::Auto
                } else {
                    container_style.grid_auto_rows[index % container_style.grid_auto_rows.len()].clone()
                };
                row_tracks.push(track);
            }
            row_tracks.truncate(rows);
            let mut row_heights = vec![0.0f64; rows];
            let mut row_content_based = vec![false; rows];
            let mut row_min = vec![0.0f64; rows];
            let mut row_max: Vec<Option<f64>> = vec![None; rows];
            let mut row_flex_tracks: Vec<(usize, f64, f64)> = Vec::new();
            for (index, track) in row_tracks.iter().enumerate() {
                match classify_grid_track(track, explicit_content_height) {
                    TrackSizing::Fixed(value) => {
                        row_heights[index] = value;
                    }
                    TrackSizing::Flex { weight, min } => {
                        row_content_based[index] = true;
                        row_min[index] = min;
                        row_flex_tracks.push((index, weight, min));
                    }
                    TrackSizing::Content { min, max } => {
                        row_content_based[index] = true;
                        row_min[index] = min;
                        row_max[index] = max;
                    }
                }
            }
            for (item_index, cell) in cells.iter().enumerate() {
                let (row, _, row_span, _) = placements[item_index];
                let margins_v = cell.margins.2 + cell.margins.3;
                if row_span == 1 && row_content_based[row] {
                    row_heights[row] = row_heights[row].max(cell.outer_h + margins_v);
                }
            }
            for index in 0..rows {
                if row_content_based[index] {
                    row_heights[index] = row_heights[index].max(row_min[index]);
                    if let Some(limit) = row_max[index] {
                        row_heights[index] = row_heights[index].min(limit.max(row_min[index]));
                    }
                }
            }
            for (item_index, cell) in cells.iter().enumerate() {
                let (row, _, row_span, _) = placements[item_index];
                if row_span > 1 {
                    let current: f64 = row_heights[row..(row + row_span).min(rows)].iter().sum::<f64>()
                        + row_gap * (row_span.saturating_sub(1)) as f64;
                    let needed = cell.outer_h + cell.margins.2 + cell.margins.3;
                    if current < needed {
                        let deficit = needed - current;
                        let adjustable: Vec<usize> = (row..(row + row_span).min(rows)).filter(|&index| row_content_based[index]).collect();
                        if !adjustable.is_empty() {
                            let share = deficit / adjustable.len() as f64;
                            for index in adjustable {
                                row_heights[index] += share;
                            }
                        } else if row + row_span <= rows {
                            row_heights[row + row_span - 1] += deficit;
                        }
                    }
                }
            }
            let gaps_height = if rows > 1 { row_gap * (rows - 1) as f64 } else { 0.0 };
            if let Some(height) = explicit_content_height {
                let base: f64 = row_heights.iter().sum::<f64>() + gaps_height;
                if !row_flex_tracks.is_empty() {
                    let remaining = (height - base).max(0.0);
                    let total_fr: f64 = row_flex_tracks.iter().map(|(_, weight, _)| *weight).sum();
                    if total_fr > 0.0 {
                        for &(index, weight, min) in &row_flex_tracks {
                            row_heights[index] = (row_heights[index] + remaining * (weight / total_fr)).max(min);
                        }
                    }
                } else if height > base && rows > 0 {
                    let mut leftover = height - base;
                    let mut active: Vec<usize> = (0..rows)
                        .filter(|&index| row_content_based[index] && row_max[index].map(|limit| row_heights[index] < limit.max(row_min[index])).unwrap_or(true))
                        .collect();
                    for _ in 0..rows + 2 {
                        if leftover <= 0.001 || active.is_empty() {
                            break;
                        }
                        let share = leftover / active.len() as f64;
                        let mut used = 0.0;
                        let mut next_active = Vec::new();
                        for &index in &active {
                            let cap = row_max[index].map(|limit| limit.max(row_min[index]));
                            let add = match cap {
                                Some(limit) => (limit - row_heights[index]).max(0.0).min(share),
                                None => share,
                            };
                            if add > 0.0 {
                                row_heights[index] += add;
                                used += add;
                            }
                            if cap.map(|limit| row_heights[index] < limit - 0.001).unwrap_or(true) {
                                next_active.push(index);
                            }
                        }
                        if used <= 0.001 {
                            break;
                        }
                        leftover -= used;
                        active = next_active;
                    }
                }
            }
            for (item_index, item) in items.iter().enumerate() {
                let (row, col, row_span, col_span) = placements[item_index];
                let cell = &cells[item_index];
                let col_offset: f64 = column_widths[..col].iter().sum::<f64>() + column_gap * col as f64;
                let row_offset: f64 = row_heights[..row].iter().sum::<f64>() + row_gap * row as f64;
                let span_height = row_heights[row..(row + row_span).min(rows)].iter().sum::<f64>()
                    + row_gap * (row_span.saturating_sub(1)) as f64;
                let x_offset = match cell.justify.as_str() {
                    "center" => cell.margins.0 + ((cell.col_span_width - cell.margins.0 - cell.margins.1 - cell.outer_w) / 2.0).max(0.0),
                    "flex-end" => cell.margins.0 + (cell.col_span_width - cell.margins.0 - cell.margins.1 - cell.outer_w).max(0.0),
                    _ => cell.margins.0,
                };
                let (content_h, outer_h) = if cell.align == "stretch" && cell.content_h.is_none() {
                    let content_h = (span_height - cell.margins.2 - cell.margins.3 - cell.extras_h).max(0.0);
                    (Some(content_h), content_h + cell.extras_h)
                } else {
                    (cell.content_h, cell.outer_h)
                };
                let y_offset = match cell.align.as_str() {
                    "center" => cell.margins.2 + ((span_height - cell.margins.2 - cell.margins.3 - outer_h) / 2.0).max(0.0),
                    "flex-end" => cell.margins.2 + (span_height - cell.margins.2 - cell.margins.3 - outer_h).max(0.0),
                    _ => cell.margins.2,
                };
                let x = content_x + col_offset + x_offset;
                let y = content_y + row_offset + y_offset;
                if item.is_text {
                    let parent = self.doc.node(item.node).and_then(|node| node.parent).unwrap_or(self.doc.root);
                    self.record_text(item.node, parent, &item.text, x, y, cell.content_w, content_h.unwrap_or(outer_h), true);
                } else {
                    self.place_flex_child(item, cell.content_w, content_h, x, y, viewport_width)?;
                }
                let _ = (cell.extras_w, col_span);
            }
            let total_height = row_heights.iter().sum::<f64>() + gaps_height;
            used = explicit_content_height.unwrap_or(total_height);
        }
        for child in absolute_children {
            let style = self.style(child).clone();
            self.layout_out_of_flow(child, &style, (content_x, content_y), viewport_width)?;
        }
        Ok(used)
    }

    fn layout_flex_column_wrap(
        &mut self,
        items: &[FlexItem],
        container_style: &ComputedStyle,
        content_x: f64,
        content_y: f64,
        content_width: f64,
        available_height: f64,
        viewport_width: f64,
    ) -> Result<f64, LayoutFailure> {
        struct WrapEntry {
            content_w: f64,
            outer_w: f64,
            base_h: f64,
            explicit_h: Option<f64>,
            align: String,
            margins: (f64, f64, f64, f64),
            extras_h: f64,
            has_explicit_width: bool,
        }
        let mut entries = Vec::with_capacity(items.len());
        for item in items {
            let (extras_w, extras_h) = Self::flex_item_extras(item);
            let margins = Self::flex_item_margins(item);
            let align = item.style.align_self.as_deref().unwrap_or(container_style.align_items.as_str()).to_string();
            let explicit_w = self.flex_item_content_width(item, content_width);
            let has_explicit_width = explicit_w.is_some();
            let content_w = if let Some(explicit) = explicit_w {
                explicit
            } else {
                let mut width = self.flex_intrinsic_content_width(item);
                if let Some(limit) = item.style.max_width.or_else(|| item.style.max_width_percent.map(|percent| content_width * percent / 100.0)) {
                    let border_box = item.style.box_sizing == "border-box";
                    let max_content = if border_box { (limit - extras_w).max(0.0) } else { limit.max(0.0) };
                    width = width.min(max_content);
                }
                width
            };
            let outer_w = content_w + extras_w;
            let explicit_h = self.flex_item_content_height(item);
            let base_h = if let Some(height) = explicit_h {
                height + extras_h
            } else {
                self.measure_flex_item_height(item, content_w, None, viewport_width)?
            };
            entries.push(WrapEntry { content_w, outer_w, base_h, explicit_h, align, margins, extras_h, has_explicit_width });
        }
        let gap_row = container_style.gap_row;
        let gap_column = container_style.gap_column;
        let mut columns: Vec<Vec<usize>> = Vec::new();
        let mut current = Vec::new();
        let mut current_height = 0.0;
        for (index, entry) in entries.iter().enumerate() {
            let slot = entry.base_h + entry.margins.2 + entry.margins.3;
            let extra = if current.is_empty() { 0.0 } else { gap_row };
            if !current.is_empty() && current_height + extra + slot > available_height + 0.01 {
                columns.push(std::mem::take(&mut current));
                current_height = 0.0;
            }
            let extra = if current.is_empty() { 0.0 } else { gap_row };
            current_height += extra + slot;
            current.push(index);
        }
        if !current.is_empty() {
            columns.push(current);
        }
        let mut col_x = 0.0;
        for line in &columns {
            let mut bases: Vec<f64> = line.iter().map(|&index| entries[index].base_h).collect();
            Self::flex_distribute_grow_shrink(items, line, &mut bases, available_height, gap_row, true);
            let mut col_width = 0.0f64;
            for &index in line {
                let entry = &entries[index];
                col_width = col_width.max(entry.outer_w + entry.margins.0 + entry.margins.1);
            }
            if content_width > 0.0 {
                col_width = col_width.min(content_width);
            }
            let gaps = if line.len() > 1 { gap_row * (line.len() - 1) as f64 } else { 0.0 };
            let used: f64 = line.iter().enumerate().map(|(position, &index)| {
                bases[position] + entries[index].margins.2 + entries[index].margins.3
            }).sum::<f64>() + gaps;
            let (start, extra_gap) = Self::flex_justify(&container_style.justify_content, available_height - used, line.len());
            let mut pos = start;
            for (position, &index) in line.iter().enumerate() {
                let item = &items[index];
                let entry = &entries[index];
                let outer_h = bases[position];
                let content_h = Some((outer_h - entry.extras_h).max(0.0));
                let (content_w, outer_w) = if entry.align == "stretch" && !entry.has_explicit_width {
                    let content_w = ((col_width - entry.margins.0 - entry.margins.1).max(0.0) - (entry.outer_w - entry.content_w)).max(0.0);
                    (content_w, content_w + (entry.outer_w - entry.content_w))
                } else {
                    (entry.content_w, entry.outer_w)
                };
                let x_offset = match entry.align.as_str() {
                    "center" => entry.margins.0 + ((col_width - entry.margins.0 - entry.margins.1 - outer_w) / 2.0).max(0.0),
                    "flex-end" => entry.margins.0 + (col_width - entry.margins.0 - entry.margins.1 - outer_w).max(0.0),
                    _ => entry.margins.0,
                };
                let x = content_x + col_x + x_offset;
                let y = content_y + pos + entry.margins.2;
                if item.is_text {
                    let parent = self.doc.node(item.node).and_then(|node| node.parent).unwrap_or(self.doc.root);
                    self.record_text(item.node, parent, &item.text, x, y, content_w, content_h.unwrap_or(outer_h), true);
                } else {
                    self.place_flex_child(item, content_w, content_h, x, y, viewport_width)?;
                }
                let _ = entry.explicit_h;
                let _ = entry.align;
                pos += outer_h + entry.margins.2 + entry.margins.3 + gap_row + extra_gap;
            }
            col_x += col_width + gap_column;
        }
        Ok(available_height)
    }

    fn table_rows(&self, node: usize) -> Vec<(usize, Vec<(usize, usize)>)> {
        let mut rows = Vec::new();
        let collect_row = |row_node: usize, out: &mut Vec<(usize, Vec<(usize, usize)>)>| {
            let cells = self
                .doc
                .element_children(row_node)
                .into_iter()
                .filter(|child| matches!(self.doc.tag_name(*child), Some("td" | "th")))
                .map(|cell| {
                    let span = self
                        .doc
                        .attr(cell, "colspan")
                        .and_then(|value| value.trim().parse::<usize>().ok())
                        .filter(|value| *value >= 1 && *value <= 64)
                        .unwrap_or(1);
                    (cell, span)
                })
                .collect::<Vec<_>>();
            if !cells.is_empty() {
                out.push((row_node, cells));
            }
        };
        let children = self.doc.node(node).map(|item| item.children.clone()).unwrap_or_default();
        for child in children {
            let Some(tag) = self.doc.tag_name(child) else { continue };
            match tag {
                "tr" => collect_row(child, &mut rows),
                "thead" | "tbody" | "tfoot" => {
                    for row in self.doc.element_children(child) {
                        if self.doc.tag_name(row) == Some("tr") {
                            collect_row(row, &mut rows);
                        }
                    }
                }
                _ => {}
            }
        }
        rows
    }

    fn table_intrinsic_columns(&self, node: usize) -> (Vec<f64>, f64) {
        let rows = self.table_rows(node);
        let mut columns = 0usize;
        for (_, cells) in &rows {
            columns = columns.max(cells.iter().map(|(_, span)| *span).sum());
        }
        let mut widths = vec![0.0f64; columns];
        let mut spanning_requirements: Vec<(usize, usize, f64)> = Vec::new();
        for (_, cells) in &rows {
            let mut col = 0usize;
            for &(cell, span) in cells {
                let style = self.style(cell).clone();
                let extras_w = style.padding_left + style.padding_right + 2.0 * style.border_width;
                let text = self.doc.text_content(cell);
                let intrinsic = if text.trim().is_empty() {
                    0.0
                } else {
                    text_width(text.trim(), style.font_size)
                };
                let outer = if let Some(width) = style.width {
                    if style.box_sizing == "border-box" {
                        width.max(0.0)
                    } else {
                        width.max(0.0) + extras_w
                    }
                } else {
                    intrinsic + extras_w
                };
                if span == 1 && col < columns {
                    widths[col] = widths[col].max(outer);
                } else if col + span <= columns {
                    spanning_requirements.push((col, span, outer));
                }
                col += span;
            }
        }
        for (col, span, needed) in spanning_requirements {
            let current: f64 = widths[col..col + span].iter().sum();
            if current < needed && span > 0 {
                let add = (needed - current) / span as f64;
                for width in &mut widths[col..col + span] {
                    *width += add;
                }
            }
        }
        let total = widths.iter().sum();
        (widths, total)
    }

    fn layout_table_container(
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
        if line.1 > 0.0 {
            cursor.1 += line.1.max(style.font_size * 1.2);
            cursor.0 = parent_x;
            *line = (0.0, 0.0);
        }
        let mut margin_left = style.margin_left;
        let margin_right = style.margin_right;
        let (mut column_widths, intrinsic_width) = self.table_intrinsic_columns(node);
        let explicit_width = style.width.or_else(|| style.width_percent.map(|percent| available_width * percent / 100.0));
        let max_content = style.max_width.or_else(|| style.max_width_percent.map(|percent| available_width * percent / 100.0)).map(|limit| if border_box { (limit - extras_w).max(0.0) } else { limit.max(0.0) });
        let mut content_width = match explicit_width {
            Some(width) if border_box => (width - extras_w).max(0.0),
            Some(width) => width.max(0.0),
            None => intrinsic_width.min((available_width - margin_left - margin_right - extras_w).max(0.0)),
        };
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
        let columns = column_widths.len();
        let intrinsic_sum: f64 = column_widths.iter().sum();
        if columns > 0 {
            if content_width > intrinsic_sum + 0.01 {
                let add = (content_width - intrinsic_sum) / columns as f64;
                for width in &mut column_widths {
                    *width += add;
                }
            } else if content_width < intrinsic_sum - 0.01 && intrinsic_sum > 0.0 {
                let scale = content_width / intrinsic_sum;
                for width in &mut column_widths {
                    *width *= scale;
                }
            }
        }
        let x = parent_x + margin_left;
        let y = cursor.1 + style.margin_top;
        let inner_x = x + border + style.padding_left;
        let inner_y = y + border + style.padding_top;
        let explicit_content_height = match style.height {
            Some(height) if border_box => Some((height - extras_h).max(0.0)),
            Some(height) => Some(height.max(0.0)),
            None => None,
        };
        let positioned = style.position != "static";
        if positioned {
            self.containing_blocks.push((x + border, y + border, (outer_width - 2.0 * border).max(0.0), explicit_content_height.unwrap_or(0.0)));
        }
        self.record_box(node, x, y, outer_width, style.height.unwrap_or(0.0), visible);
        let rows = self.table_rows(node);
        let mut row_y = inner_y;
        for (row_node, cells) in &rows {
            let row_style = self.style(*row_node).clone();
            if let Some(reason) = &row_style.unsupported {
                return Err(LayoutFailure::unsupported(reason.clone()));
            }
            let mut measured_cells: Vec<(usize, usize, usize, ComputedStyle, f64, f64, f64)> = Vec::new();
            let mut col_start = 0usize;
            let mut row_height = row_style.height.unwrap_or(0.0).max(0.0);
            for &(cell, span) in cells {
                let cell_style = self.style(cell).clone();
                if let Some(reason) = &cell_style.unsupported {
                    return Err(LayoutFailure::unsupported(reason.clone()));
                }
                let span_width: f64 = column_widths[col_start.min(columns)..(col_start + span).min(columns)].iter().sum();
                let extras_cell = cell_style.padding_left + cell_style.padding_right + 2.0 * cell_style.border_width;
                let content_w = (span_width - extras_cell).max(0.0);
                let probe = FlexItem { node: cell, is_text: false, text: String::new(), style: cell_style.clone() };
                let measured = self.measure_flex_item_height(&probe, content_w, None, viewport_width)?;
                row_height = row_height.max(measured);
                measured_cells.push((cell, span, col_start, cell_style, span_width, content_w, extras_cell));
                col_start += span;
            }
            let row_visible = visible && row_style.visibility != "hidden" && row_style.visibility != "collapse";
            self.record_box(*row_node, inner_x, row_y, content_width, row_height, row_visible);
            let mut col_x = inner_x;
            for (cell, _span, _col_start, cell_style, span_width, _content_w, _extras_cell) in &measured_cells {
                let extras_h = cell_style.padding_top + cell_style.padding_bottom + 2.0 * cell_style.border_width;
                let content_w = (*span_width - (cell_style.padding_left + cell_style.padding_right + 2.0 * cell_style.border_width)).max(0.0);
                let content_h = Some((row_height - extras_h).max(0.0));
                let probe = FlexItem { node: *cell, is_text: false, text: String::new(), style: cell_style.clone() };
                self.place_flex_child(&probe, content_w, content_h, col_x, row_y, viewport_width)?;
                col_x += span_width;
            }
            row_y += row_height;
        }
        let content_height = explicit_content_height.unwrap_or((row_y - inner_y).max(0.0));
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
        if positioned {
            self.containing_blocks.pop();
        }
        cursor.0 = parent_x;
        cursor.1 = y + height + style.margin_bottom;
        *line = (0.0, 0.0);
        self.apply_relative_offset(item_start, relative_dx, relative_dy);
        Ok(outer_width)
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
    let styles = compute_styles(doc);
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
            if matches!(tag, "canvas" | "video" | "audio" | "iframe" | "object" | "embed") {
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
    if let Some((revision, styles)) = doc.computed_style_cache.borrow().as_ref() {
        if *revision == doc.style_revision {
            return (**styles).clone();
        }
    }
    let sheet = StyleSheet::cached(doc);
    let styles = sheet.compute_tree(doc);
    doc.computed_style_cache
        .replace(Some((doc.style_revision, std::rc::Rc::new(styles.clone()))));
    styles
}
