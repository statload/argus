import { SsrRow } from './ssr-row';

// A client component whose server-side render (SSR) fails; the browser then renders it itself.
export default function Page() {
  return (
    <main>
      <h1>ssr</h1>
      <SsrRow />
    </main>
  );
}
