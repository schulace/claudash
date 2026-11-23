// Fake producers for the mock backend. They send real ingest `Message`s
// through `Store.ingest`, the same path a relay's batches take.
import type { Message } from "../src/gen/Message";
import type { ReportedState } from "../src/gen/ReportedState";
import type { Scalar } from "../src/gen/Scalar";
import type { JsonValue } from "../src/gen/serde_json/JsonValue";
import type { Level } from "../src/gen/Level";
import { toRfc3339 } from "../src/lib/time";
import type { Store } from "./store";

type Body = Message extends infer M
  ? M extends Message
    ? Omit<M, "run" | "level" | "ts" | "owner" | "seq">
    : never
  : never;

let seq = 0;

/** The level the relay uses for a reported state (design §3.3). */
const STATE_LEVEL: Record<ReportedState, Level> = {
  running: "info",
  idle: "info",
  needs_input: "warn",
  error: "error",
  done: "info",
};

/** Batches done per tick: usually 5, sometimes 4 or 6 so the ETA wobbles. */
function batchStep(): number {
  if (Math.random() < 0.15) return 4;
  if (Math.random() < 0.1) return 6;
  return 5;
}

class Producer {
  constructor(
    protected store: Store,
    readonly run: string,
    readonly owner: string | null,
  ) {}
  send(now: number, level: Level, body: Body) {
    const m = {
      ...body,
      run: this.run,
      level,
      ts: toRfc3339(now),
      seq: ++seq,
      ...(this.owner ? { owner: this.owner } : {}),
    } as Message;
    const r = this.store.ingest({
      v: 1,
      origin: {
        relay: "mock-relay",
        host: "mock",
        pid: 1,
        version: "0.0.0-mock",
      },
      messages: [m],
    });
    if (r.rejected.length) console.warn("mock ingest rejected", r.rejected);
  }
  state(now: number, state: ReportedState, reason?: string) {
    // What `claudash relay run` sends when the wrapped process exits.
    const exit = reason ? /^exit (\d+)(?::\s*(.*))?$/.exec(reason) : null;
    if (exit) {
      const code = Number(exit[1]);
      const tail =
        code === 0
          ? ""
          : `Traceback (most recent call last):\n  File "train.py", line 212, in step\n${exit[2] ?? "error"}`;
      this.send(now, code === 0 ? "info" : "error", {
        kind: "event",
        name: "exit",
        msg: null,
        attrs: { code, stderr_tail: tail },
      });
    }
    const level = STATE_LEVEL[state];
    this.send(now, level, {
      kind: "state",
      state,
      ...(reason ? { reason } : {}),
    });
  }
  record(
    now: number,
    fields: { [k: string]: Scalar },
    level: Level = "info",
    msg?: string,
  ) {
    this.send(now, level, {
      kind: "record",
      stream: "stdout",
      fields,
      ...(msg ? { msg } : {}),
    });
  }
  meta(
    now: number,
    title: string,
    attrs: { [k: string]: JsonValue },
    expect?: string,
    silent_after?: string,
  ) {
    this.send(now, "info", {
      kind: "run",
      title,
      attrs,
      ...(expect ? { expect } : {}),
      ...(silent_after ? { silent_after } : {}),
    });
  }
  heartbeat(now: number, alive = true, stats?: { [k: string]: number }) {
    this.send(now, "trace", {
      kind: "heartbeat",
      expect: "30s",
      alive,
      ...(stats ? { stats } : {}),
    });
  }
}

interface Actor {
  step(now: number): void;
}

const TODO_LISTS = [
  [
    "Read the detector code",
    "Write the migration",
    "Port the loss to Burn",
    "Add golden checks",
    "Run the benches",
    "Update decisions.md",
    "Render the demo video",
  ],
  [
    "Reproduce the NaN",
    "Bisect the commit",
    "Fix the scaler",
    "Re-run training",
    "Write it up",
  ],
  [
    "Split the shards",
    "Re-weight the classes",
    "Train 2 seeds",
    "Compare runs",
  ],
];
const TOOLS = ["Bash", "Read", "Edit", "Grep", "Write", "Glob"];
const PERMISSIONS = [
  "Bash(cargo build --release)",
  "Bash(git push)",
  "Edit(crates/claudash-server/src/store.rs)",
  "Bash(rm -rf target/debug)",
];

/** A Claude Code session: running → needs_input → running → idle, with a todo list. */
class Agent implements Actor {
  private p: Producer;
  private phase = -1;
  private phaseEnd = 0;
  private nextTool = 0;
  private tools = 0;
  private list = 0;
  private done = 0;
  constructor(
    store: Store,
    run: string,
    private title: string,
    private cwd: string,
    private start: number,
    private phases: { state: ReportedState; secs: number }[],
    owner: string | null = null,
    /** What the relay reads from the allowlisted env (design §6.4). */
    private claude: { [k: string]: string } = {},
  ) {
    this.p = new Producer(store, run, owner);
  }
  get ref() {
    return this.p.run;
  }
  step(now: number) {
    if (now < this.start) return;
    if (this.phase < 0) {
      this.p.meta(
        now,
        this.title,
        {
          cwd: this.cwd,
          ...projectAttrs(this.cwd),
          ...this.claude,
          claude_resume: `claude --resume ${this.p.run.slice(12)}`,
          model: "claude-opus-5-5",
          transcript: `~/.claude/projects/${this.p.run.slice(12)}.jsonl`,
        },
        "1h",
      );
      this.phase = 0;
      this.enter(now);
      this.todo(now);
    }
    if (now >= this.phaseEnd) {
      this.phase = (this.phase + 1) % this.phases.length;
      this.enter(now);
    }
    const cur = this.phases[this.phase]!;
    if (cur.state === "running" && now >= this.nextTool) {
      this.nextTool = now + 3000 + Math.random() * 4000;
      const tool = TOOLS[Math.floor(Math.random() * TOOLS.length)]!;
      this.tools++;
      this.p.send(now, "info", {
        kind: "event",
        name: "tool_use",
        msg: `${tool}`,
        attrs: { tool, ms: Math.round(50 + Math.random() * 3000) },
      });
      this.p.record(now, { "tools.calls": this.tools }, "trace");
    }
  }
  private enter(now: number) {
    const ph = this.phases[this.phase]!;
    this.phaseEnd = now + ph.secs * 1000;
    if (ph.state === "needs_input")
      this.p.state(
        now,
        "needs_input",
        `Permission: ${PERMISSIONS[Math.floor(Math.random() * PERMISSIONS.length)]}`,
      );
    else if (ph.state === "idle") {
      this.p.state(now, "idle", "Stop");
      this.done++;
      this.todo(now);
    } else this.p.state(now, ph.state);
  }
  private todo(now: number) {
    let items = TODO_LISTS[this.list % TODO_LISTS.length]!;
    if (this.done > items.length) {
      this.list++;
      this.done = 0;
      items = TODO_LISTS[this.list % TODO_LISTS.length]!;
    }
    const current = items[Math.min(this.done, items.length - 1)]!;
    this.p.record(
      now,
      {
        "todo.total": items.length,
        "todo.done": this.done,
        "todo.in_progress": this.done < items.length ? 1 : 0,
        "todo.current": current,
      },
      "info",
    );
  }
}

/** A training run: epoch / batch / loss / lr and a unix-seconds `time` field. Holds gpu0. */
class Training implements Actor {
  private p: Producer | null = null;
  private k = 0;
  private epoch = 1;
  private batch = 0;
  private nextMsg = 0;
  private nextHb = 0;
  private nextWarn = 0;
  private finishedAt = 0;
  readonly epochs = 30;
  readonly batches = 200;
  private rssPeak = 0;
  private startedAt = 0;
  /** What `claudash relay run` samples (ingest::stats): RSS grows, CPU varies, GPU busy. */
  private stats(now: number): { [k: string]: number } {
    if (!this.startedAt) this.startedAt = now;
    const mins = (now - this.startedAt) / 60_000;
    const rss = Math.round(3.1e9 + mins * 4.5e7 + Math.random() * 1.5e8);
    this.rssPeak = Math.max(this.rssPeak, rss);
    return {
      "proc.rss_bytes": rss,
      "proc.rss_peak_bytes": this.rssPeak,
      "proc.cpu_cores": Number((2.5 + Math.random() * 3).toFixed(2)),
      "proc.read_bytes_per_s": Math.round(4e7 + Math.random() * 6e7),
      "proc.write_bytes_per_s": Math.round(Math.random() * 2e6),
      "proc.count": 9,
      "gpu.proc_mem_bytes": Math.round(7.1e9 + Math.random() * 2e8),
      "gpu.0.util": Number((0.82 + Math.random() * 0.15).toFixed(3)),
      "gpu.0.mem_used_bytes": Math.round(7.6e9 + Math.random() * 2e8),
      "gpu.0.mem_total_bytes": 12e9,
    };
  }
  constructor(
    private store: Store,
    private start: number,
    private owner: string,
    private onFinish: (now: number) => void,
  ) {}
  private begin(now: number) {
    this.k++;
    const name = `train-seg/seg-2026-11-23${String.fromCharCode(96 + this.k)}`;
    this.p = new Producer(this.store, name, this.owner);
    this.epoch = 1;
    this.batch = 0;
    this.p.meta(
      now,
      `segmenter, lr 3e-4, seed ${this.k}`,
      {
        cmd: "cargo run --release --bin train -- --seed " + this.k,
        ...projectAttrs("~/prog/adfucker"),
        cwd: "~/prog/adfucker",
        host: "desktop",
        git: { commit: "80090b7", dirty: false },
        opt: { lr: 3e-4, batch_size: 32, seed: this.k },
      },
      "30s",
      "2m",
    );
    this.p.state(now, "running");
    this.store.acquire(
      {
        cmd: "acquire",
        resource: "gpu0",
        mode: "exclusive",
        holder: name,
        priority: 0,
        note: "train segmenter",
      },
      now,
    );
  }
  step(now: number) {
    if (now < this.start) return;
    if (!this.p) this.begin(now);
    if (this.finishedAt) {
      if (now - this.finishedAt > 45_000) {
        this.finishedAt = 0;
        this.begin(now);
      }
      return;
    }
    const p = this.p!;
    if (now >= this.nextHb) {
      this.nextHb = now + 10_000;
      p.heartbeat(now, true, this.stats(now));
    }
    if (now < this.nextMsg) return;
    this.nextMsg = now + 2000;
    this.batch += batchStep();
    if (this.batch >= this.batches) {
      this.batch = 0;
      p.send(now, "info", {
        kind: "event",
        name: "checkpoint",
        msg: `saved ckpt epoch ${this.epoch}`,
        attrs: { path: `runs/seg/epoch${this.epoch}.ckpt` },
      });
      this.epoch++;
      if (this.epoch > this.epochs) {
        p.state(now, "done", "exit 0");
        this.finishedAt = now;
        this.onFinish(now);
        return;
      }
    }
    const prog = (this.epoch - 1 + this.batch / this.batches) / this.epochs;
    const loss =
      1.8 * Math.exp(-prog * 4) +
      0.12 +
      (Math.random() - 0.5) * 0.06 * (1 - prog * 0.7);
    const lr = 3e-4 * 0.5 * (1 + Math.cos(Math.PI * prog)) + 1e-6;
    p.record(now, {
      epoch: this.epoch,
      epoch_total: this.epochs,
      batch: this.batch,
      batch_total: this.batches,
      loss: Number(loss.toFixed(5)),
      "loss.val": Number((loss * 1.08 + 0.02).toFixed(5)),
      lr: Number(lr.toExponential(4)),
      time: Math.floor(now / 1000),
      "gpu.mem_bytes": Math.round(7.2e9 + Math.random() * 3e8),
      "imgs/s": Number((420 + Math.random() * 40).toFixed(1)),
    });
    if (now >= this.nextWarn) {
      this.nextWarn = now + 90_000;
      p.send(now, "warn", {
        kind: "record",
        stream: "stderr",
        msg: "UserWarning: grad scaler skipped a step (inf)",
      });
    }
  }
}

/** A short child script with a tqdm bar (`prep.n` / `prep.total`), holding disk-heavy. */
class Script implements Actor {
  private p: Producer | null = null;
  private nextHb = 0;
  private peak = 0;
  private k = 0;
  private n = 0;
  private endedAt = 0;
  private nextMsg = 0;
  constructor(
    private store: Store,
    private start: number,
    private owner: string,
  ) {}
  step(now: number) {
    if (now < this.start) return;
    if (!this.p || (this.endedAt && now - this.endedAt > 40_000)) {
      this.k++;
      this.endedAt = 0;
      this.peak = 0;
      this.n = 0;
      this.p = new Producer(
        this.store,
        `script/prep-shards-${this.k}`,
        this.owner,
      );
      this.p.meta(
        now,
        `prep shards (part ${this.k})`,
        { cmd: "bash scripts/prep_shards.sh", cwd: "~/prog/adfucker" },
        "30s",
      );
      this.p.state(now, "running");
      this.store.acquire(
        {
          cmd: "acquire",
          resource: "disk-heavy",
          mode: "exclusive",
          holder: this.p.run,
          priority: 0,
          note: "write shards",
        },
        now,
      );
    }
    if (this.endedAt || now < this.nextMsg) return;
    this.nextMsg = now + 1500;
    if (now >= this.nextHb) {
      this.nextHb = now + 5000;
      const rss = Math.round(
        4e8 + (this.n / 5000) * 1.2e9 + Math.random() * 3e7,
      );
      this.peak = Math.max(this.peak, rss);
      this.p.heartbeat(now, true, {
        "proc.rss_bytes": rss,
        "proc.rss_peak_bytes": this.peak,
        "proc.cpu_cores": Number((0.6 + Math.random() * 1.4).toFixed(2)),
        "proc.read_bytes_per_s": Math.round(1e7 + Math.random() * 1e7),
        "proc.write_bytes_per_s": Math.round(3e7 + Math.random() * 2e7),
        "proc.count": 3,
      });
    }
    this.n = Math.min(5000, this.n + 40 + Math.round(Math.random() * 20));
    this.p.record(
      now,
      {
        "prep.n": this.n,
        "prep.total": 5000,
        "prep.rate": Number((33 + Math.random() * 6).toFixed(1)),
      },
      "trace",
    );
    if (this.n >= 5000) {
      this.p.state(now, "done", "exit 0");
      this.endedAt = now;
    }
  }
}

/** A benchmark waiting for gpu0 (goes silent while it waits), then runs. */
class Bench implements Actor {
  private p: Producer | null = null;
  private k = 0;
  private leaseId = 0;
  private granted = 0;
  private endedAt = 0;
  private nextHb = 0;
  private nextMsg = 0;
  private iter = 0;
  constructor(
    private store: Store,
    private start: number,
    private owner: string,
  ) {}
  private begin(now: number) {
    this.k++;
    this.p = new Producer(
      this.store,
      this.k === 1 ? "bench/detector" : `bench/detector-${this.k}`,
      this.owner,
    );
    this.p.meta(
      now,
      "cargo bench --bench detector",
      {
        cmd: "claudash relay lock gpu0 --exclusive -- cargo bench --bench detector",
      },
      "30s",
      "2m",
    );
    this.p.state(now, "running");
    this.leaseId = this.store.acquire(
      {
        cmd: "acquire",
        resource: "gpu0",
        mode: "exclusive",
        holder: this.p.run,
        priority: 0,
        note: "cargo bench --bench detector",
      },
      now,
    ).id;
    this.granted = 0;
    this.iter = 0;
  }
  step(now: number) {
    if (now < this.start) return;
    if (!this.p) this.begin(now);
    if (this.endedAt) {
      if (now - this.endedAt > 150_000) {
        this.endedAt = 0;
        this.begin(now);
      }
      return;
    }
    const p = this.p!;
    if (now >= this.nextHb) {
      this.nextHb = now + 10_000;
      p.heartbeat(now);
    }
    if (!this.granted) {
      const r = this.store.query({ q: "lease", lease: this.leaseId });
      if (
        "ok" in r &&
        r.ok.reply === "lease" &&
        r.ok.state.state === "granted"
      ) {
        this.granted = now;
        p.send(now, "info", {
          kind: "event",
          name: "lease_granted",
          msg: "gpu0 granted",
          attrs: { lease: this.leaseId },
        });
      }
      return;
    }
    if (now < this.nextMsg) return;
    this.nextMsg = now + 1000;
    this.iter++;
    p.send(now, "info", {
      kind: "metric",
      step: this.iter,
      values: {
        "bench.ms": Number((11 + Math.random() * 1.5).toFixed(3)),
        "bench.iter": this.iter,
        "bench.iter_total": 100,
      },
    });
    if (this.iter >= 100) {
      p.state(now, "done", "exit 0");
      this.store.release(this.leaseId, now);
      this.endedAt = now;
    }
  }
}

/** A run that stops sending anything (goes `lost`). */
class Vanishing implements Actor {
  private p: Producer;
  private next = 0;
  private i = 0;
  constructor(
    store: Store,
    private start: number,
    private stop: number,
  ) {
    this.p = new Producer(store, "train-cls/cls-0412", null);
  }
  step(now: number) {
    if (now < this.start || now > this.stop || now < this.next) return;
    if (this.i === 0) {
      this.p.meta(
        now,
        "classifier 48px, distilled",
        {
          cmd: "python ml/train_cls.py",
          host: "laptop",
          ...projectAttrs("/home/schulace/scratch/cls48"),
        },
        "2m",
      );
      this.p.state(now, "running");
    }
    this.next = now + 5000;
    this.i++;
    this.p.heartbeat(now);
    this.p.record(now, {
      step: this.i * 10,
      loss: Number(
        (0.9 * Math.exp(-this.i / 80) + 0.2 + Math.random() * 0.03).toFixed(4),
      ),
      acc: Number((0.6 + 0.3 * (1 - Math.exp(-this.i / 60))).toFixed(4)),
    });
  }
}

/** A run that blew up with NaN loss, then errored. */
class Exploding implements Actor {
  private p: Producer;
  private next = 0;
  private i = 0;
  private ended = false;
  constructor(
    store: Store,
    private start: number,
  ) {
    this.p = new Producer(store, "train-seg/seg-2026-11-22b", null);
  }
  step(now: number) {
    if (this.ended || now < this.start || now < this.next) return;
    if (this.i === 0) {
      this.p.meta(
        now,
        "segmenter, lr 1e-3 (too high?)",
        {
          cmd: "cargo run --release --bin train -- --lr 1e-3",
          ...projectAttrs("~/prog/adfucker"),
          opt: { lr: 1e-3, batch_size: 32 },
        },
        "30s",
      );
      this.p.state(now, "running");
    }
    this.next = now + 10_000;
    this.i++;
    const loss: Scalar =
      this.i > 150
        ? "NaN"
        : Number(
            (
              1.5 * Math.exp(-this.i / 60) +
              0.3 +
              this.i * this.i * 4e-5
            ).toFixed(4),
          );
    this.p.record(now, {
      epoch: 1 + Math.floor(this.i / 20),
      epoch_total: 30,
      loss,
      time: Math.floor(now / 1000),
    });
    if (this.i === 160) {
      this.p.send(now, "error", {
        kind: "record",
        stream: "stderr",
        msg: "CUDA error: an illegal memory access was encountered",
      });
      this.p.state(
        now,
        "error",
        "exit 1: CUDA error: an illegal memory access",
      );
      this.ended = true;
    }
  }
}

/** The relay's own stats run. */
class Relay implements Actor {
  private p: Producer;
  private next = 0;
  private sent = 0;
  constructor(
    store: Store,
    private start: number,
  ) {
    this.p = new Producer(store, "claudash-relay/desktop", null);
  }
  step(now: number) {
    if (now < this.start || now < this.next) return;
    if (this.sent === 0)
      this.p.meta(
        now,
        "relay on desktop",
        { host: "desktop", version: "0.0.0-mock" },
        "30s",
      );
    this.next = now + 10_000;
    this.sent += 20 + Math.round(Math.random() * 30);
    this.p.heartbeat(now);
    this.p.send(now, "trace", {
      kind: "metric",
      values: {
        "queue.bytes": Math.round(2e5 + Math.random() * 1e5),
        "sent.messages": this.sent,
        "sent.batches": Math.round(this.sent / 12),
      },
    });
  }
}

export function setupStore(store: Store) {
  store.setProjectDirect("github.com/schulace/adfucker", "high");
  store.setProjectDirect("/home/schulace/scratch/cls48", "low");
  store.declareResource("gpu0", 1);
  store.declareResource("disk-heavy", 1);
  store.declareResource("bench", 2);
  store.putViewDirect({
    scope: { scope: "source", source: "train-seg" },
    x_axis: { x: "time" },
    series: {
      time: {
        display: { as: "timestamp", unit: "unix_s" },
        label: "wall time",
      },
      lr: { display: { as: "number" }, log_scale: true },
      "gpu.mem_bytes": { display: { as: "bytes" }, label: "GPU memory" },
      "imgs.s": {
        display: { as: "number" },
        unit: "img/s",
        label: "throughput",
      },
      epoch_total: { display: { as: "number" }, hidden: true },
      batch_total: { display: { as: "number" }, hidden: true },
    },
    progress: [
      {
        name: "epoch",
        current: "epoch",
        total: { from: "series", name: "epoch_total" },
      },
      {
        name: "batch",
        current: "batch",
        total: { from: "series", name: "batch_total" },
        within: "epoch",
        zero_based: true,
      },
    ],
    pinned: "loss",
  });
  store.putViewDirect({
    scope: { scope: "source", source: "claude-code" },
    x_axis: { x: "time" },
    progress: [
      {
        name: "todo",
        current: "todo.done",
        total: { from: "series", name: "todo.total" },
        zero_based: true,
      },
    ],
    pinned: "tools.calls",
  });
}

/** Build the scenario; backfill `history` ms of data, then return a live step function. */
export function startScenario(
  store: Store,
  t0: number = Date.now(),
): (now: number) => void {
  setupStore(store);
  const min = 60_000;
  const agentA = new Agent(
    store,
    "claude-code/8c1e2f4a",
    "Refactor the segmenter into a streaming pass",
    "~/prog/adfucker",
    t0 - 35 * min,
    [
      { state: "running", secs: 45 },
      { state: "needs_input", secs: 25 },
      { state: "running", secs: 30 },
      { state: "idle", secs: 20 },
    ],
    null,
    {
      // Remote Control connected: a documented link.
      claude_url: "https://claude.ai/code/session_01J8C1E2F4AREMOTECONTROL",
      claude_surface: "remote_control",
      claude_title: "Refactor the segmenter into a streaming pass",
      // Started from the desktop app, so it opens there too: both buttons.
      claude_app_url:
        "claude://code/continue?session=local_00000000-0000-4000-8000-000000000001",
      goal: "Split the ad segmenter into a streaming pass so long recordings no longer load into memory at once.",
    },
  );
  const agentB = new Agent(
    store,
    "claude-code/5ab9d7c1",
    "Docs pass for claudash",
    "~/prog/claudash",
    t0 - 49 * min,
    [
      { state: "running", secs: 40 * 60 },
      { state: "idle", secs: 15 * 60 },
      { state: "running", secs: 60 },
      { state: "needs_input", secs: 90 },
    ],
    null,
    {
      // Claude desktop app, Remote Control off: no claude.ai link, only the
      // app deep link (works on the PC running the app).
      claude_surface: "claude-desktop",
      claude_title: "Docs pass for claudash",
      claude_app_url:
        "claude://code/continue?session=local_00000000-0000-4000-8000-000000000002",
      goal: "Bring the README and design doc in line with the relay's current wire protocol and config.",
    },
  );
  // A terminal session: only the resume command.
  const agentC = new Agent(
    store,
    "claude-code/3f7a90bd",
    "Tidy the cls48 notebooks",
    "/home/schulace/scratch/cls48",
    t0 - 15 * min,
    [
      { state: "running", secs: 120 },
      { state: "idle", secs: 240 },
    ],
    null,
    {
      claude_surface: "cli",
      goal: "Clear stale outputs from the cls48 notebooks and pin their kernel versions.",
    },
  );
  const actors: Actor[] = [
    new Relay(store, t0 - 3 * 60 * min),
    new Exploding(store, t0 - 3 * 60 * min),
    agentB,
    agentA,
    agentC,
    new Vanishing(store, t0 - 40 * min, t0 - 12 * min),
    new Training(store, t0 - 22 * min, agentA.ref, () => {}),
    new Bench(store, t0 - 21 * min, agentB.ref),
    new Script(store, t0 - 9 * min, agentA.ref),
  ];
  const step = (now: number) => {
    for (const a of actors) a.step(now);
    store.tick();
  };
  // Backfill: run the producers on a simulated clock up to now.
  let sim = t0 - 3 * 60 * min;
  store.now = () => sim;
  for (; sim < t0; sim += 1000) step(sim);
  store.now = () => Date.now();
  return step;
}

/**
 * The project attrs the relay sets from a run's working directory
 * (design §7a): the normalized `origin` remote, or the root path when the
 * checkout has none. Child scripts don't set them and inherit their owner's.
 */
function projectAttrs(cwd: string): { [k: string]: JsonValue } {
  const remotes: { [dir: string]: string } = {
    "~/prog/adfucker": "github.com/schulace/adfucker",
    "~/prog/claudash": "github.com/schulace/claudash",
  };
  const root = cwd.replace(/^~/, "C:/Users/schulace");
  const id = remotes[cwd] ?? cwd;
  return {
    project: id,
    project_name: id.split("/").pop() ?? id,
    project_root: root,
  };
}
