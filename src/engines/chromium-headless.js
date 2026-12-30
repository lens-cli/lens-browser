import { execFile, spawn } from 'node:child_process';
import { existsSync, readdirSync } from 'node:fs';
import fsp from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { promisify } from 'node:util';

const execFileAsync = promisify(execFile);

export function chromiumCandidates({ env = process.env, platform = process.platform } = {}) {
  const candidates = [];
  if (env.CHROMIUM_PATH) candidates.push(env.CHROMIUM_PATH);
  if (env.CHROME_PATH) candidates.push(env.CHROME_PATH);
  if (platform === 'darwin') {
    candidates.push(
      '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
      '/Applications/Chromium.app/Contents/MacOS/Chromium',
      '/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge',
      '/Applications/Brave Browser.app/Contents/MacOS/Brave Browser',
    );
  } else if (platform === 'win32') {
    const programFiles = env.PROGRAMFILES ?? 'C:\\Program Files';
    const localAppData = env.LOCALAPPDATA ?? '';
    candidates.push(
      path.join(programFiles, 'Google', 'Chrome', 'Application', 'chrome.exe'),
      path.join(programFiles, 'Chromium', 'Application', 'chrome.exe'),
      localAppData ? path.join(localAppData, 'Google', 'Chrome', 'Application', 'chrome.exe') : '',
    );
  } else {
    candidates.push(
      '/usr/bin/google-chrome',
      '/usr/bin/google-chrome-stable',
      '/usr/bin/chromium',
      '/usr/bin/chromium-browser',
      '/snap/bin/chromium',
    );
  }
  return candidates.filter(Boolean);
}

export function findChromiumBinary(options = {}) {
  return chromiumCandidates(options).find((candidate) => existsSync(candidate)) ?? null;
}

function parseCpuTime(value) {
  if (!value) return 0;
  const parts = value.split(':');
  if (parts.length === 3) return ((Number(parts[0]) * 60 + Number(parts[1])) * 60 + Number(parts[2])) * 1000;
  if (parts.length === 2) return (Number(parts[0]) * 60 + Number(parts[1])) * 1000;
  return Number(value) * 1000;
}

async function sampleProcessTree(rootPid) {
  try {
    const { stdout } = await execFileAsync('ps', ['-axo', 'pid=,ppid=,rss=,time='], { timeout: 2000 });
    const rows = [];
    for (const line of stdout.split('\n')) {
      const match = line.trim().match(/^(\d+)\s+(\d+)\s+(\d+)\s+(\S+)$/);
      if (match) {
        rows.push({ pid: Number(match[1]), ppid: Number(match[2]), rssKb: Number(match[3]), cpuMs: parseCpuTime(match[4]) });
      }
    }
    const byParent = new Map();
    for (const row of rows) {
      if (!byParent.has(row.ppid)) byParent.set(row.ppid, []);
      byParent.get(row.ppid).push(row);
    }
    const seen = new Set();
    const queue = [rootPid];
    let rssBytes = 0;
    let cpuMs = 0;
    while (queue.length) {
      const pid = queue.pop();
      if (seen.has(pid)) continue;
      seen.add(pid);
      const row = rows.find((item) => item.pid === pid);
      if (row) {
        rssBytes += row.rssKb * 1024;
        cpuMs = Math.max(cpuMs, row.cpuMs);
      }
      for (const child of byParent.get(pid) ?? []) queue.push(child.pid);
    }
    return { rssBytes, cpuMs, descendants: seen.size };
  } catch {
    return { rssBytes: null, cpuMs: null, descendants: 0 };
  }
}

function activeChildPids() {
  try {
    return new Set(readdirSync('/proc').filter((entry) => /^\d+$/.test(entry)).map(Number));
  } catch {
    return null;
  }
}

export async function runChromiumHeadlessPage({
  chromiumPath,
  url,
  timeoutMs = 25000,
  sampleMs = 40,
  virtualTimeBudgetMs = 5000,
  extraArgs = [],
}) {
  const userDataDir = await fsp.mkdtemp(path.join(os.tmpdir(), 'lb-chrome-'));
  const args = [
    '--headless=new',
    '--disable-gpu',
    '--no-first-run',
    '--no-default-browser-check',
    '--disable-extensions',
    '--disable-background-networking',
    '--disable-sync',
    '--disable-translate',
    '--metrics-recording-only',
    '--mute-audio',
    '--no-sandbox',
    `--user-data-dir=${userDataDir}`,
    `--virtual-time-budget=${virtualTimeBudgetMs}`,
    '--dump-dom',
    ...extraArgs,
    url,
  ];
  const started = performance.now();
  let child;
  try {
    child = spawn(chromiumPath, args, { stdio: ['ignore', 'pipe', 'pipe'] });
    let stdout = '';
    let stderr = '';
    let maxRssBytes = null;
    let maxCpuMs = null;
    child.stdout.on('data', (chunk) => {
      stdout += chunk.toString();
    });
    child.stderr.on('data', (chunk) => {
      stderr += chunk.toString();
    });
    const sampler = setInterval(async () => {
      if (!child.pid) return;
      const sample = await sampleProcessTree(child.pid);
      if (sample.rssBytes !== null && (maxRssBytes === null || sample.rssBytes > maxRssBytes)) maxRssBytes = sample.rssBytes;
      if (sample.cpuMs !== null && (maxCpuMs === null || sample.cpuMs > maxCpuMs)) maxCpuMs = sample.cpuMs;
    }, sampleMs);

    try {
      const exitCode = await new Promise((resolve, reject) => {
        const timer = setTimeout(() => {
          child.kill('SIGKILL');
          reject(new Error(`Chromium run timed out after ${timeoutMs}ms`));
        }, timeoutMs);
        child.once('error', (err) => {
          clearTimeout(timer);
          reject(err);
        });
        child.once('exit', (code, signal) => {
          clearTimeout(timer);
          if (signal) reject(new Error(`Chromium terminated by signal ${signal}`));
          else resolve(code ?? 1);
        });
      });
      clearInterval(sampler);
      const wallMs = performance.now() - started;
      if (exitCode !== 0) {
        throw new Error(`Chromium exited with code ${exitCode}: ${stderr.trim().slice(0, 300)}`);
      }
      return { output: stdout, stderr, exitCode, wallMs, rssBytes: maxRssBytes, cpuMs: maxCpuMs, chromiumPath };
    } finally {
      clearInterval(sampler);
      if (!child.killed) child.kill('SIGKILL');
    }
  } finally {
    await fsp.rm(userDataDir, { recursive: true, force: true }).catch(() => {});
  }
}

export function createChromiumHeadlessAdapter({ chromiumPath = findChromiumBinary(), ...options } = {}) {
  if (!chromiumPath) {
    throw new Error('No Chromium/Chrome binary found. Set CHROMIUM_PATH or CHROME_PATH.');
  }
  return {
    name: 'chromium-headless',
    async runPage({ url, timeoutMs, ...pageOptions }) {
      return runChromiumHeadlessPage({ chromiumPath, url, timeoutMs, ...options, ...pageOptions });
    },
  };
}

export { activeChildPids };
