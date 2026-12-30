import assert from 'node:assert/strict';
import fs from 'node:fs';
import fsp from 'node:fs/promises';
import path from 'node:path';
import { afterEach, beforeEach, describe, test } from 'node:test';
import { EXIT, LensError } from '../src/errors.js';
import { ProfileLock } from '../src/profile-lock.js';
import { ProfileStore } from '../src/profile-store.js';
import { makeTempHome, modeOf } from './helpers.js';

let home;
let store;

beforeEach(() => {
  home = makeTempHome();
  store = new ProfileStore();
});

afterEach(() => home.cleanup());

describe('profile.create', () => {
  test('creates a private profile directory with profile.json', async () => {
    const profile = await store.create('work');
    assert.equal(profile.name, 'work');
    assert.equal(profile.schemaVersion, 1);
    assert.equal(profile.defaultMode, 'headless');
    const dir = store.dirFor('work');
    const file = store.fileFor('work');
    if (process.platform !== 'win32') {
      assert.equal(modeOf(fs.statSync(dir)), 0o700);
      assert.equal(modeOf(fs.statSync(file)), 0o600);
    }
    const saved = JSON.parse(await fsp.readFile(file, 'utf8'));
    assert.equal(saved.name, 'work');
  });

  test('rejects duplicate names including case-insensitive collisions', async () => {
    await store.create('Work');
    await assert.rejects(() => store.create('work'), (err) => {
      assert.equal(err.code, 'duplicate_profile');
      return true;
    });
  });

  test('rejects invalid profile names', async () => {
    for (const name of ['', '../evil', 'a/b', 'a\\b', '.', '..', 'con', 'trail.', 'x'.repeat(65)]) {
      await assert.rejects(() => store.create(name), (err) => {
        assert.ok(err instanceof LensError);
        assert.equal(err.code, 'invalid_profile_name');
        assert.equal(err.exitCode, EXIT.USAGE);
        return true;
      });
    }
  });
});

describe('profile.list / show / get', () => {
  test('lists profiles sorted and reports lock state', async () => {
    await store.create('beta');
    await store.create('alpha');
    const list = await store.list();
    assert.deepEqual(list.map((p) => p.name), ['alpha', 'beta']);
    const shown = await store.show('alpha');
    assert.equal(shown.active, false);
    assert.equal(shown.lock, null);
  });

  test('missing profile fails clearly', async () => {
    await assert.rejects(() => store.get('nope'), (err) => {
      assert.equal(err.code, 'profile_not_found');
      return true;
    });
  });

  test('rejects symlinked profile paths', async () => {
    const root = path.join(home.dir, 'profiles');
    await fsp.mkdir(root, { recursive: true, mode: 0o700 });
    const outside = path.join(home.dir, 'outside');
    await fsp.mkdir(outside, { recursive: true });
    await fsp.writeFile(path.join(outside, 'profile.json'), JSON.stringify({ name: 'evil' }));
    await fsp.symlink(outside, path.join(root, 'evil'));
    await assert.rejects(() => store.get('evil'), (err) => {
      assert.equal(err.code, 'invalid_profile_path');
      return true;
    });
  });
});

describe('profile.delete', () => {
  test('requires confirmation and removes directory plus vault entry', async () => {
    await store.create('work');
    const vaultFile = path.join(home.dir, 'vault', 'work.enc');
    await fsp.mkdir(path.dirname(vaultFile), { recursive: true });
    await fsp.writeFile(vaultFile, 'secret');

    await assert.rejects(() => store.delete('work'), (err) => {
      assert.equal(err.code, 'confirmation_required');
      assert.equal(err.exitCode, EXIT.USAGE);
      return true;
    });

    const result = await store.delete('work', { confirm: true });
    assert.equal(result.deleted, 'work');
    assert.ok(result.removedVault.includes(vaultFile));
    assert.equal(fs.existsSync(store.dirFor('work')), false);
    assert.equal(fs.existsSync(vaultFile), false);
  });

  test('refuses while active and leaves the profile intact', async () => {
    await store.create('work');
    const lock = await store.acquireLock('work', { sessionId: 's_aaaaaaaaaaaa' });
    await assert.rejects(() => store.delete('work', { confirm: true }), (err) => {
      assert.equal(err.code, 'profile_locked');
      return true;
    });
    assert.equal(fs.existsSync(store.fileFor('work')), true);
    await lock.release();
    const result = await store.delete('work', { confirm: true });
    assert.equal(result.deleted, 'work');
  });
});
