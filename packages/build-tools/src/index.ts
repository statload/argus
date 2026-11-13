/**
 * @getargus/build-tools — Argus' own build integration (no vendor Metro/Next wrappers):
 * artifact set ids, source-map-safe id injection, artifact discovery and upload planning.
 */
export {
  ARTIFACT_SET_GLOBAL,
  NEXT_PUBLIC_ENV,
  NEXT_SERVER_ENV,
  newArtifactSetId,
  isValidArtifactSetId,
  assertArtifactSetId,
  resolveArtifactSetId,
  artifactSetPrelude,
  writeArtifactSetModule,
  injectArtifactSetId,
} from './ids';
export type { ArtifactSetIdInput, BuildPlatform, WriteArtifactSetModuleOptions } from './ids';
export { withArgus as withArgusMetro } from './metro';
export type { MetroArgusOptions, MetroConfigLike } from './metro';
export { withArgus as withArgusNext, nextArtifactSetIds, nextUrlPrefix } from './next';
export { uploadNextBuild } from './next-upload';
export type { NextUploadOptions, NextUploadResult } from './next-upload';
export type { NextArgusOptions, NextConfigLike } from './next';
export {
  classifyArtifact,
  walkFiles,
  planNext,
  planExpoExport,
  planNative,
  planFiles,
  browserSourceMaps,
  uploadArgs,
  manifestName,
  formatCommand,
} from './collect';
export type {
  ArtifactFileKind,
  UploadPlan,
  UploadMeta,
  NextPlanOptions,
  ExpoExportPlanOptions,
  NativePlanOptions,
  FilesPlanOptions,
  MobilePlatform,
} from './collect';
export { runUploads } from './upload';
export { uploadPlanOverHttp, buildManifest, isJsOnlyPlan } from './http-upload';
export type { HttpUploadOptions, HttpFetch } from './http-upload';
export {
  collectCommits,
  uploadCommits,
  headCommit,
  parseCodeowners,
  ownersOf,
  ownerPatternMatches,
  fitPayload,
  NotAGitRepositoryError,
  CommitsNotSupportedError,
  COMMIT_LIMITS,
} from './commits';
export type {
  CommitIdentity,
  CommitsPayload,
  CommitEntry,
  CommitFile,
  ParentDiff,
  Hunk,
  FileChange,
  OwnerRule,
  OwnersPayload,
  CollectCommitsOptions,
  UploadCommitsOptions,
  UploadCommitsResult,
} from './commits';
export type { RunOptions, RunResult } from './upload';
export { main as runCli } from './cli';
export { detectProject, detectPackageManager, planInit, applyInit, renderInit, runInit } from './init';
export type { ProjectInfo, ProjectKind, PackageManager, InitAction, InitPlan, InitOptions, RunInitOptions } from './init';
