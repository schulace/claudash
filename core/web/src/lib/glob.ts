/** Glob wildcards and the regex they become. */
const GLOB_WILDCARD: Record<string, string> = { "*": ".*", "?": "." };

function globCharToRegex(c: string): string {
  return GLOB_WILDCARD[c] ?? c.replace(/[.+^${}()|[\]\\]/g, "\\$&");
}

/** Shell-style glob with `*` and `?` (the server's source globs, e.g. `train-*`). */
export function globMatch(pattern: string, text: string): boolean {
  const body = pattern.split("").map(globCharToRegex).join("");
  return new RegExp(`^${body}$`).test(text);
}

/** `"source/run"` split at the first `/` (run names may contain `/`). */
export function splitRunRef(ref: string): { source: string; name: string } {
  const i = ref.indexOf("/");
  return i < 0
    ? { source: ref, name: "" }
    : { source: ref.slice(0, i), name: ref.slice(i + 1) };
}
