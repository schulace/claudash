/**
 * End of an exhaustive `switch`: TypeScript reports an error here if a
 * union member isn't handled, because `x` is then not `never`.
 */
export function assertNever(x: never): never {
  throw new Error(`unhandled case: ${JSON.stringify(x)}`);
}

/**
 * The element after `cur` in `xs`, wrapping around to the first. Also the
 * first if `cur` isn't in `xs`. The non-empty tuple type makes `xs[0]` a
 * safe fallback, so no cast is needed under `noUncheckedIndexedAccess`.
 */
export function cycleNext<T>(xs: readonly [T, ...T[]], cur: T): T {
  return xs[(xs.indexOf(cur) + 1) % xs.length] ?? xs[0];
}
