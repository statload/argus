export async function register() {
  if (process.env.NEXT_RUNTIME === 'nodejs') {
    const { register } = await import('@argus-sdk/node/next');
    register({
      dsn: process.env.ARGUS_DSN!,
      release: 'next-trpc@1.0.0',
      environment: 'e2e',
      artifactSetId: process.env.ARGUS_SERVER_ARTIFACT_SET_ID,
    });
  }
}

export const onRequestError = async (...args: unknown[]) => {
  if (process.env.NEXT_RUNTIME === 'nodejs') {
    const { onRequestError } = await import('@argus-sdk/node/next');
    return (onRequestError as (...a: unknown[]) => Promise<void>)(...args);
  }
};
