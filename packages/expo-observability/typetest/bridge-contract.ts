/**
 * Type-level test (compiled by `pnpm typecheck`, never emitted or published): this package's
 * module object IS the native bridge `@getargus/react-native` accepts.
 *
 * The contract is defined once, in `@getargus/core` (`native-bridge.ts`). If a signature here and
 * there drift apart, this file stops compiling — instead of an app needing `as never` on
 * `init({ native })`, which is how the mismatch showed up with 0.3.0.
 */
import type {
  NativeAppStartTiming,
  NativeBridgeModule,
  NativeCaptureHealth,
  NativeDrainedReport,
  NativePerformanceSample,
  NativeRunInfo,
} from '@getargus/core';
import * as ArgusNative from '../src/index';
import type { AppStartTiming, CaptureHealth, DrainedReport, PerformanceSample, RunInfo } from '../src/index';

// Exactly what an app writes: `import * as ArgusNative from '@getargus/expo'; init({ native: ArgusNative })`.
export const asBridge: NativeBridgeModule = ArgusNative;

// The concrete result types are refinements of the contract's, field by field.
type Assignable<From, To> = [From] extends [To] ? true : false;
export const runInfo: Assignable<RunInfo, NativeRunInfo> = true;
export const drained: Assignable<DrainedReport, NativeDrainedReport> = true;
export const health: Assignable<CaptureHealth, NativeCaptureHealth> = true;
export const startTiming: Assignable<AppStartTiming, NativeAppStartTiming> = true;
export const sample: Assignable<PerformanceSample, NativePerformanceSample> = true;

// The contract asks for nothing this module does not have: every required member is a function here.
type Required_ = { [K in keyof NativeBridgeModule as undefined extends NativeBridgeModule[K] ? never : K]: NativeBridgeModule[K] };
export const complete: Assignable<keyof Required_, keyof typeof ArgusNative> = true;

// The queue of the Rust mobile core, optional in the contract, is present in this version too.
export const nativeQueue: Assignable<
  'isNativeQueueEnabled' | 'nativeQueuePut' | 'nativeQueuePeek' | 'nativeQueueRemove' | 'nativeQueueSize' | 'nativeQueuePrune',
  keyof typeof ArgusNative
> = true;

// And the performance functions, optional in the contract, are present in this version.
export const performance: Assignable<'getAppStartTiming' | 'startHangMonitor' | 'stopHangMonitor' | 'takePerformanceSample', keyof typeof ArgusNative> = true;
