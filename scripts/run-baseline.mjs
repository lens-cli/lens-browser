#!/usr/bin/env node
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { createChromiumHeadlessAdapter, findChromiumBinary } from '../src/engines/chromium-headless.js';
import { runConformance } from '../src/harness.js';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const chromiumPath = findChromiumBinary();
if (!chromiumPath) {
  console.error('No Chromium/Chrome binary found. Set CHROMIUM_PATH or CHROME_PATH.');
  process.exit(1);
}

const adapter = createChromiumHeadlessAdapter({ chromiumPath });
const savePath = path.join(root, 'benchmarks', 'chromium-headless-baseline.json');
const report = await runConformance({ engines: [adapter], savePath });
const engine = report.engines[adapter.name];
console.log(`chromium-headless: ${engine.passed}/${engine.passed + engine.failed} pages passed`);
console.log(`medians: wallMs=${engine.medians.wallMs} rssBytes=${engine.medians.rssBytes} cpuMs=${engine.medians.cpuMs}`);
for (const page of engine.pages) {
  console.log(`  ${page.pass ? 'PASS' : 'FAIL'} ${page.id} wallMs=${page.wallMs.toFixed(1)}${page.reason ? ` reason=${page.reason}` : ''}`);
}
console.log(`baseline written to ${savePath}`);
process.exit(engine.pass ? 0 : 1);
