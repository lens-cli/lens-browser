import { EXIT, LensError } from './errors.js';

export const EFFECTS = new Set(['observe', 'navigate', 'mutate']);

export const DEFAULT_OPERATIONS = Object.freeze({
  open: { requires: ['fetch.navigate'], effect: 'navigate' },
  'page.text': { requires: ['dom.extract.text'], effect: 'observe' },
  'page.inspect': { requires: ['dom.a11y.tree'], effect: 'observe' },
  'page.links': { requires: ['dom.extract.links'], effect: 'observe' },
  'page.forms': { requires: ['dom.extract.forms'], effect: 'observe' },
  screenshot: { requires: ['screenshots.capture'], effect: 'observe' },
  pdf: { requires: ['pdf.render'], effect: 'observe' },
  click: { requires: ['layout.hitTest', 'input.click'], effect: 'mutate' },
  type: { requires: ['input.type'], effect: 'mutate' },
  fill: { requires: ['input.fill'], effect: 'mutate' },
  eval: { requires: ['js.execute'], effect: 'mutate' },
  'cookies.read': { requires: ['cookies.read'], effect: 'observe' },
  'cookies.set': { requires: ['cookies.write'], effect: 'mutate' },
  'network.capture': { requires: ['network-capture.request'], effect: 'observe' },
  'passkey.sign': { requires: ['passkeys.webauthn'], effect: 'mutate' },
  'stream.watch': { requires: ['stream.watch'], effect: 'observe' },
});

export function normalizeEffect(effect) {
  return EFFECTS.has(effect) ? effect : 'mutate';
}

export class OperationRegistry {
  constructor(operations = DEFAULT_OPERATIONS) {
    this.ops = new Map();
    for (const [name, def] of Object.entries(operations)) {
      this.register(name, def);
    }
  }

  register(name, def = {}) {
    if (typeof name !== 'string' || name.length === 0) {
      throw new LensError('invalid_operation', 'Operation name is required.', EXIT.USAGE);
    }
    const requires = Array.isArray(def.requires) ? [...new Set(def.requires)] : [];
    for (const item of requires) {
      if (typeof item !== 'string' || item.length === 0) {
        throw new LensError('invalid_operation', `Invalid requirement in operation "${name}".`, EXIT.USAGE);
      }
    }
    this.ops.set(name, {
      name,
      requires,
      effect: def.effect,
      idempotent: Boolean(def.idempotent),
    });
    return this.get(name);
  }

  has(name) {
    return this.ops.has(name);
  }

  get(name) {
    const def = this.ops.get(name);
    if (!def) {
      return { name, requires: [], effect: 'mutate', idempotent: false, declared: false };
    }
    return {
      name,
      requires: [...def.requires],
      effect: normalizeEffect(def.effect),
      idempotent: def.idempotent,
      declared: true,
    };
  }

  metadata() {
    return [...this.ops.keys()].sort().map((name) => this.get(name));
  }
}
