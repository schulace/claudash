import type { RunSummary } from "../gen/RunSummary";
import type { RunRef } from "../gen/RunRef";
import { parseTs } from "./time";
import { runHost, sameHost } from "./device";
import { agentLabel } from "./agent";
import { FINAL } from "./status";

export interface RunNode {
  run: RunSummary;
  children: RunNode[];
  /** The owner exists but isn't in this set (finished, or filtered out). */
  orphanOf: RunRef | null;
  /** The run's machine, unless it's the same as its parent's (shown once per subtree). */
  host: string | null;
  /** The agent's name and effort, unless the same as its parent's (likewise). */
  agent: string | null;
}

/**
 * Nest runs under their owners. Runs whose owner isn't in the set become
 * roots (remembering the owner). Siblings: newest first. Owner cycles
 * (shouldn't happen) are broken by treating the run as a root.
 */
export function buildTree(runs: readonly RunSummary[]): RunNode[] {
  const byRef = new Map(
    runs.map((r): [RunRef, RunNode] => [
      r.run,
      { run: r, children: [], orphanOf: null, host: null, agent: null },
    ]),
  );
  // Is `target` above `node` (its owner, its owner's owner…)? `seen` stops at a cycle.
  const ancestorIs = (
    node: RunNode,
    target: RunNode,
    seen: ReadonlySet<RunRef> = new Set(),
  ): boolean => {
    const owner = node.run.owner;
    if (!owner || seen.has(node.run.run)) return false;
    if (owner === target.run.run) return true;
    const up = byRef.get(owner);
    return !!up && ancestorIs(up, target, new Set([...seen, node.run.run]));
  };
  // Each node's parent: its owner, unless that's missing or makes a cycle.
  const placed = [...byRef.values()].map((node) => {
    const owner = node.run.owner ? byRef.get(node.run.owner) : undefined;
    const parent =
      owner && owner !== node && !ancestorIs(owner, node) ? owner : null;
    return { node, owner, parent };
  });
  placed.forEach(({ node, parent }) => parent?.children.push(node));
  const roots = placed
    .filter(({ parent }) => !parent)
    .map(({ node, owner }) => {
      node.orphanOf = node.run.owner && !owner ? node.run.owner : null;
      return node;
    });
  // A run without a host is on its parent's machine as far as we know.
  const newestFirst = (
    ns: RunNode[],
    parentHost: string | null,
    parentAgent: string | null,
  ): RunNode[] =>
    ns
      .map((n) => {
        const own = runHost(n.run.attrs);
        const agent = agentLabel(n.run.attrs);
        n.host = sameHost(own, parentHost) ? null : own;
        n.agent = agent === parentAgent ? null : agent;
        n.children = newestFirst(
          n.children,
          own ?? parentHost,
          agent ?? parentAgent,
        );
        return n;
      })
      .sort((a, b) => parseTs(b.run.first_seen) - parseTs(a.run.first_seen));
  return newestFirst(roots, null, null);
}

export function countTree(nodes: readonly RunNode[]): number {
  return nodes.reduce((s, n) => s + 1 + countTree(n.children), 0);
}

/** Does this run, or anything it started, still have work going? */
export function hasActive(n: RunNode): boolean {
  return !FINAL[n.run.status] || n.children.some(hasActive);
}

/**
 * A launcher: it ended `done` (its wrapper exited 0), but a job it
 * started is still going. Shown as "launched" instead of "done".
 */
export function isLaunched(n: RunNode): boolean {
  return n.run.status === "done" && n.children.some(hasActive);
}

/** Siblings that are the same job run again: one stack per source and title. */
export interface Stack {
  /** The newest of them, shown in full. */
  head: RunNode;
  /** The older ones, newest first. */
  rest: RunNode[];
}

/**
 * Stack repeated runs among siblings (same source and title, e.g. a
 * launcher the agent ran 4 times) under the newest one. Keeps the
 * order of `nodes` (newest first); runs without a title never stack.
 */
export function stackRepeats(nodes: readonly RunNode[]): Stack[] {
  const out: Stack[] = [];
  const byKey = new Map<string, Stack>();
  for (const n of nodes) {
    const t = n.run.title;
    const key = t
      ? `${n.run.run.slice(0, n.run.run.indexOf("/"))}\u0000${t}`
      : null;
    const s = key ? byKey.get(key) : undefined;
    if (s) {
      s.rest.push(n);
      continue;
    }
    const fresh = { head: n, rest: [] };
    out.push(fresh);
    if (key) byKey.set(key, fresh);
  }
  return out;
}
