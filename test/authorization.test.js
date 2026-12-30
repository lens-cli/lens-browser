import assert from 'node:assert/strict';
import fs from 'node:fs';
import { afterEach, beforeEach, describe, test } from 'node:test';
import { ApprovalManager } from '../src/approvals.js';
import { ACTIONS, AuthorizationPolicy } from '../src/authorization.js';
import { AuthorizedRuntime } from '../src/authorized-runtime.js';
import { EXIT, LensError } from '../src/errors.js';
import { AgentIdentityStore } from '../src/identity.js';
import { ProfileStore } from '../src/profile-store.js';
import { makeTempHome, modeOf } from './helpers.js';

let home;
let runtime;
let agentA;
let agentB;

beforeEach(async () => {
  home = makeTempHome();
  runtime = new AuthorizedRuntime();
  agentA = await runtime.issueAgent('agent-a');
  agentB = await runtime.issueAgent('agent-b');
});

afterEach(() => home.cleanup());

describe('agent identity', () => {
  test('issues a runtime token, authenticates it, and stores only its hash', async () => {
    const store = new AgentIdentityStore();
    const issued = await store.issue({ label: 'harness-1' });
    assert.match(issued.agentId, /^ag_[a-f0-9]{16}$/);
    assert.match(issued.token, /^agt_[a-f0-9]{64}$/);

    const identity = await store.authenticate(issued.token);
    assert.equal(identity.agentId, issued.agentId);
    assert.equal(identity.label, 'harness-1');
    assert.equal(await store.authenticate('agt_bogus'), null);

    const file = store.fileFor(issued.agentId);
    const raw = fs.readFileSync(file, 'utf8');
    assert.equal(raw.includes(issued.token), false);
    if (process.platform !== 'win32') assert.equal(modeOf(fs.statSync(file)), 0o600);
    const listed = await store.list();
    assert.ok(listed.some((entry) => entry.agentId === issued.agentId));
    assert.equal(JSON.stringify(listed).includes('token'), false);
  });

  test('rejects operations without a valid identity', async () => {
    await assert.rejects(() => runtime.createProfile(null, 'work'), (err) => {
      assert.equal(err.code, 'unauthenticated');
      return true;
    });
    await assert.rejects(() => runtime.selectProfile('agt_invalid', 'work'), (err) => err.code === 'unauthenticated');
    await assert.rejects(() => runtime.createProfile(undefined, 'work'), (err) => err.code === 'unauthenticated');
  });
});

describe('per-agent authorization matrix', () => {
  test('default deny across agents for every protected action', () => {
    const policy = new AuthorizationPolicy();
    const resource = { type: 'profile', id: 'work', ownerAgentId: 'ag_owner' };
    for (const action of ACTIONS) {
      const resourceForAction =
        action.startsWith('session')
          ? { type: 'session', id: 's_aaaaaaaaaaaa', ownerAgentId: 'ag_owner', profileId: 'work' }
          : resource;
      const decision = policy.authorize({ agentId: 'ag_other', action, resource: resourceForAction });
      assert.equal(decision.allowed, false, `${action} should deny`);
      assert.equal(decision.reason, 'no_grant');
    }
  });

  test('an explicit scoped grant allows only the granted action and is revocable immediately', () => {
    const policy = new AuthorizationPolicy();
    const resource = { type: 'vault', id: 'work', ownerAgentId: 'ag_owner' };
    const grant = policy.grant({ agentId: 'ag_other', action: 'vault.read', resourceType: 'vault', resourceId: 'work' });
    assert.equal(policy.authorize({ agentId: 'ag_other', action: 'vault.read', resource }).allowed, true);
    assert.equal(policy.authorize({ agentId: 'ag_other', action: 'vault.write', resource }).allowed, false);
    policy.revoke(grant.id);
    assert.equal(policy.authorize({ agentId: 'ag_other', action: 'vault.read', resource }).allowed, false);
  });

  test('unknown action, invalid resource, and missing identity are denied', () => {
    const policy = new AuthorizationPolicy();
    const resource = { type: 'profile', id: 'work', ownerAgentId: 'ag_owner' };
    assert.equal(policy.authorize({ agentId: 'ag_owner', action: 'root.everything', resource }).reason, 'unknown_action');
    assert.equal(policy.authorize({ agentId: 'ag_owner', action: 'profile.select', resource: null }).reason, 'invalid_resource');
    assert.equal(policy.authorize({ agentId: null, action: 'profile.select', resource }).reason, 'missing_identity');
  });

  test('expired grants stop authorizing', () => {
    let now = 1000;
    const policy = new AuthorizationPolicy({ now: () => now });
    const resource = { type: 'mailbox', id: 'work', ownerAgentId: 'ag_owner' };
    policy.grant({ agentId: 'ag_other', action: 'mailbox.read', resourceType: 'mailbox', resourceId: 'work', ttlMs: 500 });
    assert.equal(policy.authorize({ agentId: 'ag_other', action: 'mailbox.read', resource }).allowed, true);
    now += 600;
    assert.equal(policy.authorize({ agentId: 'ag_other', action: 'mailbox.read', resource }).allowed, false);
  });
});

describe('AuthorizedRuntime operations', () => {
  test('owner can create/select profiles and control own sessions; other agent is denied', async () => {
    await runtime.createProfile(agentA.token, 'work');
    assert.equal((await runtime.selectProfile(agentA.token, 'work')).name, 'work');
    const session = await runtime.createSession(agentA.token, { profile: 'work' });
    await runtime.startSession(agentA.token, session.id);
    await runtime.stopSession(agentA.token, session.id);

    await assert.rejects(() => runtime.selectProfile(agentB.token, 'work'), (err) => err.code === 'unauthorized');
    await assert.rejects(() => runtime.deleteProfile(agentB.token, 'work', { confirm: true }), (err) => err.code === 'unauthorized');
    await assert.rejects(
      () => runtime.exportProfile(agentB.token, 'work', { outPath: 'x', confirm: true }),
      (err) => err.code === 'unauthorized',
    );
    const exported = await runtime.exportProfile(agentA.token, 'work', { outPath: `${home.dir}/work.lensprofile`, confirm: true });
    assert.equal(exported.profile, 'work');
    await assert.rejects(() => runtime.createSession(agentB.token, { profile: 'work' }), (err) => err.code === 'unauthorized');
    await assert.rejects(() => runtime.startSession(agentB.token, session.id), (err) => err.code === 'unauthorized');
    await assert.rejects(() => runtime.saveSessionState(agentB.token, session.id, { a: 1 }), (err) => err.code === 'unauthorized');
    await assert.rejects(() => runtime.deleteSession(agentB.token, session.id, { confirm: true }), (err) => err.code === 'unauthorized');
    assert.equal((await runtime.profiles.get('work')).ownerAgentId, agentA.agentId);
  });

  test('grants on a profile apply to sessions sharing that profile and revoke immediately', async () => {
    const profiles = new ProfileStore();
    const runtimeA = new AuthorizedRuntime({ profiles });
    const a = await runtimeA.issueAgent('owner');
    const b = await runtimeA.issueAgent('helper');
    await runtimeA.createProfile(a.token, 'work');
    const session = await runtimeA.createSession(a.token, { profile: 'work' });

    await assert.rejects(() => runtimeA.startSession(b.token, session.id));
    const grant = runtimeA.policy.grant({
      agentId: b.agentId,
      action: 'session.control',
      resourceType: 'profile',
      resourceId: 'work',
    });
    const started = await runtimeA.startSession(b.token, session.id);
    assert.equal(started.running, true);
    await runtimeA.stopSession(b.token, session.id);
    runtimeA.policy.revoke(grant.id);
    await assert.rejects(() => runtimeA.startSession(b.token, session.id), (err) => err.code === 'unauthorized');
  });

  test('authorization decisions are logged without tokens or hashes', async () => {
    await runtime.createProfile(agentA.token, 'work');
    await assert.rejects(() => runtime.selectProfile(agentB.token, 'work'));
    const log = JSON.stringify(runtime.policy.decisions);
    assert.equal(log.includes(agentA.token), false);
    assert.equal(log.includes(agentB.token), false);
    assert.match(log, /"action":"profile\.select"/);
    assert.match(log, /"allowed":false/);
  });
});

describe('host-mediated approvals', () => {
  test('mints only from host channels and enforces single-use bound descriptors', () => {
    const approvals = new ApprovalManager();
    for (const badChannel of ['page', 'page_js', 'mailbox', 'agent', undefined, 'cli_agent']) {
      assert.throws(
        () =>
          approvals.issue({
            hostChannel: badChannel,
            action: 'click',
            origin: 'https://example.com',
            sessionId: 's_aaaaaaaaaaaa',
          }),
        (err) => {
          assert.ok(err instanceof LensError);
          assert.equal(err.code, 'approval_source_forbidden');
          assert.equal(err.exitCode, EXIT.FAILURE);
          return true;
        },
      );
    }

    const issued = approvals.issue({
      hostChannel: 'host_cli',
      action: '  Click   Submit ',
      origin: 'https://Example.com:443/path?q=1',
      sessionId: 's_aaaaaaaaaaaa',
      resource: 'button#submit',
    });
    const good = approvals.verify({
      token: issued.token,
      action: 'click submit',
      origin: 'https://example.com',
      sessionId: 's_aaaaaaaaaaaa',
      resource: 'button#submit',
    });
    assert.equal(good.allowed, true);
    assert.equal(good.reason, 'approved');

    const replay = approvals.verify({
      token: issued.token,
      action: 'click submit',
      origin: 'https://example.com',
      sessionId: 's_aaaaaaaaaaaa',
      resource: 'button#submit',
    });
    assert.equal(replay.allowed, false);
    assert.equal(replay.reason, 'already_used');
  });

  test('denies descriptor mismatch and expired tokens', () => {
    let now = 10_000;
    const approvals = new ApprovalManager({ ttlMs: 1000, now: () => now });
    const issued = approvals.issue({
      hostChannel: 'host_dashboard',
      action: 'delete profile',
      origin: 'https://example.com',
      sessionId: 's_aaaaaaaaaaaa',
    });
    assert.equal(
      approvals.verify({ token: issued.token, action: 'delete profile', origin: 'https://evil.test', sessionId: 's_aaaaaaaaaaaa' }).reason,
      'descriptor_mismatch',
    );
    assert.equal(
      approvals.verify({ token: issued.token, action: 'delete profile', origin: 'https://example.com', sessionId: 's_bbbbbbbbbbbb' }).reason,
      'descriptor_mismatch',
    );
    now += 1500;
    assert.equal(
      approvals.verify({ token: issued.token, action: 'delete profile', origin: 'https://example.com', sessionId: 's_aaaaaaaaaaaa' }).reason,
      'expired',
    );
  });

  test('approval decisions never contain the token', () => {
    const approvals = new ApprovalManager();
    const issued = approvals.issue({
      hostChannel: 'operator_tty',
      action: 'click',
      origin: 'https://example.com',
      sessionId: 's_aaaaaaaaaaaa',
    });
    approvals.verify({ token: issued.token, action: 'click', origin: 'https://example.com', sessionId: 's_aaaaaaaaaaaa' });
    const log = JSON.stringify(approvals.decisions);
    assert.equal(log.includes(issued.token), false);
    assert.equal(log.includes('apr_'), false);
  });
});
