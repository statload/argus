import type { DeviceInfo } from '@getargus/core';

// The order matters: Edge and Opera user agents also say Chrome, every Chromium also says Safari.
// User-agent reduction keeps the major version in the string, which is all that is read.
const AGENTS: Array<[string, RegExp]> = [
  ['Edge', /\bEdg\w*\/(\d+)/],
  ['Opera', /\bOPR\/(\d+)/],
  ['Firefox', /\b(?:Firefox|FxiOS)\/(\d+)/],
  ['Chrome', /\b(?:Chrome|CriOS)\/(\d+)/],
  ['Safari', /\bVersion\/(\d+).* Safari\//],
];

/**
 * What a reproduction needs to know about the browser and that it can tell without asking: the
 * language tag, the IANA time zone, the browser family and MAJOR version (not the user agent),
 * and the effective connection type. Low-entropy values only; nothing that identifies the user
 * beyond what every request header already carries. Odd values are left out, never cut.
 */
export function deviceContext(nav: Navigator & { connection?: { effectiveType?: string } }): DeviceInfo {
  const out: Record<string, string> = {};
  const set = (key: string, v: unknown, max: number): void => {
    if (typeof v === 'string' && v && v.length <= max && /^[\w.+/-]+$/.test(v)) out[key] = v;
  };
  try {
    set('locale', nav.language, 35);
    set('timezone', Intl.DateTimeFormat().resolvedOptions().timeZone, 64);
    for (const [name, re] of AGENTS) {
      const m = re.exec(nav.userAgent);
      if (m) {
        out.browser = name;
        out.browser_version = m[1]!;
        break;
      }
    }
    set('connection', nav.connection?.effectiveType, 20);
  } catch {
    // Best effort: a runtime without Intl or these navigator fields sends less.
  }
  return out;
}
