use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use crate::error::LensError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effect {
    Observe,
    Navigate,
    Mutate,
}

impl Effect {
    pub fn as_str(&self) -> &'static str {
        match self {
            Effect::Observe => "observe",
            Effect::Navigate => "navigate",
            Effect::Mutate => "mutate",
        }
    }

    pub fn normalize_str(value: Option<&str>) -> Effect {
        match value {
            Some("observe") => Effect::Observe,
            Some("navigate") => Effect::Navigate,
            _ => Effect::Mutate,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Operation {
    pub name: String,
    pub requires: Vec<String>,
    pub effect: Effect,
    pub idempotent: bool,
    pub declared: bool,
}

pub struct OperationRegistry {
    ops: HashMap<String, Operation>,
}

fn default_operations() -> Vec<(&'static str, Vec<&'static str>, Effect)> {
    vec![
        ("open", vec!["fetch.navigate"], Effect::Navigate),
        ("page.text", vec!["dom.extract.text"], Effect::Observe),
        ("page.inspect", vec!["dom.a11y.tree"], Effect::Observe),
        ("page.links", vec!["dom.extract.links"], Effect::Observe),
        ("page.forms", vec!["dom.extract.forms"], Effect::Observe),
        ("screenshot", vec!["screenshots.capture"], Effect::Observe),
        ("pdf", vec!["pdf.render"], Effect::Observe),
        (
            "click",
            vec!["layout.hitTest", "input.click"],
            Effect::Mutate,
        ),
        ("type", vec!["input.type"], Effect::Mutate),
        ("fill", vec!["input.fill"], Effect::Mutate),
        ("eval", vec!["js.execute"], Effect::Mutate),
        ("cookies.read", vec!["cookies.read"], Effect::Observe),
        ("cookies.set", vec!["cookies.write"], Effect::Mutate),
        (
            "network.capture",
            vec!["network-capture.request"],
            Effect::Observe,
        ),
        ("passkey.sign", vec!["passkeys.webauthn"], Effect::Mutate),
        ("stream.watch", vec!["stream.watch"], Effect::Observe),
    ]
}

impl Default for OperationRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl OperationRegistry {
    pub fn new() -> Self {
        let mut registry = Self {
            ops: HashMap::new(),
        };
        for (name, requires, effect) in default_operations() {
            registry
                .register(name, requires.into_iter().map(str::to_string).collect(), Some(effect), false)
                .expect("valid default operation");
        }
        registry
    }

    pub fn register(
        &mut self,
        name: &str,
        requires: Vec<String>,
        effect: Option<Effect>,
        idempotent: bool,
    ) -> Result<Operation, LensError> {
        if name.is_empty() {
            return Err(LensError::usage("invalid_operation", "Operation name is required."));
        }
        if requires.iter().any(|item| item.is_empty()) {
            return Err(LensError::usage(
                "invalid_operation",
                format!("Invalid requirement in operation \"{name}\"."),
            ));
        }
        let mut deduped: Vec<String> = Vec::new();
        for item in requires {
            if !deduped.contains(&item) {
                deduped.push(item);
            }
        }
        self.ops.insert(
            name.to_string(),
            Operation {
                name: name.to_string(),
                requires: deduped,
                effect: effect.unwrap_or(Effect::Mutate),
                idempotent,
                declared: true,
            },
        );
        Ok(self.get(name))
    }

    pub fn has(&self, name: &str) -> bool {
        self.ops.contains_key(name)
    }

    pub fn get(&self, name: &str) -> Operation {
        match self.ops.get(name) {
            Some(op) => op.clone(),
            None => Operation {
                name: name.to_string(),
                requires: Vec::new(),
                effect: Effect::Mutate,
                idempotent: false,
                declared: false,
            },
        }
    }

    pub fn metadata(&self) -> BTreeMap<String, Vec<String>> {
        self.ops
            .iter()
            .map(|(name, op)| (name.clone(), op.requires.clone()))
            .collect()
    }
}
