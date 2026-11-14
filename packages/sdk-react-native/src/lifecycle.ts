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
 * dialogs) and is not treated as background. Subscribed only while something listens: a disabled
 * SDK, or one whose consent is withheld, has no AppState listener.
 */
export class AppStateTracker {
  /** Event emitters run first so that `app.background` is part of the flush it triggers. */
  private readonly early_ = new Set<Listener>();
  private readonly listeners = new Set<Listener>();
  private subscription: { remove(): void } | void = undefined;
  private state: 'foreground' | 'background' = 'foreground';

  constructor(private readonly appState: AppStateLike) {
    this.read();
  }

  private read(): void {
    this.state = this.appState.currentState === 'background' ? 'background' : 'foreground';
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

  private add(set: Set<Listener>, listener: Listener): Unsubscribe {
    set.add(listener);
    if (!this.subscription) {
      this.read();
      this.subscription = this.appState.addEventListener('change', (next) => this.onChange(next)) ?? { remove() {} };
    }
    return () => {
      set.delete(listener);
      if (this.listeners.size + this.early_.size === 0) this.unsubscribe();
    };
  }

  private unsubscribe(): void {
    try {
      (this.subscription as { remove?: () => void } | undefined)?.remove?.();
    } catch {
      /* ignore */
    }
    this.subscription = undefined;
  }

  on(listener: Listener): Unsubscribe {
    return this.add(this.listeners, listener);
  }

  /** Like `on`, but runs before the delivery engine's flush: for collectors whose report must be part of it. */
  early(listener: Listener): Unsubscribe {
    return this.add(this.early_, listener);
  }

  current(): 'foreground' | 'background' {
    if (!this.subscription) this.read();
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
    this.unsubscribe();
  }
}
