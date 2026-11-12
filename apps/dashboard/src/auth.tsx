import { createContext, useCallback, useContext, useEffect, useMemo, useState, type ReactNode } from 'react';
import { ApiError, api, onUnauthorized, type Me, type Project } from './api';

type AuthState =
  | { status: 'loading' }
  | { status: 'out' }
  | { status: 'error'; error: ApiError }
  | { status: 'in'; me: Me };

interface AuthValue {
  state: AuthState;
  projects: Project[];
  email: string | null;
  /** The server lets this login change data (any role but viewer). The server still decides per request. */
  canWrite: boolean;
  login: (email: string, password: string) => Promise<void>;
  logout: () => Promise<void>;
  retry: () => void;
}

const AuthContext = createContext<AuthValue | null>(null);

export function AuthProvider({ children }: { children: ReactNode }) {
  const [state, setState] = useState<AuthState>({ status: 'loading' });
  const [tick, setTick] = useState(0);

  useEffect(() => {
    let cancelled = false;
    setState({ status: 'loading' });
    api.me().then(
      (me) => { if (!cancelled) setState({ status: 'in', me }); },
      (e: unknown) => {
        if (cancelled) return;
        const error = e instanceof ApiError ? e : new ApiError(0, 'client_error', 'Unexpected error');
        setState(error.unauthorized ? { status: 'out' } : { status: 'error', error });
      },
    );
    return () => { cancelled = true; };
  }, [tick]);

  // Any 401 from any call means the session is gone: fall back to the login screen.
  useEffect(() => {
    onUnauthorized(() => setState({ status: 'out' }));
    return () => onUnauthorized(null);
  }, []);

  const login = useCallback(async (email: string, password: string) => {
    await api.login(email, password);
    const me = await api.me();
    setState({ status: 'in', me });
  }, []);

  const logout = useCallback(async () => {
    try {
      await api.logout();
    } finally {
      setState({ status: 'out' });
    }
  }, []);

  const value = useMemo<AuthValue>(() => ({
    state,
    projects: state.status === 'in' ? state.me.projects : [],
    email: state.status === 'in' && state.me.kind === 'user' ? state.me.email : null,
    canWrite: state.status === 'in' && state.me.can_write === true,
    login,
    logout,
    retry: () => setTick((t) => t + 1),
  }), [state, login, logout]);

  return <AuthContext.Provider value={value}>{children}</AuthContext.Provider>;
}

export function useAuth(): AuthValue {
  const value = useContext(AuthContext);
  if (!value) throw new Error('useAuth must be used inside AuthProvider');
  return value;
}
