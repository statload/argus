export async function register() {
  if (process.env.NEXT_RUNTIME === 'nodejs') {
    const { register } = await import('@getargus/node/next');
    // No artifactSetId: register() takes the server set id withArgus compiled into this build.
    register({ dsn: process.env.ARGUS_DSN!, release: 'next-trpc@1.0.0', environment: 'e2e' });
    // Every statement the `pg` driver runs becomes a span under the request it ran in.
    const { instrumentPg } = await import('@getargus/node/pg');
    instrumentPg((await import('pg')).default);
  } else if (process.env.NEXT_RUNTIME === 'edge') {
    const { register } = await import('@getargus/node/next-edge');
    register({ dsn: process.env.ARGUS_DSN!, release: 'next-trpc@1.0.0', environment: 'e2e' });
  }
}

export const onRequestError = async (...args: unknown[]) => {
  if (process.env.NEXT_RUNTIME === 'nodejs') {
    const { onRequestError } = await import('@getargus/node/next');
    return (onRequestError as (...a: unknown[]) => Promise<void>)(...args);
  }
  if (process.env.NEXT_RUNTIME === 'edge') {
    const { onRequestError } = await import('@getargus/node/next-edge');
    return (onRequestError as (...a: unknown[]) => Promise<void>)(...args);
  }
};
