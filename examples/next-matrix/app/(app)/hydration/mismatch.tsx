'use client';

export function Mismatch() {
  return <p id="mismatch">{typeof window === 'undefined' ? 'rendered by the server' : 'rendered by the browser'}</p>;
}
