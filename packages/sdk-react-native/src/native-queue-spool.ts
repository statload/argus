/**
 * The queue of the Rust mobile core, behind the native module (ADR 0009).
 *
 * When an app is built with `{ rustCore: true }` in the `@getargus/expo` config plugin, native code
 * owns ONE durable queue: it appends the crash reports of previous runs there before JavaScript
 * starts, and this spool puts the JS events into the same file. Order, TTL, size cap and drop
 * priority are then decided by the core — the same rules as `MemorySpool` / `planPrune`, proven
 * equal by `fixtures/conformance`.
 *
 * Records cross the bridge as JSON text: an event is serialised once here and stored as those
 * bytes, instead of being converted value by value on both sides.
 */
import type { NativeBridgeModule, NativeQueueModule, PruneOptions, PruneResult, Spool, SpoolRecord, SpoolSize } from '@getargus/core';

export type NativeQueue = Required<NativeQueueModule>;

/**
 * The module's queue functions when the native queue is switched on in this binary, else
 * undefined (older module, core not built in, core failed to open). Never throws.
 */
export function nativeQueueOf(module: NativeBridgeModule | null | undefined, options: { crashReportsBeforeJs?: boolean } = {}): NativeQueue | undefined {
  const m = module as Partial<NativeQueue> | null | undefined;
  if (!m) return undefined;
  try {
    if (typeof m.isNativeQueueEnabled !== 'function') return undefined;
    if (m.isNativeQueueEnabled({ crashReportsBeforeJs: options.crashReportsBeforeJs === true }) !== true) return undefined;
  } catch {
    return undefined;
  }
  const complete =
    typeof m.nativeQueuePut === 'function' &&
    typeof m.nativeQueuePeek === 'function' &&
    typeof m.nativeQueueRemove === 'function' &&
    typeof m.nativeQueueSize === 'function' &&
    typeof m.nativeQueuePrune === 'function';
  return complete ? (m as NativeQueue) : undefined;
}

/** JSON has no Infinity; "no bound" is the largest double. */
const finite = (n: number): number => (Number.isFinite(n) ? n : Number.MAX_VALUE);

/** Every failure rejects; wrap the spool in core's `FallbackSpool` so the SDK degrades to memory. */
export class NativeQueueSpool implements Spool {
  readonly kind = 'native_core';

  constructor(private readonly native: NativeQueue) {}

  async put(records: SpoolRecord[]): Promise<void> {
    if (records.length === 0) return;
    await this.native.nativeQueuePut(JSON.stringify(records));
  }

  async peekBatch(opts: { maxEvents: number; maxBytes: number }): Promise<SpoolRecord[]> {
    const records: unknown = JSON.parse(await this.native.nativeQueuePeek(Math.max(1, Math.floor(opts.maxEvents)), finite(opts.maxBytes)));
    if (!Array.isArray(records)) throw new Error('Argus: native queue answered something that is not a record list');
    return records as SpoolRecord[];
  }

  ack(ids: string[]): Promise<void> {
    return this.remove(ids);
  }

  delete(ids: string[]): Promise<void> {
    return this.remove(ids);
  }

  private async remove(ids: string[]): Promise<void> {
    if (ids.length === 0) return;
    await this.native.nativeQueueRemove(ids);
  }

  async size(): Promise<SpoolSize> {
    const s = await this.native.nativeQueueSize();
    return { count: Number(s.count), bytes: Number(s.bytes) };
  }

  async prune(opts: PruneOptions): Promise<PruneResult> {
    const res = await this.native.nativeQueuePrune(opts.now, finite(opts.maxBytes), finite(opts.maxEvents));
    const evicted: { [priority: number]: number } = {};
    for (const p of Object.keys(res.evicted ?? {})) evicted[Number(p)] = Number((res.evicted as Record<string, number>)[p]);
    return { expired: Number(res.expired), evicted };
  }
}
