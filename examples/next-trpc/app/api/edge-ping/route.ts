// The app's only Edge function: makes Next compile the Edge instrumentation bundle, where the
// e2e checks that the build's artifact set id was inlined into @getargus/node/next-edge.
export const runtime = 'edge';

export function GET() {
  return Response.json({ ok: true, runtime: 'edge' });
}
