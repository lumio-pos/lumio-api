# Sync

The evidence for Q15 (sync approach): a custom op log in the Rust API, or PowerSync. Decided by
the owner on 11 December 2026: cashier devices sync through a custom op log built in the Rust API
on the current VM, and PowerSync is not used. The signals for looking at it again are under "When
a simple custom protocol is enough". The other constraints that are decided: a device may sell
offline for 7 days before it locks, refunds, catalogue edits and staff management are online-only
at first, there is no LAN mode at launch, and the server is one VM with 2 vCPU and 4 GB RAM (1 vCPU and 1 GB until 22 December 2026).

How to read this file. Each bullet under "Findings" is a sourced fact: the link and the check
date at the end of the bullet cover every sentence in it. "Search summary only" means the page
itself was not opened. A bullet that starts with "Assessment" is a judgement.

## Published protocols that match push ops and pull changes

### Findings

- WatermelonDB's pull takes `lastPulledAt`, `schemaVersion` and a nullable `migration` object, and returns changes per table (created, updated and deleted ids) plus a new timestamp that becomes the next cursor. A null or 0 cursor means a full first sync. ([WatermelonDB: sync backend](https://watermelondb.dev/docs/Sync/Backend), checked 2026-12-10)
- WatermelonDB requires the change queries to run atomically or under a write lock with the server time captured with them, or the timestamp to be taken before querying. ([WatermelonDB: sync backend](https://watermelondb.dev/docs/Sync/Backend), checked 2026-12-10)
- WatermelonDB says "The push endpoint MUST be fully transactional", that the server should fix minor invalid values rather than fail "so sync doesn't get permanently stuck", and that change times are set by the server and client values ignored. ([WatermelonDB: sync backend](https://watermelondb.dev/docs/Sync/Backend), checked 2026-12-10)
- WatermelonDB treats revoked access like deletion and newly granted access like creation, and on a migration the pull must include all records of newly added tables and of newly added columns that hold non-default values. ([WatermelonDB: sync backend](https://watermelondb.dev/docs/Sync/Backend), checked 2026-12-10)
- In Replicache each mutation carries a client id and a sequential id. Mutations with ids at or below the client's `lastMutationID` must be ignored, and so must ids above `lastMutationID + 1`. ([Replicache: push](https://doc.replicache.dev/reference/server-push), checked 2026-12-10)
- Replicache: "If a mutation is invalid or cannot be handled, the server must still mark the mutation as processed", otherwise the client is blocked forever. Temporary errors may abort without advancing, to be used with care because they block sync. ([Replicache: push](https://doc.replicache.dev/reference/server-push), checked 2026-12-10)
- Replicache requires the data change and the `lastMutationID` update to be committed in the same transaction, and the `lastMutationID` returned by a pull to be read in the same transaction as the client view. ([Replicache: push](https://doc.replicache.dev/reference/server-push), [Replicache: pull](https://doc.replicache.dev/reference/server-pull), checked 2026-12-10)
- Replicache's pull uses an opaque orderable cookie and `put`, `del` and `clear` patches, where `clear` plus puts rebuilds the client view. The server can answer `VersionNotSupported`, and an unknown client is valid only if its `lastMutationID` is 0. ([Replicache: pull](https://doc.replicache.dev/reference/server-pull), checked 2026-12-10)
- RxDB pulls by checkpoint, which must sort deterministically (typically `updatedAt` plus the primary key). It says "Client side clocks can never be trusted", so the server overwrites `updatedAt`, and its cleanup plugin purges tombstones after one month by default. ([RxDB: replication](https://rxdb.info/replication.html), [RxDB: cleanup](https://rxdb.info/cleanup.html), checked 2026-12-10)
- Android's offline-first guidance calls a write-locally-then-queue strategy "the correct choice when the data is critical to the app", drains queues with WorkManager and exponential backoff, and recommends a persisted queue drained by a single worker for firm ordering. ([Android: build an offline-first app](https://developer.android.com/topic/architecture/data-layer/offline-first), checked 2026-12-10)

### Assessment

- Assessment: the planned op log matches Replicache on idempotency and ordering. It should also copy the same-transaction acknowledgement, a permanent-error path, a reset response for unusable cursors, and WatermelonDB's rule that lost access arrives as deletion.
- Assessment: a sale is a fact that already happened, so a POS cannot skip a failing op the way Replicache does. The server quarantines it, advances the sequence and alerts.

## The change-cursor trap in PostgreSQL

### Findings

- Sequin reports that `now()` resolves at the start of a query and `nextval()` is called once per insert and is not locked until commit, so transactions can commit out of order, and a reader that moves its cursor to the highest sequence seen risks skipping a row that is still committing. ([Sequin: Postgres sequences can commit out of order, 23 Jul 2024](https://blog.sequinstream.com/postgres-sequences-can-commit-out-of-order/), checked 2026-12-10)
- Sequin weighs several fixes, among them a counter table, a time ceiling, a `pg_snapshot_xmin` ceiling, `pg_stat_activity` tagging and advisory locks (its choice), each with trade-offs. ([Sequin](https://blog.sequinstream.com/postgres-sequences-can-commit-out-of-order/), checked 2026-12-10)
- PostgreSQL's snapshot functions use the 64-bit `xid8` type, which does not wrap around, and `xmin` of a snapshot is the lowest transaction id still active. ([PostgreSQL: system information functions](https://www.postgresql.org/docs/current/functions-info.html), checked 2026-12-10)
- Logical replication slots "will prevent removal of required resources even when there is no connection using them", so WAL and catalogue rows pile up, and in extreme cases the server can shut down to prevent transaction id wraparound. After a crash a slot can return to an earlier position, so recent changes are sent again, and only one receiver may consume a slot at a time. ([PostgreSQL: logical decoding concepts](https://www.postgresql.org/docs/current/logicaldecoding-explanation.html), checked 2026-12-10)
- Replicache's per-space version strategy increments one version per space in each push, which gives about 50 pushes per second per space, makes deletes soft, and makes read authentication and partial sync difficult. ([Replicache: per-space version](https://doc.replicache.dev/strategies/per-space-version), checked 2026-12-10)

### Assessment

- Assessment: use a per-tenant counter row. `UPDATE tenant_change_seq SET v = v + 1 WHERE tenant_id = $1 RETURNING v` runs as the last statement of each reference-data write and stamps the changed rows. Its row lock is held to commit, so pulls by `v > cursor` are gap-free per tenant. It serialises writes of one tenant only, and catalogue edits are rare and online-only. Sales are pushed, not pulled, so they are not on this path.
- Assessment: a snapshot-xmin ceiling is correct without locks, but one long transaction anywhere freezes every tenant's pull. Logical decoding needs a slot that can fill the small VM's disk. Neither suits this server.
- Assessment: never use `updated_at` alone as a cursor.

## Other traps and how real systems handle them

### Findings

- MongoDB Realm makes a client that was offline longer than the "client maximum offline time" discard unsynced changes and download current state, and lists a server restore to an earlier version, breaking schema changes and role changes as client-reset causes. ([MongoDB: client resets](https://www.mongodb.com/docs/atlas/app-services/sync/error-handling/client-resets.md), checked 2026-12-10)
- Odoo 19 POS gives orders and order lines a uuid with a `unique (uuid)` constraint. Its sync looks each order up by uuid, creates it if absent, updates it while it is a draft and ignores the payload with a "sync ignored" log otherwise. ([Odoo 19 pos_order.py](https://github.com/odoo/odoo/blob/19.0/addons/point_of_sale/models/pos_order.py), checked 2026-12-10)
- Odoo 19 syncs orders one at a time "to avoid cancelling all sync when one order fails". ([Odoo 19 pos_store.js](https://github.com/odoo/odoo/blob/19.0/addons/point_of_sale/static/src/app/services/pos_store.js), checked 2026-12-10)
- Odoo 19 builds receipt references on the device from a per-device number sequence, in the form `{yy}{deviceIdentifier}-{configId}-{number}`. ([Odoo 19 pos_store.js](https://github.com/odoo/odoo/blob/19.0/addons/point_of_sale/static/src/app/services/pos_store.js), [Odoo 19 pos_config.py](https://github.com/odoo/odoo/blob/19.0/addons/point_of_sale/models/pos_config.py), checked 2026-12-10)
- Odoo 19 loads reference data as a full snapshot per session and pushes live updates as bus notifications. ([Odoo 19 pos_session.py](https://github.com/odoo/odoo/blob/19.0/addons/point_of_sale/models/pos_session.py), checked 2026-12-10)
- Square Engineering (2014) clears stored offline payments only after the server acknowledges receipt. ([Square Engineering, 6 May 2014](https://developer.squareup.com/blog/connection-goes-down-business-stays-up/), checked 2026-12-10)
- SQLite-Sync's server rejects unrecognised schema hashes. ([sqlite-sync](https://github.com/sqliteai/sqlite-sync), checked 2026-12-10)
- Electric pages a large initial log through repeated offset requests, and its `must-refetch` response tells a client to drop local data and sync again. ([Electric HTTP API](https://electric.ax/docs/api/http), checked 2026-12-10)
- Practitioner posts advise classifying errors as transient or permanent, moving permanent failures to a dead-letter state without deleting them, and removing outbox rows only after the server acknowledges (search summary only). ([dev.to: hidden problems of offline-first sync](https://dev.to/salazarismo/the-hidden-problems-of-offline-first-sync-idempotency-retry-storms-and-dead-letters-1no8), checked 2026-12-10)

### Assessment

- Assessment: keep tombstones at least 7 days plus a margin, for example 30 days. A device whose cursor is older than the purge horizon gets a reset (a full reference download).
- Assessment: transient errors (database down, lock timeout) return a retryable status without advancing the sequence. Permanent validation failures are quarantined.
- Assessment: a server-issued device epoch, rotated at every enrolment or reset, detects a cloned or restored device: the server rejects a push whose epoch is stale or whose `(device, sequence)` repeats with a different op hash. No source covers this.
- Assessment: devices keep acknowledged ops for a retention window N, so they can re-push after a server restore. `../stack.md` sets N to at least the backup interval plus detection time plus the 7-day offline window.
- Assessment: Odoo shows what an order-level upsert costs: an order synced as a draft can be overwritten, and changes after payment are silently ignored. An immutable op log avoids that.

## Effort and testing

### Findings

- Figma's real-time layer redesign credits 12 engineers and was tested with chaos tests, online cache verification against the primary, and a convergence checker between old and new engines. ([Figma: LiveGraph, 17 May 2024](https://www.figma.com/blog/livegraph-real-time-data-at-scale/), checked 2026-12-10)
- Replicache's home page says: "After five years, thousands of developers, and millions of end users, Replicache is now in maintenance mode." ([replicache.dev](https://replicache.dev/), checked 2026-12-10)
- Rust testing crates on crates.io: `proptest` 1.12.0 (property tests with shrinking) and `turmoil` 0.7.2 ("Simulation testing framework for distributed systems"). ([proptest](https://crates.io/crates/proptest), [turmoil](https://crates.io/crates/turmoil), checked 2026-12-10)
- turmoil 0.7.2 simulates its own network, and axum appears only in an example. ([docs.rs turmoil 0.7.2](https://docs.rs/turmoil/0.7.2/turmoil/), checked 2026-12-10)

### Assessment

- Assessment: no team has published an effort figure for a sync layer. A rough guess for this scope (append-only push plus a small server-authoritative pull) is one engineer for 6 to 10 weeks to a tested first version, then an ongoing share of one engineer.
- Assessment: test with proptest state machines (random commit, push, drop, duplicate, reorder, crash, restore and clone, with invariants such as every committed sale appearing exactly once), a Postgres test with overlapping reference-data writers that asserts no cursor gap, and a load test that replays a 7-day backlog. Real sqlx and Postgres connections are probably outside turmoil, so use it only after a spike.

## PowerSync

### Findings

- The PowerSync Service runs on Node.js and is distributed as a Docker image. ([PowerSync: self-hosting](https://docs.powersync.com/self-hosting/getting-started), [PowerSync service release notes](https://releases.powersync.com/announcements/powersync-service), checked 2026-12-10)
- Release v1.28.0 of 3 November 2026 changed the service licence from the Functional Source License to Apache License 2.0. ([PowerSync service release notes](https://releases.powersync.com/announcements/powersync-service), checked 2026-12-10)
- The source database needs PostgreSQL 11 or newer, `wal_level = logical` and a publication named `powersync`. The replication role is created `WITH REPLICATION BYPASSRLS LOGIN` and needs SELECT. ([PowerSync: source database setup](https://docs.powersync.com/configuration/source-db/setup.md), checked 2026-12-10)
- From PostgreSQL 14, the source and the bucket storage may share a server, at extra CPU cost. Postgres bucket storage is GA, and MongoDB is described as better optimised for higher scale. ([PowerSync: self-hosted instance config](https://docs.powersync.com/configuration/powersync-service/self-hosted-instances.md), [PowerSync: feature status](https://docs.powersync.com/resources/feature-status.md), checked 2026-12-10)
- Documented sizes: development is one unified container with 1 vCPU and 512 MiB and no redundancy. Production splits API processes (1 vCPU and 2 GiB, at least two) and replication (2 vCPU and 4 GiB). The page calls these a starting point. ([PowerSync: deployment architecture](https://docs.powersync.com/maintenance-ops/self-hosting/deployment-architecture.md), checked 2026-12-10)
- An unused replication slot keeps Postgres from deleting older WAL, and a lost slot means dropping it and replicating from scratch. ([PowerSync: Postgres maintenance](https://docs.powersync.com/configuration/source-db/postgres-maintenance.md), checked 2026-12-10)
- Sync Streams went GA on 14 May 2026, and Sync Rules are legacy but fully supported. Stream queries can filter on signed JWT claims through `auth.parameter('key')`. ([PowerSync announcement](https://releases.powersync.com/announcements/ann_7UgfQuNwRmpQk), [PowerSync: stream parameters](https://docs.powersync.com/sync/streams/parameters.md), checked 2026-12-10)
- While mutations are in the client's upload queue, the client does not advance to a new checkpoint. The queue is ordered, so a change that stays at the front holds back every write behind it. ([PowerSync: consistency](https://docs.powersync.com/architecture/consistency.md), [PowerSync: write path](https://docs.powersync.com/handling-writes/write-path/concepts.md), checked 2026-12-10)
- PowerSync does not apply or authenticate writes. The app's write endpoint must store each write before it responds, a retry resends the whole batch, and a permanent failure is answered with a 2xx and a reason. ([PowerSync: write path](https://docs.powersync.com/handling-writes/write-path/concepts.md), checked 2026-12-10)
- The simplest backend gives per-field last-write-wins, deletes win over updates, and there is no counter or increment operation. ([PowerSync: handling update conflicts](https://docs.powersync.com/handling-writes/handling-update-conflicts.md), checked 2026-12-10)
- Custom write checkpoints, needed for asynchronous backends, are on the Team and Enterprise plans and in Enterprise Self-Hosted. ([PowerSync: custom write checkpoints](https://docs.powersync.com/handling-writes/custom-write-checkpoints.md), checked 2026-12-10)
- Client tokens are JWTs with `sub`, `aud`, `iat` and `exp` at most 86,400 seconds apart and a `kid` that matches a JWKS key. ES256 and EdDSA are among the accepted algorithms, and HS256 is for development only. ([PowerSync: custom auth](https://docs.powersync.com/configuration/auth/custom.md), checked 2026-12-10)
- SDK status: Kotlin is GA, Rust is Beta and "currently only tested on Linux", and the Tauri SDK is Alpha. ([PowerSync: feature status](https://docs.powersync.com/resources/feature-status.md), [PowerSync: supported platforms](https://docs.powersync.com/resources/supported-platforms.md), checked 2026-12-10)
- The Kotlin SDK supports encryption through SQLite3MultipleCiphers since 1.9.0 and raw tables since 1.11.0, and Sync Streams need Kotlin SDK 1.7.0 or newer. ([PowerSync: data encryption](https://docs.powersync.com/client-sdks/advanced/data-encryption.md), [PowerSync: raw tables](https://docs.powersync.com/client-sdks/advanced/raw-tables.md), [PowerSync: migrate to Sync Streams](https://docs.powersync.com/sync/rules/migrate-to-sync-streams.md), checked 2026-12-10)
- Advisory GHSA-q6wc-xx4m-92fj (CVE-2026-30870) affected service-core 1.20.0 with Sync Streams config edition 3: certain subquery filters were ignored, so users could sync data that should have been restricted. It was fixed in 1.20.1. ([PowerSync changelog, March 2026](https://powersync.com/blog/powersync-changelog-march-2026), checked 2026-12-10)
- PowerSync Cloud regions are US, EU, Japan, Australia, Brazil and India, and a region cannot be changed after the instance is created. ([PowerSync: cloud instances](https://docs.powersync.com/configuration/powersync-service/cloud-instances.md), checked 2026-12-10)

### Assessment

- Assessment: the documented development footprint alone is half of the 1 GB VM before PostgreSQL and the API, so self-hosting means a VM of at least 2 vCPU and 4 GB. PowerSync Cloud has no Indonesian or Singapore region, so sales data would leave Indonesia. The VM has had 2 vCPU and 4 GB since 22 December 2026, but PostgreSQL and the API share it, and the owner's decision of 11 December stands.
- Assessment: the replication role bypasses RLS, so read-path tenant isolation would rest on Sync Stream queries over JWT claims instead of PostgreSQL policies.
- Assessment: the queue freeze is the main POS concern. A device back after 7 days must upload every sale before it sees new prices, and one sale the API keeps rejecting stalls its catalogue. The ingest must always accept or explicitly reject.
- Assessment: PowerSync removes the outbox, push loop, pull cursor, tombstones and client checkpointing. It does not remove the ingest endpoint (validation, idempotency, rejection policy, stock deltas), device enrolment, token minting, the 7-day lock, per-device numbering, minimum client version or the online-only flows. It adds a Node service, bucket storage, slot monitoring and stream deploys.

## Other sync engines

### Findings

- Electric joined Databricks and Electric Cloud is winding down, with cloud users told to self-host or move. The date, 11 August 2026, comes from the post URL. ([Electric blog](https://electric.ax/blog/2026/08/11/electric-joining-databricks.md), checked 2026-12-10)
- InstantDB is sunsetting, with services until 31 August 2027. ([InstantDB: self-hosting](https://www.instantdb.com/docs/self-hosting), checked 2026-12-10)
- Turso Sync does local reads and writes with explicit push and pull, resolves conflicts as "last push wins", and its guide uses Turso Cloud with no self-hosted server option. The `turso` crates' latest stable release is 0.8.4, published 20 November 2026. ([Turso Sync usage](https://docs.turso.tech/sync/usage.md), [crates.io turso_sync_engine](https://crates.io/crates/turso_sync_engine), checked 2026-12-10)
- SQLite-Sync is Apache-2.0, uses CRDT algorithms, and offers a PostgreSQL extension for self-hosted Postgres. ([sqlite-sync](https://github.com/sqliteai/sqlite-sync), checked 2026-12-10)
- cr-sqlite's last tagged release is v0.16.3 of 17 January 2024. ([cr-sqlite](https://github.com/vlcn-io/cr-sqlite), checked 2026-12-10)

### Assessment

- Assessment: no third engine fits Android plus the Windows and Linux desktop cashier writing offline against a self-hosted PostgreSQL on one small VM. Two engines changed ownership or announced shutdowns in 2026, which is the lock-in risk a 7-day-offline POS cannot absorb.

## When a simple custom protocol is enough

All assessment.

| Condition | This POS |
|---|---|
| Offline writes are immutable facts or commutative deltas | Yes (sales, stock movements) |
| Contested records are edited online-only | Yes (refunds, catalogue, staff) |
| Pulled data is server-authoritative and low-volume | Yes |
| Scope is a small fixed hierarchy | Yes (tenant, outlet, device) |
| Client languages are served by an engine | Partly. The Android apps are Kotlin, which PowerSync serves with a GA SDK. The desktop cashier for Windows and Linux comes after release 1 and is written in Rust with GPUI (decided by the owner on 11 December 2026). |
| Server budget is tight | Yes (one VM of 4 GB that sustains 0.6 vCPU, where an extra sync service is a real cost) |

Signals that should trigger buying later: offline editing of shared records (open bills across
tablets, LAN mode), per-user dynamic queries over large datasets, real-time multi-device
collaboration, and a pull side that grows to many entity types with permission-dependent
visibility.

## Safe-build checklist

All assessment. The owner chose the custom op log, so these nine rules are the minimum. They hold
for every cashier client: the Android cashier in release 1 and the desktop cashier after it.

1. A per-device sequence plus a unique key, with the acknowledgement written and read in the same transaction as the applied ops.
2. Server-side quarantine for permanent failures. Never drop a sale.
3. A gap-free pull cursor through a per-tenant counter row.
4. Tombstones kept longer than the offline lock (about 30 days), plus a reset response.
5. Lost access arrives as deletion and new access as creation, for outlet moves.
6. Versioned ops, a minimum client version and a migration backfill on pull.
7. A device epoch to detect clones and restores.
8. Devices keep acknowledged ops for a retention window N.
9. Property and simulation tests of the invariants.
