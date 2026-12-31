import assert from 'node:assert/strict';
import fs from 'node:fs';
import fsp from 'node:fs/promises';
import { afterEach, beforeEach, describe, test } from 'node:test';
import { EXIT } from '../src/errors.js';
import { Vault } from '../src/vault.js';
import { makeTempHome, modeOf } from './helpers.js';

let home;

function fakeKeychain({ available = true } = {}) {
  const store = new Map();
  return {
    available,
    store,
    async get(profile) {
      return store.get(profile) ?? null;
    },
    async set(profile, key) {
      store.set(profile, key);
    },
  };
}

beforeEach(() => {
  home = makeTempHome();
  delete process.env.LENS_VAULT_PASSPHRASE;
});

afterEach(() => home.cleanup());

describe('vault fail-closed behavior', () => {
  test('without keychain or passphrase, access fails closed', async () => {
    const vault = new Vault({ profile: 'work', keychain: fakeKeychain({ available: false }) });
    await assert.rejects(
      () => vault.storeCredential({ origin: 'https://example.com', username: 'me', password: 'secret' }),
      (err) => {
        assert.equal(err.code, 'vault_locked');
        assert.equal(err.exitCode, EXIT.FAILURE);
        return true;
      },
    );
  });

  test('an existing keychain vault fails closed when the key is missing from the keychain', async () => {
    const keychain = fakeKeychain();
    const vault = new Vault({ profile: 'work', keychain });
    await vault.storeCredential({ origin: 'https://example.com', username: 'me', password: 'secret' });
    const emptyKeychain = fakeKeychain();
    const reopened = new Vault({ profile: 'work', keychain: emptyKeychain });
    await assert.rejects(() => reopened.getCredential('https://example.com'), (err) => {
      assert.equal(err.code, 'vault_key_unavailable');
      return true;
    });
  });
});

describe('passphrase vault', () => {
  test('round-trips credentials and notes with an scrypt-derived key, keeping secrets out of files', async () => {
    const passphrase = 'correct horse battery staple';
    const keychain = fakeKeychain({ available: false });
    const vault = new Vault({ profile: 'work', keychain, passphrase });
    const stored = await vault.storeCredential({
      origin: 'https://example.com',
      username: 'agent@example.com',
      password: 'SUPER_SECRET_PASSWORD_1',
      totp: 'JBSWY3DPEHPK3PXP',
      recoveryNotes: 'RECOVERY_SECRET_1',
    });
    assert.equal(stored.origin, 'https://example.com');
    assert.equal(stored.username, 'agent@example.com');
    assert.equal(JSON.stringify(stored).includes('SUPER_SECRET_PASSWORD_1'), false);

    await vault.storeNote('recovery', 'NOTE_SECRET_1');
    const credential = await vault.getCredential('https://example.com');
    assert.equal(credential.password, 'SUPER_SECRET_PASSWORD_1');
    assert.equal(credential.totp, 'JBSWY3DPEHPK3PXP');
    assert.equal(credential.recoveryNotes, 'RECOVERY_SECRET_1');
    assert.equal(await vault.getNote('recovery'), 'NOTE_SECRET_1');

    const listed = await vault.listCredentials();
    assert.equal(listed.length, 1);
    assert.equal(JSON.stringify(listed).includes('SUPER_SECRET_PASSWORD_1'), false);
    assert.equal(listed[0].hasTotp, true);

    const file = vault.filePath();
    const raw = fs.readFileSync(file, 'utf8');
    for (const secret of ['SUPER_SECRET_PASSWORD_1', 'NOTE_SECRET_1', 'RECOVERY_SECRET_1', 'JBSWY3DPEHPK3PXP', passphrase]) {
      assert.equal(raw.includes(secret), false, `vault file leaked ${secret}`);
    }
    const record = JSON.parse(raw);
    assert.equal(record.kdf, 'scrypt');
    assert.equal(record.cipher, 'aes-256-gcm');
    if (process.platform !== 'win32') assert.equal(modeOf(fs.statSync(file)), 0o600);

    const reopened = new Vault({ profile: 'work', keychain, passphrase });
    assert.equal((await reopened.getCredential('https://example.com')).password, 'SUPER_SECRET_PASSWORD_1');
  });

  test('wrong passphrase fails closed as vault_corrupt without leaking the secret', async () => {
    const keychain = fakeKeychain({ available: false });
    const vault = new Vault({ profile: 'work', keychain, passphrase: 'right-passphrase' });
    await vault.storeCredential({ origin: 'https://example.com', username: 'me', password: 'pw' });
    const wrong = new Vault({ profile: 'work', keychain, passphrase: 'wrong-passphrase' });
    await assert.rejects(() => wrong.getCredential('https://example.com'), (err) => {
      assert.equal(err.code, 'vault_corrupt');
      assert.equal(err.message.includes('wrong-passphrase'), false);
      assert.equal(err.message.includes('pw'), false);
      return true;
    });
  });

  test('reads the passphrase from LENS_VAULT_PASSPHRASE when not passed explicitly', async () => {
    const keychain = fakeKeychain({ available: false });
    process.env.LENS_VAULT_PASSPHRASE = 'env-passphrase';
    const vault = new Vault({ profile: 'work', keychain });
    await vault.storeNote('k', 'v');
    delete process.env.LENS_VAULT_PASSPHRASE;
    const reopened = new Vault({ profile: 'work', keychain });
    await assert.rejects(() => reopened.getNote('k'), (err) => err.code === 'vault_locked');
    const withEnv = new Vault({ profile: 'work', keychain, passphrase: 'env-passphrase' });
    assert.equal(await withEnv.getNote('k'), 'v');
  });
});

describe('OS keychain vault', () => {
  test('uses keychain-held key and round-trips without passphrase', async () => {
    const keychain = fakeKeychain();
    const vault = new Vault({ profile: 'work', keychain });
    await vault.storeCredential({ origin: 'https://example.com', username: 'me', password: 'KEYCHAIN_SECRET_1' });
    assert.equal(keychain.store.has('work'), true);
    const raw = fs.readFileSync(vault.filePath(), 'utf8');
    assert.equal(JSON.parse(raw).kdf, 'os-keychain');
    assert.equal(raw.includes('KEYCHAIN_SECRET_1'), false);
    assert.equal(raw.includes(keychain.store.get('work')), false);

    const reopened = new Vault({ profile: 'work', keychain });
    assert.equal((await reopened.getCredential('https://example.com')).password, 'KEYCHAIN_SECRET_1');
  });
});

describe('vault tampering', () => {
  test('tampered ciphertext or tag fails closed with vault_corrupt', async () => {
    const keychain = fakeKeychain();
    const vault = new Vault({ profile: 'work', keychain });
    await vault.storeCredential({ origin: 'https://example.com', username: 'me', password: 'pw' });
    const file = vault.filePath();
    const record = JSON.parse(await fsp.readFile(file, 'utf8'));
    const bytes = Buffer.from(record.ciphertext, 'base64');
    bytes[0] ^= 0xff;
    record.ciphertext = bytes.toString('base64');
    await fsp.writeFile(file, JSON.stringify(record));
    await assert.rejects(() => vault.getCredential('https://example.com'), (err) => err.code === 'vault_corrupt');

    await fsp.writeFile(file, '{not json');
    await assert.rejects(() => vault.getCredential('https://example.com'), (err) => err.code === 'vault_corrupt');
  });

  test('a vault copied to another profile fails authentication', async () => {
    const keychain = fakeKeychain();
    const work = new Vault({ profile: 'work', keychain });
    await work.storeCredential({ origin: 'https://example.com', username: 'me', password: 'pw' });
    const record = JSON.parse(await fsp.readFile(work.filePath(), 'utf8'));
    record.profile = 'play';
    await fsp.mkdir(work.root, { recursive: true, mode: 0o700 });
    await fsp.writeFile(new Vault({ profile: 'play', keychain }).filePath(), JSON.stringify(record));
    const playKeychain = fakeKeychain();
    playKeychain.store.set('play', keychain.store.get('work'));
    const play = new Vault({ profile: 'play', keychain: playKeychain });
    await assert.rejects(() => play.getCredential('https://example.com'), (err) => err.code === 'vault_corrupt');
  });
});
