import { fork } from 'node:child_process';
import crypto from 'node:crypto';
import { execFileSync } from 'node:child_process';
import fsp from 'node:fs/promises';
import net from 'node:net';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { EXIT, LensError } from './errors.js';
import { ensurePrivateDir, readJsonIfExists, removePath, writeJsonAtomic } from './fs-utils.js';
import { ProfileStore } from './profile-store.js';
import { SessionStore } from './session-store.js';
import {
  daemonEndpoint,
  daemonRegistryPath,
  daemonTokenPath,
  runtimeDir,
} from './runtime-paths.js';

const SUPERVISOR_ENTRY = fileURLToPath(new URL('./supervisor-entry.js', import.meta.url));
const REGISTRY_SCHEMA_VERSION = 1;

function randomToken() {
  return crypto.randomBytes(32).toString('hex');
}

function tokenMatches(expected, candidate) {
  if (typeof expected !== 'string' || typeof candidate !== 'string') return false;
  const a = Buffer.from(expected);
  const b = Buffer.from(candidate);
  return a.length === b.length && crypto.timingSafeEqual(a, b);
}

function isProcessAlive(pid) {
  if (!Number.isInteger(pid) || pid <= 0) return false;
  try {
    process.kill(pid, 0);
    return true;
  } catch (err) {
    return err.code === 'EPERM';
  }
}

function claimedPeerUid(pid) {
  if (process.platform === 'win32' || !Number.isInteger(pid) || pid <= 0) return null;
  try {
    const out = execFileSync('ps', ['-o', 'uid=', '-p', String(pid)], { encoding: 'utf8', timeout: 1500 }).trim();
    if (!out) return null;
    return Number(out.split('\n')[0].trim());
  } catch {
    return null;
  }
}

function probeEndpoint(endpoint) {
  return new Promise((resolve) => {
    const socket = net.connect(endpoint);
    const timer = setTimeout(() => {
      socket.destroy();
      resolve(false);
    }, 500);
    socket.once('connect', () => {
      clearTimeout(timer);
      socket.destroy();
      resolve(true);
    });
    socket.once('error', () => {
      clearTimeout(timer);
      resolve(false);
    });
  });
}

function listenServer(endpoint) {
  return new Promise((resolve, reject) => {
    const server = net.createServer();
    server.once('error', reject);
    server.listen(endpoint, () => {
      server.removeListener('error', reject);
      resolve(server);
    });
  });
}

export class DaemonServer {
  constructor({ idleTimeoutMs = Number(process.env.LENS_IDLE_TIMEOUT_MS ?? 30 * 60 * 1000), profiles = new ProfileStore(), sessions = null, endpoint, tokenPath, registryPath, runtimeDirectory } = {}) {
    this.idleTimeoutMs = idleTimeoutMs;
    this.profiles = profiles;
    this.sessions = sessions ?? new SessionStore({ profiles });
    this.endpoint = endpoint ?? daemonEndpoint();
    this.tokenPath = tokenPath ?? daemonTokenPath();
    this.registryPath = registryPath ?? daemonRegistryPath();
    this.runtimeDirectory = runtimeDirectory ?? runtimeDir();
    this.token = null;
    this.server = null;
    this.sessionsActive = new Map();
    this.connections = new Set();
    this.idleTimer = null;
    this.daemonId = `d_${crypto.randomBytes(8).toString('hex')}`;
    this.startedAt = null;
    this.closing = false;
  }

  async start() {
    await ensurePrivateDir(this.runtimeDirectory);
    for (let attempt = 0; attempt < 2; attempt += 1) {
      try {
        this.server = await listenServer(this.endpoint);
      } catch (err) {
        if (err.code !== 'EADDRINUSE') throw err;
        if (await probeEndpoint(this.endpoint)) {
          throw new LensError('daemon_running', 'A Lens Browser daemon is already running on this endpoint.', EXIT.FAILURE);
        }
        const registry = await readJsonIfExists(this.registryPath);
        if (registry && isProcessAlive(registry.pid)) {
          throw new LensError('daemon_running', `Daemon pid ${registry.pid} still holds the endpoint lease.`, EXIT.FAILURE);
        }
        if (attempt > 0) {
          throw new LensError('daemon_running', 'Could not claim the daemon endpoint after stale cleanup.', EXIT.FAILURE);
        }
        await removePath(this.endpoint);
        await removePath(this.registryPath);
        await removePath(this.tokenPath);
      }
      if (this.server) break;
    }
    if (process.platform !== 'win32') {
      await fsp.chmod(this.endpoint, 0o600);
    }
    this.token = randomToken();
    await writeJsonAtomic(this.tokenPath, { schemaVersion: 1, token: this.token });
    this.startedAt = new Date().toISOString();
    await writeJsonAtomic(this.registryPath, {
      schemaVersion: REGISTRY_SCHEMA_VERSION,
      daemonId: this.daemonId,
      pid: process.pid,
      startedAt: this.startedAt,
      endpoint: this.endpoint,
    });
    this.server.on('connection', (socket) => this.#handleConnection(socket));
    const pollMs = Math.max(20, Math.min(250, Math.floor(this.idleTimeoutMs / 4)));
    this.idleTimer = setInterval(() => {
      this.#reapIdle().catch(() => {});
    }, pollMs);
    this.idleTimer.unref();
    return this.info();
  }

  info() {
    return {
      daemonId: this.daemonId,
      pid: process.pid,
      startedAt: this.startedAt,
      endpoint: this.endpoint,
      idleTimeoutMs: this.idleTimeoutMs,
      activeSessions: [...this.sessionsActive.keys()],
    };
  }

  #handleConnection(socket) {
    let buffer = '';
    let authenticated = false;
    this.connections.add(socket);
    socket.once('close', () => this.connections.delete(socket));
    socket.setEncoding('utf8');
    socket.on('data', (chunk) => {
      buffer += chunk;
      let index;
      while ((index = buffer.indexOf('\n')) !== -1) {
        const line = buffer.slice(0, index).trim();
        buffer = buffer.slice(index + 1);
        if (!line) continue;
        let message;
        try {
          message = JSON.parse(line);
        } catch {
          socket.write(`${JSON.stringify({ id: null, ok: false, error: { code: 'bad_json', message: 'Invalid JSON.' } })}\n`);
          continue;
        }
        if (!authenticated) {
          const auth = this.#authenticate(message);
          if (!auth.ok) {
            socket.write(`${JSON.stringify({ id: message.id ?? null, ok: false, error: auth.error })}\n`);
            socket.end();
            return;
          }
          authenticated = true;
          socket.write(`${JSON.stringify({ id: message.id ?? null, ok: true, result: this.info() })}\n`);
          continue;
        }
        this.#dispatch(message, socket).catch((err) => {
          socket.write(
            `${JSON.stringify({
              id: message.id ?? null,
              ok: false,
              error: { code: err.code ?? 'daemon_error', message: err.message ?? String(err), details: err.details },
            })}\n`,
          );
        });
      }
    });
    socket.on('error', () => {});
  }

  #authenticate(message) {
    // Node's named-pipe server exposes no per-pipe DACL controls; on Windows the
    // user-private runtime dir ACL plus the per-daemon token gate access.
    if (message?.type !== 'hello') return { ok: false, error: { code: 'unauthenticated', message: 'Expected hello.' } };
    if (typeof message.token !== 'string' || !tokenMatches(this.token, message.token)) {
      return { ok: false, error: { code: 'unauthenticated', message: 'Invalid daemon token.' } };
    }
    if (process.platform !== 'win32' && typeof process.getuid === 'function') {
      const ownUid = process.getuid();
      if (message.uid !== undefined && message.uid !== ownUid) {
        return { ok: false, error: { code: 'peer_uid_mismatch', message: 'Peer uid does not match daemon uid.' } };
      }
      if (message.pid !== undefined) {
        const uid = claimedPeerUid(message.pid);
        if (uid !== null && uid !== ownUid) {
          return { ok: false, error: { code: 'peer_uid_mismatch', message: 'Peer process uid does not match daemon uid.' } };
        }
      }
    }
    return { ok: true };
  }

  async #dispatch(message, socket) {
    const { id, method, params = {} } = message;
    const result = await this.handleRequest(method, params);
    socket.write(`${JSON.stringify({ id: id ?? null, ok: true, result })}\n`);
  }

  async handleRequest(method, params = {}) {
    switch (method) {
      case 'status':
        return this.info();
      case 'session.list':
        return { sessions: await this.#listSessions() };
      case 'session.status':
        return this.#sessionStatus(params.sessionId);
      case 'session.start':
        return this.#startSession(params.sessionId, { mode: params.mode });
      case 'session.stop':
        return this.#stopSession(params.sessionId, { save: params.save !== false });
      case 'session.setState':
        return this.#setSessionState(params.sessionId, params.state);
      case 'session.loadState':
        return this.sessions.loadState(params.sessionId);
      case 'shutdown':
        setImmediate(() => this.stop().catch(() => {}));
        return { stopping: true };
      default:
        throw new LensError('unknown_method', `Unknown daemon method: ${method}`, EXIT.USAGE);
    }
  }

  async #listSessions() {
    const records = await this.sessions.list();
    return records.map((record) => ({ ...record, running: this.sessionsActive.has(record.id) }));
  }

  #sessionStatus(sessionId) {
    const active = this.sessionsActive.get(sessionId);
    return {
      sessionId,
      running: Boolean(active),
      active: active
        ? { mode: active.mode, startedAt: active.startedAt, supervisorPid: active.supervisorPid, childPid: active.childPid }
        : null,
    };
  }

  #touch(sessionId) {
    const active = this.sessionsActive.get(sessionId);
    if (active) active.lastActivity = Date.now();
  }

  async #startSession(sessionId, { mode } = {}) {
    const record = await this.sessions.get(sessionId);
    const chosenMode = mode ?? record.mode;
    if (chosenMode !== 'headless' && chosenMode !== 'headed') {
      throw new LensError('invalid_mode', 'Mode must be "headless" or "headed".', EXIT.USAGE);
    }
    const existing = this.sessionsActive.get(sessionId);
    if (existing) {
      if (existing.mode !== chosenMode) {
        throw new LensError('session_mode_conflict', `Session "${sessionId}" is already running in ${existing.mode} mode.`, EXIT.FAILURE);
      }
      existing.lastActivity = Date.now();
      return { sessionId, mode: existing.mode, running: true, alreadyRunning: true, supervisorPid: existing.supervisorPid, childPid: existing.childPid, restoredState: existing.state };
    }
    const lockDir = record.ephemeral ? this.sessions.dirFor(sessionId) : this.profiles.dirFor(record.profile);
    this.#touch(sessionId);
    const supervisor = await this.#spawnSupervisor({
      lockDir,
      sessionId,
      mode: chosenMode,
      profile: record.ephemeral ? null : record.profile,
    });
    const saved = await this.sessions.loadState(sessionId);
    const active = {
      sessionId,
      mode: chosenMode,
      supervisor,
      state: saved.state ?? null,
      startedAt: new Date().toISOString(),
      lastActivity: Date.now(),
      supervisorPid: supervisor.pid,
      childPid: supervisor.childPid,
    };
    this.sessionsActive.set(sessionId, active);
    record.lastStartedAt = active.startedAt;
    record.lastUsedAt = active.startedAt;
    await writeJsonAtomic(this.sessions.fileFor(sessionId), record);
    return {
      sessionId,
      mode: chosenMode,
      running: true,
      alreadyRunning: false,
      supervisorPid: active.supervisorPid,
      childPid: active.childPid,
      restoredState: active.state,
    };
  }

  #spawnSupervisor(config) {
    return new Promise((resolve, reject) => {
      const child = fork(SUPERVISOR_ENTRY, [], {
        env: { ...process.env, LENS_SUPERVISOR_CONFIG: JSON.stringify(config) },
        stdio: ['ignore', 'ignore', 'ignore', 'ipc'],
      });
      let settled = false;
      const timer = setTimeout(() => {
        if (settled) return;
        settled = true;
        child.kill('SIGKILL');
        reject(new LensError('supervisor_timeout', 'Supervisor did not become ready.', EXIT.FAILURE));
      }, 5000);
      child.on('message', (message) => {
        if (settled) return;
        if (message?.type === 'ready') {
          settled = true;
          clearTimeout(timer);
          child.childPid = message.childPid;
          resolve(child);
        } else if (message?.type === 'error') {
          settled = true;
          clearTimeout(timer);
          reject(new LensError(message.code ?? 'supervisor_error', message.message ?? 'Supervisor failed.', EXIT.FAILURE));
        }
      });
      child.once('exit', (code) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        reject(new LensError('supervisor_exit', `Supervisor exited early with code ${code}.`, EXIT.FAILURE));
      });
    });
  }

  async #stopSupervisor(active) {
    const child = active.supervisor;
    if (!child || child.exitCode !== null) return;
    await new Promise((resolve) => {
      const timer = setTimeout(() => {
        try {
          child.kill('SIGKILL');
        } catch {}
        resolve();
      }, 3000);
      child.once('exit', () => {
        clearTimeout(timer);
        resolve();
      });
      try {
        child.send({ type: 'stop' });
      } catch {
        clearTimeout(timer);
        resolve();
      }
    });
  }

  async #stopSession(sessionId, { save = true } = {}) {
    const active = this.sessionsActive.get(sessionId);
    if (!active) {
      return { sessionId, running: false, alreadyStopped: true };
    }
    await this.#stopSupervisor(active);
    this.sessionsActive.delete(sessionId);
    if (save && active.state !== null) {
      await this.sessions.saveState(sessionId, active.state);
    }
    const record = await this.sessions.get(sessionId);
    record.lastUsedAt = new Date().toISOString();
    await writeJsonAtomic(this.sessions.fileFor(sessionId), record);
    return { sessionId, running: false, alreadyStopped: false };
  }

  async #setSessionState(sessionId, state) {
    const active = this.sessionsActive.get(sessionId);
    if (!active) {
      throw new LensError('session_not_running', `Session "${sessionId}" is not running in this daemon.`, EXIT.FAILURE);
    }
    active.state = state;
    active.lastActivity = Date.now();
    return { sessionId, updated: true };
  }

  async #reapIdle() {
    if (this.closing) return;
    const now = Date.now();
    for (const [sessionId, active] of [...this.sessionsActive.entries()]) {
      if (now - active.lastActivity >= this.idleTimeoutMs) {
        await this.#stopSession(sessionId, { save: true }).catch(() => {});
      }
    }
  }

  async stop() {
    this.closing = true;
    if (this.idleTimer) clearInterval(this.idleTimer);
    const activeList = [...this.sessionsActive.values()];
    for (const active of activeList) {
      await this.#stopSession(active.sessionId, { save: true }).catch(() => {});
    }
    if (this.server) {
      const server = this.server;
      this.server = null;
      const closed = new Promise((resolve) => server.close(() => resolve()));
      const destroyTimer = setTimeout(() => {
        for (const socket of this.connections) socket.destroy();
        this.connections.clear();
      }, 25);
      await closed;
      clearTimeout(destroyTimer);
    }
    if (process.platform !== 'win32') {
      await removePath(this.endpoint);
    }
    await removePath(this.tokenPath);
    const registry = await readJsonIfExists(this.registryPath);
    if (!registry || registry.daemonId === this.daemonId) {
      await removePath(this.registryPath);
    }
  }
}

export { probeEndpoint, isProcessAlive };
