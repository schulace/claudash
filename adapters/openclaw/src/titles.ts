// Which sessions already have a title on the dashboard, kept across gateway
// restarts. Without it a session the adapter first sees mid-life (after a
// restart, or once the idle sweep dropped it) could only be named by its
// first prompt, which is long gone, and would stay untitled; with it, the
// next prompt names it, and a title set earlier (first prompt, subagent
// label, `claudash relay describe --title`) is never overwritten.

import { mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";

export type TitleMemory = {
  has(key: string): boolean;
  add(key: string): void;
  delete(key: string): void;
};

export const MAX_TITLED = 1000;

/** In memory only (tests, or no state dir). */
export class MemoryTitles implements TitleMemory {
  protected keys = new Set<string>();
  constructor(protected max = MAX_TITLED) {}
  has(key: string): boolean {
    return this.keys.has(key);
  }
  add(key: string): void {
    if (this.keys.has(key)) return;
    this.keys.add(key);
    while (this.keys.size > this.max) this.keys.delete(this.keys.values().next().value as string);
    this.changed();
  }
  delete(key: string): void {
    if (this.keys.delete(key)) this.changed();
  }
  protected changed(): void {}
}

/** A JSON array of keys in `path`, oldest first, rewritten (atomically) on each change. Never throws. */
export class FileTitles extends MemoryTitles {
  constructor(
    private path: string,
    max = MAX_TITLED,
  ) {
    super(max);
    try {
      const v = JSON.parse(readFileSync(path, "utf8"));
      if (Array.isArray(v)) for (const k of v.slice(-max)) if (typeof k === "string") this.keys.add(k);
    } catch {
      // none yet, or unreadable: start empty
    }
  }
  protected changed(): void {
    try {
      mkdirSync(dirname(this.path), { recursive: true });
      const tmp = `${this.path}.tmp${process.pid}`;
      writeFileSync(tmp, JSON.stringify([...this.keys]));
      renameSync(tmp, this.path);
    } catch {
      // a lost write only means one session may be renamed by a later prompt
    }
  }
}
