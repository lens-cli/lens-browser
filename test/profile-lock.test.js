import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import fsp from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { afterEach, beforeEach, describe, test } from 'node:test';
import { ProfileLock } from '../src/profile-lock.js';
import { ProfileStore } from '../src/profile-store.js';
import { makeTempHome, modeOf } from './helpers.js';

const lockModuleUrl = pathToFileURL(path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../src/profile-lock.js')).href;

let home;
let store;

beforeEach(() => {
  home = makeTempHome();
  store = new ProfileStore();
});

afterEach(() => home.cleanup());

function waitForLine(child, line) {
  return new Promise((resolve, reject) => {
    let out = '';
    let err = '';
    const timer = setTimeout(() => reject(new Error(`child did not print ${line}; stderr=${err}`)), 5000);
    child.stdout.on('data', (chunk) => {
      out += chunk.toString();
      if (out.includes(line)) {
        clearTimeout(timer);
        resolve();
      }
    });
    child.stderr.on('data', (chunk) => {
      err += chunk.toString();
    });
    child.on('exit', (code) => {
      clearTimeout(timer);
      reject(new Error(`child exited early ${code}; stderr=${err}`));
    });
  });
}

function spawnHolder(profileDir) {
  const script = `
    import { ProfileLock } from ${JSON.stringify(lockModuleUrl)};
    await ProfileLock.acquire(${JSON.stringify(profileDir)}, { sessionId: 's_aaaaaaaaaaaa', mode: 'headless' });
    process.stdout.write('ready\\n');
    setInterval(() => {}, 1000);
  `;
  const child = spawn(process.execPath, ['--input-type=module', '-e', script], { stdio: ['ignore', 'pipe', 'pipe'] });
  return child;
}

describe('ProfileLock', () => {
  test('creates a private kernel socket and refuses a second holder', async () => {
    await store.create('work');
    const dir = store.dirFor('work');
    const lock = await ProfileLock.acquire(dir, { sessionId: 's_aaaaaaaaaaaa', mode: 'headless' });
    const sock = ProfileLock.endpointFor(dir);
    if (process.platform !== 'win32') {
      assert.equal(modeOf(fs.statSync(sock)), 0o600);
    }
    await assert.rejects(() => ProfileLock.acquire(dir, { sessionId: 's_bbbbbbbbbbbb' }), (err) => {
      assert.equal(err.code, 'profile_locked');
      assert.equal(err.details.holder.sessionId, 's_aaaaaaaaaaaa');
      return true;
    });
    await lock.release();
    const again = await ProfileLock.acquire(dir, { sessionId: 's_bbbbbbbbbbbb' });
    await again.release();
  });

  test('a second process cannot take an active profile', async () => {
    await store.create('work');
    const dir = store.dirFor('work');
    const child = spawnHolder(dir);
    try {
      await waitForLine(child, 'ready');
      await assert.rejects(() => ProfileLock.acquire(dir, { sessionId: 's_cccccccccccc' }), (err) => {
        assert.equal(err.code, 'profile_locked');
        assert.equal(err.details.holder.sessionId, 's_aaaaaaaaaaaa');
        return true;
      });
    } finally {
      child.kill('SIGKILL');
      await new Promise((resolve) => child.once('exit', resolve));
    }
  });

  test('cleans up a stale socket left by a killed holder', async () => {
    await store.create('work');
    const dir = store.dirFor('work');
    const child = spawnHolder(dir);
    await waitForLine(child, 'ready');
    child.kill('SIGKILL');
    await new Promise((resolve) => child.once('exit', resolve));
    if (process.platform !== 'win32') {
      assert.equal(fs.existsSync(ProfileLock.endpointFor(dir)), true);
    }
    const lock = await ProfileLock.acquire(dir, { sessionId: 's_dddddddddddd' });
    assert.equal((await ProfileLock.readHolder(dir)).sessionId, 's_dddddddddddd');
    await lock.release();
  });
});
