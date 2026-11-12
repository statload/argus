import { initClient, onRouterTransitionStart as argusTransition } from '@getargus/browser/next';

// No DSN here: it comes from the <meta name="argus-dsn"> tag app/layout.tsx renders from
// ARGUS_BROWSER_DSN at request time (environment from ARGUS_ENVIRONMENT the same way).
initClient({
  release: 'next-trpc@1.0.0',
  artifactSetId: process.env.NEXT_PUBLIC_ARGUS_ARTIFACT_SET_ID,
});

export const onRouterTransitionStart = argusTransition;
