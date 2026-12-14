# Services: etcd, PostgreSQL, S3, queues, caches, GreptimeDB and backups

How the `services` duty runs the bundled data services of a comb, backs them up to guardians and hands data over on a takeover. The rules are in [specification.md](specification.md), sections 5, 8, 13, 14 and 18. The code is in `crates/celliary-services`; the panel API is in `crates/celliary-panel/src/api_services.rs`; the PostgreSQL image is in `crates/celliary-services/images/postgres-patroni`.

## How it works

- Every server runs the duty every 15 seconds (`every_ms`). Each server computes the same **plan** from the journal (`plan::build`): which services run in which cell, on which servers, with which ports. The plan is cached until the journal changes.
- Each server then starts the units it owns as Quadlet containers named `celliary-services-*`, with the labels `celliary.system=services`, `celliary.unit` and `celliary.hash`. A unit restarts only when its hash changes, so an agent restart does not restart PostgreSQL. A unit that leaves the plan is stopped. App containers (`celliary.app`) are never touched.
- Only the cell controller creates credentials, so two servers never race. Every value lives in the secret store under `services/<cell>/…`; the journal gets metadata only.
- A server that is not active runs nothing. A comb whose manifests ask for no database runs no PostgreSQL, and one that asks for no bucket runs no SeaweedFS.
- In simulated mode (`celliary demo`) the duty computes the same units and credentials and writes the same journal entries, but runs no tool and opens no connection.

## etcd

- The three voters of each cell run etcd (`celliary-services-etcd`, host network, client port 2379, peer port 2380, data in `<data_root>/etcd/data`). Patroni and GreptimeDB keep their leader locks and metadata in it.
- **Bootstrap.** A voter without data asks the other voters (`services/etcd-members`). If none has a cluster, it starts with `initial-cluster-state=new` and all three voters. If one has a cluster that already lists this voter, it joins with `existing`. If the cluster does not list it yet, it waits.
- **Spares.** When a spare replaces a dead voter, the controller removes the old member first and adds the new one in a later round, one change at a time, so the cluster never loses quorum.

## PostgreSQL with Patroni

- PostgreSQL runs only when a manifest has `[database.<name>] kind = "postgresql"`. There is one Patroni cluster per level per cell, on the three voters (`celliary-services-pg-<cell>-<level>`, scope `<cell>-<level>`).
- Image `localhost/celliary-postgres-patroni:19`: PostgreSQL 19 with Patroni 4.1.5, pgBackRest 2.60.1 and python3-etcd. The recipe (`crates/celliary-services/images/postgres-patroni`) is built into the agent. Set `images.postgres` to a registry image to skip what follows.
- **One build per comb.** Servers share the image over the node API instead of each building it:
  - A server that has the image keeps an archive of it (`podman save | gzip -1`) at `<data_root>/images/<image>.tar.gz`, with its size and SHA-256 next to it, and serves it with the duty calls `services/image-info` and `services/image-chunk` (2 MiB per call).
  - A server that needs the image asks the active servers, its own cell first and voters first. It downloads from the first one that has an archive, at most 64 MiB per round, resuming from a `.part` file, checks the SHA-256 and runs `podman load`. A source whose archive does not match is skipped from then on.
  - It asks up to eight servers per round. When none of them has an archive, it builds the image with `podman build`, unless one of them is building it, or also needs it and has a lower id: then it waits for that one. After 30 minutes of waiting it builds the image itself.
  - The server reports `postgres-image` with the role `copy`, `build` or `wait` and the progress in the detail.
- **Why not zot.** zot is approved for the build server, but a comb may not run one, and a cell must be able to start alone. The node API is there on every server and already authenticates every call.
- Ports: each level gets a slot (0–499) by hash; PostgreSQL listens on 15000 + slot, the Patroni REST API on 15500 + slot.
- **Replication.** `synchronous_mode` and `synchronous_mode_strict` are on: a commit waits for one synchronous standby, and writes stop rather than lose that guarantee. `failsafe_mode` and `use_pg_rewind` are on. The leader lock is in the cell's etcd.
- **Configuration.** The duty writes `patroni.yml` and `pgbackrest.conf` to `<data_root>/pg/<scope>` (owner uid 999, mode 0600) and mounts that folder read-only at `/etc/celliary`. The superuser, replication and rewind passwords come from `services/<cell>/pg/<level>`.
- **App databases.** For each `[database.<name>]` of app `<app>` the writer creates the role and database `<app>_<name>`. The password is created once at `services/<home>/db/<level>/<app>/<name>`. The duty sends PostgreSQL a SCRAM-SHA-256 verifier computed in Rust, so the password never appears in a command line. `PUBLIC` loses `CONNECT` on the database.
- **Local-read copies.** A component with `scale.database = "local-read"` that runs in another cell gets an asynchronous replica in that cell: a member of the home cluster with the tags `nofailover` and `nosync`, using the home cell's etcd. Its replication slot is kept at most `max_slot_wal_keep_size` (8GB). The primary never leaves its home cell, except on a guardian takeover.

## S3

- **Bundled.** When a cell's S3 is `bundled` and something needs it (a bucket, a guarded cell's backups, or GreptimeDB on S3), the voters run `weed server` with master, volume, filer and S3 gateway (`celliary-services-s3`), and the other workers run volume servers (`celliary-services-s3-volume`). Replication `010` keeps each object on two racks; the rack is the site, so copies sit on two sites.
- Ports: master 9333, volume 9340, filer 9350, S3 9360 (HTTP) and 9361 (HTTPS); gRPC ports are these plus 10000. HTTPS uses a cell CA and certificate made with rcgen and kept at `services/<cell>/s3/tls`; pgBackRest needs it.
- **Identities.** The duty uploads `/etc/iam/identity.json` to the filer: an admin identity, one per app with buckets (rights on its own buckets only), and one per guarded cell (rights on `celliary-backup-<cell>` only). Keys are created once at `services/<cell>/s3/admin`, `…/s3/app/<level>/<app>` and `…/s3/guard/<cell>`.
- **Buckets.** Each `[bucket.<name>]` becomes `<cell>-<level>-<app>-<name>`.
- **External.** When a cell's S3 is `external`, no SeaweedFS runs. The controller lists the buckets with the keys at the cell's `secret_ref`, creates missing ones (with the cell's prefix), and reports whether the endpoint answers. Store the keys with `celliary s3-keys <name> --access-key <id>` (or `PUT /api/v1/s3-keys/{name}`); the reference is `shared/s3/<name>`.

## Queues, caches and GreptimeDB

- **Queues.** `[queue.<name>]` runs Apache Iggy 0.10 per level per cell on up to three voters (`replicas` asks for more or fewer). With more than one replica the servers form a VSR cluster. Each app gets the stream `<home>-<app>`, a topic per queue and its own user with rights on its stream. Ports: TCP 16000 + slot, HTTP 16500 + slot, replication 17000 + slot. Iggy clustering is new upstream. A test against the real image (`iggy_replicates_across_three_replicas_and_keeps_writing_without_its_primary`) starts three replicas with the units the duty writes, writes through the app's own user, stops the primary, keeps writing, restarts it and waits for it to catch up.
- **Caches.** `[cache.<name>]` runs RIVET per level per cell on one voter, port 17500 + slot. RIVET is a separate project; its release has an OCI archive that `podman load` turns into `localhost/rivet:0.2.0`. The image comes from `services.images.rivet`. When it is not set, caches are reported as **not available** and no container starts.
- **GreptimeDB** runs a flownode for continuous aggregations alongside each datanode. It runs in distributed mode on two voters of each cell: metasrv (metadata in the cell's etcd under `/celliary/greptime/<cell>`), datanode, flownode and frontend. Ports: HTTP 4000, gRPC 4001, MySQL 4002, PostgreSQL 4003, metasrv 3002/4010, datanode 3001/4011. Storage is the local disk by default; it is S3 when the cell's S3 is external, or when `greptime.storage = "s3"` and the cell runs bundled S3. The write-ahead log is local, so regions do not fail over automatically: that needs a remote WAL (Kafka), which is not in the approved stack. If a datanode's server dies, its regions are unavailable until it returns.

## What an app receives

The duty adds lines to the app's container unit. Values that are not secret are environment variables; passwords and keys are Podman secrets (`Secret=…,type=env`), created on the server from the secret store through a root-only temporary file.

| Request | Environment | Secrets |
|---|---|---|
| database `main` | `CELLIARY_DB_MAIN_HOST`, `_PORT`, `_NAME`, `_USER`, `_URL` (all voters, `target_session_attrs=read-write`), `_READ_URL` in local-read copies; with one database also `PGHOST`, `PGPORT`, `PGDATABASE`, `PGUSER`, `PGTARGETSESSIONATTRS` | `CELLIARY_DB_MAIN_PASSWORD`, `PGPASSWORD` |
| buckets | `CELLIARY_S3_ENDPOINT`, `CELLIARY_S3_REGION`, `CELLIARY_BUCKET_<NAME>`, `AWS_ENDPOINT_URL`, `AWS_REGION` | `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` (also as `CELLIARY_S3_…`) |
| queue `events` | `CELLIARY_QUEUE_EVENTS_ADDRESS`, `_HTTP`, `_STREAM`, `_TOPIC`, `_USER` | `CELLIARY_QUEUE_EVENTS_PASSWORD` |
| cache `sessions` | `CELLIARY_CACHE_SESSIONS_ADDRESS` | |

`GET /api/v1/services/apps/{level}/{app}/connection` shows the same per copy, with secret names and store paths but never values.

## Backups

- **PostgreSQL.** pgBackRest writes to every guardian of the cell (`repo1…`) and to each `services.extra_repos` entry. An extra repository is an S3 bucket outside the comb, the off-site copy of a comb with one cell; its keys are stored with `celliary s3-keys` like those of external S3, and `secret_ref` names them:

  ```toml
  [[services.extra_repos]]
  name = "offsite"
  endpoint = "s3.eu-central-2.example-storage.com"
  region = "eu-central-2"
  bucket = "acme-celliary-backup"
  secret_ref = "shared/s3/offsite"
  retention_full = 4
  ```
 On a guardian the repository is bucket `celliary-backup-<cell>`, path `/pgbackrest/<scope>`, over HTTPS with the guardian's CA. Every repository is encrypted (`aes-256-cbc`) with the cell key at `services/<cell>/backup`, and keeps its own number of full backups (`guardian_retention_full`, or the extra repository's `retention_full`). WAL is archived asynchronously to all repositories.
- **Schedule.** Full weekly, differential daily, incremental hourly, per repository, read from `pgbackrest info`. Each run writes `BackupDone` (service `postgresql/<level>`, repository, kind, size, duration).
- **Restore check.** Weekly per repository, the writer restores the latest backup into a scratch container (`podman run --rm`, PostgreSQL in it, no network service), waits for recovery, and counts the tables of every app database. The result is `RestoreChecked`. `POST /api/v1/services/backups/run` and `/restore-checks/run` run either now (operator or admin, cell in scope).
- **Guardian credentials.** The controller asks each guardian for its repository (`services/repo-credentials`); only cells the guardian guards get an answer, and only for their own bucket.
- **Escrow.** Every 10 minutes the controller copies `services/<cell>/…` to each guardian's secret store (`services/escrow`), so a guardian can restore without the dead cell. A rebuilt cell takes its secrets back with `services/escrow-get`.
- **Off-site escrow.** With `extra_repos`, the controller also seals `services/<cell>/…` (the backup cipher key, database and S3 passwords) to the comb's root key, and to each holder's key with a threshold root, at the same interval, and writes it to `celliary-escrow/<cell>.json` in every extra repository (path-style S3 requests). Nobody without a root key can read it. After losing the whole cell, download the file and run `celliary escrow-open celliary-escrow/<cell>.json --root-key root.key`: it prints the secrets, among them the cipher key pgBackRest needs to restore (`services/<cell>/backup`, field `cipher_pass`).
- **Buckets** copy continuously to each guardian with `weed filer.backup` (`celliary-services-s3-sync-<guardian>`), into `celliary-backup-<cell>/buckets/<cell>`. A running copy is recorded daily as `BackupDone` with kind `sync` and service `s3`.
- **Logs.** Daily, the first GreptimeDB server exports the database to the guardian with `COPY DATABASE … TO 's3://celliary-backup-<cell>/greptime/<date>/' WITH (FORMAT='parquet', START_TIME, END_TIME)`, recorded as `BackupDone` with service `logs`.

## Guardians, takeover and return

- **Hot guardians** run a standby cluster of each level of the guarded cell (`standby_cluster` following the home voters through the replication slot `follow_<guardian>`). **Cold guardians** run nothing until a takeover.
- **Takeover** (`GuardianTakeover`): a hot guardian clears `standby_cluster` through the Patroni API and promotes; a cold guardian starts a cluster that restores from its pgBackRest repository and promotes. App connection settings point at the guardian. Home servers that are still alive become a standby of the guardian.
- **Return** (`GuardianReturn`): the home cluster first catches up as a standby of the guardian. The guardian then demotes itself to a standby of the home cell; the home cell promotes only after the guardian is no longer a writer. A cold guardian then stops its cluster.
- **Buckets on takeover.** The guardian serves the cell's buckets under the same names. Its first S3 server copies each one from the backup copy (`celliary-backup-<cell>/buckets/<cell>/<bucket>`) inside its filer, file by file (`cp.from`; SeaweedFS refuses to move or copy whole directories across buckets), keeping objects that already exist, and leaves a marker at `/etc/celliary/takeover/<bucket>` so it never copies again.
- **Buckets on return.** Once the home cell serves a bucket again, the guardian's first S3 server copies it back:
  - it lists the bucket in its filer and in the home cell's S3 (ListObjectsV2 over HTTPS, with the app's own keys from the escrow and the home cell's S3 CA);
  - it uploads an object when the home cell lacks it, or when the guardian's copy differs (size or MD5) and is newer (to the second);
  - when every object is copied, it deletes its own copy of the bucket and the marker, and writes `bucket_handback` with the number of objects copied;
  - on an error it keeps both and tries again in the next round.
- **What the hand-back copies.** It copies objects and leaves deletions alone: an object deleted on the guardian during the takeover stays at home. Each object is read into memory before it is uploaded. The hand-back serves bundled S3 at home; with external S3 the app's data stays on the guardian until an admin moves it.
- During a takeover, components of the taken-over cell are placed on the guardian (`CombState::home_of`) and come back when the cell returns.

## Status

- Each server reports its services in its report (`services`): name, kind, health, role and detail.
- `GET /api/v1/services` returns those reports and the plan per cell; `GET /api/v1/services/backups` returns the last backup, the last good backup and the last restore check per cell, service and repository.

## Settings

The agent's `[services]` table: `enabled`, `every_ms`, `etcd`, `data_root`, `images.*` (including `images.rivet`), `ports.*`, `backup.*` (intervals in milliseconds, `guardian_retention_full`, `escrow_every_ms`), `extra_repos` (name, endpoint, region, bucket, `secret_ref` with `access_key` and `secret_key`, `retention_full`, `verify_tls`, `path_style`), `max_slot_wal_keep_size`, `s3_region`, `rivet_container_port`, and `greptime.*` (`enabled`, `storage` = `auto`, `local` or `s3`, `export_every_ms`, `database`). Unknown keys are logged by the agent and ignored.

## Firewall

Between servers of a cell the services need: etcd 2379–2380; PostgreSQL 15000–15499 and Patroni 15500–15999; Iggy 16000–17499; RIVET 17500–17999; SeaweedFS 9333, 9340, 9350, 9360–9361 and 19333, 19340, 19350; GreptimeDB 3001–3002, 4000–4011. Across cells: PostgreSQL and Patroni ports for standby and local-read replicas, the home cell's etcd client port 2379 for local-read replicas (they use the home cell's etcd), and S3 HTTPS 9361 for backups and bucket copies. The SeaweedFS filer port (9350) has no authentication: it must stay closed to everything but the cell's own servers.

When a WireGuard tunnel between two servers of a cell carries the class `etcd`, `postgres_sync` or `iggy`, the services keep the same addresses and ports, and the routing rules of the `net` duty send that traffic through the tunnel ([net.md](net.md), "WireGuard fast tunnels").
