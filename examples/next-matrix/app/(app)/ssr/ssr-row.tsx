'use client';
import { ssrOnlyRow } from '../../../lib/client-sites';

export function SsrRow() {
  return <p id="ssr-row">{ssrOnlyRow()}</p>;
}
