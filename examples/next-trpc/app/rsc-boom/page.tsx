import { loadListing } from '../../server/listing';

export const dynamic = 'force-dynamic';

export default async function Page() {
  const listing = await loadListing('L-404');
  return <p>{listing.title}</p>;
}
