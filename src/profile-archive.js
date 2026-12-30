import fsp from 'node:fs/promises';
import path from 'node:path';
import { EXIT, LensError } from './errors.js';
import {
  ensurePrivateDir,
  ensurePrivateTree,
  verifyPrivateTree,
  walkPrivateTree,
  writeJsonAtomic,
} from './fs-utils.js';
import { validateProfileName, profileKey } from './names.js';
import { PROFILE_SCHEMA_VERSION } from './profile-store.js';

export const EXPORT_FORMAT = 'lens-profile';
export const EXPORT_FORMAT_VERSION = 1;
const TRANSIENT_FILES = new Set(['lock.sock', 'lock']);

function safeRelativePath(relPath) {
  if (typeof relPath !== 'string' || relPath.length === 0) {
    throw new LensError('invalid_export_format', 'Export contains an invalid file path.', EXIT.USAGE);
  }
  if (path.isAbsolute(relPath) || relPath.includes('\0')) {
    throw new LensError('invalid_export_format', `Export path is not relative: ${relPath}`, EXIT.USAGE);
  }
  const normalized = path.normalize(relPath).replaceAll('\\', '/');
  if (normalized.startsWith('..') || normalized.split('/').includes('..')) {
    throw new LensError('invalid_export_format', `Export path escapes profile root: ${relPath}`, EXIT.USAGE);
  }
  return normalized;
}

async function collectFiles(root) {
  const files = new Map();
  await walkPrivateTree(root, async (filePath, st) => {
    if (st.isDirectory()) return;
    const rel = path.relative(root, filePath).split(path.sep).join('/');
    if (TRANSIENT_FILES.has(rel)) return;
    files.set(rel, await fsp.readFile(filePath));
  });
  return files;
}

export async function describeSensitiveContents(store, name) {
  const dir = store.dirFor(name);
  const categories = new Set(['profile metadata']);
  let entries = [];
  try {
    entries = await fsp.readdir(dir);
  } catch {
    return [];
  }
  for (const entry of entries) {
    if (entry === 'chrome') categories.add('cookies, storage, and login state');
    if (entry === 'state') categories.add('saved session state');
    if (entry === 'export') categories.add('previous profile exports');
  }
  return [...categories];
}

export async function exportProfileBundle(store, name, { outPath, confirm = false } = {}) {
  const profile = await store.get(name);
  const sensitive = await describeSensitiveContents(store, name);
  if (!confirm) {
    throw new LensError(
      'confirmation_required',
      `Exporting profile "${name}" copies sensitive contents (${sensitive.join(', ')}). Re-run with --yes to confirm.`,
      EXIT.USAGE,
      { sensitive },
    );
  }
  if (!outPath) {
    throw new LensError('usage', 'export requires an output path.', EXIT.USAGE);
  }
  const dir = store.dirFor(name);
  await ensurePrivateTree(dir);
  const files = await collectFiles(dir);
  const bundle = {
    format: EXPORT_FORMAT,
    formatVersion: EXPORT_FORMAT_VERSION,
    exportedAt: new Date().toISOString(),
    profile,
    sensitive,
    files: Object.fromEntries([...files.entries()].map(([rel, buffer]) => [rel, buffer.toString('base64')])),
  };
  await fsp.mkdir(path.dirname(path.resolve(outPath)), { recursive: true });
  await fsp.writeFile(outPath, `${JSON.stringify(bundle)}\n`, { mode: 0o600 });
  if (process.platform !== 'win32') await fsp.chmod(outPath, 0o600);
  return {
    file: path.resolve(outPath),
    format: EXPORT_FORMAT,
    formatVersion: EXPORT_FORMAT_VERSION,
    profile: name,
    fileCount: files.size,
    sensitive,
  };
}

export async function importProfileBundle(store, bundlePath) {
  let bundle;
  try {
    bundle = JSON.parse(await fsp.readFile(bundlePath, 'utf8'));
  } catch (err) {
    throw new LensError('invalid_export_format', `Could not read export bundle: ${err.message}`, EXIT.USAGE, {
      missingFormats: ['lens-profile'],
      supportedFormat: EXPORT_FORMAT,
      supportedVersion: EXPORT_FORMAT_VERSION,
    });
  }
  if (bundle?.format !== EXPORT_FORMAT) {
    throw new LensError('invalid_export_format', 'Export bundle is missing the lens-profile format marker.', EXIT.USAGE, {
      missingFormats: ['lens-profile'],
      found: bundle?.format ?? null,
      supportedFormat: EXPORT_FORMAT,
      supportedVersion: EXPORT_FORMAT_VERSION,
    });
  }
  if (bundle?.formatVersion !== EXPORT_FORMAT_VERSION) {
    throw new LensError(
      'unsupported_export_format',
      `Export format version ${JSON.stringify(bundle?.formatVersion)} is not supported (supported: ${EXPORT_FORMAT_VERSION}).`,
      EXIT.USAGE,
      { supportedVersion: EXPORT_FORMAT_VERSION, foundVersion: bundle?.formatVersion },
    );
  }
  if (!bundle.files || typeof bundle.files !== 'object' || Array.isArray(bundle.files)) {
    throw new LensError('invalid_export_format', 'Export bundle has no files map.', EXIT.USAGE, {
      missingFormats: ['files'],
      supportedFormat: EXPORT_FORMAT,
    });
  }
  const requiredFiles = ['profile.json'];
  const missingFiles = requiredFiles.filter((rel) => !(rel in bundle.files));
  if (missingFiles.length > 0) {
    throw new LensError('export_missing_file', `Export bundle is missing required files: ${missingFiles.join(', ')}`, EXIT.USAGE, {
      missingFiles,
    });
  }
  const name = validateProfileName(bundle.profile?.name ?? '');
  await ensurePrivateDir(store.root);
  const existing = await store.list();
  if (existing.some((profile) => profileKey(profile.name) === profileKey(name))) {
    throw new LensError('duplicate_profile', `Profile "${name}" already exists.`, EXIT.FAILURE);
  }
  const dir = store.dirFor(name);
  await ensurePrivateDir(dir);
  for (const [rawRel, encoded] of Object.entries(bundle.files)) {
    const rel = safeRelativePath(rawRel);
    if (TRANSIENT_FILES.has(rel)) continue;
    const target = path.join(dir, rel);
    await ensurePrivateDir(path.dirname(target));
    const content = Buffer.from(encoded, 'base64');
    await fsp.writeFile(target, content, { mode: 0o600 });
  }
  const now = new Date().toISOString();
  const profile = {
    ...bundle.profile,
    schemaVersion: PROFILE_SCHEMA_VERSION,
    name,
    importedAt: now,
  };
  await writeJsonAtomic(store.fileFor(name), profile);
  await ensurePrivateTree(dir);
  const verified = await verifyPrivateTree(dir);
  return { profile: await store.get(name), fileCount: Object.keys(bundle.files).length, verified };
}

export async function cloneProfile(store, sourceName, targetName) {
  validateProfileName(sourceName);
  validateProfileName(targetName);
  await store.get(sourceName);
  const holder = await store.lockClass.readHolder(store.dirFor(sourceName));
  if (holder) {
    throw new LensError('profile_locked', `Profile "${sourceName}" is active and cannot be cloned.`, EXIT.FAILURE, { holder });
  }
  await ensurePrivateDir(store.root);
  const existing = await store.list();
  if (existing.some((profile) => profileKey(profile.name) === profileKey(targetName))) {
    throw new LensError('duplicate_profile', `Profile "${targetName}" already exists.`, EXIT.FAILURE);
  }
  const sourceDir = store.dirFor(sourceName);
  const files = await collectFiles(sourceDir);
  const targetDir = store.dirFor(targetName);
  await ensurePrivateDir(targetDir);
  for (const [rel, content] of files.entries()) {
    const target = path.join(targetDir, rel);
    await ensurePrivateDir(path.dirname(target));
    await fsp.writeFile(target, content, { mode: 0o600 });
  }
  const original = await store.get(sourceName);
  const now = new Date().toISOString();
  const cloned = {
    ...original,
    name: targetName,
    createdAt: now,
    lastUsedAt: null,
    clonedFrom: sourceName,
  };
  await writeJsonAtomic(store.fileFor(targetName), cloned);
  await ensurePrivateTree(targetDir);
  return cloned;
}

export async function verifyProfilePermissions(store, name) {
  await store.get(name);
  return verifyPrivateTree(store.dirFor(name));
}
