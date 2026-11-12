import { initClient, onRouterTransitionStart as argusTransition } from '@getargus/browser/next';

// No DSN here: it comes from the <meta name="argus-dsn"> tag app/layout.tsx renders from
// ARGUS_BROWSER_DSN at request time (environment from ARGUS_ENVIRONMENT the same way).
// No artifact set id either: initClient() takes the one withArgus compiled into this build.
initClient({ release: 'next-trpc@1.0.0' });

export const onRouterTransitionStart = argusTransition;
