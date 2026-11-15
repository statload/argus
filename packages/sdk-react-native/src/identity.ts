/**
 * Build identity (RFC §10 "Kimlik modeli", artifacts-v1 §1). `release` is human context; the
 * exact JS bundle is identified by `artifact_set_id`.
 */
import type { AppInfo } from '@getargus/core';

/** The global defined by `@getargus/build-tools` (Metro `withArgus`) at bundle time. */
export const ARTIFACT_SET_GLOBAL = '__ARGUS_ARTIFACT_SET_ID__';

/** expo-updates constants (structural): pass `import * as Updates from 'expo-updates'`. */
export interface UpdatesInfoLike {
  /**
   * `false` when expo-updates is installed but not configured (no updates URL: an app that ships
   * store builds only). Its DisabledUpdatesController then reports `isEmbeddedLaunch: false`
   * although the bundle embedded in the binary is what runs.
   */
  isEnabled?: boolean | null;
  updateId?: string | null;
  runtimeVersion?: string | null;
  isEmbeddedLaunch?: boolean | null;
  channel?: string | null;
}

/**
 * What runs, as far as expo-updates says (health capability `updates_launch`):
 * `absent` no expo-updates constants were passed; `disabled` expo-updates is not enabled, so the
 * embedded bundle runs; `embedded` updates are enabled and the embedded bundle runs (or the
 * module does not say otherwise); `ota` an update downloaded over the air runs.
 */
export type UpdatesLaunch = 'absent' | 'disabled' | 'embedded' | 'ota';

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

/**
 * Which bundle runs. An OTA launch needs all three: updates enabled (`isEnabled` not `false`), a
 * launch that is not the embedded one (`isEmbeddedLaunch === false`) and the id of the update that
 * runs. A disabled expo-updates reports `isEmbeddedLaunch: false` and no update id, yet the
 * embedded bundle runs. Older expo-updates builds may not expose `isEmbeddedLaunch`; an update id
 * alone is not proof (the embedded bundle has one too), so only the explicit flag counts.
 */
export function updatesLaunch(updates: UpdatesInfoLike | undefined | null): UpdatesLaunch {
  if (!updates) return 'absent';
  if (updates.isEnabled === false) return 'disabled';
  if (updates.isEmbeddedLaunch === false && typeof updates.updateId === 'string' && updates.updateId) return 'ota';
  return 'embedded';
}

/** True when the running JS came from an OTA update rather than the bundle embedded in the binary. */
export function isOtaLaunch(updates: UpdatesInfoLike | undefined | null): boolean {
  return updatesLaunch(updates) === 'ota';
}

/** `app.{version, build, runtime_version, update_id, is_embedded}` from the caller's values plus expo-updates. */
export function resolveAppInfo(app: AppInfo | undefined, updates: UpdatesInfoLike | undefined | null): AppInfo | undefined {
  const out: AppInfo = { ...app };
  if (updates) {
    if (out.runtime_version === undefined && typeof updates.runtimeVersion === 'string' && updates.runtimeVersion) out.runtime_version = updates.runtimeVersion;
    if (out.update_id === undefined && typeof updates.updateId === 'string' && updates.updateId) out.update_id = updates.updateId;
    if (out.is_embedded === undefined) {
      // Disabled updates: the embedded bundle runs whatever `isEmbeddedLaunch` says. A non-embedded
      // launch without an update id is not claimed either way.
      const launch = updatesLaunch(updates);
      if (launch === 'ota') out.is_embedded = false;
      else if (launch === 'disabled' || updates.isEmbeddedLaunch === true) out.is_embedded = true;
    }
  }
  return Object.keys(out).length > 0 ? out : undefined;
}
