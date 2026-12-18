// Archive / unarchive / delete for runs and projects (design §7b).
import { useState } from "react";
import type { ProjectInfo } from "../gen/ProjectInfo";
import type { RunSummary } from "../gen/RunSummary";
import { useCommand } from "../api/hooks";
import { Badge } from "./ui/badge";
import { Button } from "./ui/button";
import { Input } from "./ui/input";
import { ErrorNote } from "./bits";

export function ArchivedBadge() {
  return (
    <Badge
      variant="outline"
      className="border-dashed border-overlay1 bg-transparent px-1 text-[11px] text-muted-foreground"
      data-tip="archived: hidden from the overview and default queries; data kept"
    >
      archived
    </Badge>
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
    <Button
      variant="link"
      size="sm"
      className={`p-0 text-xs text-muted-foreground hover:text-text ${className}`}
      disabled={cmd.pending}
      data-tip={
        r.archived
          ? "show it again in the overview"
          : "hide from the overview and default queries (data kept; a reopening state message brings it back)"
      }
      onClick={() =>
        void cmd.run({ cmd: "archive_run", run: r.run, archived: !r.archived })
      }
    >
      {r.archived ? "unarchive" : "archive"}
    </Button>
  );
}

/** Longest title the server accepts (`MAX_USER_TITLE`). */
export const MAX_TITLE = 200;

/** The title as the rename box starts out: the run's title, or blank. */
export function renameDraft(r: Pick<RunSummary, "title">): string {
  return r.title ?? "";
}

/** What saving the rename box sends: `null` (back to the producer's) when blank. */
export function renameValue(draft: string): string | null {
  const t = draft.trim().replace(/\s+/g, " ");
  return t === "" ? null : t;
}

/**
 * The run's title as a heading, with "rename": your own title wins over the
 * agent's or producer's, and "reset" goes back to theirs.
 */
export function RunTitle({
  r,
  className = "",
}: {
  r: Pick<RunSummary, "run" | "title" | "title_by_user">;
  className?: string;
}) {
  const cmd = useCommand();
  const [draft, setDraft] = useState<string | null>(null);
  const save = (title: string | null) =>
    void cmd
      .run({ cmd: "set_run_title", run: r.run, title })
      .then(() => setDraft(null));
  if (draft !== null)
    return (
      <form
        className={`flex min-w-0 flex-1 items-center gap-2 ${className}`}
        onSubmit={(e) => {
          e.preventDefault();
          save(renameValue(draft));
        }}
      >
        <Input
          autoFocus
          className="min-w-0 flex-1 text-lg font-semibold"
          value={draft}
          maxLength={MAX_TITLE}
          placeholder={r.run}
          aria-label="run title"
          onChange={(e) => setDraft(e.target.value)}
          onKeyDown={(e) => e.key === "Escape" && setDraft(null)}
        />
        <Button size="sm" disabled={cmd.pending}>
          save
        </Button>
        <Button type="button" size="sm" onClick={() => setDraft(null)}>
          cancel
        </Button>
        <ErrorNote error={cmd.error} />
      </form>
    );
  return (
    <div className={`flex min-w-0 flex-1 items-center gap-2 ${className}`}>
      <h1
        className="m-0 min-w-0 truncate text-lg font-semibold select-text"
        data-tip={r.title ? `${r.title}\n${r.run}` : r.run}
      >
        {r.title ?? r.run}
      </h1>
      <Button
        variant="link"
        size="sm"
        className="p-0 text-xs text-muted-foreground hover:text-text"
        data-tip="give it your own title (wins over the agent's)"
        onClick={() => setDraft(renameDraft(r))}
      >
        rename
      </Button>
      {r.title_by_user && (
        <Button
          variant="link"
          size="sm"
          className="p-0 text-xs text-muted-foreground hover:text-text"
          disabled={cmd.pending}
          data-tip="drop your title and show the agent's or producer's again"
          onClick={() => save(null)}
        >
          reset
        </Button>
      )}
    </div>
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
        <Button
          size="sm"
          disabled={cmd.pending}
          data-tip={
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
        </Button>
        <Button
          size="sm"
          variant="destructive"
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
        </Button>
      </div>
      {done && <div className="text-xs text-muted-foreground">{done}</div>}
      <ErrorNote error={cmd.error} />
    </div>
  );
}
