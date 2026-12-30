import crypto from 'node:crypto';
import fsp from 'node:fs/promises';
import path from 'node:path';
import { EXIT, LensError } from './errors.js';
import {
  ensurePrivateDir,
  pathExists,
  readJsonIfExists,
  removePath,
  writeJsonAtomic,
} from './fs-utils.js';
import { validateSessionId } from './names.js';
import { sessionsRoot } from './paths.js';
import { ProfileStore } from './profile-store.js';

export const SESSION_SCHEMA_VERSION = 1;
const MODES = new Set(['headless', 'headed']);

function newSessionId() {
  return `s_${crypto.randomBytes(6).toString('hex')}`;
}

function assertMode(mode) {
  if (!MODES.has(mode)) {
    throw new LensError('invalid_mode', 'Mode must be "headless" or "headed".', EXIT.USAGE);
  }
  return mode;
}

export class SessionStore {
  constructor({ root = sessionsRoot(), profiles = new ProfileStore() } = {}) {
    this.root = root;
    this.profiles = profiles;
    this.active = new Map();
  }

  dirFor(id) {
    validateSessionId(id);
    return path.join(this.root, id);
  }

  fileFor(id) {
    return path.join(this.dirFor(id), 'session.json');
  }

  stateFileFor(id) {
    return path.join(this.dirFor(id), 'state.json');
  }

  async create({ profile = null, ephemeral = false, mode = 'headless', ownerAgentId = null } = {}) {
    assertMode(mode);
    if (ephemeral && profile) {
      throw new LensError('invalid_session', 'An ephemeral session cannot be bound to a profile.', EXIT.USAGE);
    }
    if (!ephemeral && !profile) {
      throw new LensError('invalid_session', 'session.create needs --profile <name> or --ephemeral.', EXIT.USAGE);
    }
    if (profile) {
      await this.profiles.get(profile);
    }
    const id = newSessionId();
    const dir = this.dirFor(id);
    await ensurePrivateDir(this.root);
    await fsp.mkdir(dir, { mode: 0o700 });
    await ensurePrivateDir(dir);
    if (ephemeral) {
      await ensurePrivateDir(path.join(dir, 'ephemeral'));
    }
    const now = new Date().toISOString();
    const record = {
      schemaVersion: SESSION_SCHEMA_VERSION,
      id,
      profile: ephemeral ? null : profile,
      ephemeral: Boolean(ephemeral),
      ownerAgentId,
      mode,
      createdAt: now,
      lastUsedAt: null,
      lastStartedAt: null,
    };
    await writeJsonAtomic(this.fileFor(id), record);
    return record;
  }

  async #ids() {
    try {
      const entries = await fsp.readdir(this.root, { withFileTypes: true });
      return entries.filter((e) => e.isDirectory()).map((e) => e.name);
    } catch (err) {
      if (err.code === 'ENOENT') return [];
      throw err;
    }
  }

  async get(id) {
    validateSessionId(id);
    const record = await readJsonIfExists(this.fileFor(id));
    if (!record) {
      throw new LensError('session_not_found', `Session "${id}" not found.`, EXIT.FAILURE);
    }
    return record;
  }

  async list() {
    const ids = await this.#ids();
    const sessions = [];
    for (const id of ids) {
      try {
        validateSessionId(id);
      } catch {
        continue;
      }
      const record = await readJsonIfExists(this.fileFor(id));
      if (record) sessions.push({ ...record, running: this.active.has(id) });
    }
    return sessions.sort((a, b) => a.createdAt.localeCompare(b.createdAt));
  }

  async show(id) {
    const record = await this.get(id);
    const active = this.active.get(id) ?? null;
    return { session: record, running: active !== null, active: active ? { mode: active.mode, startedAt: active.startedAt } : null };
  }

  async storageDirFor(id) {
    const record = await this.get(id);
    return record.ephemeral ? path.join(this.dirFor(id), 'ephemeral') : this.profiles.dirFor(record.profile);
  }

  #lockTargetFor(record) {
    return record.ephemeral ? this.dirFor(record.id) : this.profiles.dirFor(record.profile);
  }

  async start(id, { mode } = {}) {
    const record = await this.get(id);
    const chosenMode = mode ? assertMode(mode) : record.mode;
    const current = this.active.get(id);
    if (current) {
      if (current.mode !== chosenMode) {
        throw new LensError(
          'session_mode_conflict',
          `Session "${id}" is already running in ${current.mode} mode.`,
          EXIT.FAILURE,
        );
      }
      return { sessionId: id, mode: current.mode, running: true, alreadyRunning: true };
    }
    const lock = await this.profiles.lockClass.acquire(this.#lockTargetFor(record), {
      sessionId: id,
      mode: chosenMode,
      profile: record.ephemeral ? null : record.profile,
    });
    const startedAt = new Date().toISOString();
    this.active.set(id, { lock, mode: chosenMode, startedAt });
    record.lastStartedAt = startedAt;
    record.lastUsedAt = startedAt;
    await writeJsonAtomic(this.fileFor(id), record);
    return { sessionId: id, mode: chosenMode, running: true, alreadyRunning: false };
  }

  async stop(id, { save = true, state = undefined } = {}) {
    const record = await this.get(id);
    const current = this.active.get(id);
    if (!current) {
      return { sessionId: id, running: false, alreadyStopped: true };
    }
    if (save && state !== undefined) {
      await this.saveState(id, state);
    }
    await current.lock.release();
    this.active.delete(id);
    record.lastUsedAt = new Date().toISOString();
    await writeJsonAtomic(this.fileFor(id), record);
    return { sessionId: id, running: false, alreadyStopped: false };
  }

  async saveState(id, state) {
    await this.get(id);
    const file = this.stateFileFor(id);
    await writeJsonAtomic(file, state);
    return { sessionId: id, stateFile: file };
  }

  async loadState(id) {
    await this.get(id);
    const state = await readJsonIfExists(this.stateFileFor(id));
    return { sessionId: id, state };
  }

  async delete(id, { confirm = false } = {}) {
    await this.get(id);
    if (!confirm) {
      throw new LensError(
        'confirmation_required',
        `Deleting session "${id}" removes its session directory. Re-run with --yes to confirm.`,
        EXIT.USAGE,
      );
    }
    if (this.active.has(id)) {
      throw new LensError('session_active', `Session "${id}" is running and cannot be deleted.`, EXIT.FAILURE);
    }
    const dir = this.dirFor(id);
    if (!(await pathExists(dir))) {
      throw new LensError('session_not_found', `Session "${id}" not found.`, EXIT.FAILURE);
    }
    await removePath(dir);
    return { deleted: id };
  }
}
