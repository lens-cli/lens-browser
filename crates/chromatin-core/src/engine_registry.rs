use serde_json::{Value, json};

use crate::error::{EXIT_FAILURE, LensError};
use crate::manifest::{NormalizedManifest, normalize_manifest};

#[derive(Debug, Clone)]
pub struct RegisteredEngine {
    pub name: String,
    pub manifest: NormalizedManifest,
}

#[derive(Debug, Clone, Default)]
pub struct EngineRegistry {
    engines: Vec<RegisteredEngine>,
}

impl EngineRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, manifest: &Value) -> Result<NormalizedManifest, LensError> {
        let normalized = normalize_manifest(manifest)?;
        if self.has(&normalized.manifest.engine) {
            return Err(LensError::new(
                "duplicate_engine",
                format!("Engine \"{}\" is already registered.", normalized.manifest.engine),
                EXIT_FAILURE,
            ));
        }
        self.engines.push(RegisteredEngine {
            name: normalized.manifest.engine.clone(),
            manifest: normalized.clone(),
        });
        Ok(normalized)
    }

    pub fn register_normalized(&mut self, manifest: NormalizedManifest) -> Result<(), LensError> {
        if self.has(&manifest.manifest.engine) {
            return Err(LensError::new(
                "duplicate_engine",
                format!("Engine \"{}\" is already registered.", manifest.manifest.engine),
                EXIT_FAILURE,
            ));
        }
        self.engines.push(RegisteredEngine {
            name: manifest.manifest.engine.clone(),
            manifest,
        });
        Ok(())
    }

    pub fn has(&self, name: &str) -> bool {
        self.engines.iter().any(|engine| engine.name == name)
    }

    pub fn remove(&mut self, name: &str) -> bool {
        let before = self.engines.len();
        self.engines.retain(|engine| engine.name != name);
        before != self.engines.len()
    }

    pub fn get(&self, name: &str) -> Result<&RegisteredEngine, LensError> {
        self.engines
            .iter()
            .find(|engine| engine.name == name)
            .ok_or_else(|| {
                LensError::new(
                    "engine_not_found",
                    format!("Engine \"{name}\" is not registered."),
                    EXIT_FAILURE,
                )
            })
    }

    pub fn entries(&self) -> &[RegisteredEngine] {
        &self.engines
    }

    pub fn list(&self) -> Value {
        let items: Vec<Value> = self
            .engines
            .iter()
            .map(|entry| {
                let manifest = &entry.manifest.manifest;
                let mut operations: Vec<String> = entry.manifest.operations.iter().cloned().collect();
                operations.sort();
                json!({
                    "name": entry.name,
                    "engineVersion": manifest.engine_version,
                    "manifestVersion": manifest.manifest_version,
                    "protocol": manifest.protocol,
                    "capabilities": manifest.capabilities.iter().map(|cap| cap.name.clone()).collect::<Vec<_>>(),
                    "operations": operations,
                    "limits": manifest.limits,
                })
            })
            .collect();
        Value::Array(items)
    }
}
