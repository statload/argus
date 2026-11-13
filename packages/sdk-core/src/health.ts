import type { JsonValue } from './wire';

export type CapabilityValue = boolean | string | number;

/** Point-in-time SDK health. Mirrors the `sdk.health` event attributes. */
export interface HealthSnapshot {
  queue_depth: number;
  queue_bytes: number;
  /** Every drop is counted by reason, e.g. `overflow_low`, `ttl_expired`, `rejected:invalid_schema`. */
  dropped: Record<string, number>;
  /** Events confirmed (`accepted` or `duplicate`) by the server. */
  delivered: number;
  last_success_at?: string;
  /** Short machine code of the last delivery failure, e.g. `network`, `http_503`, `auth`. */
  last_failure?: string;
  /**
   * What exactly failed last, still a code (never a URL or a message): `http_401`, `http_403`,
   * `http_429`, `http_503`, `dns:ENOTFOUND`, `tls:CERT_HAS_EXPIRED`, `refused:ECONNREFUSED`,
   * `fetch_failed` (a browser hides the reason: CORS, an ad blocker, offline, DNS or TLS), `csp`.
   */
  last_failure_detail?: string;
  last_failure_at?: string;
  consecutive_failures: number;
  circuit: 'closed' | 'open';
  /** Spool implementation in use: `memory`, `indexeddb`, `file`, `memory_fallback`, … */
  storage: string;
  /** Session sampling weight: the configured rate and whether this session is in the sample. */
  sample_rate: number;
  sampled: boolean;
  ring_depth: number;
  /** Internal SDK errors swallowed to protect the host app. */
  sdk_errors: number;
  capabilities: Record<string, CapabilityValue>;
}

export class HealthState {
  readonly dropped: Record<string, number> = {};
  delivered = 0;
  lastSuccessAt: number | undefined;
  lastFailure: string | undefined;
  lastFailureDetail: string | undefined;
  lastFailureAt: number | undefined;
  consecutiveFailures = 0;
  circuitOpen = false;
  sdkErrors = 0;
  /** Bumped on every counter change so periodic health emission can skip unchanged snapshots. */
  revision = 0;
  readonly capabilities: Record<string, CapabilityValue> = {};
  /** Wall clock for `lastFailureAt`; the client sets its own. */
  now: () => number = () => Date.now();
  /** Debug mode: told about every failure whose detail differs from the previous one. */
  onFailure: ((code: string, detail: string) => void) | undefined;

  drop(reason: string, n = 1): void {
    if (n <= 0) return;
    this.dropped[reason] = (this.dropped[reason] ?? 0) + n;
    this.revision++;
  }

  sdkError(): void {
    this.sdkErrors++;
    this.revision++;
  }

  failure(code: string, detail: string = code): void {
    const changed = detail !== this.lastFailureDetail;
    this.lastFailure = code;
    this.lastFailureDetail = detail;
    this.lastFailureAt = this.now();
    this.consecutiveFailures++;
    this.revision++;
    if (changed) this.onFailure?.(code, detail);
  }

  success(nowMs: number, delivered: number): void {
    this.lastSuccessAt = nowMs;
    this.consecutiveFailures = 0;
    this.circuitOpen = false;
    this.delivered += delivered;
  }

  setCapability(name: string, value: CapabilityValue): void {
    if (this.capabilities[name] !== value) {
      this.capabilities[name] = value;
      this.revision++;
    }
  }
}

export function healthAttributes(h: HealthSnapshot): { [key: string]: JsonValue } {
  const attrs: { [key: string]: JsonValue } = {
    queue_depth: h.queue_depth,
    queue_bytes: h.queue_bytes,
    dropped: { ...h.dropped },
    delivered: h.delivered,
    last_success_at: h.last_success_at ?? null,
    consecutive_failures: h.consecutive_failures,
    circuit: h.circuit,
    storage: h.storage,
    sample_rate: h.sample_rate,
    sampled: h.sampled,
    ring_depth: h.ring_depth,
    sdk_errors: h.sdk_errors,
    capabilities: { ...h.capabilities },
  };
  if (h.last_failure) attrs.last_failure = h.last_failure;
  if (h.last_failure_detail) attrs.last_failure_detail = h.last_failure_detail;
  if (h.last_failure_at) attrs.last_failure_at = h.last_failure_at;
  return attrs;
}
