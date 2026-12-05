// Which store changes a watched query gets, as `Update`s (per api.rs docs).
import type { Query } from "../src/gen/Query";
import type { Update } from "../src/gen/Update";
import { viewScopeKey } from "../src/api/reducers";
import type { Change, Store } from "./store";

export interface WatchState {
  query: Query;
  /** Run ids this watch has been sent (to know when to send `run_removed`). */
  runIds: Set<number>;
}

export function newWatch(query: Query, store: Store): WatchState {
  const w: WatchState = { query, runIds: new Set() };
  if (query.q === "runs") {
    const r = store.query(query);
    if ("ok" in r && r.ok.reply === "runs")
      for (const run of r.ok.runs) w.runIds.add(run.id);
  }
  return w;
}

export function updateFor(
  w: WatchState,
  c: Change,
  store: Store,
): Update | null {
  const q = w.query;
  switch (q.q) {
    case "runs":
      if (c.kind === "run") {
        if (store.runMatches(q, c.run)) {
          w.runIds.add(c.run.id);
          return { update: "run", ...c.run };
        }
        if (w.runIds.delete(c.run.id))
          return { update: "run_removed", id: c.run.id };
        return null;
      }
      if (c.kind === "run_removed" && w.runIds.delete(c.id))
        return { update: "run_removed", id: c.id };
      return null;
    case "run": {
      const target = store.getRun(q.run);
      if (
        c.kind === "run" &&
        (c.run.run === q.run || (target && c.run.owner === q.run))
      )
        return { update: "run", ...c.run };
      if (c.kind === "run_removed") return { update: "run_removed", id: c.id };
      if (c.kind === "series_added" && c.info.run === q.run)
        return { update: "series_added", ...c.info };
      return null;
    }
    case "series":
      if (
        c.kind === "points" &&
        c.data.run === q.run &&
        (q.names.length === 0 || q.names.includes(c.data.name))
      )
        return { update: "points", ...c.data };
      return null;
    case "events":
      if (c.kind !== "event") return null;
      {
        const r = store.getRun(c.event.run);
        if (
          !r ||
          !store.eventRunMatches(q, r) ||
          !store.eventMatches(q, c.event)
        )
          return null;
      }
      return { update: "event", ...c.event };
    case "alerts":
      return c.kind === "alert" ? { update: "alert", ...c.alert } : null;
    case "resources":
      return c.kind === "resource"
        ? { update: "resource", ...c.resource }
        : null;
    case "lease":
      return c.kind === "lease" && c.lease.id === q.lease
        ? { update: "lease", ...c.lease }
        : null;
    case "fields":
      return c.kind === "field" && c.field.source === q.source
        ? { update: "field", ...c.field }
        : null;
    case "views":
      if (c.kind === "view_removed") {
        if (q.scope && viewScopeKey(q.scope) !== viewScopeKey(c.scope))
          return null;
        return { update: "view_removed", scope: c.scope };
      }
      if (c.kind !== "view") return null;
      if (q.scope && viewScopeKey(q.scope) !== viewScopeKey(c.view.scope))
        return null;
      return { update: "view", ...c.view };
    case "mutes":
      if (c.kind === "mute") return { update: "mute", ...c.mute };
      if (c.kind === "unmuted") return { update: "unmuted", target: c.target };
      return null;
    case "projects":
      return c.kind === "project" ? { update: "project", ...c.project } : null;
    case "link_hosts":
      return c.kind === "link_hosts"
        ? { update: "link_hosts", hosts: c.hosts }
        : null;
    case "settings":
      return c.kind === "settings"
        ? { update: "settings", ...c.settings }
        : null;
    case "ingest_rules":
    case "server":
    case "alert_rules":
    case "attr_indexes":
      return null;
  }
}
