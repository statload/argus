import type { Batch, BatchResponse, Clock, Transport, TransportOutcome, TransportRequest } from '../src/index';

export type Script = (req: TransportRequest) => TransportOutcome | Promise<TransportOutcome>;

/** Accept every event in the batch. */
export const acceptAll: Script = (req) => ({
  type: 'response',
  status: 200,
  response: respond(req.batch, () => 'accepted'),
});

export function respond(
  batch: Batch,
  status: (eventId: string, index: number) => 'accepted' | 'duplicate' | 'rejected' | 'retryable' | undefined,
  reason?: string,
): BatchResponse {
  const results = [];
  for (let i = 0; i < batch.events.length; i++) {
    const s = status(batch.events[i]!.event_id, i);
    if (s) results.push(reason && (s === 'rejected' || s === 'retryable') ? { event_id: batch.events[i]!.event_id, status: s, reason } : { event_id: batch.events[i]!.event_id, status: s });
  }
  return { schema_version: 1, batch_id: batch.batch_id, results };
}

export class FakeTransport implements Transport {
  readonly requests: TransportRequest[] = [];
  private scripts: Script[] = [];
  fallback: Script = acceptAll;
  keepaliveMaxBytes?: number;

  /** Queue scripted outcomes, consumed one per request; afterwards `fallback` answers. */
  script(...s: Script[]): this {
    this.scripts.push(...s);
    return this;
  }

  async send(req: TransportRequest): Promise<TransportOutcome> {
    this.requests.push(req);
    const s = this.scripts.shift() ?? this.fallback;
    return s(req);
  }

  get batches(): Batch[] {
    return this.requests.map((r) => r.batch);
  }

  /** Event ids of request `i`. */
  ids(i: number): string[] {
    return this.requests[i]!.batch.events.map((e) => e.event_id);
  }

  /** All events sent so far with batch defaults merged back in. */
  get events() {
    return this.requests.flatMap((r) => r.batch.events.map((e) => ({ ...r.batch.defaults, ...e })));
  }
}

export const status = (code: number, retryAfterMs?: number): Script => () =>
  retryAfterMs === undefined ? { type: 'response', status: code } : { type: 'response', status: code, retryAfterMs };

export const networkError: Script = () => ({ type: 'network_error' });

/** Clock driven by vitest fake timers (Date is faked). */
export function fakeClock(): Clock {
  const start = Date.now();
  return { now: () => Date.now(), monotonic: () => Date.now() - start };
}
