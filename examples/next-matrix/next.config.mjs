import { fileURLToPath } from 'node:url';
import { withArgus } from '@getargus/build-tools/next';

// One app, several build shapes: scripts/next-matrix/matrix.json sets these per build.
//   MATRIX_OUTPUT=standalone   output: 'standalone' (run with node .next/standalone/…/server.js)
//   MATRIX_EXTERNAL=1          @getargus/node in serverExternalPackages (Node loads it uncompiled)
// The bundler is chosen on the command line (`next build` / `next build --turbopack`).
// No DSN anywhere: the browser gets it at runtime from the root layout's meta tags.
const config = {
  // The monorepo root (the workspace packages live there), stated so that a checkout nested in
  // another one (a git worktree) traces and lays out `standalone` the same way.
  outputFileTracingRoot: fileURLToPath(new URL('../..', import.meta.url)),
  // One page with a CSP that leaves Argus out of connect-src (the csp cell).
  async headers() {
    return [{ source: '/csp', headers: [{ key: 'Content-Security-Policy', value: "connect-src 'self'" }] }];
  },
};
if (process.env.MATRIX_OUTPUT === 'standalone') config.output = 'standalone';
if (process.env.MATRIX_EXTERNAL === '1') config.serverExternalPackages = ['@getargus/node'];

export default withArgus(config);
