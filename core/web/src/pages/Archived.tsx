// Archived runs, most recently archived first: undoing a mistaken archive
// is the top row's "unarchive".
import type { RunSummary } from "../gen/RunSummary";
import { useWatch } from "../api/hooks";
import { ArchiveRunButton } from "../components/actions";
import {
  Empty,
  ErrorNote,
  Loading,
  RunLink,
  Section,
  Since,
} from "../components/bits";
import { parseTs } from "../lib/time";

/** How many archived runs the page lists. */
const ARCHIVED_LIMIT = 500;

/** Newest archive first; runs archived before times were kept go last. */
export function byArchivedAt(runs: readonly RunSummary[]): RunSummary[] {
  const at = (r: RunSummary) =>
    r.archived_at ? parseTs(r.archived_at) : -Infinity;
  return [...runs].sort((a, b) => at(b) - at(a));
}

function Row({ r }: { r: RunSummary }) {
  return (
    <div className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1 border-b border-surface0 py-2">
      <RunLink
        run={r.run}
        title={r.title}
        className="min-w-0 flex-1 truncate"
      />
      <span className="text-xs text-muted-foreground">
        {r.archived_at ? (
          <>
            archived <Since ts={r.archived_at} suffix=" ago" />
          </>
        ) : (
          "archived (time not recorded)"
        )}
      </span>
      {r.project && (
        <span className="truncate text-xs text-muted-foreground select-text">
          {r.project}
        </span>
      )}
      <ArchiveRunButton r={r} />
    </div>
  );
}

export function ArchivedPage() {
  const w = useWatch({ q: "runs", archived: "only", limit: ARCHIVED_LIMIT });
  if (w.loading && !w.data) return <Loading />;
  const runs = byArchivedAt(w.data?.runs ?? []);
  return (
    <Section title={<>Archived runs, most recent first</>}>
      <ErrorNote error={w.error} />
      {runs.length === 0 ? (
        <Empty>Nothing is archived.</Empty>
      ) : (
        runs.map((r) => <Row key={r.id} r={r} />)
      )}
    </Section>
  );
}
