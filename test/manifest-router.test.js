import assert from 'node:assert/strict';
import { describe, test } from 'node:test';
import { EngineRegistry } from '../src/engine-registry.js';
import { EXIT, LensError } from '../src/errors.js';
import { validateManifest, normalizeManifest, negotiateManifestVersion } from '../src/manifest.js';
import { CHROMIUM_MANIFEST, LITE_MANIFEST } from '../src/manifests.js';
import { EngineFailure, Router } from '../src/router.js';

function makeManifest(name, capabilityDefs, overrides = {}) {
  return {
    manifestVersion: 1,
    engine: name,
    engineVersion: '0.0.0',
    protocol: { name: 'test', version: '1', upstreamRevision: 'test' },
    capabilities: capabilityDefs.map(([capName, operations]) => ({ name: capName, operations })),
    limits: {},
    ...overrides,
  };
}

function makeRouter({ manifests = [CHROMIUM_MANIFEST, LITE_MANIFEST], preferences = [] } = {}) {
  const registry = new EngineRegistry({ manifests });
  return new Router({ registry, preferences });
}

describe('manifest validation and version negotiation', () => {
  test('rejects malformed manifests', () => {
    assert.throws(() => validateManifest(null), (err) => err.code === 'invalid_manifest');
    assert.throws(() => validateManifest({ manifestVersion: 1, engine: 'x' }), (err) => err.code === 'invalid_manifest');
  });

  test('refuses an out-of-range manifest version with unsupported_engine_version', () => {
    const manifest = makeManifest('future', [['fetch', ['navigate']]], { manifestVersion: 99 });
    assert.throws(() => negotiateManifestVersion(manifest), (err) => {
      assert.equal(err.code, 'unsupported_engine_version');
      assert.equal(err.exitCode, EXIT.UNSUPPORTED);
      return true;
    });
    const registry = new EngineRegistry();
    assert.throws(() => registry.register(manifest), (err) => err.code === 'unsupported_engine_version');
  });

  test('normalizes capability operations and ignores unknown extra capabilities', () => {
    const normalized = normalizeManifest(
      makeManifest('weird', [['fetch', ['navigate']], ['teleport', ['warp']]]),
    );
    assert.equal(normalized.operations.has('fetch.navigate'), true);
    assert.equal(normalized.operations.has('teleport.warp'), true);
    const registry = new EngineRegistry();
    registry.register(normalized);
    const listed = registry.list();
    assert.equal(listed.length, 1);
    assert.ok(listed[0].capabilities.includes('teleport'));
    assert.ok(listed[0].operations.includes('fetch.navigate'));
  });
});

describe('fake engine registration', () => {
  test('registers and queries a fake engine through the runtime', () => {
    const registry = new EngineRegistry();
    const manifest = makeManifest('fake', [['dom', ['extract.text']]]);
    registry.register(manifest);
    const listed = registry.list();
    assert.equal(listed[0].name, 'fake');
    assert.deepEqual(listed[0].operations, ['dom.extract.text']);
    assert.equal(registry.get('fake').manifest.engine, 'fake');
    assert.throws(() => registry.get('missing'), (err) => err.code === 'engine_not_found');
  });

  test('duplicate engine names are refused', () => {
    const registry = new EngineRegistry({ manifests: [CHROMIUM_MANIFEST] });
    assert.throws(() => registry.register(CHROMIUM_MANIFEST), (err) => err.code === 'duplicate_engine');
  });
});

describe('capability-based routing', () => {
  test('screenshot routes to whichever engine advertises screenshots.capture, not a hard-coded name', async () => {
    const alpha = makeManifest('alpha', [
      ['screenshots', ['capture']],
      ['dom', ['extract.text']],
    ]);
    const chromium = makeManifest('chromium', [['dom', ['extract.text']]]);
    const router = makeRouter({ manifests: [chromium, alpha], preferences: ['alpha', 'chromium'] });
    const task = router.createTask();
    const result = await router.execute(task, 'screenshot', async ({ engine }) => `shot-by-${engine}`);
    assert.equal(result, 'shot-by-alpha');
    assert.equal(router.decisions.at(-1).engine, 'alpha');
  });

  test('a command requiring an unavailable capability fails with unsupported_capability', async () => {
    const router = makeRouter({ manifests: [LITE_MANIFEST] });
    const task = router.createTask();
    await assert.rejects(
      () => router.execute(task, 'screenshot', async () => 'never'),
      (err) => {
        assert.equal(err.code, 'unsupported_capability');
        assert.equal(err.exitCode, EXIT.UNSUPPORTED);
        return true;
      },
    );
  });

  test('identity tasks only select engines advertising profile.identity', async () => {
    const router = makeRouter({ manifests: [CHROMIUM_MANIFEST, LITE_MANIFEST], preferences: ['lite', 'chromium'] });
    const task = router.createTask({ identity: true });
    const result = await router.execute(task, 'page.text', async ({ engine }) => engine);
    assert.equal(result, 'chromium');
  });

  test('registries with a capability-only fake engine route without CLI changes', async () => {
    const fake = makeManifest('fake', [['dom', ['extract.text']]]);
    const router = makeRouter({ manifests: [fake] });
    const task = router.createTask();
    const result = await router.execute(task, 'page.text', async () => 'hello');
    assert.equal(result, 'hello');
    assert.equal(router.decisions.at(-1).engine, 'fake');
  });
});

describe('operation effect classes', () => {
  test('declared effects are used, undeclared or invalid effects default to mutate', () => {
    const router = makeRouter();
    assert.equal(router.operations.get('page.text').effect, 'observe');
    assert.equal(router.operations.get('click').effect, 'mutate');
    assert.equal(router.operations.get('open').effect, 'navigate');
    router.operations.register('custom.weird', { requires: ['dom.extract.text'], effect: 'sideways' });
    assert.equal(router.operations.get('custom.weird').effect, 'mutate');
    assert.equal(router.operations.get('never.registered').effect, 'mutate');
  });

  test('an operation with an unknown effect is treated as mutate and never replayed', async () => {
    const router = makeRouter({ preferences: ['lite', 'chromium'] });
    router.operations.register('mystery', { requires: [], effect: 'banana' });
    const calls = [];
    const task = router.createTask();
    await assert.rejects(
      () =>
        router.execute(task, 'mystery', async ({ engine }) => {
          calls.push(engine);
          throw new EngineFailure('timeout', { phase: 'after_dispatch' });
        }),
      (err) => {
        assert.equal(err.code, 'unknown_outcome');
        assert.equal(err.exitCode, EXIT.TIMEOUT);
        return true;
      },
    );
    assert.equal(calls.length, 1);
  });
});

describe('engine/page affinity and migration', () => {
  test('capability discovered before first mutation re-selects the engine', async () => {
    const router = makeRouter({ preferences: ['lite', 'chromium'] });
    const task = router.createTask();
    const first = await router.execute(task, 'page.text', async ({ engine }) => engine);
    assert.equal(first, 'lite');
    assert.equal(task.pinned, false);
    const shot = await router.execute(task, 'screenshot', async ({ engine }) => engine);
    assert.equal(shot, 'chromium');
    assert.equal(router.decisions.at(-1).reason, 'pre_dispatch_reselect');
  });

  test('capability discovered after navigation fails with unsupported_capability and never switches engines', async () => {
    const router = makeRouter({ preferences: ['lite', 'chromium'] });
    const task = router.createTask();
    const opened = await router.execute(task, 'open', async ({ engine }) => engine);
    assert.equal(opened, 'lite');
    assert.equal(task.pinned, true);
    assert.equal(task.pinnedEngine, 'lite');

    const calls = [];
    await assert.rejects(
      () =>
        router.execute(task, 'click', async ({ engine }) => {
          calls.push(engine);
          return engine;
        }),
      (err) => {
        assert.equal(err.code, 'unsupported_capability');
        assert.equal(err.details.pinned, true);
        return true;
      },
    );
    assert.equal(calls.length, 0);
    assert.equal(task.pinnedEngine, 'lite');
  });

  test('explicit engine migration after state is blocked', async () => {
    const router = makeRouter({ preferences: ['lite', 'chromium'] });
    const task = router.createTask();
    await router.execute(task, 'open', async ({ engine }) => engine);
    await assert.rejects(
      () => router.execute(task, 'page.text', async ({ engine }) => engine, { engine: 'chromium' }),
      (err) => {
        assert.equal(err.code, 'engine_affinity_violation');
        return true;
      },
    );
    assert.equal(task.pinnedEngine, 'lite');
  });
});

describe('failure to route rules', () => {
  test('pre-dispatch timeout retries on another eligible engine', async () => {
    const router = makeRouter({ preferences: ['lite', 'chromium'] });
    const calls = [];
    const task = router.createTask();
    const result = await router.execute(task, 'page.text', async ({ engine }) => {
      calls.push(engine);
      if (engine === 'lite') throw new EngineFailure('timeout', { phase: 'pre_dispatch' });
      return 'ok-from-chromium';
    });
    assert.equal(result, 'ok-from-chromium');
    assert.deepEqual(calls, ['lite', 'chromium']);
    assert.equal(router.decisions[0].routeAction, 'retried_other_engine');
  });

  test('timeout after dispatch on navigate reports unknown_outcome and never replays', async () => {
    const router = makeRouter({ preferences: ['lite', 'chromium'] });
    const calls = [];
    const task = router.createTask();
    await assert.rejects(
      () =>
        router.execute(task, 'open', async ({ engine }) => {
          calls.push(engine);
          throw new EngineFailure('timeout', { phase: 'after_dispatch' });
        }),
      (err) => {
        assert.equal(err.code, 'unknown_outcome');
        assert.equal(err.exitCode, EXIT.TIMEOUT);
        return true;
      },
    );
    assert.deepEqual(calls, ['lite']);
  });

  test('engine error after dispatch on a mutating command reports unknown_outcome', async () => {
    const router = makeRouter({ preferences: ['chromium'] });
    const calls = [];
    const task = router.createTask();
    await assert.rejects(
      () =>
        router.execute(task, 'click', async ({ engine }) => {
          calls.push(engine);
          throw new EngineFailure('engine_error', { phase: 'after_dispatch' });
        }),
      (err) => {
        assert.equal(err.code, 'unknown_outcome');
        return true;
      },
    );
    assert.equal(calls.length, 1);
  });

  test('crash after dispatch on navigate reports unknown_outcome without replay', async () => {
    const router = makeRouter({ preferences: ['lite', 'chromium'] });
    const calls = [];
    const task = router.createTask();
    await assert.rejects(
      () =>
        router.execute(task, 'open', async ({ engine }) => {
          calls.push(engine);
          throw new EngineFailure('crash', { phase: 'after_dispatch' });
        }),
      (err) => {
        assert.equal(err.code, 'unknown_outcome');
        return true;
      },
    );
    assert.equal(calls.length, 1);
  });

  test('observe timeout after dispatch retries on another eligible engine within the deadline', async () => {
    const router = makeRouter({ preferences: ['lite', 'chromium'] });
    const calls = [];
    const task = router.createTask();
    const result = await router.execute(
      task,
      'page.text',
      async ({ engine }) => {
        calls.push(engine);
        if (engine === 'lite') throw new EngineFailure('timeout', { phase: 'after_dispatch' });
        return 'text-from-chromium';
      },
      { deadlineMs: 1000 },
    );
    assert.equal(result, 'text-from-chromium');
    assert.deepEqual(calls, ['lite', 'chromium']);
  });

  test('pre-dispatch error retries on another engine, but not when the task is pinned', async () => {
    const router = makeRouter({ preferences: ['chromium', 'lite'] });
    const calls = [];
    const task = router.createTask({ engine: 'chromium' });
    await assert.rejects(
      () =>
        router.execute(task, 'page.text', async ({ engine }) => {
          calls.push(engine);
          throw new EngineFailure('pre_dispatch_error', { phase: 'pre_dispatch' });
        }),
      (err) => err.code === 'pre_dispatch_error',
    );
    assert.equal(calls.length, 1);
  });

  test('pinned observe failure cannot switch engines', async () => {
    const router = makeRouter({ preferences: ['chromium'] });
    const task = router.createTask();
    await router.execute(task, 'open', async ({ engine }) => engine);
    const calls = [];
    await assert.rejects(
      () =>
        router.execute(task, 'page.text', async ({ engine }) => {
          calls.push(engine);
          throw new EngineFailure('engine_error', { phase: 'after_dispatch' });
        }),
      (err) => err.code === 'engine_error',
    );
    assert.equal(calls.length, 1);
  });
});

describe('routing decision records', () => {
  test('every decision records engine, reason, dispatch state, effect class, and duration', async () => {
    const router = makeRouter({ preferences: ['lite', 'chromium'] });
    const task = router.createTask();
    await router.execute(task, 'open', async () => 'ok');
    await assert.rejects(() => router.execute(task, 'page.text', async () => 'x', { engine: 'chromium' }));
    assert.ok(router.decisions.length >= 2);
    for (const decision of router.decisions) {
      assert.equal(typeof decision.engine, 'string');
      assert.equal(typeof decision.reason, 'string');
      assert.ok(['pre_dispatch', 'dispatched'].includes(decision.dispatchState));
      assert.ok(['observe', 'navigate', 'mutate'].includes(decision.effect));
      assert.equal(typeof decision.durationMs, 'number');
    }
  });
});
