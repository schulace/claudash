// WebSocket client for `GET /api/v1/ws`, framing per claudash-proto ws.rs.
//
// - Waits for `hello`, then (re)sends every active watch.
// - `call` → one `reply`; `watch` → `reply`, then `update`s; `cancel` → `ended`.
// - Pings every 20 s; a connection with no traffic for 50 s is dropped.
// - Reconnects with exponential backoff and jitter; re-watches everything.
// - `update: resync` restarts that watch for a fresh first reply.
// - Watches are shared: components watching the same query share one.
import type { ClientFrame } from "../gen/ClientFrame";
import type { ServerFrame } from "../gen/ServerFrame";
import type { Query } from "../gen/Query";
import type { Reply } from "../gen/Reply";
import type { Request } from "../gen/Request";
import type { Response } from "../gen/Response";
import { assertNever } from "../lib/exhaustive";
import { applyUpdate } from "./reducers";
import { ClaudashError, queryKey } from "./types";

export const WS_PATH = "/api/v1/ws";
export const PING_EVERY_MS = 20_000;
export const DEAD_AFTER_MS = 50_000;
export const CALL_TIMEOUT_MS = 30_000;
/** Keep a watch open this long after its last subscriber leaves (navigation churn). */
export const WATCH_LINGER_MS = 3_000;

export type ConnState = "connecting" | "open" | "reconnecting" | "unauthorized";

/** What moves the connection state. */
export type ConnEvent =
  /** A socket is being opened; `fresh`: the first try ever (no hello yet, no failed attempt). */
  | { type: "dial"; fresh: boolean }
  /** The server said hello: live. */
  | { type: "hello" }
  /** The socket closed (or was dropped as dead). */
  | { type: "lost" }
  /** The session check or the auth probe said the login is missing. */
  | { type: "unauthorized" };

/**
 * The connection state machine. Every event leads to the same state
 * whatever the current one is, so `state` is unused today; it's taken so a
 * state-dependent transition is a change here, not at a call site.
 */
export function nextConnState(_state: ConnState, e: ConnEvent): ConnState {
  switch (e.type) {
    case "dial":
      return e.fresh ? "connecting" : "reconnecting";
    case "hello":
      return "open";
    case "lost":
      return "reconnecting";
    case "unauthorized":
      return "unauthorized";
    default:
      return assertNever(e);
  }
}

export interface WatchSnapshot {
  reply: Reply | undefined;
  error: ClaudashError | undefined;
  /** True until the first reply arrives (also after a resync / reconnect, while `reply` keeps the old data). */
  loading: boolean;
  /** Not currently live (disconnected); `reply` is the last one seen. */
  stale: boolean;
}

interface WatchEntry {
  key: string;
  query: Query;
  id: number | null;
  snap: WatchSnapshot;
  listeners: Set<() => void>;
  lingerTimer: ReturnType<typeof setTimeout> | null;
  retryTimer: ReturnType<typeof setTimeout> | null;
}

interface PendingCall {
  frame: ClientFrame & { op: "call" };
  resolve: (r: Response) => void;
  reject: (e: ClaudashError) => void;
  timer: ReturnType<typeof setTimeout> | null;
  sent: boolean;
}

/** Minimal WebSocket surface, so tests can inject a fake. */
export interface SocketLike {
  readonly readyState: number;
  send(data: string): void;
  close(code?: number, reason?: string): void;
  onopen: ((ev: unknown) => void) | null;
  onclose: ((ev: unknown) => void) | null;
  onerror: ((ev: unknown) => void) | null;
  onmessage: ((ev: { data: unknown }) => void) | null;
}

export interface WsClientOptions {
  url: string;
  makeSocket?: (url: string) => SocketLike;
  /** Called when a connection closes before `hello`: is it an auth problem? */
  probeAuth?: () => Promise<"ok" | "unauthorized" | "down">;
  onHello?: (hello: Extract<ServerFrame, { type: "hello" }>) => void;
  random?: () => number;
}

export function defaultWsUrl(): string {
  const proto = location.protocol === "https:" ? "wss:" : "ws:";
  return `${proto}//${location.host}${WS_PATH}`;
}

export function backoffMs(
  attempt: number,
  random: () => number = Math.random,
): number {
  const base = Math.min(30_000, 500 * 2 ** Math.min(attempt, 10));
  return Math.round(base * (0.5 + random() * 0.5));
}

export class WsClient {
  private sock: SocketLike | null = null;
  private nextId = 1;
  private watches = new Map<string, WatchEntry>();
  private byId = new Map<number, WatchEntry>();
  private calls = new Map<number, PendingCall>();
  private queued: PendingCall[] = [];
  private attempt = 0;
  private gotHello = false;
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  private pingTimer: ReturnType<typeof setInterval> | null = null;
  private lastTraffic = 0;
  private stateListeners = new Set<() => void>();
  private _state: ConnState = "connecting";
  private stopped = false;
  hello: Extract<ServerFrame, { type: "hello" }> | null = null;

  constructor(private readonly opts: WsClientOptions) {}

  get state(): ConnState {
    return this._state;
  }

  onState(fn: () => void): () => void {
    this.stateListeners.add(fn);
    return () => this.stateListeners.delete(fn);
  }

  /** The only way the connection state changes. */
  private transition(e: ConnEvent) {
    this.setState(nextConnState(this._state, e));
  }

  private setState(s: ConnState) {
    if (this._state === s) return;
    this._state = s;
    this.stateListeners.forEach((fn) => fn());
    if (s !== "open")
      this.watches.forEach((w) => this.patch(w, { stale: true }));
  }

  start(): void {
    this.stopped = false;
    if (!this.sock) this.connect();
  }

  stop(): void {
    this.stopped = true;
    if (this.reconnectTimer) clearTimeout(this.reconnectTimer);
    this.reconnectTimer = null;
    this.sock?.close(1000, "client stopped");
    this.sock = null;
  }

  /** Show the login page without trying to connect (the session check said so). */
  markUnauthorized(): void {
    this.transition({ type: "unauthorized" });
  }

  /** Reconnect now (after login, or when the tab comes back online). */
  reconnectNow(): void {
    if (this.stopped) return;
    if (this._state === "open") return;
    if (this.reconnectTimer) clearTimeout(this.reconnectTimer);
    this.reconnectTimer = null;
    this.attempt = 0;
    if (!this.sock) this.connect();
  }

  private connect() {
    this.gotHello = false;
    this.transition({
      type: "dial",
      fresh: this.attempt === 0 && !this.hello,
    });
    let sock: SocketLike;
    try {
      sock = this.opts.makeSocket
        ? this.opts.makeSocket(this.opts.url)
        : (new WebSocket(this.opts.url) as unknown as SocketLike);
    } catch {
      this.scheduleReconnect();
      return;
    }
    this.sock = sock;
    sock.onmessage = (ev) => {
      if (this.sock !== sock) return;
      this.lastTraffic = Date.now();
      if (typeof ev.data !== "string") return;
      let frame: ServerFrame;
      try {
        frame = JSON.parse(ev.data) as ServerFrame;
      } catch {
        return;
      }
      this.onFrame(frame);
    };
    sock.onclose = () => {
      if (this.sock !== sock) return;
      this.sock = null;
      this.onDisconnect();
    };
    sock.onerror = () => {
      /* onclose follows */
    };
    sock.onopen = () => {
      this.lastTraffic = Date.now();
    };
  }

  private onDisconnect() {
    if (this.pingTimer) clearInterval(this.pingTimer);
    this.pingTimer = null;
    this.watches.forEach((w) => (w.id = null));
    this.byId.clear();
    this.calls.forEach((c) => {
      if (c.timer) clearTimeout(c.timer);
      c.reject(
        new ClaudashError("disconnected", "connection lost before the reply"),
      );
    });
    this.calls.clear();
    if (this.stopped) return;
    const hadHello = this.gotHello;
    this.transition({ type: "lost" });
    if (!hadHello && this.opts.probeAuth) {
      // NOTE: the probe's answer is applied whenever it comes, even if a
      // `reconnectNow` (after logging in) has dialed again meanwhile; a late
      // "unauthorized" then shows the login page over a socket that may still
      // get its hello. Kept as it was.
      void this.opts.probeAuth().then((r) => {
        if (r === "unauthorized") this.transition({ type: "unauthorized" });
        else this.scheduleReconnect();
      });
    } else this.scheduleReconnect();
  }

  private scheduleReconnect() {
    if (this.stopped || this.reconnectTimer) return;
    const delay = backoffMs(this.attempt++, this.opts.random);
    this.reconnectTimer = setTimeout(() => {
      this.reconnectTimer = null;
      this.connect();
    }, delay);
  }

  private send(frame: ClientFrame): boolean {
    if (!this.sock || !this.gotHello) return false;
    try {
      this.sock.send(JSON.stringify(frame));
      return true;
    } catch {
      return false;
    }
  }

  private onFrame(f: ServerFrame) {
    switch (f.type) {
      case "hello": {
        this.hello = f;
        this.gotHello = true;
        this.attempt = 0;
        this.opts.onHello?.(f);
        this.transition({ type: "hello" });
        if (this.pingTimer) clearInterval(this.pingTimer);
        this.pingTimer = setInterval(() => this.ping(), PING_EVERY_MS);
        [...this.watches.values()]
          .filter((w) => w.listeners.size > 0 || w.lingerTimer)
          .forEach((w) => this.sendWatch(w));
        const q = this.queued;
        this.queued = [];
        q.forEach((c) => this.sendCall(c));
        return;
      }
      case "pong":
        return;
      case "reply": {
        const call = this.calls.get(f.id);
        if (call) {
          this.calls.delete(f.id);
          if (call.timer) clearTimeout(call.timer);
          call.resolve(f.response);
          return;
        }
        const w = this.byId.get(f.id);
        if (!w) return;
        if ("ok" in f.response)
          this.patch(w, {
            reply: f.response.ok,
            error: undefined,
            loading: false,
            stale: false,
          });
        else
          this.patch(w, {
            error: new ClaudashError(
              f.response.error.code,
              f.response.error.message,
            ),
            loading: false,
            stale: false,
          });
        return;
      }
      case "update": {
        const w = this.byId.get(f.id);
        if (!w) return;
        if (!w.snap.reply) return; // updates before the first reply: ignore (a resync will follow if needed)
        const next = applyUpdate(w.query, w.snap.reply, f.update);
        if (next === "resync") this.rewatch(w);
        else if (next !== w.snap.reply) this.patchBatched(w, { reply: next });
        return;
      }
      case "ended": {
        const w = this.byId.get(f.id);
        if (!w) return;
        this.byId.delete(f.id);
        w.id = null;
        // Ended by the server while still wanted: watch again shortly.
        if (w.listeners.size > 0 && !w.retryTimer) {
          w.retryTimer = setTimeout(() => {
            w.retryTimer = null;
            if (w.listeners.size > 0 && w.id === null) this.sendWatch(w);
          }, 1_000);
        }
        return;
      }
    }
  }

  private ping() {
    if (Date.now() - this.lastTraffic > DEAD_AFTER_MS) {
      this.sock?.close(4000, "no traffic");
      // Some environments never fire onclose for a dead socket.
      const s = this.sock;
      setTimeout(() => {
        if (this.sock === s && s) {
          this.sock = null;
          this.onDisconnect();
        }
      }, 2_000);
      return;
    }
    this.send({ op: "ping" });
  }

  // ------------------------------------------------------------ calls

  call(request: Request): Promise<Response> {
    return new Promise((resolve, reject) => {
      const frame = { op: "call" as const, id: this.nextId++, request };
      const c: PendingCall = {
        frame,
        resolve,
        reject,
        timer: null,
        sent: false,
      };
      if (this._state === "open" && this.gotHello) this.sendCall(c);
      else this.queued.push(c);
    });
  }

  private sendCall(c: PendingCall) {
    this.calls.set(c.frame.id, c);
    c.timer = setTimeout(() => {
      this.calls.delete(c.frame.id);
      c.reject(new ClaudashError("timeout", "no reply within 30 s"));
    }, CALL_TIMEOUT_MS);
    if (!this.send(c.frame)) {
      this.calls.delete(c.frame.id);
      if (c.timer) clearTimeout(c.timer);
      this.queued.push(c);
    } else c.sent = true;
  }

  // ------------------------------------------------------------ watches

  /** Subscribe to a query. The listener runs whenever its snapshot changes. */
  subscribe(query: Query, listener: () => void): () => void {
    const w = this.entry(query);
    w.listeners.add(listener);
    if (w.lingerTimer) {
      clearTimeout(w.lingerTimer);
      w.lingerTimer = null;
    }
    if (w.id === null) this.sendWatch(w);
    return () => {
      w.listeners.delete(listener);
      if (w.listeners.size === 0 && !w.lingerTimer) {
        w.lingerTimer = setTimeout(() => {
          w.lingerTimer = null;
          if (w.listeners.size === 0) this.dropWatch(w);
        }, WATCH_LINGER_MS);
      }
    };
  }

  snapshot(query: Query): WatchSnapshot {
    return this.entry(query).snap;
  }

  /** Number of watches currently registered (for tests and the status line). */
  get watchCount(): number {
    return this.watches.size;
  }

  private entry(query: Query): WatchEntry {
    const key = queryKey(query);
    let w = this.watches.get(key);
    if (!w) {
      w = {
        key,
        query,
        id: null,
        snap: {
          reply: undefined,
          error: undefined,
          loading: true,
          stale: this._state !== "open",
        },
        listeners: new Set(),
        lingerTimer: null,
        retryTimer: null,
      };
      this.watches.set(key, w);
    }
    return w;
  }

  private patch(w: WatchEntry, p: Partial<WatchSnapshot>) {
    w.snap = { ...w.snap, ...p };
    this.dirty.delete(w);
    w.listeners.forEach((fn) => fn());
  }

  private dirty = new Set<WatchEntry>();
  private flushScheduled = false;

  /**
   * Apply an update now but tell components once per animation frame, so a
   * burst of updates (e.g. `project` on every commit) renders once. In a
   * hidden tab, frames don't run: a short timer keeps notifications going.
   */
  private patchBatched(w: WatchEntry, p: Partial<WatchSnapshot>) {
    w.snap = { ...w.snap, ...p };
    const raf =
      typeof requestAnimationFrame === "function" &&
      typeof document !== "undefined";
    if (!raf) {
      w.listeners.forEach((fn) => fn());
      return;
    }
    this.dirty.add(w);
    if (this.flushScheduled) return;
    this.flushScheduled = true;
    const flush = () => {
      this.flushScheduled = false;
      const ws = [...this.dirty];
      this.dirty.clear();
      ws.flatMap((x) => [...x.listeners]).forEach((fn) => fn());
    };
    if (document.visibilityState === "visible") requestAnimationFrame(flush);
    else setTimeout(flush, 100);
  }

  private sendWatch(w: WatchEntry) {
    if (!this.gotHello) return; // sent on hello
    const id = this.nextId++;
    w.id = id;
    this.byId.set(id, w);
    if (w.snap.reply) this.patch(w, { loading: true });
    this.send({ op: "watch", id, query: w.query });
  }

  private rewatch(w: WatchEntry) {
    if (w.id !== null) {
      this.byId.delete(w.id);
      this.send({ op: "cancel", id: w.id });
      w.id = null;
    }
    this.sendWatch(w);
  }

  private dropWatch(w: WatchEntry) {
    if (w.retryTimer) clearTimeout(w.retryTimer);
    if (w.id !== null) {
      this.byId.delete(w.id);
      this.send({ op: "cancel", id: w.id });
    }
    this.watches.delete(w.key);
  }
}
