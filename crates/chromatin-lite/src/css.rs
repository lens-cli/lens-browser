use std::collections::HashMap;

use crate::dom_arena::{DomDocument, NodeKind};

#[derive(Clone, Debug)]
pub enum GridTrack {
    Px(f64),
    Fr(f64),
    Percent(f64),
    Auto,
    MinMax {
        min: Box<GridTrack>,
        max: Box<GridTrack>,
    },
    FitContent(Box<GridTrack>),
}

#[derive(Clone, Debug, Default)]
pub struct ComputedStyle {
    pub display: String,
    pub visibility: String,
    pub position: String,
    pub color: String,
    pub background_color: String,
    pub width: Option<f64>,
    pub height: Option<f64>,
    pub width_percent: Option<f64>,
    pub max_width: Option<f64>,
    pub max_width_percent: Option<f64>,
    pub box_sizing: String,
    pub top: Option<f64>,
    pub right: Option<f64>,
    pub bottom: Option<f64>,
    pub left: Option<f64>,
    pub flex_direction: String,
    pub flex_wrap: String,
    pub justify_content: String,
    pub align_items: String,
    pub align_self: Option<String>,
    pub flex_grow: f64,
    pub flex_shrink: f64,
    pub flex_basis: Option<f64>,
    pub flex_basis_percent: Option<f64>,
    pub gap_row: f64,
    pub gap_column: f64,
    pub order: i32,
    pub grid_template_columns: Vec<GridTrack>,
    pub grid_template_rows: Vec<GridTrack>,
    pub grid_template_areas: Vec<Vec<String>>,
    pub grid_area: Option<String>,
    pub grid_auto_flow: String,
    pub grid_auto_rows: Vec<GridTrack>,
    pub grid_auto_columns: Vec<GridTrack>,
    pub grid_column_start: Option<i32>,
    pub grid_column_end: Option<i32>,
    pub grid_column_span: usize,
    pub grid_row_start: Option<i32>,
    pub grid_row_end: Option<i32>,
    pub grid_row_span: usize,
    pub justify_items: String,
    pub justify_self: Option<String>,
    pub margin_left_auto: bool,
    pub margin_right_auto: bool,
    pub margin_top: f64,
    pub margin_right: f64,
    pub margin_bottom: f64,
    pub margin_left: f64,
    pub padding_top: f64,
    pub padding_right: f64,
    pub padding_bottom: f64,
    pub padding_left: f64,
    pub border_width: f64,
    pub border_color: String,
    pub font_size: f64,
    pub font_weight: String,
    pub text_align: String,
    pub unsupported: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Rule {
    pub selectors: Vec<String>,
    pub declarations: Vec<(String, String, bool)>,
    pub order: usize,
}

#[derive(Clone, Debug, Default)]
pub struct StyleSheet {
    pub rules: Vec<Rule>,
}

fn parse_declarations(text: &str) -> Vec<(String, String, bool)> {
    let mut out = Vec::new();
    for part in text.split(';') {
        let Some((raw_name, raw_value)) = part.split_once(':') else { continue };
        let name = raw_name.trim().to_ascii_lowercase();
        let mut value = raw_value.trim().to_string();
        let mut important = false;
        if value.to_ascii_lowercase().ends_with("!important") {
            let len = value.len();
            value = value[..len - "!important".len()].trim().to_string();
            important = true;
        }
        if !name.is_empty() && !value.is_empty() {
            out.push((name, value, important));
        }
    }
    out
}

fn strip_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        match rest[start + 2..].find("*/") {
            Some(end) => rest = &rest[start + 2 + end + 2..],
            None => {
                rest = "";
                break;
            }
        }
    }
    out.push_str(rest);
    out
}

impl StyleSheet {
    pub fn parse(doc: &DomDocument) -> Self {
        let mut css_text = String::new();
        let mut stack = vec![doc.root];
        while let Some(id) = stack.pop() {
            let Some(node) = doc.node(id) else { continue };
            if let NodeKind::Element { tag, .. } = &node.kind {
                if tag == "style" {
                    css_text.push_str(&doc.text_content(id));
                    css_text.push('\n');
                }
            }
            for child in node.children.iter().rev() {
                stack.push(*child);
            }
        }
        for sheet in &doc.external_stylesheets {
            css_text.push_str(sheet);
            css_text.push('\n');
        }
        Self::parse_text(&css_text)
    }

    pub fn cached(doc: &DomDocument) -> std::rc::Rc<Self> {
        if let Some((revision, sheet)) = doc.stylesheet_cache.borrow().as_ref() {
            if *revision == doc.style_revision {
                return std::rc::Rc::clone(sheet);
            }
        }
        let sheet = std::rc::Rc::new(Self::parse(doc));
        doc.stylesheet_cache
            .replace(Some((doc.style_revision, std::rc::Rc::clone(&sheet))));
        sheet
    }

    pub fn parse_text(css: &str) -> Self {
        let mut sheet = StyleSheet::default();
        let cleaned = strip_comments(css);
        let css = cleaned.as_str();
        let mut chars = css.char_indices().peekable();
        let bytes = css.as_bytes();
        let mut index = 0usize;
        while index < bytes.len() {
            while index < bytes.len() && bytes[index].is_ascii_whitespace() {
                index += 1;
            }
            if index >= bytes.len() {
                break;
            }
            let Some(brace) = css[index..].find('{') else { break };
            let selector_text = css[index..index + brace].trim().to_string();
            index += brace + 1;
            let mut depth = 1i32;
            let mut end = index;
            while end < bytes.len() && depth > 0 {
                match bytes[end] {
                    b'{' => depth += 1,
                    b'}' => depth -= 1,
                    _ => {}
                }
                if depth == 0 {
                    break;
                }
                end += 1;
            }
            let body = if end <= bytes.len() { &css[index..end.min(css.len())] } else { "" };
            index = if end < bytes.len() { end + 1 } else { bytes.len() };
            if selector_text.starts_with('@') {
                continue;
            }
            let declarations = parse_declarations(body);
            if declarations.is_empty() {
                continue;
            }
            let selectors: Vec<String> = selector_text
                .split(',')
                .map(|part| part.trim().to_string())
                .filter(|part| !part.is_empty())
                .collect();
            if selectors.is_empty() {
                continue;
            }
            let order = sheet.rules.len();
            sheet.rules.push(Rule {
                selectors,
                declarations,
                order,
            });
        }
        let _ = chars.peek();
        sheet
    }

    pub fn inline_style(doc: &DomDocument, node: usize) -> Vec<(String, String, bool)> {
        doc.attr(node, "style")
            .map(parse_declarations)
            .unwrap_or_default()
    }

    pub fn compute(&self, doc: &DomDocument, node: usize, parent: Option<&ComputedStyle>, root_font_size: f64) -> ComputedStyle {
        let mut declarations: Vec<(u32, usize, String, String)> = Vec::new();
        for rule in &self.rules {
            let mut specificity = None;
            for selector in &rule.selectors {
                if matches_selector(doc, node, selector) {
                    let value = selector_specificity(selector);
                    specificity = Some(specificity.map_or(value, |current: (u32, u32, u32)| current.max(value)));
                }
            }
            if let Some((ids, classes, tags)) = specificity {
                let rank = ids * 1_000_000 + classes * 10_000 + tags;
                for (name, value, important) in &rule.declarations {
                    let rank = rank + if *important { 15_000_000 } else { 0 };
                    declarations.push((rank, rule.order, name.clone(), value.clone()));
                }
            }
        }
        let inline = Self::inline_style(doc, node);
        for (offset, (name, value, important)) in inline.into_iter().enumerate() {
            let rank = 10_000_000 + if important { 15_000_000 } else { 0 };
            declarations.push((rank, offset, name, value));
        }
        declarations.sort_by_key(|(rank, order, _, _)| (*rank, *order));
        let tag = doc.tag_name(node).unwrap_or("");
        let parent_font_size = parent.map(|value| value.font_size).unwrap_or(16.0);
        let ua_font_size = match tag {
            "h1" => parent_font_size * 2.0,
            "h2" => parent_font_size * 1.5,
            "h3" => parent_font_size * 1.17,
            "h4" => parent_font_size,
            "h5" => parent_font_size * 0.83,
            "h6" => parent_font_size * 0.67,
            "small" => parent_font_size * 0.83,
            "big" => parent_font_size * 1.2,
            _ => parent_font_size,
        };
        let bold_tag = matches!(tag, "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "b" | "strong" | "th");
        let ua_weight = if bold_tag {
            "700".to_string()
        } else {
            parent.map(|value| value.font_weight.clone()).unwrap_or_else(|| "400".to_string())
        };
        let inherited_font_size = parent.map(|value| value.font_size).unwrap_or(16.0);
        let mut resolved_font_size = ua_font_size;
        for (_, _, name, value) in &declarations {
            if name == "font-size" {
                if let Some(size) = parse_font_size(value, inherited_font_size, root_font_size) {
                    resolved_font_size = size;
                }
            }
        }
        let font_size = resolved_font_size;
        let len = |value: &str| parse_length(value, font_size, root_font_size);
        let (ua_mt, ua_mr, ua_mb, ua_ml, ua_pl) = match tag {
            "body" => (8.0, 8.0, 8.0, 8.0, 0.0),
            "p" => (ua_font_size, 0.0, ua_font_size, 0.0, 0.0),
            "h1" => {
                let m = ua_font_size * 0.67;
                (m, 0.0, m, 0.0, 0.0)
            }
            "h2" => {
                let m = ua_font_size * 0.83;
                (m, 0.0, m, 0.0, 0.0)
            }
            "h3" => {
                let m = ua_font_size;
                (m, 0.0, m, 0.0, 0.0)
            }
            "h4" => {
                let m = ua_font_size * 1.33;
                (m, 0.0, m, 0.0, 0.0)
            }
            "h5" => {
                let m = ua_font_size * 1.67;
                (m, 0.0, m, 0.0, 0.0)
            }
            "h6" => {
                let m = ua_font_size * 2.33;
                (m, 0.0, m, 0.0, 0.0)
            }
            "ul" | "ol" => (ua_font_size, 0.0, ua_font_size, 0.0, 40.0),
            _ => (0.0, 0.0, 0.0, 0.0, 0.0),
        };
        let mut style = ComputedStyle {
            display: default_display(doc, node),
            visibility: parent.map(|value| value.visibility.clone()).unwrap_or_else(|| "visible".to_string()),
            position: "static".to_string(),
            color: parent.map(|value| value.color.clone()).unwrap_or_else(|| "#000000".to_string()),
            background_color: "transparent".to_string(),
            width: None,
            height: None,
            width_percent: None,
            max_width: None,
            max_width_percent: None,
            box_sizing: "content-box".to_string(),
            top: None,
            right: None,
            bottom: None,
            left: None,
            flex_direction: "row".to_string(),
            flex_wrap: "nowrap".to_string(),
            justify_content: "flex-start".to_string(),
            align_items: "stretch".to_string(),
            align_self: None,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            flex_basis: None,
            flex_basis_percent: None,
            gap_row: 0.0,
            gap_column: 0.0,
            order: 0,
            grid_template_columns: Vec::new(),
            grid_template_rows: Vec::new(),
            grid_template_areas: Vec::new(),
            grid_area: None,
            grid_auto_flow: "row".to_string(),
            grid_auto_rows: Vec::new(),
            grid_auto_columns: Vec::new(),
            grid_column_start: None,
            grid_column_end: None,
            grid_column_span: 1,
            grid_row_start: None,
            grid_row_end: None,
            grid_row_span: 1,
            justify_items: "stretch".to_string(),
            justify_self: None,
            margin_left_auto: false,
            margin_right_auto: false,
            margin_top: ua_mt,
            margin_right: ua_mr,
            margin_bottom: ua_mb,
            margin_left: ua_ml,
            padding_top: 0.0,
            padding_right: 0.0,
            padding_bottom: 0.0,
            padding_left: ua_pl,
            border_width: 0.0,
            border_color: "#000000".to_string(),
            font_size,
            font_weight: ua_weight,
            text_align: parent.map(|value| value.text_align.clone()).unwrap_or_else(|| "left".to_string()),
            unsupported: None,
        };
        for (_, _, name, value) in declarations {
            let lower = value.to_ascii_lowercase();
            match name.as_str() {
                "display" => {
                    if lower == "inline-table" {
                        style.unsupported = Some(format!("unsupported display value: {lower}"));
                    }
                    style.display = lower;
                }
                "visibility" => style.visibility = lower,
                "position" => {
                    if lower == "sticky" {
                        style.unsupported = Some(format!("unsupported position value: {lower}"));
                    }
                    style.position = lower;
                }
                "color" => style.color = lower,
                "background" | "background-color" => {
                    if let Some(color) = extract_color(&lower) {
                        style.background_color = color;
                    } else if name == "background-color" {
                        style.background_color = lower;
                    }
                }
                "width" => {
                    style.width = len(&lower);
                    style.width_percent = if style.width.is_none() { parse_percent(&lower) } else { None };
                }
                "height" => style.height = len(&lower),
                "max-width" => {
                    style.max_width = len(&lower);
                    style.max_width_percent = if style.max_width.is_none() { parse_percent(&lower) } else { None };
                }
                "box-sizing" => {
                    if lower == "border-box" || lower == "content-box" {
                        style.box_sizing = lower;
                    }
                }
                "top" => style.top = len(&lower),
                "right" => style.right = len(&lower),
                "bottom" => style.bottom = len(&lower),
                "left" => style.left = len(&lower),
                "flex-direction" => match lower.as_str() {
                    "row" | "row-reverse" | "column" | "column-reverse" => style.flex_direction = lower,
                    _ => style.unsupported = Some(format!("unsupported flex-direction: {lower}")),
                },
                "flex-wrap" => match lower.as_str() {
                    "nowrap" | "wrap" => style.flex_wrap = lower,
                    _ => style.unsupported = Some(format!("unsupported flex-wrap: {lower}")),
                },
                "justify-content" => {
                    let normalized = match lower.as_str() {
                        "start" | "left" => "flex-start",
                        "end" | "right" => "flex-end",
                        other => other,
                    };
                    if matches!(normalized, "flex-start" | "flex-end" | "center" | "space-between" | "space-around" | "space-evenly") {
                        style.justify_content = normalized.to_string();
                    } else {
                        style.unsupported = Some(format!("unsupported justify-content: {lower}"));
                    }
                }
                "align-items" => {
                    let normalized = match lower.as_str() {
                        "start" => "flex-start",
                        "end" => "flex-end",
                        other => other,
                    };
                    if matches!(normalized, "stretch" | "flex-start" | "flex-end" | "center") {
                        style.align_items = normalized.to_string();
                    } else {
                        style.unsupported = Some(format!("unsupported align-items: {lower}"));
                    }
                }
                "align-self" => {
                    let normalized = match lower.as_str() {
                        "auto" => {
                            style.align_self = None;
                            ""
                        }
                        "start" => "flex-start",
                        "end" => "flex-end",
                        other => other,
                    };
                    if matches!(normalized, "stretch" | "flex-start" | "flex-end" | "center") {
                        style.align_self = Some(normalized.to_string());
                    } else if lower != "auto" {
                        style.unsupported = Some(format!("unsupported align-self: {lower}"));
                    }
                }
                "flex-grow" => style.flex_grow = lower.parse::<f64>().ok().filter(|value| *value >= 0.0).unwrap_or(0.0),
                "flex-shrink" => style.flex_shrink = lower.parse::<f64>().ok().filter(|value| *value >= 0.0).unwrap_or(1.0),
                "flex-basis" => match lower.as_str() {
                    "auto" | "content" => {
                        style.flex_basis = None;
                        style.flex_basis_percent = None;
                    }
                    _ => {
                        style.flex_basis = len(&lower);
                        style.flex_basis_percent = if style.flex_basis.is_none() { parse_percent(&lower) } else { None };
                    }
                },
                "flex" => {
                    let tokens: Vec<&str> = lower.split_whitespace().collect();
                    match tokens.as_slice() {
                        ["none"] => {
                            style.flex_grow = 0.0;
                            style.flex_shrink = 0.0;
                            style.flex_basis = None;
                            style.flex_basis_percent = None;
                        }
                        ["auto"] | ["initial"] => {
                            style.flex_grow = if tokens[0] == "auto" { 1.0 } else { 0.0 };
                            style.flex_shrink = 1.0;
                            style.flex_basis = None;
                            style.flex_basis_percent = None;
                        }
                        tokens if !tokens.is_empty() && tokens.len() <= 3 => {
                            let mut numbers = Vec::new();
                            let mut basis: Option<(Option<f64>, Option<f64>)> = None;
                            let mut valid = true;
                            for token in tokens {
                                if let Ok(number) = token.parse::<f64>() {
                                    if number >= 0.0 {
                                        numbers.push(number);
                                    } else {
                                        valid = false;
                                    }
                                } else if *token == "auto" || *token == "content" {
                                    basis = Some((None, None));
                                } else if let Some(px) = len(token) {
                                    basis = Some((Some(px), None));
                                } else if let Some(percent) = parse_percent(token) {
                                    basis = Some((None, Some(percent)));
                                } else {
                                    valid = false;
                                }
                            }
                            if valid {
                                if numbers.len() == 1 && tokens.len() == 1 {
                                    style.flex_grow = numbers[0];
                                    style.flex_shrink = 1.0;
                                    style.flex_basis = Some(0.0);
                                    style.flex_basis_percent = None;
                                } else {
                                    style.flex_grow = numbers.first().copied().unwrap_or(0.0);
                                    style.flex_shrink = numbers.get(1).copied().unwrap_or(1.0);
                                    if let Some((px, percent)) = basis {
                                        style.flex_basis = px;
                                        style.flex_basis_percent = percent;
                                    } else {
                                        style.flex_basis = Some(0.0);
                                        style.flex_basis_percent = None;
                                    }
                                }
                            } else {
                                style.unsupported = Some(format!("unsupported flex shorthand: {lower}"));
                            }
                        }
                        _ => style.unsupported = Some(format!("unsupported flex shorthand: {lower}")),
                    }
                }
                "gap" | "row-gap" | "column-gap" => {
                    let tokens: Vec<&str> = lower.split_whitespace().collect();
                    let parse_gap = |token: &str| -> Option<f64> {
                        if token == "normal" {
                            Some(0.0)
                        } else {
                            len(token)
                        }
                    };
                    match (name.as_str(), tokens.as_slice()) {
                        ("gap", [one]) => {
                            if let Some(value) = parse_gap(one) {
                                style.gap_row = value;
                                style.gap_column = value;
                            } else {
                                style.unsupported = Some(format!("unsupported gap: {lower}"));
                            }
                        }
                        ("gap", [row, column]) => {
                            if let (Some(row), Some(column)) = (parse_gap(row), parse_gap(column)) {
                                style.gap_row = row;
                                style.gap_column = column;
                            } else {
                                style.unsupported = Some(format!("unsupported gap: {lower}"));
                            }
                        }
                        ("row-gap", [one]) => {
                            if let Some(value) = parse_gap(one) {
                                style.gap_row = value;
                            } else {
                                style.unsupported = Some(format!("unsupported row-gap: {lower}"));
                            }
                        }
                        ("column-gap", [one]) => {
                            if let Some(value) = parse_gap(one) {
                                style.gap_column = value;
                            } else {
                                style.unsupported = Some(format!("unsupported column-gap: {lower}"));
                            }
                        }
                        _ => style.unsupported = Some(format!("unsupported {name}: {lower}")),
                    }
                }
                "order" => {
                    if let Ok(value) = lower.parse::<i32>() {
                        style.order = value;
                    } else {
                        style.unsupported = Some(format!("unsupported order: {lower}"));
                    }
                }
                "grid-template-columns" => {
                    if lower == "none" {
                        style.grid_template_columns.clear();
                    } else if let Some(tracks) = parse_grid_tracks(&lower, font_size, root_font_size) {
                        style.grid_template_columns = tracks;
                    } else {
                        style.unsupported = Some(format!("unsupported grid-template-columns: {lower}"));
                    }
                }
                "justify-items" => {
                    let normalized = match lower.as_str() {
                        "start" | "left" => "flex-start",
                        "end" | "right" => "flex-end",
                        other => other,
                    };
                    if matches!(normalized, "stretch" | "flex-start" | "flex-end" | "center") {
                        style.justify_items = normalized.to_string();
                    } else {
                        style.unsupported = Some(format!("unsupported justify-items: {lower}"));
                    }
                }
                "justify-self" => {
                    let normalized = match lower.as_str() {
                        "auto" => {
                            style.justify_self = None;
                            ""
                        }
                        "start" | "left" => "flex-start",
                        "end" | "right" => "flex-end",
                        other => other,
                    };
                    if matches!(normalized, "stretch" | "flex-start" | "flex-end" | "center") {
                        style.justify_self = Some(normalized.to_string());
                    } else if lower != "auto" {
                        style.unsupported = Some(format!("unsupported justify-self: {lower}"));
                    }
                }
                "place-items" => {
                    let tokens: Vec<&str> = lower.split_whitespace().collect();
                    let parse_item_align = |token: &str| -> Option<&'static str> {
                        match token {
                            "start" => Some("flex-start"),
                            "end" => Some("flex-end"),
                            "stretch" => Some("stretch"),
                            "center" => Some("center"),
                            _ => None,
                        }
                    };
                    match tokens.as_slice() {
                        [one] => {
                            if let Some(value) = parse_item_align(one) {
                                style.align_items = value.to_string();
                                style.justify_items = value.to_string();
                            } else {
                                style.unsupported = Some(format!("unsupported place-items: {lower}"));
                            }
                        }
                        [align, justify] => {
                            if let (Some(align), Some(justify)) = (parse_item_align(align), parse_item_align(justify)) {
                                style.align_items = align.to_string();
                                style.justify_items = justify.to_string();
                            } else {
                                style.unsupported = Some(format!("unsupported place-items: {lower}"));
                            }
                        }
                        _ => style.unsupported = Some(format!("unsupported place-items: {lower}")),
                    }
                }
                "place-self" => {
                    let tokens: Vec<&str> = lower.split_whitespace().collect();
                    let parse_item_align = |token: &str| -> Option<&'static str> {
                        match token {
                            "start" => Some("flex-start"),
                            "end" => Some("flex-end"),
                            "stretch" => Some("stretch"),
                            "center" => Some("center"),
                            _ => None,
                        }
                    };
                    match tokens.as_slice() {
                        [one] => {
                            if let Some(value) = parse_item_align(one) {
                                style.align_self = Some(value.to_string());
                                style.justify_self = Some(value.to_string());
                            } else {
                                style.unsupported = Some(format!("unsupported place-self: {lower}"));
                            }
                        }
                        [align, justify] => {
                            if let (Some(align), Some(justify)) = (parse_item_align(align), parse_item_align(justify)) {
                                style.align_self = Some(align.to_string());
                                style.justify_self = Some(justify.to_string());
                            } else {
                                style.unsupported = Some(format!("unsupported place-self: {lower}"));
                            }
                        }
                        _ => style.unsupported = Some(format!("unsupported place-self: {lower}")),
                    }
                }
                "grid-template-rows" => {
                    if lower == "none" {
                        style.grid_template_rows.clear();
                    } else if let Some(tracks) = parse_grid_tracks(&lower, font_size, root_font_size) {
                        style.grid_template_rows = tracks;
                    } else {
                        style.unsupported = Some(format!("unsupported grid-template-rows: {lower}"));
                    }
                }
                "grid-template-areas" => {
                    if lower == "none" {
                        style.grid_template_areas.clear();
                    } else if let Some(areas) = parse_grid_area_templates(&value) {
                        style.grid_template_areas = areas;
                    } else {
                        style.unsupported = Some(format!("unsupported grid-template-areas: {lower}"));
                    }
                }
                "grid-area" => {
                    let trimmed = value.trim();
                    if trimmed.eq_ignore_ascii_case("auto") {
                        style.grid_area = None;
                    } else if trimmed.contains('/') {
                        if !apply_grid_area(trimmed, &mut style) {
                            style.unsupported = Some(format!("unsupported grid-area: {trimmed}"));
                        }
                    } else {
                        style.grid_area = Some(trimmed.to_string());
                    }
                }
                "grid-column" => {
                    if !apply_grid_placement(&lower, true, &mut style) {
                        style.unsupported = Some(format!("unsupported grid-column: {lower}"));
                    }
                }
                "grid-row" => {
                    if !apply_grid_placement(&lower, false, &mut style) {
                        style.unsupported = Some(format!("unsupported grid-row: {lower}"));
                    }
                }
                "grid-column-start" => match parse_grid_line_spec(&lower) {
                    Some(GridLineSpec::Auto) => style.grid_column_start = None,
                    Some(GridLineSpec::Line(line)) => style.grid_column_start = Some(line),
                    Some(GridLineSpec::Span(span)) => {
                        style.grid_column_start = None;
                        style.grid_column_span = span;
                    }
                    None => style.unsupported = Some(format!("unsupported grid-column-start: {lower}")),
                },
                "grid-column-end" => match parse_grid_line_spec(&lower) {
                    Some(GridLineSpec::Auto) => style.grid_column_end = None,
                    Some(GridLineSpec::Line(line)) => style.grid_column_end = Some(line),
                    Some(GridLineSpec::Span(span)) => style.grid_column_span = span,
                    None => style.unsupported = Some(format!("unsupported grid-column-end: {lower}")),
                },
                "grid-row-start" => match parse_grid_line_spec(&lower) {
                    Some(GridLineSpec::Auto) => style.grid_row_start = None,
                    Some(GridLineSpec::Line(line)) => style.grid_row_start = Some(line),
                    Some(GridLineSpec::Span(span)) => {
                        style.grid_row_start = None;
                        style.grid_row_span = span;
                    }
                    None => style.unsupported = Some(format!("unsupported grid-row-start: {lower}")),
                },
                "grid-row-end" => match parse_grid_line_spec(&lower) {
                    Some(GridLineSpec::Auto) => style.grid_row_end = None,
                    Some(GridLineSpec::Line(line)) => style.grid_row_end = Some(line),
                    Some(GridLineSpec::Span(span)) => style.grid_row_span = span,
                    None => style.unsupported = Some(format!("unsupported grid-row-end: {lower}")),
                },
                "grid-auto-flow" => {
                    let tokens: Vec<&str> = lower.split_whitespace().collect();
                    match tokens.as_slice() {
                        ["row"] => style.grid_auto_flow = "row".to_string(),
                        ["column"] => style.grid_auto_flow = "column".to_string(),
                        ["row", "dense"] => style.grid_auto_flow = "row dense".to_string(),
                        ["column", "dense"] => style.grid_auto_flow = "column dense".to_string(),
                        _ => style.unsupported = Some(format!("unsupported grid-auto-flow: {lower}")),
                    }
                }
                "grid-auto-rows" => {
                    if lower == "none" {
                        style.grid_auto_rows.clear();
                    } else if let Some(tracks) = parse_grid_tracks(&lower, font_size, root_font_size) {
                        style.grid_auto_rows = tracks;
                    } else {
                        style.unsupported = Some(format!("unsupported grid-auto-rows: {lower}"));
                    }
                }
                "grid-auto-columns" => {
                    if lower == "none" {
                        style.grid_auto_columns.clear();
                    } else if let Some(tracks) = parse_grid_tracks(&lower, font_size, root_font_size) {
                        style.grid_auto_columns = tracks;
                    } else {
                        style.unsupported = Some(format!("unsupported grid-auto-columns: {lower}"));
                    }
                }
                "margin" => {
                    let [top, right, bottom, left] = box_tokens(&lower);
                    style.margin_top = len(&top).unwrap_or(0.0);
                    style.margin_right = len(&right).unwrap_or(0.0);
                    style.margin_bottom = len(&bottom).unwrap_or(0.0);
                    style.margin_left = len(&left).unwrap_or(0.0);
                    style.margin_left_auto = left == "auto";
                    style.margin_right_auto = right == "auto";
                }
                "margin-top" => style.margin_top = len(&lower).unwrap_or(0.0),
                "margin-right" => {
                    style.margin_right_auto = lower == "auto";
                    style.margin_right = len(&lower).unwrap_or(0.0);
                }
                "margin-bottom" => style.margin_bottom = len(&lower).unwrap_or(0.0),
                "margin-left" => {
                    style.margin_left_auto = lower == "auto";
                    style.margin_left = len(&lower).unwrap_or(0.0);
                }
                "padding" => {
                    let [top, right, bottom, left] = box_tokens(&lower);
                    style.padding_top = len(&top).unwrap_or(0.0);
                    style.padding_right = len(&right).unwrap_or(0.0);
                    style.padding_bottom = len(&bottom).unwrap_or(0.0);
                    style.padding_left = len(&left).unwrap_or(0.0);
                }
                "padding-top" => style.padding_top = len(&lower).unwrap_or(0.0),
                "padding-right" => style.padding_right = len(&lower).unwrap_or(0.0),
                "padding-bottom" => style.padding_bottom = len(&lower).unwrap_or(0.0),
                "padding-left" => style.padding_left = len(&lower).unwrap_or(0.0),
                "border" | "border-width" => {
                    style.border_width = lower.split_whitespace().find_map(|token| len(token)).unwrap_or(0.0);
                    if let Some(color) = extract_color(&lower) {
                        style.border_color = color;
                    }
                }
                "border-color" => {
                    if let Some(color) = extract_color(&lower) {
                        style.border_color = color;
                    }
                }
                "font-size" => {}
                "font-weight" => style.font_weight = lower,
                "text-align" => style.text_align = lower,
                "transform" | "float" | "animation" | "transition" => {
                    style.unsupported = Some(format!("unsupported CSS property: {name}"));
                }
                _ => {}
            }
        }
        if doc.has_attr(node, "hidden") {
            style.display = "none".to_string();
        }
        style
    }

    pub fn compute_tree(&self, doc: &DomDocument) -> HashMap<usize, ComputedStyle> {
        let mut map = HashMap::new();
        fn walk(sheet: &StyleSheet, doc: &DomDocument, node: usize, parent: Option<&ComputedStyle>, root_font_size: f64, map: &mut HashMap<usize, ComputedStyle>) {
            let style = sheet.compute(doc, node, parent, root_font_size);
            let next_root = if doc.tag_name(node) == Some("html") { style.font_size } else { root_font_size };
            map.insert(node, style.clone());
            if let Some(children) = doc.node(node).map(|item| item.children.clone()) {
                for child in children {
                    if matches!(doc.node(child).map(|item| &item.kind), Some(NodeKind::Element { .. })) {
                        walk(sheet, doc, child, Some(&style), next_root, map);
                    }
                }
            }
        }
        walk(self, doc, doc.root, None, 16.0, &mut map);
        map
    }
}

fn default_display(doc: &DomDocument, node: usize) -> String {
    let tag = doc.tag_name(node).unwrap_or("");
    match tag {
        "script" | "style" | "head" | "meta" | "link" | "title" | "template" | "noscript" | "input" | "img" | "picture" | "br" => {
            "inline".to_string()
        }
        "source" | "track" | "param" | "colgroup" | "col" => "none".to_string(),
        "table" => "table".to_string(),
        "thead" | "tbody" | "tfoot" => "table-row-group".to_string(),
        "tr" => "table-row".to_string(),
        "td" | "th" => "table-cell".to_string(),
        "button" | "select" | "textarea" => "inline-block".to_string(),
        "span" | "a" | "strong" | "em" | "b" | "i" | "small" | "code" | "label" | "option" | "canvas" | "svg" => "inline".to_string(),
        _ => "block".to_string(),
    }
}

pub fn parse_px(value: &str) -> Option<f64> {
    let trimmed = value.trim();
    if let Some(number) = trimmed.strip_suffix("px") {
        return number.trim().parse::<f64>().ok();
    }
    if trimmed == "0" {
        return Some(0.0);
    }
    None
}

fn split_css_tokens(value: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut depth = 0i32;
    for ch in value.chars() {
        match ch {
            '(' => {
                depth += 1;
                current.push(ch);
            }
            ')' => {
                depth -= 1;
                current.push(ch);
            }
            ch if ch.is_whitespace() && depth == 0 => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(ch),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn parse_grid_basic(token: &str, font_size: f64, root_font_size: f64) -> Option<GridTrack> {
    let token = token.trim().to_ascii_lowercase();
    if token == "auto" {
        return Some(GridTrack::Auto);
    }
    if let Some(number) = token.strip_suffix("fr") {
        return number.trim().parse::<f64>().ok().filter(|value| *value >= 0.0).map(GridTrack::Fr);
    }
    if let Some(percent) = parse_percent(&token) {
        return Some(GridTrack::Percent(percent.max(0.0)));
    }
    parse_length(&token, font_size, root_font_size).map(GridTrack::Px)
}

fn parse_grid_track(token: &str, font_size: f64, root_font_size: f64) -> Option<GridTrack> {
    let token = token.trim().to_ascii_lowercase();
    if let Some(inner) = token.strip_prefix("minmax(").and_then(|rest| rest.strip_suffix(')')) {
        let (min_token, max_token) = inner.split_once(',')?;
        let min = parse_grid_basic(min_token, font_size, root_font_size)?;
        let max = parse_grid_basic(max_token, font_size, root_font_size)?;
        if matches!(min, GridTrack::Fr(_) | GridTrack::MinMax { .. } | GridTrack::FitContent(_)) {
            return None;
        }
        if matches!(max, GridTrack::MinMax { .. } | GridTrack::FitContent(_)) {
            return None;
        }
        return Some(GridTrack::MinMax {
            min: Box::new(min),
            max: Box::new(max),
        });
    }
    if let Some(inner) = token.strip_prefix("fit-content(").and_then(|rest| rest.strip_suffix(')')) {
        let limit = parse_grid_basic(inner, font_size, root_font_size)?;
        if !matches!(limit, GridTrack::Px(_) | GridTrack::Percent(_) | GridTrack::Auto) {
            return None;
        }
        return Some(GridTrack::FitContent(Box::new(limit)));
    }
    parse_grid_basic(&token, font_size, root_font_size)
}

enum GridLineSpec {
    Auto,
    Line(i32),
    Span(usize),
}

fn parse_grid_line_spec(token: &str) -> Option<GridLineSpec> {
    let tokens: Vec<&str> = token.split_whitespace().collect();
    match tokens.as_slice() {
        ["auto"] => Some(GridLineSpec::Auto),
        ["span", number] => number.parse::<usize>().ok().filter(|value| *value >= 1 && *value <= 64).map(GridLineSpec::Span),
        [number] => number.parse::<i32>().ok().filter(|value| *value > 0).map(GridLineSpec::Line),
        _ => None,
    }
}

fn apply_grid_placement(value: &str, column: bool, style: &mut ComputedStyle) -> bool {
    let parts: Vec<&str> = value.split('/').map(str::trim).collect();
    let (start, end, span) = match parts.as_slice() {
        [single] => match parse_grid_line_spec(single) {
            Some(GridLineSpec::Auto) => (None, None, 1),
            Some(GridLineSpec::Line(line)) => (Some(line), None, 1),
            Some(GridLineSpec::Span(span)) => (None, None, span),
            None => return false,
        },
        [first, second] => match (parse_grid_line_spec(first), parse_grid_line_spec(second)) {
            (Some(GridLineSpec::Line(start)), Some(GridLineSpec::Line(end))) if end > start => {
                (Some(start), Some(end), (end - start) as usize)
            }
            (Some(GridLineSpec::Line(start)), Some(GridLineSpec::Span(span))) => (Some(start), None, span),
            (Some(GridLineSpec::Auto), Some(GridLineSpec::Span(span))) => (None, None, span),
            (Some(GridLineSpec::Line(start)), Some(GridLineSpec::Auto)) => (Some(start), None, 1),
            _ => return false,
        },
        _ => return false,
    };
    if column {
        style.grid_column_start = start;
        style.grid_column_end = end;
        style.grid_column_span = span;
    } else {
        style.grid_row_start = start;
        style.grid_row_end = end;
        style.grid_row_span = span;
    }
    true
}

fn parse_grid_area_templates(value: &str) -> Option<Vec<Vec<String>>> {
    let mut rows = Vec::new();
    let mut chars = value.chars().peekable();
    loop {
        while let Some(ch) = chars.peek().copied() {
            if ch.is_whitespace() {
                chars.next();
            } else {
                break;
            }
        }
        let Some(quote) = chars.peek().copied() else { break };
        if quote != '"' && quote != '\'' {
            return None;
        }
        chars.next();
        let mut text = String::new();
        loop {
            let ch = chars.next()?;
            if ch == '\\' {
                text.push(chars.next()?);
            } else if ch == quote {
                break;
            } else {
                text.push(ch);
            }
        }
        let cells: Vec<String> = text
            .split_whitespace()
            .map(|cell| if cell.chars().all(|ch| ch == '.') { String::new() } else { cell.to_string() })
            .collect();
        if cells.is_empty() {
            return None;
        }
        rows.push(cells);
    }
    if rows.is_empty() {
        return None;
    }
    let columns = rows[0].len();
    if rows.iter().any(|row| row.len() != columns) {
        return None;
    }
    Some(rows)
}

fn apply_grid_area(value: &str, style: &mut ComputedStyle) -> bool {
    let parts: Vec<&str> = value.split('/').map(str::trim).collect();
    if parts.len() != 4 {
        return false;
    }
    let specs: Vec<GridLineSpec> = match parts.iter().map(|part| parse_grid_line_spec(&part.to_ascii_lowercase())).collect::<Option<Vec<_>>>() {
        Some(specs) => specs,
        None => return false,
    };
    let line_or_none = |spec: &GridLineSpec| -> Option<Option<i32>> {
        match spec {
            GridLineSpec::Auto => Some(None),
            GridLineSpec::Line(line) => Some(Some(*line)),
            GridLineSpec::Span(_) => None,
        }
    };
    let row_start = match line_or_none(&specs[0]) { Some(value) => value, None => return false };
    let col_start = match line_or_none(&specs[1]) { Some(value) => value, None => return false };
    let row_end = match line_or_none(&specs[2]) { Some(value) => value, None => return false };
    let col_end = match line_or_none(&specs[3]) { Some(value) => value, None => return false };
    style.grid_row_start = row_start;
    style.grid_row_end = row_end;
    style.grid_row_span = match (row_start, row_end) {
        (Some(start), Some(end)) if end > start => (end - start) as usize,
        _ => 1,
    };
    style.grid_column_start = col_start;
    style.grid_column_end = col_end;
    style.grid_column_span = match (col_start, col_end) {
        (Some(start), Some(end)) if end > start => (end - start) as usize,
        _ => 1,
    };
    style.grid_area = None;
    true
}

fn parse_grid_tracks(value: &str, font_size: f64, root_font_size: f64) -> Option<Vec<GridTrack>> {
    let mut tracks = Vec::new();
    for token in split_css_tokens(value) {
        if let Some(inner) = token.strip_prefix("repeat(").and_then(|rest| rest.strip_suffix(')')) {
            let (count, track) = inner.split_once(',')?;
            let count = count.trim().parse::<usize>().ok()?;
            if count == 0 || count > 64 {
                return None;
            }
            let track = parse_grid_track(track.trim(), font_size, root_font_size)?;
            for _ in 0..count {
                tracks.push(track.clone());
            }
        } else {
            tracks.push(parse_grid_track(&token, font_size, root_font_size)?);
        }
        if tracks.len() > 64 {
            return None;
        }
    }
    if tracks.is_empty() { None } else { Some(tracks) }
}

pub fn parse_length(value: &str, font_size: f64, root_font_size: f64) -> Option<f64> {
    let trimmed = value.trim().to_ascii_lowercase();
    if let Some(px) = parse_px(&trimmed) {
        return Some(px);
    }
    if let Some(number) = trimmed.strip_suffix("rem") {
        return number.trim().parse::<f64>().ok().map(|value| value * root_font_size);
    }
    if let Some(number) = trimmed.strip_suffix("em") {
        return number.trim().parse::<f64>().ok().map(|value| value * font_size);
    }
    None
}

fn parse_font_size(value: &str, parent_font_size: f64, root_font_size: f64) -> Option<f64> {
    let lower = value.trim().to_ascii_lowercase();
    if let Some(percent) = parse_percent(&lower) {
        return Some((parent_font_size * percent / 100.0).max(0.0));
    }
    if let Some(px) = parse_px(&lower) {
        return Some(px.max(0.0));
    }
    if let Some(number) = lower.strip_suffix("rem") {
        return number.trim().parse::<f64>().ok().map(|value| (value * root_font_size).max(0.0));
    }
    if let Some(number) = lower.strip_suffix("em") {
        return number.trim().parse::<f64>().ok().map(|value| (value * parent_font_size).max(0.0));
    }
    match lower.as_str() {
        "xx-small" => Some(parent_font_size * 0.6),
        "x-small" => Some(parent_font_size * 0.75),
        "small" => Some(parent_font_size * 0.89),
        "medium" => Some(parent_font_size),
        "large" => Some(parent_font_size * 1.2),
        "x-large" => Some(parent_font_size * 1.5),
        "xx-large" => Some(parent_font_size * 2.0),
        _ => None,
    }
}

fn box_tokens(value: &str) -> [String; 4] {
    let tokens: Vec<&str> = value.split_whitespace().collect();
    let [top, right, bottom, left] = match tokens.as_slice() {
        [] => ["0", "0", "0", "0"],
        [all] => [*all, *all, *all, *all],
        [vertical, horizontal] => [*vertical, *horizontal, *vertical, *horizontal],
        [top, horizontal, bottom] => [*top, *horizontal, *bottom, *horizontal],
        [top, right, bottom, left, ..] => [*top, *right, *bottom, *left],
    };
    [top.to_string(), right.to_string(), bottom.to_string(), left.to_string()]
}

pub fn parse_percent(value: &str) -> Option<f64> {
    value.trim().strip_suffix('%')?.trim().parse::<f64>().ok()
}

pub fn length_css(px: Option<f64>, percent: Option<f64>) -> String {
    if let Some(value) = px {
        format!("{value}px")
    } else if let Some(value) = percent {
        format!("{value}%")
    } else {
        "auto".to_string()
    }
}

pub fn extract_color(value: &str) -> Option<String> {
    for token in value.split_whitespace() {
        if token.starts_with('#') && (token.len() == 4 || token.len() == 7) {
            return Some(token.to_string());
        }
        if token.starts_with("rgb(") || token.starts_with("rgba(") {
            return Some(token.to_string());
        }
        if matches!(
            token,
            "black" | "white" | "red" | "green" | "blue" | "yellow" | "gray" | "grey" | "orange" | "purple" | "transparent"
        ) {
            return Some(token.to_string());
        }
    }
    None
}

pub fn parse_color(value: &str) -> Option<(u8, u8, u8, u8)> {
    let value = value.trim().to_ascii_lowercase();
    if value == "transparent" || value.is_empty() {
        return Some((0, 0, 0, 0));
    }
    if let Some(hex) = value.strip_prefix('#') {
        if hex.len() == 3 {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
            let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
            return Some((r, g, b, 255));
        }
        if hex.len() == 6 {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            return Some((r, g, b, 255));
        }
    }
    if value.starts_with("rgb(") || value.starts_with("rgba(") {
        let inner = value
            .trim_start_matches("rgba(")
            .trim_start_matches("rgb(")
            .trim_end_matches(')');
        let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
        if parts.len() >= 3 {
            let r = parts[0].parse::<u8>().ok()?;
            let g = parts[1].parse::<u8>().ok()?;
            let b = parts[2].parse::<u8>().ok()?;
            let a = if parts.len() >= 4 {
                let alpha = parts[3].parse::<f64>().ok()?;
                (alpha.clamp(0.0, 1.0) * 255.0).round() as u8
            } else {
                255
            };
            return Some((r, g, b, a));
        }
    }
    match value.as_str() {
        "black" => Some((0, 0, 0, 255)),
        "white" => Some((255, 255, 255, 255)),
        "red" => Some((255, 0, 0, 255)),
        "green" => Some((0, 128, 0, 255)),
        "blue" => Some((0, 0, 255, 255)),
        "yellow" => Some((255, 255, 0, 255)),
        "gray" | "grey" => Some((128, 128, 128, 255)),
        "orange" => Some((255, 165, 0, 255)),
        "purple" => Some((128, 0, 128, 255)),
        _ => None,
    }
}

fn split_top_level(selector: &str, delimiter: char) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut depth = 0i32;
    for ch in selector.chars() {
        match ch {
            '(' | '[' => {
                depth += 1;
                current.push(ch);
            }
            ')' | ']' => {
                depth -= 1;
                current.push(ch);
            }
            _ if ch == delimiter && depth == 0 => {
                parts.push(current.trim().to_string());
                current.clear();
            }
            _ => current.push(ch),
        }
    }
    parts.push(current.trim().to_string());
    parts.retain(|part| !part.is_empty());
    parts
}

fn selector_specificity(selector: &str) -> (u32, u32, u32) {
    let mut ids = 0u32;
    let mut classes = 0u32;
    let mut tags = 0u32;
    for token in selector.split(|ch: char| ch.is_whitespace() || ch == '>' || ch == '+' || ch == '~') {
        if token.is_empty() {
            continue;
        }
        let mut rest = token;
        while !rest.is_empty() {
            if let Some(after_hash) = rest.strip_prefix('#') {
                let end = after_hash.find(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_' && ch != '-').unwrap_or(after_hash.len());
                ids += 1;
                rest = &after_hash[end..];
            } else if let Some(after_dot) = rest.strip_prefix('.') {
                let end = after_dot.find(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_' && ch != '-').unwrap_or(after_dot.len());
                classes += 1;
                rest = &after_dot[end..];
            } else if rest.starts_with('[') {
                if let Some(end) = rest.find(']') {
                    classes += 1;
                    rest = &rest[end + 1..];
                } else {
                    break;
                }
            } else if rest.starts_with(':') {
                let end = rest[1..]
                    .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '(' || ch == ')'))
                    .map(|index| index + 1)
                    .unwrap_or(rest.len());
                classes += 1;
                rest = &rest[end..];
            } else if rest.starts_with('*') {
                rest = &rest[1..];
            } else {
                let end = rest.find(|ch: char| !ch.is_ascii_alphanumeric() && ch != '-' && ch != '_').unwrap_or(rest.len());
                if end > 0 {
                    tags += 1;
                    rest = &rest[end..];
                } else {
                    rest = &rest[1..];
                }
            }
        }
    }
    (ids, classes, tags)
}

fn match_compound(doc: &DomDocument, node: usize, compound: &str) -> bool {
    let Some(dom_node) = doc.node(node) else { return false };
    let NodeKind::Element { tag, attrs } = &dom_node.kind else { return false };
    if compound.is_empty() || compound == "*" {
        return true;
    }
    let mut rest = compound;
    let mut saw_token = false;
    while !rest.is_empty() {
        if let Some(after_hash) = rest.strip_prefix('#') {
            let end = after_hash.find(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_' && ch != '-').unwrap_or(after_hash.len());
            let id = &after_hash[..end];
            if attrs.iter().any(|(name, _)| name == "id") {
                if attrs.iter().find(|(name, _)| name == "id").map(|(_, value)| value.as_str()) != Some(id) {
                    return false;
                }
            } else {
                return false;
            }
            saw_token = true;
            rest = &after_hash[end..];
        } else if let Some(after_dot) = rest.strip_prefix('.') {
            let end = after_dot.find(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_' && ch != '-').unwrap_or(after_dot.len());
            let class = &after_dot[..end];
            let classes = attrs
                .iter()
                .find(|(name, _)| name == "class")
                .map(|(_, value)| value.split_whitespace().any(|item| item == class))
                .unwrap_or(false);
            if !classes {
                return false;
            }
            saw_token = true;
            rest = &after_dot[end..];
        } else if rest.starts_with('[') {
            let Some(end) = rest.find(']') else { return false };
            let inner = &rest[1..end];
            let (name, value) = match inner.split_once('=') {
                Some((name, value)) => (name.trim(), Some(value.trim().trim_matches('"').trim_matches('\''))),
                None => (inner.trim(), None),
            };
            let found = attrs.iter().find(|(attr_name, _)| attr_name == &name.to_ascii_lowercase());
            match (found, value) {
                (None, _) => return false,
                (Some(_), None) => {}
                (Some((_, actual)), Some(value)) => {
                    if actual != value {
                        return false;
                    }
                }
            }
            saw_token = true;
            rest = &rest[end + 1..];
        } else if rest.starts_with(':') {
            let end = rest[1..]
                .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '(' || ch == ')'))
                .map(|index| index + 1)
                .unwrap_or(rest.len());
            let pseudo = &rest[1..end];
            let matched = match pseudo {
                "first-child" => doc
                    .node(node)
                    .and_then(|item| item.parent)
                    .and_then(|parent| doc.element_children(parent).first().copied())
                    == Some(node),
                "last-child" => doc
                    .node(node)
                    .and_then(|item| item.parent)
                    .and_then(|parent| doc.element_children(parent).last().copied())
                    == Some(node),
                _ => false,
            };
            if !matched {
                return false;
            }
            saw_token = true;
            rest = &rest[end..];
        } else if rest.starts_with('*') {
            saw_token = true;
            rest = &rest[1..];
        } else {
            let end = rest.find(|ch: char| !ch.is_ascii_alphanumeric() && ch != '-' && ch != '_').unwrap_or(rest.len());
            if end == 0 {
                return false;
            }
            let wanted = &rest[..end];
            if !wanted.eq_ignore_ascii_case(tag) {
                return false;
            }
            saw_token = true;
            rest = &rest[end..];
        }
    }
    saw_token
}

pub fn matches_selector(doc: &DomDocument, node: usize, selector: &str) -> bool {
    for group in split_top_level(selector, ',') {
        if matches_selector_group(doc, node, &group) {
            return true;
        }
    }
    false
}

fn matches_selector_group(doc: &DomDocument, node: usize, selector: &str) -> bool {
    let mut compounds: Vec<String> = Vec::new();
    let mut combinators: Vec<char> = Vec::new();
    let mut current = String::new();
    let mut depth = 0i32;
    let mut pending_space = false;
    for ch in selector.trim().chars() {
        match ch {
            '[' | '(' => {
                depth += 1;
                current.push(ch);
            }
            ']' | ')' => {
                depth -= 1;
                current.push(ch);
            }
            '>' | '+' | '~' if depth == 0 => {
                if !current.is_empty() {
                    compounds.push(std::mem::take(&mut current));
                }
                combinators.push(ch);
                pending_space = false;
            }
            _ if ch.is_whitespace() && depth == 0 => {
                if !current.is_empty() {
                    compounds.push(std::mem::take(&mut current));
                    pending_space = true;
                }
            }
            _ => {
                if pending_space {
                    if !compounds.is_empty() && combinators.len() < compounds.len() {
                        combinators.push(' ');
                    }
                    pending_space = false;
                }
                current.push(ch);
            }
        }
    }
    if !current.is_empty() {
        compounds.push(current);
    }
    if compounds.is_empty() || combinators.len() + 1 != compounds.len() {
        return false;
    }
    if compounds.len() == 1 {
        return match_compound(doc, node, &compounds[0]);
    }
    fn match_from(doc: &DomDocument, node: usize, compounds: &[String], combinators: &[char], index: usize) -> bool {
        if !match_compound(doc, node, &compounds[index]) {
            return false;
        }
        if index == 0 {
            return true;
        }
        let combinator = combinators.get(index - 1).copied().unwrap_or(' ');
        match combinator {
            '>' => doc
                .node(node)
                .and_then(|item| item.parent)
                .map(|parent| match_from(doc, parent, compounds, combinators, index - 1))
                .unwrap_or(false),
            '+' => doc
                .previous_sibling(node)
                .filter(|sibling| matches!(doc.node(*sibling).map(|item| &item.kind), Some(NodeKind::Element { .. })))
                .map(|sibling| match_from(doc, sibling, compounds, combinators, index - 1))
                .unwrap_or(false),
            '~' => {
                let mut sibling = doc.previous_sibling(node);
                while let Some(current) = sibling {
                    if matches!(doc.node(current).map(|item| &item.kind), Some(NodeKind::Element { .. }))
                        && match_from(doc, current, compounds, combinators, index - 1)
                    {
                        return true;
                    }
                    sibling = doc.previous_sibling(current);
                }
                false
            }
            _ => {
                let mut ancestor = doc.node(node).and_then(|item| item.parent);
                while let Some(current) = ancestor {
                    if match_from(doc, current, compounds, combinators, index - 1) {
                        return true;
                    }
                    ancestor = doc.node(current).and_then(|item| item.parent);
                }
                false
            }
        }
    }
    match_from(doc, node, &compounds, &combinators, compounds.len() - 1)
}
