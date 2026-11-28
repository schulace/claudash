import { expect, test } from "bun:test";
import type { RunSummary } from "../gen/RunSummary";
import { byArchivedAt } from "./Archived";
import { renameDraft, renameValue } from "../components/actions";

const r = (id: number, archived_at: string | null) =>
  ({ id, run: `t/${id}`, archived_at }) as RunSummary;

test("most recently archived first; unknown times last", () => {
  const out = byArchivedAt([
    r(1, "2026-11-23T10:00:00Z"),
    r(2, null),
    r(3, "2026-11-23T12:00:00Z"),
  ]);
  expect(out.map((x) => x.id)).toEqual([3, 1, 2]);
});

test("rename: blank goes back to the producer's title, spaces squeeze", () => {
  expect(renameValue("  Build   claudash ")).toBe("Build claudash");
  expect(renameValue("   ")).toBeNull();
  expect(renameDraft({ title: null })).toBe("");
  expect(renameDraft({ title: "wyd rn" })).toBe("wyd rn");
});
