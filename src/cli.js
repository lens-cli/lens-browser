import { readFileSync } from 'node:fs';
import { connectDaemon, ensureDaemon } from './daemon-client.js';
import { EXIT, LensError } from './errors.js';
import { ProfileStore } from './profile-store.js';
import { SessionStore } from './session-store.js';
import { installEngineVersion, runDoctor } from './setup.js';

const USAGE = `lens-browser — agent-first browser runtime

Usage: lens-browser <command> [args] [flags]

Profile commands:
  profile.create <name>          Create a profile
  profile.list                   List profiles
  profile.show <name>            Show a profile and lock state
  profile.delete <name> --yes    Delete a profile and vault entry

Session commands:
  session.create --profile <name> [--mode headless|headed]
  session.create --ephemeral [--mode headless|headed]
  session.list
  session.show <id>
  session.delete <id> --yes

Setup commands:
  engine.install --source <path> --version <v> [--engine lite] [--sha256 <hex>] [--api-version 1]
  engine.upgrade --source <path> --version <v> [--engine lite] [--sha256 <hex>] [--api-version 1]
  doctor
  daemon.connect
  daemon.close

Global flags:
  --json    Machine-readable JSON on stdout
  --yes     Confirm destructive operations
  --help    Show this help

Exit codes: 0 ok, 1 failure, 2 usage, 3 unsupported, 4 timeout/unknown outcome`;

function parseArgs(argv) {
  const flags = { json: false, yes: false, help: false, ephemeral: false };
  const options = {};
  const positional = [];
  const valueFlags = new Set(['--profile', '--mode', '--source', '--version', '--sha256', '--api-version', '--engine']);

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === '--json') flags.json = true;
    else if (arg === '--yes' || arg === '-y') flags.yes = true;
    else if (arg === '--help' || arg === '-h') flags.help = true;
    else if (arg === '--ephemeral') flags.ephemeral = true;
    else if (valueFlags.has(arg)) {
      const value = argv[i + 1];
      if (value === undefined || value.startsWith('--')) {
        throw new LensError('usage', `Flag ${arg} requires a value.`, EXIT.USAGE);
      }
      options[arg.slice(2)] = value;
      i += 1;
    } else if (arg.startsWith('--')) {
      throw new LensError('usage', `Unknown flag: ${arg}`, EXIT.USAGE);
    } else {
      positional.push(arg);
    }
  }
  return { flags, options, positional };
}

function requireArg(positional, index, name) {
  const value = positional[index];
  if (!value) {
    throw new LensError('usage', `Missing argument: ${name}`, EXIT.USAGE);
  }
  return value;
}

function packageVersion() {
  try {
    const pkg = JSON.parse(readFileSync(new URL('../package.json', import.meta.url), 'utf8'));
    return pkg.version;
  } catch {
    return '0.0.0';
  }
}

export async function run(argv, { stdout = process.stdout, stderr = process.stderr } = {}) {
  let parsed;
  try {
    parsed = parseArgs(argv);
  } catch (err) {
    if (err instanceof LensError) {
      stderr.write(`lens-browser: ${err.message}\n`);
      return err.exitCode;
    }
    throw err;
  }
  const { flags, options, positional } = parsed;
  const json = flags.json || !stdout.isTTY;
  const command = positional[0];

  const respond = (result) => {
    if (json) {
      stdout.write(`${JSON.stringify({ ok: true, ...result })}\n`);
    } else {
      stdout.write(`${JSON.stringify(result, null, 2)}\n`);
    }
    return EXIT.OK;
  };

  if (flags.help || !command || command === 'help') {
    stdout.write(`${USAGE}\n`);
    return EXIT.OK;
  }

  try {
    if (command === 'version') {
      return respond({ version: packageVersion() });
    }

    const profiles = new ProfileStore();
    const sessions = new SessionStore({ profiles });

    switch (command) {
      case 'profile.create': {
        const name = requireArg(positional, 1, 'name');
        return respond({ profile: await profiles.create(name) });
      }
      case 'profile.list':
        return respond({ profiles: await profiles.list() });
      case 'profile.show': {
        const name = requireArg(positional, 1, 'name');
        return respond(await profiles.show(name));
      }
      case 'profile.delete': {
        const name = requireArg(positional, 1, 'name');
        return respond(await profiles.delete(name, { confirm: flags.yes }));
      }
      case 'session.create': {
        const record = await sessions.create({
          profile: options.profile ?? null,
          ephemeral: flags.ephemeral,
          mode: options.mode ?? 'headless',
        });
        return respond({ session: record });
      }
      case 'session.list':
        return respond({ sessions: await sessions.list() });
      case 'session.show': {
        const id = requireArg(positional, 1, 'id');
        return respond(await sessions.show(id));
      }
      case 'session.delete': {
        const id = requireArg(positional, 1, 'id');
        return respond(await sessions.delete(id, { confirm: flags.yes }));
      }
      case 'engine.install':
      case 'engine.upgrade': {
        if (!options.source) throw new LensError('usage', `${command} requires --source <path>.`, EXIT.USAGE);
        if (!options.version) throw new LensError('usage', `${command} requires --version <v>.`, EXIT.USAGE);
        const apiVersion = options['api-version'] ? Number(options['api-version']) : 1;
        const result = await installEngineVersion({
          engine: options.engine ?? 'lite',
          version: options.version,
          sourcePath: options.source,
          expectedSha256: options.sha256 ?? null,
          apiVersion,
        });
        return respond(result);
      }
      case 'doctor':
        return respond(await runDoctor());
      case 'daemon.connect': {
        const client = await ensureDaemon();
        const info = await client.request('status');
        client.close();
        return respond({ connected: true, daemon: info });
      }
      case 'daemon.close': {
        const client = await connectDaemon();
        const result = await client.request('shutdown');
        client.close();
        return respond(result);
      }
      default:
        throw new LensError('unknown_command', `Unknown command: ${command}`, EXIT.USAGE);
    }
  } catch (err) {
    if (err instanceof LensError) {
      if (json) {
        stdout.write(
          `${JSON.stringify({ ok: false, error: { code: err.code, message: err.message, ...(err.details ? { details: err.details } : {}) } })}\n`,
        );
      } else {
        stderr.write(`lens-browser: ${err.message}\n`);
      }
      return err.exitCode;
    }
    if (json) {
      stdout.write(`${JSON.stringify({ ok: false, error: { code: 'internal_error', message: String(err?.message ?? err) } })}\n`);
    } else {
      stderr.write(`lens-browser: ${err?.message ?? err}\n`);
    }
    return EXIT.FAILURE;
  }
}
