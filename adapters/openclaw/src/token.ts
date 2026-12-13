// The inbox's bearer token, kept under the gateway's state dir
// (`<stateDir>/claudash/inbox-token`) so the address the daemon holds for a
// run stays valid across a gateway restart. Never throws: without a
// writable state dir the token is random per start (nudges then resume
// after each session's next re-registration).

import { randomBytes } from "node:crypto";
import { chmodSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const VALID = /^[0-9a-f]{32,}$/;

export function loadToken(stateDir: string | undefined): string {
  if (stateDir) {
    const dir = join(stateDir, "claudash");
    const file = join(dir, "inbox-token");
    try {
      const t = readFileSync(file, "utf8").trim();
      if (VALID.test(t)) return t;
    } catch {
      // not there yet
    }
    const t = randomBytes(24).toString("hex");
    try {
      mkdirSync(dir, { recursive: true });
      writeFileSync(file, `${t}\n`, { mode: 0o600 });
      try {
        chmodSync(file, 0o600);
      } catch {
        // Windows: the profile's ACL is what protects it
      }
    } catch {
      // keep the in-memory token
    }
    return t;
  }
  return randomBytes(24).toString("hex");
}
