/** Files `argus-build setup` creates. Each says where it came from and holds no secret. */

export function nextInstrumentation(ts: boolean): string {
  const args = ts ? '...args: unknown[]' : '...args';
  const call = ts ? '(onRequestError as (...a: unknown[]) => Promise<void>)(...args)' : 'onRequestError(...args)';
  return `// Argus server capture (argus-build setup). Next calls register() once per server process.
// DSN, environment and release come from ARGUS_DSN / ARGUS_ENVIRONMENT / ARGUS_RELEASE at runtime;
// the artifact set id is compiled in by withArgus (next.config).
export async function register() {
  if (process.env.NEXT_RUNTIME === 'nodejs') {
    const { register } = await import('@getargus/node/next');
    register();
  } else if (process.env.NEXT_RUNTIME === 'edge') {
    const { register } = await import('@getargus/node/next-edge');
    register({ dsn: process.env.ARGUS_DSN });
  }
}

// Errors of server components, route handlers and server actions, in both runtimes.
export const onRequestError = async (${args}) => {
  if (process.env.NEXT_RUNTIME === 'nodejs') {
    const { onRequestError } = await import('@getargus/node/next');
    return ${call};
  }
  if (process.env.NEXT_RUNTIME === 'edge') {
    const { onRequestError } = await import('@getargus/node/next-edge');
    return ${call};
  }
};
`;
}

export function nextInstrumentationClient(runtimeDsn: boolean): string {
  return `// Argus browser capture (argus-build setup); Next loads this file before the app hydrates.
import { initClient } from '@getargus/browser/next';

// DSN: ${runtimeDsn ? 'the <meta name="argus-dsn"> the root layout renders from ARGUS_BROWSER_DSN at request time,\n// else NEXT_PUBLIC_ARGUS_DSN (inlined at build time)' : 'NEXT_PUBLIC_ARGUS_DSN (inlined at build time)'}. The artifact set id is compiled in by withArgus.
initClient();

export { onRouterTransitionStart } from '@getargus/browser/next';
`;
}

export function nextConfigFile(): string {
  return `import { withArgus } from '@getargus/build-tools/next';

// withArgus compiles the build's artifact set ids into the bundles and, when ARGUS_URL and
// ARGUS_UPLOAD_KEY are set where \`next build\` runs, uploads the source maps at the end of the build.
export default withArgus({});
`;
}

export function nodeInit(module: 'esm' | 'cjs'): string {
  const load = module === 'esm' ? "import { init } from '@getargus/node';" : "const { init } = require('@getargus/node');";
  return `// Argus (argus-build setup): imported first by every entry point, so capture is installed before
// anything else runs. Reads ARGUS_DSN, ARGUS_ENVIRONMENT (else NODE_ENV) and ARGUS_RELEASE;
// without ARGUS_DSN the SDK is disabled and every call is a no-op.
${load}

init();
`;
}

export function reactNativeInit(): string {
  return `// Argus (argus-build setup): imported first by the root layout, so the global error handler and
// the rejection tracker are installed before the app's own modules run.
import { init } from '@getargus/react-native';

// EXPO_PUBLIC_* is inlined at bundle time. The DSN (ingest key) is public by design; upload and
// read keys never belong in the app. The artifact set id comes from metro.config (withArgus).
export const argus = init({
  dsn: process.env.EXPO_PUBLIC_ARGUS_DSN,
  environment: __DEV__ ? 'development' : 'production',
});
`;
}

export function metroConfigFile(): string {
  return `// Expo's default Metro config, plus Argus: withArgus compiles the build's artifact set id
// (ARGUS_ARTIFACT_SET_ID_IOS / _ANDROID, or ARGUS_ARTIFACT_SET_ID) into the bundle.
const { getDefaultConfig } = require('expo/metro-config');
const { withArgus } = require('@getargus/build-tools/metro');

module.exports = withArgus(getDefaultConfig(__dirname));
`;
}

/** Marker comments `argus-build verify` looks for to know the expected source line. */
export const VERIFY_MARKERS = { server: 'argus-verify:server', browser: 'argus-verify:browser' } as const;

export function verifyRoute(ts: boolean): string {
  return `// Argus setup check (argus-build setup --with-verify-route). Answers 404 unless the server runs with
// ARGUS_VERIFY=1; \`argus-build verify\` calls it to produce one server error it can look up.
// Remove it with \`argus-build setup --undo\` or by deleting this directory.
export const dynamic = 'force-dynamic';

export function GET(request${ts ? ': Request' : ''}) {
  if (process.env.ARGUS_VERIFY !== '1') return new Response('Not found', { status: 404 });
  const nonce = (new URL(request.url).searchParams.get('nonce') ?? 'none').replace(/[^A-Za-z0-9-]/g, '').slice(0, 40);
  throw new Error(\`Argus verification error (server) \${nonce}\`); // ${VERIFY_MARKERS.server}
}
`;
}

export function verifyPage(): string {
  return `// Argus setup check (argus-build setup --with-verify-route): 404 unless ARGUS_VERIFY=1.
import { notFound } from 'next/navigation';
import { VerifyClient } from './verify-client';

export const dynamic = 'force-dynamic';

export default function ArgusVerifyPage() {
  if (process.env.ARGUS_VERIFY !== '1') notFound();
  return <VerifyClient />;
}
`;
}

export function verifyClient(): string {
  return `'use client';
// Argus setup check: calls the server check route, then fails in the browser with the response as
// the cause, so the browser error is linked to the server request that failed.
import { useEffect, useState } from 'react';

export function VerifyClient() {
  const [state, setState] = useState('calling the server check');
  useEffect(() => {
    const nonce = new URLSearchParams(window.location.search).get('nonce') ?? 'none';
    void fetch(\`/api/argus-verify?nonce=\${encodeURIComponent(nonce)}\`).then((res) => {
      setState(\`server answered \${res.status}\`);
      setTimeout(() => {
        throw new Error(\`Argus verification error (browser) \${nonce}\`, { cause: res }); // ${VERIFY_MARKERS.browser}
      }, 0);
    });
  }, []);
  return <p id="argus-verify">{state}</p>;
}
`;
}

export function flowSnippet(procedure: string): string {
  const name = procedure.replace(/[^A-Za-z0-9.]/g, '_');
  return `import { startOperation } from '@getargus/node';
// inside the ${procedure} procedure:
const op = startOperation('${name}', {}, { critical: true });
try {
  const result = await doTheWork();
  op.succeed();
  return result;
} catch (err) {
  op.fail('error', err);
  throw err;
}`;
}
