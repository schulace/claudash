// Applying watch updates to the latest reply. Pure functions; unit-tested.
// Which updates each query gets is documented on `Query` in claudash-proto api.rs.
import type { Query } from "../gen/Query";
import type { Reply } from "../gen/Reply";
import type { Update } from "../gen/Update";
import type { SeriesData } from "../gen/SeriesData";
import type { RunSummary } from "../gen/RunSummary";
import type { EventView } from "../gen/EventView";
import type { View } from "../gen/View";
import type { ViewScope } from "../gen/ViewScope";
import type { MuteTarget } from "../gen/MuteTarget";
import type { RunFilter } from "../gen/RunFilter";
import { globMatch } from "../lib/glob";
import { sortProjects } from "../lib/projects";
import { assertNever } from "../lib/exhaustive";
import { isFinal } from "../lib/status";

/** Cap on rows kept from live appends, so a long-open tab doesn't grow forever. */
export const MAX_LIVE_POINTS = 20_000;

export function viewScopeKey(s: ViewScope): string {
  switch (s.scope) {
    case "source":
      return `source:${s.source}`;
    case "run":
      return `run:${s.run}`;
    default:
      return assertNever(s);
  }
}

export function muteTargetKey(t: MuteTarget): string {
  switch (t.mute) {
    case "run":
      return `run:${t.run}`;
    case "source":
      return `source:${t.source}`;
    case "rule":
      return `rule:${t.rule}`;
    default:
      return assertNever(t);
  }
}

function upsertBy<T>(
  list: readonly T[],
  item: T,
  same: (a: T) => boolean,
): T[] {
  const i = list.findIndex(same);
  if (i < 0) return [...list, item];
  const out = list.slice();
  out[i] = item;
  return out;
}

function stripTag<T extends { update: string }>(u: T): Omit<T, "update"> {
  const { update: _tag, ...rest } = u;
  return rest;
}

function runMatchesLocally(f: RunFilter, r: RunSummary): boolean {
  // Only the conditions we can check without the server's knowledge (no
  // descendants, no attr filters). Used to drop runs that left a filter.
  const source = r.run.slice(0, r.run.indexOf("/"));
  if (f.source && !globMatch(f.source, source)) return false;
  if (f.owner && r.owner !== f.owner) return false;
  if (f.project && r.project !== f.project) return false;
  const arch = f.archived ?? "exclude";
  if (arch === "exclude" && r.archived) return false;
  if (arch === "only" && !r.archived) return false;
  if (f.status && f.status.length > 0 && !f.status.includes(r.status))
    return false;
  if (f.active && isFinal(r.status)) return false;
  if (f.needs_you && !r.needs_you) return false;
  if (
    f.last_seen_after &&
    Date.parse(r.last_seen.replace(/(\.\d{3})\d+/, "$1")) <
      Date.parse(f.last_seen_after)
  )
    return false;
  return true;
}

/** Append raw points to series data (either shape) for the same run and name. */
export function appendPoints(base: SeriesData, add: SeriesData): SeriesData {
  if (add.shape !== "raw") return add; // updates are raw only; buckets replace
  const keepFrom = (len: number) => Math.max(0, len - MAX_LIVE_POINTS);
  if (base.shape === "raw") {
    // Drop points we already have (a reconnect can overlap).
    const lastTs = base.ts_us.length
      ? base.ts_us[base.ts_us.length - 1]!
      : -Infinity;
    const lastN = base.n.length ? base.n[base.n.length - 1]! : -Infinity;
    const idx = add.ts_us
      .map((ts, i) => ({ ts, n: add.n[i]!, i }))
      .filter(({ ts, n }) => ts > lastTs || (ts === lastTs && n > lastN))
      .map(({ i }) => i);
    const k = keepFrom(base.ts_us.length + idx.length);
    return {
      ...base,
      ts_us: [...base.ts_us, ...idx.map((i) => add.ts_us[i]!)].slice(k),
      n: [...base.n, ...idx.map((i) => add.n[i]!)].slice(k),
      step: [...base.step, ...idx.map((i) => add.step[i] ?? null)].slice(k),
      value: [...base.value, ...idx.map((i) => add.value[i]!)].slice(k),
    };
  }
  // Buckets + raw points: each point becomes a one-point bucket.
  const lastN = base.last_n.length
    ? base.last_n[base.last_n.length - 1]!
    : -Infinity;
  const idx = add.n
    .map((n, i) => ({ n, i }))
    .filter(({ n }) => n > lastN)
    .map(({ i }) => i);
  const pick = <T>(a: T[]) => idx.map((i) => a[i]!);
  const vals = pick(add.value);
  const k = keepFrom(base.ts_us.length + idx.length);
  return {
    ...base,
    ts_us: [...base.ts_us, ...pick(add.ts_us)].slice(k),
    count: [...base.count, ...idx.map(() => 1)].slice(k),
    min: [...base.min, ...vals].slice(k),
    max: [...base.max, ...vals].slice(k),
    avg: [...base.avg, ...vals].slice(k),
    last: [...base.last, ...vals].slice(k),
    last_n: [...base.last_n, ...pick(add.n)].slice(k),
  };
}

function sortEventsDesc(events: EventView[]): EventView[] {
  // RFC 3339 times from the server share one format, so they sort as strings.
  return events.slice().sort((a, b) => b.ts.localeCompare(a.ts));
}

/**
 * Apply one update to the latest reply of a watched query. Returns the new
 * reply, or `"resync"` when the watch must be restarted.
 */
export function applyUpdate(
  query: Query,
  reply: Reply,
  update: Update,
): Reply | "resync" {
  if (update.update === "resync") return "resync";
  switch (reply.reply) {
    case "runs":
      switch (update.update) {
        case "run": {
          const run = stripTag(update);
          if (query.q === "runs" && !runMatchesLocally(query, run)) {
            return {
              ...reply,
              runs: reply.runs.filter((r) => r.id !== run.id),
            };
          }
          return {
            ...reply,
            runs: upsertBy(reply.runs, run, (r) => r.id === run.id),
          };
        }
        case "run_removed":
          return {
            ...reply,
            runs: reply.runs.filter((r) => r.id !== update.id),
          };
        default:
          return reply;
      }
    case "run":
      switch (update.update) {
        case "run": {
          const run = stripTag(update);
          if (run.id === reply.summary.id) return { ...reply, summary: run };
          if (run.owner !== reply.summary.run) return reply;
          return {
            ...reply,
            children: upsertBy(reply.children, run, (r) => r.id === run.id),
          };
        }
        case "run_removed":
          return {
            ...reply,
            children: reply.children.filter((r) => r.id !== update.id),
          };
        case "series_added": {
          const s = stripTag(update);
          return {
            ...reply,
            series: upsertBy(reply.series, s, (x) => x.name === s.name),
          };
        }
        default:
          return reply;
      }
    case "series": {
      if (update.update !== "points") return reply;
      const add = stripTag(update) as SeriesData;
      const i = reply.series.findIndex(
        (s) => s.name === add.name && s.run === add.run,
      );
      if (i < 0) return { ...reply, series: [...reply.series, add] };
      const out = reply.series.slice();
      out[i] = appendPoints(reply.series[i]!, add);
      return { ...reply, series: out };
    }
    case "events": {
      if (update.update !== "event") return reply;
      const ev = stripTag(update);
      const limit = query.q === "events" ? query.limit : 200;
      return {
        ...reply,
        events: sortEventsDesc([ev, ...reply.events]).slice(
          0,
          Math.max(limit, 1),
        ),
      };
    }
    case "alerts": {
      if (update.update !== "alert") return reply;
      const a = stripTag(update);
      const openOnly = query.q === "alerts" && query.open_only;
      if (openOnly && a.state === "resolved")
        return { ...reply, alerts: reply.alerts.filter((x) => x.id !== a.id) };
      return {
        ...reply,
        alerts: upsertBy(reply.alerts, a, (x) => x.id === a.id),
      };
    }
    case "resources": {
      if (update.update !== "resource") return reply;
      const r = stripTag(update);
      return {
        ...reply,
        resources: upsertBy(reply.resources, r, (x) => x.name === r.name),
      };
    }
    case "lease": {
      if (update.update !== "lease") return reply;
      return { reply: "lease", ...stripTag(update) };
    }
    case "fields": {
      if (update.update !== "field") return reply;
      const f = stripTag(update);
      return {
        ...reply,
        fields: upsertBy(reply.fields, f, (x) => x.field === f.field),
      };
    }
    case "views":
      switch (update.update) {
        case "view_removed": {
          const k = viewScopeKey(update.scope);
          return {
            ...reply,
            views: reply.views.filter((x) => viewScopeKey(x.scope) !== k),
          };
        }
        case "view": {
          const v = stripTag(update) as View;
          const k = viewScopeKey(v.scope);
          return {
            ...reply,
            views: upsertBy(reply.views, v, (x) => viewScopeKey(x.scope) === k),
          };
        }
        default:
          return reply;
      }
    case "projects": {
      if (update.update !== "project") return reply;
      const p = stripTag(update);
      const includeArchived =
        query.q === "projects" && query.include_archived === true;
      if (p.archived && !includeArchived)
        return {
          ...reply,
          projects: reply.projects.filter((x) => x.id !== p.id),
        };
      const i = reply.projects.findIndex((x) => x.id === p.id);
      // Its last run left: the reply leaves such projects out, so do we.
      if (p.runs === 0) {
        if (i < 0) return reply;
        return {
          ...reply,
          projects: reply.projects.filter((x) => x.id !== p.id),
        };
      }
      if (i < 0)
        return { ...reply, projects: sortProjects([...reply.projects, p]) };
      const old = reply.projects[i]!;
      const out = reply.projects.slice();
      out[i] = p;
      // Updates are frequent (last_seen moves on every commit): keep the
      // order stable unless something that orders the bar changed.
      const reorder =
        old.priority !== p.priority || old.needs_you !== p.needs_you;
      return { ...reply, projects: reorder ? sortProjects(out) : out };
    }
    case "mutes":
      switch (update.update) {
        case "mute": {
          const m = stripTag(update);
          const k = muteTargetKey(m.target);
          return {
            ...reply,
            mutes: upsertBy(
              reply.mutes,
              m,
              (x) => muteTargetKey(x.target) === k,
            ),
          };
        }
        case "unmuted": {
          const k = muteTargetKey(update.target);
          return {
            ...reply,
            mutes: reply.mutes.filter((x) => muteTargetKey(x.target) !== k),
          };
        }
        default:
          return reply;
      }
    case "link_hosts":
      return update.update === "link_hosts"
        ? { ...reply, hosts: update.hosts }
        : reply;
    case "settings":
      return update.update === "settings"
        ? { reply: "settings", ...stripTag(update) }
        : reply;
    default:
      return reply;
  }
}
