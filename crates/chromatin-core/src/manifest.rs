use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{EXIT_UNSUPPORTED, EXIT_USAGE, LensError};

pub const SUPPORTED_MANIFEST_MIN: u32 = 1;
pub const SUPPORTED_MANIFEST_MAX: u32 = 1;

fn invalid(message: impl Into<String>) -> LensError {
    LensError::new("invalid_manifest", message, EXIT_USAGE)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Protocol {
    pub name: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub upstream_revision: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Capability {
    pub name: String,
    #[serde(default)]
    pub operations: Vec<String>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub constraints: Option<Value>,
    #[serde(default)]
    pub version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineManifest {
    pub manifest_version: u32,
    pub engine: String,
    pub engine_version: String,
    pub protocol: Protocol,
    pub capabilities: Vec<Capability>,
    #[serde(default)]
    pub limits: Value,
}

#[derive(Debug, Clone)]
pub struct NormalizedManifest {
    pub manifest: EngineManifest,
    pub operations: HashSet<String>,
}

impl NormalizedManifest {
    pub fn supports(&self, required: &[String]) -> bool {
        required.iter().all(|item| self.operations.contains(item))
    }
}

fn validate(manifest: &EngineManifest) -> Result<(), LensError> {
    if manifest.engine.is_empty() {
        return Err(invalid("Manifest requires a non-empty engine name."));
    }
    if manifest.engine_version.is_empty() {
        return Err(invalid("Manifest requires engineVersion."));
    }
    if manifest.protocol.name.is_empty() {
        return Err(invalid("Manifest requires protocol { name, version, upstreamRevision }."));
    }
    for capability in &manifest.capabilities {
        if capability.name.is_empty() {
            return Err(invalid("Each capability requires a non-empty name."));
        }
        if capability.operations.iter().any(|op| op.is_empty()) {
            return Err(invalid(format!(
                "Capability \"{}\" requires an operations array of strings.",
                capability.name
            )));
        }
    }
    Ok(())
}

pub fn negotiate_manifest_version(manifest: &EngineManifest) -> Result<u32, LensError> {
    if manifest.manifest_version < SUPPORTED_MANIFEST_MIN
        || manifest.manifest_version > SUPPORTED_MANIFEST_MAX
    {
        return Err(LensError::new(
            "unsupported_engine_version",
            format!(
                "Engine manifest version {} is outside supported range {}..{}.",
                manifest.manifest_version, SUPPORTED_MANIFEST_MIN, SUPPORTED_MANIFEST_MAX
            ),
            EXIT_UNSUPPORTED,
        ));
    }
    Ok(manifest.manifest_version)
}

pub fn normalize_manifest(value: &Value) -> Result<NormalizedManifest, LensError> {
    let manifest: EngineManifest = serde_json::from_value(value.clone())
        .map_err(|err| invalid(format!("Engine manifest is invalid: {err}")))?;
    validate(&manifest)?;
    negotiate_manifest_version(&manifest)?;
    let mut operations = HashSet::new();
    for capability in &manifest.capabilities {
        for op in &capability.operations {
            operations.insert(format!("{}.{}", capability.name, op));
        }
    }
    Ok(NormalizedManifest {
        manifest,
        operations,
    })
}

pub fn normalize_manifest_from_struct(manifest: EngineManifest) -> Result<NormalizedManifest, LensError> {
    let value = serde_json::to_value(&manifest)
        .map_err(|err| invalid(format!("Engine manifest is invalid: {err}")))?;
    normalize_manifest(&value)
}
