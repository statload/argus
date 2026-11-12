/**
 * React error boundary for React Native. Same behaviour as `@argus-sdk/browser/react`, without
 * any DOM dependency. Written with plain class components so no JSX toolchain is needed.
 */
import { getClient, type CaptureOptions } from '@argus-sdk/core';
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
 * reaches the `ErrorUtils` global handler, the shared capture mark makes it ONE event.
 */
export class ArgusErrorBoundary extends Component<ArgusErrorBoundaryProps, State> {
  override state: State = { error: undefined, hasError: false, captureId: undefined };

  static getDerivedStateFromError(error: unknown): Partial<State> {
    return { error, hasError: true };
  }

  override componentDidCatch(error: unknown, info: ErrorInfo): void {
    let captureId: string | undefined;
    try {
      const opts: CaptureOptions = { mechanism: 'error_boundary', handled: true };
      if (info && typeof info.componentStack === 'string') opts.componentStack = info.componentStack;
      if (this.props.attributes) opts.attributes = this.props.attributes;
      captureId = getClient()?.captureException(error, opts);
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
