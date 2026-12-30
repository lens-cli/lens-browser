import assert from 'node:assert/strict';
import fs from 'node:fs';
import fsp from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { describe, test } from 'node:test';
import { CORPUS, startCorpusServer } from '../src/corpus.js';
import { EngineFailure, Router } from '../src/router.js';
import { EngineRegistry } from '../src/engine-registry.js';
import { extractVisibleText, median, runConformance } from '../src/harness.js';
import { summarizeRouting } from '../src/hit-rate.js';
import { CHROMIUM_MANIFEST, LITE_MANIFEST } from '../src/manifests.js';

describe('visible text evaluation', () => {
  test('ignores script and style source when checking expected tokens', () => {
    const html = '<html><script>const x = "SCRIPT_TOKEN";</script><style>.a{color:red}</style><p>REAL_TOKEN</p></html>';
    assert.equal(extractVisibleText(html).includes('SCRIPT_TOKEN'), false);
    assert.equal(extractVisibleText(html).includes('REAL_TOKEN'), true);
  });

  test('median handles odd and even counts and ignores nulls', () => {
    assert.equal(median([3, 1, 2]), 2);
    assert.equal(median([4, 1, 3, 2]), 2.5);
    assert.equal(median([1, null, 5]), 3);
    assert.equal(median([]), null);
  });
});

describe('corpus server', () => {
  test('serves fixture pages and XHR endpoints', async () => {
    const server = await startCorpusServer();
    try {
      const page = await fetch(`${server.url}/static.html`).then((r) => r.text());
      assert.match(page, /STATIC_TOKEN_1/);
      const data = await fetch(`${server.url}/api/data.json`).then((r) => r.json());
      assert.equal(data.token, 'XHR_TOKEN_1');
      const missing = await fetch(`${server.url}/nope.html`);
      assert.equal(missing.status, 404);
    } finally {
      await server.close();
    }
  });
});

describe('conformance harness', () => {
  test('produces per-page results, medians, and a failing report for a failing fake engine', async () => {
    const corpus = CORPUS.slice(0, 4);
    const fake = {
      name: 'fake-fail',
      async runPage({ page }) {
        if (page.id === 'static') return { output: '<p>STATIC_TOKEN_1</p>', wallMs: 10, rssBytes: 1000, cpuMs: 2 };
        if (page.id === 'static-form') return { output: '<p>wrong token</p>', wallMs: 20, rssBytes: 3000, cpuMs: 4 };
        if (page.id === 'js-xhr') throw new Error('boom during page');
        return { output: '<p>SPA_TOKEN_1</p>', wallMs: 30, rssBytes: 2000, cpuMs: 6 };
      },
    };
    const report = await runConformance({ engines: [fake], corpus });
    const engine = report.engines['fake-fail'];
    assert.equal(engine.pass, false);
    assert.equal(engine.passed, 2);
    assert.equal(engine.failed, 2);
    assert.equal(engine.passRate, 0.5);
    assert.equal(typeof engine.medians.wallMs, 'number');
    assert.ok(engine.medians.wallMs > 0);
    assert.equal(engine.medians.rssBytes, 2000);
    const formPage = engine.pages.find((p) => p.id === 'static-form');
    assert.equal(formPage.pass, false);
    assert.match(formPage.reason, /missing expected token/);
    const xhrPage = engine.pages.find((p) => p.id === 'js-xhr');
    assert.equal(xhrPage.pass, false);
    assert.match(xhrPage.reason, /boom during page/);
    assert.equal(engine.pages.find((p) => p.id === 'static').pass, true);
  });

  test('writes the report to disk when savePath is provided', async () => {
    const dir = await fsp.mkdtemp(path.join(os.tmpdir(), 'lb-report-'));
    try {
      const savePath = path.join(dir, 'reports', 'fake.json');
      const corpus = CORPUS.slice(0, 1);
      const fake = {
        name: 'fake-ok',
        async runPage() {
          return { output: '<p>STATIC_TOKEN_1</p>', wallMs: 5, rssBytes: 500, cpuMs: 1 };
        },
      };
      await runConformance({ engines: [fake], corpus, savePath });
      const saved = JSON.parse(await fsp.readFile(savePath, 'utf8'));
      assert.equal(saved.engines['fake-ok'].passed, 1);
      assert.equal(fs.existsSync(savePath), true);
    } finally {
      await fsp.rm(dir, { recursive: true, force: true });
    }
  });
});

describe('routing hit-rate summary', () => {
  test('counts routed, pre-dispatch reselected, pinned failures, and unknown outcomes', async () => {
    const registry = new EngineRegistry({ manifests: [CHROMIUM_MANIFEST, LITE_MANIFEST] });
    const router = new Router({ registry, preferences: ['lite', 'chromium'] });

    const routedTask = router.createTask();
    await router.execute(routedTask, 'page.text', async () => 'text');

    const reselectTask = router.createTask();
    await router.execute(reselectTask, 'page.text', async () => 'text');
    await router.execute(reselectTask, 'screenshot', async () => 'png');

    const pinnedTask = router.createTask();
    await router.execute(pinnedTask, 'open', async () => 'ok');
    await assert.rejects(() => router.execute(pinnedTask, 'click', async () => 'never'));

    const unknownTask = router.createTask();
    await assert.rejects(() =>
      router.execute(unknownTask, 'open', async () => {
        throw new EngineFailure('timeout', { phase: 'after_dispatch' });
      }),
    );

    const summary = summarizeRouting(router.decisions);
    assert.equal(summary.routed, 4);
    assert.equal(summary.preDispatchReselected, 1);
    assert.equal(summary.pinnedFailure, 1);
    assert.equal(summary.unknownOutcome, 1);
    assert.equal(summary.byReason.pre_dispatch_reselect, 1);
    assert.ok(summary.byReason.capability_match >= 3);
    assert.equal(summary.byEngine.lite, 5);
    assert.equal(summary.byEngine.chromium, 1);
  });
});
