import { useEffect, useRef } from "react";
import { useWatch } from "../api/hooks";
import { runPath } from "./bits";

const KEY = "claudash.notify";

export function notifyEnabled(): boolean {
  try {
    return localStorage.getItem(KEY) === "1";
  } catch {
    return false;
  }
}

export function setNotifyEnabled(on: boolean): void {
  try {
    if (on) localStorage.setItem(KEY, "1");
    else localStorage.removeItem(KEY);
  } catch {
    /* not remembered */
  }
}

/** Browser notifications for alerts that start firing while the tab is open. */
export function Notifier() {
  const w = useWatch({ q: "alerts", open_only: true });
  const seen = useRef<Set<number> | null>(null);
  useEffect(() => {
    const alerts = w.data?.alerts;
    if (!alerts) return;
    // Only alerts whose rule has a `browser` channel raise a notification.
    const firing = alerts.filter((a) => a.state === "firing" && a.browser);
    if (seen.current === null) {
      seen.current = new Set(firing.map((a) => a.id)); // don't notify for what was already firing
      return;
    }
    const known = seen.current;
    const fresh = firing.filter((a) => !known.has(a.id));
    fresh.forEach((a) => known.add(a.id));
    const allowed =
      notifyEnabled() &&
      typeof Notification !== "undefined" &&
      Notification.permission === "granted";
    if (!allowed) return;
    fresh.forEach((a) => {
      try {
        const n = new Notification(a.rule, {
          body: `${a.run}: ${a.message}`,
          tag: `claudash-alert-${a.id}`,
        });
        n.onclick = () => {
          window.focus();
          location.assign(runPath(a.run));
        };
      } catch {
        /* some mobile browsers only allow notifications from a service worker */
      }
    });
  }, [w.data]);
  return null;
}
