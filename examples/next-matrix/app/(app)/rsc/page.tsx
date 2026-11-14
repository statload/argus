import { loadRecord } from '../../../lib/server-sites';

// A server component that fails while rendering (RSC).
export default async function Page() {
  const record = await loadRecord('R-404');
  return <p>{record.title}</p>;
}
