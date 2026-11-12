// JS side of the local `modules/crash-lab` native module (test-only crash triggers).
import { requireOptionalNativeModule } from 'expo';

interface CrashLabNative {
  /** iOS: writes through an invalid pointer (EXC_BAD_ACCESS). Android: not available. */
  crashNative?(): void;
  /** Android: throws a RuntimeException with a cause on the main thread. iOS: not available. */
  crashJava?(): void;
  /** Both: the NEXT launch crashes natively during application start, before the JS bundle runs. */
  armPreJsCrash(): void;
}

export const CrashLab = requireOptionalNativeModule<CrashLabNative>('CrashLab');
