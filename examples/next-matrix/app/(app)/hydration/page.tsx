import { Mismatch } from './mismatch';

// The server and the browser render different text: React reports a hydration error.
export default function Page() {
  return (
    <main>
      <h1>hydration</h1>
      <Mismatch />
    </main>
  );
}
