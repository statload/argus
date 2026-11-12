import { afterEach, describe, expect, it } from 'vitest';
import { getClient, setClient } from '@getargus/core';
import { FakeTransport } from '../../sdk-core/test/helpers';
import { close } from '../src/index';
import { register } from '../src/next';
import { register as registerEdge } from '../src/next-edge';

const KEY = 'ARGUS_SERVER_ARTIFACT_SET_ID';
const before = process.env[KEY];
afterEach(() => {
  close();
  getClient()?.close();
  setClient(undefined);
  if (before === undefined) delete process.env[KEY];
  else process.env[KEY] = before;
});

async function setIdOf(start: (transport: FakeTransport) => { track(name: string): void; flush(): Promise<boolean> } | undefined): Promise<unknown> {
  const transport = new FakeTransport();
  const client = start(transport)!;
  client.track('probe');
  await client.flush();
  return transport.events.find((e) => e.name === 'probe')!.artifact_set_id;
}

// In a Next build the literal `process.env.ARGUS_SERVER_ARTIFACT_SET_ID` inside the SDK is replaced
// with the id `withArgus` put into `env` (asserted on the real build by scripts/p1-real-e2e.sh);
// here the variable stands in for that replacement.
describe('register(): the build’s server artifact set id is the default', () => {
  it('Node entry: taken from the build when not passed, an explicit option wins, absent when unset', async () => {
    process.env[KEY] = 'next-build-1-node';
    expect(await setIdOf((transport) => register({ transport, healthIntervalMs: 0 }))).toBe('next-build-1-node');
    close();
    expect(await setIdOf((transport) => register({ transport, healthIntervalMs: 0, artifactSetId: 'explicit' }))).toBe('explicit');
    close();
    delete process.env[KEY];
    expect(await setIdOf((transport) => register({ transport, healthIntervalMs: 0 }))).toBeUndefined();
    close();
    process.env[KEY] = '';
    expect(await setIdOf((transport) => register({ transport, healthIntervalMs: 0 }))).toBeUndefined();
  });

  it('Edge entry: same rule', async () => {
    process.env[KEY] = 'next-build-1-node';
    expect(await setIdOf((transport) => registerEdge({ transport, healthIntervalMs: 0 }))).toBe('next-build-1-node');
    expect(await setIdOf((transport) => registerEdge({ transport, healthIntervalMs: 0, artifactSetId: 'explicit' }))).toBe('explicit');
    delete process.env[KEY];
    expect(await setIdOf((transport) => registerEdge({ transport, healthIntervalMs: 0 }))).toBeUndefined();
  });
});
