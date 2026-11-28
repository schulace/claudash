import type { RunSummary } from "../gen/RunSummary";
import type { RunRef } from "../gen/RunRef";
import { parseTs } from "./time";
import { runHost, sameHost } from "./device";
import { agentLabel } from "./agent";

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
