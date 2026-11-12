import { describe, expectTypeOf, it } from 'vitest';
import type { NativeBridgeModule, NativePerformanceModule } from '@getargus/core';
import type { NativeDrainedReport, NativeModuleLike, NativePerformanceLike, ReactNativeOptions } from '../src/index';

/**
 * The native bridge has ONE definition (core's `NativeBridgeModule`). This package's names are
 * aliases of it, and `@getargus/expo` is checked against the same interface in its own
 * `typetest/bridge-contract.ts` — together: `init({ native: ArgusNative })` needs no cast.
 */
describe('native bridge types', () => {
  it("this package's names are core's contract, not a second copy", () => {
    expectTypeOf<NativeModuleLike>().toEqualTypeOf<NativeBridgeModule>();
    expectTypeOf<NativePerformanceLike>().toEqualTypeOf<NativePerformanceModule>();
    expectTypeOf<NonNullable<ReactNativeOptions['native']>>().toEqualTypeOf<NativeBridgeModule>();
  });

  it('accepts a module whose result types are interfaces with more fields (no index signatures needed)', () => {
    interface RichReport {
      event_id: string;
      occurred_at: string;
      disposition: 'crash' | 'duplicate' | 'observation';
    }
    interface RichCapabilities {
      ios_kscrash: boolean;
    }
    interface RichModule {
      install(options?: { contextDebounceMs?: number; context?: { session_id?: string | null } }): Promise<{ process_run_id: string; installation_id: string | null }>;
      getRunInfo(): Promise<{ process_run_id: string; installation_id: string | null }>;
      persistContext(context: { session_id?: string | null }, options?: { critical?: boolean }): Promise<{ durable: boolean }>;
      resetIdentity(): Promise<{ durable: boolean }>;
      drainReports(): Promise<RichReport[]>;
      ackReports(ids: string[]): Promise<void>;
      getCaptureHealth(): Promise<{ capabilities: RichCapabilities; counters: { [name: string]: number } }>;
    }
    expectTypeOf<RichModule>().toMatchTypeOf<NativeBridgeModule>();
    expectTypeOf<RichReport>().toMatchTypeOf<NativeDrainedReport>();
  });

  it('still refuses a module that lacks a required function', () => {
    type Incomplete = Omit<NativeBridgeModule, 'ackReports'>;
    expectTypeOf<Incomplete>().not.toMatchTypeOf<NativeBridgeModule>();
  });
});
