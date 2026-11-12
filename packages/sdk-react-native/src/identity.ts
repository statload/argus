/**
 * Build identity (RFC §10 "Kimlik modeli", artifacts-v1 §1). `release` is human context; the
 * exact JS bundle is identified by `artifact_set_id`.
 */
import type { AppInfo } from '@argus-sdk/core';

/** The global defined by `@argus-sdk/build-tools` (Metro `withArgus`) at bundle time. */
export const ARTIFACT_SET_GLOBAL = '__ARGUS_ARTIFACT_SET_ID__';

/** expo-updates constants (structural): pass `import * as Updates from 'expo-updates'`. */
export interface UpdatesInfoLike {
  updateId?: string | null;
  runtimeVersion?: string | null;
  isEmbeddedLaunch?: boolean | null;
  channel?: string | null;
}

export type ArtifactSetSource =
  | 'option'
  | 'bundle'
  | 'native'
  /** An OTA update is running and it carries no id of its own: the embedded build's id would be wrong, so none is sent. */
  | 'missing_ota'
  | 'missing';

export interface ArtifactSetResolution {
  artifactSetId: string | undefined;
  source: ArtifactSetSource;
}

const RE_ARTIFACT_SET_ID = /^[A-Za-z0-9._:-]{1,128}$/;

function valid(id: unknown): id is string {
  return typeof id === 'string' && RE_ARTIFACT_SET_ID.test(id);
}

export function injectedArtifactSetId(): string | undefined {
  const v = (globalThis as Record<string, unknown>)[ARTIFACT_SET_GLOBAL];
  return valid(v) ? v : undefined;
}

/**
 * Resolution order: explicit option → id the build tools compiled into THIS bundle → id of the
 * native build (`getRunInfo().artifact_set_id`).
 *
 * The native id describes the bundle embedded in the binary. When an OTA update is running, the
 * JS that produces stack traces is the update's bundle, so the native id is never used as the JS
 * artifact set in that case.
 */
export function resolveArtifactSetId(input: {
  explicit?: string | undefined;
  injected?: string | undefined;
  nativeArtifactSetId?: string | undefined;
  updates?: UpdatesInfoLike | undefined | null;
}): ArtifactSetResolution {
  if (valid(input.explicit)) return { artifactSetId: input.explicit, source: 'option' };
  if (valid(input.injected)) return { artifactSetId: input.injected, source: 'bundle' };
  const ota = isOtaLaunch(input.updates);
  if (ota) return { artifactSetId: undefined, source: 'missing_ota' };
  if (valid(input.nativeArtifactSetId)) return { artifactSetId: input.nativeArtifactSetId, source: 'native' };
  return { artifactSetId: undefined, source: 'missing' };
}

/** True when the running JS came from an OTA update rather than the bundle embedded in the binary. */
export function isOtaLaunch(updates: UpdatesInfoLike | undefined | null): boolean {
  if (!updates) return false;
  if (updates.isEmbeddedLaunch === false) return true;
  // Older expo-updates builds may not expose isEmbeddedLaunch; an update id alone is not proof
  // (the embedded bundle has one too), so only the explicit flag counts.
  return false;
}

/** `app.{version, build, runtime_version, update_id, is_embedded}` from the caller's values plus expo-updates. */
export function resolveAppInfo(app: AppInfo | undefined, updates: UpdatesInfoLike | undefined | null): AppInfo | undefined {
  const out: AppInfo = { ...app };
  if (updates) {
    if (out.runtime_version === undefined && typeof updates.runtimeVersion === 'string' && updates.runtimeVersion) out.runtime_version = updates.runtimeVersion;
    if (out.update_id === undefined && typeof updates.updateId === 'string' && updates.updateId) out.update_id = updates.updateId;
    if (out.is_embedded === undefined && typeof updates.isEmbeddedLaunch === 'boolean') out.is_embedded = updates.isEmbeddedLaunch;
  }
  return Object.keys(out).length > 0 ? out : undefined;
}
