/**
 * Feature flag / experiment evaluations (wire-v1 §3.2, ADR 0015): which variant of which flag the
 * user currently has. They travel on error and crash events — the set in effect when the error
 * happened — and on `session.start` / `session.flags`, which is what gives the server the
 * denominator ("how many sessions had this variant at all").
 *
 * Flags are application configuration, not personal data: keys are not checked against the
 * sensitive-key list (`new_token_flow` is a flag name, not a token). Variants are still bounded,
 * and string variants go through the value rules, so a secret passed by mistake does not travel.
 */
import { scrubFlags } from './scrub';
import type { FlagVariant, Flags } from './wire';

/**
 * Where an application's flag evaluations come from, structurally typed so no provider is a
 * dependency: `getAll` returns the current evaluations (`{ key: variant }`), `onChange` — when the
 * provider has one — tells that they changed.
 */
export interface FlagSource {
  getAll(): Record<string, unknown> | null | undefined;
  onChange?(listener: () => void): (() => void) | { unsubscribe?: () => void; remove?: () => void } | void;
}

/** What `FlagState.set` reports back. */
export interface FlagChange {
  changed: boolean;
  /** Entries that could not be kept: over the limit, or not a string / boolean / number. */
  dropped: number;
}

/** The current evaluations, kept in wire form so attaching them to an event is a shallow copy. */
export class FlagState {
  private current: Flags | undefined;
  private serialized = '';

  /** Replaces the whole set. */
  replace(flags: unknown): FlagChange {
    let given = 0;
    if (flags !== null && typeof flags === 'object' && !Array.isArray(flags)) {
      try {
        given = Object.keys(flags).length;
      } catch {
        given = 0;
      }
    }
    let next: Flags | undefined;
    try {
      next = scrubFlags(flags);
    } catch {
      next = undefined; // a throwing getter: the set is unknown, not partially known
    }
    const kept = next ? Object.keys(next).length : 0;
    return { changed: this.assign(next), dropped: Math.max(0, given - kept) };
  }

  /** Sets one flag; `null` / `undefined` removes it. */
  setOne(key: string, variant: unknown): FlagChange {
    if (typeof key !== 'string') return { changed: false, dropped: 1 };
    const next: Record<string, unknown> = { ...this.current };
    if (variant === null || variant === undefined) delete next[key];
    else {
      // A new key goes to the end: over the limit, the evaluations set last are the ones left out.
      next[key] = variant;
    }
    const before = Object.keys(next).length;
    const scrubbed = scrubFlags(next);
    const kept = scrubbed ? Object.keys(scrubbed).length : 0;
    return { changed: this.assign(scrubbed), dropped: Math.max(0, before - kept) };
  }

  clear(): boolean {
    return this.assign(undefined);
  }

  private assign(next: Flags | undefined): boolean {
    const serialized = next ? JSON.stringify(next) : '';
    if (serialized === this.serialized) return false;
    this.current = next;
    this.serialized = serialized;
    return true;
  }

  /** A copy for an event, or undefined when no flag is set. */
  get(): Flags | undefined {
    return this.current ? { ...this.current } : undefined;
  }
}

/** The part of an OpenFeature `Hook` that is implemented (structural; no import). */
export interface OpenFeatureHookLike {
  after(hookContext: { flagKey: string }, evaluationDetails: { value?: unknown; variant?: string | undefined }): void;
}

/**
 * OpenFeature hook that reports every evaluation: `OpenFeature.addHooks(openFeatureHook(setFlag))`.
 * The variant name is preferred over the value (a provider's `"treatment-b"` says more than
 * `true`); object and array values have no variant form and are skipped unless the provider names
 * the variant.
 */
export function openFeatureHook(setFlag: (key: string, variant: FlagVariant) => void): OpenFeatureHookLike {
  return {
    after(hookContext, evaluationDetails) {
      try {
        const key = hookContext?.flagKey;
        if (typeof key !== 'string' || !key) return;
        const variant = evaluationDetails?.variant;
        const value = evaluationDetails?.value;
        if (typeof variant === 'string' && variant) setFlag(key, variant);
        else if (typeof value === 'string' || typeof value === 'boolean' || (typeof value === 'number' && Number.isFinite(value))) setFlag(key, value);
      } catch {
        /* a hook must never fail a flag evaluation */
      }
    },
  };
}
