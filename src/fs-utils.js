import crypto from 'node:crypto';
import fs from 'node:fs';
import fsp from 'node:fs/promises';
import path from 'node:path';
import { EXIT, LensError } from './errors.js';

const PRIVATE_DIR_MODE = 0o700;
const PRIVATE_FILE_MODE = 0o600;

function isPosix() {
  return process.platform !== 'win32';
}

async function lstatOrNull(p) {
  try {
    return await fsp.lstat(p);
  } catch (err) {
    if (err.code === 'ENOENT') return null;
    throw err;
  }
}

export async function ensurePrivateDir(dir) {
  await fsp.mkdir(dir, { recursive: true, mode: PRIVATE_DIR_MODE });
  const st = await fsp.lstat(dir);
  if (st.isSymbolicLink()) {
    throw new LensError('invalid_profile_path', `Refusing symlinked directory: ${dir}`, EXIT.FAILURE);
  }
  if (!st.isDirectory()) {
    throw new LensError('invalid_profile_path', `Not a directory: ${dir}`, EXIT.FAILURE);
  }
  if (isPosix()) await fsp.chmod(dir, PRIVATE_DIR_MODE);
  return dir;
}

export async function writeJsonAtomic(file, value) {
  const dir = path.dirname(file);
  await ensurePrivateDir(dir);
  const tmp = path.join(dir, `.${path.basename(file)}.${crypto.randomBytes(4).toString('hex')}.tmp`);
  const data = `${JSON.stringify(value, null, 2)}\n`;
  await fsp.writeFile(tmp, data, { mode: PRIVATE_FILE_MODE });
  if (isPosix()) await fsp.chmod(tmp, PRIVATE_FILE_MODE);
  await fsp.rename(tmp, file);
  return file;
}

export async function readJson(file) {
  const raw = await fsp.readFile(file, 'utf8');
  return JSON.parse(raw);
}

export async function readJsonIfExists(file) {
  try {
    return await readJson(file);
  } catch (err) {
    if (err.code === 'ENOENT') return null;
    throw err;
  }
}

export async function pathExists(p) {
  return (await lstatOrNull(p)) !== null;
}

export function isInside(parent, child) {
  const rel = path.relative(parent, child);
  return rel !== '' && !rel.startsWith('..') && !path.isAbsolute(rel);
}

export async function assertProfilePath(profilesRoot, dir) {
  if (!(await pathExists(profilesRoot))) return;
  const rootReal = await fsp.realpath(profilesRoot);
  const st = await lstatOrNull(dir);
  if (st?.isSymbolicLink()) {
    throw new LensError('invalid_profile_path', 'Profile path is a symlink.', EXIT.FAILURE);
  }
  if (!st) return;
  if (!st.isDirectory()) {
    throw new LensError('invalid_profile_path', 'Profile path is not a directory.', EXIT.FAILURE);
  }
  const dirReal = await fsp.realpath(dir);
  if (!isInside(rootReal, dirReal)) {
    throw new LensError('invalid_profile_path', 'Profile path escapes the profiles root.', EXIT.FAILURE);
  }
}

export async function removePath(p) {
  const st = await lstatOrNull(p);
  if (!st) return false;
  if (st.isDirectory() && !st.isSymbolicLink()) {
    await fsp.rm(p, { recursive: true, force: true });
  } else {
    await fsp.unlink(p);
  }
  return true;
}

export async function verifyPrivatePermissions(p) {
  if (!isPosix()) return true;
  const st = await fsp.lstat(p);
  if (st.isDirectory()) return (st.mode & 0o777) === PRIVATE_DIR_MODE;
  return (st.mode & 0o777) === PRIVATE_FILE_MODE;
}

export async function walkPrivateTree(root, visit) {
  const st = await fsp.lstat(root);
  if (st.isSymbolicLink()) {
    throw new LensError('invalid_profile_path', 'Refusing symlinked path in profile tree.', EXIT.FAILURE, { path: root });
  }
  if (st.isDirectory()) {
    for (const entry of await fsp.readdir(root)) {
      await walkPrivateTree(path.join(root, entry), visit);
    }
  }
  return visit(root, st);
}

export async function ensurePrivateTree(root) {
  return walkPrivateTree(root, async (filePath, st) => {
    if (st.isDirectory()) {
      if (isPosix()) await fsp.chmod(filePath, PRIVATE_DIR_MODE);
    } else if (isPosix()) {
      await fsp.chmod(filePath, PRIVATE_FILE_MODE);
    }
  });
}

export async function verifyPrivateTree(root) {
  const issues = [];
  try {
    await walkPrivateTree(root, async (filePath, st) => {
      if (!isPosix()) return;
      const expected = st.isDirectory() ? PRIVATE_DIR_MODE : PRIVATE_FILE_MODE;
      const actual = st.mode & 0o777;
      if (actual !== expected) issues.push({ path: filePath, mode: actual, expected });
    });
  } catch (err) {
    if (err instanceof LensError) {
      issues.push({ path: err.details?.path ?? root, symlink: true, reason: err.message });
    } else {
      throw err;
    }
  }
  return { ok: issues.length === 0, issues };
}

export { fs, fsp, PRIVATE_DIR_MODE, PRIVATE_FILE_MODE };
