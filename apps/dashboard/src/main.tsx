import '@fontsource-variable/schibsted-grotesk/wght.css';
import '@fontsource-variable/jetbrains-mono/wght.css';
import './styles.css';
import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { BrowserRouter } from 'react-router';
import { Root } from './App';
import { setTransport } from './api';
import { IS_MOCK } from './env';

async function start(): Promise<void> {
  // Mock mode is opt-in at build/dev time; the fixtures are a separate chunk that a normal
  // build never loads.
  if (IS_MOCK) {
    const { mockFetch, resetMock } = await import('./mock/handler');
    // `?mock-logged-out` starts the fixture server without a session, to work on the login screen;
    // `?mock-viewer` logs in with a read-only role; `?mock-no-smtp` is a server without e-mail.
    const flags = new URLSearchParams(window.location.search);
    resetMock({ loggedIn: !flags.has('mock-logged-out'), canWrite: !flags.has('mock-viewer'), emailEnabled: !flags.has('mock-no-smtp') });
    setTransport(mockFetch);
  }
  createRoot(document.getElementById('root')!).render(
    <StrictMode>
      <BrowserRouter>
        <Root />
      </BrowserRouter>
    </StrictMode>,
  );
}

void start();
