import { Suspense } from 'react';
import { loadLateSection } from '../../../lib/server-sites';

async function LateSection() {
  const text = await loadLateSection();
  return <p>{text}</p>;
}

// The shell is streamed first; the section inside Suspense fails after it was sent.
export default function Page() {
  return (
    <main>
      <h1 id="stream-shell">stream shell</h1>
      <Suspense fallback={<p>loading late section</p>}>
        <LateSection />
      </Suspense>
    </main>
  );
}
