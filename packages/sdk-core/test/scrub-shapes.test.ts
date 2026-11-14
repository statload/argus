import { describe, expect, it } from 'vitest';
import { scrubAttributes, scrubCodeText, scrubFlags, scrubReportPayload, scrubText } from '../src/index';
import { isVersionKey } from '../src/scrub';
import { CREDENTIAL_RULES, ibanChecksumOk, maskCredentials, maskIbans, maskIps, maskNamedSecrets } from '../src/shapes';

// Rules 3 (credentials), 4 (secrets after their name), 7 (IBAN) and 8 (IP addresses) of wire-v1 §10. The same cases are in
// crates/scrub-shapes/src/shapes.rs, and fixtures/conformance/scrub.json replays them on both sides.
// Credential-shaped values are assembled at run time: no file of the repository holds one.
const a = (n: number): string => 'aB3dE6gH9k'.repeat(Math.ceil(n / 10)).slice(0, n);
const hex = (n: number): string => '0123456789abcdef'.repeat(Math.ceil(n / 16)).slice(0, n);

describe('credential shapes (rule 3)', () => {
  const masked: [string, string][] = [
    [`key sk-ant-api03-${a(40)} end`, 'key [credential] end'],
    [`sk-proj-${a(60)}`, '[credential]'],
    [`OPENAI=sk-${a(48)}`, 'OPENAI=[credential]'],
    [`token ghp_${a(36)}`, 'token [credential]'],
    [`gho_${a(40)} and ghs_${a(36)}`, '[credential] and [credential]'],
    [`github_pat_${a(22)}_${a(59)}`, '[credential]'],
    [`npm_${a(36)}`, '[credential]'],
    [`slack xoxb-123456789012-${a(24)}`, 'slack [credential]'],
    [`xoxp-1-2-${a(12)}`, '[credential]'],
    [`post https://hooks.slack.com/services/T0ABC/B0DEF/${a(24)} now`, 'post https://[credential] now'],
    [`AKIA${'Q'.repeat(16)}`, '[credential]'],
    [`ASIA${'Q2'.repeat(8)}, ${a(40)}`, '[credential]'],
    [`aws_secret_access_key = ${a(40)}`, 'aws_secret_access_key = [credential]'],
    [`"SecretAccessKey":"${a(40)}"`, '"SecretAccessKey":"[credential]"'],
    [`stripe sk_live_${a(24)}`, 'stripe [credential]'],
    [`rk_live_${a(24)} sk_test_${a(24)}`, '[credential] [credential]'],
    [`whsec_${hex(64)}`, '[credential]'],
    [`maps AIza${a(35)}`, 'maps [credential]'],
    [`argus_ak_${hex(64)}`, '[credential]'],
    [`argus_pk_${hex(64)} argus_mt_${hex(64)}`, '[credential] [credential]'],
    [`key: -----BEGIN RSA PRIVATE KEY-----\nMIIE${a(64)}\n${a(64)}\n-----END RSA PRIVATE KEY----- end`, 'key: [private key] end'],
    [`-----BEGIN PRIVATE KEY-----\n${a(40)}`, '[private key]'], // cut before its end
  ];
  it('masks every shape', () => {
    for (const [input, out] of masked) {
      expect(scrubText(input), input).toBe(out);
      expect(scrubCodeText(input), input).toBe(out);
    }
  });

  it('leaves look-alikes alone', () => {
    for (const s of [
      'sk-fading-circle-loader-spinner-big', // a CSS class: dashes, no prefix
      `task-${a(40)}`, // `sk-` inside a word
      `ghp_${a(20)}`,
      `AKIA${'Q'.repeat(15)}`,
      `AKIA${'Q'.repeat(17)}`,
      `sk_live_${a(8)}`,
      'npm_package_version',
      'xoxb-short',
      `AIza${a(20)}`,
      `argus_cl_${hex(32)}`, // an OAuth client id is public
      `commit ${hex(40)}`, // a 40-character secret only next to its key id or name
      '-----BEGIN PUBLIC KEY-----',
      '-----BEGIN CERTIFICATE-----',
    ]) {
      expect(scrubText(s), s).toBe(s);
    }
  });

  it('the tarball scan reads the same rules', () => {
    expect(CREDENTIAL_RULES.length).toBeGreaterThan(10);
    for (const [source] of CREDENTIAL_RULES) expect(() => new RegExp(source)).not.toThrow();
    expect(maskCredentials('short')).toBe('short');
  });
});

describe('a secret after its name (rule 4)', () => {
  it('masks the value, keeps the name', () => {
    for (const [input, out] of [
      // The real-phone privacy scenario (scripts/fullstack-matrix, `fs.privacy`), as the app throws it.
      [
        'payment failed for ayse.yilmaz.fs@example.com (tel +90 532 418 27 63, TCKN 12345678950, card 4111 1111 1111 1111, token tok_fs_9fQ2xLmW7pRt3vKz, password Hunter2-fs-Pa55w0rd-zq)',
        'payment failed for [email] (tel [phone], TCKN [tckn], card [card], token [redacted], password [redacted])',
      ],
      ['login failed for password hunter2', 'login failed for password [redacted]'],
      ['token abc123def rejected', 'token [redacted] rejected'],
      ['password=letmein&user=ali', 'password=[redacted]&user=ali'],
      ['db_password = s3cr3t', 'db_password = [redacted]'],
      ['{"password":"correct horse battery staple","user":"ali"}', '{"password":"[redacted]","user":"ali"}'],
      ["{'access_token': 'abc'}", "{'access_token': '[redacted]'}"],
      ['x-api-key: 9f8e7d6c5b4a', 'x-api-key: [redacted]'],
      ['api key 9f8e7d6c5b4a', 'api key [redacted]'],
      ['Authorization: Basic dXNlcjpwYXNz', 'Authorization: Basic [redacted]'],
      ['Cookie: sid=a1b2c3d4; theme=dark', 'Cookie: [redacted]; theme=dark'],
      ['session_id=7f3a9c', 'session_id=[redacted]'],
      ['client_secret: Zm9vYmFyYmF6cXV4cXV1eA', 'client_secret: [redacted]'],
      ['şifre: 1234abcd', 'şifre: [redacted]'],
      ['Şifre 98765432 hatalı', 'Şifre [redacted] hatalı'],
      ['sifre=gizli', 'sifre=[redacted]'],
      ['parola: Ankara06', 'parola: [redacted]'],
      ['PASSWORD: Hunter22', 'PASSWORD: [redacted]'],
      ["SELECT 1 FROM u WHERE password = 'abc'", "SELECT 1 FROM u WHERE password = '[redacted]'"],
    ]) {
      expect(scrubText(input!), input).toBe(out);
      expect(scrubText(out!), `${out} is stable`).toBe(out);
    }
    expect(scrubCodeText('Error: password=hunter2\n    at f (a.js:1:2)')).toBe('Error: password=[redacted]\n    at f (a.js:1:2)');
  });

  it('a sentence about a secret stays readable', () => {
    for (const s of [
      'token expired',
      'invalid token',
      'password is required',
      'password: required',
      'token: null',
      'token: undefined',
      'invalid token: jwt malformed',
      'TokenExpiredError: jwt expired',
      'max_tokens: 1024',
      'token_count: 12',
      'tokens 1234',
      'cookies 12',
      'secretary: Ayşe5',
      'session expired after 30 min',
      'Authorization: Bearer [redacted]',
      'token [credential]',
      'reset your password in 24 hours', // `in`: not a value
      'Şifreniz yanlış',
      'parola gerekli',
      '{"token":null}',
      'password ""',
      // SQL statement shapes (the SDK's, literal-free) and identifiers after `=` with spaces.
      'SELECT a.b, c FROM "users" u WHERE u.id = ? AND u.token = ?',
      'UPDATE s SET token = excluded.token WHERE password = ANY(?)',
      'token = $2',
    ]) {
      expect(maskNamedSecrets(s), s).toBe(s);
    }
  });
});

describe('IBAN (rule 7)', () => {
  const valid = [
    'TR330006100519786457841326',
    'DE89370400440532013000',
    'GB82WEST12345698765432',
    'FR1420041010050500013M02606',
    'NO9386011117947',
    'BE68539007547034',
    'CH9300762011623852957',
  ];
  it('masks compact and print forms of every registry country', () => {
    for (const iban of valid) {
      expect(ibanChecksumOk(iban), iban).toBe(true);
      const print = iban.replace(/(.{4})/g, '$1 ').trim();
      expect(scrubText(`IBAN: ${iban}.`), iban).toBe('IBAN: [iban].');
      expect(scrubText(`IBAN ${print} OK`), print).toBe('IBAN [iban] OK');
      expect(scrubCodeText(print)).toBe('[iban]');
    }
    expect(scrubText('TR33 0006 1005 1978 6457 8413 26 ve DE89 3704 0044 0532 0130 00')).toBe('[iban] ve [iban]');
    expect(scrubText('TR330006100519786457841326,TR330006100519786457841326')).toBe('[iban],[iban]');
  });

  it('leaves look-alikes alone', () => {
    for (const s of [
      'TR330006100519786457841327', // checksum
      'tr330006100519786457841326', // lowercase
      'TR33000610051978645784132', // one character short
      'TR3300061005197864578413261', // one too many
      'TR330006100519786457841326X',
      'XTR330006100519786457841326',
      'TR33  0006 1005 1978 6457 8413 26', // two spaces: not one IBAN
      'be68539007547034', // a 16-character hex id with a country in front
      'XX89370400440532013000', // no such country
      'ORDER12345678901234567890',
      `SHA ${'0123456789ABCDEF'.repeat(2)}12345678`,
    ]) {
      expect(maskIbans(s), s).toBe(s);
    }
    expect(scrubText('TR33 0006 1005 1978 6457 8413 27')).not.toContain('[iban]');
  });
});

describe('IP addresses (rule 8)', () => {
  it('IPv4 loses its last octet, IPv6 is cut to /48', () => {
    for (const [input, out] of [
      ['203.0.113.42', '203.0.113.0'],
      ['connect ECONNREFUSED 10.1.2.3:5432', 'connect ECONNREFUSED 10.1.2.0:5432'],
      ['GET http://192.168.1.23:8081/index.bundle?platform=ios', 'GET http://192.168.1.0:8081/index.bundle'],
      ['from 198.51.100.7.', 'from 198.51.100.0.'],
      ['x-forwarded-for: 198.51.100.7, 203.0.113.9', 'x-forwarded-for: 198.51.100.0, 203.0.113.0'],
      ['2001:db8:85a3:8d3:1319:8a2e:370:7348', '2001:db8:85a3::'],
      ['addr 2001:db8::1 down', 'addr 2001:db8:: down'],
      ['[2001:db8:1:2::5]:443', '[2001:db8:1::]:443'],
      ['fe80::1ff:fe23:4567:890a%eth0', 'fe80::%eth0'],
      ['ip:2001:db8::1', 'ip:2001:db8::'],
      ['fe80::1ff:fe23:4567:890a: refused', 'fe80::: refused'],
      ['FE80::1FF:FE23:4567:890A', 'fe80::'],
      ['2001:0db8:0000:0000:0000:ff00:0042:8329', '2001:db8::'],
      ['::ffff:203.0.113.9', '::ffff:203.0.113.0'],
      ['64:ff9b::198.51.100.7', '64:ff9b::198.51.100.0'],
    ]) {
      expect(scrubText(input!), input).toBe(out);
      expect(scrubCodeText(input!.replace(/\?.*/, '')), input).toBe(out);
      expect(scrubText(out!), `${out} is stable`).toBe(out);
    }
  });

  it('leaves versions, times, code locations and loopback alone', () => {
    for (const s of [
      'v1.2.3.4',
      'app 1.2.3.4.5',
      '1.2.3',
      '10.0.19045',
      '2026.11.14',
      '1.2.3.4a',
      'x1.2.3.4',
      '01.02.03.04',
      '256.1.1.1',
      '999.999.999.999',
      '41.0082, 28.9784',
      '127.0.0.1:5432',
      '0.0.0.0',
      '::1',
      '::',
      'fe80::',
      '10:20:30',
      '2026-11-14T10:20:30.123Z',
      '00:1a:2b:3c:4d:5e',
      'std::fmt::Display',
      'Vec::new u32::MAX i64::from',
      'ab::cd dead::beef',
      'at f (a.js:10:20)',
      'index.android.bundle:1:23456',
      '1:2:3:4:5:6:7:8:9',
      `${hex(40)}::1`,
    ]) {
      expect(maskIps(s), s).toBe(s);
      expect(scrubText(s), s).toBe(s);
    }
  });

  it('a value under a version key is a version (rule 8 only)', () => {
    for (const k of ['version', 'app_version', 'appVersion', 'osVersion', 'os.version', 'min.version', 'VERSION']) expect(isVersionKey(k), k).toBe(true);
    for (const k of ['versions', 'conversion', 'ip', 'host', 'build']) expect(isVersionKey(k), k).toBe(false);
    expect(
      scrubAttributes({
        app_version: '1.2.3.4',
        os: { osVersion: '5.15.153.1-microsoft-standard-WSL2' },
        version: { ios: '1.2.3.4', note: 'mail a@b.co' },
        host: '1.2.3.4',
        list: ['1.2.3.4'],
      }),
    ).toEqual({
      app_version: '1.2.3.4',
      os: { osVersion: '5.15.153.1-microsoft-standard-WSL2' },
      version: { ios: '1.2.3.4', note: 'mail [email]' },
      host: '1.2.3.0',
      list: ['1.2.3.0'],
    });
    expect(scrubReportPayload({ system: { os_version: '10.0.0.1' }, ip: '10.0.0.1' })).toEqual({ system: { os_version: '10.0.0.1' }, ip: '10.0.0.0' });
    expect(scrubFlags({ min_version: '2.1.0.4', ab_host: '2.1.0.4' })).toEqual({ min_version: '2.1.0.4', ab_host: '2.1.0.0' });
  });
});

describe('idempotent, as the server re-scrubs what an SDK sent', () => {
  it('scrubbing twice changes nothing', () => {
    const s = `mail a@b.co ghp_${a(36)} TR33 0006 1005 1978 6457 8413 26 203.0.113.42 2001:db8::7 4111 1111 1111 1111 https://h/u/7?x=1`;
    const once = scrubText(s);
    expect(once).toBe('mail [email] [credential] [iban] 203.0.113.0 2001:db8:: [card] https://h/u/:id');
    expect(scrubText(once)).toBe(once);
  });
});
