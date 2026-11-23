import {
  createContext,
  useCallback,
  useContext,
  useMemo,
  useSyncExternalStore,
} from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type { Query } from "../gen/Query";
import type { Command } from "../gen/Command";
import type { Response } from "../gen/Response";
import type { Reply } from "../gen/Reply";
import { rpc } from "./http";
import {
  ClaudashError,
  expectReply,
  queryKey,
  unwrap,
  type ReplyFor,
  type ReplyForCommand,
} from "./types";
import type { ConnState, WatchSnapshot, WsClient } from "./ws";

export const ClientContext = createContext<WsClient | null>(null);

export function useClient(): WsClient {
  const c = useContext(ClientContext);
  if (!c) throw new Error("useClient outside <ClientContext>");
  return c;
}

export function useConnState(): ConnState {
  const c = useClient();
  return useSyncExternalStore(
    useCallback((fn: () => void) => c.onState(fn), [c]),
    () => c.state,
  );
}

export interface WatchResult<R> {
  data: R | undefined;
  error: ClaudashError | undefined;
  loading: boolean;
  stale: boolean;
}

const EMPTY: WatchSnapshot = {
  reply: undefined,
  error: undefined,
  loading: false,
  stale: false,
};

/**
 * Watch a query over the WebSocket: the latest reply with every update
 * applied. Pass `null` to disable. Components watching the same query
 * share one watch.
 */
export function useWatch<Q extends Query>(
  query: Q | null,
): WatchResult<ReplyFor<Q>> {
  const c = useClient();
  const key = query ? queryKey(query) : null;
  // The query object may be rebuilt on every render; the key is stable.
  // eslint-disable-next-line react-hooks/exhaustive-deps
  const q = useMemo(() => query, [key]);
  const subscribe = useCallback(
    (fn: () => void) => (q ? c.subscribe(q, fn) : () => {}),
    [c, q],
  );
  const getSnap = useCallback(() => (q ? c.snapshot(q) : EMPTY), [c, q]);
  const snap = useSyncExternalStore(subscribe, getSnap);
  let error = snap.error;
  let data: ReplyFor<Q> | undefined;
  if (snap.reply && q) {
    if (snap.reply.reply === q.q) data = snap.reply as ReplyFor<Q>;
    else
      error = new ClaudashError(
        "protocol",
        `expected reply "${q.q}", got "${snap.reply.reply}"`,
      );
  }
  return { data, error, loading: snap.loading, stale: snap.stale };
}

/** Send a request over the WebSocket when it's open, otherwise over HTTP. */
async function send(
  c: WsClient,
  request: Parameters<WsClient["call"]>[0],
): Promise<Response> {
  if (c.state === "open") {
    try {
      return await c.call(request);
    } catch (e) {
      if (!(e instanceof ClaudashError) || e.code !== "disconnected") throw e;
    }
  }
  return rpc(request);
}

/** One-off query (no live updates), cached by TanStack Query. */
export function useCall<Q extends Query>(
  query: Q | null,
  opts?: { refetchMs?: number },
) {
  const c = useClient();
  const key = query ? queryKey(query) : "none";
  return useQuery({
    queryKey: ["call", key],
    enabled: query !== null,
    refetchInterval: opts?.refetchMs ?? false,
    queryFn: async (): Promise<ReplyFor<Q>> => {
      if (!query) throw new Error("disabled");
      const resp = await send(c, { query });
      return expectReply(resp, query.q) as ReplyFor<Q>;
    },
  });
}

/**
 * Send commands. `run(cmd)` resolves with the command's reply (throws a
 * `ClaudashError` on `{error}`). One-off queries are refetched after success.
 */
export function useCommand() {
  const c = useClient();
  const qc = useQueryClient();
  const m = useMutation<Reply, ClaudashError, Command>({
    mutationFn: async (command) => unwrap(await send(c, { command })),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: ["call"] });
    },
  });
  const { mutateAsync } = m;
  const run = useCallback(
    <C extends Command>(command: C) =>
      mutateAsync(command) as Promise<ReplyForCommand<C>>,
    [mutateAsync],
  );
  return { run, pending: m.isPending, error: m.error, reset: m.reset };
}

/** A function for one-off queries outside TanStack Query (e.g. paging). */
export function useQueryOnce() {
  const c = useClient();
  return useCallback(
    async <Q extends Query>(query: Q): Promise<ReplyFor<Q>> =>
      expectReply(await send(c, { query }), query.q) as ReplyFor<Q>,
    [c],
  );
}
