// Runs async jobs one after the other per key, so a run's inbox
// registrations can't reorder (a late "register" must not overtake the
// "unregister" of a finished run). A job still waiting when a newer one for
// the same key arrives is skipped: the last one decides the final state, so
// a slow daemon never builds a queue.

export class Serial {
  private tails = new Map<string, Promise<void>>();
  private latest = new Map<string, number>();
  private seq = 0;

  run(key: string, job: () => Promise<void>): Promise<void> {
    const mine = ++this.seq;
    this.latest.set(key, mine);
    const next: Promise<void> = (this.tails.get(key) ?? Promise.resolve())
      .then(() => (this.latest.get(key) === mine ? job() : undefined))
      .catch(() => {})
      .then(() => {
        if (this.tails.get(key) === next) {
          this.tails.delete(key);
          this.latest.delete(key);
        }
      });
    this.tails.set(key, next);
    return next;
  }
}
