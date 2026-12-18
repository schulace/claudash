// A value remembered per browser in localStorage (not for secrets), that
// components can subscribe to. Without storage (private mode, tests) it
// still works for the life of the page.
import { useSyncExternalStore } from "react";

export interface Stored<T> {
  get: () => T;
  set: (v: T) => void;
  /** The current value; re-renders when it changes. */
  use: () => T;
}

/** `encode` returning null removes the key (back to the default). */
export function stored<T>(
  key: string,
  decode: (raw: string | null) => T,
  encode: (v: T) => string | null,
): Stored<T> {
  const read = (): string | null => {
    try {
      return localStorage.getItem(key);
    } catch {
      return null;
    }
  };
  let current = decode(typeof window === "undefined" ? null : read());
  const listeners = new Set<() => void>();
  const subscribe = (fn: () => void) => {
    listeners.add(fn);
    return () => listeners.delete(fn);
  };
  return {
    get: () => current,
    set(v) {
      current = v;
      const raw = encode(v);
      try {
        if (raw === null) localStorage.removeItem(key);
        else localStorage.setItem(key, raw);
      } catch {
        /* private mode etc.: just don't remember */
      }
      listeners.forEach((fn) => fn());
    },
    use: () => useSyncExternalStore(subscribe, () => current),
  };
}
