// Shared by the full-stack matrix (scripts/fullstack-matrix/run.mjs): the backend, the job worker
// and the driver load the packages from this checkout — the SDK from its built `dist`, tRPC / zod /
// pg / ioredis from @getargus/node's dev dependencies, BullMQ from examples/node-jobs.
import { createRequire } from 'node:module';
import { pathToFileURL } from 'node:url';

const ROOT = new URL('../../', import.meta.url);
const sdkNode = createRequire(new URL('packages/sdk-node/package.json', ROOT));
const nodeJobs = createRequire(new URL('examples/node-jobs/package.json', ROOT));

export const load = (id) => import(pathToFileURL(sdkNode.resolve(id)).href);
export const loadJobs = (id) => import(pathToFileURL(nodeJobs.resolve(id)).href);
export const loadSdk = (entry) => import(new URL(`packages/sdk-node/dist/${entry}.js`, ROOT).href);

/**
 * Values the phone and the backend handle that must never reach Argus: in tRPC inputs, request
 * headers, URLs, error messages and SQL. The RN app has the same values (src/fullstack.ts); the
 * driver searches the Argus database, its API answers and the MCP tool output for every one.
 * Turkish ID: a number with a valid checksum (made up). Phone: a Turkish mobile number format.
 */
export const SECRETS = {
  password: 'Hunter2-fs-Pa55w0rd-zq',
  email: 'ayse.yilmaz.fs@example.com',
  phone: '+90 532 418 27 63',
  phoneDigits: '5324182763',
  tckn: '12345678950',
  token: 'tok_fs_9fQ2xLmW7pRt3vKz',
  bearer: 'Bearer sk_fs_live_4hT9wQ2mZ8xY',
  card: '4111 1111 1111 1111',
};

export const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
