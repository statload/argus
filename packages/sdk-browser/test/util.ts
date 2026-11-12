import { ArgusClient, MemorySpool, setClient, type ArgusOptions } from '@argus-sdk/core';
import { FakeTransport } from '../../sdk-core/test/helpers';

export function makeClient(opts: Partial<ArgusOptions> = {}) {
  const transport = new FakeTransport();
  const spool = new MemorySpool();
  const client = new ArgusClient({
    transport,
    spool,
    endpoint: 'https://ingest.argus.test',
    platform: 'web',
    healthIntervalMs: 0,
    sessions: false,
    ...opts,
  });
  setClient(client);
  const events = async () => {
    await client.flush();
    return transport.events;
  };
  return { client, transport, spool, events };
}

export const tick = (ms = 0) => new Promise((r) => setTimeout(r, ms));
