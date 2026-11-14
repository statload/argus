'use client';
import { useEffect, useState } from 'react';
import { failInRootLayout } from '../../lib/client-sites';

/** Part of the root layout: on /global-boom it fails after hydration, which only global-error.tsx can catch. */
export function LayoutProbe() {
  const [fail, setFail] = useState(false);
  useEffect(() => {
    if (window.location.pathname === '/global-boom') setFail(true);
  }, []);
  if (fail) failInRootLayout();
  return null;
}
