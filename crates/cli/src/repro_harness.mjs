// argus-repro-harness.mjs: runs one generated reproduction in a fresh, sandboxed Chromium and writes
// what happened as JSON (`argus repro run`, docs/adr/0040). Written next to the generated files by the
// CLI; not part of the app. Playwright is resolved from the app's project (ARGUS_REPRO_PROJECT_DIR).
//   node argus-repro-harness.mjs <steps module> <result file>
import fs from 'node:fs';
import path from 'node:path';
import { createRequire } from 'node:module';
import { pathToFileURL } from 'node:url';

const [stepsFile, resultFile] = process.argv.slice(2);
const started = Date.now();
const write = (r) => fs.writeFileSync(resultFile, JSON.stringify({ duration_ms: Date.now() - started, ...r }));

function playwright() {
  const dir = process.env.ARGUS_REPRO_PROJECT_DIR || process.cwd();
  const req = createRequire(path.join(path.resolve(dir), 'package.json'));
  for (const name of ['playwright', 'playwright-core', '@playwright/test']) {
    try {
      const pw = req(name);
      if (pw && pw.chromium) return pw;
    } catch {
      /* next */
    }
  }
  throw new Error(`Playwright is not installed in ${dir} (npm i -D playwright, or @playwright/test)`);
}

let browser;
try {
  const config = JSON.parse(process.env.ARGUS_REPRO_CONFIG_JSON || '{}');
  const { chromium } = playwright();
  // Chromium's own sandbox stays on; a fresh profile per run; the app's storage state only when configured.
  const launch = { headless: true };
  if (process.env.ARGUS_REPRO_BROWSER) launch.executablePath = process.env.ARGUS_REPRO_BROWSER;
  browser = await chromium.launch(launch);
  const context = await browser.newContext(config.storageState ? { storageState: config.storageState } : {});
  const page = await context.newPage();
  const mod = await import(pathToFileURL(path.resolve(stepsFile)).href);
  let out;
  try {
    out = await mod.reproduce(page, { ...config, signedIn: Boolean(config.storageState) || config.signedIn === true });
  } catch (e) {
    if (e && e.name === 'ArgusReproBlocked') {
      write({ result: 'blocked', blocked: { reason: e.reason, step: e.step, detail: e.detail } });
    } else {
      // A step failed (a timeout, a page that would not load): what was observed until then still counts.
      const o = (e && e.observed) || {};
      write({ result: 'failed', error_message: String((e && e.message) || e).slice(0, 2000), observed: o.observed, steps: o.steps, unconfirmed: o.unconfirmed, ambiguous: o.ambiguous, runtime_version: o.runtime_version });
    }
    process.exitCode = 0;
    out = undefined;
  }
  if (out) {
    write({ result: out.recurrence ? 'failed' : 'passed', recurrence: out.recurrence, observed: out.observed, steps: out.steps, unconfirmed: out.unconfirmed, ambiguous: out.ambiguous, runtime_version: out.runtime_version });
  }
} catch (e) {
  write({ result: 'error', blocked: { reason: 'runner', step: 0, detail: String((e && e.message) || e).slice(0, 2000) } });
} finally {
  if (browser) await browser.close().catch(() => {});
}
