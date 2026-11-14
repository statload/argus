// argus-repro-runtime.mjs: the runtime of every reproduction Argus generates (docs/adr/0040).
// The same file for every issue. A generated `*.steps.mjs` holds the recipe as DATA (a JSON
// document) and calls the helpers below with it; nothing recorded from an application or a user
// is ever evaluated as code. App specifics live in `argus-repro.config.json` (never in the
// generated files): base URL, route parameters, field values, target overrides, selector order.
import fs from 'node:fs';
import path from 'node:path';
import zlib from 'node:zlib';
import { fileURLToPath } from 'node:url';

export const RUNTIME_VERSION = 1;

/** A step could not be carried out for a reason outside the app's behaviour. */
export class Blocked extends Error {
  constructor(reason, step, detail) {
    super(`reproduction blocked (${reason}) at step ${step}: ${detail}`);
    this.name = 'ArgusReproBlocked';
    this.reason = reason;
    this.step = step;
    this.detail = detail;
  }
}

/** `ARGUS_REPRO_CONFIG`, else `argus-repro.config.json` next to the generated file; `{}` without one. */
export function loadConfig(moduleUrl) {
  const file = process.env.ARGUS_REPRO_CONFIG || path.join(path.dirname(fileURLToPath(moduleUrl)), 'argus-repro.config.json');
  try {
    return JSON.parse(fs.readFileSync(file, 'utf8'));
  } catch (e) {
    if (e && e.code === 'ENOENT') return {};
    throw new Error(`argus-repro: cannot read ${file}: ${e.message}`);
  }
}

const PLACEHOLDER = {
  email: 'repro@example.test',
  tel: '+15550100123',
  url: 'https://example.test/',
  date: '2026-01-15',
  'datetime-local': '2026-01-15T10:00',
  time: '10:00',
  month: '2026-01',
  week: '2026-W03',
  number: '12',
  color: '#336699',
  password: 'Repro-Password-1',
};
const LENGTHS = { '1-8': 4, '9-32': 12, '33-256': 40, '257+': 300 };

/** A stand-in of the recorded kind and length class: the session's own value is never recorded. */
export function placeholder(input) {
  const kind = (input && input.kind) || 'text';
  if (input && input.length === 'empty') return '';
  if (PLACEHOLDER[kind]) return PLACEHOLDER[kind];
  return 'r'.repeat(LENGTHS[input && input.length] || 6);
}

/** A CSS string literal for an attribute value (quotes, backslashes and line breaks escaped). */
export function cssString(s) {
  return `"${String(s).replace(/["\\]/g, (c) => `\\${c}`).replace(/[\n\r\f\u2028\u2029]/g, (c) => `\\${c.charCodeAt(0).toString(16)} `)}"`;
}

/** The paths a route shape stands for (`/listings/:id` → `/listings/<anything>`). */
export function routeRegExp(route) {
  const parts = String(route)
    .split('/')
    .map((seg) => (/^(:.+|\[.+\]|\{.+\}|\*)$/.test(seg) ? '[^/]+' : seg.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')));
  return new RegExp(`^${parts.join('/')}$`);
}

function frames(stack) {
  const out = [];
  for (const line of String(stack || '').split('\n').slice(1, 129)) {
    const m = /^\s*at (?:(.*?) \()?(.*?):(\d+):(\d+)\)?$/.exec(line);
    if (m) out.push({ function: m[1] || undefined, file: m[2], line: Number(m[3]), column: Number(m[4]), in_app: !/node_modules|^node:|^native /.test(m[2]) });
  }
  return out;
}

/** A page error as a wire-v1 error event (when the app's SDK reported nothing of its own). */
export function pageErrorEvent(e, at = new Date()) {
  return {
    kind: 'error',
    platform: 'web',
    occurred_at: at.toISOString(),
    exception: { handled: false, mechanism: 'onerror', values: [{ type: e.name || 'Error', message: String(e.message || '').slice(0, 2048), stack: { format: 'js', frames: frames(e.stack), raw: String(e.stack || '').slice(0, 16384) } }] },
  };
}

function matches(recipe, type, message) {
  const m = recipe.failure && recipe.failure.match;
  if (!m || !m.type || type !== m.type) return false;
  return !m.message_pattern || new RegExp(m.message_pattern).test(String(message || ''));
}

function readBatch(request) {
  let body = request.postDataBuffer();
  if (!body) return undefined;
  try {
    if (body[0] === 0x1f && body[1] === 0x8b) body = zlib.gunzipSync(body);
    const batch = JSON.parse(body.toString('utf8'));
    return batch && batch.schema_version === 1 && Array.isArray(batch.events) ? batch : undefined;
  } catch {
    return undefined;
  }
}

/**
 * Drives `page` through the recipe. Returns the step helpers the generated module calls, and
 * `finish()`, which waits for the failure to settle and returns what was observed.
 */
export function session(page, recipe, config = {}) {
  const cfg = { ...config, selectors: { prefer: ['test_id', 'role', 'label', 'selector'], ...(recipe.selectors || {}), ...(config.selectors || {}) } };
  const stepTimeout = (cfg.timeouts && cfg.timeouts.step) || 10000;
  const settleMs = (cfg.timeouts && cfg.timeouts.settle) || 6000;
  const base = String(cfg.baseUrl || process.env.BASE_URL || recipe.base_url || '').replace(/\/+$/, '');
  const obs = { pageErrors: [], sdkErrors: [], sdkEvents: 0, requests: [], console: [], steps: [], unconfirmed: [], ambiguous: [], traces: new Set() };
  let cursor = 0;

  page.on('pageerror', (e) => obs.pageErrors.push({ name: e.name, message: e.message, stack: e.stack, at: new Date() }));
  page.on('console', (m) => {
    if (m.type() === 'error' && obs.console.length < 50) obs.console.push(m.text().slice(0, 300));
  });
  page.on('response', (r) => obs.requests.push({ method: r.request().method(), path: new URL(r.url()).pathname, status: r.status() }));
  // The trace the app's SDK sent with a request: what a backend's error report names (wire-v1 §3).
  page.on('request', (r) => {
    const tp = /^00-([0-9a-f]{32})-/.exec(r.headers()['traceparent'] || '');
    if (tp && obs.traces.size < 100) obs.traces.add(tp[1]);
  });
  page.on('requestfailed', (r) => obs.requests.push({ method: r.method(), path: new URL(r.url()).pathname, status: 0, failed: true }));
  const ingest = cfg.ingest || {};
  const intercepting =
    ingest.intercept === false
      ? Promise.resolve()
      : page.route(
          (u) => u.pathname.endsWith('/v1/events'),
          async (route) => {
            const batch = readBatch(route.request());
            if (!batch) return route.continue();
            // The app's own Argus SDK reported this: keep its errors, answer as the server would,
            // and send nothing on (a reproduction run is not production traffic).
            for (const e of batch.events) {
              obs.sdkEvents++;
              if ((e.kind === 'error' || e.kind === 'crash') && obs.sdkErrors.length < 20) obs.sdkErrors.push({ ...(batch.defaults || {}), ...e });
            }
            const results = batch.events.map((e) => ({ event_id: e.event_id, status: 'accepted' }));
            return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ schema_version: 1, batch_id: batch.batch_id, results }) });
          },
        );

  const note = (step, how) => obs.steps.push({ n: step.n, key: step.key, how });
  const failed = recipe.failure && recipe.failure.match && recipe.failure.match.request;
  const failedRe = failed && failed.route && failed.route.startsWith('/') ? routeRegExp(failed.route) : undefined;
  const recurrence = () => {
    // A backend failure, seen from the browser: the request it failed on fails the same way again.
    if (failedRe) {
      const r = obs.requests.find((q) => q.method === failed.method && failedRe.test(q.path) && (failed.status ? q.status === failed.status : q.failed));
      if (r) return { source: 'request', type: `${r.method} ${failed.route}`, message: `answered ${r.status || 'nothing'}` };
    }
    for (const e of obs.sdkErrors) for (const v of (e.exception && e.exception.values) || []) if (matches(recipe, v.type, v.message)) return { source: 'sdk', type: v.type, message: v.message };
    for (const e of obs.pageErrors) if (matches(recipe, e.name, e.message)) return { source: 'pageerror', type: e.name, message: e.message };
    return null;
  };

  async function locate(step) {
    const t = step.target || {};
    const over = (cfg.targets || {})[step.target_key];
    const attr = cfg.selectors.testIdAttribute || 'data-testid';
    const candidates = [];
    if (over) {
      if (over.testId) candidates.push(['override test id', page.locator(`[${over.testIdAttribute || attr}=${cssString(over.testId)}]`)]);
      if (over.role) candidates.push(['override role', page.getByRole(over.role, over.name ? { name: over.name, exact: true } : {})]);
      if (over.label) candidates.push(['override label', page.getByLabel(over.label, { exact: true })]);
      if (over.text) candidates.push(['override text', page.getByText(over.text, { exact: true })]);
      if (over.css) candidates.push(['override css', page.locator(over.css)]);
    }
    for (const how of cfg.selectors.prefer) {
      if (how === 'test_id' && t.test_id) candidates.push(['test id', page.locator(`[${attr}=${cssString(t.test_id)}]`)]);
      if (how === 'role' && t.role && t.name) candidates.push(['role and name', page.getByRole(t.role, { name: t.name, exact: true })]);
      if (how === 'label' && t.name && /^(textbox|combobox|checkbox|radio|switch)$/.test(t.role || '')) candidates.push(['label', page.getByLabel(t.name, { exact: true })]);
      if (how === 'selector' && t.selector) candidates.push(['selector', page.locator(t.selector)]);
    }
    if (!candidates.length) throw new Blocked('selector', step.n, `nothing recorded or configured finds the target of "${step.key}"; add targets["${step.target_key}"] to argus-repro.config.json`);
    const deadline = Date.now() + stepTimeout;
    for (;;) {
      for (const [how, loc] of candidates) {
        let n = 0;
        try {
          n = await loc.count();
        } catch {
          n = 0; // a selector this engine cannot parse finds nothing
        }
        if (n > 0) {
          note(step, n > 1 ? `${how} (first of ${n})` : how);
          // Several elements answer: the test presses the first, which may not be the one the user pressed.
          if (n > 1) obs.ambiguous.push({ n: step.n, key: step.key, matches: n, how });
          return loc.first();
        }
      }
      if (Date.now() > deadline) throw new Blocked('selector', step.n, `no element matches the target of "${step.key}" (${candidates.map((c) => c[0]).join(', ')} tried for ${stepTimeout} ms); add targets["${step.target_key}"] to argus-repro.config.json`);
      await page.waitForTimeout(200);
    }
  }

  function url(step) {
    const to = step.to || '/';
    const concrete = (cfg.routes || {})[to] ?? (/[:[{*]/.test(to) ? undefined : to);
    if (concrete === undefined) throw new Blocked('fixture', step.n, `the route ${to} needs real parameters: add routes["${to}"] to argus-repro.config.json`);
    if (!base) throw new Blocked('fixture', step.n, 'no base URL: set baseUrl in argus-repro.config.json or BASE_URL');
    return base + concrete;
  }

  async function waitUntil(test, ms) {
    const deadline = Date.now() + ms;
    while (Date.now() < deadline) {
      if (test()) return true;
      await page.waitForTimeout(100);
    }
    return test();
  }

  return {
    observed: obs,
    async begin() {
      await intercepting;
      // Page loads carry no trace header of their own (the app's SDK adds one to fetch / XHR only): the
      // run gives each document request of the app a fresh W3C trace, so a backend that fails on it
      // reports the failure in a trace the run knows (wire-v1 §3). Its other requests are left alone.
      const origin = base ? new URL(base).origin : undefined;
      if (origin && cfg.traceDocuments !== false) {
        await page.route(
          (u) => u.origin === origin,
          (route) => {
            const req = route.request();
            if (req.resourceType() !== 'document' || req.headers()['traceparent']) return route.fallback();
            const hex = (n) => Array.from({ length: n }, () => Math.floor(Math.random() * 16).toString(16)).join('');
            const trace = hex(32);
            if (obs.traces.size < 100) obs.traces.add(trace);
            return route.fallback({ headers: { ...req.headers(), traceparent: `00-${trace}-${hex(16)}-01` } });
          },
        );
      }
      if (recipe.preconditions && recipe.preconditions.authentication === 'signed_in' && !cfg.signedIn)
        throw new Blocked('auth', 0, 'the failing session was signed in: give the run a signed-in browser state (storageState in argus-repro.config.json) or map a sign-in step');
    },
    async open(step) {
      await page.goto(url(step));
      note(step, 'goto');
    },
    async route(step) {
      const re = routeRegExp(step.to || '/');
      try {
        await page.waitForURL((u) => re.test(u.pathname) || re.test(u.pathname + u.hash), { timeout: stepTimeout });
        note(step, 'url reached');
      } catch {
        obs.unconfirmed.push({ n: step.n, key: step.key, why: 'the route was not reached' });
      }
    },
    async click(step) {
      const loc = await locate(step);
      for (let i = 0; i < Math.max(1, step.repeat || 1); i++) await loc.click({ timeout: stepTimeout });
    },
    async fill(step) {
      const loc = await locate(step);
      const given = (cfg.values || {})[step.key];
      const value = given !== undefined ? String(given) : placeholder(step.input);
      if (step.input && step.input.kind === 'select') await loc.selectOption(given !== undefined ? String(given) : { index: 1 });
      else if (step.input && step.input.kind === 'file') throw new Blocked('fixture', step.n, `a file is needed: add values["${step.key}"] (a path) to argus-repro.config.json`);
      else await loc.fill(value);
      if (given === undefined) note(step, 'placeholder value');
    },
    async press(step) {
      const loc = await locate(step);
      await loc.press(step.key_name, { timeout: stepTimeout });
    },
    async submit(step) {
      const loc = await locate(step);
      await loc.evaluate((f) => (typeof f.requestSubmit === 'function' ? f.requestSubmit() : f.submit()));
    },
    async request(step) {
      const re = step.route && step.route.startsWith('/') ? routeRegExp(step.route) : undefined;
      const want = (r) => (step.method === '?' || r.method === step.method) && (!re || re.test(r.path)) && (step.no_answer ? r.failed : !r.failed);
      const found = await waitUntil(() => {
        const i = obs.requests.findIndex((r, k) => k >= cursor && want(r));
        if (i >= 0) cursor = i + 1;
        return i >= 0;
      }, stepTimeout);
      if (found) note(step, 'request seen');
      else obs.unconfirmed.push({ n: step.n, key: step.key, why: `${step.method} ${step.route || ''} was not sent` });
    },
    /** Makes a request the recipe saw fail without an answer fail the same way (from now on). */
    async stage(step) {
      if (cfg.faults === 'none') return obs.steps.push({ n: step.n, key: step.key, how: 'not staged (faults: none)' });
      // Only a recorded route shape is staged: without one, nothing could be aimed at.
      if (!step.route || !step.route.startsWith('/')) return obs.steps.push({ n: step.n, key: step.key, how: 'not staged (no route recorded)' });
      const re = routeRegExp(step.route);
      const method = step.method && step.method !== '?' ? step.method : undefined;
      await page.route(
        (u) => re.test(u.pathname),
        (route) => (!method || route.request().method() === method ? route.abort('failed') : route.fallback()),
      );
      note(step, 'staged: aborted like in production');
    },
    async offline(step, offline) {
      await page.context().setOffline(offline);
      note(step, offline ? 'offline' : 'online');
    },
    async mapped(step, fn) {
      await fn(page, cfg);
      note(step, 'reproduction map');
    },
    skip(step, why) {
      obs.steps.push({ n: step.n, key: step.key, how: `not driven: ${why}` });
    },
    /** Runs the steps, waits for the failure (or the settle time) and reports what happened. A step
     * that throws carries what was observed until then (`error.observed`). */
    async run(steps) {
      try {
        await this.begin();
        await steps();
      } catch (e) {
        if (e && typeof e === 'object') e.observed = report();
        throw e;
      }
      await waitUntil(() => recurrence() !== null, settleMs);
      return report();
    },
  };

  function report() {
      const r = recurrence();
      const events = obs.sdkErrors.length ? obs.sdkErrors : obs.pageErrors.map((e) => pageErrorEvent(e, e.at));
      return {
        runtime_version: RUNTIME_VERSION,
        recurrence: r,
        observed: { errors: events, error_source: obs.sdkErrors.length ? 'sdk' : 'pageerror', sdk_events: obs.sdkEvents, page_errors: obs.pageErrors.length, console_errors: obs.console, requests: obs.requests.slice(-50), traces: [...obs.traces] },
        steps: obs.steps,
        unconfirmed: obs.unconfirmed,
        ambiguous: obs.ambiguous,
        explain() {
          if (!r) return 'the failure did not occur';
          return `the failure Argus observed in production occurred again (${r.type}: ${String(r.message).slice(0, 200)})`;
        },
      };
  }
}
