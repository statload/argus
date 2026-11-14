'use client';
import { useEffect } from 'react';
import { captureNextError } from '@getargus/browser/next';

export default function GlobalError({ error }: { error: Error & { digest?: string } }) {
  useEffect(() => {
    captureNextError(error, 'global-error');
  }, [error]);
  return (
    <html lang="en">
      <body>
        <p id="global-error">global error: {error.digest ? `digest ${error.digest}` : error.message}</p>
      </body>
    </html>
  );
}
