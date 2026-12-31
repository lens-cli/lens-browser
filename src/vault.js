import { execFile, spawn } from 'node:child_process';
import crypto from 'node:crypto';
import path from 'node:path';
import { promisify } from 'node:util';
import { EXIT, LensError } from './errors.js';
import { ensurePrivateDir, readJsonIfExists, writeJsonAtomic } from './fs-utils.js';
import { validateProfileName } from './names.js';
import { vaultRoot } from './paths.js';

const execFileAsync = promisify(execFile);

const VAULT_SCHEMA_VERSION = 1;
const VAULT_CIPHER = 'aes-256-gcm';
const DEFAULT_KDF = Object.freeze({ N: 1 << 14, r: 8, p: 1 });
const KEYCHAIN_SERVICE = 'lens-browser-vault';

function runCommand(command, args, { stdin, timeoutMs = 5000 } = {}) {
  return new Promise((resolve, reject) => {
    const child = spawn(command, args, { stdio: ['pipe', 'pipe', 'pipe'] });
    let stdout = '';
    let stderr = '';
    const timer = setTimeout(() => {
      child.kill('SIGKILL');
      reject(new Error(`${command} timed out`));
    }, timeoutMs);
    child.stdout.on('data', (chunk) => {
      stdout += chunk.toString();
    });
    child.stderr.on('data', (chunk) => {
      stderr += chunk.toString();
    });
    child.once('error', (err) => {
      clearTimeout(timer);
      reject(err);
    });
    child.once('exit', (code) => {
      clearTimeout(timer);
      resolve({ code, stdout, stderr });
    });
    if (stdin !== undefined) child.stdin.write(stdin);
    child.stdin.end();
  });
}

function deriveKey(passphrase, salt, params) {
  return crypto.scryptSync(Buffer.from(passphrase, 'utf8'), salt, 32, {
    N: params.N,
    r: params.r,
    p: params.p,
    maxmem: 256 * 1024 * 1024,
  });
}

export function createOsKeychainProvider({ service = KEYCHAIN_SERVICE, platform = process.platform } = {}) {
  const provider = {
    available: false,
    async get(profile) {
      if (platform === 'darwin') {
        try {
          const { stdout } = await execFileAsync('security', ['find-generic-password', '-s', service, '-a', profile, '-w'], {
            timeout: 4000,
          });
          const value = stdout.trim();
          return value.length > 0 ? value : null;
        } catch {
          return null;
        }
      }
      if (platform === 'linux') {
        try {
          const { stdout } = await execFileAsync('secret-tool', ['lookup', 'service', service, 'account', profile], {
            timeout: 4000,
          });
          const value = stdout.trim();
          return value.length > 0 ? value : null;
        } catch {
          return null;
        }
      }
      if (platform === 'win32') {
        const script = [
          '$v = New-Object Windows.Security.Credentials.PasswordVault',
          `try { $c = $v.Retrieve('${service}', $env:LENS_VAULT_ACCOUNT); Write-Output $c.Password } catch { }`,
        ].join('; ');
        const result = await runCommand('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', script], {
          stdin: '',
        });
        const value = result.stdout.trim();
        return result.code === 0 && value.length > 0 ? value : null;
      }
      return null;
    },
    async set(profile, secret) {
      if (platform === 'darwin') {
        // Passing -w last makes security read the password from stdin, keeping it out of argv.
        const result = await runCommand('security', ['add-generic-password', '-U', '-s', service, '-a', profile, '-w'], {
          stdin: `${secret}\n${secret}\n`,
        });
        if (result.code !== 0) throw new Error(`security add-generic-password failed: ${result.stderr.trim()}`);
        return;
      }
      if (platform === 'linux') {
        const result = await runCommand(
          'secret-tool',
          ['store', '--label', `Lens Browser vault (${profile})`, 'service', service, 'account', profile],
          { stdin: `${secret}\n` },
        );
        if (result.code !== 0) throw new Error(`secret-tool store failed: ${result.stderr.trim()}`);
        return;
      }
      if (platform === 'win32') {
        const script = [
          '$v = New-Object Windows.Security.Credentials.PasswordVault',
          `try { $v.Remove($v.Retrieve('${service}', $env:LENS_VAULT_ACCOUNT)) } catch { }`,
          '$pw = [Console]::In.ReadLine()',
          `$v.Add((New-Object Windows.Security.Credentials.PasswordCredential('${service}', $env:LENS_VAULT_ACCOUNT, $pw)))`,
        ].join('; ');
        const result = await runCommand('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', script], {
          stdin: `${secret}\n`,
        });
        if (result.code !== 0) throw new Error('Windows Credential Manager write failed.');
        return;
      }
      throw new Error('No OS keychain provider on this platform.');
    },
  };
  provider.available = ['darwin', 'linux', 'win32'].includes(platform);
  return provider;
}

function emptyData() {
  return { schemaVersion: 1, credentials: {}, notes: {} };
}

function corrupt(message = 'Vault failed authentication; refusing to decrypt.') {
  return new LensError('vault_corrupt', message, EXIT.FAILURE);
}

export class Vault {
  constructor({
    profile,
    root = vaultRoot(),
    keychain = undefined,
    passphrase = process.env.LENS_VAULT_PASSPHRASE,
    kdf = DEFAULT_KDF,
  } = {}) {
    this.profile = validateProfileName(profile);
    this.root = root;
    this.keychain = keychain === undefined ? createOsKeychainProvider() : keychain;
    this.passphrase = passphrase;
    this.kdf = kdf;
  }

  filePath() {
    return path.join(this.root, `${this.profile}.vault`);
  }

  async #readRaw() {
    const file = this.filePath();
    const raw = await readJsonIfExists(file).catch(() => {
      throw corrupt();
    });
    if (raw === null) return null;
    if (typeof raw !== 'object' || raw.profile !== this.profile || raw.cipher !== VAULT_CIPHER) {
      throw corrupt();
    }
    return raw;
  }

  async #resolveKey(meta) {
    if (meta.kdf === 'os-keychain') {
      const keyHex = this.keychain?.available ? await this.keychain.get(this.profile) : null;
      if (!keyHex) {
        throw new LensError(
          'vault_key_unavailable',
          'Vault key is not available in the OS keychain; refusing to open the vault.',
          EXIT.FAILURE,
        );
      }
      const key = Buffer.from(keyHex, 'hex');
      if (key.length !== 32) throw corrupt('Vault key in keychain is malformed.');
      return key;
    }
    if (meta.kdf === 'scrypt') {
      if (!this.passphrase) {
        throw new LensError(
          'vault_locked',
          'This vault requires LENS_VAULT_PASSPHRASE; failing closed.',
          EXIT.FAILURE,
        );
      }
      const params = meta.kdfParams ?? {};
      if (!params.salt || !Number.isInteger(params.N) || !Number.isInteger(params.r) || !Number.isInteger(params.p)) {
        throw corrupt();
      }
      return deriveKey(this.passphrase, Buffer.from(params.salt, 'base64'), params);
    }
    throw corrupt('Unknown vault key derivation mode.');
  }

  async #newKey() {
    if (this.keychain?.available) {
      const key = crypto.randomBytes(32);
      try {
        await this.keychain.set(this.profile, key.toString('hex'));
        return { key, kdf: 'os-keychain', kdfParams: null };
      } catch {
        // fall through to explicit passphrase mode
      }
    }
    if (this.passphrase) {
      const salt = crypto.randomBytes(16);
      const params = { salt: salt.toString('base64'), ...this.kdf };
      return { key: deriveKey(this.passphrase, salt, params), kdf: 'scrypt', kdfParams: params };
    }
    throw new LensError(
      'vault_locked',
      'No OS keychain and no LENS_VAULT_PASSPHRASE configured; vault is fail-closed.',
      EXIT.FAILURE,
    );
  }

  async #load() {
    const raw = await this.#readRaw();
    if (!raw) {
      const created = await this.#newKey();
      return { data: emptyData(), key: created.key, meta: { kdf: created.kdf, kdfParams: created.kdfParams } };
    }
    const key = await this.#resolveKey(raw);
    let data;
    try {
      const decipher = crypto.createDecipheriv(VAULT_CIPHER, key, Buffer.from(raw.iv, 'base64'));
      decipher.setAAD(Buffer.from(`lens-vault:${this.profile}`));
      decipher.setAuthTag(Buffer.from(raw.tag, 'base64'));
      const plaintext = Buffer.concat([decipher.update(Buffer.from(raw.ciphertext, 'base64')), decipher.final()]);
      data = JSON.parse(plaintext.toString('utf8'));
    } catch {
      throw corrupt();
    }
    if (!data || typeof data !== 'object' || !data.credentials || !data.notes) {
      throw corrupt();
    }
    return { data, key, meta: { kdf: raw.kdf, kdfParams: raw.kdfParams ?? null } };
  }

  async #save(data, key, meta) {
    await ensurePrivateDir(this.root);
    const iv = crypto.randomBytes(12);
    const cipher = crypto.createCipheriv(VAULT_CIPHER, key, iv);
    cipher.setAAD(Buffer.from(`lens-vault:${this.profile}`));
    const ciphertext = Buffer.concat([cipher.update(JSON.stringify(data), 'utf8'), cipher.final()]);
    const record = {
      schemaVersion: VAULT_SCHEMA_VERSION,
      profile: this.profile,
      kdf: meta.kdf,
      kdfParams: meta.kdfParams,
      cipher: VAULT_CIPHER,
      iv: iv.toString('base64'),
      tag: cipher.getAuthTag().toString('base64'),
      ciphertext: ciphertext.toString('base64'),
    };
    await writeJsonAtomic(this.filePath(), record);
  }

  async storeCredential({ origin, username, password, totp = null, recoveryNotes = null }) {
    if (typeof origin !== 'string' || origin.trim().length === 0) {
      throw new LensError('invalid_vault_entry', 'Credential origin is required.', EXIT.USAGE);
    }
    if (typeof username !== 'string' || typeof password !== 'string') {
      throw new LensError('invalid_vault_entry', 'Credential username and password must be strings.', EXIT.USAGE);
    }
    const { data, key, meta } = await this.#load();
    const updatedAt = new Date().toISOString();
    data.credentials[origin] = { username, password, totp, recoveryNotes, updatedAt };
    await this.#save(data, key, meta);
    return { profile: this.profile, origin, username, updatedAt };
  }

  async getCredential(origin) {
    const { data } = await this.#load();
    return data.credentials[origin] ?? null;
  }

  async listCredentials() {
    const { data } = await this.#load();
    return Object.entries(data.credentials).map(([origin, entry]) => ({
      origin,
      username: entry.username,
      hasTotp: Boolean(entry.totp),
      hasRecoveryNotes: Boolean(entry.recoveryNotes),
      updatedAt: entry.updatedAt,
    }));
  }

  async deleteCredential(origin) {
    const { data, key, meta } = await this.#load();
    if (!(origin in data.credentials)) return { deleted: false };
    delete data.credentials[origin];
    await this.#save(data, key, meta);
    return { deleted: true };
  }

  async storeNote(name, value) {
    if (typeof name !== 'string' || name.length === 0) {
      throw new LensError('invalid_vault_entry', 'Note name is required.', EXIT.USAGE);
    }
    const { data, key, meta } = await this.#load();
    data.notes[name] = { value: String(value), updatedAt: new Date().toISOString() };
    await this.#save(data, key, meta);
    return { profile: this.profile, name };
  }

  async getNote(name) {
    const { data } = await this.#load();
    return data.notes[name]?.value ?? null;
  }

  async listNotes() {
    const { data } = await this.#load();
    return Object.keys(data.notes).sort();
  }
}
