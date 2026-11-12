import { ArgusClient, MemorySpool, setClient, type ArgusOptions } from '@argus-sdk/core';
import { FakeTransport } from '../../sdk-core/test/helpers';
import { getContext } from '../src/index';

export function makeClient(opts: Partial<ArgusOptions> = {}) {
  const transport = new FakeTransport();
  const client = new ArgusClient({
    transport,
    spool: new MemorySpool(),
    platform: 'node',
    sessions: false,
    healthIntervalMs: 0,
    contextProvider: getContext,
    ...opts,
  });
  setClient(client);
  const events = async () => {
    await client.flush();
    return transport.events;
  };
  return { client, transport, events };
}
