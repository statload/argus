/**
 * The route of a path as it is reported: ids → `:id` (`normalizePath`), opaque tokens → `:token`.
 * One rule for outgoing requests (`http.client` events), incoming requests (the request span's
 * `route`, Next's `path`) and a path a tRPC client asked for that is not a procedure.
 */
import { normalizePath } from '@getargus/core';

const RE_TOKEN_ALPHABET = /^[A-Za-z0-9_\-.:~=+%]+$/;

function charClass(c: number): number {
  if (c >= 97 && c <= 122) return 0; // a-z
  if (c >= 65 && c <= 90) return 1; // A-Z
  if (c >= 48 && c <= 57) return 2; // 0-9
  return 3;
}

/**
 * An opaque token as a path segment: a push endpoint's registration token
 * (`/fcm/send/<token>`), a signed download key, an API key in the path. The rule: at least 16
 * characters of the base64url / token alphabet, and one of
 *  - the character class (lower, upper, digit, other) changes between at least 35 % of
 *    neighbouring characters — random base64url changes at about 64 %, while words,
 *    `kebab-case`, `snake_case` and `camelCase` names change at 5–27 %
 *    (`create-subscription-with-payment-method` 20 %, `getAllUsersByOrg` 27 %);
 *  - letters with at least three separate runs of digits (`k3j9x2…`: random base36 / base32);
 *    names hold at most two (`IMG_20241114_123456.jpg`, `my-project-123`);
 *  - 48 characters or longer with a digit (no route name is that long).
 * Measured in http-route tests on random tokens and real-looking API paths: a false positive
 * costs a coarser route, a false negative sends the token.
 */
export function isOpaqueSegment(seg: string): boolean {
  const n = seg.length;
  if (n < 16 || !RE_TOKEN_ALPHABET.test(seg)) return false;
  if (n >= 48 && /\d/.test(seg)) return true;
  let changes = 0;
  let digitRuns = 0;
  let letters = false;
  let prev = -1;
  for (let i = 0; i < n; i++) {
    const c = charClass(seg.charCodeAt(i));
    if (c === 2 && prev !== 2) digitRuns++;
    if (c < 2) letters = true;
    if (prev >= 0 && c !== prev) changes++;
    prev = c;
  }
  return changes >= 0.35 * (n - 1) || (letters && digitRuns >= 3);
}

/** The reported route of a path: `normalizePath` (ids → `:id`), then opaque tokens → `:token`. */
export function routeOf(pathname: string): string {
  return normalizePath(pathname)
    .split('/')
    .map((seg) => (isOpaqueSegment(seg) ? ':token' : seg))
    .join('/');
}
