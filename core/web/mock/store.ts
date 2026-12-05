// In-memory model of the claudash server for the mock backend: ingest with the
// default interpretation plus ingest rules, run state (silent / lost), the
// query `run` functions, commands, alerts and leases. Every change is
// reported to listeners as a `Change`, which the WebSocket layer turns
// into `Update`s per watch. Only the generated wire types are used.
import type { AlertView } from "../src/gen/AlertView";
import { isAgent, turnEnded } from "../src/lib/agent";
import type { LinkHost } from "../src/gen/LinkHost";
import type { AlertState } from "../src/gen/AlertState";
import type { Batch } from "../src/gen/Batch";
import type { Command } from "../src/gen/Command";
import type { EventView } from "../src/gen/EventView";
import type { FieldInfo } from "../src/gen/FieldInfo";
import type { FieldUse } from "../src/gen/FieldUse";
import type { IngestRules } from "../src/gen/IngestRules";
import type { LeaseView } from "../src/gen/LeaseView";
import type { Level } from "../src/gen/Level";
import type { Message } from "../src/gen/Message";
import type { MuteTarget } from "../src/gen/MuteTarget";
import type { Query } from "../src/gen/Query";
import type { Rejected } from "../src/gen/Rejected";
import type { Reply } from "../src/gen/Reply";
import type { ReportedState } from "../src/gen/ReportedState";
import type { ResourceView } from "../src/gen/ResourceView";
import type { Response } from "../src/gen/Response";
import type { Request } from "../src/gen/Request";
import type { RunFilter } from "../src/gen/RunFilter";
import type { RunStatus } from "../src/gen/RunStatus";
import type { RunSummary } from "../src/gen/RunSummary";
import type { RunLock } from "../src/gen/RunLock";
import type { Scalar } from "../src/gen/Scalar";
import type { SeriesData } from "../src/gen/SeriesData";
import type { SeriesInfo } from "../src/gen/SeriesInfo";
import type { SeriesQuery } from "../src/gen/SeriesQuery";
import type { Value } from "../src/gen/Value";
import type { TsUnit } from "../src/gen/TsUnit";
import type { View } from "../src/gen/View";
import type { ViewScope } from "../src/gen/ViewScope";
import type { JsonValue } from "../src/gen/serde_json/JsonValue";
import type { AttrFilter } from "../src/gen/AttrFilter";
import type { EventQuery } from "../src/gen/EventQuery";
import type { ServerInfo } from "../src/gen/ServerInfo";
import type { MuteView } from "../src/gen/MuteView";
import type { AlertRuleView } from "../src/gen/AlertRuleView";
import type { ProjectInfo } from "../src/gen/ProjectInfo";
import type { ProjectPriority } from "../src/gen/ProjectPriority";
import { sortProjects } from "../src/lib/projects";
import { isActive, isFinal } from "../src/lib/status";
import type { ServerSettings } from "../src/gen/ServerSettings";
import { parseDuration, parseTs, toRfc3339 } from "../src/lib/time";
import { cleanFieldName } from "../src/lib/views";
import { globMatch, splitRunRef } from "../src/lib/glob";
import { muteTargetKey, viewScopeKey } from "../src/api/reducers";

export type Change =
  | { kind: "run"; run: RunSummary }
  | { kind: "run_removed"; id: number; run: string }
  | { kind: "series_added"; info: SeriesInfo }
  | { kind: "points"; data: Extract<SeriesData, { shape: "raw" }> }
  | { kind: "event"; event: EventView }
  | { kind: "alert"; alert: AlertView }
  | { kind: "resource"; resource: ResourceView }
  | { kind: "lease"; lease: LeaseView }
  | { kind: "field"; field: FieldInfo }
  | { kind: "view"; view: View }
  | { kind: "view_removed"; scope: ViewScope }
  | { kind: "mute"; mute: MuteView }
  | { kind: "unmuted"; target: MuteTarget }
  | { kind: "project"; project: ProjectInfo }
  | { kind: "link_hosts"; hosts: LinkHost[] }
  | { kind: "settings"; settings: ServerSettings };

/** What the "needs you" rule looks at for one run. */
export interface NeedsFacts {
  status: RunStatus;
  ageMs: number;
  maxAgeMs: number;
  agent: boolean;
  turnEnded: boolean;
  archived: boolean;
  dismissed: boolean;
  alerted: boolean;
}

/**
 * The mock server's copy of the server's "needs you" rule
 * (claudash-server `needs.rs`). Both are checked against the same cases
 * (`core/crates/claudash-server/tests/needs_cases.json`). The UI itself
 * never decides this: it reads `RunSummary.needs_you`.
 */
export function needsYouRule(f: NeedsFacts): boolean {
  if (f.archived || f.dismissed) return false;
  if (f.alerted) return true;
  switch (f.status) {
    case "needs_input":
    case "silent":
      return true;
    case "idle":
      return f.agent && f.turnEnded;
    case "error":
    case "lost":
      return f.ageMs < f.maxAgeMs;
    case "running":
    case "done":
    case "waiting":
    case "queued":
      return false;
  }
}

interface SeriesRec {
  ts_us: number[];
  n: number[];
  step: (number | null)[];
  value: Value[];
}

interface RunRec {
  s: RunSummary;
  series: Map<string, SeriesRec>;
  events: EventView[];
  reported: ReportedState;
  expectMs: number;
  silentAfterMs: number;
  lastAny: number;
  lastActivity: number;
  alive: boolean | null;
  /** Archived itself (a project archive is separate). */
  archivedSelf: boolean;
  /** The title the producer gave (shown unless the user set one). */
  producerTitle: string | null;
  /** The user's own title (`set_run_title`). */
  userTitle: string | null;
  /** Created by the message being ingested (for the "new run" unarchive). */
  isNew: boolean;
}

interface LeaseRec {
  v: LeaseView;
  ttlMs: number;
}

interface ResourceRec {
  name: string;
  capacity: number;
  leases: LeaseRec[];
}

interface AlertRule {
  name: string;
  source?: string;
  /** Only agent sessions (`match = { agent = true }`); `turnEnded`: once a turn ended. */
  agent?: boolean;
  turnEnded?: boolean;
  states?: RunStatus[];
  nanMetric?: string;
  waitingForMs?: number;
  forMs: number;
  notify: string[];
  message: (r: RunRec) => string;
}

const LEVELS: Level[] = ["trace", "debug", "info", "warn", "error"];
const DEFAULT_EXPECT_MS = 2 * 60_000;
const DEFAULT_SILENT_MS = 5 * 60_000;
const DEFAULT_TTL_MS = 5 * 60_000;
const BUCKET_WIDTHS_S = [3600, 60, 10];

const RULES: AlertRule[] = [
  {
    name: "agent needs me",
    agent: true,
    states: ["needs_input"],
    forMs: 30_000,
    notify: ["phone", "browser"],
    message: (r) => `needs input: ${r.s.reason ?? ""}`.trim(),
  },
  {
    name: "agent finished its turn",
    agent: true,
    turnEnded: true,
    states: ["idle"],
    forMs: 30_000,
    notify: ["phone", "browser"],
    message: () => "idle: finished its turn",
  },
  {
    name: "run went quiet",
    states: ["silent", "lost"],
    forMs: 0,
    notify: ["phone"],
    message: (r) => `${r.s.status}`,
  },
  {
    name: "loss blew up",
    source: "train-*",
    nanMetric: "loss*",
    forMs: 0,
    notify: ["phone"],
    message: () => "loss is NaN",
  },
  {
    name: "stuck waiting for a lock",
    waitingForMs: 20 * 60_000,
    forMs: 0,
    notify: ["browser"],
    message: () => "queued for a lock for over 20 min",
  },
];

/** The rule as the server would show it (TOML shape, as JSON). */
function ruleView(r: AlertRule): AlertRuleView {
  const when: { [k: string]: JsonValue } = {};
  if (r.states) when.state = r.states;
  if (r.nanMetric) Object.assign(when, { metric: r.nanMetric, nan: true });
  if (r.waitingForMs) when.waiting_for = `${r.waitingForMs / 60_000}m`;
  const rule: { [k: string]: JsonValue } = {
    name: r.name,
    when,
    notify: r.notify,
  };
  const match: { [k: string]: JsonValue } = {
    ...(r.source ? { source: r.source } : {}),
    ...(r.agent ? { agent: true } : {}),
    ...(r.turnEnded ? { "attrs.turn_ended": true } : {}),
  };
  if (Object.keys(match).length) rule.match = match;
  if (r.forMs) rule.for = `${r.forMs / 1000}s`;
  return {
    name: r.name,
    notify: r.notify,
    browser: r.notify.includes("browser"),
    priority: r.name === "agent needs me" ? "high" : null,
    rule,
  };
}

function err(
  code: "bad_request" | "not_found" | "conflict" | "internal",
  message: string,
): Response {
  return { error: { code, message } };
}

function isFiniteValue(
  v: Scalar,
): v is number | boolean | "NaN" | "Inf" | "-Inf" {
  return (
    typeof v === "number" ||
    typeof v === "boolean" ||
    v === "NaN" ||
    v === "Inf" ||
    v === "-Inf"
  );
}

function scalarKind(v: Scalar): string {
  if (typeof v === "number") return "num";
  if (typeof v === "boolean") return "bool";
  if (v === "NaN" || v === "Inf" || v === "-Inf") return "nonfinite";
  return "str";
}

function mergePatch(
  target: { [k: string]: JsonValue },
  patch: { [k: string]: JsonValue },
): { [k: string]: JsonValue } {
  const out = { ...target };
  for (const [k, v] of Object.entries(patch)) {
    if (v === null) delete out[k];
    else if (
      typeof v === "object" &&
      !Array.isArray(v) &&
      typeof out[k] === "object" &&
      out[k] !== null &&
      !Array.isArray(out[k])
    )
      out[k] = mergePatch(out[k] as { [k: string]: JsonValue }, v);
    else out[k] = v;
  }
  return out;
}

function attrAt(
  attrs: { [k: string]: JsonValue },
  path: string[],
): JsonValue | undefined {
  let cur: JsonValue | undefined = attrs;
  for (const p of path) {
    if (cur === null || typeof cur !== "object" || Array.isArray(cur))
      return undefined;
    cur = (cur as { [k: string]: JsonValue })[p];
  }
  return cur;
}

type OrderOp = "lt" | "le" | "gt" | "ge";

const ORDER_OPS: Record<
  OrderOp,
  (a: number | string, b: number | string) => boolean
> = {
  lt: (a, b) => a < b,
  le: (a, b) => a <= b,
  gt: (a, b) => a > b,
  ge: (a, b) => a >= b,
};

/** Milliseconds per unit of a unix timestamp field. */
const UNIX_UNIT_MS: Record<Exclude<TsUnit, "rfc3339">, number> = {
  unix_s: 1e3,
  unix_ms: 1,
  unix_us: 1e-3,
  unix_ns: 1e-6,
};

/** Bucket widths in seconds, as the server labels them. */
const BUCKET_WIDTH_LABEL: Record<number, string> = {
  10: "10s",
  60: "1m",
  3600: "1h",
};

/** A metric value as a number: bools are 0/1, "NaN"/"Inf" are NaN. */
function valueAsNumber(v: Value): number {
  if (typeof v === "number") return v;
  if (typeof v === "boolean") return v ? 1 : 0;
  return NaN;
}

function attrMatches(
  attrs: { [k: string]: JsonValue },
  f: AttrFilter,
): boolean {
  const v = attrAt(attrs, f.path);
  if (f.op === "exists") return v !== undefined;
  if (v === undefined) return false;
  const want = f.value ?? null;
  if (f.op === "eq") return JSON.stringify(v) === JSON.stringify(want);
  if (f.op === "ne") return JSON.stringify(v) !== JSON.stringify(want);
  if (
    typeof v !== typeof want ||
    (typeof v !== "number" && typeof v !== "string")
  )
    return false;
  const a = v as number | string,
    b = want as number | string;
  return ORDER_OPS[f.op](a, b);
}

function looksLikeUnixTime(x: number, now: number): FieldUse | null {
  const nowS = now / 1000;
  const units = [
    ["unix_s", 1],
    ["unix_ms", 1e3],
    ["unix_us", 1e6],
    ["unix_ns", 1e9],
  ] as const;
  for (const [unit, f] of units)
    if (Math.abs(x / f - nowS) < 2 * 365 * 86400)
      return { as: "timestamp", unit };
  return null;
}

export class Store {
  readonly started = Date.now();
  readonly instanceId = `mock-${Math.random().toString(36).slice(2, 10)}`;
  private runs = new Map<string, RunRec>();
  private nextRunId = 1;
  private fields = new Map<string, Map<string, FieldInfo>>();
  private fieldEmitted = new Map<string, number>();
  private rules = new Map<string, IngestRules>();
  private views = new Map<string, View>();
  private alerts = new Map<number, AlertView>();
  private openAlert = new Map<string, number>(); // `${rule}|${run}` → alert id
  private condSince = new Map<string, number>();
  private nextAlertId = 1;
  private mutes: MuteView[] = [];
  /** Like a server with no `[links]` config: the provider defaults. */
  private linkHosts: LinkHost[] = ["claude.ai", "chatgpt.com"].map((host) => ({
    host,
    builtin: true,
  }));
  private resources = new Map<string, ResourceRec>();
  private nextLeaseId = 1;
  private fence = 100;
  private hwm = new Map<string, number>();
  attrIndexes: string[][] = [];
  private listeners = new Set<(c: Change) => void>();
  /** Current time; the scenario moves it while backfilling history. */
  now = () => Date.now();

  onChange(fn: (c: Change) => void): () => void {
    this.listeners.add(fn);
    return () => this.listeners.delete(fn);
  }

  private emit(c: Change) {
    for (const fn of this.listeners) fn(c);
  }

  private settings: ServerSettings = { needs_you_for: "3h" };

  /** `needs_you` for every run, as the server's engine does each pass. */
  private settleNeeds() {
    const now = this.now();
    const maxAgeMs = parseDuration(this.settings.needs_you_for);
    const alerted = new Set(
      [...this.alerts.values()]
        .filter((a) => a.state !== "resolved" && !a.acked)
        .map((a) => a.run),
    );
    for (const r of this.runs.values()) {
      const want = needsYouRule({
        status: r.s.status,
        ageMs: now - parseTs(r.s.status_since),
        maxAgeMs,
        agent: isAgent(r.s.attrs),
        turnEnded: turnEnded(r.s.attrs),
        archived: r.s.archived,
        dismissed: r.s.dismissed,
        alerted: alerted.has(r.s.run),
      });
      if (want === r.s.needs_you) continue;
      r.s = { ...r.s, needs_you: want };
      this.emit({ kind: "run", run: r.s });
    }
  }

  // ------------------------------------------------------------ setup helpers

  declareResource(name: string, capacity: number) {
    this.resources.set(name, { name, capacity, leases: [] });
  }

  putViewDirect(v: View) {
    this.views.set(viewScopeKey(v.scope), v);
  }

  // ------------------------------------------------------------ ingest

  ingest(batch: Batch): Extract<Reply, { reply: "ingested" }> {
    let accepted = 0,
      duplicates = 0;
    const rejected: Rejected[] = [];
    batch.messages.forEach((m, index) => {
      if (batch.origin && m.seq != null) {
        const h = this.hwm.get(batch.origin.relay) ?? -1;
        if (m.seq <= h) {
          duplicates++;
          return;
        }
        this.hwm.set(batch.origin.relay, m.seq);
      }
      try {
        this.ingestOne(m);
        accepted++;
      } catch (e) {
        rejected.push({
          index,
          message: e instanceof Error ? e.message : String(e),
        });
      }
    });
    return { reply: "ingested", accepted, duplicates, rejected };
  }

  private runRec(ref: string, at: number): RunRec {
    let r = this.runs.get(ref);
    if (!r) {
      if (!/^[A-Za-z0-9._-]+\/.+$/.test(ref))
        throw new Error(`bad run ref ${JSON.stringify(ref)}`);
      const ts = toRfc3339(at);
      r = {
        s: {
          id: this.nextRunId++,
          run: ref,
          title: null,
          title_by_user: false,
          owner: null,
          project: null,
          archived: false,
          archived_at: null,
          waiting_on: null,
          dismissed: false,
          needs_you: false,
          lock: null,
          status: "running",
          status_since: ts,
          reason: null,
          first_seen: ts,
          last_seen: ts,
          n: 0,
          attrs: {},
          latest: {},
        },
        series: new Map(),
        events: [],
        reported: "running",
        expectMs: DEFAULT_EXPECT_MS,
        silentAfterMs: DEFAULT_SILENT_MS,
        lastAny: at,
        lastActivity: at,
        alive: null,
        archivedSelf: false,
        producerTitle: null,
        userTitle: null,
        isNew: true,
      };
      this.runs.set(ref, r);
      this.addEvent(r, {
        ts,
        level: "info",
        name: "status",
        msg: "→ running",
        attrs: { status: "running", from: null, reason: null },
      });
    }
    return r;
  }

  private addEvent(r: RunRec, ev: Omit<EventView, "run">) {
    const e: EventView = { run: r.s.run, ...ev };
    r.events.push(e);
    if (r.events.length > 5000) r.events.splice(0, r.events.length - 5000);
    this.emit({ kind: "event", event: e });
  }

  private setStatus(
    r: RunRec,
    given: RunStatus,
    at: number,
    reason: string | null,
  ) {
    // As the server derives it: waiting for a lock beats quiet or idle.
    const waitsForLock = r.s.lock !== null && !r.s.lock.holding;
    const status =
      waitsForLock && ["running", "idle", "silent"].includes(given)
        ? "queued"
        : given;
    if (r.s.status === status && r.s.reason === reason) return;
    const from = r.s.status;
    r.s = {
      ...r.s,
      status,
      status_since: from === status ? r.s.status_since : toRfc3339(at),
      // A dismissal lasts until the status changes (as on the server).
      dismissed: from === status && r.s.dismissed,
      reason,
    };
    if (from !== status) {
      this.addEvent(r, {
        ts: toRfc3339(at),
        level:
          status === "error"
            ? "error"
            : status === "needs_input" ||
                status === "lost" ||
                status === "silent"
              ? "warn"
              : "info",
        name: "status",
        msg: reason ? `${from} → ${status}: ${reason}` : `${from} → ${status}`,
        attrs: { status, from, reason },
      });
      if (status === "done" || status === "error" || status === "lost")
        this.releaseHeldBy(r.s.run, at);
    }
  }

  private touchField(
    source: string,
    field: string,
    v: Scalar,
    at: number,
    ruleUse: FieldUse | null,
  ) {
    let m = this.fields.get(source);
    if (!m) this.fields.set(source, (m = new Map()));
    const ts = toRfc3339(at);
    const prev = m.get(field);
    const kind = scalarKind(v);
    const seen = { ...(prev?.seen ?? {}) };
    seen[kind] = (seen[kind] ?? 0) + 1;
    const samples = [...(prev?.samples ?? []), v].slice(-5);
    const rule = this.rules.get(source)?.fields[field] ?? null;
    let suggestion: FieldUse | null = null;
    if (
      typeof v === "number" &&
      /^(time|ts|timestamp|t|.*_time|.*_at)$/.test(field)
    )
      suggestion = looksLikeUnixTime(v, this.now());
    else if (typeof v === "number" && field === "step")
      suggestion = { as: "step" };
    else if (typeof v === "string" && field === "level")
      suggestion = { as: "level" };
    else if (typeof v === "string" && (field === "msg" || field === "message"))
      suggestion = { as: "message" };
    void ruleUse;
    const info: FieldInfo = {
      source,
      field,
      seen,
      first_seen: prev?.first_seen ?? ts,
      last_seen: ts,
      samples,
      rule,
      suggestion,
    };
    m.set(field, info);
    const key = `${source}\u0000${field}`;
    const last = this.fieldEmitted.get(key) ?? 0;
    const newKind =
      !prev || Object.keys(prev.seen).length !== Object.keys(seen).length;
    if (newKind || at - last > 5_000) {
      this.fieldEmitted.set(key, at);
      this.emit({ kind: "field", field: info });
    }
  }

  private addPoints(
    r: RunRec,
    at: number,
    step: number | null,
    values: [string, Value][],
  ) {
    if (values.length === 0) return;
    const n = r.s.n;
    r.s = { ...r.s, n: n + 1 };
    const ts_us = Math.round(at * 1000);
    const latest = { ...r.s.latest };
    for (const [name, value] of values) {
      let s = r.series.get(name);
      const isNew = !s;
      if (!s)
        r.series.set(name, (s = { ts_us: [], n: [], step: [], value: [] }));
      s.ts_us.push(ts_us);
      s.n.push(n);
      s.step.push(step);
      s.value.push(value);
      latest[name] = value;
      if (isNew)
        this.emit({
          kind: "series_added",
          info: this.seriesInfo(r.s.run, name, s),
        });
      this.emit({
        kind: "points",
        data: {
          shape: "raw",
          run: r.s.run,
          name,
          ts_us: [ts_us],
          n: [n],
          step: [step],
          value: [value],
        },
      });
      if (value === "NaN") this.nanSeen.set(`${r.s.run}|${name}`, at);
    }
    r.s = { ...r.s, latest };
  }

  private nanSeen = new Map<string, number>();

  private seriesInfo(run: string, name: string, s: SeriesRec): SeriesInfo {
    return {
      run,
      name,
      count: s.n.length,
      first: toRfc3339(s.ts_us[0]! / 1000),
      last: toRfc3339(s.ts_us[s.ts_us.length - 1]! / 1000),
      last_value: s.value[s.value.length - 1]!,
    };
  }

  private ingestOne(m: Message) {
    const recv = this.now();
    let at = m.ts ? parseTs(m.ts) : recv;
    if (m.ts && !Number.isFinite(at)) throw new Error("bad ts");
    const { source } = splitRunRef(m.run);
    const r = this.runRec(m.run, at);
    if (m.owner) {
      if (!r.s.owner && m.owner !== m.run) r.s = { ...r.s, owner: m.owner };
      else if (r.s.owner && r.s.owner !== m.owner)
        this.addEvent(r, {
          ts: toRfc3339(at),
          level: "warn",
          name: "owner_conflict",
          msg: `owner ${m.owner} (kept ${r.s.owner})`,
          attrs: { owner: m.owner, kept: r.s.owner },
        });
    }
    r.lastAny = Math.max(r.lastAny, at);
    if (m.kind !== "heartbeat") r.lastActivity = Math.max(r.lastActivity, at);
    const final = r.s.status === "done" || r.s.status === "error";
    // Only an explicit state message reopens a finished run (and unarchives it).
    if (
      final &&
      m.kind === "state" &&
      m.state !== "done" &&
      m.state !== "error"
    ) {
      this.addEvent(r, {
        ts: toRfc3339(at),
        level: "info",
        name: "reopened",
        msg: "a state message reopened the run",
        attrs: { from: r.s.status },
      });
      if (r.archivedSelf) {
        r.archivedSelf = false;
        this.addEvent(r, {
          ts: toRfc3339(at),
          level: "info",
          name: "archived",
          attrs: { archived: false, by: "reopened" },
        });
      }
    }
    switch (m.kind) {
      case "record": {
        const rules = this.rules.get(source)?.fields ?? {};
        const values: [string, Value][] = [];
        let step: number | null = null;
        let level: Level = m.level;
        let msg = m.msg ?? null;
        let state: ReportedState | null = null;
        const attrs: { [k: string]: JsonValue } = {};
        for (const [field, v] of Object.entries(m.fields ?? {})) {
          const rule = rules[field];
          const use: FieldUse = rule?.use ?? { as: "default" };
          this.touchField(source, field, v, at, use);
          const name = rule?.rename ?? cleanFieldName(field);
          switch (use.as) {
            case "default":
              if (isFiniteValue(v)) values.push([name, v]);
              else if (
                /^(ts|time|timestamp)$/.test(field) &&
                Number.isFinite(parseTs(v)) &&
                /[zZ]|[+-]\d\d:\d\d$/.test(v)
              )
                at = parseTs(v);
              else attrs[name] = v;
              break;
            case "metric": {
              const x =
                typeof v === "string" && !isFiniteValue(v) ? Number(v) : v;
              if (typeof x === "number" && Number.isFinite(x))
                values.push([name, x]);
              else if (isFiniteValue(x as Scalar))
                values.push([name, x as Value]);
              break;
            }
            case "attr":
              attrs[name] = v as JsonValue;
              break;
            case "timestamp": {
              const x = typeof v === "number" ? v : Number(v);
              const ms =
                use.unit === "rfc3339"
                  ? parseTs(String(v))
                  : x * UNIX_UNIT_MS[use.unit];
              if (Number.isFinite(ms)) at = ms;
              break;
            }
            case "step":
              if (typeof v === "number") step = v;
              break;
            case "level":
              if (
                typeof v === "string" &&
                (LEVELS as string[]).includes(v.toLowerCase())
              )
                level = v.toLowerCase() as Level;
              break;
            case "message":
              msg = String(v);
              break;
            case "state":
              if (
                typeof v === "string" &&
                ["running", "idle", "needs_input", "error", "done"].includes(v)
              )
                state = v as ReportedState;
              break;
            case "ignore":
              break;
          }
        }
        if (Object.keys(attrs).length) this.patchAttrs(r, attrs, at);
        this.addPoints(r, at, step, values);
        if (msg)
          this.addEvent(r, {
            ts: toRfc3339(at),
            level,
            name: "log",
            msg,
            ...(m.stream ? { attrs: { stream: m.stream } } : {}),
          });
        if (state) r.reported = state;
        break;
      }
      case "metric":
        this.addPoints(r, at, m.step ?? null, Object.entries(m.values));
        break;
      case "state":
        r.reported = m.state;
        this.setStatus(r, m.state, at, m.reason ?? null);
        break;
      case "event":
        this.addEvent(r, {
          ts: toRfc3339(at),
          level: m.level,
          name: m.name ?? null,
          msg: m.msg ?? null,
          ...(m.attrs ? { attrs: m.attrs } : {}),
        });
        break;
      case "heartbeat":
        if (m.expect) r.expectMs = parseDuration(m.expect) || r.expectMs;
        if (m.alive != null) r.alive = m.alive;
        // Process stats are series, but not activity (lastActivity is untouched above).
        if (m.stats) this.addPoints(r, at, null, Object.entries(m.stats));
        break;
      case "run":
        if (m.title != null) {
          r.producerTitle = m.title;
          r.s = { ...r.s, title: r.userTitle ?? m.title };
        }
        if (m.attrs) this.patchAttrs(r, m.attrs, at);
        if (m.expect) r.expectMs = parseDuration(m.expect) || r.expectMs;
        if (m.silent_after)
          r.silentAfterMs = parseDuration(m.silent_after) || r.silentAfterMs;
        break;
    }
    r.s = {
      ...r.s,
      last_seen: toRfc3339(Math.max(parseTs(r.s.last_seen), at)),
    };
    this.derive(r, recv);
    this.refreshProject(r);
    if (r.isNew) {
      r.isNew = false;
      // A new run arriving in an archived project brings the project back.
      if (r.s.project && this.projectArchived.has(r.s.project))
        this.setProjectArchived(r.s.project, false, "new_run", at, r);
    }
    this.syncArchived(r);
    this.emit({ kind: "run", run: r.s });
    this.emitProjects();
  }

  private patchAttrs(r: RunRec, patch: { [k: string]: JsonValue }, at: number) {
    const before = r.s.attrs;
    const after = mergePatch(before, patch);
    for (const k of Object.keys(patch)) {
      if (
        JSON.stringify(before[k]) !== JSON.stringify(after[k]) &&
        before[k] !== undefined
      )
        this.addEvent(r, {
          ts: toRfc3339(at),
          level: "debug",
          name: "attr_changed",
          attrs: { key: k, from: before[k] ?? null, to: after[k] ?? null },
        });
    }
    r.s = { ...r.s, attrs: after };
  }

  /** Work out silent / lost from timing; back to the reported state when activity resumes. */
  private derive(r: RunRec, now: number): boolean {
    const st = r.s.status;
    if (r.reported === "done" || r.reported === "error") {
      if (st !== r.reported) {
        this.setStatus(r, r.reported, now, r.s.reason);
        return true;
      }
      return false;
    }
    let want: RunStatus = r.reported;
    if (now - r.lastAny > 3 * r.expectMs) want = "lost";
    else if (
      r.reported === "running" &&
      r.alive === true &&
      now - r.lastActivity > r.silentAfterMs
    )
      want = "silent";
    if (want !== st) {
      this.setStatus(
        r,
        want,
        now,
        want === "lost" || want === "silent" ? null : r.s.reason,
      );
      return true;
    }
    return false;
  }

  // ------------------------------------------------------------ timer wheel

  tick() {
    const now = this.now();
    for (const r of this.runs.values())
      if (this.derive(r, now)) this.emit({ kind: "run", run: r.s });
    this.expireLeases(now);
    this.evalAlerts(now);
    this.emitProjects();
    for (const m of this.mutes.filter((m) => parseTs(m.until) <= now))
      this.emit({ kind: "unmuted", target: m.target });
    this.mutes = this.mutes.filter((m) => parseTs(m.until) > now);
  }

  private evalAlerts(now: number) {
    for (const rule of RULES) {
      for (const r of this.runs.values()) {
        const { source } = splitRunRef(r.s.run);
        if (rule.source && !globMatch(rule.source, source)) continue;
        if (rule.agent && !isAgent(r.s.attrs)) continue;
        if (rule.turnEnded && !turnEnded(r.s.attrs)) continue;
        let cond = false;
        let since = now;
        if (rule.states) {
          cond = rule.states.includes(r.s.status);
          since = parseTs(r.s.status_since);
        } else if (rule.nanMetric) {
          for (const [name, v] of Object.entries(r.s.latest)) {
            if (globMatch(rule.nanMetric, name) && v === "NaN") {
              cond = true;
              since = this.nanSeen.get(`${r.s.run}|${name}`) ?? now;
            }
          }
        } else if (rule.waitingForMs) {
          for (const res of this.resources.values())
            for (const l of res.leases)
              if (
                l.v.holder === r.s.run &&
                l.v.state.state === "queued" &&
                now - parseTs(l.v.requested) > rule.waitingForMs
              ) {
                cond = true;
                since = parseTs(l.v.requested) + rule.waitingForMs;
              }
        }
        const key = `${rule.name}|${r.s.run}`;
        const openId = this.openAlert.get(key);
        if (cond) {
          const state: AlertState =
            now - since >= rule.forMs ? "firing" : "pending";
          const cur =
            openId !== undefined ? this.alerts.get(openId) : undefined;
          if (!cur) {
            const a: AlertView = {
              id: this.nextAlertId++,
              rule: rule.name,
              run: r.s.run,
              state,
              since: toRfc3339(since),
              acked: false,
              message: rule.message(r),
              notify: rule.notify,
              browser:
                rule.notify.includes("browser") &&
                this.priorityOf(r.s.project) !== "hidden",
            };
            this.alerts.set(a.id, a);
            this.openAlert.set(key, a.id);
            this.emit({ kind: "alert", alert: a });
          } else if (cur.state !== state) {
            const a = {
              ...cur,
              state,
              since: state === "firing" ? toRfc3339(now) : cur.since,
            };
            this.alerts.set(a.id, a);
            this.emit({ kind: "alert", alert: a });
          }
        } else if (openId !== undefined) {
          const cur = this.alerts.get(openId)!;
          const a: AlertView = {
            ...cur,
            state: "resolved",
            since: toRfc3339(now),
          };
          this.alerts.set(a.id, a);
          this.openAlert.delete(key);
          this.emit({ kind: "alert", alert: a });
        }
      }
    }
    // Keep history bounded.
    if (this.alerts.size > 300) {
      const ids = [...this.alerts.keys()].sort((a, b) => a - b);
      for (const id of ids.slice(0, this.alerts.size - 300))
        if (this.alerts.get(id)!.state === "resolved") this.alerts.delete(id);
    }
  }

  // ------------------------------------------------------------ leases

  private resourceView(res: ResourceRec): ResourceView {
    const holders = res.leases
      .filter((l) => l.v.state.state === "granted")
      .map((l) => l.v);
    const queue = res.leases
      .filter((l) => l.v.state.state === "queued")
      .map((l) => l.v);
    return { name: res.name, capacity: res.capacity, holders, queue };
  }

  private regrant(res: ResourceRec, now: number) {
    const changed: LeaseRec[] = [];
    res.leases = res.leases.filter(
      (l) => l.v.state.state === "granted" || l.v.state.state === "queued",
    );
    const queued = res.leases
      .filter((l) => l.v.state.state === "queued")
      .sort(
        (a, b) =>
          b.v.priority - a.v.priority ||
          parseTs(a.v.requested) - parseTs(b.v.requested),
      );
    for (const l of queued) {
      const holders = res.leases.filter((x) => x.v.state.state === "granted");
      const exclusiveHeld = holders.some((h) => h.v.mode === "exclusive");
      const ok =
        l.v.mode === "exclusive"
          ? holders.length === 0
          : !exclusiveHeld && holders.length < res.capacity;
      if (!ok) break; // the front of the queue blocks later requests (no starvation)
      l.v = {
        ...l.v,
        state: {
          state: "granted",
          fence: ++this.fence,
          granted: toRfc3339(now),
        },
        expires: toRfc3339(now + l.ttlMs),
      };
      changed.push(l);
    }
    let pos = 1;
    for (const l of res.leases
      .filter((x) => x.v.state.state === "queued")
      .sort(
        (a, b) =>
          b.v.priority - a.v.priority ||
          parseTs(a.v.requested) - parseTs(b.v.requested),
      )) {
      if (l.v.state.state === "queued" && l.v.state.position !== pos) {
        l.v = { ...l.v, state: { state: "queued", position: pos } };
        changed.push(l);
      }
      pos++;
    }
    for (const l of changed) this.emit({ kind: "lease", lease: l.v });
    this.emit({ kind: "resource", resource: this.resourceView(res) });
    this.syncRunLocks();
  }

  /** As the server does: each run's `lock`, and `queued` while it waits for one. */
  private syncRunLocks() {
    const leases = [...this.resources.values()].flatMap((res) => res.leases);
    this.runs.forEach((r) => {
      const mine = leases.filter((l) => l.v.holder === r.s.run);
      const waiting = mine.find((l) => l.v.state.state === "queued");
      const held = mine.find((l) => l.v.state.state === "granted");
      const lock: RunLock | null = waiting
        ? {
            resource: waiting.v.resource,
            holding: false,
            since: waiting.v.requested,
            position:
              waiting.v.state.state === "queued"
                ? waiting.v.state.position
                : null,
          }
        : held && held.v.state.state === "granted"
          ? {
              resource: held.v.resource,
              holding: true,
              since: held.v.state.granted,
              position: null,
            }
          : null;
      if (JSON.stringify(lock) === JSON.stringify(r.s.lock)) return;
      const final = r.s.status === "done" || r.s.status === "error";
      const status = final
        ? r.s.status
        : lock && !lock.holding
          ? "queued"
          : r.s.status === "queued"
            ? "running"
            : r.s.status;
      r.s = { ...r.s, lock, status };
      this.emit({ kind: "run", run: r.s });
    });
  }

  acquire(
    req: Extract<Command, { cmd: "acquire" }>,
    at = this.now(),
  ): LeaseView {
    let res = this.resources.get(req.resource);
    if (!res) {
      res = { name: req.resource, capacity: 1, leases: [] };
      this.resources.set(req.resource, res);
    }
    const l: LeaseRec = {
      ttlMs: req.ttl
        ? parseDuration(req.ttl) || DEFAULT_TTL_MS
        : DEFAULT_TTL_MS,
      v: {
        id: this.nextLeaseId++,
        resource: req.resource,
        mode: req.mode,
        holder: req.holder,
        state: { state: "queued", position: 0 },
        priority: req.priority ?? 0,
        note: req.note ?? null,
        requested: toRfc3339(at),
        expires: null,
      },
    };
    res.leases.push(l);
    this.regrant(res, at);
    return l.v;
  }

  private findLease(id: number): { res: ResourceRec; l: LeaseRec } | null {
    for (const res of this.resources.values()) {
      const l = res.leases.find((x) => x.v.id === id);
      if (l) return { res, l };
    }
    return null;
  }

  release(id: number, at = this.now()): boolean {
    const f = this.findLease(id);
    if (!f) return false;
    f.l.v = { ...f.l.v, state: { state: "released" }, expires: null };
    this.emit({ kind: "lease", lease: f.l.v });
    this.regrant(f.res, at);
    return true;
  }

  renew(id: number, at = this.now()): LeaseView | null {
    const f = this.findLease(id);
    if (!f) return null;
    if (f.l.v.state.state === "granted") {
      f.l.v = { ...f.l.v, expires: toRfc3339(at + f.l.ttlMs) };
      this.emit({ kind: "lease", lease: f.l.v });
      this.emit({ kind: "resource", resource: this.resourceView(f.res) });
    }
    return f.l.v;
  }

  /** The mock's stand-in for relays renewing every ttl/3: live holders renew. */
  private expireLeases(now: number) {
    for (const res of this.resources.values()) {
      let changed = false;
      for (const l of res.leases) {
        if (l.v.state.state !== "granted" || !l.v.expires) continue;
        const holder = this.runs.get(l.v.holder);
        const live =
          holder &&
          (holder.s.status === "running" ||
            holder.s.status === "silent" ||
            holder.s.status === "idle" ||
            holder.s.status === "needs_input");
        if (live && parseTs(l.v.expires) - now < (l.ttlMs * 2) / 3) {
          l.v = { ...l.v, expires: toRfc3339(now + l.ttlMs) };
          this.emit({ kind: "lease", lease: l.v });
          changed = true;
        } else if (parseTs(l.v.expires) <= now) {
          l.v = { ...l.v, state: { state: "expired" }, expires: null };
          this.emit({ kind: "lease", lease: l.v });
          changed = true;
        }
      }
      if (changed) this.regrant(res, now);
    }
  }

  private releaseHeldBy(run: string, at: number) {
    for (const res of this.resources.values()) {
      let changed = false;
      for (const l of res.leases) {
        if (
          l.v.holder === run &&
          (l.v.state.state === "granted" || l.v.state.state === "queued")
        ) {
          l.v = { ...l.v, state: { state: "expired" }, expires: null };
          this.emit({ kind: "lease", lease: l.v });
          changed = true;
        }
      }
      if (changed) this.regrant(res, at);
    }
  }

  // ------------------------------------------------------------ archive

  private projectArchived = new Set<string>();

  /** `RunSummary.archived`: archived itself, or its project is. */
  private syncArchived(r: RunRec): boolean {
    const a =
      r.archivedSelf ||
      (r.s.project !== null && this.projectArchived.has(r.s.project));
    if (a === r.s.archived) return false;
    r.s = {
      ...r.s,
      archived: a,
      archived_at: a ? new Date(this.now()).toISOString() : null,
    };
    return true;
  }

  archiveRun(ref: string, archived: boolean, at = this.now()): boolean {
    const r = this.runs.get(ref);
    if (!r) return false;
    if (r.archivedSelf !== archived) {
      r.archivedSelf = archived;
      this.addEvent(r, {
        ts: toRfc3339(at),
        level: "info",
        name: "archived",
        attrs: { archived, by: "user" },
      });
    }
    this.syncArchived(r);
    this.emit({ kind: "run", run: r.s });
    this.emitProjects();
    return true;
  }

  /** Archive / unarchive a project; the event goes on `eventRun`, or on each of its runs. */
  setProjectArchived(
    id: string,
    archived: boolean,
    by: "user" | "new_run",
    at = this.now(),
    eventRun?: RunRec,
  ) {
    if (archived) this.projectArchived.add(id);
    else this.projectArchived.delete(id);
    for (const r of this.runs.values()) {
      if (r.s.project !== id) continue;
      if (!eventRun)
        this.addEvent(r, {
          ts: toRfc3339(at),
          level: "info",
          name: "archived",
          attrs: { archived, by, project: id },
        });
      if (this.syncArchived(r)) this.emit({ kind: "run", run: r.s });
    }
    if (eventRun)
      this.addEvent(eventRun, {
        ts: toRfc3339(at),
        level: "info",
        name: "archived",
        attrs: { archived, by, project: id },
      });
    this.emitProjects();
  }

  private deleteRunRec(ref: string): boolean {
    const r = this.runs.get(ref);
    if (!r) return false;
    this.runs.delete(ref);
    for (const x of this.runs.values())
      if (x.s.owner === ref) {
        x.s = { ...x.s, owner: null };
        this.refreshProject(x);
        this.syncArchived(x);
        this.emit({ kind: "run", run: x.s });
      }
    this.emit({ kind: "run_removed", id: r.s.id, run: ref });
    return true;
  }

  deleteProject(id: string): number {
    const refs = [...this.runs.values()]
      .filter((r) => r.s.project === id)
      .map((r) => r.s.run);
    for (const ref of refs) this.deleteRunRec(ref);
    this.projectSettings.delete(id);
    this.projectArchived.delete(id);
    this.emitProjects();
    return refs.length;
  }

  // ------------------------------------------------------------ projects

  private projectSettings = new Map<
    string,
    { priority: ProjectPriority; label: string | null }
  >();
  private projectEmitted = new Map<string, string>();

  setProjectDirect(
    id: string,
    priority: ProjectPriority,
    label: string | null = null,
  ) {
    this.projectSettings.set(id, { priority, label });
  }

  priorityOf(id: string | null): ProjectPriority {
    return id === null
      ? "normal"
      : (this.projectSettings.get(id)?.priority ?? "normal");
  }

  /** Own `attrs.project`, else the nearest owner's. */
  private projectOf(r: RunRec): string | null {
    const seen = new Set<string>();
    let cur: RunRec | undefined = r;
    while (cur && !seen.has(cur.s.run)) {
      const p = cur.s.attrs.project;
      if (typeof p === "string" && p) return p;
      seen.add(cur.s.run);
      cur = cur.s.owner ? this.runs.get(cur.s.owner) : undefined;
    }
    return null;
  }

  /** Recompute a run's project and, if it changed, its children's (they inherit). */
  private refreshProject(r: RunRec, depth = 0) {
    const p = this.projectOf(r);
    if (p !== r.s.project) {
      r.s = { ...r.s, project: p };
      this.syncArchived(r);
      if (depth > 0) this.emit({ kind: "run", run: r.s });
    }
    if (depth > 20) return;
    for (const c of this.runs.values())
      if (c.s.owner === r.s.run && c.s.project !== this.projectOf(c))
        this.refreshProject(c, depth + 1);
  }

  private projectInfos(includeArchived = true): ProjectInfo[] {
    const by = new Map<string, RunRec[]>();
    for (const r of this.runs.values()) {
      if (!r.s.project) continue;
      const list = by.get(r.s.project);
      if (list) list.push(r);
      else by.set(r.s.project, [r]);
    }
    const out: ProjectInfo[] = [];
    for (const [id, list] of by) {
      const set = this.projectSettings.get(id);
      const own = list.filter((r) => r.s.attrs.project === id);
      const repo = own
        .map((r) => r.s.attrs.project_name)
        .find((x): x is string => typeof x === "string");
      const roots = [
        ...new Set(
          own
            .map((r) => r.s.attrs.project_root)
            .filter((x): x is string => typeof x === "string"),
        ),
      ];
      const needs = list.filter((r) => r.s.needs_you);
      const last = list.reduce(
        (m, r) => Math.max(m, parseTs(r.s.last_seen)),
        0,
      );
      out.push({
        id,
        name: set?.label ?? repo ?? (id.split("/").pop() || id),
        priority: set?.priority ?? "normal",
        label: set?.label ?? null,
        roots,
        runs: list.length,
        active: list.filter((r) => isActive(r.s)).length,
        needs_you: needs.length,
        last_seen: last ? toRfc3339(last) : null,
        archived: this.projectArchived.has(id),
      });
    }
    return sortProjects(includeArchived ? out : out.filter((p) => !p.archived));
  }

  /** Send `project` updates for projects whose info changed. */
  private emitProjects() {
    this.settleNeeds();
    const infos = this.projectInfos();
    const ids = new Set(infos.map((p) => p.id));
    // A project whose last run left: one update with runs: 0 (the reply leaves it out).
    for (const [id, key] of this.projectEmitted) {
      if (ids.has(id)) continue;
      this.projectEmitted.delete(id);
      const last = JSON.parse(key) as ProjectInfo;
      this.emit({
        kind: "project",
        project: { ...last, runs: 0, active: 0, needs_you: 0, last_seen: null },
      });
    }
    for (const p of infos) {
      const key = JSON.stringify({ ...p, last_seen: null });
      if (this.projectEmitted.get(p.id) === key) continue;
      this.projectEmitted.set(p.id, key);
      this.emit({ kind: "project", project: p });
    }
  }

  // ------------------------------------------------------------ queries

  runMatches(f: RunFilter, r: RunSummary): boolean {
    const { source } = splitRunRef(r.run);
    if (f.source && !globMatch(f.source, source)) return false;
    if (f.owner && r.owner !== f.owner) return false;
    if (f.project && r.project !== f.project) return false;
    const arch = f.archived ?? "exclude";
    if (arch === "exclude" && r.archived) return false;
    if (arch === "only" && !r.archived) return false;
    if (f.descendants_of) {
      let cur = r.owner;
      const seen = new Set<string>();
      let found = false;
      while (cur && !seen.has(cur)) {
        if (cur === f.descendants_of) {
          found = true;
          break;
        }
        seen.add(cur);
        cur = this.runs.get(cur)?.s.owner ?? null;
      }
      if (!found) return false;
    }
    if (f.status && f.status.length && !f.status.includes(r.status))
      return false;
    if (f.active && isFinal(r.status)) return false;
    if (f.needs_you && !r.needs_you) return false;
    if (f.started_after && parseTs(r.first_seen) < parseTs(f.started_after))
      return false;
    if (f.started_before && parseTs(r.first_seen) >= parseTs(f.started_before))
      return false;
    for (const a of f.attrs ?? []) if (!attrMatches(r.attrs, a)) return false;
    return true;
  }

  /** The run-level part of an `EventQuery` (one run, its subtree, or all runs narrowed). */
  eventRunMatches(q: EventQuery, r: RunSummary): boolean {
    const arch = q.archived ?? "exclude";
    // One run asked for by name: its events show even if it's archived.
    if (q.run && !q.descendants) return r.run === q.run;
    if (
      q.run &&
      r.run !== q.run &&
      !this.runMatches({ descendants_of: q.run, archived: "include" }, r)
    )
      return false;
    if (!q.run || r.run !== q.run) {
      if (arch === "exclude" && r.archived) return false;
      if (arch === "only" && !r.archived) return false;
    }
    if (q.project && r.project !== q.project) return false;
    if (q.source && !globMatch(q.source, splitRunRef(r.run).source))
      return false;
    return true;
  }

  /** The event-level part: level, name, text. */
  eventMatches(q: EventQuery, e: EventView): boolean {
    if (q.min_level && LEVELS.indexOf(e.level) < LEVELS.indexOf(q.min_level))
      return false;
    if (q.name && e.name !== q.name) return false;
    if (q.text && !(e.msg ?? "").toLowerCase().includes(q.text.toLowerCase()))
      return false;
    return true;
  }

  getRun(ref: string): RunSummary | undefined {
    return this.runs.get(ref)?.s;
  }

  private series(q: SeriesQuery): SeriesData[] {
    const r = this.runs.get(q.run);
    if (!r) return [];
    const names = q.names.length ? q.names : [...r.series.keys()];
    const from = q.from ? parseTs(q.from) * 1000 : -Infinity;
    const to = q.to ? parseTs(q.to) * 1000 : Infinity;
    const out: SeriesData[] = [];
    for (const name of names) {
      const s = r.series.get(name);
      if (!s) continue;
      const idx: number[] = [];
      for (let i = 0; i < s.ts_us.length; i++)
        if (s.ts_us[i]! >= from && s.ts_us[i]! < to) idx.push(i);
      if (idx.length <= q.max_points) {
        out.push({
          shape: "raw",
          run: q.run,
          name,
          ts_us: idx.map((i) => s.ts_us[i]!),
          n: idx.map((i) => s.n[i]!),
          step: idx.map((i) => s.step[i] ?? null),
          value: idx.map((i) => s.value[i]!),
        });
        continue;
      }
      const t0 = s.ts_us[idx[0]!]!,
        t1 = s.ts_us[idx[idx.length - 1]!]!;
      const span = (t1 - t0) / 1e6;
      const width = BUCKET_WIDTHS_S.find((w) => span / w >= q.max_points) ?? 10;
      const buckets = new Map<number, number[]>();
      for (const i of idx) {
        const start = Math.floor(s.ts_us[i]! / 1e6 / width) * width;
        let b = buckets.get(start);
        if (!b) buckets.set(start, (b = []));
        b.push(i);
      }
      const starts = [...buckets.keys()].sort((a, b) => a - b);
      const num = valueAsNumber;
      const agg = (f: (xs: number[]) => number) =>
        starts.map((st) => {
          const xs = buckets
            .get(st)!
            .map((i) => num(s.value[i]!))
            .filter(Number.isFinite);
          const v = xs.length ? f(xs) : NaN;
          return Number.isFinite(v) ? v : ("NaN" as const);
        });
      out.push({
        shape: "buckets",
        run: q.run,
        name,
        width: BUCKET_WIDTH_LABEL[width] ?? "10s",
        ts_us: starts.map((st) => st * 1e6),
        count: starts.map((st) => buckets.get(st)!.length),
        min: agg((xs) => Math.min(...xs)),
        max: agg((xs) => Math.max(...xs)),
        avg: agg((xs) => xs.reduce((a, b) => a + b, 0) / xs.length),
        last: starts.map((st) => {
          const b = buckets.get(st)!;
          return s.value[b[b.length - 1]!]!;
        }),
        last_n: starts.map((st) => {
          const b = buckets.get(st)!;
          return s.n[b[b.length - 1]!]!;
        }),
      });
    }
    return out;
  }

  serverInfo(): ServerInfo {
    return {
      version: "0.0.0-mock",
      protocol: 1,
      instance_id: this.instanceId,
      started: toRfc3339(this.started),
      host: "mock-host",
      app_schemes: ["claude"],
    };
  }

  query(q: Query): Response {
    switch (q.q) {
      case "runs": {
        let runs = [...this.runs.values()]
          .map((r) => r.s)
          .filter((r) => this.runMatches(q, r));
        runs.sort((a, b) => parseTs(b.first_seen) - parseTs(a.first_seen));
        if (q.limit != null) runs = runs.slice(0, q.limit);
        return { ok: { reply: "runs", runs } };
      }
      case "run": {
        const r = this.runs.get(q.run);
        if (!r) return err("not_found", `no run ${q.run}`);
        const ancestors: string[] = [];
        let cur = r.s.owner;
        while (cur && !ancestors.includes(cur)) {
          ancestors.push(cur);
          cur = this.runs.get(cur)?.s.owner ?? null;
        }
        return {
          ok: {
            reply: "run",
            summary: r.s,
            series: [...r.series.entries()].map(([name, s]) =>
              this.seriesInfo(r.s.run, name, s),
            ),
            children: [...this.runs.values()]
              .map((x) => x.s)
              .filter((x) => x.owner === r.s.run),
            ancestors,
          },
        };
      }
      case "series":
        if (!this.runs.has(q.run)) return err("not_found", `no run ${q.run}`);
        return { ok: { reply: "series", series: this.series(q) } };
      case "events": {
        if (q.run && !this.runs.has(q.run))
          return err("not_found", `no run ${q.run}`);
        const before = q.before ? parseTs(q.before) : Infinity;
        const runs = [...this.runs.values()].filter((r) =>
          this.eventRunMatches(q, r.s),
        );
        const events = runs
          .flatMap((r) => r.events)
          .reverse() // ties: newest written first
          .filter((e) => parseTs(e.ts) < before && this.eventMatches(q, e))
          .sort((a, b) => parseTs(b.ts) - parseTs(a.ts))
          .slice(0, q.limit);
        return { ok: { reply: "events", events } };
      }
      case "alerts": {
        const alerts = [...this.alerts.values()]
          .filter((a) => !q.open_only || a.state !== "resolved")
          .sort((a, b) => b.id - a.id);
        return { ok: { reply: "alerts", alerts } };
      }
      case "resources":
        return {
          ok: {
            reply: "resources",
            resources: [...this.resources.values()].map((r) =>
              this.resourceView(r),
            ),
          },
        };
      case "lease": {
        const f = this.findLease(q.lease);
        return f
          ? { ok: { reply: "lease", ...f.l.v } }
          : err("not_found", `no lease ${q.lease}`);
      }
      case "fields":
        return {
          ok: {
            reply: "fields",
            fields: [...(this.fields.get(q.source)?.values() ?? [])],
          },
        };
      case "ingest_rules":
        return {
          ok: {
            reply: "ingest_rules",
            ...(this.rules.get(q.source) ?? { source: q.source, fields: {} }),
          },
        };
      case "views": {
        const views = [...this.views.values()].filter(
          (v) => !q.scope || viewScopeKey(v.scope) === viewScopeKey(q.scope),
        );
        return { ok: { reply: "views", views } };
      }
      case "server":
        return { ok: { reply: "server", ...this.serverInfo() } };
      case "alert_rules":
        return { ok: { reply: "alert_rules", rules: RULES.map(ruleView) } };
      case "mutes":
        return {
          ok: {
            reply: "mutes",
            mutes: this.mutes.filter((m) => parseTs(m.until) > this.now()),
          },
        };
      case "attr_indexes":
        return { ok: { reply: "attr_indexes", paths: this.attrIndexes } };
      case "projects":
        return {
          ok: {
            reply: "projects",
            projects: this.projectInfos(q.include_archived === true),
          },
        };
      case "link_hosts":
        return { ok: { reply: "link_hosts", hosts: this.linkHosts } };
      case "settings":
        return { ok: { reply: "settings", ...this.settings } };
    }
  }

  command(c: Command): Response {
    const ok: Response = { ok: { reply: "ok" } };
    switch (c.cmd) {
      case "ingest": {
        const { cmd: _c, ...batch } = c;
        return { ok: this.ingest(batch) };
      }
      case "ack_alert": {
        const a = this.alerts.get(c.alert);
        if (!a) return err("not_found", `no alert ${c.alert}`);
        const b = { ...a, acked: true };
        this.alerts.set(a.id, b);
        this.emit({ kind: "alert", alert: b });
        return ok;
      }
      case "mute": {
        const ms = parseDuration(c.for);
        if (!Number.isFinite(ms))
          return err("bad_request", `bad duration ${c.for}`);
        const mv: MuteView = {
          target: c.target,
          until: toRfc3339(this.now() + ms),
        };
        this.mutes = [
          ...this.mutes.filter(
            (m) => muteTargetKey(m.target) !== muteTargetKey(c.target),
          ),
          mv,
        ];
        this.emit({ kind: "mute", mute: mv });
        return ok;
      }
      case "unmute": {
        const k = muteTargetKey(c.target);
        if (!this.mutes.some((m) => muteTargetKey(m.target) === k))
          return err("not_found", "not muted");
        this.mutes = this.mutes.filter((m) => muteTargetKey(m.target) !== k);
        this.emit({ kind: "unmuted", target: c.target });
        return ok;
      }
      case "acquire": {
        const l = this.acquire(c);
        return { ok: { reply: "lease", ...l } };
      }
      case "renew": {
        const l = this.renew(c.lease);
        return l
          ? { ok: { reply: "lease", ...l } }
          : err("not_found", `no lease ${c.lease}`);
      }
      case "release":
        return this.release(c.lease)
          ? ok
          : err("not_found", `no lease ${c.lease}`);
      case "put_ingest_rules": {
        const { cmd: _c, ...rules } = c;
        this.rules.set(rules.source, rules);
        const m = this.fields.get(rules.source);
        if (m)
          for (const [k, f] of m) {
            const nf = { ...f, rule: rules.fields[k] ?? null };
            m.set(k, nf);
            this.emit({ kind: "field", field: nf });
          }
        return ok;
      }
      case "put_view": {
        const { cmd: _c, ...view } = c;
        this.views.set(viewScopeKey(view.scope), view);
        this.emit({ kind: "view", view });
        return ok;
      }
      case "delete_view": {
        const k = viewScopeKey(c.scope);
        const v = this.views.get(k);
        if (!v) return err("not_found", "no such view");
        this.views.delete(k);
        this.emit({ kind: "view_removed", scope: c.scope });
        return ok;
      }
      case "create_attr_index":
        if (
          !this.attrIndexes.some(
            (p) => JSON.stringify(p) === JSON.stringify(c.path),
          )
        )
          this.attrIndexes.push(c.path);
        return ok;
      case "drop_attr_index":
        this.attrIndexes = this.attrIndexes.filter(
          (p) => JSON.stringify(p) !== JSON.stringify(c.path),
        );
        return ok;
      case "put_project": {
        this.projectSettings.set(c.id, {
          priority: c.priority,
          label: c.label ?? null,
        });
        this.emitProjects();
        return ok;
      }
      case "delete_run":
        if (!this.deleteRunRec(c.run))
          return err("not_found", `no run ${c.run}`);
        this.emitProjects();
        return ok;
      case "set_run_title": {
        const r = this.runs.get(c.run);
        if (!r) return err("not_found", `no run ${c.run}`);
        const t = c.title?.trim().replace(/s+/g, " ") || null;
        r.userTitle = t;
        r.s = {
          ...r.s,
          title: t ?? r.producerTitle,
          title_by_user: t !== null,
        };
        this.emit({ kind: "run", run: r.s });
        return ok;
      }
      case "adopt_runs": {
        if (!this.runs.has(c.from) || !this.runs.has(c.to))
          return err(
            "not_found",
            `no run ${this.runs.has(c.from) ? c.to : c.from}`,
          );
        // The open children move (the real server also keeps them there).
        const kids = [...this.runs.values()].filter(
          (r) =>
            r.s.owner === c.from &&
            r.s.run !== c.to &&
            r.s.status !== "done" &&
            r.s.status !== "error",
        );
        kids.forEach((r) => {
          r.s = { ...r.s, owner: c.to };
          this.emit({ kind: "run", run: r.s });
        });
        return { ok: { reply: "adopted", runs: kids.length } };
      }
      case "set_link_host": {
        const host = c.host.trim().toLowerCase();
        const builtin = this.linkHosts.some(
          (h) => h.host === host && h.builtin,
        );
        if (builtin && !c.allowed)
          return err("bad_request", `${host} is allowed by the config`);
        const rest = this.linkHosts.filter((h) => h.host !== host);
        this.linkHosts =
          c.allowed || builtin ? [...rest, { host, builtin }] : rest;
        this.emit({ kind: "link_hosts", hosts: this.linkHosts });
        return ok;
      }
      case "dismiss_run": {
        const r = this.runs.get(c.run);
        if (!r) return err("not_found", `no run ${c.run}`);
        r.s = { ...r.s, dismissed: c.dismissed };
        this.emit({ kind: "run", run: r.s });
        return ok;
      }
      case "archive_run":
        return this.archiveRun(c.run, c.archived)
          ? ok
          : err("not_found", `no run ${c.run}`);
      case "archive_project":
        this.setProjectArchived(c.id, c.archived, "user");
        return ok;
      case "delete_project":
        return { ok: { reply: "deleted", runs: this.deleteProject(c.id) } };
      case "put_settings": {
        const ms = parseDuration(c.needs_you_for);
        if (!(ms >= 60_000 && ms <= 48 * 3_600_000))
          return err("bad_request", "needs_you_for must be 1m to 48h");
        this.settings = { needs_you_for: c.needs_you_for };
        this.emit({ kind: "settings", settings: this.settings });
        return ok;
      }
    }
  }

  handle(req: Request): Response {
    try {
      if ("query" in req) return this.query(req.query);
      const out = this.command(req.command);
      // The server works out "needs you" in the same commit.
      this.emitProjects();
      return out;
    } catch (e) {
      return err("internal", e instanceof Error ? e.message : String(e));
    }
  }
}
