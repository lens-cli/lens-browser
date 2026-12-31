import crypto from 'node:crypto';
import fs from 'node:fs';
import fsp from 'node:fs/promises';
import path from 'node:path';
import { connectDaemon } from './daemon-client.js';
import { findChromiumBinary } from './engines/chromium-headless.js';
import { EXIT, LensError } from './errors.js';
import { ensurePrivateDir, pathExists, readJsonIfExists, verifyPrivatePermissions, writeJsonAtomic } from './fs-utils.js';
import { lensHome } from './paths.js';
import { ProfileStore } from './profile-store.js';
import { verifyProfilePermissions } from './profile-archive.js';
import { daemonRegistryPath, daemonTokenPath, runtimeDir } from './runtime-paths.js';
import { createOsKeychainProvider } from './vault.js';

export const ENGINE_API_VERSIONS = Object.freeze([1]);
export const SUPPORTED_ARTIFACTS = Object.freeze([
  'darwin-arm64',
  'darwin-x64',
  'linux-x64-glibc',
  'linux-arm64-glibc',
  'linux-x64-musl',
  'linux-arm64-musl',
  'win32-x64',
]);
const ENGINE_REGISTRY_SCHEMA = 1;

export function enginesRoot() {
  return path.join(lensHome(), 'engines');
}

export function engineRegistryPath() {
  return path.join(enginesRoot(), 'registry.json');
}

export function currentPlatformArtifact() {
  if (process.platform === 'linux') return `linux-${process.arch}-glibc`;
  if (process.platform === 'darwin') return `darwin-${process.arch}`;
  if (process.platform === 'win32') return `win32-${process.arch}`;
  return `${process.platform}-${process.arch}`;
}

function sha256Hex(bytes) {
  return crypto.createHash('sha256').update(bytes).digest('hex');
}

async function readEngineRegistry() {
  const raw = await readJsonIfExists(engineRegistryPath());
  if (!raw) return { schemaVersion: ENGINE_REGISTRY_SCHEMA, engines: {} };
  return raw;
}

export async function resolveCurrentEngine(engine = 'lite') {
  const registry = await readEngineRegistry();
  return registry.engines?.[engine]?.current ?? null;
}

export async function installEngineVersion({
  engine = 'lite',
  version,
  sourcePath,
  expectedSha256 = null,
  publicKey = null,
  signature = null,
  apiVersion = 1,
} = {}) {
  if (typeof engine !== 'string' || engine.length === 0) {
    throw new LensError('invalid_engine', 'Engine name is required.', EXIT.USAGE);
  }
  if (typeof version !== 'string' || version.length === 0) {
    throw new LensError('invalid_engine', 'Engine version is required.', EXIT.USAGE);
  }
  if (!ENGINE_API_VERSIONS.includes(apiVersion)) {
    throw new LensError(
      'engine_api_incompatible',
      `Engine API version ${JSON.stringify(apiVersion)} is incompatible with this runtime (supported: ${ENGINE_API_VERSIONS.join(', ')}).`,
      EXIT.UNSUPPORTED,
      { supportedApiVersions: ENGINE_API_VERSIONS, engineApiVersion: apiVersion },
    );
  }
  if (!sourcePath) {
    throw new LensError('usage', 'Engine install requires a source path.', EXIT.USAGE);
  }
  let bytes;
  try {
    bytes = await fsp.readFile(sourcePath);
  } catch (err) {
    throw new LensError('engine_source_missing', `Cannot read engine source: ${err.message}`, EXIT.FAILURE);
  }
  const digest = sha256Hex(bytes);
  if (expectedSha256) {
    const expected = String(expectedSha256).toLowerCase();
    if (digest !== expected) {
      throw new LensError('checksum_mismatch', 'Engine artifact checksum does not match the expected SHA-256.', EXIT.FAILURE, {
        expectedSha256: expected,
        actualSha256: digest,
      });
    }
  }
  if (signature) {
    if (!publicKey) {
      throw new LensError('signature_invalid', 'Signature verification requires a public key.', EXIT.FAILURE);
    }
    const ok = crypto.verify(null, bytes, publicKey, Buffer.from(signature, 'base64'));
    if (!ok) {
      throw new LensError('signature_invalid', 'Engine artifact signature verification failed.', EXIT.FAILURE);
    }
  }
  const root = enginesRoot();
  await ensurePrivateDir(root);
  const engineRoot = path.join(root, engine);
  await ensurePrivateDir(engineRoot);
  const versionDir = path.join(engineRoot, version);
  const binaryPath = path.join(versionDir, 'engine.bin');
  const recordPath = path.join(versionDir, 'record.json');
  const existing = await readJsonIfExists(recordPath);
  if (existing) {
    if (existing.sha256 === digest && existing.apiVersion === apiVersion) {
      return { engine, version, path: binaryPath, sha256: digest, apiVersion, alreadyInstalled: true };
    }
    throw new LensError('engine_version_conflict', `Engine "${engine}" version ${version} already exists with different contents.`, EXIT.FAILURE);
  }
  const stageDir = path.join(engineRoot, `.staging-${version}-${crypto.randomBytes(4).toString('hex')}`);
  let versionDirCreated = false;
  try {
    await ensurePrivateDir(stageDir);
    await fsp.writeFile(path.join(stageDir, 'engine.bin'), bytes, { mode: 0o700 });
    if (process.platform !== 'win32') await fsp.chmod(path.join(stageDir, 'engine.bin'), 0o700);
    const installedAt = new Date().toISOString();
    const record = { schemaVersion: 1, engine, version, sha256: digest, apiVersion, installedAt };
    await fsp.writeFile(path.join(stageDir, 'record.json'), `${JSON.stringify(record, null, 2)}\n`, { mode: 0o600 });
    await fsp.rename(stageDir, versionDir);
    versionDirCreated = true;
    const registry = await readEngineRegistry();
    const entry = registry.engines[engine] ?? { versions: [], current: null };
    entry.versions = [...new Set([...entry.versions, version])];
    entry.current = { version, path: binaryPath, sha256: digest, apiVersion, installedAt };
    registry.engines[engine] = entry;
    await writeJsonAtomic(engineRegistryPath(), registry);
    return { engine, version, path: binaryPath, sha256: digest, apiVersion, installedAt, alreadyInstalled: false };
  } catch (err) {
    await fsp.rm(stageDir, { recursive: true, force: true }).catch(() => {});
    if (versionDirCreated) await fsp.rm(versionDir, { recursive: true, force: true }).catch(() => {});
    throw err;
  }
}

function sandboxStatus() {
  if (process.platform === 'darwin') {
    const ok = fs.existsSync('/usr/bin/sandbox-exec');
    return { ok, detail: ok ? 'macOS sandbox-exec available' : 'sandbox-exec not found' };
  }
  if (process.platform === 'linux') {
    const cgroups = fs.existsSync('/sys/fs/cgroup/cgroup.controllers');
    return { ok: cgroups, detail: cgroups ? 'cgroups v2 available (seccomp/namespaces expected)' : 'cgroups v2 not detected' };
  }
  if (process.platform === 'win32') {
    return { ok: true, detail: 'Windows Job Objects supported by Node child_process' };
  }
  return { ok: false, detail: 'unsupported platform for sandbox constraints' };
}

export async function runDoctor({ profiles = new ProfileStore() } = {}) {
  const checks = [];
  const add = (id, ok, detail, severity = 'error') => {
    checks.push({ id, ok: Boolean(ok), detail, severity });
  };

  const nodeMajor = Number(process.versions.node.split('.')[0]);
  add('runtime.node', nodeMajor >= 22, `node ${process.versions.node}`, nodeMajor >= 22 ? 'info' : 'error');
  const artifact = currentPlatformArtifact();
  add('runtime.platform', SUPPORTED_ARTIFACTS.includes(artifact), `${process.platform}/${process.arch} (${artifact})`, SUPPORTED_ARTIFACTS.includes(artifact) ? 'info' : 'error');

  const runDir = runtimeDir();
  if (await pathExists(runDir)) {
    add('endpoint.permissions', await verifyPrivatePermissions(runDir), `runtime directory ${runDir}`);
  } else {
    add('endpoint.permissions', true, 'runtime directory not created yet', 'info');
  }
  try {
    const client = await connectDaemon();
    const info = await client.request('status');
    client.close();
    add('endpoint.daemon', true, `daemon ${info.daemonId} running (pid ${info.pid})`, 'info');
  } catch (err) {
    const hasStale = (await pathExists(daemonRegistryPath())) || (await pathExists(daemonTokenPath()));
    if (hasStale) add('endpoint.daemon', false, 'stale or unreachable daemon endpoint files present');
    else add('endpoint.daemon', true, 'daemon not running (starts on demand)', 'info');
  }

  const chromium = findChromiumBinary();
  add('engine.chromium', Boolean(chromium), chromium ?? 'not found (set CHROMIUM_PATH or CHROME_PATH)', chromium ? 'info' : 'warn');
  let engineRegistry = { engines: {} };
  try {
    engineRegistry = await readEngineRegistry();
  } catch {
    add('engine.registry', false, 'engine registry is unreadable');
  }
  const liteCurrent = engineRegistry.engines?.lite?.current ?? null;
  if (liteCurrent) {
    const exists = await pathExists(liteCurrent.path);
    add('engine.lite', exists, exists ? `${liteCurrent.version} at ${liteCurrent.path}` : `registered engine missing at ${liteCurrent.path}`);
  } else {
    add('engine.lite', true, 'lite engine not installed (optional until M1)', 'warn');
  }

  let profileList = [];
  try {
    profileList = await profiles.list();
  } catch (err) {
    add('profiles.list', false, err.message);
  }
  let profilesOk = true;
  for (const profile of profileList) {
    const report = await verifyProfilePermissions(profiles, profile.name);
    if (!report.ok) {
      profilesOk = false;
      add(`profile.${profile.name}`, false, `permission/path issues: ${report.issues.map((issue) => issue.path).join(', ')}`);
    }
  }
  if (profilesOk) add('profiles.permissions', true, `${profileList.length} profile(s) verified`, 'info');

  const profilesRoot = profiles.root;
  if (await pathExists(profilesRoot)) {
    add('permissions.profiles-root', await verifyPrivatePermissions(profilesRoot), `profiles root ${profilesRoot}`);
  } else {
    add('permissions.profiles-root', true, 'profiles root not created yet', 'info');
  }

  const keychain = createOsKeychainProvider();
  const hasPassphrase = Boolean(process.env.LENS_VAULT_PASSPHRASE);
  if (keychain.available) add('keychain', true, 'OS keychain provider available', 'info');
  else if (hasPassphrase) add('keychain', true, 'no OS keychain; LENS_VAULT_PASSPHRASE fallback configured', 'warn');
  else add('keychain', false, 'no OS keychain and LENS_VAULT_PASSPHRASE is unset; vault is fail-closed', 'warn');

  const sandbox = sandboxStatus();
  add('sandbox', sandbox.ok, sandbox.detail, sandbox.ok ? 'info' : 'warn');

  return { ok: checks.every((check) => check.ok || check.severity !== 'error'), checks };
}

export { readEngineRegistry };
