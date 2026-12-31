import assert from 'node:assert/strict';
import { describe, test } from 'node:test';
import { startCorpusServer } from '../src/corpus.js';
import { createChromiumHeadlessAdapter, findChromiumBinary } from '../src/engines/chromium-headless.js';

const chromiumPath = findChromiumBinary();

describe('Chromium headless adapter', () => {
  test('runs a corpus page and records wall time and memory', { skip: chromiumPath ? false : 'no Chromium/Chrome binary installed' }, async () => {
    const server = await startCorpusServer();
    try {
      const adapter = createChromiumHeadlessAdapter({ chromiumPath });
      const result = await adapter.runPage({ url: `${server.url}/static.html`, timeoutMs: 25000 });
      assert.equal(result.exitCode, 0);
      assert.match(result.output, /STATIC_TOKEN_1/);
      assert.equal(typeof result.wallMs, 'number');
      assert.ok(result.wallMs > 0);
      assert.ok(result.rssBytes === null || result.rssBytes > 0);
      assert.ok(result.cpuMs === null || result.cpuMs >= 0);
    } finally {
      await server.close();
    }
  });
});
