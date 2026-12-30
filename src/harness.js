import fsp from 'node:fs/promises';
import path from 'node:path';
import { CORPUS, startCorpusServer } from './corpus.js';

export function extractVisibleText(html) {
  return String(html ?? '')
    .replace(/<script[\s\S]*?<\/script>/gi, ' ')
    .replace(/<style[\s\S]*?<\/style>/gi, ' ')
    .replace(/<noscript[\s\S]*?<\/noscript>/gi, ' ')
    .replace(/<[^>]+>/g, ' ')
    .replace(/&amp;/g, '&')
    .replace(/&lt;/g, '<')
    .replace(/&gt;/g, '>')
    .replace(/&quot;/g, '"')
    .replace(/&#39;/g, "'")
    .replace(/\s+/g, ' ')
    .trim();
}

export function median(values) {
  const nums = values.filter((value) => typeof value === 'number' && Number.isFinite(value)).sort((a, b) => a - b);
  if (nums.length === 0) return null;
  const mid = Math.floor(nums.length / 2);
  return nums.length % 2 === 0 ? (nums[mid - 1] + nums[mid]) / 2 : nums[mid];
}

export function evaluatePageResult(page, result) {
  const visible = result.visibleText ?? extractVisibleText(result.output);
  const missing = (page.expect ?? []).filter((token) => !visible.includes(token));
  if (missing.length > 0) {
    return { pass: false, reason: `missing expected token: ${missing.join(', ')}`, visible };
  }
  return { pass: true, reason: null, visible };
}

function summarizeEngine(name, pages) {
  const passed = pages.filter((page) => page.pass).length;
  const failed = pages.length - passed;
  return {
    engine: name,
    pages,
    medians: {
      wallMs: median(pages.map((page) => page.wallMs)),
      rssBytes: median(pages.map((page) => page.rssBytes)),
      cpuMs: median(pages.map((page) => page.cpuMs)),
    },
    passed,
    failed,
    passRate: pages.length === 0 ? 0 : passed / pages.length,
    pass: failed === 0,
  };
}

export async function runConformance({
  engines,
  corpus = CORPUS,
  timeoutMs = 25000,
  server = null,
  savePath = null,
} = {}) {
  if (!Array.isArray(engines) || engines.length === 0) {
    throw new Error('runConformance requires at least one engine adapter.');
  }
  const ownServer = server ?? (await startCorpusServer());
  const report = {
    generatedAt: new Date().toISOString(),
    corpus: corpus.map((page) => ({ id: page.id, type: page.type, path: page.path, expect: page.expect })),
    engines: {},
  };
  try {
    for (const engine of engines) {
      const pages = [];
      for (const page of corpus) {
        const url = `${ownServer.url}${page.path}`;
        const started = performance.now();
        try {
          const result = await engine.runPage({ page, url, timeoutMs });
          const wallMs = result.wallMs ?? performance.now() - started;
          const evaluated = evaluatePageResult(page, result);
          pages.push({
            id: page.id,
            type: page.type,
            url,
            pass: evaluated.pass,
            reason: evaluated.reason,
            wallMs,
            rssBytes: result.rssBytes ?? null,
            cpuMs: result.cpuMs ?? null,
          });
        } catch (err) {
          pages.push({
            id: page.id,
            type: page.type,
            url,
            pass: false,
            reason: err?.message ?? String(err),
            wallMs: performance.now() - started,
            rssBytes: null,
            cpuMs: null,
          });
        }
      }
      report.engines[engine.name] = summarizeEngine(engine.name, pages);
    }
  } finally {
    if (!server) await ownServer.close();
  }
  if (savePath) {
    await fsp.mkdir(path.dirname(savePath), { recursive: true });
    await fsp.writeFile(savePath, `${JSON.stringify(report, null, 2)}\n`);
  }
  return report;
}
