import assert from 'node:assert/strict';
import fs from 'node:fs';
import { afterEach, beforeEach, describe, test } from 'node:test';
import { ProfileStore } from '../src/profile-store.js';
import { SessionStore } from '../src/session-store.js';
import { makeTempHome } from './helpers.js';

let home;
let profiles;
let sessions;

beforeEach(async () => {
  home = makeTempHome();
  profiles = new ProfileStore();
  sessions = new SessionStore({ profiles });
  await profiles.create('work');
  await profiles.create('play');
});

afterEach(() => home.cleanup());

describe('session.create', () => {
  test('binds a session to a profile or creates an isolated ephemeral session', async () => {
    const bound = await sessions.create({ profile: 'work' });
    assert.equal(bound.profile, 'work');
    assert.equal(bound.ephemeral, false);
    assert.equal(bound.mode, 'headless');

    const ephemeral = await sessions.create({ ephemeral: true, mode: 'headed' });
    assert.equal(ephemeral.profile, null);
    assert.equal(ephemeral.ephemeral, true);
    assert.equal(ephemeral.mode, 'headed');

    const listed = await sessions.list();
    assert.equal(listed.length, 2);
    assert.ok(fs.existsSync(sessions.dirFor(ephemeral.id)));
  });

  test('rejects invalid combinations and unknown profiles', async () => {
    await assert.rejects(() => sessions.create({}), (err) => err.code === 'invalid_session');
    await assert.rejects(() => sessions.create({ profile: 'work', ephemeral: true }), (err) => err.code === 'invalid_session');
    await assert.rejects(() => sessions.create({ profile: 'ghost' }), (err) => err.code === 'profile_not_found');
    await assert.rejects(() => sessions.create({ profile: 'work', mode: 'sideways' }), (err) => err.code === 'invalid_mode');
  });
});

describe('session state isolation and persistence', () => {
  test('state files are separate per session and survive a new store instance', async () => {
    const a = await sessions.create({ profile: 'work' });
    const a2 = await sessions.create({ profile: 'work' });
    const b = await sessions.create({ profile: 'play' });
    const e = await sessions.create({ ephemeral: true });
    assert.equal(await sessions.storageDirFor(a.id), await sessions.storageDirFor(a2.id));
    assert.notEqual(await sessions.storageDirFor(a.id), await sessions.storageDirFor(b.id));
    assert.notEqual(await sessions.storageDirFor(a.id), await sessions.storageDirFor(e.id));
    assert.notEqual(sessions.stateFileFor(a.id), sessions.stateFileFor(b.id));
    assert.notEqual(sessions.stateFileFor(a.id), sessions.stateFileFor(e.id));

    await sessions.saveState(a.id, { cookies: [{ name: 'session', value: 'abc' }] });
    await sessions.saveState(e.id, { cookies: [] });

    const reopened = new SessionStore({ profiles: new ProfileStore() });
    assert.deepEqual((await reopened.loadState(a.id)).state, { cookies: [{ name: 'session', value: 'abc' }] });
    assert.deepEqual((await reopened.loadState(e.id)).state, { cookies: [] });
    assert.equal((await reopened.loadState(b.id)).state, null);
  });
});

describe('session.start and locking', () => {
  test('starting a session twice is idempotent', async () => {
    const s = await sessions.create({ profile: 'work' });
    const first = await sessions.start(s.id);
    assert.equal(first.alreadyRunning, false);
    const second = await sessions.start(s.id);
    assert.equal(second.alreadyRunning, true);
    assert.equal(second.mode, 'headless');
  });

  test('two sessions on one profile serialize; distinct profiles and ephemerals run concurrently', async () => {
    const a = await sessions.create({ profile: 'work' });
    const b = await sessions.create({ profile: 'work' });
    const c = await sessions.create({ profile: 'play' });
    const e1 = await sessions.create({ ephemeral: true });
    const e2 = await sessions.create({ ephemeral: true });

    await sessions.start(a.id);
    await assert.rejects(() => sessions.start(b.id), (err) => {
      assert.equal(err.code, 'profile_locked');
      return true;
    });
    await sessions.start(c.id);
    await sessions.start(e1.id);
    await sessions.start(e2.id);

    await sessions.stop(a.id);
    const started = await sessions.start(b.id);
    assert.equal(started.alreadyRunning, false);
  });

  test('mode conflict on a running session fails clearly', async () => {
    const s = await sessions.create({ profile: 'work' });
    await sessions.start(s.id, { mode: 'headless' });
    await assert.rejects(() => sessions.start(s.id, { mode: 'headed' }), (err) => {
      assert.equal(err.code, 'session_mode_conflict');
      return true;
    });
  });

  test('stop saves state when supplied and releases the lock', async () => {
    const s = await sessions.create({ profile: 'work' });
    await sessions.start(s.id);
    await sessions.stop(s.id, { state: { saved: true } });
    assert.deepEqual((await sessions.loadState(s.id)).state, { saved: true });
    const next = await sessions.create({ profile: 'work' });
    await sessions.start(next.id);
  });
});

describe('session.delete', () => {
  test('requires confirmation and refuses while running', async () => {
    const s = await sessions.create({ profile: 'work' });
    await assert.rejects(() => sessions.delete(s.id), (err) => err.code === 'confirmation_required');
    await sessions.start(s.id);
    await assert.rejects(() => sessions.delete(s.id, { confirm: true }), (err) => err.code === 'session_active');
    await sessions.stop(s.id);
    const result = await sessions.delete(s.id, { confirm: true });
    assert.equal(result.deleted, s.id);
    assert.equal(fs.existsSync(sessions.dirFor(s.id)), false);
  });
});
