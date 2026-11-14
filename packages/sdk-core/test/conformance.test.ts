/**
 * Generates and guards the conformance corpus shared with the Rust mobile core (ADR 0009). See
 * `conformance-lib.ts` for how the corpus is used; the case shapes are documented in
 * `fixtures/conformance/README.md`.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  DEFAULT_DELIVERY_CONFIG,
  DEFAULTABLE_FIELDS,
  DeliveryEngine,
  HealthState,
  LIMITS,
  MemorySpool,
  buildBatch,
  fitEvent,
  isSensitiveKey,
  keySegments,
  luhnOk,
  maxBytesFor,
  normalizePath,
  normalizeUrl,
  parseBatchResponse,
  parseRetryAfter,
  priorityOf,
  scrubAttributes,
  scrubCodeText,
  scrubEvent,
  scrubReportPayload,
  scrubText,
  stripQuery,
  tcknOk,
  truncateUtf8,
  utf8Length,
  type ArgusEvent,
  type DeliveryConfig,
  type ScrubOptions,
  type SpoolRecord,
  type TransportOutcome,
  type TransportRequest,
} from '../src/index';
import { isVersionKey } from '../src/scrub';
import { truncateChars } from '../src/util';
import { checkCorpus, concat, expand, fill, jsonClone, picker, prng, repeat, storedOutput, type Json } from './conformance-lib';

type Case = { [k: string]: Json };

const EMOJI = '😀';
const START = Date.parse('2026-11-12T10:00:00.000Z');
const uuid = (n: number): string => `00000000-0000-4000-8000-${String(n).padStart(12, '0')}`;

/* ------------------------------------------------------------------- strings */

/** Strings, or the corpus' `$repeat` / `$concat` forms of long ones. */
const STRINGS: Json[] = [
  '',
  'plain text',
  'mail ali.veli+x@example.com.tr now',
  'two a@b.co and c.d@e-f.org.',
  'not an email a@b or @b.co or a@.co',
  'got eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0In0.abcdefghijk',
  'short eyJhb.eyJz.abc stays',
  'eyJhbGciOi.eyJzdWIiOi.SflKxwRJSM-_x tail eyJxxxxx.yyyyy.zzzzz',
  'Authorization: Bearer abcdef123456.xyz',
  'BEARER\tabc12345~+/=-',
  'bearer\u{a0}abcdefgh12 nbsp',
  'bearer\u{feff}abcdefgh12 bom',
  'bearer\u0085abcdefgh12 nel is not js whitespace',
  'bearer \n\r\t abcdefgh',
  'bearer short',
  'xbearer abcdefgh12 word boundary',
  'the bearer of abcdefgh news',
  'GET https://api.example.com/v1/users/42?email=a@b.co failed',
  'https://user:pw@api.example.com:8443/users/123/offers/0193b2c4-7e1a-7c3e-9d2f-0a1b2c3d4e5f?token=abc#x',
  'see (https://x.io/u/a%40b.com/p) and "http://h/0123456789abcdef0123/z" <https://a.b/c>',
  'http://localhost:8790 https://h/?q=1 https://h#f https://h/a/1/b/22/c',
  'ftp://h/123 and custom+scheme://h/123 stay',
  'https://h/\u{a0}x https://h/x\u{3000}y https://h/x\u0085y',
  'https://h/DEADBEEFdeadbeef/cafe https://h/deadbeefdeadbee/15hex',
  'card 4111 1111 1111 1111 declined',
  'card 4111-1111-1111-1111 declined',
  'order 4111111111111112 ok',
  '13 digits 4222222222222 and 19 digits 6304000000000000000',
  '20 digits 41111111111111111111 never',
  'x4111111111111111 and 4111111111111111x and _4111111111111111_',
  'amex 3782 822463 10005 diners 3056 9309 0259 04',
  'trailing sep 4111 1111 1111 1111 - done',
  'arabic ٤١١١١١١١١١١١١١١١ fullwidth ４１１１１１１１１１１１１１１１',
  'ara +90 532 123 45 67',
  'tel 05321234567.',
  'tel 0090 532 123 45 67 x',
  'a05321234567 b+905321234567 c00905321234567',
  '+90-532-123-45-67 and 0 532 123 45 678',
  'kimlik 10000000146',
  'id 12345678901',
  'tckn in run 110000000146 and 10000000146x and x10000000146',
  'uuid 0193b2c4-7e1a-7c3e-9d2f-0a1b2c3d4e5f end',
  'digit uuid 11111111-2222-3333-4444-555555555555 and 40000000-0000-4111-8111-111111111111',
  'phone-like uuid 00000000-0000-0000-0000-053212345670 then 05321234567',
  'card next to uuid 4111111111111111 0193b2c4-7e1a-7c3e-9d2f-0a1b2c3d4e5f 10000000146',
  'trace 4bf92f3577b34da6a3ce929d0e0e4736',
  'mixed a@b.co Bearer abcdefgh1234 https://h/u/7?x=1 4111 1111 1111 1111 +905321234567 10000000146 eyJabcde.fghij.klmno',
  `emoji ${EMOJI} a@b.co ${EMOJI}${EMOJI} https://h/${EMOJI}/9`,
  'İstanbul’dan a@b.co ÇĞİÖŞÜ çğıöşü',
  'at f (https://app.example/_next/static/chunks/a.js?v=1:1:200)\n mail a@b.co',
  '/offers/987654/edit?x=1',
  '/users/0193b2c4-7e1a-7c3e-9d2f-0a1b2c3d4e5f/a@b.co/x#frag',
  '/a b/123',
  '/a\u{a0}b/123',
  '/a\u{feff}b/123',
  '/a\u0085b/123',
  '/',
  '//',
  '/123',
  'relative/123/path',
  '?only=query',
  repeat('x', 2047),
  repeat('x', 2048),
  repeat('x', 2049),
  repeat('é', 1024),
  repeat('é', 1025),
  concat(repeat('a', 2043), EMOJI),
  concat(repeat('a', 2044), EMOJI),
  concat(repeat('a', 2045), EMOJI, EMOJI),
  repeat('€', 700),
  repeat(EMOJI, 600),
  concat(repeat('4111 1111 1111 1111 ', 120), 'end'),
  concat('/', repeat('123/', 700)),
  concat(repeat('pad ', 600), 'a@b.co Bearer abcdefgh1234 https://h/u/7?x=1'),
  '\u0000\u0001\u001f"\\\u007f\u{2028}\u{2029}',
];

const KEYS: string[] = [
  'password',
  'userPassword',
  'auth_token',
  'Authorization',
  'apiKey',
  'API_KEY',
  'pin',
  'userPin',
  'OTPCode',
  'otp_code',
  'card',
  'cardNumber',
  'iban',
  'session_id',
  'set-cookie',
  'shipping',
  'ping',
  'opinion',
  'hotpath',
  'session_count',
  'cardinality',
  'pinned',
  'duration_ms',
  'error_code',
  'route',
  'PIN',
  'Pin',
  'pIn',
  'userPIN',
  'PINCode',
  'pin2',
  '2pin',
  'pin_2',
  'user2Pin',
  'ssnValue',
  'SSN',
  'Tckn',
  'tc\u{212a}kn',
  'TCKNo',
  'cvv2',
  'cvc',
  'IBANNumber',
  'myIban',
  'ibans',
  'İstanbulPin',
  'İPİN',
  'ıPin',
  'ΣΑΣ',
  'ǅpin',
  'straßePin',
  'pin\u{345}x',
  'pin\u{301}',
  'Ⅷpin',
  'ⅧPin',
  '①pin',
  `pin${EMOJI}Otp`,
  '𝐏𝐈𝐍',
  'ｐｉｎ',
  'pin.otp',
  'a.b.c',
  'PASSWORD',
  'PassWd',
  'SECRETS',
  'Token',
  'toKen',
  'İTOKEN',
  'cookieJar',
  'apikey',
  'api-key',
  'sessionId',
  'SessionID',
  'creditCard',
  'credit-card',
  'card_number',
  '',
  ' ',
  '_',
  '__proto__',
  'constructor',
  '0',
  '10',
  '01',
  'k'.repeat(64),
  'k'.repeat(65),
  `${'k'.repeat(63)}${EMOJI}`,
  `${'k'.repeat(62)}${EMOJI}`,
];

/* ------------------------------------------------------- credentials, IBAN, IP */

// Rules 3, 4, 7 and 8 of wire-v1 §10. Credential-shaped inputs are stored as `$concat` of a prefix
// and a body, so the corpus file never holds a contiguous token.
const body = (n: number): string => 'aB3dE6gH9k'.repeat(Math.ceil(n / 10)).slice(0, n);
const hexBody = (n: number): string => '0123456789abcdef'.repeat(Math.ceil(n / 16)).slice(0, n);
const CREDENTIALS: Json[] = [
  concat('sk-ant-api03-', body(40)),
  concat('sk-proj-', body(60)),
  concat('sk-', body(48)),
  concat('sk-', body(31)),
  concat('ghp_', body(36)),
  concat('ghp_', body(35)),
  concat('github_pat_', body(22), '_', body(59)),
  concat('npm_', body(36)),
  concat('xoxb-123456789012-', body(24)),
  concat('xoxb-', 'short'),
  concat('https://hooks.slack.com/services/T0ABC/B0DEF/', body(24)),
  concat('AKIA', 'Q2'.repeat(8)),
  concat('AKIA', 'Q2'.repeat(8), ', ', body(40)),
  concat('AKIA', 'Q'.repeat(15)),
  concat('aws_secret_access_key = ', body(40)),
  concat('"SecretAccessKey":"', body(40), '"'),
  concat('sk_live_', body(24)),
  concat('rk_test_', body(16)),
  concat('sk_live_', body(15)),
  concat('whsec_', hexBody(64)),
  concat('AIza', body(35)),
  concat('argus_ak_', hexBody(64)),
  concat('argus_pk_', hexBody(64)),
  concat('argus_cl_', hexBody(32)),
  concat('-----BEGIN RSA PRIVATE KEY-----\n', body(64), '\n-----END RSA PRIVATE KEY-----'),
  concat('-----BEGIN PRIVATE KEY-----\n', body(40)),
  '-----BEGIN PUBLIC KEY-----',
  'sk-fading-circle-loader-spinner-big',
  concat('task-', body(40)),
  'npm_package_version',
];
const IBANS: string[] = [
  'TR330006100519786457841326',
  'TR33 0006 1005 1978 6457 8413 26',
  'TR330006100519786457841327',
  'tr330006100519786457841326',
  'TR3300061005197864578413261',
  'TR33  0006 1005 1978 6457 8413 26',
  'DE89370400440532013000',
  'DE89 3704 0044 0532 0130 00',
  'GB82WEST12345698765432',
  'FR1420041010050500013M02606',
  'NO9386011117947',
  'BE68539007547034',
  'be68539007547034',
  'XX89370400440532013000',
];
// Rule 4: a value after a secret's name; the sentences around it must stay as they are. The first
// is the real-phone privacy scenario of scripts/fullstack-matrix (`fs.privacy`).
const NAMED: string[] = [
  'payment failed for ayse.yilmaz.fs@example.com (tel +90 532 418 27 63, TCKN 12345678950, card 4111 1111 1111 1111, token tok_fs_9fQ2xLmW7pRt3vKz, password Hunter2-fs-Pa55w0rd-zq)',
  'login failed for password hunter2',
  'token abc123def rejected',
  'password=letmein&user=ali',
  'db_password = s3cr3t',
  '{"password":"correct horse battery staple","user":"ali"}',
  "{'access_token': 'abc'}",
  'x-api-key: 9f8e7d6c5b4a',
  'api key 9f8e7d6c5b4a',
  'Authorization: Basic dXNlcjpwYXNz',
  'Cookie: sid=a1b2c3d4; theme=dark',
  'session_id=7f3a9c',
  'şifre: 1234abcd',
  'Şifre 98765432 hatalı',
  'sifre=gizli',
  'parola: Ankara06',
  'PASSWORD: Hunter22',
  'Error: password=hunter2\n    at f (a.js:1:2)',
  'token expired',
  'invalid token',
  'password is required',
  'password: required',
  'token: null',
  'invalid token: jwt malformed',
  'TokenExpiredError: jwt expired',
  'max_tokens: 1024',
  'token_count: 12',
  'tokens 1234',
  'secretary: Ayşe5',
  'Authorization: Bearer abcdefgh12345678',
  'reset your password in 24 hours',
  'Şifreniz yanlış',
  '{"token":null}',
  'password ""',
  'SELECT a.b, c FROM "users" u WHERE u.id = ? AND u.token = ?',
  'UPDATE s SET token = excluded.token WHERE password = ANY(?)',
  'token = $2',
  "SELECT 1 FROM u WHERE password = 'abc'",
  'token=?',
  'ſecret=abc ſifre=abc İpassword=x PASSWORD=ı',
];
const IPS: string[] = [
  '203.0.113.42',
  '10.1.2.3:5432',
  '198.51.100.7.',
  '127.0.0.1',
  '0.0.0.0',
  '256.1.1.1',
  '01.02.03.04',
  'v1.2.3.4',
  '1.2.3.4.5',
  '1.2.3.4a',
  '10.0.19045',
  '2001:db8:85a3:8d3:1319:8a2e:370:7348',
  '2001:db8::1',
  '[2001:db8:1:2::5]:443',
  'fe80::1ff:fe23:4567:890a%eth0',
  'FE80::1FF:FE23:4567:890A',
  '2001:0db8:0000:0000:0000:ff00:0042:8329',
  '::ffff:203.0.113.9',
  '64:ff9b::198.51.100.7',
  '::1',
  '::',
  'fe80::',
  'ab::cd',
  '10:20:30',
  '00:1a:2b:3c:4d:5e',
  'std::fmt::Display',
  'a.js:10:20',
  '1:2:3:4:5:6:7:8:9',
];
const SHAPE_STRINGS: Json[] = [
  ...CREDENTIALS,
  ...IBANS,
  ...IPS,
  ...NAMED,
  concat('key: -----BEGIN EC PRIVATE KEY-----\nMHc', body(30), '\n-----END EC PRIVATE KEY----- then sk_live_', body(20)),
  'IBAN TR33 0006 1005 1978 6457 8413 26 ve DE89 3704 0044 0532 0130 00.',
  'TR330006100519786457841326,TR330006100519786457841326',
  'GET http://192.168.1.23:8081/index.bundle?platform=ios',
  'x-forwarded-for: 198.51.100.7, 203.0.113.9 via ip:2001:db8::1',
  'fe80::1ff:fe23:4567:890a: refused',
  '41.0082, 28.9784',
  'Vec::new u32::MAX i64::from dead::beef',
  'mail a@b.co 203.0.113.42 4111 1111 1111 1111 10000000146 +905321234567',
  concat(repeat('1.2.3.4 ', 300), 'end'),
  concat(repeat('ab:', 700), '1'),
  concat(repeat('f', 3000), '::1'),
  concat(repeat('TR33', 600)),
];
const VERSION_KEYS: string[] = ['version', 'app_version', 'appVersion', 'osVersion', 'os.version', 'VERSION', 'v2Version', 'versions', 'conversion', 'Version2', 'VERSİON', 'versıon', 'tokenVersion'];

function randomShapeString(r: ReturnType<typeof picker>): Json {
  const parts: Json[] = [];
  const n = 1 + r.int(4);
  for (let i = 0; i < n; i++) {
    switch (r.int(8)) {
      case 0:
        parts.push(r.pick(CREDENTIALS));
        break;
      case 1:
        parts.push(r.pick(IBANS));
        break;
      case 2:
        parts.push(r.pick(IPS));
        break;
      case 3:
        parts.push(`${r.int(300)}.${r.int(300)}.${r.int(300)}.${r.int(300)}`);
        break;
      case 4:
        parts.push(Array.from({ length: r.pick([2, 3, 8]) }, () => r.int(65536).toString(16)).join(r.pick([':', '::'])));
        break;
      case 5:
        parts.push(r.pick(['a@b.co', '4111 1111 1111 1111', 'https://h/u/7?x=1', 'eyJabcde.fghij.klmno', 'Bearer abcdefgh1234', '10000000146']));
        break;
      case 6:
        parts.push(`${r.pick(['password', 'Token', 'api_key', 'şifre', 'cookie'])}${r.pick(['=', ': ', ' ', '":"', ' = '])}${r.pick(['hunter2', 'expired', 'abc', 'x1y2', 'null', ''])}`);
        break;
      default:
        parts.push(r.pick(['ok', 'v', 'İ', '😀', '\u{a0}', 'x', '_', '9']));
    }
  }
  const sep = r.pick([' ', ', ', ':', '.', '', '/', '\n']);
  if (parts.every((p) => typeof p === 'string')) return parts.join(sep);
  return concat(...parts.flatMap((p, i) => (i === 0 ? [p] : [sep, p])));
}

/* -------------------------------------------------------------------- random */

function randomString(r: ReturnType<typeof picker>): Json {
  const parts: Json[] = [];
  const n = 1 + r.int(4);
  for (let i = 0; i < n; i++) {
    switch (r.int(16)) {
      case 0:
        parts.push(`${r.pick(['ali', 'a.b', 'x_y%z', 'İ'])}@${r.pick(['example.com', 'b.co', 'mail.example.com.tr', 'b'])}`);
        break;
      case 1:
        parts.push(`${r.pick(['Bearer', 'bearer', 'BEARER'])}${r.pick([' ', '\t', '\u{a0}', '  '])}${r.pick(['abcdefgh1234', 'ab', 'a.b~c+d/e=f-g'])}`);
        break;
      case 2:
        parts.push(`http${r.pick(['', 's'])}://${r.pick(['', 'u:p@'])}${r.pick(['h.io', 'api.example.com:8443'])}/${r.pick(['users', 'u', 'offers'])}/${r.pick(['42', 'abc', uuid(r.int(9)), 'a@b', '0123456789abcdef', 'x%40y'])}${r.pick(['', '?q=1', '#f', '/edit'])}`);
        break;
      case 3:
        parts.push(r.pick(['4111 1111 1111 1111', '4111111111111111', '4111-1111-1111-1112', '5500 0000 0000 0004', '378282246310005', '1234567890123']));
        break;
      case 4:
        parts.push(r.pick(['+90 532 123 45 67', '05321234567', '0090 532 123 4567', '0532 123 45', '+905321234567']));
        break;
      case 5:
        parts.push(r.pick(['10000000146', '12345678901', '10000000147', '98765432109']));
        break;
      case 6:
        parts.push(r.pick([uuid(r.int(99)), '11111111-2222-3333-4444-555555555555', '4bf92f3577b34da6a3ce929d0e0e4736']));
        break;
      case 7:
        parts.push(`eyJ${r.pick(['hbGci', 'ab'])}.${r.pick(['eyJzdWIi', 'xy'])}.${r.pick(['SflKxwRJ', 'q'])}`);
        break;
      case 8:
        parts.push(`/${r.pick(['offers', 'u'])}/${r.pick(['123', 'x', uuid(1)])}${r.pick(['', '?a=1', ' x'])}`);
        break;
      case 9:
        parts.push(r.pick([EMOJI, 'çğıöşü', 'İ', '日本語', '\u{a0}', '\n', '\t']));
        break;
      case 10:
        parts.push(repeat(r.pick(['x', 'é', '€', EMOJI]), r.pick([10, 10, 10, 600, 700, 2048, 2100])));
        break;
      default:
        parts.push(r.pick(['ok', 'offer submit failed', 'undefined is not a function', 'timeout after 30s', 'v1.2.3', '42']));
    }
  }
  const sep = r.pick([' ', ' ', ', ', ':', '']);
  if (parts.every((p) => typeof p === 'string')) return parts.join(sep);
  return concat(...parts.flatMap((p, i) => (i === 0 ? [p] : [sep, p])));
}

function randomValue(r: ReturnType<typeof picker>, depth: number): Json {
  const leaf = depth >= 9 || r.chance(0.55);
  if (leaf) {
    switch (r.int(8)) {
      case 0:
        return r.pick([0, 1, -1, 42, 3.5, -0.001, 1e21, 1e-7, 123456789012345680000, 9007199254740993, 2.5e-10, 1.0]);
      case 1:
        return r.chance(0.5);
      case 2:
        return null;
      default:
        return randomString(r);
    }
  }
  if (r.chance(0.35)) {
    const n = r.pick([0, 1, 2, 3, 5, 70]);
    const out: Json[] = [];
    for (let i = 0; i < n; i++) out.push(n === 70 ? i : randomValue(r, depth + 1));
    return out;
  }
  return randomObject(r, depth + 1, r.pick([0, 1, 2, 3, 4, 6]));
}

function randomObject(r: ReturnType<typeof picker>, depth: number, n: number): { [k: string]: Json } {
  const out: { [k: string]: Json } = {};
  for (let i = 0; i < n; i++) out[r.pick(KEYS)] = randomValue(r, depth);
  return out;
}

function randomException(r: ReturnType<typeof picker>): Json {
  const values: Json[] = [];
  const n = r.pick([1, 1, 2, 3, 9]);
  for (let i = 0; i < n; i++) {
    const v: { [k: string]: Json } = {};
    if (r.chance(0.9)) v.type = r.pick(['TypeError', 'Error', '', 'E'.repeat(210), `${'E'.repeat(199)}${EMOJI}`]);
    if (r.chance(0.9)) v.message = randomString(r);
    if (r.chance(0.2)) v.extra = 'dropped by the scrubber';
    if (r.chance(0.7)) {
      const frames: Json[] = [];
      const count = r.pick([0, 1, 2, 3, 3, 3, 3, 3, 3, 3, 3, 130]);
      for (let f = 0; f < count; f++) {
        const frame: { [k: string]: Json } = { function: `fn${f}`, line: f + 1, column: 7 };
        if (r.chance(0.8)) frame.file = r.pick(['https://app.example/_next/static/chunks/a-123.js?v=1#x', 'index.android.bundle', 'a.js?dpl=abc', '']);
        if (r.chance(0.3)) frame.in_app = r.chance(0.5);
        frames.push(frame);
      }
      const stack: { [k: string]: Json } = { format: r.pick(['js', 'hermes', 'java', 'native']), frames };
      if (r.chance(0.5)) stack.raw = concat(randomString(r), '\n    at f (https://app.example/a.js?v=1:1:200)\n', r.chance(0.2) ? repeat('r', 17000) : '');
      if (r.chance(0.2)) stack.premapped = true;
      v.stack = stack;
    }
    values.push(v);
  }
  const ex: { [k: string]: Json } = { handled: r.chance(0.5), mechanism: 'explicit', values };
  if (r.chance(0.3)) ex.component_stack = concat('\n    at Offer (', randomString(r), ')', r.chance(0.3) ? repeat('c', 9000) : '');
  if (r.chance(0.2)) ex.debug_images = [{ type: 'macho', uuid: '11111111-2222-3333-4444-555555555555', image_addr: '0x104200000' }];
  return ex;
}

function nested(r: ReturnType<typeof picker>, levels: number): Json {
  let v: Json = { leaf: randomString(r), token: 'secret-value', n: 1 };
  for (let i = 0; i < levels; i++) v = r.chance(0.3) ? [v, randomString(r)] : { [`l${i}`]: v, note: randomString(r) };
  return v;
}

function randomEvent(r: ReturnType<typeof picker>, i: number): { [k: string]: Json } {
  const kind = r.pick(['error', 'crash', 'domain', 'domain', 'network', 'navigation', 'lifecycle', 'session', 'span', 'health']);
  const e: { [k: string]: Json } = { event_id: uuid(i), kind, occurred_at: new Date(START + i * 1000).toISOString() };
  if (r.chance(0.7)) e.name = r.pick(['offer.submit.failed', 'http.client', 'n'.repeat(201), `${'n'.repeat(199)}${EMOJI}`, '', 'x']);
  if (r.chance(0.4)) e.subject_id = r.pick(['user-1', '', 's'.repeat(128), 's'.repeat(129), 'a@b.co']);
  if (r.chance(0.3)) e.request_id = r.pick(['req-1', '', 'r'.repeat(129)]);
  if (r.chance(0.3)) e.artifact_set_id = r.pick(['build-1', 'a'.repeat(129)]);
  if (r.chance(0.3)) e.error_code = r.pick(['OFFER_LIMIT', 'c'.repeat(101), `${'c'.repeat(99)}${EMOJI}`]);
  if (r.chance(0.4)) e.trace_id = r.pick(['4bf92f3577b34da6a3ce929d0e0e4736', '4BF92F3577B34DA6A3CE929D0E0E4736', 'short']);
  if (r.chance(0.4)) e.span_id = r.pick(['00f067aa0ba902b7', 'nope']);
  if (r.chance(0.2)) e.parent_span_id = r.pick(['00f067aa0ba902b7', 'nope']);
  if (r.chance(0.5)) e.release = 'app@1.2.0+34';
  if (r.chance(0.3)) e.level = r.pick(['debug', 'info', 'error']);
  if (r.chance(0.2)) e.unknown_field = randomValue(r, 0);
  if (r.chance(0.8)) e.attributes = r.chance(0.1) ? r.pick<Json>([null, [], 'text', 5, {}]) : randomObject(r, 1, r.pick([1, 2, 3, 3, 4, 6, 6, 12, 70]));
  if (kind === 'error' || kind === 'crash' || r.chance(0.05)) e.exception = r.chance(0.05) ? null : randomException(r);
  if (kind === 'crash' && r.chance(0.8)) {
    const report: { [k: string]: Json } = { format: 'kscrash_json', version: '2.0.0' };
    if (r.chance(0.9)) report.payload = r.chance(0.1) ? r.pick<Json>([null, [], 'x']) : { crash: nested(r, r.pick([1, 5, 11, 12, 13, 15])), user: randomObject(r, 1, 4), list: [randomString(r), 7] };
    else report.payload_b64 = 'AAECAw==';
    e.report = report;
  }
  return e;
}

const SCRUB_OPTIONS: (ScrubOptions | undefined)[] = [
  undefined,
  undefined,
  { extraSensitiveKeys: ['ROUTE', 'İstanbul', ''] },
  { attributeAllowlist: { 'offer.submit.failed': ['route', 'duration_ms', '0', 'password', 'missing'], '*': ['shipping', 'opinion', '10'] } },
  { attributeAllowlist: { x: [] }, extraSensitiveKeys: ['ping'] },
];

/* ---------------------------------------------------------------------- cases */

function outcome(run: () => string): Case {
  try {
    return { out: run() };
  } catch {
    return { throws: true };
  }
}

function jsonCases(): Case[] {
  const texts = [
    '{"b":1,"10":2,"a":3,"2":4,"01":5,"4294967295":6,"4294967294":7,"0":8,"-1":9,"1.5":10}',
    '{"a":1,"b":2,"a":3,"__proto__":{"x":1},"constructor":null}',
    '[1.0,-0,0.0,1e21,1e-7,1.5e-7,0.000001,123456789012345680000,12345678901234567890,9007199254740993,5e-324,1.7976931348623157e308,1e999,-1e999,100,123e-20,0.1,2.5,1E3,1e+2]',
    '"a\\u0000\\u001f\\"\\\\\\/\\b\\f\\n\\r\\t\\u007f\\u2028\\u00e9\\ud83d\\ude00"',
    '  { "a" : [ 1 , 2 , { } , [ ] ] , "b" : "\\u0041" }\n',
    'null',
    'true',
    '-12.5e-1',
    '"😀 raw"',
    '{"nested":{"3":{"b":1,"1":2},"a":[{"2":1,"1":2}]}}',
    '',
    '{',
    '[1,]',
    '{"a":1,}',
    '01',
    '1.',
    '.5',
    '+1',
    "'a'",
    '"a\nb"',
    'nul',
    '[1 2]',
    '{a:1}',
    '1 2',
    '"\\x41"',
    '"\\u12"',
    'NaN',
    '-',
    '\u{a0} 1',
  ];
  return texts.map((text) => ({ text, ...outcome(() => JSON.stringify(JSON.parse(text))) }));
}

function textCases(): Case[] {
  const cases: Case[] = [];
  const samples = ['', 'abc', 'aé€😀', `${'a'.repeat(9)}${EMOJI}`, EMOJI.repeat(5), 'é'.repeat(8), '€€€€'];
  for (const s of samples) {
    cases.push({ fn: 'utf8Length', s, out: utf8Length(s) });
    for (const max of [0, 1, 2, 3, 4, 5, 8, 10, 11, 12, 13, 100]) {
      cases.push({ fn: 'truncateUtf8', s, max, out: truncateUtf8(s, max) });
      cases.push({ fn: 'truncateChars', s, max, out: truncateChars(s, max) });
    }
  }
  return cases;
}

function timeCases(): Case[] {
  const cases: Case[] = [];
  // Only the ECMAScript date-time string format with an explicit zone, and date-only forms: what
  // the SDKs emit. Engine-specific legacy formats and local-time forms are not part of the contract.
  for (const s of [
    '1970-01-01T00:00:00.000Z',
    '2026-11-12T10:00:00.000Z',
    '2026-11-12T10:00:00Z',
    '2026-11-12T10:00Z',
    '2026-11-12T13:00:00.000+03:00',
    '2026-11-12T06:30:00.500-03:30',
    '2026-11-12',
    '2026-11',
    '2026',
    '2024-02-29T23:59:59.999Z',
    '1969-12-31T23:59:59.999Z',
    '+010000-01-01T00:00:00.000Z',
    '-000001-01-01T00:00:00.000Z',
    '2026-11-12T24:00:00.000Z',
    '2026-13-01T00:00:00.000Z',
    '2026-11-12T25:00:00.000Z',
    '2026-11-12T10:60:00.000Z',
    '2026-11-12T10:00:00.000Zx',
    '',
    'now',
    '2026-11-12T10:00:00.Z',
  ]) {
    const t = Date.parse(s);
    cases.push({ fn: 'dateParse', s, out: Number.isNaN(t) ? null : t });
  }
  for (const ms of [0, START, START + 123, -1, 951782400000, 1709164800000, 4102444799999, 253402300800000, -62198755200000, 8640000000000000]) {
    cases.push({ fn: 'toISOString', ms, out: new Date(ms).toISOString() });
  }
  for (const value of ['120', ' 1.5 ', '0', '0.0004', '0.0005', 'Thu, 12 Nov 2026 10:00:30 GMT', 'Thu, 12 Nov 2026 09:00:00 GMT', '', 'soon']) {
    cases.push({ fn: 'parseRetryAfter', value, now: START, out: parseRetryAfter(value, START) ?? null });
  }
  return cases;
}

function scrubCases(): Case[] {
  const cases: Case[] = [];
  for (const key of KEYS) {
    cases.push({ fn: 'keySegments', key, out: keySegments(key) });
    cases.push({ fn: 'isSensitiveKey', key, out: isSensitiveKey(key) });
    cases.push({ fn: 'isSensitiveKey', key, extra: ['ROUTE', 'İ', ''], out: isSensitiveKey(key, ['ROUTE', 'İ', '']) });
  }
  for (const s of STRINGS) {
    const text = expand(s) as string;
    cases.push({ fn: 'scrubText', s, out: storedOutput(scrubText(text)) });
    cases.push({ fn: 'scrubCodeText', s, out: storedOutput(scrubCodeText(text)) });
    cases.push({ fn: 'normalizeUrl', s, out: storedOutput(normalizeUrl(text)) });
    cases.push({ fn: 'normalizePath', s, out: storedOutput(normalizePath(text)) });
    cases.push({ fn: 'stripQuery', s, out: storedOutput(stripQuery(text)) });
  }
  for (const s of ['4111111111111111', '4111111111111112', '0', '', '79927398713', '10000000146', '12345678901', '00000000000', '1000000014']) {
    cases.push({ fn: 'luhnOk', s, out: luhnOk(s) });
    cases.push({ fn: 'tcknOk', s, out: tcknOk(s) });
  }
  for (const s of ['1000000014a', 'abcdefghijk', '١٠٠٠٠٠٠٠١٤٦']) cases.push({ fn: 'tcknOk', s, out: tcknOk(s) });
  const r = picker(prng(0x5c4b));
  for (let i = 0; i < 400; i++) {
    const s = randomString(r);
    const text = expand(s) as string;
    cases.push({ fn: 'scrubText', s, out: storedOutput(scrubText(text)) });
    cases.push({ fn: 'scrubCodeText', s, out: storedOutput(scrubCodeText(text)) });
  }
  for (const s of SHAPE_STRINGS) {
    const text = expand(s) as string;
    cases.push({ fn: 'scrubText', s, out: storedOutput(scrubText(text)) });
    cases.push({ fn: 'scrubCodeText', s, out: storedOutput(scrubCodeText(text)) });
  }
  const rs = picker(prng(0x17a5));
  for (let i = 0; i < 300; i++) {
    const s = randomShapeString(rs);
    const text = expand(s) as string;
    cases.push({ fn: 'scrubText', s, out: storedOutput(scrubText(text)) });
    cases.push({ fn: 'scrubCodeText', s, out: storedOutput(scrubCodeText(text)) });
  }
  for (const key of [...KEYS, ...VERSION_KEYS]) cases.push({ fn: 'isVersionKey', key, out: isVersionKey(key) });
  for (const value of [
    { version: '1.2.3.4', app_version: '203.0.113.42', host: '203.0.113.42', list: ['203.0.113.42', { osVersion: '5.15.153.1-x' }] },
    { version: { ios: '1.2.3.4', note: 'mail a@b.co 2001:db8::1' }, tokenVersion: '1.2.3.4', ip: '2001:db8::1' },
    { note: concat('IBAN TR33 0006 1005 1978 6457 8413 26 key ', CREDENTIALS[4]!) },
  ] as Json[]) {
    const full = expand(value);
    cases.push({ fn: 'scrubValue', value, attributes: storedOutput(JSON.stringify(scrubAttributes(full))), payload: storedOutput(JSON.stringify(scrubReportPayload(full))) });
  }
  for (let i = 0; i < 50; i++) {
    const value = jsonClone(randomObject(r, 1, r.pick([2, 5, 5, 8, 70])));
    const full = expand(value);
    cases.push({ fn: 'scrubValue', value, attributes: storedOutput(JSON.stringify(scrubAttributes(full))), payload: storedOutput(JSON.stringify(scrubReportPayload(full))) });
  }
  for (const value of [null, [], 'x', 5, true, {}] as Json[]) {
    cases.push({ fn: 'scrubValue', value, attributes: JSON.stringify(scrubAttributes(value)), payload: JSON.stringify(scrubReportPayload(value)) });
  }

  // Events of the wire shape, with every field the scrubber touches at and around its bound.
  const events: { event: Json; options?: ScrubOptions }[] = [];
  for (let i = 0; i < 240; i++) {
    const options = r.pick(SCRUB_OPTIONS);
    events.push(options ? { event: randomEvent(r, i), options } : { event: randomEvent(r, i) });
  }
  // Fields of the wrong type. Where this implementation throws, the core must answer an error.
  const base = { event_id: uuid(1), kind: 'error', occurred_at: '2026-11-12T10:00:00.000Z' };
  for (const extra of [
    { subject_id: 5 },
    { subject_id: null },
    { request_id: ['r'] },
    { trace_id: 5, span_id: '00f067aa0ba902b7' },
    { trace_id: null },
    { span_id: 16 },
    { attributes: { a: 1 }, exception: null },
    { exception: false },
    { exception: 0 },
    { exception: '' },
    { exception: 'text' },
    { exception: 7 },
    { exception: [] },
    { exception: {} },
    { exception: { values: null } },
    { exception: { values: {} } },
    { exception: { values: [null] } },
    { exception: { values: [5, 'x', true, []] } },
    { exception: { values: [{ type: 0, message: null }] } },
    { exception: { values: [{ type: 12, message: 34.5 }] } },
    { exception: { values: [{ type: true, message: false }] } },
    { exception: { values: [{ type: ['A', 1], message: ['a@b.co', null, 2] }] } },
    { exception: { values: [{ type: { a: 1 }, message: { a: 1 } }] } },
    { exception: { values: [{ stack: {} }] } },
    { exception: { values: [{ stack: 'text' }] } },
    { exception: { values: [{ stack: 5 }] } },
    { exception: { values: [{ stack: [] }] } },
    { exception: { values: [{ stack: null }] } },
    { exception: { values: [{ stack: 0 }] } },
    { exception: { values: [{ stack: { frames: {} } }] } },
    { exception: { values: [{ stack: { frames: [null] } }] } },
    { exception: { values: [{ stack: { frames: [5, 'f', [], { file: '' }, { file: null }, { file: 0 }] } }] } },
    { exception: { values: [{ stack: { frames: [{ file: 5 }] } }] } },
    { exception: { values: [{ stack: { frames: [{ file: ['a.js?x'] }] } }] } },
    { exception: { values: [{ stack: { frames: [], raw: null } }] } },
    { exception: { values: [{ stack: { frames: [], raw: 5 } }] } },
    { exception: { values: [], component_stack: null } },
    { exception: { values: [], component_stack: 5 } },
    { report: null },
    { report: 'text' },
    { report: [] },
    { report: {} },
    { report: { payload: null } },
    { report: { payload: [1] } },
    { report: { payload: 'x' } },
    { report: { format: 'kscrash_json', payload: { token: null, password: 0, pin: false, cvv: {}, card: [] } } },
    { attributes: { token: null, password: 0, pin: false, cvv: {}, card: [], big: 1e999, neg: -1e999 } },
  ] as Json[]) {
    events.push({ event: { ...base, ...(extra as object) } });
  }
  // Protocol identifiers at their listed position (wire-v1 §10): a monitor check-in's `monitor`
  // and `check_in_id` survive while they match the grammar; the same keys anywhere else, one
  // level down, outside the grammar, or declared sensitive are scrubbed as ever.
  const checkIn = { event_id: uuid(2), kind: 'health', name: 'argus.monitor.checkin', occurred_at: '2026-11-12T10:00:00.000Z' };
  const digitIds = ['1763028000000', '10000000146', '05321234567', '4111111111111111', '4111-1111-1111-1111'];
  for (const id of digitIds) {
    events.push({ event: { ...checkIn, attributes: { monitor: id, status: 'ok', check_in_id: id, note: id, nested: { check_in_id: id, monitor: id }, list: [id] } } });
    events.push({ event: { ...checkIn, attributes: { check_in_id: id } }, options: { extraSensitiveKeys: ['check_in'] } });
    for (const other of [{ kind: 'domain' }, { name: 'sdk.health' }, { name: 'argus.monitor.checkin ' }, { name: null }, { kind: 'error' }, { kind: 5 }] as Json[]) {
      const event: { [k: string]: Json } = { ...checkIn, ...(other as object), attributes: { monitor: id, check_in_id: id } };
      if (event.name === null) delete event.name;
      events.push({ event });
    }
  }
  for (const attributes of [
    { check_in_id: 'run 4111 1111 1111 1111', monitor: 'ali@example.com' },
    { check_in_id: '', monitor: '' },
    { check_in_id: '1'.repeat(64), monitor: '4'.repeat(100) },
    { check_in_id: '1'.repeat(65), monitor: '4'.repeat(101) },
    { check_in_id: '4111111111111111\n', monitor: '4111111111111111\n' },
    { check_in_id: 'ünique-4111111111111111', monitor: 'Upper-4111111111111111' },
    { check_in_id: '_-4111111111111111', monitor: '-4111111111111111' },
    { check_in_id: 4111111111111111, monitor: ['4111111111111111'] },
    { check_in_id: null, monitor: { check_in_id: '4111111111111111' } },
    { check_in_id: '/runs/4111111111111111', monitor: 'a.b_c-4111111111111111' },
    { Check_In_Id: '4111111111111111', MONITOR: '4111111111111111' },
  ] as Json[]) {
    events.push({ event: { ...checkIn, attributes } });
  }
  // `flags` (wire-v1 §3.2): bounded, variants a string (value rules, then cut), boolean or number;
  // keys are never treated as sensitive. `recorder` is the SDK's own account and passes unchanged.
  const flagged = { event_id: uuid(3), kind: 'error', occurred_at: '2026-11-12T10:00:00.000Z' };
  const manyFlags: { [k: string]: Json } = {};
  for (let i = 0; i < 70; i++) manyFlags[`flag_${i}`] = i % 3 === 0 ? `variant-${i}` : i % 3 === 1 ? i % 2 === 0 : i;
  const crowded: { [k: string]: Json } = { skipped: null, ['k'.repeat(65)]: 'too long', also: ['skipped'] };
  for (let i = 0; i < 64; i++) crowded[`f${i}`] = true;
  crowded.last = 'beyond the limit';
  for (const flags of [
    { checkout_v2: 'on', new_nav: true, off: false, price_test: 2, ratio: 0.25, negative: -1, zero: 0 },
    { new_token_flow: true, password_reset_v2: 'on', card_form: 'b', secret: 'variant-a', pin: 1 },
    { owner: 'ali@example.com', jwt: 'eyJhbGciOi.eyJzdWIiOi.SflKxwRJSM', auth: 'Bearer abcdefgh12345678', url: 'https://app.example/users/42?token=abc', card: '4111 1111 1111 1111', phone: '+90 532 123 45 67', path: '/users/42?x=1' },
    { nil: null, obj: { a: 1 }, list: ['a'], nested: { deep: { er: true } }, empty: '', kept: 'x' },
    { '': 'empty key', ['k'.repeat(64)]: 'key fits', ['k'.repeat(65)]: 'key too long', ['ü'.repeat(64)]: 'non-ascii key fits', ['😀'.repeat(33)]: 'astral key is 66 units' },
    { long: 'v'.repeat(64), longer: 'v'.repeat(65), astral: 'a' + '😀'.repeat(40), cut_pair: 'x'.repeat(63) + '😀', shrinks: 'mail ' + 'a'.repeat(60) + '@example.com tail' },
    { 10: 'ten', 2: 'two', b: 'b', a: 'a', 1: 'one', '01': 'not an index' },
    { big: 1e21, small: 1e-7, max: 1.7976931348623157e308, int: 9007199254740993, frac: 0.1 },
    { __proto__x: 'ordinary', constructor: 'c', toString: 't', hasOwnProperty: true },
    { ['__proto__']: 'not a property in JS', after: 'x' },
    { ['__proto__']: true },
    { inf: 1e999, ninf: -1e999, fine: 1 },
    manyFlags,
    crowded,
    {},
    [],
    ['a', 'b'],
    'text',
    5,
    true,
    false,
    0,
    '',
    null,
  ] as Json[]) {
    events.push({ event: { ...flagged, flags } });
  }
  // Rules 3, 4, 7 and 8 in every scrubbed position; a version key keeps `1.2.3.4` (rule 8 only).
  const shaped = concat('ip 203.0.113.42 / 2001:db8::1 IBAN TR33 0006 1005 1978 6457 8413 26 key ', CREDENTIALS[4]!);
  events.push({
    event: {
      ...flagged,
      flags: { min_version: '2.1.0.4', ab_host: '2.1.0.4', iban: 'TR330006100519786457841326' },
      attributes: { note: shaped, app_version: '1.2.3.4', nested: { osVersion: '1.2.3.4', host: '1.2.3.4' } },
      exception: { values: [{ type: 'Error', message: shaped, stack: { format: 'js', frames: [{ file: 'http://192.168.1.5:8081/index.bundle?x=1' }], raw: shaped } }], component_stack: shaped },
    },
  });
  events.push({ event: { ...flagged, kind: 'crash', report: { format: 'kscrash_json', payload: { system: { os_version: '10.0.0.1', ip: '10.0.0.1' }, note: shaped } } } });
  events.push({ event: { ...flagged, kind: 'session', name: 'session.start', flags: { a: 'ali@example.com' }, attributes: { flags: { a: 'ali@example.com' } } } });
  events.push({ event: { ...flagged, flags: { a: 'on' }, recorder: { window_ms: 41200, scope: 'process', classes: { network: { count: 40, bytes: 18230, evicted: 340 }, token: { count: 1 } }, note: 'ali@example.com' } } });
  for (const { event, options } of events) {
    const input = jsonClone(event);
    const c: Case = { fn: 'scrubEvent', event: input };
    if (options) c.options = jsonClone(options) as unknown as Json;
    const result = outcome(() => JSON.stringify(scrubEvent(jsonClone(expand(input)) as unknown as ArgusEvent, options)));
    cases.push({ ...c, ...(typeof result.out === 'string' ? { out: storedOutput(result.out) } : result) });
  }
  return cases;
}

function fitCases(): Case[] {
  const cases: Case[] = [];
  const add = (name: string, event: Json, maxBytes?: number): void => {
    const full = jsonClone(expand(event)) as unknown as ArgusEvent;
    const c: Case = { name, event };
    if (maxBytes !== undefined) c.maxBytes = maxBytes;
    if (full && typeof full === 'object' && !Array.isArray(full)) {
      c.priority = priorityOf(full);
      c.maxBytesFor = maxBytesFor(full);
    }
    let fitted: ReturnType<typeof fitEvent>;
    try {
      fitted = maxBytes === undefined ? fitEvent(full) : fitEvent(full, maxBytes);
    } catch {
      cases.push({ ...c, throws: true });
      return;
    }
    cases.push(fitted ? { ...c, bytes: fitted.bytes, out: storedOutput(JSON.stringify(fitted.event)) } : { ...c, out: null });
  };
  const base = (kind: string, n: number): { [k: string]: Json } => ({ event_id: uuid(n), kind, occurred_at: '2026-11-12T10:00:00.000Z' });
  const frame = (i: number): Json => ({ function: `component${i}`, file: `https://app.example/_next/static/chunks/app-${i}.js`, line: i, column: 53211, in_app: true });
  const frames = (n: number): Json[] => Array.from({ length: n }, (_, i) => frame(i));

  add('small', { ...base('domain', 1), name: 'offer.submit.failed', attributes: { a: 'b' } });
  add('raw stack removed', { ...base('error', 2), exception: { values: [{ type: 'E', message: 'm', stack: { format: 'js', frames: frames(3), raw: repeat('at f (a.js:1:1)\n', 2500) } }] } });
  add('middle frames removed', { ...base('error', 3), exception: { values: [{ type: 'E', message: 'm', stack: { format: 'js', frames: frames(128), raw: repeat('r', 9000) } }, { type: 'C', message: 'cause', stack: { format: 'js', frames: frames(128) } }] } });
  add('exactly 64 frames kept', { ...base('error', 4), exception: { values: [{ type: 'E', message: 'm', stack: { format: 'js', frames: frames(64) } }], component_stack: repeat('c', 32000) } });
  add('component stack cut', { ...base('error', 5), exception: { values: [{ type: 'E', message: 'm' }], component_stack: repeat('\n    at Offer (a.js:1:1)', 1500) } });
  add('component stack cut inside a pair', { ...base('error', 6), exception: { values: [{ type: 'E', message: 'm' }], component_stack: { $repeat: [`a${EMOJI}`, 12000] } } });
  add('attribute strings to 512', { ...base('domain', 7), attributes: Object.fromEntries(Array.from({ length: 20 }, (_, i) => [`k${i}`, repeat('v', 2048)])) });
  add('attribute strings to 128', { ...base('domain', 8), attributes: Object.fromEntries(Array.from({ length: 64 }, (_, i) => [`k${i}`, i % 2 ? repeat(EMOJI, 400) : [repeat('é', 900), { deep: repeat(`x${EMOJI}`, 300) }, 5, null]])) });
  add('attributes dropped', { ...base('domain', 9), attributes: { list: fill(fill('eight ch', 64), 64), argus_truncated: 'was here', z: 1 } });
  add('attributes null', { ...base('domain', 10), attributes: null, name: repeat('n', 40000) });
  add('frames to 16 and messages to 256', {
    ...base('error', 11),
    exception: { values: Array.from({ length: 8 }, (_, i) => ({ type: 'E', message: i % 2 ? repeat(EMOJI, 1000) : repeat('m', 2048), stack: { format: 'js', frames: fill({ ...(frame(i) as object), function: repeat('f', 190) }, 128) } })), component_stack: 'x' },
  });
  add('cannot fit', { ...base('domain', 12), release: repeat('r', 40000) });
  add('crash under the crash limit', { ...base('crash', 13), report: { format: 'kscrash_json', payload: { blob: repeat('p', 400000) } } });
  add('crash over the crash limit', { ...base('crash', 14), report: { format: 'kscrash_json', payload: { blob: repeat('p', 600000) } } });
  add('crash that fits once the attributes go', { ...base('crash', 15), attributes: { note: repeat('n', 2000) }, report: { format: 'kscrash_json', payload: { blob: repeat('p', 523000) } } });
  const overhead = utf8Length(JSON.stringify({ ...base('domain', 16), name: '' }));
  add('exactly at the limit', { ...base('domain', 16), name: repeat('n', LIMITS.MAX_EVENT_BYTES - overhead) });
  add('one byte over', { ...base('domain', 17), name: repeat('n', LIMITS.MAX_EVENT_BYTES - overhead + 1) });
  for (const [name, exception] of [
    ['stack without frames', { values: [{ message: 'x', stack: {} }] }],
    ['value without message', { values: [{ type: 'E' }] }],
    ['values null', { values: null }],
    ['null value', { values: [null] }],
    ['exception text', 'text'],
    ['exception null', null],
    ['exception false', false],
  ] as [string, Json][]) {
    add(`mistyped: ${name}`, { ...base('error', 18), exception }, 60);
    add(`mistyped but fits: ${name}`, { ...base('error', 18), exception }, 4096);
  }
  // Scrubbed events against a budget that is a fraction of their size: every step, small outputs.
  const r = picker(prng(0xf17));
  for (let i = 0; i < 220; i++) {
    let event: ArgusEvent;
    try {
      event = scrubEvent(jsonClone(expand(randomEvent(r, 100 + i))) as unknown as ArgusEvent);
    } catch {
      continue;
    }
    const size = utf8Length(JSON.stringify(event));
    if (size > 3000 || (!event.attributes && !event.exception)) continue;
    add(`random ${i}`, jsonClone(event) as unknown as Json, Math.max(40, Math.floor(size * r.pick([0.97, 0.9, 0.8, 0.65, 0.5, 0.3]))));
  }
  return cases;
}

function record(id: string, priority: number, bytes: number, expiresAt: number, kind = 'domain'): Json {
  return { id, kind, priority, bytes, createdAt: 1000, expiresAt, event: { event_id: id, kind, occurred_at: '2026-11-12T10:00:00.000Z', n: bytes } };
}

async function queueCases(): Promise<Case[]> {
  const scenarios: { name: string; steps: Case[] }[] = [];
  const r = picker(prng(0x9e3));
  scenarios.push({
    name: 'upsert keeps position; peek bounds; remove',
    steps: [
      { op: 'put', records: [record('a', 1, 10, 9000), record('b', 0, 20, 9000), record('c', 2, 30, 9000)] },
      { op: 'put', records: [record('a', 3, 15, 9500, 'crash')] },
      { op: 'peek', maxEvents: 10, maxBytes: 40 },
      { op: 'peek', maxEvents: 10, maxBytes: 1 },
      { op: 'peek', maxEvents: 1, maxBytes: 1000000 },
      { op: 'peek', maxEvents: 2, maxBytes: 35 },
      { op: 'remove', ids: ['a', 'zzz'] },
      { op: 'put', records: [record('a', 1, 5, 9000), record('a', 1, 6, 9000), record('d', 1, 7, 9000)] },
      { op: 'peek', maxEvents: 100, maxBytes: 1000000 },
    ],
  });
  scenarios.push({
    name: 'prune: expired first, then lowest priority, oldest first',
    steps: [
      { op: 'put', records: [record('old', 3, 10, 5000), record('n1', 1, 10, 9000), record('l1', 0, 10, 9000), record('e1', 2, 10, 9000), record('l2', 0, 10, 9000), record('n2', 1, 10, 9000), record('c1', 3, 10, 9000), record('edge', 0, 10, 5001)] },
      { op: 'prune', now: 4999, maxBytes: 1000, maxEvents: 100 },
      { op: 'prune', now: 5000, maxBytes: 1000, maxEvents: 100 },
      { op: 'prune', now: 5000, maxBytes: 45, maxEvents: 100 },
      { op: 'prune', now: 5000, maxBytes: 1000, maxEvents: 2 },
      { op: 'prune', now: 5000, maxBytes: 0, maxEvents: 100 },
      { op: 'prune', now: 5000, maxBytes: 0, maxEvents: 0 },
    ],
  });
  for (let s = 0; s < 4; s++) {
    const steps: Case[] = [];
    let n = 0;
    const live: string[] = [];
    for (let i = 0; i < 60; i++) {
      const roll = r.int(10);
      if (roll < 5) {
        const records: Json[] = [];
        for (let k = 0, count = 1 + r.int(3); k < count; k++) {
          const id = r.chance(0.2) && live.length ? r.pick(live) : `s${s}-${n++}`;
          const priority = r.int(4);
          records.push(record(id, priority, 1 + r.int(400), 1000 + r.int(9000), ['network', 'domain', 'error', 'crash'][priority]));
          if (!live.includes(id)) live.push(id);
        }
        steps.push({ op: 'put', records });
      } else if (roll < 7) {
        steps.push({ op: 'peek', maxEvents: 1 + r.int(8), maxBytes: r.pick([1, 300, 1000, 1e9]) });
      } else if (roll < 8) {
        steps.push({ op: 'remove', ids: [r.pick(live.length ? live : ['none']), `s${s}-${r.int(n + 1)}`] });
      } else {
        steps.push({ op: 'prune', now: 1000 + r.int(6000), maxBytes: r.pick([500, 2000, 1e9]), maxEvents: r.pick([3, 10, 1e9]) });
      }
    }
    scenarios.push({ name: `random ${s}`, steps });
  }
  const out: Case[] = [];
  for (const scenario of scenarios) {
    const spool = new MemorySpool();
    const steps: Case[] = [];
    for (const step of scenario.steps) {
      let result: Json = null;
      if (step.op === 'put') await spool.put(jsonClone(step.records) as unknown as SpoolRecord[]);
      else if (step.op === 'peek') result = (await spool.peekBatch({ maxEvents: step.maxEvents as number, maxBytes: step.maxBytes as number })) as unknown as Json;
      else if (step.op === 'remove') await spool.ack(step.ids as string[]);
      else result = (await spool.prune({ now: step.now as number, maxBytes: step.maxBytes as number, maxEvents: step.maxEvents as number })) as unknown as Json;
      const all = await spool.peekBatch({ maxEvents: 1e9, maxBytes: Infinity });
      steps.push({ ...step, result: jsonClone(result), size: (await spool.size()) as unknown as Json, queue: all.map((x) => x.id) });
    }
    out.push({ name: scenario.name, steps });
  }
  return out;
}

function batchCases(): Case[] {
  const sdk = { name: 'argus-rn', version: '0.5.0' };
  const sets: [string, Json[]][] = [
    ['single event: nothing hoisted', [{ event_id: uuid(1), kind: 'domain', release: 'r', device: { os: 'iOS' } }]],
    ['identical fields hoisted in DEFAULTABLE order', [
      { event_id: uuid(1), kind: 'domain', app: { version: '1' }, device: { os: 'iOS', model: 'x' }, release: 'r', dist: '1', environment: 'production', platform: 'ios', session_id: 's', name: 'same' },
      { event_id: uuid(2), kind: 'error', release: 'r', dist: '2', device: { os: 'iOS', model: 'x' }, app: { version: '1' }, environment: 'production', platform: 'ios', session_id: 's', name: 'same' },
    ]],
    ['object key order matters; missing field blocks hoisting', [
      { event_id: uuid(1), device: { os: 'iOS', model: 'x' }, release: 'r', subject_id: 'u' },
      { event_id: uuid(2), device: { model: 'x', os: 'iOS' }, release: 'r' },
    ]],
    ['null equals the text null; numbers and strings differ', [
      { event_id: uuid(1), app: null, release: 1, dist: '1', runtime_id: true, platform: 0, environment: -0 },
      { event_id: uuid(2), app: 'null', release: '1', dist: 1, runtime_id: 'true', platform: -0, environment: 0 },
    ]],
    ['three events, one differs', [
      { event_id: uuid(1), release: 'r', runtime_id: 'rt', process_run_id: 'p', artifact_set_id: 'a' },
      { event_id: uuid(2), release: 'r', runtime_id: 'rt', process_run_id: 'p', artifact_set_id: 'a' },
      { event_id: uuid(3), release: 'r2', runtime_id: 'rt', process_run_id: 'p', artifact_set_id: 'a' },
    ]],
    ['empty', []],
  ];
  const r = picker(prng(0xba7c));
  for (let i = 0; i < 30; i++) {
    const shared: { [k: string]: Json } = {};
    for (const f of DEFAULTABLE_FIELDS) if (r.chance(0.5)) shared[f] = r.pick<Json>(['v', { a: 1, b: [1, 2] }, 3, null]);
    const events: Json[] = [];
    for (let k = 0, n = 2 + r.int(4); k < n; k++) {
      const e: { [k: string]: Json } = { event_id: uuid(k), kind: 'domain', ...shared };
      for (const f of DEFAULTABLE_FIELDS) {
        if (!r.chance(0.08)) continue;
        if (r.chance(0.5)) delete e[f];
        else e[f] = 'other';
      }
      events.push(e);
    }
    sets.push([`random ${i}`, events]);
  }
  return sets.map(([name, events]) => {
    const input = jsonClone(events);
    return { name, events: input, batchId: 'batch-1', sdk, sentAt: '2026-11-12T10:00:01.000Z', out: JSON.stringify(buildBatch(jsonClone(input) as unknown as ArgusEvent[], 'batch-1', sdk, '2026-11-12T10:00:01.000Z')) };
  });
}

/* ------------------------------------------------------------------- delivery */

type ScriptItem =
  | { t: 'accept' }
  | { t: 'results'; results: (string | { raw: Json })[] }
  | { t: 'body'; body: string }
  | { t: 'status'; status: number; retryAfter?: string }
  | { t: 'network'; timeout?: boolean };

type Step = { t: 'enqueue'; events: Json[] } | { t: 'advance'; ms: number } | { t: 'flush'; ignoreBackoff?: boolean } | { t: 'online' };

interface Scenario {
  name: string;
  config?: Partial<DeliveryConfig>;
  random: number;
  script: ScriptItem[];
  steps: Step[];
}

function ev(n: number, kind = 'domain', extra: { [k: string]: Json } = {}, ageMs = 0): Json {
  return { event_id: uuid(n), kind, name: `e${n}`, occurred_at: new Date(START - ageMs).toISOString(), sequence: n, runtime_id: 'rt-1', release: 'app@1.0.0', ...extra };
}
const evs = (from: number, count: number, kind = 'domain', extra: { [k: string]: Json } = {}): Json[] => Array.from({ length: count }, (_, i) => ev(from + i, kind, extra));

const SCENARIOS: Scenario[] = [
  { name: 'flushes after the interval and deletes only after the ACK', random: 0.5, script: [], steps: [{ t: 'enqueue', events: evs(1, 2) }, { t: 'advance', ms: 4999 }, { t: 'advance', ms: 1 }, { t: 'advance', ms: 60000 }] },
  { name: 'flushAt makes the flush immediate', random: 0.5, script: [], steps: [{ t: 'enqueue', events: evs(1, 49) }, { t: 'advance', ms: 0 }, { t: 'enqueue', events: evs(50, 1) }, { t: 'advance', ms: 0 }] },
  { name: 'batch byte target makes the flush immediate and cuts batches', random: 0.5, config: { batchBytes: 700 }, script: [], steps: [{ t: 'enqueue', events: evs(1, 9, 'domain', { attributes: { pad: 'p'.repeat(100) } }) }, { t: 'advance', ms: 0 }] },
  { name: 'several batches in one cycle', random: 0.5, config: { maxBatchEvents: 20 }, script: [], steps: [{ t: 'enqueue', events: evs(1, 70) }, { t: 'advance', ms: 0 }, { t: 'advance', ms: 5000 }] },
  {
    name: 'network error: same event ids and batch id, exponential full jitter',
    random: 0.5,
    script: [{ t: 'network' }, { t: 'network', timeout: true }, { t: 'network' }, { t: 'network' }],
    steps: [{ t: 'enqueue', events: evs(1, 3) }, { t: 'advance', ms: 5000 }, { t: 'advance', ms: 499 }, { t: 'advance', ms: 1 }, { t: 'advance', ms: 1000 }, { t: 'advance', ms: 2000 }, { t: 'advance', ms: 4000 }, { t: 'advance', ms: 100000 }],
  },
  {
    name: 'a new event changes the batch: new batch id',
    random: 0.5,
    script: [{ t: 'network' }],
    steps: [{ t: 'enqueue', events: evs(1, 2) }, { t: 'advance', ms: 5000 }, { t: 'enqueue', events: evs(3, 1) }, { t: 'advance', ms: 5000 }],
  },
  { name: 'jitter draw of zero is floored', random: 0, script: [{ t: 'network' }, { t: 'network' }], steps: [{ t: 'enqueue', events: evs(1, 1) }, { t: 'advance', ms: 5000 }, { t: 'advance', ms: 49 }, { t: 'advance', ms: 1 }, { t: 'advance', ms: 50 }] },
  {
    name: 'backoff is capped',
    random: 0.999,
    config: { retryBaseMs: 100, retryCapMs: 450 },
    script: Array.from({ length: 6 }, () => ({ t: 'network' }) as ScriptItem),
    steps: [{ t: 'enqueue', events: evs(1, 1) }, { t: 'advance', ms: 5000 }, { t: 'advance', ms: 100 }, { t: 'advance', ms: 200 }, { t: 'advance', ms: 400 }, { t: 'advance', ms: 450 }, { t: 'advance', ms: 450 }, { t: 'advance', ms: 450 }],
  },
  {
    name: 'Retry-After wins over jitter: seconds, HTTP date, zero',
    random: 0.5,
    script: [{ t: 'status', status: 503, retryAfter: '2' }, { t: 'status', status: 429, retryAfter: 'Thu, 12 Nov 2026 10:00:17 GMT' }, { t: 'status', status: 503, retryAfter: '0' }, { t: 'status', status: 429 }, { t: 'status', status: 500 }, { t: 'status', status: 302, retryAfter: 'soon' }],
    steps: [{ t: 'enqueue', events: evs(1, 1) }, { t: 'advance', ms: 5000 }, { t: 'advance', ms: 1999 }, { t: 'advance', ms: 1 }, { t: 'advance', ms: 10000 }, { t: 'advance', ms: 0 }, { t: 'advance', ms: 4000 }, { t: 'advance', ms: 8000 }, { t: 'advance', ms: 16000 }],
  },
  {
    name: 'Retry-After is bounded by the circuit cap',
    random: 0.5,
    config: { circuitCapMs: 3000 },
    script: [{ t: 'status', status: 503, retryAfter: '86400' }],
    steps: [{ t: 'enqueue', events: evs(1, 1) }, { t: 'advance', ms: 5000 }, { t: 'advance', ms: 2999 }, { t: 'advance', ms: 1 }],
  },
  {
    name: 'credential failure opens the circuit, doubling; success closes it',
    random: 0.5,
    config: { circuitBaseMs: 1000, circuitCapMs: 3000 },
    script: [{ t: 'status', status: 401 }, { t: 'status', status: 403 }, { t: 'status', status: 401 }, { t: 'status', status: 401 }, { t: 'accept' }, { t: 'status', status: 401 }],
    steps: [
      { t: 'enqueue', events: evs(1, 2) },
      { t: 'advance', ms: 5000 },
      { t: 'flush', ignoreBackoff: true },
      { t: 'online' },
      { t: 'advance', ms: 1000 },
      { t: 'advance', ms: 2000 },
      { t: 'advance', ms: 3000 },
      { t: 'advance', ms: 3000 },
      { t: 'enqueue', events: evs(3, 1) },
      { t: 'advance', ms: 5000 },
      { t: 'advance', ms: 1000 },
    ],
  },
  {
    name: '413 halves the batch; a single event that still gets 413 is dropped',
    random: 0.5,
    script: [{ t: 'status', status: 413 }, { t: 'status', status: 413 }, { t: 'status', status: 413 }, { t: 'status', status: 413 }, { t: 'accept' }, { t: 'accept' }, { t: 'accept' }],
    steps: [{ t: 'enqueue', events: evs(1, 9) }, { t: 'advance', ms: 5000 }, { t: 'enqueue', events: evs(20, 30) }, { t: 'advance', ms: 5000 }, { t: 'advance', ms: 5000 }],
  },
  { name: '400 is terminal for the batch', random: 0.5, config: { maxBatchEvents: 3 }, script: [{ t: 'status', status: 400 }], steps: [{ t: 'enqueue', events: evs(1, 5) }, { t: 'advance', ms: 5000 }, { t: 'advance', ms: 5000 }] },
  {
    name: 'per-event results',
    random: 0.5,
    script: [
      {
        t: 'results',
        results: ['accepted', 'duplicate', 'rejected:invalid_schema', 'retryable:quota', 'omit', 'rejected', 'weird', { raw: { event_id: null, index: 7, status: 'accepted' } }, { raw: { index: 8.5, status: 'accepted' } }, { raw: { event_id: 'unknown-id', status: 'accepted' } }, { raw: { event_id: uuid(1), status: 'rejected', reason: 'second mention is ignored' } }, { raw: { event_id: uuid(11), status: 'rejected', reason: 42 } }, { raw: { event_id: uuid(12), status: 'rejected', reason: null } }, { raw: { index: -1, status: 'accepted' } }, { raw: { index: 99, status: 'accepted' } }, { raw: { event_id: '', index: 13, status: 'accepted' } }],
      },
      { t: 'results', results: ['retryable:backpressure', 'accepted'] },
    ],
    steps: [{ t: 'enqueue', events: evs(1, 14) }, { t: 'advance', ms: 5000 }, { t: 'advance', ms: 500 }, { t: 'advance', ms: 1000 }, { t: 'advance', ms: 5000 }],
  },
  {
    name: '200 with a body that is not a result list: unknown delivery state',
    random: 0.5,
    script: [{ t: 'body', body: 'not json' }, { t: 'body', body: '[]' }, { t: 'body', body: '{"results":{}}' }, { t: 'body', body: '{"results":[null]}' }, { t: 'body', body: '{"results":[{"event_id":"x"}]}' }, { t: 'body', body: '{"results":[[]]}' }, { t: 'body', body: 'null' }, { t: 'body', body: '{"results":[]}' }],
    config: { retryBaseMs: 10, retryCapMs: 100 },
    steps: [{ t: 'enqueue', events: evs(1, 2) }, { t: 'advance', ms: 5000 }, { t: 'advance', ms: 100 }, { t: 'advance', ms: 100 }, { t: 'advance', ms: 100 }, { t: 'advance', ms: 100 }, { t: 'advance', ms: 100 }, { t: 'advance', ms: 100 }, { t: 'advance', ms: 100 }, { t: 'advance', ms: 5000 }],
  },
  {
    name: 'TTL: normal events expire first, errors later; the age of the event counts',
    random: 0.5,
    config: { ttlNormalMs: 60000, ttlErrorMs: 120000 },
    script: Array.from({ length: 40 }, () => ({ t: 'network' }) as ScriptItem),
    steps: [
      { t: 'enqueue', events: [ev(1), ev(2, 'error', { exception: { values: [{ type: 'E', message: 'm' }] } }), ev(3, 'domain', {}, 30000), ev(4, 'crash', { report: { format: 'kscrash_json', payload: {} } }, 110000), ev(5, 'domain', {}, -3600000), ev(6, 'domain', { occurred_at: 'not a date' })] },
      { t: 'advance', ms: 5000 },
      { t: 'advance', ms: 20000 },
      { t: 'advance', ms: 10000 },
      { t: 'advance', ms: 30000 },
      { t: 'advance', ms: 60000 },
      { t: 'advance', ms: 600000 },
    ],
  },
  {
    name: 'queue over its event cap: debug and network first, errors and crashes last',
    random: 0.5,
    config: { maxSpoolEvents: 6, flushAt: 1000 },
    script: Array.from({ length: 10 }, () => ({ t: 'network' }) as ScriptItem),
    steps: [
      {
        t: 'enqueue',
        events: [ev(1, 'error', { exception: { values: [{ type: 'E', message: 'm' }] } }), ev(2, 'network'), ev(3), ev(4, 'crash', { report: { format: 'kscrash_json', payload: {} } }), ev(5, 'domain', { level: 'debug' }), ev(6), ev(7, 'lifecycle'), ev(8, 'health'), ev(9, 'navigation'), ev(10), ev(11, 'error', { exception: { values: [{ type: 'E', message: 'm' }] } }), ev(12, 'session'), ev(13, 'span')],
      },
      { t: 'enqueue', events: [...evs(20, 4, 'error', { exception: { values: [{ type: 'E', message: 'm' }] } }), ...evs(30, 3, 'crash', { report: { format: 'kscrash_json', payload: {} } })] },
      { t: 'advance', ms: 5000 },
    ],
  },
  {
    name: 'queue over its byte cap',
    random: 0.5,
    config: { maxSpoolBytes: 2000, flushAt: 1000, batchBytes: 100000 },
    script: Array.from({ length: 10 }, () => ({ t: 'network' }) as ScriptItem),
    steps: [{ t: 'enqueue', events: [...evs(1, 4, 'domain', { attributes: { pad: 'p'.repeat(300) } }), ...evs(5, 2, 'error', { exception: { values: [{ type: 'E', message: 'm'.repeat(300) }] } }), ...evs(7, 3, 'network', { attributes: { pad: 'p'.repeat(300) } }), ev(10, 'crash', { report: { format: 'kscrash_json', payload: { pad: 'p'.repeat(1900) } } })] }, { t: 'advance', ms: 5000 }],
  },
  { name: 'an event that cannot be made to fit is dropped at enqueue', random: 0.5, script: [], steps: [{ t: 'enqueue', events: [ev(1, 'domain', { release: repeat('r', 40000) }), ev(2)] }, { t: 'advance', ms: 5000 }] },
  {
    name: 'an oversized event is trimmed at enqueue and its trimmed size is what counts',
    random: 0.5,
    script: [],
    steps: [{ t: 'enqueue', events: [ev(1, 'error', { exception: { values: [{ type: 'E', message: 'm', stack: { format: 'js', frames: [], raw: repeat('r', 40000) } }] } })] }, { t: 'advance', ms: 5000 }],
  },
  {
    name: 'connectivity regained: transient backoff is forgotten',
    random: 0.999,
    config: { retryBaseMs: 60000 },
    script: [{ t: 'network' }, { t: 'network' }],
    steps: [{ t: 'enqueue', events: evs(1, 1) }, { t: 'advance', ms: 5000 }, { t: 'flush' }, { t: 'flush', ignoreBackoff: true }, { t: 'online' }, { t: 'advance', ms: 600000 }],
  },
  { name: 'explicit flush before the timer', random: 0.5, script: [], steps: [{ t: 'enqueue', events: evs(1, 2) }, { t: 'flush' }, { t: 'advance', ms: 5000 }, { t: 'flush' }] },
  {
    name: 'the same event id again replaces the queued event in place',
    random: 0.5,
    script: [],
    steps: [{ t: 'enqueue', events: [ev(1), ev(2), ev(1, 'error', { name: 'second', exception: { values: [{ type: 'E', message: 'm' }] } })] }, { t: 'advance', ms: 5000 }],
  },
  {
    name: 'retryable results keep the events and back off',
    random: 0.5,
    script: [{ t: 'results', results: ['retryable:quota', 'retryable:quota'] }, { t: 'results', results: ['accepted', 'retryable:backpressure'] }],
    steps: [{ t: 'enqueue', events: evs(1, 2) }, { t: 'advance', ms: 5000 }, { t: 'advance', ms: 500 }, { t: 'advance', ms: 1000 }, { t: 'advance', ms: 2000 }],
  },
];

function responseBody(item: Extract<ScriptItem, { t: 'accept' | 'results' }>, req: TransportRequest): string {
  const ids = req.batch.events.map((e) => e.event_id);
  const results: Json[] = [];
  const specs = item.t === 'accept' ? ids.map(() => 'accepted') : item.results;
  specs.forEach((spec, i) => {
    if (typeof spec !== 'string') results.push(spec.raw);
    else if (spec !== 'omit' && i < ids.length) {
      const [status, reason] = spec.split(':');
      results.push(reason === undefined ? { event_id: ids[i]!, status: status! } : { event_id: ids[i]!, status: status!, reason });
    }
  });
  return JSON.stringify({ schema_version: 1, batch_id: req.batch.batch_id, results });
}

async function runScenario(s: Scenario): Promise<Case> {
  vi.setSystemTime(new Date(START));
  const spool = new MemorySpool();
  const health = new HealthState();
  const script = [...s.script];
  const requests: { mono: number; batch_id: string; body: string }[] = [];
  let batches = 0;
  const now = (): number => Date.now();
  const engine = new DeliveryEngine({
    spool,
    health,
    clock: { now, monotonic: () => Date.now() - START },
    timers: { setTimeout: (fn, ms) => setTimeout(fn, ms), clearTimeout: (h) => clearTimeout(h as never) },
    ids: { uuid: () => `batch-${++batches}`, traceId: () => '', spanId: () => '' },
    random: () => s.random,
    sdk: { name: 'argus-rn', version: '0.5.0' },
    config: { ...DEFAULT_DELIVERY_CONFIG, ...s.config },
    transport: {
      async send(req: TransportRequest): Promise<TransportOutcome> {
        requests.push({ mono: now() - START, batch_id: req.batch.batch_id, body: req.body });
        const item = script.shift() ?? ({ t: 'accept' } as ScriptItem);
        if (item.t === 'network') return item.timeout ? { type: 'network_error', timeout: true } : { type: 'network_error' };
        if (item.t === 'status') {
          const retryAfterMs = parseRetryAfter(item.retryAfter, now());
          return retryAfterMs === undefined ? { type: 'response', status: item.status } : { type: 'response', status: item.status, retryAfterMs };
        }
        // As the fetch transport does: a 200 body that is not a result list carries no response.
        const text = item.t === 'body' ? item.body : responseBody(item, req);
        let parsed;
        try {
          parsed = parseBatchResponse(JSON.parse(text));
        } catch {
          parsed = undefined;
        }
        return parsed ? { type: 'response', status: 200, response: parsed } : { type: 'response', status: 200 };
      },
    },
  });
  const steps: Case[] = [];
  let seen = 0;
  for (const step of s.steps) {
    if (step.t === 'enqueue') {
      for (const e of step.events) engine.enqueue(jsonClone(expand(e)) as unknown as ArgusEvent);
      await engine.settled();
    } else if (step.t === 'advance') await vi.advanceTimersByTimeAsync(step.ms);
    else if (step.t === 'flush') await engine.flush(step.ignoreBackoff ? { ignoreBackoff: true } : {});
    else {
      engine.notifyOnline();
      await engine.flush();
    }
    const queued = await spool.peekBatch({ maxEvents: 1e9, maxBytes: Infinity });
    const due = (engine as unknown as { timerDue: number }).timerDue;
    steps.push({
      ...(step as unknown as Case),
      expect: {
        requests: requests.slice(seen).map((q) => ({ mono: q.mono, batch_id: q.batch_id, body: storedOutput(q.body) })),
        queue: queued.map((q) => q.id),
        bytes: (await spool.size()).bytes,
        timer: Number.isFinite(due) ? due : null,
        dropped: { ...health.dropped },
        delivered: health.delivered,
        last_failure: health.lastFailure ?? null,
        consecutive_failures: health.consecutiveFailures,
        sdk_errors: health.sdkErrors,
        circuit_open: engine.circuitOpen,
      },
    });
    seen = requests.length;
  }
  engine.close();
  const c: Case = { name: s.name, random: s.random, script: s.script as unknown as Json, steps };
  if (s.config) c.config = s.config as unknown as Json;
  return c;
}

/* ---------------------------------------------------------------------- suite */

// Bulk replay of thousands of cases: pure CPU, a few hundred ms alone but several seconds on a
// loaded CI machine. The default 5 s is for single-behaviour tests.
describe('conformance corpus (fixtures/conformance)', { timeout: 120_000 }, () => {
  it('limits', () => {
    expect(checkCorpus('limits', [{ LIMITS, DEFAULT_DELIVERY_CONFIG, DEFAULTABLE_FIELDS: [...DEFAULTABLE_FIELDS] }])).toBeUndefined();
  });
  it('json', () => expect(checkCorpus('json', jsonCases())).toBeUndefined());
  it('text', () => expect(checkCorpus('text', textCases())).toBeUndefined());
  it('time', () => expect(checkCorpus('time', timeCases())).toBeUndefined());
  it('scrub', () => expect(checkCorpus('scrub', scrubCases())).toBeUndefined());
  it('fit', () => expect(checkCorpus('fit', fitCases())).toBeUndefined());
  it('queue', async () => expect(checkCorpus('queue', await queueCases())).toBeUndefined());
  it('batch', () => expect(checkCorpus('batch', batchCases())).toBeUndefined());

  describe('delivery', () => {
    beforeEach(() => {
      vi.useFakeTimers();
    });
    afterEach(() => vi.useRealTimers());
    it('delivery', async () => {
      const cases: Case[] = [];
      for (const s of SCENARIOS) cases.push(await runScenario(jsonClone(s)));
      expect(checkCorpus('delivery', cases)).toBeUndefined();
    });
  });
});

describe('truncateChars', () => {
  it('never leaves half of a surrogate pair', () => {
    expect(truncateChars(`ab${EMOJI}c`, 3)).toBe('ab');
    expect(truncateChars(`ab${EMOJI}c`, 4)).toBe(`ab${EMOJI}`);
    expect(truncateChars(`ab${EMOJI}c`, 2)).toBe('ab');
    expect(truncateChars('abc', 5)).toBe('abc');
    // What a naive cut produced is not valid UTF-8 and made the server refuse the whole batch.
    expect(JSON.stringify(truncateChars(`${'n'.repeat(199)}${EMOJI}`, 200))).not.toContain('\\ud83d');
  });
});
