import fsp from 'node:fs/promises';
import path from 'node:path';
import { EXIT, LensError } from './errors.js';
import {
  assertProfilePath,
  ensurePrivateDir,
  pathExists,
  readJsonIfExists,
  removePath,
  writeJsonAtomic,
} from './fs-utils.js';
import { profileKey, validateProfileName } from './names.js';
import { profilesRoot, vaultRoot } from './paths.js';
import { ProfileLock } from './profile-lock.js';

export const PROFILE_SCHEMA_VERSION = 1;

export class ProfileStore {
  constructor({ root = profilesRoot(), vault = vaultRoot(), lockClass = ProfileLock } = {}) {
    this.root = root;
    this.vault = vault;
    this.lockClass = lockClass;
  }

  dirFor(name) {
    validateProfileName(name);
    return path.join(this.root, name);
  }

  fileFor(name) {
    return path.join(this.dirFor(name), 'profile.json');
  }

  async create(name, { ownerAgentId = null } = {}) {
    validateProfileName(name);
    await ensurePrivateDir(this.root);
    const existing = await this.#names();
    if (existing.some((entry) => profileKey(entry) === profileKey(name))) {
      throw new LensError('duplicate_profile', `Profile "${name}" already exists.`, EXIT.FAILURE);
    }
    const dir = this.dirFor(name);
    if (await pathExists(dir)) {
      throw new LensError('duplicate_profile', `Profile "${name}" already exists.`, EXIT.FAILURE);
    }
    await fsp.mkdir(dir, { mode: 0o700 });
    await ensurePrivateDir(dir);
    const now = new Date().toISOString();
    const profile = {
      schemaVersion: PROFILE_SCHEMA_VERSION,
      name,
      ownerAgentId,
      createdAt: now,
      lastUsedAt: null,
      defaultMode: 'headless',
      mailbox: null,
    };
    await writeJsonAtomic(this.fileFor(name), profile);
    return profile;
  }

  async #names() {
    try {
      const entries = await fsp.readdir(this.root, { withFileTypes: true });
      return entries.filter((e) => e.isDirectory()).map((e) => e.name);
    } catch (err) {
      if (err.code === 'ENOENT') return [];
      throw err;
    }
  }

  async exists(name) {
    validateProfileName(name);
    return (await readJsonIfExists(this.fileFor(name))) !== null;
  }

  async get(name) {
    validateProfileName(name);
    await assertProfilePath(this.root, this.dirFor(name));
    const profile = await readJsonIfExists(this.fileFor(name));
    if (!profile) {
      throw new LensError('profile_not_found', `Profile "${name}" not found.`, EXIT.FAILURE);
    }
    return profile;
  }

  async list() {
    const names = await this.#names();
    const profiles = [];
    for (const name of names.sort()) {
      try {
        validateProfileName(name);
      } catch {
        continue;
      }
      const profile = await readJsonIfExists(this.fileFor(name));
      if (!profile) continue;
      profiles.push(profile);
    }
    return profiles;
  }

  async show(name) {
    const profile = await this.get(name);
    const holder = await this.lockClass.readHolder(this.dirFor(name));
    return { profile, active: holder !== null, lock: holder };
  }

  async touch(name) {
    const profile = await this.get(name);
    profile.lastUsedAt = new Date().toISOString();
    await writeJsonAtomic(this.fileFor(name), profile);
    return profile;
  }

  async acquireLock(name, meta = {}) {
    await this.get(name);
    const dir = this.dirFor(name);
    await assertProfilePath(this.root, dir);
    return this.lockClass.acquire(dir, { profile: name, ...meta });
  }

  async delete(name, { confirm = false } = {}) {
    await this.get(name);
    if (!confirm) {
      throw new LensError(
        'confirmation_required',
        `Deleting profile "${name}" removes its directory and vault entry. Re-run with --yes to confirm.`,
        EXIT.USAGE,
      );
    }
    const holder = await this.lockClass.readHolder(this.dirFor(name));
    if (holder) {
      throw new LensError(
        'profile_locked',
        `Profile "${name}" is active and cannot be deleted.`,
        EXIT.FAILURE,
        { holder },
      );
    }
    await assertProfilePath(this.root, this.dirFor(name));
    await removePath(this.dirFor(name));
    const removedVault = [];
    for (const candidate of [name, `${name}.json`, `${name}.enc`]) {
      const target = path.join(this.vault, candidate);
      if (await removePath(target)) removedVault.push(target);
    }
    return { deleted: name, removedVault };
  }
}
