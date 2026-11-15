/**
 * Optional runtime dependencies. Each `require` sits literally inside a `try` block: Metro treats
 * that as an optional dependency, so an app without the package still bundles, and the CJS build
 * (the one React Native resolves) keeps the call as a plain `require`.
 */
import type { AppStateLike } from './lifecycle';
import type { NativeModuleLike } from './native';
import type { ExpoSqliteModuleLike } from './sqlite-spool';

declare const require: (id: string) => unknown;

export function loadNativeModule(): NativeModuleLike | undefined {
  try {
    return require('@getargus/expo') as NativeModuleLike;
  } catch {
    return undefined;
  }
}

export function loadExpoSqlite(): ExpoSqliteModuleLike | undefined {
  try {
    return require('expo-sqlite') as ExpoSqliteModuleLike;
  } catch {
    return undefined;
  }
}

export interface ReactNativeModuleLike {
  AppState?: AppStateLike;
  Platform?: { OS?: string };
  /** The host view `<ArgusTouchBoundary>` renders. */
  View?: unknown;
}

export function loadReactNative(): ReactNativeModuleLike | undefined {
  try {
    return require('react-native') as ReactNativeModuleLike;
  } catch {
    return undefined;
  }
}
