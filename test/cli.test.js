import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, beforeEach, describe, test } from 'node:test';
import { promisify } from 'node:util';
import { makeTempHome } from './helpers.js';

const execFileAsync = promisify(execFile);
const bin = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../bin/lens-browser.js');

let home;

beforeEach(() => {
  home = makeTempHome();
});

afterEach(() => home.cleanup());

async function runCli(args) {
  try {
    const { stdout, stderr } = await execFileAsync(process.execPath, [bin, ...args], {
      env: { ...process.env, LENS_HOME: home.dir },
      encoding: 'utf8',
    });
    return { code: 0, stdout, stderr };
  } catch (err) {
    return { code: err.code, stdout: err.stdout, stderr: err.stderr };
  }
}

describe('CLI profile commands', () => {
  test('creates, lists, shows, and deletes a profile with JSON output', async () => {
    const created = await runCli(['profile.create', 'work', '--json']);
    assert.equal(created.code, 0);
    assert.equal(created.stderr, '');
    const createdJson = JSON.parse(created.stdout);
    assert.equal(createdJson.ok, true);
    assert.equal(createdJson.profile.name, 'work');

    const listed = await runCli(['profile.list', '--json']);
    assert.equal(JSON.parse(listed.stdout).profiles.length, 1);

    const shown = await runCli(['profile.show', 'work', '--json']);
    assert.equal(JSON.parse(shown.stdout).active, false);

    const unconfirmed = await runCli(['profile.delete', 'work', '--json']);
    assert.equal(unconfirmed.code, 2);
    const errorJson = JSON.parse(unconfirmed.stdout);
    assert.equal(errorJson.ok, false);
    assert.equal(errorJson.error.code, 'confirmation_required');

    const deleted = await runCli(['profile.delete', 'work', '--yes', '--json']);
    assert.equal(deleted.code, 0);
    assert.equal(JSON.parse(deleted.stdout).deleted, 'work');
  });
});

describe('CLI session commands', () => {
  test('creates and lists sessions; usage errors exit 2', async () => {
    await runCli(['profile.create', 'work', '--json']);
    const created = await runCli(['session.create', '--profile', 'work', '--json']);
    assert.equal(created.code, 0);
    const id = JSON.parse(created.stdout).session.id;
    const listed = await runCli(['session.list', '--json']);
    assert.equal(JSON.parse(listed.stdout).sessions[0].id, id);
    const shown = await runCli(['session.show', id, '--json']);
    assert.equal(JSON.parse(shown.stdout).session.id, id);

    const unknown = await runCli(['bogus.command', '--json']);
    assert.equal(unknown.code, 2);
    assert.equal(JSON.parse(unknown.stdout).error.code, 'unknown_command');

    const help = await runCli(['--help']);
    assert.equal(help.code, 0);
    assert.match(help.stdout, /profile\.create/);
  });
});
