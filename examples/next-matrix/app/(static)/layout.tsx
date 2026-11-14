import { argusMetaTags } from '@getargus/node/next';

// A second root layout, left static: its pages are prerendered by `next build`, so these tags hold
// the BUILD machine's ARGUS_BROWSER_DSN (none in the matrix), not the running server's. The matrix
// asserts that the browser SDK then says why it is off (`no_dsn`) instead of silently sending nothing.
export default function StaticLayout({ children }: { children: React.ReactNode }) {
  return (
    <html lang="en">
      <head>
        {argusMetaTags().map((m) => (
          <meta key={m.name} name={m.name} content={m.content} />
        ))}
      </head>
      <body>{children}</body>
    </html>
  );
}
