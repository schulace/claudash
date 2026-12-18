// The inbox's bearer token, kept under the gateway's state dir
// (`<stateDir>/claudash/inbox-token`) so the address the daemon holds for a
// run stays valid across a gateway restart. Never throws: without a
// writable state dir the token is random per start (nudges then resume
// after each session's next re-registration).

import { randomBytes } from "node:crypto";
import {
  chmodSync,
  linkSync,
  mkdirSync,
  readFileSync,
  renameSync,
  unlinkSync,
  writeFileSync,
} from "node:fs";
import { join } from "node:path";

const BYTES = 24;
/** Exactly the length we generate: a partly written file is not a token. */
const VALID = new RegExp(`^[0-9a-f]{${BYTES * 2}}$`);

function read(file: string): string | undefined {
  try {
    const t = readFileSync(file, "utf8").trim();
    return VALID.test(t) ? t : undefined;
  } catch {
    return undefined;
  }
}

export function loadToken(stateDir: string | undefined): string {
  if (!stateDir) return randomBytes(BYTES).toString("hex");
  const dir = join(stateDir, "claudash");
  const file = join(dir, "inbox-token");
  const have = read(file);
  if (have) return have;
  const t = randomBytes(BYTES).toString("hex");
  const tmp = `${file}.${process.pid}.${randomBytes(4).toString("hex")}.tmp`;
  try {
    mkdirSync(dir, { recursive: true });
    writeFileSync(tmp, `${t}\n`, { mode: 0o600 });
    try {
      chmodSync(tmp, 0o600);
    } catch {
      // Windows: the profile's ACL is what protects it
    }
    try {
      // The first process to publish wins; the others read its token.
      linkSync(tmp, file);
    } catch (e) {
      const other =
        (e as { code?: string })?.code === "EEXIST" ? read(file) : undefined;
      if (other) return other;
      renameSync(tmp, file); // a corrupt file, or no hard links here
    }
  } catch {
    // keep the in-memory token
  } finally {
    try {
      unlinkSync(tmp);
    } catch {
      // renamed away, or never written
    }
  }
  return t;
}
