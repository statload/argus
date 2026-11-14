'use client';
import { useEffect } from 'react';
import { captureNextError } from '@getargus/browser/next';

export default function ErrorPage({ error }: { error: Error & { digest?: string } }) {
  useEffect(() => {
    captureNextError(error, 'error');
  }, [error]);
  return <p id="error-boundary">error boundary: {error.digest ? `digest ${error.digest}` : error.message}</p>;
}
