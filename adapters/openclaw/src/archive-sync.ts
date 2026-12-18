// One-way archive sync: a chat archived in OpenClaw is archived on the
// dashboard (the Claude Code adapter does the same for the Claude app).
//
// `pass` compares the session entries' `archivedAt` with what was mirrored. It
// runs when a chat is archived (the internal hook `session:patch`), at the
// gateway's start, and with the 10-minute sweep: OpenClaw's auto-archive
// doesn't promise that hook. Each archive is mirrored once, so a run
// the user takes back out of the dashboard's archive stays out. What was
// mirrored is kept in a file: archives made while the gateway or the
// dashboard was down are caught up, and a restart repeats nothing.

import { execFile } from "node:child_process";
import { mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";
import { isUnreportedKey, runRefFor } from "./naming.ts";
import type { Exec } from "./project.ts";

export type Entry = { sessionKey: string; archivedAt?: number };

export type ArchiveSyncDeps = {
  /** Every session, archived or not. */
  list: () => Promise<Entry[]>;
  /** Archives these runs; throws if any couldn't be, and the next pass sends them again. */
  archive: (runs: string[]) => Promise<void>;
  /** Where to keep what was mirrored. */
  path: string;
};

export class ArchiveSync {
  constructor(private deps: ArchiveSyncDeps) {}

  /** Mirrors the archives made since the last pass. */
  async pass(): Promise<void> {
    const mirrored = this.load();
    const entries = await this.deps.list();
    const archived = entries.filter(
      (e) => e.archivedAt && !isUnreportedKey(e.sessionKey),
    );
    const fresh = archived.filter(
      (e) => e.archivedAt !== mirrored[e.sessionKey],
    );
    if (fresh.length > 0)
      await this.deps.archive(fresh.map((e) => runRefFor(e.sessionKey)));
    // Only what is archived now: a chat restored and archived again counts again.
    this.save(
      Object.fromEntries(archived.map((e) => [e.sessionKey, e.archivedAt])),
    );
  }

  /** sessionKey -> the `archivedAt` that was mirrored */
  private load(): Record<string, number | undefined> {
    try {
      return JSON.parse(readFileSync(this.deps.path, "utf8"));
    } catch {
      return {}; // none yet, or unreadable: mirror them all again
    }
  }

  private save(mirrored: Record<string, number | undefined>): void {
    mkdirSync(dirname(this.deps.path), { recursive: true });
    const tmp = `${this.deps.path}.tmp${process.pid}`;
    writeFileSync(tmp, JSON.stringify(mirrored));
    renameSync(tmp, this.deps.path);
  }
}

/**
 * Archives through `claudash relay dismiss --archive`, which knows the server
 * and its token. It tries every run and reports each failure on its own line;
 * a run the dashboard doesn't know (NotFound) has nothing to archive.
 */
export function archiveVia(
  bin: string,
  exec: Exec = execFile as unknown as Exec,
): (runs: string[]) => Promise<void> {
  return (runs) =>
    new Promise((resolve, reject) => {
      const args = [
        "relay",
        "dismiss",
        "--archive",
        "--note",
        "archived in OpenClaw",
        ...runs,
      ];
      exec(
        bin,
        args,
        { timeout: 15_000, windowsHide: true },
        (err, _stdout, stderr = "") => {
          const failures = stderr
            .split("\n")
            .filter((line) => line.includes("couldn't dismiss"));
          const onlyUnknown =
            failures.length > 0 &&
            failures.every((line) => line.includes("(NotFound)"));
          if (!err || onlyUnknown) resolve();
          else
            reject(
              new Error(
                failures.find((line) => !line.includes("(NotFound)")) ??
                  (err instanceof Error ? err.message : JSON.stringify(err)),
              ),
            );
        },
      );
    });
}
