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
  /**
   * Both: a crash whose native message carries personal data (an e-mail address and a card
   * number): NSException on iOS, RuntimeException on Android. What reaches the queue and the
   * server must hold `[email]` and `[card]` instead.
   */
  crashWithPersonalData?(): void;
  /** Both: the NEXT launch crashes natively during application start, before the JS bundle runs. */
  armPreJsCrash(): void;
  /** Both: keeps the native main thread busy for `ms` (a hang, not a crash). */
  blockMainThread?(ms: number): void;
  /** Automation: value of the ARGUS_SCENARIO launch environment variable, or "". */
  scenario?(): string;
}

export const CrashLab = requireOptionalNativeModule<CrashLabNative>('CrashLab');
