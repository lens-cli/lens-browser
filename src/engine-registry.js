import { EXIT, LensError } from './errors.js';
import { normalizeManifest, SUPPORTED_MANIFEST_VERSIONS } from './manifest.js';

export class EngineRegistry {
  constructor({ manifests = [], supported = SUPPORTED_MANIFEST_VERSIONS } = {}) {
    this.supported = supported;
    this.engines = new Map();
    for (const manifest of manifests) this.register(manifest);
  }

  register(manifest, { adapter = null } = {}) {
    const normalized = normalizeManifest(manifest, this.supported);
    if (this.engines.has(normalized.engine)) {
      throw new LensError('duplicate_engine', `Engine "${normalized.engine}" is already registered.`, EXIT.FAILURE);
    }
    this.engines.set(normalized.engine, { name: normalized.engine, manifest: normalized, adapter });
    return normalized;
  }

  remove(name) {
    return this.engines.delete(name);
  }

  has(name) {
    return this.engines.has(name);
  }

  get(name) {
    const entry = this.engines.get(name);
    if (!entry) {
      throw new LensError('engine_not_found', `Engine "${name}" is not registered.`, EXIT.FAILURE);
    }
    return entry;
  }

  list() {
    return [...this.engines.values()].map((entry) => ({
      name: entry.name,
      engineVersion: entry.manifest.engineVersion,
      manifestVersion: entry.manifest.manifestVersion,
      protocol: entry.manifest.protocol,
      capabilities: entry.manifest.capabilities.map((c) => c.name),
      operations: [...entry.manifest.operations].sort(),
      limits: entry.manifest.limits,
    }));
  }

  entries() {
    return [...this.engines.values()];
  }
}
