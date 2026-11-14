import { planPrune, summarizeEvictions, type PruneOptions, type PruneResult, type Spool, type SpoolRecord, type SpoolSize } from '@getargus/core';

const STORE = 'events';
const BY_ORDER = 'by_order';
const BY_EXPIRES = 'by_expires';

type Stored = SpoolRecord & { order: number };

function request<T>(r: IDBRequest<T>): Promise<T> {
  return new Promise((resolve, reject) => {
    r.onsuccess = () => resolve(r.result);
    r.onerror = () => reject(r.error ?? new Error('IndexedDB request failed'));
  });
}

function done(tx: IDBTransaction): Promise<void> {
  return new Promise((resolve, reject) => {
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error ?? new Error('IndexedDB transaction failed'));
    // Quota errors surface as an abort, not as a request error.
    tx.onabort = () => reject(tx.error ?? new Error('IndexedDB transaction aborted'));
  });
}

/**
 * IndexedDB-backed spool. Every failure (private mode, quota, eviction, blocked upgrade) rejects;
 * wrap it in core's `FallbackSpool` so the SDK degrades to memory instead of failing.
 */
export class IndexedDbSpool implements Spool {
  readonly kind = 'indexeddb';
  private cache: SpoolSize | undefined;
  private counter = 0;

  private constructor(private readonly db: IDBDatabase) {
    // Another tab upgrading/deleting the DB must not be blocked by us.
    db.onversionchange = () => db.close();
  }

  static open(name: string, factory: IDBFactory | undefined = (globalThis as { indexedDB?: IDBFactory }).indexedDB): Promise<IndexedDbSpool> {
    return new Promise((resolve, reject) => {
      if (!factory) {
        reject(new Error('IndexedDB unavailable'));
        return;
      }
      let req: IDBOpenDBRequest;
      try {
        req = factory.open(name, 1);
      } catch (e) {
        reject(e); // some private modes throw synchronously
        return;
      }
      req.onupgradeneeded = () => {
        const store = req.result.createObjectStore(STORE, { keyPath: 'id' });
        store.createIndex(BY_ORDER, 'order');
        store.createIndex(BY_EXPIRES, 'expiresAt');
      };
      req.onblocked = () => reject(new Error('IndexedDB open blocked'));
      req.onerror = () => reject(req.error ?? new Error('IndexedDB open failed'));
      req.onsuccess = () => resolve(new IndexedDbSpool(req.result));
    });
  }

  /** Deletes the database (never creates one). Resolves however that ends. */
  static delete(name: string, factory: IDBFactory | undefined = (globalThis as { indexedDB?: IDBFactory }).indexedDB): Promise<void> {
    return new Promise((resolve) => {
      try {
        const req = factory!.deleteDatabase(name);
        req.onsuccess = req.onerror = req.onblocked = () => resolve();
      } catch {
        resolve();
      }
    });
  }

  /**
   * Deletes the database when it exists and holds nothing (one an older SDK created although it
   * was disabled). Only where `indexedDB.databases()` can tell that it exists: opening it to look
   * would create it. Never rejects.
   */
  static async removeIfEmpty(name: string, factory: IDBFactory | undefined = (globalThis as { indexedDB?: IDBFactory }).indexedDB): Promise<boolean> {
    try {
      if (!(await factory?.databases?.())?.some((d) => d.name === name)) return false;
      const spool = await IndexedDbSpool.open(name, factory);
      const { count } = await spool.size();
      await spool.close();
      if (count > 0) return false;
      await IndexedDbSpool.delete(name, factory);
      return true;
    } catch {
      return false;
    }
  }

  private tx(mode: IDBTransactionMode): { tx: IDBTransaction; store: IDBObjectStore } {
    const tx = this.db.transaction(STORE, mode);
    return { tx, store: tx.objectStore(STORE) };
  }

  async put(records: SpoolRecord[]): Promise<void> {
    const { tx, store } = this.tx('readwrite');
    const finished = done(tx);
    for (const r of records) {
      const stored: Stored = { ...r, order: Date.now() * 4096 + (this.counter++ & 4095) };
      store.put(stored);
    }
    await finished;
    if (this.cache) {
      for (const r of records) {
        this.cache.count++;
        this.cache.bytes += r.bytes;
      }
    }
  }

  async peekBatch(opts: { maxEvents: number; maxBytes: number }): Promise<SpoolRecord[]> {
    const { tx, store } = this.tx('readonly');
    const out: SpoolRecord[] = [];
    let bytes = 0;
    await new Promise<void>((resolve, reject) => {
      const cursorReq = store.index(BY_ORDER).openCursor();
      cursorReq.onerror = () => reject(cursorReq.error);
      cursorReq.onsuccess = () => {
        const cursor = cursorReq.result;
        if (!cursor) return resolve();
        const { order: _order, ...rec } = cursor.value as Stored;
        if (out.length >= opts.maxEvents || (out.length > 0 && bytes + rec.bytes > opts.maxBytes)) return resolve();
        out.push(rec);
        bytes += rec.bytes;
        cursor.continue();
      };
      tx.onabort = () => reject(tx.error);
    });
    return out;
  }

  ack(ids: string[]): Promise<void> {
    return this.remove(ids);
  }

  delete(ids: string[]): Promise<void> {
    return this.remove(ids);
  }

  private async remove(ids: string[]): Promise<void> {
    if (ids.length === 0) return;
    const { tx, store } = this.tx('readwrite');
    const finished = done(tx);
    let count = 0;
    let bytes = 0;
    for (const id of ids) {
      const get = store.get(id);
      get.onsuccess = () => {
        const rec = get.result as Stored | undefined;
        if (rec) {
          count++;
          bytes += rec.bytes;
          store.delete(id);
        }
      };
    }
    await finished;
    if (this.cache) {
      this.cache.count = Math.max(0, this.cache.count - count);
      this.cache.bytes = Math.max(0, this.cache.bytes - bytes);
    }
  }

  private async scan(): Promise<Stored[]> {
    const { store } = this.tx('readonly');
    const all = (await request(store.index(BY_ORDER).getAll())) as Stored[];
    this.cache = { count: all.length, bytes: all.reduce((n, r) => n + r.bytes, 0) };
    return all;
  }

  async size(): Promise<SpoolSize> {
    if (!this.cache) await this.scan();
    return { ...this.cache! };
  }

  async prune(opts: PruneOptions): Promise<PruneResult> {
    // Cheap path: expired records via the index; a full scan only when over capacity or when
    // another tab changed the store behind our cached counters.
    const { store } = this.tx('readonly');
    const [count, expiredKeys] = await Promise.all([
      request(store.count()),
      request(store.index(BY_EXPIRES).getAllKeys(IDBKeyRange.upperBound(opts.now))),
    ]);
    const cache = this.cache;
    const over = !cache || cache.count !== count || cache.bytes > opts.maxBytes || count - expiredKeys.length > opts.maxEvents;
    if (!over) {
      await this.remove(expiredKeys as string[]);
      return { expired: expiredKeys.length, evicted: {} };
    }
    const plan = planPrune(await this.scan(), opts);
    await this.remove([...plan.expired, ...plan.evicted.map((e) => e.id)]);
    return { expired: plan.expired.length, evicted: summarizeEvictions(plan.evicted) };
  }

  async close(): Promise<void> {
    this.db.close();
  }
}
