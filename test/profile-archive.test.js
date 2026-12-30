import assert from 'node:assert/strict';
import fs from 'node:fs';
import fsp from 'node:fs/promises';
import path from 'node:path';
import { afterEach, beforeEach, describe, test } from 'node:test';
import { EXIT } from '../src/errors.js';
import { ensurePrivateTree } from '../src/fs-utils.js';
import {
  cloneProfile,
  exportProfileBundle,
  importProfileBundle,
  verifyProfilePermissions,
} from '../src/profile-archive.js';
import { ProfileStore } from '../src/profile-store.js';
import { makeTempHome, modeOf } from './helpers.js';

let home;
let store;

async function seedProfile(name) {
  await store.create(name);
  const dir = store.dirFor(name);
  await fsp.mkdir(path.join(dir, 'chrome'), { recursive: true, mode: 0o700 });
  await fsp.writeFile(path.join(dir, 'chrome', 'Cookies'), 'cookie-data', { mode: 0o600 });
  await fsp.mkdir(path.join(dir, 'state'), { recursive: true, mode: 0o700 });
  await fsp.writeFile(path.join(dir, 'state', 'session.json'), JSON.stringify({ sid: 'abc' }), { mode: 0o600 });
  await ensurePrivateTree(dir);
  return dir;
}

beforeEach(() => {
  home = makeTempHome();
  store = new ProfileStore();
});

afterEach(() => home.cleanup());

describe('profile export and import', () => {
  test('export requires explicit confirmation and reports sensitive contents', async () => {
    await seedProfile('work');
    const out = path.join(home.dir, 'exports', 'work.lensprofile');
    await assert.rejects(() => exportProfileBundle(store, 'work', { outPath: out }), (err) => {
      assert.equal(err.code, 'confirmation_required');
      assert.equal(err.exitCode, EXIT.USAGE);
      assert.ok(err.details.sensitive.includes('cookies, storage, and login state'));
      return true;
    });
    const result = await exportProfileBundle(store, 'work', { outPath: out, confirm: true });
    assert.equal(result.profile, 'work');
    assert.ok(result.fileCount >= 3);
    assert.ok(result.sensitive.includes('profile metadata'));
    if (process.platform !== 'win32') assert.equal(modeOf(fs.statSync(out)), 0o600);
  });

  test('import round-trips the profile and restores private permissions', async () => {
    const dir = await seedProfile('work');
    const out = path.join(home.dir, 'work.lensprofile');
    await exportProfileBundle(store, 'work', { outPath: out, confirm: true });

    const otherHome = makeTempHome();
    try {
      const otherStore = new ProfileStore();
      const imported = await importProfileBundle(otherStore, out);
      assert.equal(imported.profile.name, 'work');
      assert.equal(imported.verified.ok, true);
      const importedDir = otherStore.dirFor('work');
      assert.equal(await fsp.readFile(path.join(importedDir, 'chrome', 'Cookies'), 'utf8'), 'cookie-data');
      assert.deepEqual(
        JSON.parse(await fsp.readFile(path.join(importedDir, 'state', 'session.json'), 'utf8')),
        { sid: 'abc' },
      );
      if (process.platform !== 'win32') {
        assert.equal(modeOf(fs.statSync(importedDir)), 0o700);
        assert.equal(modeOf(fs.statSync(path.join(importedDir, 'chrome', 'Cookies'))), 0o600);
      }
    } finally {
      otherHome.cleanup();
      process.env.LENS_HOME = home.dir;
    }
    assert.equal(fs.existsSync(path.join(dir, 'chrome', 'Cookies')), true);
  });

  test('reports missing or unsupported formats and missing required files', async () => {
    const badFormat = path.join(home.dir, 'bad.json');
    await fsp.writeFile(badFormat, JSON.stringify({ files: {} }));
    await assert.rejects(() => importProfileBundle(store, badFormat), (err) => {
      assert.equal(err.code, 'invalid_export_format');
      assert.deepEqual(err.details.missingFormats, ['lens-profile']);
      return true;
    });

    const badVersion = path.join(home.dir, 'v99.json');
    await fsp.writeFile(badVersion, JSON.stringify({ format: 'lens-profile', formatVersion: 99, files: {} }));
    await assert.rejects(() => importProfileBundle(store, badVersion), (err) => {
      assert.equal(err.code, 'unsupported_export_format');
      return true;
    });

    const missingFile = path.join(home.dir, 'missing.json');
    await fsp.writeFile(
      missingFile,
      JSON.stringify({ format: 'lens-profile', formatVersion: 1, profile: { name: 'work' }, files: {} }),
    );
    await assert.rejects(() => importProfileBundle(store, missingFile), (err) => {
      assert.equal(err.code, 'export_missing_file');
      assert.deepEqual(err.details.missingFiles, ['profile.json']);
      return true;
    });
  });
});

describe('profile clone', () => {
  test('clone creates an independent copy with no shared lock or storage', async () => {
    await seedProfile('work');
    const cloned = await cloneProfile(store, 'work', 'work-clone');
    assert.equal(cloned.name, 'work-clone');
    assert.equal(cloned.clonedFrom, 'work');
    const cloneDir = store.dirFor('work-clone');
    assert.equal(fs.existsSync(path.join(cloneDir, 'lock.sock')), false);
    await fsp.writeFile(path.join(store.dirFor('work'), 'chrome', 'Cookies'), 'mutated-source');
    assert.equal(await fsp.readFile(path.join(cloneDir, 'chrome', 'Cookies'), 'utf8'), 'cookie-data');
    assert.equal((await verifyProfilePermissions(store, 'work-clone')).ok, true);
  });

  test('clone refuses active source, invalid names, and duplicates', async () => {
    await seedProfile('work');
    await assert.rejects(() => cloneProfile(store, 'work', 'bad/name'), (err) => err.code === 'invalid_profile_name');
    await assert.rejects(() => cloneProfile(store, 'work', 'WORK'), (err) => err.code === 'duplicate_profile');
    const lock = await store.acquireLock('work');
    await assert.rejects(() => cloneProfile(store, 'work', 'clone2'), (err) => err.code === 'profile_locked');
    await lock.release();
    await cloneProfile(store, 'work', 'clone2');
  });
});

describe('profile-at-rest permissions and path isolation', () => {
  test('verify reports loose permissions and repairs them to 0700/0600', async () => {
    if (process.platform === 'win32') return;
    const dir = await seedProfile('work');
    const cookie = path.join(dir, 'chrome', 'Cookies');
    await fsp.chmod(cookie, 0o644);
    await fsp.chmod(dir, 0o755);
    const before = await verifyProfilePermissions(store, 'work');
    assert.equal(before.ok, false);
    assert.equal(before.issues.length, 2);
    await ensurePrivateTree(dir);
    const after = await verifyProfilePermissions(store, 'work');
    assert.equal(after.ok, true);
  });

  test('rejects symlinks inside a profile tree for verify, export, and clone', async () => {
    if (process.platform === 'win32') return;
    const dir = await seedProfile('work');
    await fsp.symlink('/etc/hosts', path.join(dir, 'escape'));
    const report = await verifyProfilePermissions(store, 'work');
    assert.equal(report.ok, false);
    assert.ok(report.issues.some((issue) => issue.symlink));
    await assert.rejects(() => cloneProfile(store, 'work', 'work-clone'), (err) => err.code === 'invalid_profile_path');
    const out = path.join(home.dir, 'work.lensprofile');
    const exportResult = await exportProfileBundle(store, 'work', { outPath: out, confirm: true }).catch((err) => err);
    assert.equal(exportResult.code, 'invalid_profile_path');
  });

  test('profiles are isolated from each other', async () => {
    await seedProfile('work');
    await store.create('play');
    await fsp.writeFile(path.join(store.dirFor('play'), 'private.txt'), 'only-play');
    assert.equal(fs.existsSync(path.join(store.dirFor('work'), 'private.txt')), false);
    const traversal = await store.get('../escape').catch((err) => err);
    assert.equal(traversal.code, 'invalid_profile_name');
  });
});
