import type { DeviceInfo } from '@getargus/core';

type Nav = Navigator & {
  userAgentData?: { brands?: Array<{ brand: string; version: string }> };
  connection?: { effectiveType?: string };
};

// Chromium's brand list carries a deliberately meaningless "Not…Brand" entry; the engine brand
// only says "some Chromium".
const BRANDS = ['Microsoft Edge', 'Opera', 'Google Chrome', 'Brave', 'Chromium'];
// The order matters: Edge and Opera user agents also say Chrome, every Chromium also says Safari.
const AGENTS: Array<[string, RegExp]> = [
  ['Edge', /\bEdg(?:e|A|iOS)?\/(\d+)/],
  ['Opera', /\bOPR\/(\d+)/],
  ['Firefox', /\b(?:Firefox|FxiOS)\/(\d+)/],
  ['Chrome', /\b(?:Chrome|CriOS)\/(\d+)/],
  ['Safari', /\bVersion\/(\d+)[^ ]* (?:Mobile\/\S+ )?Safari\//],
];

const word = (s: unknown, max: number): string | undefined =>
  typeof s === 'string' && s.length > 0 && s.length <= max && /^[\w.+/-]+$/.test(s) ? s : undefined;

/**
 * What a reproduction needs to know about the browser and that it can tell without asking: the
 * language tag, the IANA time zone, the browser family and MAJOR version (not the full user
 * agent), and the effective connection type. Low-entropy values only; nothing that identifies
 * the user beyond what every request header already carries.
 */
export function deviceContext(nav: Nav): DeviceInfo {
  const out: DeviceInfo = {};
  try {
    out.locale = word(nav.language, 35);
    out.timezone = word(Intl.DateTimeFormat().resolvedOptions().timeZone, 64);
    const brands = nav.userAgentData?.brands ?? [];
    const brand = BRANDS.map((name) => brands.find((b) => b.brand === name)).find((b) => b !== undefined);
    if (brand) {
      out.browser = brand.brand === 'Google Chrome' ? 'Chrome' : brand.brand === 'Microsoft Edge' ? 'Edge' : brand.brand;
      out.browser_version = word(brand.version.split('.')[0], 6);
    } else {
      for (const [name, re] of AGENTS) {
        const m = re.exec(nav.userAgent);
        if (m) {
          out.browser = name;
          out.browser_version = m[1];
          break;
        }
      }
    }
    out.connection = word(nav.connection?.effectiveType, 20);
  } catch {
    // Context is best effort: an exotic runtime without Intl or navigator fields sends less.
  }
  for (const k of Object.keys(out) as Array<keyof DeviceInfo>) if (out[k] === undefined) delete out[k];
  return out;
}
