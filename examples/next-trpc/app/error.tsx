'use client';
import { useEffect } from 'react';
import { captureNextError } from '@argus-sdk/browser/next';

export default function ErrorPage({ error }: { error: Error & { digest?: string } }) {
  useEffect(() => {
    captureNextError(error, 'error');
  }, [error]);
  return <p id="error-boundary">error boundary: {error.digest ?? error.message}</p>;
}
