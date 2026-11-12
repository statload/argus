'use client';
import Link from 'next/link';
import { useParams } from 'next/navigation';
import { useState } from 'react';
import { burn } from '../../client-lib';

// Second route for the Web Vitals check: reached from `/` by a client-side navigation.
export default function Listing() {
  const { id } = useParams<{ id: string }>();
  const [n, setN] = useState(0);
  return (
    <main>
      <h1 id="listing-title">Listing {id}</h1>
      <button id="listing-work" onClick={() => { burn(80); setN(n + 1); }}>work ({n})</button>
      <Link id="to-home" href="/">home</Link>
    </main>
  );
}
