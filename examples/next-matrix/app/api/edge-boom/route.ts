import { readEdgeRegion } from '../../../lib/server-sites';

export const runtime = 'edge';

export async function GET(request: Request) {
  return Response.json({ region: readEdgeRegion(request.headers.get('x-matrix-region')) });
}
