export const dynamic = 'force-dynamic';

// What the page's own requests get back: the "does not change the app" cells compare it with the SDK on and off.
export async function POST(request: Request) {
  const body = await request.text();
  return new Response(JSON.stringify({ body }), { status: 201, headers: { 'content-type': 'application/json', 'x-echo': 'matrix' } });
}
