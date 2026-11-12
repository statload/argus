import { argusMetaTags } from '@getargus/node/next';

// The browser DSN is decided per deployment, not per build: the layout must render per request
// for ARGUS_BROWSER_DSN to be read at runtime (a prerendered page would freeze the build's value).
export const dynamic = 'force-dynamic';

export default function RootLayout({ children }: { children: React.ReactNode }) {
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
