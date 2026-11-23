// Archive / unarchive / delete for runs and projects (design §7b).
import { useState } from "react";
import type { ProjectInfo } from "../gen/ProjectInfo";
import type { RunSummary } from "../gen/RunSummary";
import { useCommand } from "../api/hooks";
import { ErrorNote } from "./bits";

export function ArchivedBadge() {
  return (
    <span
      className="rounded border border-dashed border-overlay1 px-1 text-[11px] text-muted"
      title="archived: hidden from the overview and default queries; data kept"
    >
      archived
    </span>
  );
}

/** Small archive / unarchive link for a run. */
export function ArchiveRunButton({
  r,
  className = "",
}: {
  r: Pick<RunSummary, "run" | "archived">;
  className?: string;
}) {
  const cmd = useCommand();
  return (
    <button
      className={`cursor-pointer border-0 bg-transparent p-0 text-xs text-muted underline hover:text-text ${className}`}
      disabled={cmd.pending}
      title={
        r.archived
          ? "show it again in the overview"
          : "hide from the overview and default queries (data kept; a reopening state message brings it back)"
      }
      onClick={() =>
        void cmd.run({ cmd: "archive_run", run: r.run, archived: !r.archived })
      }
    >
      {r.archived ? "unarchive" : "archive"}
    </button>
  );
}

/** Text for the delete confirmation. */
export function deleteProjectPrompt(
  p: Pick<ProjectInfo, "name" | "id" | "runs">,
): string {
  return `Delete project ${p.name} (${p.id})?\n\nThis deletes ${p.runs} run${p.runs === 1 ? "" : "s"} with all their series and events, and the project's settings.\nThis can't be undone.`;
}

/** Archive / unarchive and delete for a project, for chip menus and headers. */
export function ProjectActions({
  p,
  onDeleted,
}: {
  p: ProjectInfo;
  onDeleted?: (runs: number) => void;
}) {
  const cmd = useCommand();
  const [done, setDone] = useState<string | null>(null);
  return (
    <div className="flex flex-col gap-1">
      <div className="flex flex-wrap gap-2">
        <button
          className="btn px-2 text-xs"
          disabled={cmd.pending}
          title={
            p.archived
              ? "show its runs again"
              : "hide all its runs (data kept; a new run brings it back)"
          }
          onClick={() =>
            void cmd
              .run({ cmd: "archive_project", id: p.id, archived: !p.archived })
              .then(() => setDone(p.archived ? "Unarchived." : "Archived."))
          }
        >
          {p.archived ? "unarchive project" : "archive project"}
        </button>
        <button
          className="btn px-2 text-xs text-red"
          disabled={cmd.pending}
          onClick={() => {
            if (!confirm(deleteProjectPrompt(p))) return;
            void cmd.run({ cmd: "delete_project", id: p.id }).then((r) => {
              const n = r.runs;
              setDone(`Deleted ${n} run${n === 1 ? "" : "s"}.`);
              onDeleted?.(n);
            });
          }}
        >
          delete project…
        </button>
      </div>
      {done && <div className="text-xs text-muted">{done}</div>}
      <ErrorNote error={cmd.error} />
    </div>
  );
}
