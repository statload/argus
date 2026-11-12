/**
 * Sentry-style call shapes on top of Argus, for moving call sites over by changing an import:
 *
 *   import * as Sentry from '@argus-sdk/react-native/compat';
 *
 * See `createCompat` in `@argus-sdk/core`. Breadcrumbs are held in memory and sent only with an error.
 */
import { createCompat, getClient as coreGetClient } from '@argus-sdk/core';
import { init as platformInit, type ReactNativeOptions } from './index';

const api = createCompat<ReactNativeOptions>({ init: platformInit, getClient: coreGetClient });

export const init = api.init;
export const captureException = api.captureException;
export const captureMessage = api.captureMessage;
export const addBreadcrumb = api.addBreadcrumb;
export const setUser = api.setUser;
export const setTag = api.setTag;
export const setTags = api.setTags;
export const setExtra = api.setExtra;
export const setExtras = api.setExtras;
export const setContext = api.setContext;
export const withScope = api.withScope;
export const flush = api.flush;
export const close = api.close;
export const getClient = api.getClient;
export type { CompatContext, CompatScope, CompatBreadcrumb, CompatLevel, CompatUser } from '@argus-sdk/core';
