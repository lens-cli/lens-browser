import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
import fsp from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';
import { afterEach, beforeEach, describe, test } from 'node:test';
import { EXIT } from '../src/errors.js';
import { ProfileStore } from '../src/profile-store.js';
import { installEngineVersion, readEngineRegistry, resolveCurrentEngine, runDoctor } from '../src/setup.js';
import { makeTempHome } from './helpers.js';

const execFileAsync = promisify(execFile);
const bin = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../bin/lens-browser.js');

let home;

beforeEach(() => {
  home = makeTempHome();
});

afterEach(() => home.cleanup());

function sha256(bytes) {
  return crypto.createHash('sha256').update(bytes).digest('hex');
}

async function writeArtifact(name, content) {
  const file = path.join(home.dir, name);
  await fsp.writeFile(file, content);
  return { file, sha: sha256(content) };
}

describe('engine install and upgrade', () => {
  test('installs a checksum-verified versioned engine and records its path', async () => {
    const artifact = await writeArtifact('lite-v1.bin', 'engine-binary-v1');
    const installed = await installEngineVersion({
      engine: 'lite',
      version: '1.0.0',
      sourcePath: artifact.file,
      expectedSha256: artifact.sha,
    });
    assert.equal(installed.alreadyInstalled, false);
    assert.equal(installed.sha256, artifact.sha);
    assert.equal(fs.existsSync(installed.path), true);
    assert.equal(await fsp.readFile(installed.path, 'utf8'), 'engine-binary-v1');
    const current = await resolveCurrentEngine('lite');
    assert.equal(current.version, '1.0.0');
    assert.equal(current.path, installed.path);
    const registry = await readEngineRegistry();
    assert.deepEqual(registry.engines.lite.versions, ['1.0.0']);

    const again = await installEngineVersion({
      engine: 'lite',
      version: '1.0.0',
      sourcePath: artifact.file,
      expectedSha256: artifact.sha,
    });
    assert.equal(again.alreadyInstalled, true);
  });

  test('bad checksum or incompatible API leaves current engine and files untouched', async () => {
    const v1 = await writeArtifact('v1.bin', 'v1');
    await installEngineVersion({ version: '1.0.0', sourcePath: v1.file, expectedSha256: v1.sha });
    const v2 = await writeArtifact('v2.bin', 'v2');

    await assert.rejects(
      () => installEngineVersion({ version: '2.0.0', sourcePath: v2.file, expectedSha256: '0'.repeat(64) }),
      (err) => err.code === 'checksum_mismatch',
    );
    await assert.rejects(
      () => installEngineVersion({ version: '2.0.0', sourcePath: v2.file, expectedSha256: v2.sha, apiVersion: 99 }),
      (err) => {
        assert.equal(err.code, 'engine_api_incompatible');
        assert.equal(err.exitCode, EXIT.UNSUPPORTED);
        return true;
      },
    );
    const current = await resolveCurrentEngine('lite');
    assert.equal(current.version, '1.0.0');
    const engineRoot = path.join(home.dir, 'engines', 'lite');
    const entries = fs.readdirSync(engineRoot);
    assert.equal(entries.some((entry) => entry.includes('2.0.0')), false);
    assert.equal(entries.some((entry) => entry.startsWith('.staging-')), false);
  });

  test('upgrade swaps current atomically and verifies optional ed25519 signature', async () => {
    const v1 = await writeArtifact('v1.bin', 'v1');
    await installEngineVersion({ version: '1.0.0', sourcePath: v1.file, expectedSha256: v1.sha });
    const v2 = await writeArtifact('v2.bin', 'v2');
    const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
    const pem = publicKey.export({ type: 'spki', format: 'pem' });
    const signature = crypto.sign(null, Buffer.from('v2'), privateKey).toString('base64');

    await assert.rejects(
      () =>
        installEngineVersion({
          version: '2.0.0',
          sourcePath: v2.file,
          expectedSha256: v2.sha,
          publicKey: pem,
          signature: Buffer.from('bad-signature').toString('base64'),
        }),
      (err) => err.code === 'signature_invalid',
    );
    assert.equal((await resolveCurrentEngine('lite')).version, '1.0.0');

    const upgraded = await installEngineVersion({
      version: '2.0.0',
      sourcePath: v2.file,
      expectedSha256: v2.sha,
      publicKey: pem,
      signature,
    });
    assert.equal(upgraded.version, '2.0.0');
    const current = await resolveCurrentEngine('lite');
    assert.equal(current.version, '2.0.0');
    assert.equal(current.path, upgraded.path);
    const registry = await readEngineRegistry();
    assert.deepEqual(registry.engines.lite.versions.sort(), ['1.0.0', '2.0.0']);
    assert.equal(fs.existsSync(path.join(home.dir, 'engines', 'lite', '1.0.0', 'engine.bin')), true);
  });
});

describe('doctor', () => {
  test('reports checks for runtime, engines, profiles, permissions, endpoint, keychain, sandbox', async () => {
    const profiles = new ProfileStore();
    await profiles.create('work');
    const report = await runDoctor({ profiles });
    const ids = report.checks.map((check) => check.id);
    assert.ok(ids.includes('runtime.node'));
    assert.ok(ids.includes('runtime.platform'));
    assert.ok(ids.includes('endpoint.permissions'));
    assert.ok(ids.includes('endpoint.daemon'));
    assert.ok(ids.includes('engine.chromium'));
    assert.ok(ids.includes('engine.lite'));
    assert.ok(ids.includes('profiles.permissions'));
    assert.ok(ids.includes('keychain'));
    assert.ok(ids.includes('sandbox'));
    assert.equal(report.ok, true);
    const nodeCheck = report.checks.find((check) => check.id === 'runtime.node');
    assert.equal(nodeCheck.ok, true);
  });
});

describe('setup CLI commands', () => {
  async function runCli(args) {
    try {
      const { stdout } = await execFileAsync(process.execPath, [bin, ...args], {
        env: { ...process.env, LENS_HOME: home.dir },
        encoding: 'utf8',
      });
      return { code: 0, stdout };
    } catch (err) {
      return { code: err.code, stdout: err.stdout };
    }
  }

  test('engine.install, doctor, and help work with JSON output and documented exit codes', async () => {
    const artifact = await writeArtifact('cli-lite.bin', 'cli-engine-bytes');
    const installed = await runCli(['engine.install', '--source', artifact.file, '--version', '1.2.3', '--sha256', artifact.sha, '--json']);
    assert.equal(installed.code, 0);
    const payload = JSON.parse(installed.stdout);
    assert.equal(payload.ok, true);
    assert.equal(payload.version, '1.2.3');

    const bad = await runCli(['engine.install', '--source', artifact.file, '--version', '1.2.4', '--sha256', '0'.repeat(64), '--json']);
    assert.equal(bad.code, 1);
    assert.equal(JSON.parse(bad.stdout).error.code, 'checksum_mismatch');

    const usage = await runCli(['engine.install', '--json']);
    assert.equal(usage.code, 2);
    assert.equal(JSON.parse(usage.stdout).error.code, 'usage');

    const doctor = await runCli(['doctor', '--json']);
    assert.equal(doctor.code, 0);
    assert.equal(JSON.parse(doctor.stdout).ok, true);

    const help = await runCli(['--help']);
    assert.equal(help.code, 0);
    assert.match(help.stdout, /engine\.install/);
    assert.match(help.stdout, /daemon\.connect/);
    assert.match(help.stdout, /doctor/);
  });
});
