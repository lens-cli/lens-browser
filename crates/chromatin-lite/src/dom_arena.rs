use html5ever::parse_document;
use html5ever::tendril::TendrilSink;
use markup5ever_rcdom::{Handle, NodeData, RcDom};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use crate::css::{ComputedStyle, StyleSheet};

#[derive(Clone, Debug)]
pub enum NodeKind {
    Document,
    Element { tag: String, attrs: Vec<(String, String)> },
    Text(String),
    Comment(String),
}

#[derive(Clone, Debug)]
pub struct DomNode {
    pub kind: NodeKind,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
}

#[derive(Clone, Debug)]
pub struct DomDocument {
    pub epoch: u32,
    pub nodes: Vec<DomNode>,
    pub root: usize,
    pub doctype: String,
    pub style_revision: u64,
    pub external_stylesheets: Vec<String>,
    pub stylesheet_cache: RefCell<Option<(u64, Rc<StyleSheet>)>>,
    pub computed_style_cache: RefCell<Option<(u64, Rc<HashMap<usize, ComputedStyle>>)>>,
}

fn convert_node(handle: &Handle, doc: &mut DomDocument, parent: Option<usize>) -> Option<usize> {
    match &handle.data {
        NodeData::Document => {
            let id = doc.push_node(NodeKind::Document, parent);
            for child in handle.children.borrow().iter() {
                if let Some(child_id) = convert_node(child, doc, Some(id)) {
                    doc.nodes[id].children.push(child_id);
                }
            }
            Some(id)
        }
        NodeData::Doctype { name, .. } => {
            doc.doctype = format!("<!DOCTYPE {}>", name);
            None
        }
        NodeData::Element { name, attrs, .. } => {
            let tag = name.local.to_string().to_lowercase();
            let attributes: Vec<(String, String)> = attrs
                .borrow()
                .iter()
                .map(|attribute| {
                    (
                        attribute.name.local.to_string().to_lowercase(),
                        attribute.value.to_string(),
                    )
                })
                .collect();
            let id = doc.push_node(NodeKind::Element { tag, attrs: attributes }, parent);
            for child in handle.children.borrow().iter() {
                if let Some(child_id) = convert_node(child, doc, Some(id)) {
                    doc.nodes[id].children.push(child_id);
                }
            }
            Some(id)
        }
        NodeData::Text { contents } => {
            let text = contents.borrow().to_string();
            Some(doc.push_node(NodeKind::Text(text), parent))
        }
        NodeData::Comment { contents } => {
            Some(doc.push_node(NodeKind::Comment(contents.to_string()), parent))
        }
        NodeData::ProcessingInstruction { .. } => None,
    }
}

fn escape_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

fn escape_attr(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            _ => out.push(ch),
        }
    }
    out
}

const VOID_TAGS: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source", "track", "wbr",
];

impl DomDocument {
    pub fn empty(epoch: u32) -> Self {
        let mut doc = Self {
            epoch,
            nodes: Vec::new(),
            root: 0,
            doctype: "<!DOCTYPE html>".to_string(),
            style_revision: 0,
            external_stylesheets: Vec::new(),
            stylesheet_cache: RefCell::new(None),
            computed_style_cache: RefCell::new(None),
        };
        doc.root = doc.push_node(NodeKind::Document, None);
        doc
    }

    pub fn parse(html: &str, epoch: u32) -> Self {
        let parsed = parse_document(RcDom::default(), Default::default())
            .from_utf8()
            .read_from(&mut html.as_bytes())
            .unwrap_or_else(|_| RcDom::default());
        let mut doc = Self {
            epoch,
            nodes: Vec::new(),
            root: 0,
            doctype: String::new(),
            style_revision: 0,
            external_stylesheets: Vec::new(),
            stylesheet_cache: RefCell::new(None),
            computed_style_cache: RefCell::new(None),
        };
        let root = convert_node(&parsed.document, &mut doc, None).unwrap_or(0);
        doc.root = root;
        if doc.doctype.is_empty() {
            doc.doctype = "<!DOCTYPE html>".to_string();
        }
        doc
    }

    pub fn touch_styles(&mut self) {
        self.style_revision = self.style_revision.wrapping_add(1);
        self.stylesheet_cache.replace(None);
        self.computed_style_cache.replace(None);
    }

    fn push_node(&mut self, kind: NodeKind, parent: Option<usize>) -> usize {
        let id = self.nodes.len();
        self.nodes.push(DomNode {
            kind,
            parent,
            children: Vec::new(),
        });
        id
    }

    pub fn node(&self, id: usize) -> Option<&DomNode> {
        self.nodes.get(id)
    }

    pub fn node_mut(&mut self, id: usize) -> Option<&mut DomNode> {
        self.nodes.get_mut(id)
    }

    pub fn tag_name(&self, id: usize) -> Option<&str> {
        match &self.node(id)?.kind {
            NodeKind::Element { tag, .. } => Some(tag.as_str()),
            _ => None,
        }
    }

    pub fn attr(&self, id: usize, name: &str) -> Option<&str> {
        let lower = name.to_ascii_lowercase();
        match &self.node(id)?.kind {
            NodeKind::Element { attrs, .. } => attrs
                .iter()
                .find(|(key, _)| key == &lower)
                .map(|(_, value)| value.as_str()),
            _ => None,
        }
    }

    pub fn has_attr(&self, id: usize, name: &str) -> bool {
        self.attr(id, name).is_some()
    }

    pub fn set_attr(&mut self, id: usize, name: &str, value: &str) -> Result<(), String> {
        let lower = name.to_ascii_lowercase();
        match &mut self.node_mut(id).ok_or_else(|| "Invalid node handle".to_string())?.kind {
            NodeKind::Element { attrs, .. } => {
                if let Some((_, existing)) = attrs.iter_mut().find(|(key, _)| key == &lower) {
                    *existing = value.to_string();
                } else {
                    attrs.push((lower, value.to_string()));
                }
                self.touch_styles();
                Ok(())
            }
            _ => Err("Node is not an element".to_string()),
        }
    }

    pub fn remove_attr(&mut self, id: usize, name: &str) -> Result<(), String> {
        let lower = name.to_ascii_lowercase();
        match &mut self.node_mut(id).ok_or_else(|| "Invalid node handle".to_string())?.kind {
            NodeKind::Element { attrs, .. } => {
                attrs.retain(|(key, _)| key != &lower);
                self.touch_styles();
                Ok(())
            }
            _ => Err("Node is not an element".to_string()),
        }
    }

    pub fn create_element(&mut self, tag: &str) -> usize {
        self.push_node(
            NodeKind::Element {
                tag: tag.to_ascii_lowercase(),
                attrs: Vec::new(),
            },
            None,
        )
    }

    pub fn create_text(&mut self, text: &str) -> usize {
        self.push_node(NodeKind::Text(text.to_string()), None)
    }

    pub fn create_comment(&mut self, text: &str) -> usize {
        self.push_node(NodeKind::Comment(text.to_string()), None)
    }

    fn is_ancestor(&self, ancestor: usize, mut node: Option<usize>) -> bool {
        while let Some(current) = node {
            if current == ancestor {
                return true;
            }
            node = self.node(current).and_then(|item| item.parent);
        }
        false
    }

    fn detach(&mut self, node: usize) {
        if let Some(parent) = self.node(node).and_then(|item| item.parent) {
            if let Some(parent_node) = self.node_mut(parent) {
                parent_node.children.retain(|child| *child != node);
            }
        }
        if let Some(node) = self.node_mut(node) {
            node.parent = None;
        }
    }

    pub fn append_child(&mut self, parent: usize, child: usize) -> Result<usize, String> {
        if parent == child || self.is_ancestor(child, Some(parent)) {
            return Err("HierarchyRequestError: cannot append an ancestor into its descendant".to_string());
        }
        if self.node(parent).is_none() || self.node(child).is_none() {
            return Err("Invalid node handle".to_string());
        }
        if matches!(self.node(parent).map(|node| &node.kind), Some(NodeKind::Text(_)) | Some(NodeKind::Comment(_))) {
            return Err("Cannot append children to a text or comment node".to_string());
        }
        self.detach(child);
        if let Some(node) = self.node_mut(child) {
            node.parent = Some(parent);
        }
        if let Some(parent_node) = self.node_mut(parent) {
            parent_node.children.push(child);
        }
        self.touch_styles();
        Ok(child)
    }

    pub fn insert_before(&mut self, parent: usize, new_node: usize, reference: Option<usize>) -> Result<usize, String> {
        let Some(reference) = reference else {
            return self.append_child(parent, new_node);
        };
        if parent == new_node || self.is_ancestor(new_node, Some(parent)) {
            return Err("HierarchyRequestError: cannot insert an ancestor into its descendant".to_string());
        }
        let position = self
            .node(parent)
            .ok_or_else(|| "Invalid node handle".to_string())?
            .children
            .iter()
            .position(|child| *child == reference)
            .ok_or_else(|| "NotFoundError: reference node is not a child of parent".to_string())?;
        self.detach(new_node);
        if let Some(node) = self.node_mut(new_node) {
            node.parent = Some(parent);
        }
        if let Some(parent_node) = self.node_mut(parent) {
            parent_node.children.insert(position, new_node);
        }
        self.touch_styles();
        Ok(new_node)
    }

    pub fn remove_child(&mut self, parent: usize, child: usize) -> Result<usize, String> {
        let node = self.node(parent).ok_or_else(|| "Invalid node handle".to_string())?;
        if !node.children.contains(&child) {
            return Err("NotFoundError: node is not a child of parent".to_string());
        }
        self.detach(child);
        self.touch_styles();
        Ok(child)
    }

    pub fn remove_node(&mut self, node: usize) -> Result<(), String> {
        if self.node(node).is_none() {
            return Err("Invalid node handle".to_string());
        }
        self.detach(node);
        self.touch_styles();
        Ok(())
    }

    pub fn text_content(&self, id: usize) -> String {
        let mut out = String::new();
        self.collect_text(id, &mut out);
        out
    }

    fn collect_text(&self, id: usize, out: &mut String) {
        let Some(node) = self.node(id) else { return };
        match &node.kind {
            NodeKind::Text(text) => out.push_str(text),
            NodeKind::Comment(_) => {}
            _ => {
                for child in &node.children {
                    self.collect_text(*child, out);
                }
            }
        }
    }

    pub fn set_text_content(&mut self, id: usize, text: &str) -> Result<(), String> {
        if self.node(id).is_none() {
            return Err("Invalid node handle".to_string());
        }
        let children = self.node(id).unwrap().children.clone();
        for child in children {
            self.detach(child);
        }
        if !text.is_empty() {
            let text_node = self.create_text(text);
            self.append_child(id, text_node)?;
        }
        self.touch_styles();
        Ok(())
    }

    pub fn set_inner_html(&mut self, id: usize, html: &str) -> Result<(), String> {
        if self.node(id).is_none() {
            return Err("Invalid node handle".to_string());
        }
        let children = self.node(id).unwrap().children.clone();
        for child in children {
            self.detach(child);
        }
        self.append_html_fragment(id, html)
    }

    pub fn append_html_fragment(&mut self, parent: usize, html: &str) -> Result<(), String> {
        let wrapped = format!("<!DOCTYPE html><html><body>{html}</body></html>");
        let parsed = parse_document(RcDom::default(), Default::default())
            .from_utf8()
            .read_from(&mut wrapped.as_bytes())
            .unwrap_or_else(|_| RcDom::default());
        fn find_body(handle: &Handle) -> Option<Handle> {
            if let NodeData::Element { name, .. } = &handle.data {
                if name.local.to_string().eq_ignore_ascii_case("body") {
                    return Some(handle.clone());
                }
            }
            for child in handle.children.borrow().iter() {
                if let Some(found) = find_body(child) {
                    return Some(found);
                }
            }
            None
        }
        fn copy_children(source: &Handle, doc: &mut DomDocument, parent: usize) {
            for child in source.children.borrow().iter() {
                if let Some(new_id) = convert_node(child, doc, Some(parent)) {
                    if let Some(parent_node) = doc.node_mut(parent) {
                        parent_node.children.push(new_id);
                    }
                    if let NodeData::Element { .. } = &child.data {
                        let child_id = doc
                            .node(parent)
                            .and_then(|node| node.children.last().copied())
                            .unwrap_or(new_id);
                        let grandchildren = doc.node(child_id).map(|node| node.children.clone()).unwrap_or_default();
                        let _ = grandchildren;
                    }
                }
            }
        }
        if let Some(body) = find_body(&parsed.document) {
            copy_children(&body, self, parent);
        }
        self.touch_styles();
        Ok(())
    }

    pub fn inner_html(&self, id: usize) -> String {
        let Some(node) = self.node(id) else { return String::new() };
        let mut out = String::new();
        for child in &node.children {
            self.serialize_node(*child, &mut out, false);
        }
        out
    }

    pub fn outer_html(&self, id: usize) -> String {
        let mut out = String::new();
        self.serialize_node(id, &mut out, false);
        out
    }

    pub fn to_html(&self) -> String {
        let mut out = String::new();
        if !self.doctype.is_empty() {
            out.push_str(&self.doctype);
            out.push('\n');
        }
        if let Some(root) = self.node(self.root) {
            for child in &root.children {
                self.serialize_node(*child, &mut out, false);
            }
        }
        out
    }

    fn serialize_node(&self, id: usize, out: &mut String, raw_text: bool) {
        let Some(node) = self.node(id) else { return };
        match &node.kind {
            NodeKind::Document => {
                for child in &node.children {
                    self.serialize_node(*child, out, false);
                }
            }
            NodeKind::Text(text) => {
                if raw_text {
                    out.push_str(text);
                } else {
                    out.push_str(&escape_text(text));
                }
            }
            NodeKind::Comment(text) => {
                out.push_str("<!--");
                out.push_str(text);
                out.push_str("-->");
            }
            NodeKind::Element { tag, attrs } => {
                out.push('<');
                out.push_str(tag);
                for (name, value) in attrs {
                    out.push(' ');
                    out.push_str(name);
                    out.push_str("=\"");
                    out.push_str(&escape_attr(value));
                    out.push('"');
                }
                out.push('>');
                if VOID_TAGS.contains(&tag.as_str()) {
                    return;
                }
                let raw = tag == "script" || tag == "style";
                for child in &node.children {
                    self.serialize_node(*child, out, raw);
                }
                out.push_str("</");
                out.push_str(tag);
                out.push('>');
            }
        }
    }

    pub fn body(&self) -> Option<usize> {
        self.find_first_tag(self.root, "body").or_else(|| self.find_first_tag(self.root, "html"))
    }

    pub fn head(&self) -> Option<usize> {
        self.find_first_tag(self.root, "head")
    }

    pub fn document_element(&self) -> Option<usize> {
        self.find_first_tag(self.root, "html")
    }

    pub fn find_first_tag(&self, id: usize, wanted: &str) -> Option<usize> {
        let node = self.node(id)?;
        if let NodeKind::Element { tag, .. } = &node.kind {
            if tag == wanted {
                return Some(id);
            }
        }
        for child in &node.children {
            if let Some(found) = self.find_first_tag(*child, wanted) {
                return Some(found);
            }
        }
        None
    }

    pub fn get_element_by_id(&self, wanted: &str) -> Option<usize> {
        for (id, node) in self.nodes.iter().enumerate() {
            if let NodeKind::Element { attrs, .. } = &node.kind {
                if attrs.iter().any(|(name, value)| name == "id" && value == wanted) {
                    return Some(id);
                }
            }
        }
        None
    }

    pub fn elements_by_tag(&self, wanted: &str) -> Vec<usize> {
        let lower = wanted.to_ascii_lowercase();
        self.nodes
            .iter()
            .enumerate()
            .filter(|(_, node)| matches!(&node.kind, NodeKind::Element { tag, .. } if tag == &lower || lower == "*"))
            .map(|(id, _)| id)
            .collect()
    }

    pub fn query_selector(&self, root: usize, selector: &str) -> Option<usize> {
        self.query_selector_all(root, selector).into_iter().next()
    }

    pub fn query_selector_all(&self, root: usize, selector: &str) -> Vec<usize> {
        let mut results = Vec::new();
        self.walk_elements(root, &mut |id| {
            if crate::css::matches_selector(self, id, selector) {
                results.push(id);
            }
        });
        results
    }

    pub fn walk_elements(&self, id: usize, visit: &mut dyn FnMut(usize)) {
        let Some(node) = self.node(id) else { return };
        if matches!(node.kind, NodeKind::Element { .. }) {
            visit(id);
        }
        for child in &node.children {
            self.walk_elements(*child, visit);
        }
    }

    pub fn next_sibling(&self, id: usize) -> Option<usize> {
        let parent = self.node(id)?.parent?;
        let children = &self.node(parent)?.children;
        let index = children.iter().position(|child| *child == id)?;
        children.get(index + 1).copied()
    }

    pub fn previous_sibling(&self, id: usize) -> Option<usize> {
        let parent = self.node(id)?.parent?;
        let children = &self.node(parent)?.children;
        let index = children.iter().position(|child| *child == id)?;
        if index == 0 {
            None
        } else {
            Some(children[index - 1])
        }
    }

    pub fn element_children(&self, id: usize) -> Vec<usize> {
        self.node(id)
            .map(|node| {
                node.children
                    .iter()
                    .copied()
                    .filter(|child| matches!(self.node(*child).map(|node| &node.kind), Some(NodeKind::Element { .. })))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn is_connected(&self, id: usize) -> bool {
        let mut current = Some(id);
        while let Some(node) = current {
            if node == self.root {
                return true;
            }
            current = self.node(node).and_then(|item| item.parent);
        }
        false
    }
}
