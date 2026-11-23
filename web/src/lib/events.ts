// Readable text for the events the server and relay record themselves
// (claudash-proto `api::events`). Other names fall back to msg + attrs.
import type { EventView } from "../gen/EventView";
import type { JsonValue } from "../gen/serde_json/JsonValue";
import type { RunStatus } from "../gen/RunStatus";
import { STATUS_LABEL } from "./status";
import { jsonToString } from "./values";

export const EVENT_NAMES = [
  "status",
  "reopened",
  "attr_changed",
  "owner_conflict",
  "owner_cycle",
  "alert",
  "alert_notify_failed",
  "log",
  "exit",
  "tool_use",
  "relay_dropped",
  "parse_errors",
  "archived",
] as const;

export interface EventText {
  /** Short label shown before the text (the event name, or nothing for plain logs). */
  tag: string | null;
  text: string;
  /** Monospace block (stderr tail, samples). */
  block: string | null;
  /** Status badge to show (status events). */
  status: RunStatus | null;
  /** Attrs not already shown in `text`; null if none. */
  rest: { [k: string]: JsonValue } | null;
}

function show(v: JsonValue | undefined): string {
  if (v === undefined || v === null) return "∅";
  if (typeof v === "string") return v;
  return JSON.stringify(v);
}

/** Why a run or project was (un)archived (`archived` event `by`). */
type ArchivedBy = "user" | "reopened" | "new_run";

const ARCHIVED_BY: Record<ArchivedBy, string> = {
  user: "by user",
  reopened: "reopened",
  new_run: "new run",
};

function isArchivedBy(v: string): v is ArchivedBy {
  return v in ARCHIVED_BY;
}

function archivedWhy(by: JsonValue | undefined): string {
  if (typeof by !== "string") return "";
  return isArchivedBy(by) ? ARCHIVED_BY[by] : by;
}

/** " · msg", or nothing. */
function withMsg(msg: string): string {
  return msg ? ` · ${msg}` : "";
}

/** The stderr tail of an `exit` event as one block (a string or a list of lines). */
function tailBlock(tail: JsonValue | undefined): string | null {
  if (typeof tail === "string" && tail.trim()) return tail;
  if (Array.isArray(tail)) return tail.map((l) => jsonToString(l)).join("\n");
  return null;
}

function without(
  attrs: { [k: string]: JsonValue } | undefined,
  keys: string[],
): { [k: string]: JsonValue } | null {
  if (!attrs) return null;
  const out: { [k: string]: JsonValue } = {};
  for (const [k, v] of Object.entries(attrs)) if (!keys.includes(k)) out[k] = v;
  return Object.keys(out).length ? out : null;
}

function isStatus(v: JsonValue | undefined): v is RunStatus {
  return typeof v === "string" && v in STATUS_LABEL;
}

function counts(attrs: { [k: string]: JsonValue } | undefined): string {
  if (!attrs) return "";
  return Object.entries(attrs)
    .filter(([, v]) => typeof v === "number")
    .map(([k, v]) => `${k} ${String(v)}`)
    .join(", ");
}

export function describeEvent(e: EventView): EventText {
  const a = e.attrs ?? undefined;
  const msg = e.msg ?? "";
  const base: EventText = {
    tag: e.name ?? null,
    text: msg,
    block: null,
    status: null,
    rest: a && Object.keys(a).length ? a : null,
  };
  switch (e.name) {
    case "status": {
      const from = a?.from;
      const reason = a?.reason;
      const fromText = isStatus(from) ? STATUS_LABEL[from] : null;
      return {
        tag: null,
        status: isStatus(a?.status) ? a.status : null,
        text: [
          fromText ? `from ${fromText}` : "first status",
          typeof reason === "string" && reason ? `· ${reason}` : "",
        ]
          .filter(Boolean)
          .join(" "),
        block: null,
        rest: without(a, ["status", "from", "reason"]),
      };
    }
    case "reopened":
      return {
        ...base,
        text:
          "reopened" +
          (isStatus(a?.from) ? ` (was ${STATUS_LABEL[a.from]})` : "") +
          withMsg(msg),
        rest: without(a, ["from"]),
      };
    case "attr_changed":
      if (a && "key" in a)
        return {
          ...base,
          text: `${show(a.key)}: ${show(a.from)} → ${show(a.to)}`,
          rest: without(a, ["key", "from", "to"]),
        };
      return base;
    case "alert": {
      if (!a) return base;
      const parts = [
        typeof a.rule === "string" ? a.rule : "alert",
        typeof a.state === "string" ? a.state : "",
        a.acked === true ? "(acked)" : "",
      ];
      return {
        ...base,
        text: parts.filter(Boolean).join(" ") + withMsg(msg),
        rest: without(a, ["rule", "state", "acked", "alert"]),
      };
    }
    case "archived": {
      const on = a?.archived === true;
      const why = archivedWhy(a?.by);
      const what =
        typeof a?.project === "string" ? ` (project ${a.project})` : "";
      // "archived by user", "unarchived: new run"
      const sep = on ? " " : ": ";
      return {
        ...base,
        text: (on ? "archived" : "unarchived") + (why ? sep + why : "") + what,
        rest: without(a, ["archived", "by", "project"]),
      };
    }
    case "log":
      return {
        ...base,
        tag: typeof a?.stream === "string" ? a.stream : null,
        rest: without(a, ["stream"]),
      };
    case "exit": {
      const code = a?.code;
      const tail = a?.stderr_tail;
      return {
        ...base,
        text:
          "exited" +
          (code !== undefined && code !== null
            ? ` with code ${show(code)}`
            : "") +
          withMsg(msg),
        block: tailBlock(tail),
        rest: without(a, ["code", "stderr_tail"]),
      };
    }
    case "tool_use": {
      const tool = typeof a?.tool === "string" ? a.tool : null;
      const ms = typeof a?.ms === "number" ? ` · ${a.ms} ms` : "";
      const text =
        tool && msg && msg !== tool ? `${tool}: ${msg}` : (tool ?? msg);
      return {
        ...base,
        text: `${text}${ms}`,
        rest: without(a, ["tool", "ms"]),
      };
    }
    case "relay_dropped":
    case "parse_errors": {
      const c = counts(a);
      const samples = a?.samples;
      return {
        ...base,
        text: [msg, c].filter(Boolean).join(" · ") || e.name,
        block: Array.isArray(samples)
          ? samples.map((s) => jsonToString(s)).join("\n")
          : null,
        rest: without(a, ["samples"]),
      };
    }
    default:
      return base;
  }
}
