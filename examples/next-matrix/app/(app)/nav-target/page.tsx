'use client';
import { useEffect, useState } from 'react';
import { failAfterNavigation } from '../../../lib/client-sites';

// Reached by a client-side navigation from /: fails once it is on screen (never on the server).
export default function Page() {
  const [fail, setFail] = useState(false);
  useEffect(() => setFail(true), []);
  if (fail) failAfterNavigation();
  return <p>navigation target</p>;
}
