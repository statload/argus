import { argusMetaTags } from '@getargus/node/next';
import { LayoutProbe } from './layout-probe';

// Rendered per request, so ARGUS_BROWSER_DSN / ARGUS_ENVIRONMENT / ARGUS_RELEASE are read at
// runtime: one build runs against any Argus. (The (static) group shows the other case.)
export const dynamic = 'force-dynamic';

export default function RootLayout({ children }: { children: React.ReactNode }) {
  return (
    <html lang="en">
      <head>
        {argusMetaTags().map((m) => (
          <meta key={m.name} name={m.name} content={m.content} />
        ))}
      </head>
      <body>
        <LayoutProbe />
        {children}
      </body>
    </html>
  );
}
