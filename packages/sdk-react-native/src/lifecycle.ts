/** AppState → core `Lifecycle` adapter and `app.foreground` / `app.background` events. */
import type { ArgusClient, Lifecycle, Unsubscribe } from '@getargus/core';

/** React Native's `AppState` (structural). */
export interface AppStateLike {
  currentState?: string | null;
  addEventListener(type: 'change', listener: (state: string) => void): { remove(): void } | void;
}

type Listener = (state: 'foreground' | 'background') => void;

/**
 * One AppState subscription shared by the delivery engine (flush on background, resume on
 * foreground) and the lifecycle events. iOS `inactive` is transient (app switcher, system
 * dialogs) and is not treated as background.
 */
export class AppStateTracker {
  /** Event emitters run first so that `app.background` is part of the flush it triggers. */
  private readonly early_ = new Set<Listener>();
  private readonly listeners = new Set<Listener>();
  private subscription: { remove(): void } | void = undefined;
  private state: 'foreground' | 'background';

  constructor(appState: AppStateLike) {
    this.state = appState.currentState === 'background' ? 'background' : 'foreground';
    this.subscription = appState.addEventListener('change', (next) => this.onChange(next));
  }

  private onChange(next: string): void {
    const mapped = next === 'active' ? 'foreground' : next === 'background' ? 'background' : undefined;
    if (!mapped || mapped === this.state) return;
    this.state = mapped;
    for (const l of [...this.early_, ...this.listeners]) {
      try {
        l(mapped);
      } catch {
        /* a listener must not break the others */
      }
    }
  }

  on(listener: Listener): Unsubscribe {
    this.listeners.add(listener);
    return () => void this.listeners.delete(listener);
  }

  /** Like `on`, but runs before the delivery engine's flush: for collectors whose report must be part of it. */
  early(listener: Listener): Unsubscribe {
    this.early_.add(listener);
    return () => void this.early_.delete(listener);
  }

  current(): 'foreground' | 'background' {
    return this.state;
  }

  /** For the delivery engine: best-effort flush when backgrounding, resume when foregrounding. */
  lifecycle(): Lifecycle {
    return {
      onBackground: (cb) => this.on((s) => s === 'background' && cb()),
      onForeground: (cb) => this.on((s) => s === 'foreground' && cb()),
    };
  }

  /** Emits `app.foreground` / `app.background`. */
  emitTo(client: ArgusClient): Unsubscribe {
    const listener: Listener = (s) => {
      client.emit({ kind: 'lifecycle', name: s === 'background' ? 'app.background' : 'app.foreground', level: 'info' });
    };
    return this.early(listener);
  }

  dispose(): void {
    this.listeners.clear();
    this.early_.clear();
    try {
      (this.subscription as { remove?: () => void } | undefined)?.remove?.();
    } catch {
      /* ignore */
    }
    this.subscription = undefined;
  }
}
