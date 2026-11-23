# Decisions

High-level decisions for dash, newest last. Details in `docs/design.md`.

- **2026-11-22: Build from scratch.** We looked at the existing tools (disler's
  observability, Claude-Code-Agent-Monitor, agents-observe, agent-deck,
  claude-squad, vibe-kanban). None takes arbitrary program stats as long-term
  time series and also alerts on agent state or silence.
- **2026-11-22: Rust server** (tokio + axum).
- **2026-11-22: React frontend** (Vite + TS, uPlot), built into the binary.
- **2026-11-22: JSON-first / schemaless storage.** No joins are needed, and a
  schema where every field is optional adds nothing. Plan: fjall KV behind a
  `Store` trait; fixed binary keys only for the fast metric-point path.
- **2026-11-22: One binary** (`dash serve` + `dash relay …`), with shared types
  in a `dash-proto` crate. `dash serve` refuses to start if another instance
  holds the data dir or answers on the port.
- **2026-11-23: OTLP is optional input, not the core protocol** (reverses the
  earlier "OTEL all the way"). OTEL is built for large-volume, pre-combined
  service telemetry. dash needs every metric sample, per-run state and
  human-facing alerts. Our own simple JSON protocol is the core; OTLP/HTTP
  ingest is mapped into it at the edge (milestone M5).
- **2026-11-23: Attributes on runs, not series.** No per-point labels, so
  there is no cardinality blow-up. A series is `(source, run, metric name)`.
- **2026-11-23: No Windows-specific APIs**; must run unchanged in Docker.
