# Lock scopes: machine (default) vs global

Status: implemented 2026-12-09. User-facing summary lives in `design.md`
§8 and the reasoning in `decisions.md`.

## Problem

Resources were one flat namespace on the server: `gpu0` on this PC and `gpu0`
on another machine (a future second box) would contend with each other. A
`gpu0` lease should only queue behind a `gpu0` lease **on the same machine**,
unless the lock is genuinely global (a NAS, a single external service).

## Model

- **`LockScope`** (proto, `api.rs`), internally tagged:
  - `Machine { host: String }` — contends only against requests from that
    host. The default for new clients; `host` comes from the requesting
    relay's `ident::host()`. It is an identity claim, not verified.
  - `Global` — one scope shared by all machines. It is a scope of its own,
    not a lock on every machine: global `gpu0` and a machine's `gpu0` are
    separate locks and never block each other. `LockScope::default()` is
    `Global`, so **old clients and old persisted state keep today's
    single-namespace behaviour**.
  - Storage form (`to_key`/`from_key`): `"global"` or `"machine:<host>"`.
- **`AcquireReq.scope: Option<LockScope>`** — `None` (old client, field
  absent) means global. `deny_unknown_fields` + `serde(default)` keeps old
  relays working against a new server.
- **`LeaseView`, `ResourceView`, `RunLock`** carry a resolved `scope`
  (always present, not an `Option`, on views from a new server).
- **`PROTOCOL_VERSION` 1 → 2** (Batch/Hello version marker; relay and server
  deploy together, so a bump is safe).

## Server

- Resources are keyed by **`ResourceKey { name: ResourceName, scope: LockScope }`**
  (`server/src/locks.rs`), not by a mangled name string: no hostnames leak
  into names, notes, fences or config. `LockChanges.resources` and
  `Loaded.resources` carry keys.
- The `resources` table is rebuilt in **migration 9** with
  `PRIMARY KEY (name, scope)`. Locks from before scopes are wiped, not
  converted: resources come back on first use or from config (fences start
  at 1 again), open leases are marked expired, and the lock stored on each
  run is cleared. Lease rows are kept so ids are never reused. A command
  still running under `relay lock` is stopped at its next renewal (its
  lease is gone), so deploy while no locks are held.
  Scope lives in the lease doc JSON (`LeaseDoc.scope`,
  `#[serde(default)]` → global for ended leases from before).
- **Config declares an instance** (`[resources.X]`): `ResourceConfig` gains
  `scope: LockScope` (default `global`, i.e. exactly what a config entry
  meant before). A `[resources.gpu0]` entry declares the *global* `gpu0`.
- **Promotion** (approved by the user): a machine-scope acquire of a name
  the config declares global is promoted to global server-side, so old
  clients and plain acquires get the declared nature of the resource.
  Pure function `locks::resolve_scope(req_scope, declared_scope)`:
  - `Some(Global)` (the `--lock-global` flag) → global, always.
  - `Some(Machine)` + config declares global → global (promoted).
  - `Some(Machine)` otherwise → machine.
  - `None` (old client) → global.
- Expiry, fencing, capacity, queue order: unchanged, applied per
  `(name, scope)` instance.

## Relay / CLI

- `--lock-global` on `relay lock` and `relay acquire` (via `LeaseOpts`):
  "use the global lock of this name, shared by all machines, instead of this
  machine's". Explicit spelling
  chosen over `--global`/`--scope global`: typing is rare, the command line
  is long, and the words shouldn't need context.
- Every other `lock`/`acquire` is machine-scoped by default, with the host
  from `ident::host()`.
- `Renew`/`Release` are unchanged (they act on a lease id).
- The daemon's own single-instance guard (`<state>/relay.lock`, an `fs4`
  file lock) is already machine-scoped by construction — no change.

## Rejected alternatives

- **Client-side name mangling** (`gpu0@enclave` as the `ResourceName`):
  leaks hostnames into names/config/notes/fences, forks a resource when a
  host is renamed, and the server can't tell scope for the UI.
- **Server inferring the host from the connection**: `Command::Acquire`
  carries no origin, and the holder run's `host` attr may not exist yet or
  may come from a different relay. An explicit `ident::host()` is honest.

## Surfaces

- **Web**: regenerated `src/gen` types (`cargo test -p claudash-proto
  --features ts`); the Resources page keys by name+scope and shows the
  scope (`@<host>` badge / "global"); `reducers.ts` upserts by the same key.
- **MCP** `locks`: names machine-scoped resources `name@host` in its output.
- **Docs**: `design.md` §8 + glossary, `decisions.md` entry.