export async function register() {
  if (process.env.NEXT_RUNTIME === 'nodejs') {
    const { register } = await import('@getargus/node/next');
    // No artifactSetId: register() takes the server set id withArgus compiled into this build.
    register({ dsn: process.env.ARGUS_DSN!, release: 'next-trpc@1.0.0', environment: 'e2e' });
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
};
