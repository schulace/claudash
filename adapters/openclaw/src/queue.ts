// Delivery to the relay daemon's NDJSON ingest: ordered, batched,
// fire-and-forget. Nothing here throws or blocks a hook: `post` only queues
// and kicks a flush. While the daemon is down the backlog is kept (capped)
// and retried with backoff; a 400 means every line was rejected, so those
// lines are dropped rather than retried forever.

import { randomUUID } from "node:crypto";

export type Json = Record<string, unknown>;

export type QueueOptions = {
  url: string;
  fetch?: (
    url: string,
    init: RequestInit,
  ) => Promise<{ ok: boolean; status: number }>;
  now?: () => number;
  setTimer?: (fn: () => void, ms: number) => void;
  maxBacklog?: number;
  batch?: number;
  /** First retry delay; doubles up to `maxBackoffMs`. */
  backoffMs?: number;
  maxBackoffMs?: number;
  timeoutMs?: number;
  id?: () => string;
};

export class IngestQueue {
  private lines: string[] = [];
  private sending = false;
  private downUntil = 0;
  private backoff: number;
  private timerSet = false;
  readonly opts: Required<QueueOptions>;
  dropped = 0;

  constructor(opts: QueueOptions) {
    this.opts = {
      fetch: (u, i) => fetch(u, i),
      now: () => Date.now(),
      setTimer: (fn, ms) => {
        const t = setTimeout(fn, ms);
        (t as { unref?: () => void }).unref?.();
      },
      maxBacklog: 2000,
      batch: 200,
      backoffMs: 1000,
      maxBackoffMs: 30_000,
      timeoutMs: 2000,
      id: randomUUID,
      ...opts,
    };
    this.backoff = this.opts.backoffMs;
  }

  get length(): number {
    return this.lines.length;
  }

  /** Queues messages (each gets an id and ts) and starts sending. Never throws. */
  post(msgs: Json[]): void {
    try {
      const ts = new Date(this.opts.now()).toISOString();
      for (const m of msgs)
        this.lines.push(JSON.stringify({ id: this.opts.id(), ts, ...m }));
      if (this.lines.length > this.opts.maxBacklog) {
        const over = this.lines.length - this.opts.maxBacklog;
        this.lines.splice(0, over);
        this.dropped += over;
      }
      void this.flush();
    } catch {
      // a message that can't be serialised is dropped
    }
  }

  async flush(): Promise<void> {
    if (this.sending || this.lines.length === 0) return;
    const wait = this.downUntil - this.opts.now();
    if (wait > 0) {
      if (!this.timerSet) {
        this.timerSet = true;
        this.opts.setTimer(() => {
          this.timerSet = false;
          void this.flush();
        }, wait + 10);
      }
      return;
    }
    this.sending = true;
    const batch = this.lines.slice(0, this.opts.batch);
    try {
      const res = await this.opts.fetch(this.opts.url, {
        method: "POST",
        headers: { "content-type": "application/x-ndjson" },
        body: `${batch.join("\n")}\n`,
        signal: AbortSignal.timeout(this.opts.timeoutMs),
      });
      if (res.ok || res.status === 400) {
        this.lines.splice(0, batch.length);
        if (!res.ok) this.dropped += batch.length;
        this.backoff = this.opts.backoffMs;
      } else this.down();
    } catch {
      this.down(); // daemon not there: keep the backlog
    } finally {
      this.sending = false;
    }
    if (this.lines.length > 0) void this.flush();
  }

  private down(): void {
    this.downUntil = this.opts.now() + this.backoff;
    this.backoff = Math.min(this.backoff * 2, this.opts.maxBackoffMs);
  }

  /** Tries to send everything within `ms` (shutdown). */
  async drain(ms: number): Promise<void> {
    const end = this.opts.now() + ms;
    this.downUntil = 0;
    // Sequential flush batches: each must finish before the next (the
    // backoff state changes between them), so awaiting in the loop is right.
    /* eslint-disable eslint/no-await-in-loop */
    while (this.lines.length > 0 && this.opts.now() < end) {
      await this.flush();
      if (this.lines.length > 0) await new Promise((r) => setTimeout(r, 50));
      if (this.downUntil > this.opts.now()) this.downUntil = 0;
    }
    /* eslint-enable eslint/no-await-in-loop */
  }
}
