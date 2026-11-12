import { describe, expect, it } from 'vitest';
import { withEnvDefaults } from '../src/index';

describe('withEnvDefaults', () => {
  it('fills DSN, environment and release from the environment', () => {
    expect(withEnvDefaults({}, { ARGUS_DSN: 'https://k@argus.example.com', NODE_ENV: 'production', ARGUS_RELEASE: 'sha1' })).toEqual({
      dsn: 'https://k@argus.example.com',
      environment: 'production',
      release: 'sha1',
    });
    expect(withEnvDefaults({}, { ARGUS_ENVIRONMENT: 'staging', NODE_ENV: 'production' }).environment).toBe('staging');
  });

  it('explicit options win, and an explicit endpoint or transport keeps the env DSN out', () => {
    const env = { ARGUS_DSN: 'https://k@env.example.com', NODE_ENV: 'production', ARGUS_RELEASE: 'env' };
    expect(withEnvDefaults({ dsn: 'https://a@b.example.com', environment: 'dev', release: 'r' }, env)).toEqual({ dsn: 'https://a@b.example.com', environment: 'dev', release: 'r' });
    expect(withEnvDefaults({ endpoint: 'https://b.example.com', ingestKey: 'x' }, env).dsn).toBeUndefined();
  });

  it('nothing configured anywhere → options unchanged (the client stays disabled)', () => {
    expect(withEnvDefaults({}, {})).toEqual({});
  });
});
