#!/usr/bin/env node
// One command for the SDK cost measurements of this directory: Node SDK cost (node.mjs), browser
// SDK cost (browser.mjs), and the long-lived Node worker memory test (node-memory-growth.mjs) with
// the sink up and with the sink down. Writes results.json and results.md (labelled with machine,
// CPU, OS, Node and Chrome versions and the date) to OUT_DIR.
//
//   pnpm install --frozen-lockfile
//   pnpm --filter @getargus/core --filter @getargus/node --filter @getargus/browser --filter @getargus/build-tools build
//   OUT_DIR=/tmp/argus-sdk-cost node scripts/sdk-cost/run-all.mjs          # ~25 min
//   SHORT=1 node scripts/sdk-cost/run-all.mjs                                # 60 s memory runs (CI-like)
//   DOWN_PLATEAU=1 node scripts/sdk-cost/run-all.mjs                         # + sink down, RATE 100, 10 min
//
// Environment: OUT_DIR (default $SDK_COST_SCRATCH or <tmpdir>/argus-sdk-cost), SKIP (comma list
// of node,browser,memory), UP_DURATION_S (600), DOWN_DURATION_S (180), RATE (25), plus each
// script's own variables (REPS, EVENTS, …). Ports: 56441–56450 (see each script).
// Exit code: 1 when a part failed or the memory test failed, 2 when it was inconclusive, else 0.
// Not measured here (needs a device): mobile frame time, battery, mobile memory.
import { writeFileSync } from 'node:fs';
import path from 'node:path';
import { browserMarkdown, runBrowser } from './browser.mjs';
import { machine, outDir } from './lib.mjs';
import { memoryGrowthMarkdown, runMemoryGrowth } from './node-memory-growth.mjs';
import { nodeMarkdown, runNode } from './node.mjs';

const OUT = outDir();
const SKIP = new Set((process.env.SKIP ?? '').split(',').filter(Boolean));
const SHORT = process.env.SHORT === '1';
const UP_S = Number(process.env.UP_DURATION_S ?? (SHORT ? 60 : 600));
const DOWN_S = Number(process.env.DOWN_DURATION_S ?? (SHORT ? 60 : 180));
const RATE = Number(process.env.RATE ?? 25);

const results = { machine: machine(), parts: {} };
const md = [];
let exit = 0;
const part = async (name, fn) => {
  if (SKIP.has(name)) {
    results.parts[name] = { skipped: true };
    md.push(`### ${name}\n\nnot run (SKIP)`);
    return;
  }
  const t0 = Date.now();
  console.error(`[run-all] ${name} …`);
  try {
    await fn();
  } catch (e) {
    exit = 1;
    results.parts[name] = { error: String(e?.stack ?? e) };
    md.push(`### ${name}\n\n**error**: ${String(e?.message ?? e)}`);
  }
  console.error(`[run-all] ${name} done in ${((Date.now() - t0) / 1000).toFixed(0)} s`);
};

await part('node', async () => {
  const r = await runNode();
  results.parts.node = r;
  md.push(nodeMarkdown(r));
});
await part('browser', async () => {
  const r = await runBrowser();
  results.parts.browser = r;
  results.machine.chrome = r.machine?.chrome;
  md.push(browserMarkdown(r));
});
await part('memory', async () => {
  const runs = [
    { mode: 'up', durationS: UP_S, rate: RATE },
    { mode: 'down', durationS: DOWN_S, rate: RATE },
    ...(process.env.DOWN_PLATEAU === '1' ? [{ mode: 'down', durationS: 600, rate: 100 }] : []),
  ];
  const out = [];
  for (const run of runs) {
    console.error(`[run-all] memory: sink ${run.mode}, ${run.durationS} s, RATE ${run.rate}`);
    const r = await runMemoryGrowth(run);
    out.push(r);
    if (r.exit_code === 1) exit = 1;
    else if (r.exit_code === 2 && exit === 0) exit = 2;
  }
  results.parts.memory = out.map((r) => ({ ...r, machine: undefined }));
  md.push(memoryGrowthMarkdown(out), '', ...out.map((r) => `- sink ${r.config.mode}, ${r.config.duration_s} s, RATE ${r.config.rate_units_per_s}: ${r.verdict} — ${r.reason}`));
});

const m = results.machine;
const header = [
  '# Argus SDK cost',
  '',
  `${m.date} · ${m.os} · ${m.cpu} (${m.cpus} logical CPUs, ${m.memory_gib} GiB) · Node ${m.node} · ${m.chrome ?? 'Chrome not run'} · load average at start ${m.loadavg_1m}`,
  '',
  'Wall-clock numbers come from a shared, loaded machine: read medians and ranges, not single values.',
  '',
];
const footer = ['', '### Not run', '', '- mobile frame time: not run (needs a device)', '- battery: not run (needs a device)', '- mobile memory: not run (needs a device)'];
const text = [...header, ...md.flatMap((x) => [x, '']), ...footer].join('\n');
writeFileSync(path.join(OUT, 'results.json'), JSON.stringify(results, null, 2));
writeFileSync(path.join(OUT, 'results.md'), text + '\n');
console.log(text);
console.error(`[run-all] wrote ${path.join(OUT, 'results.json')} and results.md`);
process.exit(exit);
