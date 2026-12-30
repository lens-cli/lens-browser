import crypto from 'node:crypto';
import fsp from 'node:fs/promises';
import path from 'node:path';
import { EXIT, LensError } from './errors.js';
import { ensurePrivateDir, readJsonIfExists, writeJsonAtomic } from './fs-utils.js';
import { lensHome } from './paths.js';

function tokenHash(token) {
  return crypto.createHash('sha256').update(token).digest('hex');
}

export class AgentIdentityStore {
  constructor({ root = path.join(lensHome(), 'agents') } = {}) {
    this.root = root;
  }

  fileFor(agentId) {
    return path.join(this.root, `${agentId}.json`);
  }

  async issue({ label = 'agent', agentId } = {}) {
    const id = agentId ?? `ag_${crypto.randomBytes(8).toString('hex')}`;
    const token = `agt_${crypto.randomBytes(32).toString('hex')}`;
    await ensurePrivateDir(this.root);
    const record = {
      schemaVersion: 1,
      agentId: id,
      label,
      tokenHash: tokenHash(token),
      createdAt: new Date().toISOString(),
    };
    await writeJsonAtomic(this.fileFor(id), record);
    return { agentId: id, token, label, createdAt: record.createdAt };
  }

  async authenticate(token) {
    if (typeof token !== 'string' || !token.startsWith('agt_')) return null;
    const expected = Buffer.from(tokenHash(token), 'hex');
    let entries = [];
    try {
      entries = await fsp.readdir(this.root);
    } catch (err) {
      if (err.code === 'ENOENT') return null;
      throw err;
    }
    for (const entry of entries) {
      if (!entry.endsWith('.json')) continue;
      const record = await readJsonIfExists(path.join(this.root, entry));
      if (!record?.tokenHash) continue;
      const candidate = Buffer.from(record.tokenHash, 'hex');
      if (candidate.length === expected.length && crypto.timingSafeEqual(candidate, expected)) {
        return { agentId: record.agentId, label: record.label, createdAt: record.createdAt };
      }
    }
    return null;
  }

  async list() {
    let entries = [];
    try {
      entries = await fsp.readdir(this.root);
    } catch (err) {
      if (err.code === 'ENOENT') return [];
      throw err;
    }
    const agents = [];
    for (const entry of entries) {
      if (!entry.endsWith('.json')) continue;
      const record = await readJsonIfExists(path.join(this.root, entry));
      if (!record) continue;
      agents.push({ agentId: record.agentId, label: record.label, createdAt: record.createdAt });
    }
    return agents;
  }

  async requireToken(token) {
    if (!token) {
      throw new LensError('unauthenticated', 'Agent identity token is required.', EXIT.FAILURE);
    }
    const identity = await this.authenticate(token);
    if (!identity) {
      throw new LensError('unauthenticated', 'Unknown agent identity token.', EXIT.FAILURE);
    }
    return identity;
  }
}
