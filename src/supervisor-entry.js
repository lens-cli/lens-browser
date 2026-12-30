import { spawn } from 'node:child_process';
import { ProfileLock } from './profile-lock.js';

const config = JSON.parse(process.env.LENS_SUPERVISOR_CONFIG ?? '{}');

let lock = null;
let child = null;
let cleaning = false;

function waitExit(proc, timeoutMs = 1500) {
  if (!proc || proc.exitCode !== null || proc.signalCode !== null) return Promise.resolve();
  return new Promise((resolve) => {
    const timer = setTimeout(resolve, timeoutMs);
    proc.once('exit', () => {
      clearTimeout(timer);
      resolve();
    });
  });
}

async function cleanup() {
  if (cleaning) return;
  cleaning = true;
  if (child && child.pid) {
    if (process.platform !== 'win32') {
      try {
        process.kill(-child.pid, 'SIGKILL');
      } catch {
        try {
          child.kill('SIGKILL');
        } catch {}
      }
    } else {
      try {
        child.kill('SIGKILL');
      } catch {}
    }
    await waitExit(child);
  }
  if (lock) {
    const held = lock;
    lock = null;
    await held.release().catch(() => {});
  }
  process.exit(0);
}

process.on('disconnect', () => {
  cleanup();
});
process.on('SIGTERM', () => cleanup());
process.on('SIGINT', () => cleanup());

try {
  lock = await ProfileLock.acquire(config.lockDir, {
    sessionId: config.sessionId,
    mode: config.mode,
    profile: config.profile ?? null,
    supervisor: true,
  });
  const childCommand = config.childCommand ?? process.execPath;
  const childArgs = config.childArgs ?? ['-e', 'setInterval(() => {}, 1000)'];
  child = spawn(childCommand, childArgs, {
    stdio: 'ignore',
    detached: process.platform !== 'win32',
  });
  child.once('error', () => {});
  child.once('exit', () => {
    if (!cleaning && process.connected) {
      try {
        process.send({ type: 'child_exit', pid: child?.pid ?? null });
      } catch {}
    }
  });
  if (process.connected) {
    process.send({ type: 'ready', pid: process.pid, childPid: child.pid ?? null });
  }
  process.on('message', (message) => {
    if (message?.type === 'stop') cleanup();
  });
} catch (err) {
  if (process.connected) {
    process.send({ type: 'error', code: err.code ?? 'supervisor_error', message: err.message ?? String(err) });
  }
  process.exit(1);
}
