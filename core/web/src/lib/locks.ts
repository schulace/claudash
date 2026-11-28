// A run's lock, as the overview and run page show it.
import type { RunLock } from "../gen/RunLock";

/** Where it is in the queue: "next in line", "#3 in line". */
function placeText(position: number | null): string {
  if (position === null) return "";
  return position === 1 ? " · next in line" : ` · #${position} in line`;
}

/** "waiting for gpu0 · next in line" or "holds gpu0". */
export function lockText(l: RunLock): string {
  return l.holding
    ? `holds ${l.resource}`
    : `waiting for ${l.resource}${placeText(l.position)}`;
}
