import { randomBytes } from 'node:crypto';
import { describe, expect, it } from 'vitest';
import { isOpaqueSegment, routeOf } from '../src/http-client';

describe('outgoing HTTP route: opaque tokens', () => {
  it('collapses the tokens of real-looking paths', () => {
    const fcm = 'dGhpcyBpcyBub3QgYSByZWFs:APA91bHPRgkF3jCw7Fz1_nYq2xWd9LrT0vB8sK4eM6uJ5oN3pQ7hX2cZ1aY9wE0iG';
    expect(routeOf(`/fcm/send/${fcm}`)).toBe('/fcm/send/:token');
    expect(routeOf('/wp/v2/push/cRk4Tq9-Lm2xZ7vB_Np3sW8aYf6Hd1Jg')).toBe('/wp/v2/push/:token');
    expect(routeOf('/v1/customers/cus_NffrFeUfNV2Hib/sources')).toBe('/v1/customers/:token/sources');
    expect(routeOf('/download/k3j9x2m7q1w8e5r4/file.pdf')).toBe('/download/:token/file.pdf');
    expect(routeOf('/totp/JBSWY3DPEHPK3PXP4RTQ6WZ2/verify')).toBe('/totp/:token/verify');
    // ids still become `:id` first
    expect(routeOf('/users/42/orders/0f8fad5b-d9cb-469f-a165-70867728950e')).toBe('/users/:id/orders/:id');
  });

  it('keeps route names: words, kebab / snake / camel case, versions, file names, dates', () => {
    for (const path of [
      '/v1/projects/my-project-123/messages:send',
      '/api/v2/create-subscription-with-payment-method',
      '/repos/vercel/next.js/pulls',
      '/wp-json/wp/v2/posts',
      '/storage/v1/object/public/avatars',
      '/graphql/getAllUsersByOrganization',
      '/bucket/photos/IMG_20241114_123456.jpg',
      '/oauth2/v4/token',
      '/api/notifications/send_bulk_notification_batch',
      '/ProductV2ListingPageController',
      '/v3/payment_intents/confirm',
      '/maps/api/geocode/json',
    ]) {
      expect(routeOf(path), path).toBe(path);
    }
  });

  // Measured with 20 000 tokens each (2026-11-14): missed base64url 1.95 % at 16 characters,
  // 0.5 % at 20–24, 0.03 % at 32; base36 26 % / 11 % / 4.6 % / 0.7 % at 16 / 20 / 24 / 32, 0.07 %
  // at 40; upper-case base32 is weak below 40 (6.3 % at 32, 1.9 % at 40). The bounds below
  // leave room for chance; the `route` option is for what the rule misses.
  it('random tokens are collapsed at the measured rates (base64url, base36, base32)', () => {
    const alphabets: Record<string, [string, Record<number, number>]> = {
      base64url: ['ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_', { 16: 0.04, 24: 0.015, 32: 0.003, 64: 0, 152: 0 }],
      base36: ['abcdefghijklmnopqrstuvwxyz0123456789', { 24: 0.08, 32: 0.02, 40: 0.005, 64: 0 }],
      base32: ['ABCDEFGHIJKLMNOPQRSTUVWXYZ234567', { 32: 0.1, 40: 0.04, 64: 0 }],
    };
    for (const [name, [alphabet, bounds]] of Object.entries(alphabets)) {
      for (const [len, allowed] of Object.entries(bounds)) {
        let missed = 0;
        const n = 2000;
        for (let i = 0; i < n; i++) {
          const tok = Array.from(randomBytes(Number(len)), (b) => alphabet[b % alphabet.length]).join('');
          if (!isOpaqueSegment(tok)) missed++;
        }
        expect(missed / n, `${name} length ${len}`).toBeLessThanOrEqual(allowed);
      }
    }
  });
});
