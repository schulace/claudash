// The lock a run waits for or holds, next to its status.
import type { RunLock } from "../gen/RunLock";
import { lockText } from "../lib/locks";
import { Since } from "./bits";

/** Waiting: pink, like the `queued` badge. Holding: a quiet chip. */
const LOCK_CLASS: Record<"waiting" | "holding", string> = {
  waiting: "border-pink/60 bg-pink/15 text-text",
  holding: "border-surface2 bg-surface0 text-subtext1",
};

/** "🔒 waiting for gpu0 · next in line · 12m" or "🔒 holds gpu0 · 23m". */
export function LockNote({ lock }: { lock: RunLock | null }) {
  if (!lock) return null;
  const kind = lock.holding ? "holding" : "waiting";
  return (
    <span
      className={`inline-flex w-fit max-w-full shrink-0 items-center gap-1 rounded border px-1.5 text-xs ${LOCK_CLASS[kind]}`}
      data-tip={
        lock.holding
          ? `holds the lock on ${lock.resource}`
          : `can't start until ${lock.resource} is free`
      }
    >
      <span aria-hidden>🔒</span>
      {lockText(lock)} · <Since ts={lock.since} />
    </span>
  );
}
