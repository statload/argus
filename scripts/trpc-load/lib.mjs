// Shared by the tRPC load run (scripts/trpc-load-e2e.sh): the packages are loaded from the
// checkout — the SDK from its built `dist`, tRPC and zod from @getargus/node's dev dependencies.
import { createRequire } from 'node:module';
import { pathToFileURL } from 'node:url';

const ROOT = new URL('../../', import.meta.url);
const sdkNode = createRequire(new URL('packages/sdk-node/package.json', ROOT));

export const load = (id) => import(pathToFileURL(sdkNode.resolve(id)).href);
export const loadSdk = (entry) => import(new URL(`packages/sdk-node/dist/${entry}.js`, ROOT).href);

/** Values the app has and Argus must never see: in the input, in the tRPC context. */
export const SECRETS = {
  password: 'Pa55w0rd-hunter-zq-load',
  email: 'ayse.load@example.com',
  inputSecret: 'input-secret-zq-load-77',
  sessionToken: 'sess_tok_Zq8vW3kLm9Pq_load',
};

/** The calls the load mixes, what each one is, and how the app classifies its failure. */
export const KINDS = {
  ok: { path: 'ok.echo', type: 'query', code: null, cls: 'ok' },
  ledger: { path: 'ledger.post', type: 'mutation', code: 'INTERNAL_SERVER_ERROR', cls: 'error' },
  limit: { path: 'offer.limit', type: 'mutation', code: 'INTERNAL_SERVER_ERROR', cls: 'expected' },
  forbidden: { path: 'secret.read', type: 'query', code: 'FORBIDDEN', cls: 'expected' },
  invalid: { path: 'profile.update', type: 'mutation', code: 'BAD_REQUEST', cls: 'expected' },
  ignored: { path: 'session.check', type: 'query', code: 'UNAUTHORIZED', cls: 'ignore' },
};
