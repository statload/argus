/**
 * Value shapes the scrubber masks wherever it applies its value rules (wire-v1 §10, rules 3, 4, 7
 * and 8): credentials, secrets written after their name, IBANs, IP addresses. Mirrored by crates/scrub-shapes/src/shapes.rs, which
 * the mobile core and the server's scrubber (crates/domain) both call; the conformance corpus proves the two agree.
 *
 * Self-contained on purpose (no imports): scripts/sdk-release/content-scan.mjs imports this file
 * directly, so the tarball scan and the scrubber use one list of credential shapes.
 */

/**
 * `[pattern, what it is]`. One pattern each, in the regular expression syntax both JavaScript and
 * Rust's `regex-lite` read the same way (ASCII `\b`, no look-around, no inline flags).
 */
export const CREDENTIAL_RULES: readonly (readonly [string, string])[] = [
  ['-----BEGIN [A-Z ]*PRIVATE KEY-----[\\s\\S]*?(?:-----END [A-Z ]*PRIVATE KEY-----|$)', 'private key'],
  ['\\bsk-(?:(?:ant|proj|svcacct|admin)-[A-Za-z0-9_-]{20,}|[A-Za-z0-9]{32,})', 'Anthropic / OpenAI API key'],
  ['\\bgh[pousr]_[A-Za-z0-9]{36,}', 'GitHub token'],
  ['\\bgithub_pat_[A-Za-z0-9_]{40,}', 'GitHub token'],
  ['\\bnpm_[A-Za-z0-9]{36}', 'npm token'],
  ['\\bxox[abposr]-[A-Za-z0-9-]{10,}', 'Slack token'],
  ['hooks\\.slack\\.com/services/T[A-Za-z0-9]+/B[A-Za-z0-9]+/[A-Za-z0-9]+', 'Slack webhook URL'],
  ['\\b(?:AKIA|ASIA)[0-9A-Z]{16}\\b(?:[ \\t]*[,:;=|][ \\t]*["\']?[A-Za-z0-9/+]{40})?', 'AWS access key id'],
  [
    '\\b(?:aws_secret_access_key|AWS_SECRET_ACCESS_KEY|aws_secret_key|AWS_SECRET_KEY|secretAccessKey|SecretAccessKey)["\']?[ \\t]*[:=][ \\t]*["\']?[A-Za-z0-9/+]{40}',
    'AWS secret access key',
  ],
  ['\\b(?:sk|rk)_(?:live|test)_[A-Za-z0-9]{16,}', 'Stripe secret key'],
  ['\\bwhsec_[A-Za-z0-9+/=]{24,}', 'webhook signing secret'],
  ['\\bAIza[0-9A-Za-z_-]{35}', 'Google API key'],
  // Argus credentials: generate_token() is a kind prefix + 64 hex characters (two v4 UUIDs).
  ['\\bargus_(?:pk|up|rk|ak|fk|mt|mr)_[0-9A-Za-z]{16,}', 'Argus credential'],
];

export const CREDENTIAL = '[credential]';
export const PRIVATE_KEY = '[private key]';
export const IBAN = '[iban]';

const RE_CREDENTIAL = new RegExp(CREDENTIAL_RULES.map((r) => r[0]).join('|'), 'g');
/** The AWS secret rule keeps the name in front of the value (`aws_secret_access_key=[credential]`). */
const RE_SECRET_NAME = /^(?:aws_secret|secretaccesskey)/i;

function credentialReplacement(m: string): string {
  if (m.charCodeAt(0) === 45 /* - */) return PRIVATE_KEY;
  if (RE_SECRET_NAME.test(m)) return m.slice(0, m.length - 40) + CREDENTIAL;
  return CREDENTIAL;
}

/** Rule 3: credential shapes → `[credential]`, PEM private key blocks → `[private key]`. */
export function maskCredentials(s: string): string {
  if (s.length < 15) return s; // the shortest shape (`xoxb-` + 10) is 15 characters
  return mayHoldCredential(s) ? s.replace(RE_CREDENTIAL, credentialReplacement) : s;
}

/**
 * Each shape of CREDENTIAL_RULES has one of these in it: a `_` or `-` right after one of the
 * prefixes, or one of the other literals. Only skips the scan (one pass over `_` and `-`, five
 * searches: cheaper than the combined pattern on a long stack); never changes a result.
 */
const BEFORE_UNDERSCORE = ['ghp', 'gho', 'ghu', 'ghs', 'ghr', 'github', 'npm', 'aws', 'AWS', 'k_live', 'k_test', 'whsec', 'argus'];
const BEFORE_DASH = ['PRIVATE KEY', 'sk', 'xoxa', 'xoxb', 'xoxp', 'xoxo', 'xoxs', 'xoxr'];
const LITERALS = ['AKIA', 'ASIA', 'AIza', 'ecretAccessKey', 'hooks.slack.com'];

function precededBy(s: string, i: number, prefixes: readonly string[]): boolean {
  for (const p of prefixes) if (i >= p.length && s.startsWith(p, i - p.length)) return true;
  return false;
}

export function mayHoldCredential(s: string): boolean {
  for (let i = s.indexOf('_'); i !== -1; i = s.indexOf('_', i + 1)) if (precededBy(s, i, BEFORE_UNDERSCORE)) return true;
  for (let i = s.indexOf('-'); i !== -1; i = s.indexOf('-', i + 1)) if (precededBy(s, i, BEFORE_DASH)) return true;
  for (const l of LITERALS) if (s.indexOf(l) !== -1) return true;
  return false;
}

/* ------------------------------------------------------------------- secrets after their name */

/**
 * A secret-naming word, the separator after it, and the value. Group 1 (kept): the word through
 * the separator; group 2: the value, quoted (up to its closing quote) or bare (up to a space or
 * punctuation). A word inside a longer name counts only at the name's end (`auth_token=`,
 * `x-api-key:`), never in `max_tokens` or `token_count`. Turkish letters are spelled out: `/i`
 * folds ASCII only, in both languages.
 */
const RE_NAMED_SECRET =
  /((?:password|passwd|passphrase|pwd|secret|token|api[ _-]?key|authorization|cookie|session[ _-]?id|[şŞsS]ifre|parola)(?:["']?[ \t]*[:=]|[ \t]+)[ \t]*(?:(?:basic|digest)[ \t]+)?)("[^"\r\n]*|'[^'\r\n]*|[^ \t\r\n"'`,;&(){}<>[\]]+)/gi;
const RE_SCHEME = /(?:basic|digest)[ \t]+$/i;
const RE_TIGHT_ASSIGNMENT = /[^ \t]=$/;

function namedSecretReplacement(m: string, name: string, value: string): string {
  const q = value.charCodeAt(0);
  if (q === 34 || q === 39) return value.length > 1 ? name + value[0] + '[redacted]' : m;
  let alnum = 0;
  let digit = false;
  for (let i = 0; i < value.length; i++) {
    const c = value.charCodeAt(i);
    if (c >= 48 && c <= 57) {
      digit = true;
      alnum++;
    } else if ((c >= 65 && c <= 90) || (c >= 97 && c <= 122)) alnum++;
  }
  // `password=…` with nothing between the name and `=` is an assignment (configuration, a query
  // string); so is a scheme (`Authorization: Basic …`). Anything else — `key: value`, `key value`,
  // `key = value` — is also how a sentence or an SQL statement reads (`token expired`, `password:
  // required`, `u.token = ?`, `token = excluded.token`): a bare value there counts only when it
  // looks like one, a digit among at least four letters and digits, or twenty of them.
  const tight = RE_TIGHT_ASSIGNMENT.test(name) || RE_SCHEME.test(name);
  return (tight && alnum > 0) || (digit && alnum >= 4) || alnum >= 20 ? name + '[redacted]' : m;
}

/**
 * Rule 4: the value after a secret's name in free text → `[redacted]`, the name kept
 * (`password=hunter2`, `"token": "abc"`, `token abc123 rejected`, `şifre: 1234`).
 */
export function maskNamedSecrets(s: string): string {
  return RE_NAMED_HINT.test(s) ? s.replace(RE_NAMED_SECRET, namedSecretReplacement) : s;
}

/** Each name of RE_NAMED_SECRET contains one of these; only skips the scan. */
const RE_NAMED_HINT = /pass|pwd|secret|token|key|authorization|cookie|session|ifre|parola/i;

/* ------------------------------------------------------------------- IBAN */

/** Country code + total length of every IBAN country of the SWIFT registry. */
const IBAN_COUNTRIES =
  'AD24AE23AL28AT20AZ28BA20BE16BG22BH22BI27BR29BY28CH21CR22CY28CZ24DE22DJ27DK18DO28EE20EG29ES24FI18FK18FO18FR27' +
  'GB22GE22GI23GL18GR27GT28HN28HR21HU28IE22IL23IQ23IS26IT27JO30KW30KZ20LB28LC32LI21LT20LU20LV21LY25MC27MD24ME22' +
  'MK19MN20MR27MT31MU30NI28NL18NO15OM23PK24PL28PS29PT25QA29RO24RS22RU33SA24SC31SD18SE24SI19SK24SM27SO23ST25SV28' +
  'TL23TN24TR26UA29VA22VG24XK20YE30';

let ibanLengths: Map<string, number> | undefined;

export function ibanLength(country: string): number | undefined {
  if (!ibanLengths) {
    ibanLengths = new Map();
    for (let i = 0; i < IBAN_COUNTRIES.length; i += 4) {
      ibanLengths.set(IBAN_COUNTRIES.slice(i, i + 2), Number(IBAN_COUNTRIES.slice(i + 2, i + 4)));
    }
  }
  return ibanLengths.get(country);
}

/** ISO 13616 check: country and check digits moved to the end, letters as 10–35, mod 97 = 1. */
export function ibanChecksumOk(iban: string): boolean {
  let mod = 0;
  for (let k = 0; k < iban.length; k++) {
    const c = iban.charCodeAt((k + 4) % iban.length);
    if (c >= 48 && c <= 57) mod = (mod * 10 + (c - 48)) % 97;
    else if (c >= 65 && c <= 90) mod = (mod * 100 + (c - 55)) % 97;
    else return false;
  }
  return mod === 1;
}

const isWordCode = (c: number): boolean => (c >= 48 && c <= 57) || (c >= 65 && c <= 90) || (c >= 97 && c <= 122) || c === 95;
const isIbanCode = (c: number): boolean => (c >= 48 && c <= 57) || (c >= 65 && c <= 90);
const RE_IBAN_START = /\b[A-Z]{2}[0-9]{2}/g;

/**
 * The end of the IBAN starting at `i`, or -1: exactly the country's length of `[A-Z0-9]`, single
 * spaces allowed between them (the print form `TR33 0006 1005 …`), followed by no word character,
 * passing the checksum. Uppercase only: a lowercase hex token (`be12…`, 16 characters, the length
 * of a Belgian IBAN) is an identifier far more often than an IBAN.
 */
function ibanEnd(s: string, i: number, len: number): number {
  let compact = '';
  let j = i;
  while (compact.length < len) {
    let c = s.charCodeAt(j);
    if (c === 32 && compact.length >= 4) {
      c = s.charCodeAt(j + 1);
      if (!isIbanCode(c)) return -1;
      j++;
    }
    if (!isIbanCode(c)) return -1;
    compact += s[j];
    j++;
  }
  if (j < s.length && isWordCode(s.charCodeAt(j))) return -1;
  return ibanChecksumOk(compact) ? j : -1;
}

/** Rule 7: an IBAN of any registry country, compact or in groups of four → `[iban]`. */
export function maskIbans(s: string): string {
  if (s.length < 15) return s; // the shortest IBAN (Norway) has 15 characters
  RE_IBAN_START.lastIndex = 0;
  let out = '';
  let last = 0;
  for (let m = RE_IBAN_START.exec(s); m; m = RE_IBAN_START.exec(s)) {
    const len = ibanLength(m[0].slice(0, 2));
    if (len === undefined) continue;
    const end = ibanEnd(s, m.index, len);
    if (end === -1) continue;
    out += s.slice(last, m.index) + IBAN;
    last = end;
    RE_IBAN_START.lastIndex = end;
  }
  return last === 0 ? s : out + s.slice(last);
}

/* ------------------------------------------------------------------- IP addresses */

const RE_IPV4 = /[0-9]{1,3}\.[0-9]{1,3}\.[0-9]{1,3}\.[0-9]{1,3}/g;
// Bounded repetitions keep the scan linear on long hex text; the checks below reject a match
// that is only part of a longer run.
const RE_IPV6 = /(?:[0-9A-Fa-f]{1,4})?(?::[0-9A-Fa-f]{0,4}){2,8}/g;
const isDigitCode = (c: number): boolean => c >= 48 && c <= 57;

function octetOk(o: string): boolean {
  return (o.length === 1 || o.charCodeAt(0) !== 48) && Number(o) <= 255;
}

/**
 * Whether three dots follow each other with digits around each (`1.2.3.4`). Only skips the scan
 * (stack traces and URLs have many dots, few of them between digits); never changes a result.
 */
function dottedQuad(s: string): boolean {
  let chain = 0;
  for (let i = s.indexOf('.'); i !== -1; i = s.indexOf('.', i + 1)) {
    if (!isDigitCode(s.charCodeAt(i - 1)) || !isDigitCode(s.charCodeAt(i + 1))) {
      chain = 0;
      continue;
    }
    if (++chain >= 3) return true;
    let j = i + 1;
    while (isDigitCode(s.charCodeAt(j))) j++;
    if (s.charCodeAt(j) !== 46) chain = 0;
    i = j - 1;
  }
  return false;
}

/**
 * IPv4: four decimal octets (0–255, no leading zero), not part of a longer dotted or word run
 * (`v1.2.3.4`, `1.2.3.4.5` and `1.2.3.4a` are not addresses). Loopback (127/8) and 0.0.0.0
 * identify nobody and are kept; any other address loses its last octet.
 */
function maskIpv4(s: string): string {
  if (s.length < 7 || !dottedQuad(s)) return s;
  RE_IPV4.lastIndex = 0;
  return s.replace(RE_IPV4, (m: string, offset: number) => {
    const before = offset > 0 ? s.charCodeAt(offset - 1) : 0;
    if (isWordCode(before) || before === 46) return m;
    const end = offset + m.length;
    const after = end < s.length ? s.charCodeAt(end) : 0;
    if (isWordCode(after) || (after === 46 && isDigitCode(s.charCodeAt(end + 1)))) return m;
    const o = m.split('.');
    if (!o.every(octetOk)) return m;
    if (o[0] === '127' || m === '0.0.0.0') return m;
    return `${o[0]}.${o[1]}.${o[2]}.0`;
  });
}

/**
 * Whether a run of hex digits and colons holds 7 colons: an address without `::` has 8 groups.
 * Only skips the scan (stack traces have many `file:line:column` colons); never changes a result.
 */
function sevenColonRun(s: string): boolean {
  let colons = 0;
  for (let i = s.indexOf(':'); i !== -1; i = s.indexOf(':', i + 1)) {
    let j = i + 1;
    let c = s.charCodeAt(j);
    while ((c >= 48 && c <= 57) || (c >= 65 && c <= 70) || (c >= 97 && c <= 102)) c = s.charCodeAt(++j);
    if (c !== 58) {
      colons = 0;
      i = j - 1;
      continue;
    }
    if (++colons >= 6) return true; // this colon and the one at j
    i = j - 1;
  }
  return false;
}

/** The first 48 bits of an IPv6 address in text form, or undefined when `c` is not one. */
function ipv6Prefix(c: string): number[] | undefined {
  const dbl = c.indexOf('::');
  if (dbl !== -1 && c.indexOf('::', dbl + 1) !== -1) return undefined;
  const parts = (t: string): string[] => (t === '' ? [] : t.split(':'));
  const left = dbl === -1 ? parts(c) : parts(c.slice(0, dbl));
  const right = dbl === -1 ? [] : parts(c.slice(dbl + 2));
  const n = left.length + right.length;
  if (dbl === -1 ? n !== 8 : n > 7) return undefined;
  if (n < 2 || !/[0-9]/.test(c)) return undefined; // `ab::cd`, `::1`, `fe80::`: not worth a mask
  for (const g of left) if (g.length < 1 || g.length > 4) return undefined;
  for (const g of right) if (g.length < 1 || g.length > 4) return undefined;
  const groups = [...left, ...new Array<string>(8 - n).fill('0'), ...right];
  return groups.slice(0, 3).map((g) => parseInt(g, 16));
}

/**
 * IPv6: 8 groups, or fewer with one `::`, of 1–4 hex digits, at least two groups and one decimal
 * digit, not inside a word or a longer run; a group followed by `.` and a digit is the start of
 * an embedded IPv4 address (which the IPv4 rule masks). Kept: the first 48 bits (`2001:db8:85a3::`).
 */
function maskIpv6(s: string): string {
  if (s.indexOf('::') === -1 && !sevenColonRun(s)) return s;
  RE_IPV6.lastIndex = 0;
  return s.replace(RE_IPV6, (m: string, offset: number) => {
    const end = offset + m.length;
    const after = end < s.length ? s.charCodeAt(end) : 0;
    if (isWordCode(after) || after === 58 || (after === 46 && isDigitCode(s.charCodeAt(end + 1)))) return m;
    // A single leading or trailing colon is punctuation (`ip:2001:db8::1`, `fe80::1: refused`).
    const lead = m.charCodeAt(0) === 58 && m.charCodeAt(1) !== 58 ? 1 : 0;
    if (!lead) {
      const before = offset > 0 ? s.charCodeAt(offset - 1) : 0;
      if (isWordCode(before) || before === 58) return m;
    }
    const trail = m.charCodeAt(m.length - 1) === 58 && m.charCodeAt(m.length - 2) !== 58 ? 1 : 0;
    const prefix = ipv6Prefix(m.slice(lead, m.length - trail));
    if (!prefix) return m;
    while (prefix.length > 0 && prefix[prefix.length - 1] === 0) prefix.pop();
    return `${m.slice(0, lead)}${prefix.map((g) => g.toString(16)).join(':')}::${m.slice(m.length - trail)}`;
  });
}

/** Rule 8: IPv4 → last octet 0, IPv6 → /48. Idempotent: a masked address masks to itself. */
export function maskIps(s: string): string {
  return maskIpv6(maskIpv4(s));
}
