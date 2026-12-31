import crypto from 'node:crypto';
import os from 'node:os';
import path from 'node:path';
import { lensHome } from './paths.js';

export function runtimeDir() {
  if (process.env.LENS_RUNTIME_DIR) return path.resolve(process.env.LENS_RUNTIME_DIR);
  if (process.env.LENS_HOME) return path.join(lensHome(), 'run');
  if (process.platform === 'darwin') {
    return path.join(os.homedir(), 'Library', 'Application Support', 'lens');
  }
  if (process.platform === 'win32') {
    return path.join(process.env.LOCALAPPDATA ?? path.join(os.homedir(), 'AppData', 'Local'), 'lens');
  }
  return path.join(process.env.XDG_RUNTIME_DIR ?? path.join(os.homedir(), '.lens', 'run'), 'lens');
}

export function daemonEndpoint() {
  const dir = runtimeDir();
  if (process.platform === 'win32') {
    const user = (process.env.USERNAME ?? process.env.USER ?? 'user').replace(/[^A-Za-z0-9_.-]/g, '_');
    const scope = crypto.createHash('sha256').update(dir).digest('hex').slice(0, 12);
    return `\\\\.\\pipe\\lens-daemon-${user}-${scope}`;
  }
  return path.join(dir, 'daemon.sock');
}

export function daemonTokenPath() {
  return path.join(runtimeDir(), 'daemon.token');
}

export function daemonRegistryPath() {
  return path.join(runtimeDir(), 'daemon.json');
}
