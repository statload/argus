// What must never be inside a published SDK tarball (docs/security.md, G17), as pure functions so
// check-tarballs.mjs and its test (content-scan.test.mjs) use exactly the same rules:
//
// * forbidden paths: source maps, tests and fixtures, build configurations, local files (.env,
//   .npmrc, .DS_Store, editor folders), key material, logs, coverage output;
// * secret-shaped content: private keys, npm / GitHub / AWS / Anthropic / Slack / Stripe / Google
//   keys, Argus API and MCP tokens, webhook signing secrets, JWTs, paths of the build machine;
// * personal-data-shaped content: e-mail addresses outside reserved example domains, card numbers
//   that pass Luhn, Turkish mobile numbers, Turkish identity numbers that pass the TCKN checksum,
//   IBANs that pass mod 97.
//
// A legitimate occurrence (a documented constant that happens to look like one) is listed in
// ALLOWED with the reason; nothing else is accepted. Patterns that the SDKs' own scrubber source
// describes are regular expressions, not values, and do not match these value patterns.
//
// The credential shapes and the IBAN rule are the scrubber's own (packages/sdk-core/src/shapes.ts,
// wire-v1 §10 rules 3 and 7), imported from source: one list for what an SDK masks in an event and
// what a tarball must not contain. Node runs the .ts file as it is (type stripping).

import { CREDENTIAL_RULES, maskIbans } from '../../packages/sdk-core/src/shapes.ts';

export const FORBIDDEN_PATHS = [
  [/\.map$/, 'source map'],
  [/(^|\/)(test|tests|Tests|__tests__|__mocks__|__fixtures__|fixtures|typetest|coverage)\//, 'test file'],
  [/\.(test|spec)\.[cm]?[jt]sx?$/, 'test file'],
  [/(^|\/)(tsconfig[^/]*\.json|tsup\.config\.[cm]?[jt]s|vitest\.config\.[cm]?[jt]s|\.eslintrc[^/]*|[^/]*\.tsbuildinfo)$/, 'build configuration'],
  [/(^|\/)\.(env|npmrc|yarnrc|DS_Store|git|github|vscode|idea)([./]|$)/, 'local file'],
  [/(^|\/)\.env[^/]*$/, 'local file'],
  [/\.(pem|key|p12|pfx|keystore|jks|mobileprovision|cer|crt)$/, 'key material'],
  [/\.(log|orig|rej|swp)$/, 'leftover file'],
  [/(^|\/)\.parked-by-pack/, 'leftover of an interrupted pack'],
];

export const SECRET_CONTENT = [
  ...CREDENTIAL_RULES.map(([source, what]) => [new RegExp(source), what]),
  [/\beyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}/, 'JWT'],
  [/\/Users\/[a-z][\w.-]*\/|\/home\/runner\/|\/private\/var\/folders\//, 'path of the build machine'],
];

// Reserved for documentation (RFC 2606 / 6761) and the obvious placeholders.
const EXAMPLE_MAIL_DOMAIN = /(^|\.)(example\.(com|org|net)|example|test|invalid|localhost)$/i;

function luhn(digits) {
  let sum = 0;
  for (let i = 0; i < digits.length; i++) {
    let d = digits.charCodeAt(digits.length - 1 - i) - 48;
    if (i % 2 === 1) {
      d *= 2;
      if (d > 9) d -= 9;
    }
    sum += d;
  }
  return sum % 10 === 0;
}

export function tcknValid(s) {
  if (!/^[1-9]\d{10}$/.test(s)) return false;
  const d = [...s].map(Number);
  const odd = d[0] + d[2] + d[4] + d[6] + d[8];
  const even = d[1] + d[3] + d[5] + d[7];
  if ((((odd * 7 - even) % 10) + 10) % 10 !== d[9]) return false;
  return d.slice(0, 10).reduce((a, b) => a + b, 0) % 10 === d[10];
}

export const PERSONAL_CONTENT = [
  [/[A-Za-z0-9._%+-]+@([A-Za-z0-9-]+\.)+[A-Za-z]{2,}/g, 'e-mail address', (m) => !EXAMPLE_MAIL_DOMAIN.test(m.split('@')[1])],
  [/\b(?:\d[ -]?){12,18}\d\b/g, 'card number (Luhn)', (m) => luhn(m.replace(/[ -]/g, ''))],
  [/(?:\+90|0090|\b0)[ -]?5\d{2}[ -]?\d{3}[ -]?\d{2}[ -]?\d{2}\b/g, 'Turkish phone number', () => true],
  [/\b[1-9]\d{10}\b/g, 'Turkish identity number (TCKN)', tcknValid],
  // A candidate is an IBAN when the scrubber masks one in it (registry length, checksum).
  [/\b[A-Z]{2}\d{2}(?: ?[A-Z0-9]{4}){3,7}(?: ?[A-Z0-9]{1,3})?\b/g, 'IBAN', (m) => maskIbans(m) !== m],
];

/**
 * Known, reviewed occurrences: `[package, path regex, exact match, reason]`. Keep it short; every
 * line is a decision.
 */
// Empty on 2026-11-14: the 0.5.0 tarballs have no match (2^40 = 1099511627776 in core and the
// example timestamp 1794477600120 in the Expo README are card-shaped but fail Luhn).
export const ALLOWED = [];

export const TEXT_FILE = /\.(json|[cm]?js|[cm]?ts|d\.[cm]?ts|jsx|tsx|swift|kt|java|gradle|podspec|md|txt|h|m|mm|c|cc|cpp|modulemap|plist|xcprivacy|xml|yml|yaml|html|css|sh|properties)$|(^|\/)(LICENSE|README)[^/]*$/;

const allowed = (pkg, file, match) => ALLOWED.some(([p, re, m]) => p === pkg && re.test(file) && m === match);

/** Problems with one file of package `pkg`: a list of human-readable strings. */
export function scanEntry(pkg, file, data) {
  const out = [];
  for (const [re, what] of FORBIDDEN_PATHS) if (re.test(file)) out.push(`${what} shipped: ${file}`);
  if (!TEXT_FILE.test(file)) return out;
  const text = data.toString('utf8');
  for (const [re, what] of SECRET_CONTENT) {
    const m = text.match(re);
    if (m) out.push(`${what} in ${file}: ${m[0].slice(0, 40)}`);
  }
  // As in the scrubber (wire-v1 §10): digits inside a UUID are an identifier, never a card or a
  // phone number. UUIDs are masked (same length) before the personal-data rules run.
  const masked = text.replace(/[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}/g, (u) => 'u'.repeat(u.length));
  for (const [re, what, real] of PERSONAL_CONTENT) {
    for (const m of masked.matchAll(re)) {
      if (real(m[0]) && !allowed(pkg, file, m[0])) out.push(`${what} in ${file}: ${m[0].slice(0, 40)} (personal-data shaped; if it is a reviewed constant, add it to ALLOWED in content-scan.mjs with the reason)`);
    }
  }
  return out;
}
