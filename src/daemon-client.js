import { spawn } from 'node:child_process';
import net from 'node:net';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { EXIT, LensError } from './errors.js';
import { readJsonIfExists } from './fs-utils.js';
import {
  daemonEndpoint,
  daemonTokenPath,
} from './runtime-paths.js';

const DAEMON_ENTRY = fileURLToPath(new URL('./daemon-entry.js', import.meta.url));

export class DaemonClient {
  constructor(socket) {
    this.socket = socket;
    this.nextId = 1;
    this.pending = new Map();
    this.buffer = '';
    this.closed = false;
    socket.setEncoding('utf8');
    socket.on('data', (chunk) => {
      this.buffer += chunk;
      let index;
      while ((index = this.buffer.indexOf('\n')) !== -1) {
        const line = this.buffer.slice(0, index).trim();
        this.buffer = this.buffer.slice(index + 1);
        if (!line) continue;
        let message;
        try {
          message = JSON.parse(line);
        } catch {
          continue;
        }
        const waiter = this.pending.get(message.id ?? 0);
        if (waiter) {
          this.pending.delete(message.id ?? 0);
          waiter.resolve(message);
        }
      }
    });
    socket.on('error', (err) => this.#rejectAll(err));
    socket.on('close', () => {
      this.closed = true;
      this.#rejectAll(new Error('Daemon connection closed'));
    });
  }

  #rejectAll(err) {
    for (const waiter of this.pending.values()) waiter.reject(err);
    this.pending.clear();
  }

  sendRaw(message) {
    if (this.closed) return Promise.reject(new Error('Daemon connection closed'));
    const id = message.id ?? 0;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.socket.write(`${JSON.stringify({ ...message, id })}\n`);
    });
  }

  async request(method, params = {}) {
    const id = this.nextId;
    this.nextId += 1;
    const response = await new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.socket.write(`${JSON.stringify({ id, method, params })}\n`);
    });
    if (!response.ok) {
      throw new LensError(response.error?.code ?? 'daemon_error', response.error?.message ?? 'Daemon request failed.', EXIT.FAILURE, response.error?.details);
    }
    return response.result;
  }

  close() {
    this.socket.end();
  }
}

export async function connectDaemon({
  endpoint = daemonEndpoint(),
  tokenPath = daemonTokenPath(),
  timeoutMs = 1000,
} = {}) {
  const tokenRecord = await readJsonIfExists(tokenPath);
  if (!tokenRecord?.token) {
    throw new LensError('daemon_not_running', 'Daemon token not found.', EXIT.FAILURE);
  }
  const socket = await new Promise((resolve, reject) => {
    const connection = net.connect(endpoint);
    const timer = setTimeout(() => {
      connection.destroy();
      reject(new LensError('daemon_not_running', 'Daemon endpoint did not respond.', EXIT.FAILURE));
    }, timeoutMs);
    connection.once('connect', () => {
      clearTimeout(timer);
      resolve(connection);
    });
    connection.once('error', (err) => {
      clearTimeout(timer);
      reject(err);
    });
  });
  const client = new DaemonClient(socket);
  const hello = await client.sendRaw({
    id: 0,
    type: 'hello',
    token: tokenRecord.token,
    pid: process.pid,
    uid: typeof process.getuid === 'function' ? process.getuid() : undefined,
  });
  if (!hello.ok) {
    client.close();
    throw new LensError(hello.error?.code ?? 'unauthenticated', hello.error?.message ?? 'Daemon authentication failed.', EXIT.FAILURE);
  }
  client.info = hello.result;
  return client;
}

export function spawnDaemonProcess({ env = {}, detached = true } = {}) {
  return spawn(process.execPath, [DAEMON_ENTRY], {
    env: { ...process.env, ...env },
    stdio: 'ignore',
    detached,
  });
}

export async function waitForDaemon({ timeoutMs = 5000, endpoint, tokenPath } = {}) {
  const started = Date.now();
  let lastError = null;
  while (Date.now() - started < timeoutMs) {
    try {
      return await connectDaemon({ endpoint, tokenPath });
    } catch (err) {
      lastError = err;
      await new Promise((resolve) => setTimeout(resolve, 50));
    }
  }
  throw lastError ?? new LensError('daemon_not_running', 'Daemon did not start in time.', EXIT.FAILURE);
}

export async function ensureDaemon() {
  try {
    return await connectDaemon();
  } catch {
    const child = spawnDaemonProcess({ detached: true });
    child.unref();
    return waitForDaemon();
  }
}

export { DAEMON_ENTRY };
