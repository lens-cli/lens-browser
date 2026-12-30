export const CHROMIUM_MANIFEST = Object.freeze({
  manifestVersion: 1,
  engine: 'chromium',
  engineVersion: '0.0.0',
  protocol: { name: 'cdp', version: '1.3', upstreamRevision: 'pinned-chromium' },
  capabilities: [
    { name: 'fetch', operations: ['navigate', 'request'] },
    { name: 'dom', operations: ['parse', 'extract.text', 'extract.links', 'extract.forms', 'a11y.tree'] },
    { name: 'js', operations: ['execute', 'spa'] },
    { name: 'layout', operations: ['compute', 'hitTest', 'visibility'] },
    { name: 'input', operations: ['click', 'type', 'fill', 'key', 'hover', 'scroll'] },
    { name: 'network-capture', operations: ['request'] },
    { name: 'cookies', operations: ['read', 'write'] },
    { name: 'profile', operations: ['identity', 'lock'] },
    { name: 'passkeys', operations: ['webauthn'] },
    { name: 'screenshots', operations: ['capture'] },
    { name: 'pdf', operations: ['render'] },
    { name: 'stream', operations: ['watch'] },
    { name: 'record', operations: ['video'] },
    { name: 'webgl', operations: ['render'] },
    { name: 'media', operations: ['playback'] },
  ],
  limits: { heapMiB: null, rssMiB: null, timeMs: null, concurrency: null },
});

export const LITE_MANIFEST = Object.freeze({
  manifestVersion: 1,
  engine: 'lite',
  engineVersion: '0.0.0',
  protocol: { name: 'cdp-subset', version: '0.1', upstreamRevision: 'pending' },
  capabilities: [
    { name: 'fetch', operations: ['navigate', 'request'], scope: 'static' },
    { name: 'dom', operations: ['parse', 'extract.text', 'extract.links', 'extract.forms', 'a11y.tree'] },
    { name: 'cookies', operations: ['read', 'write'] },
  ],
  limits: { heapMiB: 256, rssMiB: 128, timeMs: 30000, concurrency: 4 },
});
