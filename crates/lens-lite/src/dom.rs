use std::collections::HashMap;

use serde_json::{Value, json};

use crate::css::{ComputedStyle, StyleSheet};
use crate::dom_arena::{DomDocument, NodeKind};

fn attr(doc: &DomDocument, node: usize, name: &str) -> Option<String> {
    doc.attr(node, name).map(str::to_string)
}

fn tag(doc: &DomDocument, node: usize) -> Option<String> {
    doc.tag_name(node).map(str::to_string)
}

fn node_text(doc: &DomDocument, node: usize) -> String {
    doc.text_content(node)
}

fn style_map(doc: &DomDocument) -> HashMap<usize, ComputedStyle> {
    StyleSheet::parse(doc).compute_tree(doc)
}

fn is_hidden(doc: &DomDocument, styles: &HashMap<usize, ComputedStyle>, node: usize) -> bool {
    if doc.attr(node, "hidden").is_some() || doc.attr(node, "aria-hidden").as_deref() == Some("true") {
        return true;
    }
    if let Some(style) = styles.get(&node) {
        if style.display == "none" || style.visibility == "hidden" || style.visibility == "collapse" {
            return true;
        }
    }
    false
}

fn skip_subtree(doc: &DomDocument, styles: &HashMap<usize, ComputedStyle>, node: usize) -> bool {
    matches!(
        tag(doc, node).as_deref(),
        Some("script") | Some("style") | Some("noscript") | Some("template") | Some("head")
    ) || is_hidden(doc, styles, node)
}

fn collect_text(doc: &DomDocument, styles: &HashMap<usize, ComputedStyle>, node: usize, out: &mut Vec<String>) {
    if skip_subtree(doc, styles, node) {
        return;
    }
    let Some(current) = doc.node(node) else { return };
    if let NodeKind::Text(text) = &current.kind {
        let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if !normalized.is_empty() {
            out.push(normalized);
        }
        return;
    }
    let block = matches!(
        tag(doc, node).as_deref(),
        Some("p") | Some("div") | Some("br") | Some("li") | Some("tr") | Some("h1") | Some("h2")
            | Some("h3") | Some("h4") | Some("h5") | Some("h6") | Some("section") | Some("article")
            | Some("header") | Some("footer") | Some("main") | Some("nav") | Some("form")
    );
    if block {
        out.push("\n".to_string());
    }
    for child in &current.children {
        collect_text(doc, styles, *child, out);
    }
    if block {
        out.push("\n".to_string());
    }
}

pub fn extract_text_doc(doc: &DomDocument) -> String {
    let styles = style_map(doc);
    let mut parts = Vec::new();
    collect_text(doc, &styles, doc.root, &mut parts);
    let joined = parts.join(" ");
    let lines: Vec<String> = joined
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|line| !line.is_empty())
        .collect();
    lines.join("\n")
}

pub fn extract_text(html: &str) -> String {
    extract_text_doc(&DomDocument::parse(html, 0))
}

fn find_title(doc: &DomDocument, node: usize) -> Option<String> {
    let current = doc.node(node)?;
    if let NodeKind::Element { tag, .. } = &current.kind {
        if tag == "title" {
            let text = node_text(doc, node).split_whitespace().collect::<Vec<_>>().join(" ");
            if !text.is_empty() {
                return Some(text);
            }
        }
    }
    for child in &current.children {
        if let Some(found) = find_title(doc, *child) {
            return Some(found);
        }
    }
    None
}

pub fn extract_title_doc(doc: &DomDocument) -> String {
    find_title(doc, doc.root).unwrap_or_default()
}

pub fn extract_title(html: &str) -> String {
    extract_title_doc(&DomDocument::parse(html, 0))
}

pub fn extract_links_doc(doc: &DomDocument) -> Value {
    let styles = style_map(doc);
    fn walk(doc: &DomDocument, styles: &HashMap<usize, ComputedStyle>, node: usize, links: &mut Vec<Value>) {
        if skip_subtree(doc, styles, node) {
            return;
        }
        let Some(current) = doc.node(node) else { return };
        if let NodeKind::Element { tag, .. } = &current.kind {
            if tag == "a" {
                if let Some(href) = attr(doc, node, "href") {
                    let text = node_text(doc, node).split_whitespace().collect::<Vec<_>>().join(" ");
                    links.push(json!({ "text": text, "href": href }));
                }
            }
        }
        for child in &current.children {
            walk(doc, styles, *child, links);
        }
    }
    let mut links = Vec::new();
    walk(doc, &styles, doc.root, &mut links);
    Value::Array(links)
}

pub fn extract_links(html: &str) -> Value {
    extract_links_doc(&DomDocument::parse(html, 0))
}

fn labels_by_for(doc: &DomDocument) -> std::collections::BTreeMap<String, String> {
    let mut labels = std::collections::BTreeMap::new();
    for (id, node) in doc.nodes.iter().enumerate() {
        if let NodeKind::Element { tag, .. } = &node.kind {
            if tag == "label" {
                if let Some(target) = attr(doc, id, "for") {
                    let text = node_text(doc, id).split_whitespace().collect::<Vec<_>>().join(" ");
                    if !text.is_empty() {
                        labels.insert(target, text);
                    }
                }
            }
        }
    }
    labels
}

pub fn extract_forms_doc(doc: &DomDocument) -> Value {
    let styles = style_map(doc);
    let labels = labels_by_for(doc);
    fn walk(
        doc: &DomDocument,
        styles: &HashMap<usize, ComputedStyle>,
        labels: &std::collections::BTreeMap<String, String>,
        node: usize,
        fields: &mut Vec<Value>,
    ) {
        if skip_subtree(doc, styles, node) {
            return;
        }
        let Some(current) = doc.node(node) else { return };
        if let NodeKind::Element { tag: tag_name, .. } = &current.kind {
            let field = match tag_name.as_str() {
                "input" => Some("input"),
                "textarea" => Some("textarea"),
                "select" => Some("select"),
                "button" => Some("button"),
                _ => None,
            };
            if let Some(kind) = field {
                let id = attr(doc, node, "id");
                let label = id.as_ref().and_then(|value| labels.get(value)).cloned();
                fields.push(json!({
                    "role": kind,
                    "type": attr(doc, node, "type").unwrap_or_else(|| if kind == "input" { "text".to_string() } else { kind.to_string() }),
                    "name": attr(doc, node, "name"),
                    "id": id,
                    "placeholder": attr(doc, node, "placeholder"),
                    "label": label,
                    "value": attr(doc, node, "value"),
                    "text": if kind == "button" { Some(node_text(doc, node).split_whitespace().collect::<Vec<_>>().join(" ")) } else { None },
                }));
            }
        }
        for child in &current.children {
            walk(doc, styles, labels, *child, fields);
        }
    }
    let mut fields = Vec::new();
    walk(doc, &styles, &labels, doc.root, &mut fields);
    Value::Array(fields)
}

pub fn extract_forms(html: &str) -> Value {
    extract_forms_doc(&DomDocument::parse(html, 0))
}

fn role_for(doc: &DomDocument, node: usize) -> Option<String> {
    if let Some(explicit) = attr(doc, node, "role") {
        let trimmed = explicit.trim().to_lowercase();
        if !trimmed.is_empty() {
            return Some(trimmed);
        }
    }
    match tag(doc, node)?.as_str() {
        "a" if attr(doc, node, "href").is_some() => Some("link".to_string()),
        "button" => Some("button".to_string()),
        "input" => {
            let input_type = attr(doc, node, "type").unwrap_or_else(|| "text".to_string()).to_lowercase();
            match input_type.as_str() {
                "hidden" => None,
                "checkbox" => Some("checkbox".to_string()),
                "radio" => Some("radio".to_string()),
                "submit" | "button" => Some("button".to_string()),
                _ => Some("textbox".to_string()),
            }
        }
        "textarea" => Some("textbox".to_string()),
        "select" => Some("combobox".to_string()),
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => Some("heading".to_string()),
        "img" if attr(doc, node, "alt").is_some() => Some("img".to_string()),
        _ => None,
    }
}

fn accessible_name(doc: &DomDocument, node: usize, role: &str) -> String {
    if let Some(label) = attr(doc, node, "aria-label") {
        let trimmed = label.trim().to_string();
        if !trimmed.is_empty() {
            return trimmed;
        }
    }
    if matches!(role, "textbox" | "checkbox" | "radio" | "combobox") {
        return attr(doc, node, "placeholder")
            .or_else(|| attr(doc, node, "name"))
            .unwrap_or_default()
            .trim()
            .to_string();
    }
    if role == "img" {
        return attr(doc, node, "alt").unwrap_or_default();
    }
    node_text(doc, node)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(120)
        .collect()
}

fn css_escape_ident(value: &str) -> String {
    let mut out = String::new();
    for (index, ch) in value.chars().enumerate() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' || (index > 0 && ch.is_ascii_digit()) {
            out.push(ch);
        } else {
            out.push_str(&format!("\\{:x} ", ch as u32));
        }
    }
    out
}

pub fn selector_for(doc: &DomDocument, node: usize) -> String {
    if let Some(id) = doc.attr(node, "id") {
        if !id.is_empty() {
            return format!("#{}", css_escape_ident(id));
        }
    }
    let mut parts = Vec::new();
    let mut current = Some(node);
    while let Some(id) = current {
        let Some(tag) = doc.tag_name(id) else { break };
        if let Some(parent) = doc.node(id).and_then(|item| item.parent) {
            if let Some(parent_tag) = doc.tag_name(parent) {
                let _ = parent_tag;
                if let Some(parent_id) = doc.attr(parent, "id") {
                    if !parent_id.is_empty() {
                        parts.insert(0, format!("#{}", css_escape_ident(parent_id)));
                        break;
                    }
                }
                let siblings: Vec<usize> = doc
                    .node(parent)
                    .map(|item| {
                        item.children
                            .iter()
                            .copied()
                            .filter(|child| doc.tag_name(*child) == Some(tag))
                            .collect()
                    })
                    .unwrap_or_default();
                let position = siblings.iter().position(|child| *child == id).map(|index| index + 1).unwrap_or(1);
                parts.insert(0, format!("{tag}:nth-of-type({position})"));
            }
        } else {
            parts.insert(0, tag.to_string());
        }
        current = doc.node(id).and_then(|item| item.parent);
    }
    if parts.is_empty() {
        doc.tag_name(node).unwrap_or("html").to_string()
    } else {
        parts.join(" > ")
    }
}

pub fn accessibility_snapshot_doc(doc: &DomDocument) -> Value {
    let styles = style_map(doc);
    fn walk(
        doc: &DomDocument,
        styles: &HashMap<usize, ComputedStyle>,
        node: usize,
        lines: &mut Vec<String>,
        refs: &mut serde_json::Map<String, Value>,
        counter: &mut u32,
    ) {
        if skip_subtree(doc, styles, node) {
            return;
        }
        if let Some(role) = role_for(doc, node) {
            *counter += 1;
            let reference = format!("e{counter}");
            let name = accessible_name(doc, node, &role);
            let tag_name = tag(doc, node).unwrap_or_default();
            let selector = selector_for(doc, node);
            refs.insert(
                reference.clone(),
                json!({ "role": role, "name": name, "tag": tag_name, "selector": selector }),
            );
            if name.is_empty() {
                lines.push(format!("- {reference} {role}"));
            } else {
                lines.push(format!("- {reference} {role} \"{name}\""));
            }
        }
        if let Some(current) = doc.node(node) {
            for child in &current.children {
                walk(doc, styles, *child, lines, refs, counter);
            }
        }
    }
    let mut lines = Vec::new();
    let mut refs = serde_json::Map::new();
    let mut counter = 0u32;
    walk(doc, &styles, doc.root, &mut lines, &mut refs, &mut counter);
    json!({ "tree": lines.join("\n"), "refs": Value::Object(refs) })
}

pub fn accessibility_snapshot(html: &str) -> Value {
    accessibility_snapshot_doc(&DomDocument::parse(html, 0))
}

pub fn extract_markdown_doc(doc: &DomDocument) -> String {
    let styles = style_map(doc);
    fn inline(doc: &DomDocument, styles: &HashMap<usize, ComputedStyle>, node: usize) -> String {
        if skip_subtree(doc, styles, node) {
            return String::new();
        }
        let Some(current) = doc.node(node) else { return String::new() };
        match &current.kind {
            NodeKind::Text(text) => text.split_whitespace().collect::<Vec<_>>().join(" "),
            _ => {
                let children: Vec<String> = current
                    .children
                    .iter()
                    .map(|child| inline(doc, styles, *child))
                    .filter(|part| !part.is_empty())
                    .collect();
                let text = children.join(" ");
                match tag(doc, node).as_deref() {
                    Some("a") => match attr(doc, node, "href") {
                        Some(href) => format!("[{}]({href})", text.trim()),
                        None => text,
                    },
                    Some("strong") | Some("b") => format!("**{}**", text.trim()),
                    Some("em") | Some("i") => format!("*{}*", text.trim()),
                    _ => text,
                }
            }
        }
    }
    fn block(doc: &DomDocument, styles: &HashMap<usize, ComputedStyle>, node: usize, out: &mut Vec<String>) {
        if skip_subtree(doc, styles, node) {
            return;
        }
        let Some(current) = doc.node(node) else { return };
        match tag(doc, node).as_deref() {
            Some("h1") => out.push(format!("# {}", inline(doc, styles, node).trim())),
            Some("h2") => out.push(format!("## {}", inline(doc, styles, node).trim())),
            Some("h3") | Some("h4") | Some("h5") | Some("h6") => out.push(format!("### {}", inline(doc, styles, node).trim())),
            Some("p") => out.push(inline(doc, styles, node).trim().to_string()),
            Some("li") => out.push(format!("- {}", inline(doc, styles, node).trim())),
            Some("a") | Some("span") | Some("strong") | Some("em") | Some("b") | Some("i") => {
                let text = inline(doc, styles, node).trim().to_string();
                if !text.is_empty() {
                    out.push(text);
                }
            }
            _ => {
                for child in &current.children {
                    block(doc, styles, *child, out);
                }
            }
        }
    }
    let mut blocks = Vec::new();
    block(doc, &styles, doc.root, &mut blocks);
    blocks.into_iter().filter(|line| !line.trim().is_empty()).collect::<Vec<_>>().join("\n\n")
}

pub fn extract_markdown(html: &str) -> String {
    extract_markdown_doc(&DomDocument::parse(html, 0))
}
