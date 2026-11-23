import type { RunSummary } from "../gen/RunSummary";
import type { RunRef } from "../gen/RunRef";
import { parseTs } from "./time";

export interface RunNode {
  run: RunSummary;
  children: RunNode[];
  /** The owner exists but isn't in this set (finished, or filtered out). */
  orphanOf: RunRef | null;
}

/**
 * Nest runs under their owners. Runs whose owner isn't in the set become
 * roots (remembering the owner). Siblings: newest first. Owner cycles
 * (shouldn't happen) are broken by treating the run as a root.
 */
export function buildTree(runs: readonly RunSummary[]): RunNode[] {
  const byRef = new Map<RunRef, RunNode>();
  for (const r of runs)
    byRef.set(r.run, { run: r, children: [], orphanOf: null });
  const roots: RunNode[] = [];
  const ancestorIs = (node: RunNode, target: RunNode): boolean => {
    let cur: RunNode | undefined = node;
    const seen = new Set<RunRef>();
    while (cur && cur.run.owner && !seen.has(cur.run.run)) {
      seen.add(cur.run.run);
      if (cur.run.owner === target.run.run) return true;
      cur = byRef.get(cur.run.owner);
    }
    return false;
  };
  for (const node of byRef.values()) {
    const owner = node.run.owner ? byRef.get(node.run.owner) : undefined;
    if (owner && owner !== node && !ancestorIs(owner, node))
      owner.children.push(node);
    else {
      node.orphanOf = node.run.owner && !owner ? node.run.owner : null;
      roots.push(node);
    }
  }
  const sort = (ns: RunNode[]) => {
    ns.sort((a, b) => parseTs(b.run.first_seen) - parseTs(a.run.first_seen));
    for (const n of ns) sort(n.children);
  };
  sort(roots);
  return roots;
}

export function countTree(nodes: readonly RunNode[]): number {
  return nodes.reduce((s, n) => s + 1 + countTree(n.children), 0);
}
