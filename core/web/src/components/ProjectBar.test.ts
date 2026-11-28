import { expect, test } from "bun:test";
import { putProjectCommand } from "./ProjectBar";
import { Store } from "../../mock/store";

const p = {
  id: "github.com/you/a",
  priority: "normal" as const,
  label: "Alpha",
};

test("a priority click sends PutProject at once and keeps the current label", () => {
  expect(putProjectCommand(p, { priority: "pinned" })).toEqual({
    cmd: "put_project",
    id: p.id,
    priority: "pinned",
    label: "Alpha",
  });
});

test("a label save keeps the priority; an empty label clears it", () => {
  expect(
    putProjectCommand({ ...p, priority: "high" }, { label: "  Beta " }),
  ).toEqual({ cmd: "put_project", id: p.id, priority: "high", label: "Beta" });
  expect(putProjectCommand(p, { label: "" })).toEqual({
    cmd: "put_project",
    id: p.id,
    priority: "normal",
  });
  expect(putProjectCommand({ ...p, label: null }, { priority: "low" })).toEqual(
    { cmd: "put_project", id: p.id, priority: "low" },
  );
});

test("against the mock: the priority applies without any save step, label untouched", () => {
  const s = new Store();
  s.ingest({
    v: 1,
    messages: [
      {
        run: "x/r",
        level: "info",
        kind: "run",
        attrs: { project: p.id, project_name: "a" },
      },
    ],
  });
  s.command(putProjectCommand({ ...p, label: null }, { label: "Alpha" }));
  s.command(putProjectCommand({ ...p }, { priority: "pinned" }));
  const r = s.query({ q: "projects" });
  const info =
    "ok" in r && r.ok.reply === "projects"
      ? r.ok.projects.find((x) => x.id === p.id)
      : undefined;
  expect([info?.priority, info?.label, info?.name]).toEqual([
    "pinned",
    "Alpha",
    "Alpha",
  ]);
});
