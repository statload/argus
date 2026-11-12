// Typecheck-only declaration of the single `expo` export this package uses, so `tsc` works in the
// monorepo without installing the Expo dependency tree. Signature copied from
// expo-modules-core 57.0.25 (src/requireNativeModule.ts), re-exported by `expo` (build/Expo.d.ts).
// In an app the real `expo` package is resolved instead; this file is not part of the public types.
declare module 'expo' {
  export function requireOptionalNativeModule<ModuleType = any>(moduleName: string): ModuleType | null;
}
