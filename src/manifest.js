import { EXIT, LensError } from './errors.js';

export const SUPPORTED_MANIFEST_VERSIONS = Object.freeze({ min: 1, max: 1 });

function invalid(message, details) {
  return new LensError('invalid_manifest', message, EXIT.USAGE, details);
}

export function validateManifest(manifest) {
  if (!manifest || typeof manifest !== 'object' || Array.isArray(manifest)) {
    throw invalid('Engine manifest must be an object.');
  }
  if (!Number.isInteger(manifest.manifestVersion)) {
    throw invalid('Manifest requires an integer manifestVersion.');
  }
  if (typeof manifest.engine !== 'string' || manifest.engine.length === 0) {
    throw invalid('Manifest requires a non-empty engine name.');
  }
  if (typeof manifest.engineVersion !== 'string' || manifest.engineVersion.length === 0) {
    throw invalid('Manifest requires engineVersion.');
  }
  if (!manifest.protocol || typeof manifest.protocol !== 'object' || typeof manifest.protocol.name !== 'string') {
    throw invalid('Manifest requires protocol { name, version, upstreamRevision }.');
  }
  if (!Array.isArray(manifest.capabilities)) {
    throw invalid('Manifest requires a capabilities array.');
  }
  const capabilityNames = new Set();
  for (const cap of manifest.capabilities) {
    if (!cap || typeof cap !== 'object' || typeof cap.name !== 'string' || cap.name.length === 0) {
      throw invalid('Each capability requires a non-empty name.');
    }
    if (!Array.isArray(cap.operations) || cap.operations.some((op) => typeof op !== 'string' || op.length === 0)) {
      throw invalid(`Capability "${cap.name}" requires an operations array of strings.`);
    }
    capabilityNames.add(cap.name);
  }
  return true;
}

export function negotiateManifestVersion(manifest, supported = SUPPORTED_MANIFEST_VERSIONS) {
  const version = manifest?.manifestVersion;
  if (!Number.isInteger(version) || version < supported.min || version > supported.max) {
    throw new LensError(
      'unsupported_engine_version',
      `Engine manifest version ${JSON.stringify(version)} is outside supported range ${supported.min}..${supported.max}.`,
      EXIT.UNSUPPORTED,
      { manifestVersion: version, supported },
    );
  }
  return version;
}

export function normalizeManifest(manifest, supported = SUPPORTED_MANIFEST_VERSIONS) {
  validateManifest(manifest);
  negotiateManifestVersion(manifest, supported);
  const operations = new Set();
  const capabilities = manifest.capabilities.map((cap) => {
    for (const op of cap.operations) operations.add(`${cap.name}.${op}`);
    return {
      name: cap.name,
      operations: [...cap.operations],
      scope: cap.scope ?? 'all',
      constraints: cap.constraints ?? null,
      version: cap.version ?? null,
    };
  });
  return {
    manifestVersion: manifest.manifestVersion,
    engine: manifest.engine,
    engineVersion: manifest.engineVersion,
    protocol: {
      name: manifest.protocol.name,
      version: manifest.protocol.version ?? null,
      upstreamRevision: manifest.protocol.upstreamRevision ?? null,
    },
    capabilities,
    limits: manifest.limits ?? {},
    operations,
  };
}

export function manifestSupports(manifest, requiredOperations) {
  return requiredOperations.every((op) => manifest.operations.has(op));
}
