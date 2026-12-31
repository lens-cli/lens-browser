import assert from 'node:assert/strict';
import fsp from 'node:fs/promises';
import path from 'node:path';
import { afterEach, beforeEach, describe, test } from 'node:test';
import { EXIT } from '../src/errors.js';
import {
  DirectoryMailboxProvider,
  LensMailCliProvider,
  ManualMailboxProvider,
  completeEmailVerification,
  pairMailbox,
  verificationCodeFromMessage,
  verificationLinkFromMessage,
} from '../src/mailbox.js';
import {
  assertCodeSubmissionOrigin,
  canonicalOrigin,
  validateVerificationLink,
} from '../src/origins.js';
import { ProfileStore } from '../src/profile-store.js';
import { makeTempHome } from './helpers.js';

let home;

beforeEach(() => {
  home = makeTempHome();
});

afterEach(() => home.cleanup());

describe('origin validation', () => {
  test('canonicalOrigin normalizes case and default ports', () => {
    assert.equal(canonicalOrigin('https://Example.COM:443/verify?x=1'), 'https://example.com');
    assert.equal(canonicalOrigin('https://example.com:8443/path'), 'https://example.com:8443');
    assert.equal(canonicalOrigin('http://localhost:3000/a'), 'http://localhost:3000');
  });

  test('accepts same-origin HTTPS redirect chains', async () => {
    const redirects = {
      'https://example.com/verify?t=1': 'https://example.com/welcome?t=1',
      'https://example.com/welcome?t=1': null,
    };
    const result = await validateVerificationLink('https://example.com/verify?t=1', 'https://example.com', {
      followRedirect: async (url) => redirects[url] ?? null,
    });
    assert.equal(result.ok, true);
    assert.equal(result.hops.length, 2);
  });

  test('rejects non-HTTPS links, cross-origin redirects, punycode lookalikes, and redirect loops', async () => {
    await assert.rejects(
      () => validateVerificationLink('http://example.com/verify', 'https://example.com', { followRedirect: async () => null }),
      (err) => err.code === 'untrusted_verification_link' && err.details.reason === 'not_https',
    );
    await assert.rejects(
      () =>
        validateVerificationLink('https://example.com/verify', 'https://example.com', {
          followRedirect: async (url) => (url === 'https://example.com/verify' ? 'https://evil.test/steal' : null),
        }),
      (err) => err.code === 'untrusted_verification_link' && err.details.reason === 'origin_mismatch',
    );
    await assert.rejects(
      () =>
        validateVerificationLink('https://xn--exmple-cua.com/verify', 'https://example.com', {
          followRedirect: async () => null,
        }),
      (err) => err.code === 'untrusted_verification_link' && err.details.reason === 'punycode_lookalike',
    );
    await assert.rejects(
      () =>
        validateVerificationLink('https://example.com/loop', 'https://example.com', {
          followRedirect: async () => 'https://example.com/loop',
        }),
      (err) => err.code === 'untrusted_verification_link' && err.details.reason === 'too_many_redirects',
    );
  });

  test('codes may only be submitted to the expected signup origin', () => {
    assert.equal(assertCodeSubmissionOrigin('https://example.com/signup', 'https://example.com'), 'https://example.com');
    assert.throws(
      () => assertCodeSubmissionOrigin('https://evil.test/signup', 'https://example.com'),
      (err) => err.code === 'untrusted_code_submission' && err.exitCode === EXIT.FAILURE,
    );
  });
});

describe('Lens Mail provider (default)', () => {
  test('completes email verification without a human step', async () => {
    const calls = [];
    const runner = async (args) => {
      calls.push(args);
      if (args[0] === 'temp') return JSON.stringify({ address: 'agent-abc@lenscli.com' });
      if (args[0] === 'wait') {
        return JSON.stringify({
          id: 'msg-1',
          from: 'no-reply@example.com',
          subject: 'Verify your email',
          text: 'Your verification code is 123456',
        });
      }
      return '{}';
    };
    const provider = new LensMailCliProvider({ runner, prefix: 'signup-agent' });
    const address = await provider.provision();
    assert.equal(address, 'agent-abc@lenscli.com');

    const submitted = [];
    const result = await completeEmailVerification({
      provider,
      expectedOrigin: 'https://example.com',
      from: 'no-reply@example.com',
      subject: 'Verify',
      pageUrl: 'https://example.com/verify',
      submit: async ({ code, url }) => submitted.push({ code, url }),
    });
    assert.equal(result.code, '123456');
    assert.equal(result.origin, 'https://example.com');
    assert.deepEqual(submitted, [{ code: '123456', url: 'https://example.com/verify' }]);
    const waitArgs = calls.find((args) => args[0] === 'wait');
    assert.ok(waitArgs.includes('--from'));
    assert.ok(waitArgs.includes('no-reply@example.com'));
    assert.ok(waitArgs.includes('--subject'));
    assert.ok(calls.some((args) => args[0] === 'temp'));
  });

  test('timeout reports mailbox state', async () => {
    const provider = new LensMailCliProvider({
      runner: async (args) => (args[0] === 'wait' ? JSON.stringify({ messages: [] }) : '{}'),
      address: 'agent@lenscli.com',
    });
    await assert.rejects(() => provider.waitForMessage({ timeoutMs: 1000 }), (err) => {
      assert.equal(err.code, 'mailbox_timeout');
      assert.equal(err.exitCode, EXIT.TIMEOUT);
      assert.equal(err.details.provider, 'lens-mail');
      assert.equal(err.details.address, 'agent@lenscli.com');
      return true;
    });
  });
});

describe('non-Lens provider (directory forwarding)', () => {
  test('completes verification with a forwarding drop, proving Lens Mail is optional', async () => {
    const dir = path.join(home.dir, 'drops');
    await fsp.mkdir(dir, { recursive: true });
    await fsp.writeFile(
      path.join(dir, 'message.json'),
      JSON.stringify({
        id: 'drop-1',
        from: 'auth@example.com',
        subject: 'Your code',
        text: 'Enter 654321 to finish signing up.',
      }),
    );
    const provider = new DirectoryMailboxProvider({ dir, address: 'forward@example.test' });
    const submitted = [];
    const result = await completeEmailVerification({
      provider,
      expectedOrigin: 'https://example.com',
      from: 'auth@example.com',
      timeoutMs: 1000,
      pageUrl: 'https://example.com/confirm',
      submit: async ({ code }) => submitted.push(code),
    });
    assert.equal(result.code, '654321');
    assert.deepEqual(submitted, ['654321']);
  });

  test('rejects code submission from a different page origin', async () => {
    const dir = path.join(home.dir, 'drops2');
    await fsp.mkdir(dir, { recursive: true });
    await fsp.writeFile(
      path.join(dir, 'message.json'),
      JSON.stringify({ id: 'o', from: 'auth@example.com', subject: 'Code', text: 'code 111222' }),
    );
    const provider = new DirectoryMailboxProvider({ dir });
    await assert.rejects(
      () =>
        completeEmailVerification({
          provider,
          expectedOrigin: 'https://example.com',
          timeoutMs: 500,
          pageUrl: 'https://evil.test/confirm',
          submit: async () => {
            throw new Error('must not submit');
          },
        }),
      (err) => err.code === 'untrusted_code_submission',
    );
  });

  test('wait respects timeout and reports mailbox state', async () => {
    const dir = path.join(home.dir, 'empty-drops');
    await fsp.mkdir(dir, { recursive: true });
    const provider = new DirectoryMailboxProvider({ dir, address: 'forward@example.test', pollIntervalMs: 10 });
    const started = Date.now();
    await assert.rejects(() => provider.waitForMessage({ timeoutMs: 80 }), (err) => {
      assert.equal(err.code, 'mailbox_timeout');
      assert.equal(err.details.provider, 'directory-forwarding');
      assert.equal(err.details.address, 'forward@example.test');
      assert.ok(err.details.state, 'expected mailbox state in error details');
      return true;
    });
    assert.ok(Date.now() - started >= 70);
  });
});

describe('manual mailbox and pairing', () => {
  test('manual handoff provider returns an operator-supplied message', async () => {
    const provider = new ManualMailboxProvider({
      address: 'op@example.test',
      fetchMessage: async () => ({ from: 'site@example.com', subject: 'Verify', text: 'code 333444' }),
    });
    const message = await provider.waitForMessage({ timeoutMs: 500 });
    assert.equal(verificationCodeFromMessage(provider, message), '333444');
  });

  test('pairing is explicit and visible in profile.show', async () => {
    const store = new ProfileStore();
    await store.create('work');
    const provider = new LensMailCliProvider({ address: 'paired@lenscli.com' });
    const paired = await pairMailbox(store, 'work', provider);
    assert.deepEqual(paired.mailbox, { provider: 'lens-mail', address: 'paired@lenscli.com' });
    const shown = await store.show('work');
    assert.deepEqual(shown.profile.mailbox, { provider: 'lens-mail', address: 'paired@lenscli.com' });
  });

  test('chooses only an origin-valid link from untrusted message content', async () => {
    const provider = new DirectoryMailboxProvider({ dir: home.dir });
    const message = {
      id: 'm1',
      text: 'Click https://evil.test/reset or https://example.com/verify?token=abc to confirm',
    };
    const link = await verificationLinkFromMessage(provider, message, 'https://example.com', {
      followRedirect: async () => null,
    });
    assert.equal(link.url, 'https://example.com/verify?token=abc');
    await assert.rejects(
      () =>
        verificationLinkFromMessage(
          provider,
          { id: 'm2', text: 'Click https://evil.test/verify?token=abc' },
          'https://example.com',
          { followRedirect: async () => null },
        ),
      (err) => {
        assert.equal(err.code, 'untrusted_verification_link');
        assert.equal(err.details.failures.length, 1);
        return true;
      },
    );
  });
});
