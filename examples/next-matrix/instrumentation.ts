// The instrumentation `argus-build setup` writes (packages/build-tools/src/setup/templates.ts), with
// the release added: DSN and environment from the server's environment, the artifact set id
// compiled in by withArgus. Both runtimes report request errors.
export async function register() {
  if (process.env.NEXT_RUNTIME === 'nodejs') {
    const { register } = await import('@getargus/node/next');
    register({ release: process.env.ARGUS_RELEASE });
  } else if (process.env.NEXT_RUNTIME === 'edge') {
    const { register } = await import('@getargus/node/next-edge');
    register({ dsn: process.env.ARGUS_DSN, release: process.env.ARGUS_RELEASE });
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
