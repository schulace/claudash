# Future work

Options looked into and shelved, kept here in case they're wanted later.

## Lazy iterator chains in `web/` (native iterator helpers or Remeda)

**Now:** `web/src` uses plain array `filter`/`map`/`reduce`/`flatMap` chains
with no for loops (2026-11-24). Every step builds a new array, which is fine
at the dashboard's sizes.

**Option A: native iterator helpers (ES2025), preferred if picked up.**
`.values()` on an array, Map or Set gives an iterator with `.map`,
`.filter`, `.flatMap`, `.take`, `.drop`, `.reduce`, `.some`, `.find` and
`.toArray`. These are lazy, like Rust iterators, so no intermediate arrays
are built. `Map.groupBy` (ES2024) groups in one pass and accepts `null` keys.

- Cost: `"ES2025"` in tsconfig's `lib`, and browsers from early 2025 on
  (Safari 18.4+, Chrome 122+, Firefox 131+). No dependency.
- Gaps: no `sum`, `zip`, `enumerate` or `unique`; add small helpers
  (`sum` already exists in `lib/values.ts`).

```ts
// now
const indexes = Object.keys(latest)
  .map((k) => /^gpu\.(\d+)\./.exec(k))
  .filter((m) => m !== null)
  .map((m) => Number(m[1]));
// native: the same chain, lazy
const indexes = Object.keys(latest)
  .values()
  .map((k) => /^gpu\.(\d+)\./.exec(k))
  .filter((m) => m !== null)
  .map((m) => Number(m[1]));

// groupByProject: one pass instead of a filter per project
const byProject = Map.groupBy(runs, (r) => r.project);
```

**Option B: [Remeda](https://remedajs.com).** A TypeScript-first utility
library: `pipe(data, R.filter(…), R.map(…), R.unique(), R.sort(…))`, lazy
inside `pipe`. It covers the gaps above (`sumBy`, `zip`, `unique`,
`uniqueBy`, `chunk`, `partition`).

- Cost: a dependency, and a prefix-call style unlike today's dot chains.
- `R.groupBy` builds a plain object, so `null` keys (runs with no project)
  need a stand-in key.
- Worth it mainly if those extras would be used often.

```ts
return R.pipe(
  Object.keys(latest),
  R.map((k) => /^gpu\.(\d+)\./.exec(k)),
  R.filter(R.isNonNullish),
  R.map((m) => Number(m[1])),
  R.unique(),
  R.sort((a, b) => a - b),
);
```

The Remeda snippets were written from memory: check its current signatures
before adopting it.
