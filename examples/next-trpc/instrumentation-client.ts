import { initClient, onRouterTransitionStart as argusTransition } from '@argus-sdk/browser/next';

initClient({
  dsn: process.env.NEXT_PUBLIC_ARGUS_DSN!,
  release: 'next-trpc@1.0.0',
  environment: 'e2e',
  artifactSetId: process.env.NEXT_PUBLIC_ARGUS_ARTIFACT_SET_ID,
});

export const onRouterTransitionStart = argusTransition;
