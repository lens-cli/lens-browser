import crypto from 'node:crypto';
import fsp from 'node:fs/promises';
import net from 'node:net';
import path from 'node:path';
import { EXIT, LensError } from './errors.js';

const PROBE_TIMEOUT_MS = 500;

function lockEndpoint(profileDir) {
  if (process.platform === 'win32') {
    const hash = crypto.createHash('sha256').update(profileDir).digest('hex').slice(0, 32);
    return `\\\\.\\pipe\\lens-profile-${hash}`;
  }
  return path.join(profileDir, 'lock.sock');
}

function probeHolder(endpoint) {
  return new Promise((resolve) => {
    const socket = net.connect(endpoint);
    let raw = '';
    const timer = setTimeout(() => {
      socket.destroy();
      resolve(null);
    }, PROBE_TIMEOUT_MS);
    socket.on('data', (chunk) => {
      raw += chunk.toString();
    });
    socket.on('end', () => {
      clearTimeout(timer);
      try {
        resolve(JSON.parse(raw));
      } catch {
        resolve(null);
      }
    });
    socket.on('error', () => {
      clearTimeout(timer);
      resolve(null);
    });
  });
}

function listenServer(endpoint) {
  return new Promise((resolve, reject) => {
    const server = net.createServer((socket) => {
      socket.end(JSON.stringify(server.lensHolder));
    });
    server.once('error', reject);
    server.listen(endpoint, () => {
      server.removeListener('error', reject);
      server.unref();
      resolve(server);
    });
  });
}

export class ProfileLock {
  constructor(server, endpoint, meta) {
    this.server = server;
    this.endpoint = endpoint;
    this.holder = meta;
    server.lensHolder = meta;
  }

  static endpointFor(profileDir) {
    return lockEndpoint(profileDir);
  }

  static async readHolder(profileDir) {
    return probeHolder(lockEndpoint(profileDir));
  }

  static async isActive(profileDir) {
    return (await probeHolder(lockEndpoint(profileDir))) !== null;
  }

  static async acquire(profileDir, meta = {}) {
    const endpoint = lockEndpoint(profileDir);
    const holder = { pid: process.pid, startedAt: new Date().toISOString(), ...meta };
    for (let attempt = 0; attempt < 2; attempt += 1) {
      try {
        const server = await listenServer(endpoint);
        if (process.platform !== 'win32') {
          await fsp.chmod(endpoint, 0o600);
        }
        return new ProfileLock(server, endpoint, holder);
      } catch (err) {
        if (err.code !== 'EADDRINUSE') {
          throw new LensError('profile_lock_error', `Could not acquire profile lock: ${err.message}`, EXIT.FAILURE);
        }
        const existing = await probeHolder(endpoint);
        if (existing) {
          throw new LensError(
            'profile_locked',
            `Profile is already active (pid ${existing.pid ?? 'unknown'}${existing.sessionId ? `, session ${existing.sessionId}` : ''}).`,
            EXIT.FAILURE,
            { holder: existing },
          );
        }
        if (process.platform === 'win32' || attempt > 0) {
          throw new LensError('profile_locked', 'Profile is already active.', EXIT.FAILURE);
        }
        await fsp.unlink(endpoint).catch(() => {});
      }
    }
    throw new LensError('profile_locked', 'Profile is already active.', EXIT.FAILURE);
  }

  async release() {
    if (!this.server) return;
    const server = this.server;
    this.server = null;
    await new Promise((resolve) => server.close(() => resolve()));
    if (process.platform !== 'win32') {
      await fsp.unlink(this.endpoint).catch(() => {});
    }
  }
}
