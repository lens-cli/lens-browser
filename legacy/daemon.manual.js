import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import fs from 'node:fs';
import fsp from 'node:fs/promises';
import net from 'node:net';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';
import { afterEach, beforeEach, describe, test } from 'node:test';
import { connectDaemon, spawnDaemonProcess, waitForDaemon } from '../src/daemon-client.js';
import { ProfileLock } from '../src/profile-lock.js';
import { ProfileStore } from '../src/profile-store.js';
import { SessionStore } from '../src/session-store.js';
import { daemonEndpoint, daemonRegistryPath, daemonTokenPath, runtimeDir } from '../src/runtime-paths.js';
import { makeTempHome, modeOf } from './helpers.js';

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const execFileAsync = promisify(execFile);
const cliBin = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../bin/lens-browser.js');

async function runCli(args) {
  const { stdout } = await execFileAsync(process.execPath, [cliBin, ...args], {
    env: { ...process.env, LENS_HOME: home.dir },
    encoding: 'utf8',
  });
  return JSON.parse(stdout);
}

let home;
let daemons;
let profiles;
let sessions;

async function startDaemon(extraEnv = {}) {
  const child = spawnDaemonProcess({
    env: { LENS_HOME: home.dir, LENS_IDLE_TIMEOUT_MS: '15000', ...extraEnv },
    detached: false,
  });
  daemons.push(child);
  const client = await waitForDaemon({ timeoutMs: 5000 });
  return { child, client };
}

async function waitFor(predicate, { timeoutMs = 6000, intervalMs = 50 } = {}) {
  const started = Date.now();
  while (Date.now() - started < timeoutMs) {
    if (await predicate()) return true;
    await sleep(intervalMs);
  }
  return false;
}

beforeEach(async () => {
  home = makeTempHome();
  daemons = [];
  profiles = new ProfileStore();
  sessions = new SessionStore({ profiles });
  await profiles.create('work');
  await profiles.create('play');
});

afterEach(async () => {
  for (const child of daemons) {
    if (child.pid) {
      try {
        process.kill(child.pid, 'SIGKILL');
      } catch {}
    }
  }
  await sleep(80);
  home.cleanup();
});

describe('daemon endpoint trust and singleton', () => {
  test('creates a private runtime dir, socket, and token; rejects bad auth', async () => {
    const { client } = await startDaemon();
    const info = await client.request('status');
    assert.equal(info.daemonId, client.info.daemonId);
    if (process.platform !== 'win32') {
      assert.equal(modeOf(fs.statSync(runtimeDir())), 0o700);
      assert.equal(modeOf(fs.statSync(daemonEndpoint())), 0o600);
      assert.equal(modeOf(fs.statSync(daemonTokenPath())), 0o600);
    }

    const badToken = await new Promise((resolve) => {
      const socket = net.connect(daemonEndpoint());
      let buffer = '';
      socket.setEncoding('utf8');
      socket.on('connect', () => {
        socket.write(`${JSON.stringify({ id: 0, type: 'hello', token: 'wrong-token', pid: process.pid })}\n`);
      });
      socket.on('data', (chunk) => {
        buffer += chunk;
        if (buffer.includes('\n')) {
          socket.end();
          resolve(JSON.parse(buffer.split('\n')[0]));
        }
      });
    });
    assert.equal(badToken.ok, false);
    assert.equal(badToken.error.code, 'unauthenticated');

    if (process.platform !== 'win32') {
      const tokenRecord = JSON.parse(fs.readFileSync(daemonTokenPath(), 'utf8'));
      const wrongUid = await new Promise((resolve) => {
        const socket = net.connect(daemonEndpoint());
        let buffer = '';
        socket.setEncoding('utf8');
        socket.on('connect', () => {
          socket.write(
            `${JSON.stringify({ id: 0, type: 'hello', token: tokenRecord.token, pid: process.pid, uid: process.getuid() + 1 })}\n`,
          );
        });
        socket.on('data', (chunk) => {
          buffer += chunk;
          if (buffer.includes('\n')) {
            socket.end();
            resolve(JSON.parse(buffer.split('\n')[0]));
          }
        });
      });
      assert.equal(wrongUid.ok, false);
      assert.equal(wrongUid.error.code, 'peer_uid_mismatch');
    }
    client.close();
  });

  test('simultaneous daemon starts produce one daemon and refuse the second', async () => {
    const { client: first } = await startDaemon();
    const second = spawnDaemonProcess({ env: { LENS_HOME: home.dir }, detached: false });
    daemons.push(second);
    const exitCode = await new Promise((resolve) => {
      const timer = setTimeout(() => resolve('timeout'), 4000);
      second.once('exit', (code) => {
        clearTimeout(timer);
        resolve(code);
      });
    });
    assert.notEqual(exitCode, 0);
    assert.notEqual(exitCode, 'timeout');
    const registry = JSON.parse(fs.readFileSync(daemonRegistryPath(), 'utf8'));
    assert.equal(registry.daemonId, first.info.daemonId);
    const again = await connectDaemon();
    assert.equal((await again.request('status')).daemonId, first.info.daemonId);
    first.close();
    again.close();
  });

  test('cleans up a stale socket and registry after confirming the recorded daemon is dead', async () => {
    const dir = path.join(home.dir, 'run');
    await fsp.mkdir(dir, { recursive: true, mode: 0o700 });
    await fsp.writeFile(path.join(dir, 'daemon.sock'), 'stale');
    await fsp.writeFile(path.join(dir, 'daemon.token'), JSON.stringify({ schemaVersion: 1, token: 'old' }));
    await fsp.writeFile(
      path.join(dir, 'daemon.json'),
      JSON.stringify({ schemaVersion: 1, daemonId: 'd_stale', pid: 999999, startedAt: new Date(0).toISOString() }),
    );

    const { client } = await startDaemon();
    const info = await client.request('status');
    assert.notEqual(info.daemonId, 'd_stale');
    assert.notEqual(info.pid, 999999);
    client.close();
  });
});

describe('daemon CLI connect and close', () => {
  test('daemon.connect attaches to the running daemon and daemon.close shuts it down cleanly', async () => {
    const { client } = await startDaemon();
    const daemonPid = client.info.pid;
    const connected = await runCli(['daemon.connect', '--json']);
    assert.equal(connected.connected, true);
    assert.equal(connected.daemon.daemonId, client.info.daemonId);
    const closed = await runCli(['daemon.close', '--json']);
    assert.equal(closed.stopping, true);
    const exited = await waitFor(async () => {
      try {
        process.kill(daemonPid, 0);
        return false;
      } catch {
        return true;
      }
    }, { timeoutMs: 5000 });
    assert.equal(exited, true);
    client.close();
  });
});

describe('daemon session lifecycle', () => {
  test('multiple profiles and ephemeral sessions run concurrently; one profile serializes', async () => {
    const { client } = await startDaemon();
    const a = await sessions.create({ profile: 'work' });
    const b = await sessions.create({ profile: 'work' });
    const c = await sessions.create({ profile: 'play' });
    const e = await sessions.create({ ephemeral: true });

    const startedA = await client.request('session.start', { sessionId: a.id });
    assert.equal(startedA.running, true);
    await assert.rejects(() => client.request('session.start', { sessionId: b.id }), (err) => err.code === 'profile_locked');
    const startedC = await client.request('session.start', { sessionId: c.id });
    const startedE = await client.request('session.start', { sessionId: e.id });
    assert.equal(startedC.running, true);
    assert.equal(startedE.running, true);

    const status = await client.request('session.status', { sessionId: a.id });
    assert.equal(status.running, true);
    assert.ok(status.active.supervisorPid > 0);
    assert.ok(status.active.childPid > 0);

    await client.request('session.stop', { sessionId: a.id });
    const startedB = await client.request('session.start', { sessionId: b.id });
    assert.equal(startedB.running, true);
    await client.request('session.stop', { sessionId: b.id });
    await client.request('session.stop', { sessionId: c.id });
    await client.request('session.stop', { sessionId: e.id });
    client.close();
  });

  test('idle session saves state and exits; next start restores it', async () => {
    const { client } = await startDaemon({ LENS_IDLE_TIMEOUT_MS: '300' });
    const s = await sessions.create({ profile: 'work' });
    await client.request('session.start', { sessionId: s.id });
    await client.request('session.setState', { sessionId: s.id, state: { cookies: [{ name: 'sid', value: 'abc' }] } });

    const stopped = await waitFor(async () => {
      const status = await client.request('session.status', { sessionId: s.id });
      return status.running === false;
    }, { timeoutMs: 5000 });
    assert.equal(stopped, true);

    const lock = await ProfileLock.acquire(profiles.dirFor('work'));
    await lock.release();

    const saved = await sessions.loadState(s.id);
    assert.deepEqual(saved.state, { cookies: [{ name: 'sid', value: 'abc' }] });

    const restarted = await client.request('session.start', { sessionId: s.id });
    assert.equal(restarted.running, true);
    assert.deepEqual(restarted.restoredState, { cookies: [{ name: 'sid', value: 'abc' }] });
    await client.request('session.stop', { sessionId: s.id });
    client.close();
  });
});

describe('daemon crash supervision', () => {
  test('killing the daemon lets the supervisor kill its child and release the profile lock', async () => {
    const { client } = await startDaemon();
    const s = await sessions.create({ profile: 'work' });
    const started = await client.request('session.start', { sessionId: s.id });
    const daemonPid = client.info.pid;
    assert.ok(started.supervisorPid > 0);
    assert.ok(started.childPid > 0);

    assert.doesNotThrow(() => process.kill(started.childPid, 0));
    await assert.rejects(() => ProfileLock.acquire(profiles.dirFor('work')), (err) => err.code === 'profile_locked');

    process.kill(daemonPid, 'SIGKILL');
    client.close();

    const released = await waitFor(async () => {
      try {
        const lock = await ProfileLock.acquire(profiles.dirFor('work'));
        await lock.release();
        return true;
      } catch {
        return false;
      }
    }, { timeoutMs: 6000 });
    assert.equal(released, true);

    const childGone = await waitFor(async () => {
      try {
        process.kill(started.childPid, 0);
        return false;
      } catch {
        return true;
      }
    }, { timeoutMs: 3000 });
    assert.equal(childGone, true);

    const restarted = await startDaemon();
    const info = await restarted.client.request('status');
    assert.notEqual(info.pid, daemonPid);
    restarted.client.close();
  });
});
