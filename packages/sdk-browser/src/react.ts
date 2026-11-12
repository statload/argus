/**
 * React error boundary. Exported from `@argus-sdk/browser/react`; `react` is an optional peer.
 * Written with createElement so the package needs no JSX toolchain.
 */
import { captureException } from '@argus-sdk/core';
import { Component, type ErrorInfo, type ReactNode } from 'react';

export interface ArgusErrorBoundaryProps {
  children?: ReactNode;
  /** Rendered instead of the children after an error. A function receives the error and a reset callback. */
  fallback?: ReactNode | ((props: { error: unknown; reset: () => void; captureId: string | undefined }) => ReactNode);
  /** Called after the error was reported. */
  onError?: (error: unknown, info: ErrorInfo, captureId: string | undefined) => void;
  /** Extra attributes for the error event (scrubbed like any attribute). */
  attributes?: Record<string, unknown>;
}

interface State {
  error: unknown;
  hasError: boolean;
  captureId: string | undefined;
}

/**
 * Reports render errors with the (scrubbed) component stack. If the same Error instance also
 * reaches the global `error` listener (React re-throws in development), the shared capture id
 * makes it ONE occurrence.
 */
export class ArgusErrorBoundary extends Component<ArgusErrorBoundaryProps, State> {
  override state: State = { error: undefined, hasError: false, captureId: undefined };

  static getDerivedStateFromError(error: unknown): Partial<State> {
    return { error, hasError: true };
  }

  override componentDidCatch(error: unknown, info: ErrorInfo): void {
    let captureId: string | undefined;
    try {
      const opts: Parameters<typeof captureException>[1] = { mechanism: 'error_boundary', handled: true };
      if (info && typeof info.componentStack === 'string') opts.componentStack = info.componentStack;
      if (this.props.attributes) opts.attributes = this.props.attributes;
      captureId = captureException(error, opts);
    } catch {
      /* telemetry must not break the boundary */
    }
    this.setState({ captureId });
    this.props.onError?.(error, info, captureId);
  }

  reset = (): void => {
    this.setState({ error: undefined, hasError: false, captureId: undefined });
  };

  override render(): ReactNode {
    if (!this.state.hasError) return this.props.children ?? null;
    const { fallback } = this.props;
    if (typeof fallback === 'function') {
      return fallback({ error: this.state.error, reset: this.reset, captureId: this.state.captureId });
    }
    return fallback ?? null;
  }
}
