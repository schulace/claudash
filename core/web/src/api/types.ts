// Helpers over the generated wire types (src/gen, from claudash-proto via ts-rs).
// Nothing here defines a wire shape; it only narrows the generated ones.
import type { Query } from "../gen/Query";
import type { Reply } from "../gen/Reply";
import type { Update } from "../gen/Update";
import type { Command } from "../gen/Command";
import type { Request } from "../gen/Request";
import type { Response } from "../gen/Response";
import type { ApiError } from "../gen/ApiError";

export type QueryKind = Query["q"];
export type ReplyKind = Reply["reply"];
export type CommandKind = Command["cmd"];

/** The reply variant a query answers with (every query's tag equals its reply's tag). */
export type ReplyFor<Q extends Query> = Extract<Reply, { reply: Q["q"] }>;
export type ReplyOf<K extends ReplyKind> = Extract<Reply, { reply: K }>;
export type UpdateOf<K extends Update["update"]> = Extract<
  Update,
  { update: K }
>;

/**
 * Which reply each command answers with (claudash-proto api.rs doc comments).
 * Exhaustive: a new command is a type error here until it's listed.
 */
export const COMMAND_REPLY = {
  ingest: "ingested",
  ack_alert: "ok",
  mute: "ok",
  unmute: "ok",
  acquire: "lease",
  renew: "lease",
  release: "ok",
  put_ingest_rules: "ok",
  put_view: "ok",
  delete_view: "ok",
  create_attr_index: "ok",
  drop_attr_index: "ok",
  delete_run: "ok",
  put_project: "ok",
  archive_run: "ok",
  set_run_title: "ok",
  dismiss_run: "ok",
  set_link_host: "ok",
  adopt_runs: "adopted",
  archive_project: "ok",
  delete_project: "deleted",
  put_settings: "ok",
} as const satisfies Record<CommandKind, ReplyKind>;

export type CommandReplyKind<C extends Command> =
  (typeof COMMAND_REPLY)[C["cmd"]];
export type ReplyForCommand<C extends Command> = ReplyOf<CommandReplyKind<C>>;

export class ClaudashError extends Error {
  readonly code: ApiError["code"] | "network" | "disconnected" | "protocol";
  constructor(code: ClaudashError["code"], message: string) {
    super(message);
    this.code = code;
    this.name = "ClaudashError";
  }
}

export function queryRequest(query: Query): Request {
  return { query };
}

export function commandRequest(command: Command): Request {
  return { command };
}

/** Unwrap a `Response`, throwing a `ClaudashError` for `{error}`. */
export function unwrap(resp: Response): Reply {
  if ("ok" in resp) return resp.ok;
  throw new ClaudashError(resp.error.code, resp.error.message);
}

/** Unwrap and check the reply's variant. */
export function expectReply<K extends ReplyKind>(
  resp: Response,
  kind: K,
): ReplyOf<K> {
  const r = unwrap(resp);
  if (r.reply !== kind)
    throw new ClaudashError(
      "protocol",
      `expected reply "${kind}", got "${r.reply}"`,
    );
  return r as ReplyOf<K>;
}

/** Stable key for a query, used to share watches and cache entries. */
export function queryKey(q: Query): string {
  return stableStringify(q);
}

export function stableStringify(v: unknown): string {
  if (v === null || typeof v !== "object") return JSON.stringify(v) ?? "null";
  if (Array.isArray(v)) return `[${v.map(stableStringify).join(",")}]`;
  const o = v as { [k: string]: unknown };
  const keys = Object.keys(o)
    .filter((k) => o[k] !== undefined)
    .sort();
  return `{${keys.map((k) => `${JSON.stringify(k)}:${stableStringify(o[k])}`).join(",")}}`;
}
