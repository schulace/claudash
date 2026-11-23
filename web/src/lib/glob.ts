/** Shell-style glob with `*` and `?` (the server's source globs, e.g. `train-*`). */
export function globMatch(pattern: string, text: string): boolean {
  const re = new RegExp(
    "^" +
      pattern
        .split("")
        .map((c) =>
          c === "*"
            ? ".*"
            : c === "?"
              ? "."
              : c.replace(/[.+^${}()|[\]\\]/g, "\\$&"),
        )
        .join("") +
      "$",
  );
  return re.test(text);
}

/** `"source/run"` split at the first `/` (run names may contain `/`). */
export function splitRunRef(ref: string): { source: string; name: string } {
  const i = ref.indexOf("/");
  return i < 0
    ? { source: ref, name: "" }
    : { source: ref.slice(0, i), name: ref.slice(i + 1) };
}
