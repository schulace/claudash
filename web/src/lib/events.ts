// Readable text for the events the server and relay record themselves
// (dash-proto `api::events`). Other names fall back to msg + attrs.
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

const show = (v: JsonValue | undefined): string =>
  v === undefined || v === null
    ? "∅"
    : typeof v === "string"
      ? v
      : JSON.stringify(v);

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
        text: `reopened${isStatus(a?.from) ? ` (was ${STATUS_LABEL[a.from]})` : ""}${msg ? ` · ${msg}` : ""}`,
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
        text: parts.filter(Boolean).join(" ") + (msg ? ` · ${msg}` : ""),
        rest: without(a, ["rule", "state", "acked", "alert"]),
      };
    }
    case "archived": {
      const by = a?.by;
      const on = a?.archived === true;
      const why =
        by === "user"
          ? "by user"
          : by === "reopened"
            ? "reopened"
            : by === "new_run"
              ? "new run"
              : typeof by === "string"
                ? by
                : "";
      const what =
        typeof a?.project === "string" ? ` (project ${a.project})` : "";
      return {
        ...base,
        text: `${on ? "archived" : "unarchived"}${why ? (on ? ` ${why}` : `: ${why}`) : ""}${what}`,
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
        text: `exited${code !== undefined && code !== null ? ` with code ${show(code)}` : ""}${msg ? ` · ${msg}` : ""}`,
        block:
          typeof tail === "string" && tail.trim()
            ? tail
            : Array.isArray(tail)
              ? tail.map((l) => jsonToString(l)).join("\n")
              : null,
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
