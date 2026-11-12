import { cleanup } from '@testing-library/react';
import { afterEach, beforeEach } from 'vitest';
import { onUnauthorized, setCsrfToken, setTransport } from '../api/client';
import { mockFetch, resetMock } from '../mock/handler';

// Every test talks to the in-memory mock server unless it installs its own transport.
beforeEach(() => {
  resetMock();
  setTransport(mockFetch);
  setCsrfToken(null);
  onUnauthorized(null);
});

afterEach(() => {
  cleanup();
});
