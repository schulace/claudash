// A run's lock, as the overview and run page show it.
import type { LockScope } from "../gen/LockScope";
import type { ResourceView } from "../gen/ResourceView";
import type { RunLock } from "../gen/RunLock";
import { assertNever } from "./exhaustive";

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

/** Identity of a resource: the same name on another machine is its own. */
export function resourceKey(r: ResourceView): string {
  switch (r.scope.scope) {
    case "machine":
      return `${r.name}@${r.scope.host}`;
    case "global":
      return r.name;
    default:
      return assertNever(r.scope);
  }
}

/** The scope badge on a resource card: `@host` or "global". */
export function scopeText(scope: LockScope): string {
  switch (scope.scope) {
    case "machine":
      return `@${scope.host}`;
    case "global":
      return "global";
    default:
      return assertNever(scope);
  }
}
