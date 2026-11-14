// Runs a test Argus generated (`import { test } from '@playwright/test'`) with the `playwright`
// library and the installed Chrome, without @playwright/test: `node run-test.mjs <test.mjs>`.
// Prints PASS or FAIL with the assertion message; exit code 0 / 1.
import fs from 'node:fs';
import path from 'node:path';
import { createRequire } from 'node:module';
import { pathToFileURL } from 'node:url';

const file = path.resolve(process.argv[2]);
const require = createRequire(path.resolve('examples/next-matrix/package.json')) // run from the repository root;
const { chromium } = require('playwright');
const tests = [];
globalThis.__argusTest = (name, fn) => tests.push({ name, fn });
const source = fs.readFileSync(file, 'utf8').replace("import { test } from '@playwright/test';", 'const test = globalThis.__argusTest;');
const shimmed = file.replace(/\.mjs$/, '.shim.mjs');
fs.writeFileSync(shimmed, source);
await import(pathToFileURL(shimmed).href);
const browser = await chromium.launch({ executablePath: '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
let failed = 0;
for (const t of tests) {
  const page = await browser.newPage();
  try {
    await t.fn({ page });
    console.log(`PASS ${path.basename(file)}: ${t.name}`);
  } catch (e) {
    failed++;
    console.log(`FAIL ${path.basename(file)}: ${t.name}: ${String(e.message).split('\n')[0]}`);
  } finally {
    await page.close();
  }
}
await browser.close();
process.exit(failed ? 1 : 0);
