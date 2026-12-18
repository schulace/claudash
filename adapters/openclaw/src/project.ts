// `claudash relay project <cwd>` attrs, cached per directory. A failure (the
// binary missing, a timeout) or an empty answer is not cached: the next
// session in that directory asks again.

import { execFile } from "node:child_process";
import type { Json } from "./queue.ts";

export type Exec = (
  bin: string,
  args: string[],
  opts: object,
  cb: (err: unknown, stdout: string, stderr?: string) => void,
) => unknown;

function ask(bin: string, cwd: string, exec: Exec): Promise<Json> {
  return new Promise((resolve) => {
    try {
      exec(
        bin,
        ["relay", "project", cwd],
        { timeout: 5000, windowsHide: true },
        (err, stdout) => {
          if (err) return resolve({});
          const kv: Record<string, string> = {};
          for (const line of String(stdout).split(/\r?\n/)) {
            const m = /^(\w+):\s*(.*)$/.exec(line);
            if (m) kv[m[1]] = m[2].trim();
          }
          const out: Json = {};
          if (kv.id) out.project = kv.id;
          if (kv.name) out.project_name = kv.name;
          if (kv.root) out.project_root = kv.root === "." ? cwd : kv.root;
          if (kv.location) out.project_loc = kv.location;
          resolve(out);
        },
      );
    } catch {
      resolve({});
    }
  });
}

export function projectAttrsVia(
  bin: string,
  exec: Exec = execFile as unknown as Exec,
): (cwd: string) => Promise<Json> {
  const cache = new Map<string, Promise<Json>>();
  return (cwd) => {
    let p = cache.get(cwd);
    if (!p) {
      const mine = ask(bin, cwd, exec);
      p = mine;
      cache.set(cwd, mine);
      void mine.then((out) => {
        if (Object.keys(out).length === 0 && cache.get(cwd) === mine)
          cache.delete(cwd);
      });
    }
    return p;
  };
}
