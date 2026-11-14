import { headers } from 'next/headers';
import { readEdgeLocale } from '../../../lib/server-sites';

// A server component rendered by the Edge runtime that fails.
export const runtime = 'edge';

export default async function Page() {
  const locale = readEdgeLocale((await headers()).get('x-matrix-locale'));
  return <p>{locale}</p>;
}
