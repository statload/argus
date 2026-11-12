import { useCallback, useEffect, useRef, useState, type DependencyList } from 'react';
import { ApiError } from '../api/client';
import type { Envelope } from '../api/types';

export interface QueryState<T> {
  data: T | null;
  error: ApiError | null;
  loading: boolean;
  reload: () => void;
}

function toApiError(e: unknown): ApiError {
  if (e instanceof ApiError) return e;
  return new ApiError(0, 'client_error', e instanceof Error ? e.message : 'Unexpected error');
}

function isAbort(e: unknown): boolean {
  return typeof e === 'object' && e !== null && (e as { name?: unknown }).name === 'AbortError';
}

/** Runs `fn` when `deps` change; aborts the previous call. Pass `null` deps element changes freely. */
export function useQuery<T>(fn: (signal: AbortSignal) => Promise<T>, deps: DependencyList, enabled = true): QueryState<T> {
  const [state, setState] = useState<{ data: T | null; error: ApiError | null; loading: boolean }>({ data: null, error: null, loading: enabled });
  const [tick, setTick] = useState(0);
  const fnRef = useRef(fn);
  fnRef.current = fn;

  useEffect(() => {
    if (!enabled) {
      setState({ data: null, error: null, loading: false });
      return;
    }
    const controller = new AbortController();
    setState((s) => ({ data: s.data, error: null, loading: true }));
    fnRef.current(controller.signal).then(
      (data) => {
        if (!controller.signal.aborted) setState({ data, error: null, loading: false });
      },
      (e: unknown) => {
        if (controller.signal.aborted || isAbort(e)) return;
        setState({ data: null, error: toApiError(e), loading: false });
      },
    );
    return () => controller.abort();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [...deps, tick, enabled]);

  const reload = useCallback(() => setTick((t) => t + 1), []);
  return { ...state, reload };
}

export interface PagedState<T> {
  items: T[];
  warnings: string[];
  hasMore: boolean;
  loading: boolean;
  loadingMore: boolean;
  error: ApiError | null;
  loadMore: () => void;
  reload: () => void;
}

/**
 * Cursor pagination over an envelope whose page is produced by `select`. Changing `deps`
 * restarts from the first page; `loadMore` appends the next one.
 */
export function usePaged<T, C, D = T[]>(
  fetchPage: (cursor: string | undefined, signal: AbortSignal) => Promise<Envelope<D, C>>,
  select: (data: D) => T[],
  deps: DependencyList,
): PagedState<T> & { first: Envelope<D, C> | null } {
  const [items, setItems] = useState<T[]>([]);
  const [first, setFirst] = useState<Envelope<D, C> | null>(null);
  const [warnings, setWarnings] = useState<string[]>([]);
  const [cursor, setCursor] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [loadingMore, setLoadingMore] = useState(false);
  const [error, setError] = useState<ApiError | null>(null);
  const [tick, setTick] = useState(0);
  const generation = useRef(0);
  const fetchRef = useRef(fetchPage);
  fetchRef.current = fetchPage;
  const selectRef = useRef(select);
  selectRef.current = select;

  useEffect(() => {
    const controller = new AbortController();
    const gen = ++generation.current;
    setLoading(true);
    setLoadingMore(false);
    setError(null);
    fetchRef.current(undefined, controller.signal).then(
      (env) => {
        if (controller.signal.aborted || gen !== generation.current) return;
        setItems(selectRef.current(env.data));
        setFirst(env);
        setWarnings(env.warnings);
        setCursor(env.next_cursor);
        setLoading(false);
      },
      (e: unknown) => {
        if (controller.signal.aborted || isAbort(e)) return;
        setItems([]);
        setFirst(null);
        setWarnings([]);
        setCursor(null);
        setError(toApiError(e));
        setLoading(false);
      },
    );
    return () => controller.abort();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [...deps, tick]);

  const loadMore = useCallback(() => {
    if (!cursor || loadingMore) return;
    const gen = generation.current;
    setLoadingMore(true);
    fetchRef.current(cursor, new AbortController().signal).then(
      (env) => {
        if (gen !== generation.current) return;
        setItems((prev) => [...prev, ...selectRef.current(env.data)]);
        setWarnings((prev) => [...prev, ...env.warnings.filter((w) => !prev.includes(w))]);
        setCursor(env.next_cursor);
        setLoadingMore(false);
      },
      (e: unknown) => {
        if (gen !== generation.current) return;
        setError(toApiError(e));
        setLoadingMore(false);
      },
    );
  }, [cursor, loadingMore]);

  const reload = useCallback(() => setTick((t) => t + 1), []);

  return {
    items,
    first,
    warnings,
    hasMore: cursor !== null,
    loading,
    loadingMore,
    error,
    loadMore,
    reload,
  };
}
