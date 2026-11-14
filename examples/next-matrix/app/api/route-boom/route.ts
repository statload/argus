import { quoteFee } from '../../../lib/server-sites';

export const dynamic = 'force-dynamic';

export async function GET() {
  return Response.json({ fee: quoteFee(-1) });
}
