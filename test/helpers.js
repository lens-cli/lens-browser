import { mkdtempSync, rmSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';

export function makeTempHome() {
  const dir = mkdtempSync(path.join(os.tmpdir(), 'lb-'));
  process.env.LENS_HOME = dir;
  return {
    dir,
    cleanup() {
      delete process.env.LENS_HOME;
      rmSync(dir, { recursive: true, force: true });
    },
  };
}

export function modeOf(stat) {
  return stat.mode & 0o777;
}
