# Scaling to 100k churches, keeping self-hosting simple: plan

Status: **proposal** (2026-11-19). Phases 0, 1 and 2 built (2026-11-20); Phase 3 isn't started.

## Goals

1. A hosted service that can carry **100,000 churches**.
2. **Self-hosting stays what it is today:** one binary, one file, a few environment variables.
3. **One codebase and one binary** for every deployment. No "enterprise fork", and no second
   storage backend that only gets tested in one mode.

## Where we are

* All state is one SQLite file. `AppState` holds a single `Arc<Mutex<Connection>>`
  (`src/api.rs`), and every request locks it.
* Nothing is scoped by church. The file *is* the church. There are about 125 SQL statements in
  `api.rs`, `bookings.rs`, `auth.rs` and `db.rs`, and none of them has a tenant filter.
  `load_world` reads whole tables (`stock`, `loans`, all events).
* `now()` is `Local::now()`, the **server's** time zone. Stored times are naive local times.
* The first admin comes from `ADMIN_PASSWORD`. Maintenance (`reset-password`, `seed-demo`) is
  done through the CLI against that one file.
* The frontend and service worker use absolute paths (`/api/...`, `/admin/...`, `/`).
* No email is sent. Messages are copy/`mailto:`/`sms:` links.

## How big 100k churches actually is

Rough sizing, to check before Phase 2:

| | Per church | 100k churches |
|---|---|---|
| Data | 5–30 rooms, a few hundred models, ~50 recurring events, a few hundred bookings/loans a year: **1–5 MB** | **100–500 GB** |
| Traffic | A handful of staff and organisers, bursty (weekday office hours, Sunday) | If 10% are active in the busiest hour at ~200 requests each: **~550 req/s** |
| Writes | A few hundred a day at most | Tiny. Every write belongs to exactly one church |

So this isn't a big-data problem. One well-sized machine can probably serve all of it. What
matters is **isolation, availability, operations and keeping self-hosting intact**, not raw
throughput. Multiple nodes are mainly for limiting the blast radius and recovering from
failures.

The other thing that shapes the design is that **churches never interact.** No query reads
across churches, and the engine works on one church's snapshot. Tenants are completely
independent.

## Key decision: one SQLite file per church

Each church gets its own database file, exactly the file a self-hoster has today. The hosted
service is many of those files plus a small **control plane** that knows which churches exist
and where their files are.

Why this fits RoomLog:

* **No query changes.** The ~125 statements, the `UNIQUE` constraints (usernames, room
  names, kind names) and `load_world` all stay correct as they are. With a shared database
  every one of them would need `church_id`, and missing one leaks one church's data to
  another. File-per-church makes that kind of leak structurally impossible.
* **Self-hosted equals hosted.** Same schema, same migrations (`PRAGMA user_version`), same
  code path. Self-hosting is just "one tenant, no control plane".
* **Moving is a file copy.** "Export my church" means downloading their database, and it
  runs as a self-hosted `roomlog.db` unchanged. A self-hoster can also upload theirs to the
  hosted service. That's a strong selling point and costs almost nothing.
* **Per-church operations are easy:** delete (GDPR), restore one church from backup, the
  existing `tools/downgrade_v3_to_v2.py`, and support debugging on a copy.
* **Writes run in parallel across churches**, instead of today's single global lock.

What it costs (each cost is handled by a phase below):

* **Durability and HA are our job**, not a managed database's: continuous replication to
  object storage (Phase 2).
* **Migrations run on 100k files**: lazily on first open plus a background sweep (Phase 1).
* **Cross-church reporting** (billing, usage, support search) has to go through the control
  plane, not SQL over all the data.

### Alternative considered: shared Postgres with `church_id`

The standard SaaS setup: managed HA, easy analytics, and one migration. Rejected for now:

* It means touching every query and constraint, adding row-level security as a safety net,
  and auditing for leaks forever.
* Self-hosting then either needs Postgres (no longer "one binary, one file") or we keep two
  backends and test both. Both options break goal 2 or 3.

**When to revisit:** if we plan **cross-church features**, such as a diocese sharing equipment
between churches, cross-church search, or a federated calendar. Those want one database, and
that would change this decision. *(See open question 1.)*

## Deployment modes: one binary, three shapes

| Mode | For | Runs | Storage | Extra config |
|---|---|---|---|---|
| **Single** (default) | One church self-hosting | `roomlog` | `roomlog.db` | None. Today's variables |
| **Multi, one node** | A diocese/network self-hosting several churches, or the hosted service early on | `roomlog serve --multi` | `data/churches/*.db` + `data/control.db` | `BASE_DOMAIN`, `DATA_DIR` |
| **Multi, cluster** | The hosted service at scale | `roomlog router` + N × `roomlog serve --multi` | Local file cache on each node + object storage + control DB | Replication target, node ID |

A self-hoster never sees the multi-tenant machinery. If `DATA_DIR`/`--multi` isn't set,
RoomLog behaves exactly as it does today.

### Which church a request is for: subdomain

`stmarys.roomlog.app` maps to church `stmarys`. A subdomain rather than a `/c/stmarys/` path
prefix because:

* The frontend and service worker use absolute paths. With subdomains they need **no
  changes**.
* Cookies, the service worker scope, the PWA install and `localStorage` are all per-origin.
  Churches get isolated for free, and a session for one church can't be sent to another.
* Custom domains (`rooms.stmarys.org`) later are just another row in the control plane.

In single mode the `Host` header is ignored.

## Phases

Each phase ships on its own and leaves self-hosting working. **Phase 0 helps self-hosters
directly.**

### Phase 0: groundwork (no tenancy yet) — built

How it was built, where that differs from the list below:

* **#1:** one middleware (`main::on_blocking_pool`) runs each `/api` request on tokio's blocking
  pool, instead of wrapping each of the ~65 handlers. Handlers are unchanged, static files stay
  on the async threads, and it carries over as-is to one connection per church.
* **#2:** `api::now(conn)` reads the church's `time_zone` setting, so it's already per database.
* **#3:** limits are in `src/limits.rs`. `TRUST_PROXY=auto` believes `X-Forwarded-For` only
  from loopback or private addresses, so it works behind Caddy, a container network or a
  tunnel without configuration. The buckets are in memory and per process, which is fine until
  Phase 2. With several routers they'd need sharing or sticky routing.
* **#5:** also added `roomlog backup <file>` (`VACUUM INTO`) and `roomlog healthcheck`, since
  the container image has neither `sqlite3` nor `curl`.

1. **Stop doing blocking database work on the async runtime.** Handlers take a
   `std::sync::Mutex` and run rusqlite calls inside the tokio worker. Move each handler's DB
   work into `spawn_blocking` (or a small per-database worker thread). This is required
   before many databases share one process.
2. **Per-church time zone.** Add a `time_zone` setting (IANA name, via `chrono-tz`).
   `now()` becomes `now(&settings)` and returns that zone's naive local time, so stored data
   doesn't change. The default stays the server's local zone, so existing installs behave the
   same. The hosted servers run in UTC, so this is a must.
3. **Abuse limits.** Throttle login per username and IP, and rate-limit the public POST
   endpoints (`/api/public/requests`, booking requests, the check endpoints). Add request body
   limits. Open forms on 100k churches will attract spam.
4. **Operability:** `/healthz` and `/readyz`, optional JSON logs, graceful shutdown that
   checkpoints the WAL.
5. **Easy self-host packaging:** an official container image, a `docker-compose.yml` with Caddy
   (automatic HTTPS), a systemd unit, and a short "backups" section (the file plus
   `VACUUM INTO` / `sqlite3 .backup`).

### Phase 1: multi-tenant on one node — built

How it was built, where that differs from the list below:

* Multi mode is chosen with `DATA_DIR` + `BASE_DOMAIN` (environment, like the rest of the
  configuration) rather than `serve --multi`.
* Church files are `churches/<id>.db`, named by id rather than slug, and ids are never reused
  (`AUTOINCREMENT`). A deleted church's address can be reused without ever reaching its old file.
* New churches are listed as `creating` (invisible to requests) while their file is built, so
  creating one never holds the control database's lock.
* The control plane has no plan, custom domain, node or operator-account columns yet: nothing
  uses them. The CLI is the operator interface for now.
* Sign-up is off unless `SIGNUP=open` (open question 4). Only successful sign-ups count
  against the per-visitor limit.
* Import is CLI-only (`church import`); the UI only exports.
* TLS: `deploy/multi/` uses Caddy's on-demand certificates, checked with
  `/api/platform/tls-check`. That suits tens of churches. Let's Encrypt allows 50 new
  certificates per domain per week, so hosting at scale needs a wildcard certificate (DNS
  challenge), described in that Caddyfile.

#### Load test results

`examples/loadtest.rs`: 100,000 churches (17 GB, each a copy of the demo church), public
traffic (40% page info, 30% availability, 15% equipment checks, 12% room checks, 3% booking
requests), 128 connections, on a 166-core machine (btrfs).

| Scenario | Requests/s | p50 | p99 | Server memory |
|---|---|---|---|---|
| 10,000 active churches, all kept open (steady state) | 17,300 | 7 ms | 33 ms | 2.4 GB |
| All 100,000 active, 1,000 kept open (constant reopening) | 1,000 | 108 ms | 910 ms | 0.5 GB |
| All 100,000 active, all allowed open | collapses (94/s after 3 min, ~28,000 open) | | | 5.8 GB |

What we learned:

* **Opening and closing churches is the cost that matters.** Serving an open church is about
  0.4 ms of CPU per request (one core does ~2,600 requests/s). The estimated peak for 100,000
  churches is ~550 requests/s, so one ordinary machine has room to spare, **as long as the
  churches in use stay open**.
* **One process can't usefully keep more than ~10,000–20,000 churches open.** SQLite's Unix VFS
  walks a process-wide list of open files, under a global lock, on every open, so each open
  gets slower as more are open. Hence `MAX_OPEN_CHURCHES` defaults to 10,000 (about 230 KB and 3
  file descriptors each), with a warning above 20,000.
* That changes Phase 2: **spreading churches over several processes is needed for capacity,
  not just availability**. The router design already allows that, and it can run as several
  processes on one machine.
* Fixed along the way: evicted databases were closed (a disk checkpoint) while holding the cache
  lock; every open re-ran the whole schema script; the rate limiter swept its whole table for
  every new visitor once it held 10,000 (now only after the table doubles, with a hard cap).
  RoomLog also raises its own open-file limit at startup, and keeps fewer churches open if the
  system won't allow enough.
* Not measured: staff traffic (logged-in pages), churches much larger than the demo, and
  ordinary disks or smaller machines. Idle churches stay open until the limit is reached;
  closing them after a quiet period would keep memory proportional to activity.

1. **Tenant store.** Replace `AppState.db` with a store:
   * `Single { conn }`: today's behaviour.
   * `Multi { data_dir, control, cache }`: an LRU of open connections (most churches are
     idle; a few thousand open is plenty), with **migrate-on-first-open** under a per-church
     lock, reusing `db::open`.
2. **`Church` extractor.** Resolves `Host` to a church to a connection handle. Handlers swap
   `State(st)` + `st.conn()` for `church.conn()` (about 65 call sites, all mechanical). Unknown
   or suspended churches get a proper page, not the SPA.
3. **Control plane** (`control.db`, SQLite): `churches(slug, status, created_at, plan,
   custom_domain, node)`, reserved slugs, and platform operator accounts. It holds **no church
   data**.
4. **Sign-up** creates the church's file and its first admin (this replaces `ADMIN_PASSWORD`
   in multi mode). It offers "start with sample data" through the existing `demo::seed`.
5. **CLI is church-aware:** `--church <slug>` for `reset-password` and `seed-demo`, plus
   `export`, `import`, `suspend`, `delete`, and `migrate-all` (background sweep, with a
   concurrency limit and progress output).
6. **Export / import** through the UI (admin only): download the church's `VACUUM INTO`
   copy, or upload a self-hosted `roomlog.db` (validated and migrated on import).
7. **Backups in multi mode.** The current backup-before-upgrade writes a copy next to each
   file. Keep it, but write to `data/backups/` with pruning, until Phase 2 replication
   replaces it.
8. **TLS:** wildcard certificate for `*.roomlog.app` through Caddy. Later, on-demand TLS for
   custom domains, checked against the control plane.
9. **Load test** with 100k synthetic churches (generated with `seed-demo`) and a realistic
   traffic mix. **If one node holds up, stop here** until availability needs Phase 2.

### Phase 2: cluster and high availability — built

How it was built (`src/cluster/`, `tools/cluster-demo.sh`), where that differs from below:

* **The control service is RoomLog** (`roomlog control`, SQLite, copied to `REPLICA_URL` like
  everything else) rather than managed Postgres. It's off the request path, small, and restarts
  anywhere from its copy. On restart it gives every node a fresh grace period, so being down for
  a while never triggers a mass failover.
* **Timings:** heartbeat 2 s, node lease 10 s, failover after 15 s of silence. Measured failover
  (SIGKILL to served again): 14–15 s.
* **The lease needs an up-to-date map.** A heartbeat reply carries the map version, and a node
  renews its lease only after catching up to it. Otherwise a node resuming from a pause (or a
  healed split) could serve, for up to a second, churches that had moved away.
* **Control service down:** nodes keep serving reads and refuse changes once their leases expire.
  A node can't tell "control is down" from "I'm cut off", so this is the price of never having two
  writers. A standby control service (or one restarted from its copy) keeps this short.
* **Moves:** the church is marked `moving`; its node stops serving it, waits for requests in
  progress, stores a final copy, and reports `released`; the next node starts from that copy at
  the next epoch. Routers hold its requests meanwhile (up to 8 s).
* Rate limits stay per node. A church lives on one node, so its per-account limits still hold;
  per-address limits are per node.
* Not built: routers terminate no TLS (put Caddy or a load balancer in front); no automatic
  rebalancing when nodes are added (use `cluster move`/`drain`); no standby control service.

1. **Continuous replication** of every church file to object storage, giving an RPO of seconds.
   **Built** (`src/replica.rs`, `REPLICA_URL`), in every mode, as **full snapshots** rather than
   WAL shipping: church databases are a few hundred KB, so a consistent `VACUUM INTO` copy a moment
   after each burst of writes (2 s quiet, at most 10 s) costs about the same number of requests as
   shipping WAL frames, and every copy is a restore point. No external tool to run per database.
   Writes are detected with SQLite's WAL hook (after commit); a missing file is restored from the
   newest copy, which is also how a node will take over a church. Keys carry an epoch (0 until the
   cluster exists) for fencing. Retention: the newest 10, plus one per day for 30 days.
2. **Placement:** the control plane assigns each church to a node. Nodes are disposable. A
   node fetches a church's file from object storage on first open if it doesn't have it.
   Size nodes by **active churches per process** (~10,000, see the Phase 1 load test), not by
   machine: several node processes can share one machine.
3. **Routing:** a routing tier sends each request to the node that owns the church. See
   [Routing and shard mapping](#routing-and-shard-mapping) below.
4. **Failover and rebalancing**: leases and epochs, described in the same section.
5. **Control plane database** moves to something shared and highly available (managed
   Postgres is fine here: it's small, and only the hosted service uses it), or SQLite with
   its own replication.

#### Routing and shard mapping

Each church's file lives on exactly one node at a time. With one node there is nothing to
route: Caddy (or any TLS proxy) is only there for HTTPS, and RoomLog reads the church from the
`Host` header. With several nodes, something has to send `stmarys.roomlog.app` to the node that
holds St Mary's file.

```
        *.roomlog.app (wildcard DNS)
                  │
     Cloud load balancer (TLS)
             ┌────┴────┐
          router     router     ← stateless, the whole mapping held in memory
             └────┬────┘
      ┌───────────┼───────────┐
    node-1      node-2      node-3   ← each owns a set of church files
      └───────────┴───────────┴──► object storage (replicas)
```

**Router.** `roomlog router` is a mode of the same binary, so there is still one thing to build
and release. Run 2 or more behind a cloud load balancer. We build our own because plain
Caddy/Envoy can't easily look up 100k mappings in a database.

Options considered:

| Option | Why not |
|---|---|
| A DNS record per church pointing at its node | Moves and failovers wait on DNS caches (minutes to hours). It also exposes the nodes and means constant DNS API calls |
| Any node accepts any request and forwards to the owner | With N nodes almost every request is forwarded anyway: a router tier in disguise, mixed into the nodes |
| Consistent hashing instead of a lookup table | Adding a node forces many churches (files) to move, and a busy church can't be put on its own node. A table of 100k entries is tiny |

**Mapping.** The control plane is the source of truth:

```
churches(slug, node_id, epoch, status)   -- status: active | moving | suspended
nodes(node_id, internal_addr, last_heartbeat)
```

* Routers load the whole table into memory at startup (~10 MB). Every change bumps a version
  number, and routers poll for changes since their last version every few seconds (or use
  Postgres `LISTEN/NOTIFY`). If a slug isn't in the cache (for example a church that just
  signed up), the router looks it up directly.
* The control plane is only needed for changes and cache misses. If it goes down briefly,
  routers keep serving from memory. Only sign-ups, moves and failovers have to wait.

**The node decides ownership, not the router.** Each node holds a time-limited **lease** on
each church it serves, tagged with the church's `epoch`. A request for a church the node doesn't
currently own gets `421 Misdirected Request`. The router refreshes that entry and retries once.
An outdated cache costs one extra hop; it can never mean two nodes writing to the same church.

**Preventing two writers.** A node writes to a church's file only while it holds the lease.
Replicas in object storage are written under the epoch, so a node that's been cut off but is
still running can't overwrite the new owner's data.

**Moving a church (rebalancing):**

1. Set `status = moving`. Routers hold its requests briefly, or return `503` with
   `Retry-After` after a few seconds.
2. The old node finishes in-flight writes, pushes the last changes to object storage and
   releases the lease.
3. Set `node_id` to the new node and increment `epoch`. The new node takes the lease and fetches
   the file.
4. Set `status = active`. In practice this takes a few seconds per church.

**Failover.** Nodes send heartbeats to the control plane. If one stops, its leases expire and
the control plane spreads its churches across the healthy nodes. Each new owner restores a
church from object storage when its first request arrives. Recovery time is the lease timeout
plus the restore time (seconds to a couple of minutes). Writes in the last few seconds before
the failure can be lost.

### Phase 3: running it as a service (not about scale, but needed)

* Email notifications (request received, approved, declined) through a pluggable sender:
  SMTP for self-hosters, a provider for the hosted service. `mailto:` stays as a fallback.
* Platform console: find a church, suspend it, impersonate it for support (audited), see
  usage.
* Billing, if any (whether it's needed is open question 4).
* Per-church metrics (requests, DB size, last active) for capacity planning and spotting
  abuse.
* Data retention and deletion policy — **done** (see `docs/privacy/`:
  retention job, per-person rights tooling, audit log), and a status page.

## Risks

| Risk | Mitigation |
|---|---|
| A migration bug hits 100k churches | Migrate lazily, canary on a few percent through `migrate-all --sample`, keep the backup-before-upgrade/replica snapshots, keep the downgrade tools |
| A noisy church slows its node | Per-church concurrency limit, rate limits, request size limits; move it to its own node |
| Two nodes write the same church (split brain) | Leases with epochs; nodes refuse churches they don't hold; replicas written under the epoch |
| Losing a node loses recent writes | Replication RPO of seconds. Document it. Put WAL fsync before ack in the spike criteria |
| Hosted and self-hosted drift apart | Same binary; CI runs the full test suite in single and multi mode |
| Time zone bugs | Phase 0 #2 with tests across DST changes; the hosted CI runs with `TZ=UTC` |

## Open questions

1. ~~Will churches ever share anything?~~ **Decided (2026-11-20): no.** One database per church
   stays.
2. **Hosted availability target:** is a few minutes of downtime for the churches on a failed
   node acceptable? That decides how much Phase 2 needs. *Working assumption until decided:
   at most a few seconds of writes lost, and recovery in under a minute.*
3. **Custom domains** from day one, or subdomains only?
4. **Hosted sign-up:** open, invite-only, or paid? This sets how much of Phase 3 comes first.
5. **Do self-hosters need email notifications** at the same time as the hosted service?
