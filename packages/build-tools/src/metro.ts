/**
 * Metro integration: `withArgus(metroConfig, { artifactSetId })`.
 *
 * The id is compiled in as a generated polyfill script (`serializer.getPolyfills`), i.e. it is
 * part of the bundle Metro produces and of the source map Metro composes — before Hermes
 * compiles the bundle. Nothing is patched afterwards.
 */
import { createRequire } from 'node:module';
import { join, resolve } from 'node:path';
import { resolveArtifactSetId, writeArtifactSetModule, type ArtifactSetIdInput, type BuildPlatform } from './ids';

type PolyfillContext = { platform?: string | null };
export type GetPolyfills = (ctx: PolyfillContext) => readonly string[];

/** The slice of a Metro config that is read or replaced (structural; Metro is not a dependency). */
export interface MetroConfigLike {
  projectRoot?: string;
  serializer?: { getPolyfills?: GetPolyfills; [key: string]: unknown };
  [key: string]: unknown;
}

export interface MetroArgusOptions {
  /**
   * One id (single-platform builds such as an EAS build), or one per platform — required when a
   * single Metro process bundles several platforms (`expo export`), because an artifact set
   * belongs to exactly one platform. Environment variables win, see `resolveArtifactSetId`.
   */
  artifactSetId?: ArtifactSetIdInput;
  /** Default: `metroConfig.projectRoot`, else `process.cwd()`. */
  projectRoot?: string;
  /** Directory for the generated polyfill files, inside the project root. Default `<projectRoot>/.argus`. */
  outDir?: string;
  env?: Record<string, string | undefined>;
  /** Called once per platform that has no id. Default: `console.warn`. */
  onMissing?: (platform: string) => void;
}

const PLATFORMS: BuildPlatform[] = ['ios', 'android', 'web'];

export type MetroConfigWithArgus<T> = Omit<T, 'serializer'> & { serializer: (T extends { serializer: infer S } ? S : unknown) & { getPolyfills: GetPolyfills } };

export function withArgus<T extends MetroConfigLike>(metroConfig: T, options: MetroArgusOptions = {}): MetroConfigWithArgus<T> {
  const projectRoot = resolve(options.projectRoot ?? metroConfig.projectRoot ?? process.cwd());
  const outDir = resolve(options.outDir ?? join(projectRoot, '.argus'));
  const env = options.env ?? process.env;

  // Generated when the config is evaluated, so the files exist before Metro crawls the project.
  const files: Partial<Record<BuildPlatform, string>> = {};
  for (const platform of PLATFORMS) {
    const id = resolveArtifactSetId(options.artifactSetId, platform, env);
    if (id) files[platform] = writeArtifactSetModule({ file: join(outDir, `argus-artifact-set.${platform}.js`), artifactSetId: id }).file;
  }

  const previous = metroConfig.serializer?.getPolyfills;
  const warned = new Set<string>();
  const basePolyfills = (ctx: PolyfillContext): readonly string[] => {
    if (typeof previous === 'function') return previous(ctx);
    // A config without getPolyfills would get React Native's default; setting ours must not drop it.
    try {
      const rnPolyfills = createRequire(join(projectRoot, 'package.json'))('@react-native/js-polyfills') as () => string[];
      return rnPolyfills();
    } catch {
      return [];
    }
  };
  const getPolyfills: GetPolyfills = (ctx) => {
    const base = basePolyfills(ctx);
    const platform = String(ctx?.platform ?? '');
    const file = files[platform as BuildPlatform];
    if (!file) {
      if (!warned.has(platform)) {
        warned.add(platform);
        (options.onMissing ??
          ((p: string) =>
            console.warn(
              p === 'ios' || p === 'android'
                ? `[argus] no artifact set id for "${p}" in this bundle. An embedded Release bundle reports the native build's id (the @getargus/expo build step uploads its map); an OTA export needs ARGUS_ARTIFACT_SET_ID_${p.toUpperCase()} (argus-build eas-update sets it)`
                : `[argus] no artifact set id for platform "${p}": this bundle will not be matched to its source map (set ARGUS_ARTIFACT_SET_ID${p ? `_${p.toUpperCase()}` : ''})`,
            )))(platform);
      }
      return base;
    }
    return [...base, file];
  };

  return { ...metroConfig, serializer: { ...metroConfig.serializer, getPolyfills } } as unknown as MetroConfigWithArgus<T>;
}
