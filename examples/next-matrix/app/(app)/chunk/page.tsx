'use client';
import { useState } from 'react';

// The panel's code is a separate chunk, loaded on click. The matrix makes that request fail.
export default function Page() {
  const [text, setText] = useState('panel not loaded');
  return (
    <main>
      <button
        id="load-panel"
        onClick={() => {
          void import('../../../lib/lazy-panel').then((m) => setText(m.panelText()));
        }}
      >
        load panel
      </button>
      <p id="panel">{text}</p>
    </main>
  );
}
