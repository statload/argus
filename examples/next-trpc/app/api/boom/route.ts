import { chargeFee } from '../../../server/fees';

export const dynamic = 'force-dynamic';

export async function GET() {
  const fee = chargeFee(-1);
  return Response.json({ fee });
}
