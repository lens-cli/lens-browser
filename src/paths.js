import os from 'node:os';
import path from 'node:path';

export function lensHome() {
  return process.env.LENS_HOME ? path.resolve(process.env.LENS_HOME) : path.join(os.homedir(), '.lens');
}

export function profilesRoot() {
  return path.join(lensHome(), 'profiles');
}

export function sessionsRoot() {
  return path.join(lensHome(), 'sessions');
}

export function vaultRoot() {
  return path.join(lensHome(), 'vault');
}
