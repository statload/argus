// JS side of the local `modules/crash-lab` native module (test-only crash triggers).
import { requireOptionalNativeModule } from 'expo';

interface CrashLabNative {
  /** iOS: writes through an invalid pointer (EXC_BAD_ACCESS). Android: not available. */
  crashNative?(): void;
  /** Android: throws a RuntimeException with a cause on the main thread. iOS: not available. */
  crashJava?(): void;
  /** Android: raises SIGSEGV against the app's own process (OS tombstone on API 31+). */
  crashSignal?(): void;
  /** Android: null dereference inside the app's own libcrashlab.so. */
  crashNativeLib?(): void;
  /** Both: the NEXT launch crashes natively during application start, before the JS bundle runs. */
  armPreJsCrash(): void;
  /** Automation: value of the ARGUS_SCENARIO launch environment variable, or "". */
  scenario?(): string;
}

export const CrashLab = requireOptionalNativeModule<CrashLabNative>('CrashLab');
