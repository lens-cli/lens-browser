use std::collections::BTreeMap;

use html5ever::parse_document;
use html5ever::tendril::TendrilSink;
use markup5ever_rcdom::{Handle, NodeData, RcDom};
use serde_json::{Value, json};

pub fn parse(html: &str) -> RcDom {
    parse_document(RcDom::default(), Default::default())
        .from_utf8()
        .read_from(&mut html.as_bytes())
        .unwrap_or_else(|_| RcDom::default())
}

fn attr(node: &Handle, name: &str) -> Option<String> {
    if let NodeData::Element { attrs, .. } = &node.data {
        for attribute in attrs.borrow().iter() {
            if attribute.name.local.to_string() == name {
                return Some(attribute.value.to_string());
            }
        }
    }
    None
}

fn tag(node: &Handle) -> Option<String> {
    match &node.data {
        NodeData::Element { name, .. } => Some(name.local.to_lowercase()),
        _ => None,
    }
}

fn node_text(node: &Handle) -> String {
    match &node.data {
        NodeData::Text { contents } => contents.borrow().to_string(),
        _ => {
            let mut out = String::new();
            for child in node.children.borrow().iter() {
                out.push_str(&node_text(child));
            }
            out
        }
    }
}

fn is_hidden(node: &Handle) -> bool {
    if let Some(style) = attr(node, "style") {
        let compact: String = style.to_lowercase().replace(' ', "");
        if compact.contains("display:none") || compact.contains("visibility:hidden") {
            return true;
        }
    }
    attr(node, "hidden").is_some() || attr(node, "aria-hidden").as_deref() == Some("true")
}

fn skip_subtree(node: &Handle) -> bool {
    matches!(
        tag(node).as_deref(),
        Some("script") | Some("style") | Some("noscript") | Some("template") | Some("head")
    ) || is_hidden(node)
}

fn collect_text(node: &Handle, out: &mut Vec<String>) {
    if skip_subtree(node) {
        return;
    }
    if let NodeData::Text { contents } = &node.data {
        let text = contents.borrow().split_whitespace().collect::<Vec<_>>().join(" ");
        if !text.is_empty() {
            out.push(text);
        }
        return;
    }
    let block = matches!(
        tag(node).as_deref(),
        Some("p") | Some("div") | Some("br") | Some("li") | Some("tr") | Some("h1") | Some("h2")
            | Some("h3") | Some("h4") | Some("h5") | Some("h6") | Some("section") | Some("article")
            | Some("header") | Some("footer") | Some("main") | Some("nav") | Some("form")
    );
    if block {
        out.push("\n".to_string());
    }
    for child in node.children.borrow().iter() {
        collect_text(child, out);
    }
    if block {
        out.push("\n".to_string());
    }
}

pub fn extract_text(html: &str) -> String {
    let dom = parse(html);
    let mut parts = Vec::new();
    collect_text(&dom.document, &mut parts);
    let joined = parts.join(" ");
    let lines: Vec<String> = joined
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|line| !line.is_empty())
        .collect();
    lines.join("\n")
}

pub fn extract_title(html: &str) -> String {
    fn walk(node: &Handle) -> Option<String> {
        if tag(node).as_deref() == Some("title") {
            let text = node_text(node).trim().to_string();
            if !text.is_empty() {
                return Some(text);
            }
        }
        for child in node.children.borrow().iter() {
            if let Some(found) = walk(child) {
                return Some(found);
            }
        }
        None
    }
    walk(&parse(html).document).unwrap_or_default()
}

pub fn extract_links(html: &str) -> Value {
    fn walk(node: &Handle, links: &mut Vec<Value>) {
        if skip_subtree(node) {
            return;
        }
        if tag(node).as_deref() == Some("a") {
            if let Some(href) = attr(node, "href") {
                let text = node_text(node).split_whitespace().collect::<Vec<_>>().join(" ");
                links.push(json!({ "text": text, "href": href }));
            }
        }
        for child in node.children.borrow().iter() {
            walk(child, links);
        }
    }
    let mut links = Vec::new();
    walk(&parse(html).document, &mut links);
    Value::Array(links)
}

fn labels_by_for(dom: &RcDom) -> BTreeMap<String, String> {
    fn walk(node: &Handle, labels: &mut BTreeMap<String, String>) {
        if tag(node).as_deref() == Some("label") {
            if let Some(target) = attr(node, "for") {
                let text = node_text(node).split_whitespace().collect::<Vec<_>>().join(" ");
                if !text.is_empty() {
                    labels.insert(target, text);
                }
            }
        }
        for child in node.children.borrow().iter() {
            walk(child, labels);
        }
    }
    let mut labels = BTreeMap::new();
    walk(&dom.document, &mut labels);
    labels
}

pub fn extract_forms(html: &str) -> Value {
    fn walk(node: &Handle, labels: &BTreeMap<String, String>, fields: &mut Vec<Value>) {
        if skip_subtree(node) {
            return;
        }
        if let Some(tag_name) = tag(node) {
            let field = match tag_name.as_str() {
                "input" => Some("input"),
                "textarea" => Some("textarea"),
                "select" => Some("select"),
                "button" => Some("button"),
                _ => None,
            };
            if let Some(kind) = field {
                let id = attr(node, "id");
                let label = id.as_ref().and_then(|value| labels.get(value)).cloned();
                fields.push(json!({
                    "role": kind,
                    "type": attr(node, "type").unwrap_or_else(|| if kind == "input" { "text".to_string() } else { kind.to_string() }),
                    "name": attr(node, "name"),
                    "id": id,
                    "placeholder": attr(node, "placeholder"),
                    "label": label,
                    "value": attr(node, "value"),
                    "text": if kind == "button" { Some(node_text(node).split_whitespace().collect::<Vec<_>>().join(" ")) } else { None },
                }));
            }
        }
        for child in node.children.borrow().iter() {
            walk(child, labels, fields);
        }
    }
    let dom = parse(html);
    let labels = labels_by_for(&dom);
    let mut fields = Vec::new();
    walk(&dom.document, &labels, &mut fields);
    Value::Array(fields)
}

fn role_for(node: &Handle) -> Option<String> {
    if let Some(explicit) = attr(node, "role") {
        let trimmed = explicit.trim().to_lowercase();
        if !trimmed.is_empty() {
            return Some(trimmed);
        }
    }
    match tag(node)?.as_str() {
        "a" if attr(node, "href").is_some() => Some("link".to_string()),
        "button" => Some("button".to_string()),
        "input" => {
            let input_type = attr(node, "type").unwrap_or_else(|| "text".to_string()).to_lowercase();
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
        "img" if attr(node, "alt").is_some() => Some("img".to_string()),
        _ => None,
    }
}

fn accessible_name(node: &Handle, role: &str) -> String {
    if let Some(label) = attr(node, "aria-label") {
        let trimmed = label.trim().to_string();
        if !trimmed.is_empty() {
            return trimmed;
        }
    }
    if matches!(role, "textbox" | "checkbox" | "radio" | "combobox") {
        return attr(node, "placeholder")
            .or_else(|| attr(node, "name"))
            .unwrap_or_default()
            .trim()
            .to_string();
    }
    if role == "img" {
        return attr(node, "alt").unwrap_or_default();
    }
    node_text(node)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(120)
        .collect()
}

pub fn accessibility_snapshot(html: &str) -> Value {
    fn walk(node: &Handle, lines: &mut Vec<String>, refs: &mut serde_json::Map<String, Value>, counter: &mut u32) {
        if skip_subtree(node) {
            return;
        }
        if let Some(role) = role_for(node) {
            *counter += 1;
            let reference = format!("e{counter}");
            let name = accessible_name(node, &role);
            let tag_name = tag(node).unwrap_or_default();
            refs.insert(
                reference.clone(),
                json!({ "role": role, "name": name, "tag": tag_name }),
            );
            if name.is_empty() {
                lines.push(format!("- {reference} {role}"));
            } else {
                lines.push(format!("- {reference} {role} \"{name}\""));
            }
        }
        for child in node.children.borrow().iter() {
            walk(child, lines, refs, counter);
        }
    }
    let dom = parse(html);
    let mut lines = Vec::new();
    let mut refs = serde_json::Map::new();
    let mut counter = 0u32;
    for child in dom.document.children.borrow().iter() {
        walk(child, &mut lines, &mut refs, &mut counter);
    }
    json!({ "tree": lines.join("\n"), "refs": Value::Object(refs) })
}

pub fn extract_markdown(html: &str) -> String {
    fn inline(node: &Handle) -> String {
        if skip_subtree(node) {
            return String::new();
        }
        match &node.data {
            NodeData::Text { contents } => contents.borrow().split_whitespace().collect::<Vec<_>>().join(" "),
            _ => {
                let children: Vec<String> = node.children.borrow().iter().map(inline).filter(|part| !part.is_empty()).collect();
                let text = children.join(" ");
                match tag(node).as_deref() {
                    Some("a") => match attr(node, "href") {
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
    fn block(node: &Handle, out: &mut Vec<String>) {
        if skip_subtree(node) {
            return;
        }
        let tag_name = tag(node);
        match tag_name.as_deref() {
            Some("h1") => out.push(format!("# {}", inline(node).trim())),
            Some("h2") => out.push(format!("## {}", inline(node).trim())),
            Some("h3") | Some("h4") | Some("h5") | Some("h6") => out.push(format!("### {}", inline(node).trim())),
            Some("p") => out.push(inline(node).trim().to_string()),
            Some("li") => out.push(format!("- {}", inline(node).trim())),
            Some("a") | Some("span") | Some("strong") | Some("em") | Some("b") | Some("i") => {
                let text = inline(node).trim().to_string();
                if !text.is_empty() {
                    out.push(text);
                }
            }
            _ => {
                for child in node.children.borrow().iter() {
                    block(child, out);
                }
            }
        }
    }
    let dom = parse(html);
    let mut blocks = Vec::new();
    for child in dom.document.children.borrow().iter() {
        block(child, &mut blocks);
    }
    blocks.into_iter().filter(|line| !line.trim().is_empty()).collect::<Vec<_>>().join("\n\n")
}
