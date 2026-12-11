# Celliary specification, version 1

Status: version 1, 2026-12-10. Statements marked **(eng.)** are engineering choices that may change; the rest are the design's rules. The [roadmap](operations.md#roadmap) lists what comes next.

Celliary runs applications on plain servers grouped into cells across the planet. It has no centre and does not use Kubernetes. An operator gives it servers by address and password; Celliary builds the network, places the services, releases new versions without interruption, backs everything up to guardian cells, repairs what it can and shows the whole fleet on a world map.

## 1. Rules

- No Kubernetes, now or later.
- Celliary's own code is Rust. Approved third-party tools are used as they are; our code calls them and does not patch them (exception: Apache Iggy, which we may rewrite as our own).
- No centre: an admin connected to any cell sees the same panel and can do everything their rights allow.
- No open ports on servers, except on entry servers and the ports an admin opens explicitly.
- Every release is seamless: the new instance is ready before traffic moves to it.
- An application does not have to know how Celliary works (level 1). An application that wants data spread over cells uses the SDK (level 2).
- What ships with Celliary is a default, not an obligation. Bundled services stay off until a manifest asks for them, and bundled components can be swapped through adapters.

## 2. Vocabulary

| Term | Meaning |
|---|---|
| Comb | One Celliary installation: all its cells, levels and servers. One comb per company or project. |
| Cell | Three sites with a round trip of 5 ms or less between them, running the stateful services for what it hosts. The unit of placement and of failure. |
| Site | One failure domain of a cell: a data centre, or at least a separate physical host. |
| Server | A machine joined to the comb. Roles: voter, worker, entry, spare. |
| Level | An isolated layer of the comb: its own applications, databases, secrets, network, quotas and admins. Production and staging are levels. |
| Application | What runs in a level: components, plus the services it asks for. |
| Component | One container image of an application, with its ports, health check, resources and scaling rules. |
| Zone | A named set of cells, usually a country or jurisdiction; scopes admin rights. |
| Guardian | A cell that holds backups of another cell, hot (live copy) or cold (backups only), and can take it over. |
| Face | A cell's latency neighbour. Faces are measured, not configured; traffic between cells follows them. |
| Fast tunnel | A direct WireGuard tunnel between two servers, for a path too slow through OpenZiti. |
| Action journal | The replicated log of every change to the comb. The state of the comb is the replay of the journal. |
| Unit | (Level 2) anything with exactly one home cell at a time: an account, a group, a ledger. |
| Danger | The status of a cell that works but has a problem: it lost redundancy, a server is quarantined, a site is gone. |
| Outage | The status of a cell that does not work at all. The panel proposes a takeover by a guardian. |
| Adapter | A replaceable way of doing one job: the S3 storage, the root-of-trust key, the admin's second factor. |

## 3. Components of Celliary

One binary, `celliary`, with two roles **(eng.)**:

| Mode | Runs on | Does |
|---|---|---|
| `celliary agent` | every server | Applies the journal to its server: Quadlet units, Envoy, firewall, clock repair, and later Ansible runs and OpenZiti enrolment. Writes metrics and logs, probes latency and clocks, reports health. One agent per cell is the cell controller. On voters the agent also serves the panel (Leptos, WebAssembly) and its API: it reads the local copy of the journal, asks other cells for live data and writes changes as journal entries. |
| `celliary` (command line) | an admin's machine | `init`, `join`, `login`, `status`, `journal`, `deploy`, `act`, `failover`, `password`, `root-sign`, `grafana`, `demo`. `act` performs any journal action, so everything the panel does is reachable. Talks to any cell's API. |

**Node API.** Agents call each other over HTTP at `/agent/v1/`: sync the journal, report health, read a cell's live reports, ping for round trip and clock. Every request is signed by the calling server's key over its path, time and body hash, and checked against the journal's list of servers; a request more than two minutes off is refused **(eng.)**. Once OpenZiti is applied, the same API runs through it.

**Cell controller.** Every agent of a cell's voters is a candidate. With etcd configured, one holds a lease in the cell's etcd. Without it, the controller is the live voter with the lowest id, as each voter sees from its probes **(eng.)**. The controller places components, runs releases, replaces dead servers, scales, schedules drills and sends alerts for its cell. There is no controller for the whole comb: comb-wide changes are journal entries that every cell's controller applies to itself.

**System store.** Celliary keeps its own data in an embedded store, redb, inside every agent **(eng.)**. The data is the journal copy, the port allocations of the server and the panel's sessions. Celliary itself needs no PostgreSQL, so a comb whose applications ask for none runs none.

## 4. The action journal

The journal takes the place of a global directory, because writes must work on every side of a network split and conflicts resolve by "the latest wins".

- **Entries.** Every change is an entry: origin server, sequence number, author (root, admin or controller), hybrid logical clock timestamp, the version vector the author had seen, kind, body, the signature of the origin server and, for root actions, root signatures. The origin is a server rather than a cell, so that every server numbers its own entries without coordination **(eng.)**.
- **Storage.** Each server appends its own entries to its system store. An entry counts once voters on two sites of its cell hold it.
- **Replication.** Servers exchange entries with the servers of their cell and with two servers of every other cell they reach, by version vectors per origin server. Every server eventually holds every entry.
- **State.** Every server replays all entries ordered by (timestamp, origin, sequence). The result is the same on every server that holds the same entries.
- **Merge rules.**
  - Entries that touch different things all apply.
  - Two entries that touch the same thing: the later one wins.
  - A revocation of rights wins over every later action of the revoked admin.
  - Kind-specific rules for level 2 units are in section 12.
- **Clock.** Hybrid logical clocks: physical time plus a counter, with chrony on every server. Every agent measures its offset against its peers on each probe, from the fastest of the last five round trips. A server whose clock is off by more than one second stops writing entries **(eng.)**.
- **Clock repair.** The cell first repairs the clock by itself, with the same steps every time **(eng.)**:
  1. restart chrony if it is not running;
  2. check that the time sources answer, and fall back to the other servers of the cell;
  3. step the clock with `chronyc makestep`;
  4. write the time to the hardware clock;
  5. on a virtual machine, check the hypervisor's time sync.
- **Quarantine.** Only a quarantine for the clock stops a server's or a cell's entries from being accepted; notes and alerts still pass, so a quarantined cell can say what is wrong. A server quarantined for another reason, such as a full disk, keeps writing **(eng.)**.
  - **Server.** If the clock is still wrong, the server is taken out: its work moves to other servers, and the cell is in danger. It keeps repairing itself. When its clock has been right for ten minutes, it asks to come back, and the cell checks the clock against its own before letting it in.
  - **Whole cell.** If the clocks of a whole cell drift, for example because it lost every time source, the cell is taken out of the comb the same way. Other cells stop accepting its entries and moving units into it, and it asks back once its clocks are right. Its applications keep serving users meanwhile **(eng.)**.
- **Split.** While cells cannot reach each other, the panel shows a banner on every side: which cells are reachable, since when. Actions that cannot be merged cleanly ask for an explicit confirmation (failover, relocation of the same unit, unique names). After reconnection the panel lists every conflict the merge resolved.

## 5. Servers

### Join

1. The admin changes the provider's root password, then gives Celliary the address and the password, in the panel or with `celliary join`, naming the cell, the site, the city of the site and the roles.
2. Celliary connects once over SSH with the password. It checks the operating system (Debian 13 or Ubuntu 24.04), the virtualisation, the resources and the round trip to the other servers of the cell (5 ms or less).
3. It installs the agent, creates the admin user with a key, disables password login and root login over SSH, and forgets the password. The root password stays as the admin set it and opens the provider's console in an emergency.
4. The agent enrols in OpenZiti. From then on the agent works only through OpenZiti, and SSH is closed by the firewall.
5. The join is a journal entry; the cell controller assigns the server its work.

### Roles and placement

Placement is a fixed rule per role, not a scheduler.

| Role | Runs |
|---|---|
| Voter | The first server of each site. Always: etcd, OpenBao, the system store, the panel, GreptimeDB (on two of the three voters), an OpenZiti controller where the comb places one. Only when a manifest asks: PostgreSQL, the SeaweedFS master, Iggy replicas. |
| Worker | Every server. The agent, Envoy, the stateless components of applications, and a SeaweedFS volume server when the bundled S3 is used. |
| Entry | Servers the admin marks. Public ports: the applications' public listeners, ACME on port 80, an OpenZiti edge router. |
| Spare | Joined, enrolled, with nothing assigned. |

### Dead servers and spares

- A server is dead when at least two other servers of its cell have lost it for two minutes **(eng.)**.
- Stateless work moves to other workers at once.
- Voter work moves to a spare on the same site:
  - the dead etcd member is removed and the new one added;
  - a new PostgreSQL replica, where PostgreSQL runs, is made from a backup;
  - SeaweedFS re-replicates its volumes.
- With no spare on the site, the cell runs in **danger**: the map shows it in red and alerts repeat until a server arrives.
- The admin can set a rule of N spares per site; Celliary alerts when fewer are joined.

### Removing a server

A live server is drained first: its primaries are handed over, volumes moved, members removed. Then the agent stops everything and the server leaves the journal.

## 6. Cells and the comb

- **Init.** `celliary init` creates the comb: the root key for the cell map (held through an adapter, section 10), the first comb-wide admin and the OpenZiti network.
- **Cell creation.** The admin names the cell, its sites with cities, its zone, its guardians (hot or cold each) and optionally an external S3. A cell becomes active when each site has a voter.
- **Cell map.** The signed list of cells, their entry servers and their public keys. Cells and clients accept only maps signed by the root.
- **Status.** A cell is healthy, in danger (it works but has a problem) or in outage (it does not work). On outage the panel proposes a takeover by a guardian (section 13).
- **Capacity.** The controller tracks headroom: CPU, memory, disk, database size. Near the limit it warns and proposes opening a new cell in the same region, listing the servers to get.
- **Versions.** All cells run one version of Celliary, updated in waves. Versions N and N−1 must work together, because they meet during a wave and in a cell cut off by a split.

## 7. Network

- **OpenZiti everywhere.**
  - Every server, admin device and service has an identity. Services bind and dial through OpenZiti, and policies say who reaches what.
  - Controllers form a Raft cluster of three or five, each in a different cell.
  - Routers run on every server **(eng.)**. Edge routers with public listeners run on entry servers.
- **Faces.** Each cell's routers link to the routers of its nearest cells by measured latency, so traffic between cells follows faces and OpenZiti chooses the path. Links are recomputed from measurements every minute. A new neighbour replaces an old one only if it is at least 20% closer for five minutes in a row **(eng.)**.
- **Fast tunnels.** A path class can be switched to a direct WireGuard tunnel between the servers involved. The candidates are synchronous PostgreSQL replication, etcd, Iggy replication and media. Whether they are needed is decided by measurement in the harness and on real servers.
- **Entry servers and ports.** Only entry servers listen publicly. An admin can open a port on any server or group of servers from the panel, optionally until a given time; the agent applies it to the firewall.
- **Latency map.** Every agent probes every other server of its cell and its cell's faces every ten seconds and reports the round trips. The map draws them.
- **Devices of level 2 applications.** They carry the signed cell map, measure entry servers themselves and choose; GeoDNS serves only the first connection.

## 8. Levels, applications and services

### Levels

- A level isolates:
  - applications, databases, S3 buckets, secrets and quotas;
  - network: no OpenZiti policy connects two levels;
  - admins: a level's admins see only their level.
- **Staging.** "Create staging from production" copies a level's manifests into a new level with its own databases, secrets and domains (`stage.<domain>`), smaller resources and lower priority.
  - A staging level runs on all servers or on servers the admin picks.
  - When resources run short, staging is squeezed first.
  - A comb whose levels are all staging is a staging comb.

### Describing an application

Three ways, read into one model:
- **The Celliary manifest** in TOML, with every option;
- a docker-compose file;
- Quadlet files.

Options that only Celliary has (placement, scaling, guardians, units) exist only in the manifest.

```toml
[app]
name = "crm"
level = "production"
cells = ["madrid"]

[component.web]
image = "registry.example/crm-web@sha256:..."
ports = { http = 8080 }
health = { http = "/readyz", interval = "5s" }
resources = { cpu = 1.0, memory = "1GiB" }
public = { domain = "crm.example.org", port = "http" }
drain = "30s"

[component.web.scale]
min = 2
max = 10
cpu_above = 0.75
cells = ["madrid", "lisbon"]
database = "local-read"

[database.main]
kind = "postgresql"
size = "50GiB"

[bucket.files]
kind = "s3"

[cache.sessions]
kind = "rivet"

[queue.events]
kind = "iggy"
replicas = 3

[secret.smtp]
shared = false
```

### Services out of the box

Every service below ships with Celliary and is off by default. It runs only in the levels and cells whose manifests ask for it, which takes a couple of lines. OpenBao is the exception: Celliary needs it itself.

| Service | Tool | Turned on by | Shape |
|---|---|---|---|
| Relational database | PostgreSQL with Patroni | `[database.<name>]`, `kind = "postgresql"` | One cluster per level per cell, three voters, strict synchronous replication; a dedicated cluster on request. Patroni keeps its leader lock in the cell's etcd; Consul is not used. |
| Object storage | SeaweedFS, or any S3-compatible storage the admin chooses | `[bucket.<name>]` | A bucket per application. Bundled: copies on two sites. External (Amazon S3, MinIO, a provider's S3): its durability is the provider's; Celliary checks that it answers and shows it in the panel. Chosen per comb or per cell. |
| Key-value and cache | RIVET | `[cache.<name>]` | One instance per level per cell; a cache, whose data may be lost on restart. |
| Queue | Apache Iggy | `[queue.<name>]` | A three-replica cluster per level per cell. It holds important data only after it passes the harness failure tests. |
| Secrets | OpenBao | always | In every cell (section 10). |

### Where an application lives and how it scales

- An application lives in one cell plus its guardians, or as independent copies in several cells.
- **Placement.** Copies of a component are spread over the sites of the cell first, then over servers. Among equal servers the choice is by rendezvous hashing of the component and the server, so the same comb always gives the same placement, and losing a server moves only the copies it ran **(eng.)**. The number of copies the controller chose is a journal entry, `scale_set`, so every server computes the same placement.
- **Scaling.** The controller watches each component's CPU, memory and response time. A component that is over its limits and allowed to scale gets another copy, up to `max`, in the cells its manifest allows.
- **Scaling and the database.**
  - The PostgreSQL primary and its synchronous standbys never leave their cell; the controller refuses any placement that would move them.
  - A copy in another cell with `database = "local-read"` gets an asynchronous read replica there, tagged `nofailover` and `nosync`, with `max_slot_wal_keep_size` set.
  - Writes go to the home primary.
  - The panel shows the latency each allowed cell adds per query, and warns when a writing component may go to a distant cell.

## 9. Releases

- **How a release starts.** From the panel by hand, or automatically from the CI pipeline.
- **On one server:**
  1. The agent starts the new instance next to the old one, on its own port.
  2. When it reports ready, the agent switches Envoy's routes to it. Routes are file-based dynamic configuration, swapped atomically.
  3. The old instance gets its drain time, then stops.
- **Public UDP listeners**, such as an application's QUIC edge, cannot be switched by Envoy. Both instances share the port with `SO_REUSEPORT`. A reuseport eBPF program steers each packet by the instance id that the server encodes in its QUIC connection ids, so existing connections stay with the old instance until they end **(eng.)**.
- **Order.** One server first (canary), then the rest of its cell one by one, then cell by cell in waves. A failed health check or a rise in errors stops the release and switches routes back to the old instance, which is still running.
- **Databases.** Schema changes must work with the old and the new version: add, switch, remove later. Celliary runs the migration step a component declares before the switch and refuses a release whose manifest does not declare migrations as compatible **(eng.)**.
- **Celliary itself** updates the same way, in waves.

## 10. Secrets, certificates and trust

- **OpenBao** in every cell holds the cell's secrets and a copy of the comb's shared secrets.
  - Its unseal shares are held by the cell's voter agents, two of three needed **(eng.)**, so the cell unseals itself after a restart.
  - Shared secrets are few, because a captured cell exposes them.
- **Rotation.**
  - Secrets and internal certificates rotate automatically: certificates every 30 days, passwords every 90 days **(eng.)**.
  - A button rotates everything at once.
  - Revoking an admin rotates everything that admin could read.
- **Public certificates.** Let's Encrypt through ACME by default: HTTP on entry servers, or DNS through the DNS provider's API, which is required for wildcards. An admin may upload their own instead.
- **DNS.** The admin chooses, per comb: Celliary through a provider's API (Cloudflare first), records created by hand from a list the panel shows, or Celliary's own DNS (Hickory DNS) on entry servers.
- **Root of trust.** The cell map and comb-wide admin grants are signed by the root key. How the key is held depends on the settings and the adapters connected:
  - a hardware key, kept offline; the key never leaves the device;
  - a key file, optionally encrypted with a password;
  - a password or OTP: the key is held split across cells and released when the password or code is presented **(eng.)**;
  - k of n comb-wide admins, each through their own adapter.

  The panel shows how strong the chosen way is. A password or OTP alone is the weakest, because whoever captures the cells holds the key's parts.

## 11. Admins

- **Roles:** viewer, operator, admin.
- **Scopes:** a zone, a level, or the whole comb. Comb-wide changes (cell map, new cells, root of trust) need a comb-wide admin.
- **Login** to the panel is from a device enrolled in OpenZiti, desktop or phone. The second factor goes through an adapter: a passkey or hardware key, a key file, a password or OTP, as the settings allow. The panel is never on a public port.
  - **Key.** The panel sends a one-time challenge; the admin's key file signs it.
  - **Password.** The password is stored as an Argon2id hash in the journal. The one-time code secret is stored sealed with a key derived from the password, so the journal alone does not reveal it **(eng.)**.
  - **Sessions.** Tokens are signed by the voter that issued them and expire; sign-out revokes them **(eng.)**.
  - Admins reach the panel through OpenZiti (the service `celliary.panel`). The firewall keeps the panel's port closed to everything else; an SSH tunnel is the fallback.
- **Audit log.** Every action is a signed journal entry, recording the role and scope used.
- **Rights.** Granting and revoking are journal entries.
- **No two-person rule** for actions in the panel. The threshold applies only to the root of trust, when switched on.

## 12. Level 2: the SDK

For applications that spread their data over cells, such as a messenger.

- **Units and home cells.** The application declares kinds of units. Each unit has a home cell and an epoch, recorded in the journal.
- **Relocation** is a protocol between the source and the target cell, needing no majority:
  1. the source fences the unit;
  2. it ships the bundle;
  3. the target activates it.

  Both cells record the move in the journal with the new epoch. A write with an old epoch is refused, and the cell answers `moved`.
- **Unique names**, such as usernames. Each name hashes to an arbiter cell, which decides claims on it. During a split, a cell that cannot reach the arbiter accepts the claim, and the merge rule decides.
- **Handoff.** Exactly-once transfer between cells: outbox and inbox, in order per pair of cells, deduplicated by recipient and operation.
- **Failover to a guardian** is the only change of home that one side makes alone. If both sides of a split fail over, the merge applies the rules of the application. For a messenger, for example:
  - messages are united by id;
  - the later failover keeps the unit, and the other owner's accepted messages are handed off to it;
  - an MLS group keeps the winner's branch, and members of the other branch rejoin;
  - a username stays with the later claim, and the other account is told.
- **Clients** carry the signed cell map and choose their entry server by measured round trip.
- **What the SDK provides.** The SDK is Celliary's own library. Applications use it and write only their own handlers:
  - units, home cells and epochs;
  - routing and `moved`;
  - handoff;
  - bundles and guardian replication;
  - links;
  - access tokens with their per-cell spent sets.

## 13. Guardians, backups and failover

- **Guardians.** For each cell, the admin picks guardians on the map, hot or cold each. The panel shows the size, the transfer, the distance and the expected takeover time of each.
- **Backups.**
  - pgBackRest writes to several repositories: each guardian's S3, bundled or external, and optionally another external S3. Each repository has its own retention and is encrypted with the source cell's key.
  - Buckets replicate to guardians.
  - Logs are copied to guardians too.
- **Hot guardians** also receive the cell's live copies: level 2 bundles, and standby replicas of level 1 databases, tagged `nofailover` and `nosync` until a takeover.
- **Cell failover** is decided by an admin. Celliary detects the loss, proposes the nearest live guardian with the capacity, shows its lag, and performs the takeover after confirmation.
- **Restore drills.** Every backup repository is restored into a scratch cluster once a week, and the result is reported **(eng.)**.

## 14. Observability

GreptimeDB keeps metrics, logs and traces in one store. Grafana is an interim second view until the panel's screens cover everything.

- **Metrics.** The agent writes node and container metrics and latency probes to GreptimeDB, keeping 30 days. GreptimeDB flows keep five-minute averages and maxima for a year **(eng.)**.
- **Logs.** The agent writes its own errors and the logs of containers; applications may send OpenTelemetry logs. Raw logs are kept seven days. A flow keeps a copy with user IP addresses and account ids masked, for 30 days **(eng.)**.
- **Traces.** Applications send OpenTelemetry traces to GreptimeDB. A flow keeps requests, errors and a latency sketch per service and minute. The panel shows services with their rates, errors and percentiles, the service map, single traces, slow requests and grouped errors.
- **Placement.** GreptimeDB runs on two voters of each cell, on the cell's S3, with copies to guardians **(eng.)**. An agent writes to the GreptimeDB address in its config; `celliary join` sets it to the first voter of the cell.
- **Grafana.** `celliary grafana` writes the data sources and the dashboards for cells and services.
- **Alerts.** Each cell's controller evaluates alerts for its cell, and for any cell that went silent.
  - Alerts are recorded in the journal, so cells do not repeat one another.
  - Channels: a bot in the admins' chat first, then an external channel (Telegram or e-mail), and a call or SMS to the admin on duty for critical alerts.
- **Cost.** The admin enters each server's price, plus custom monthly or yearly items, per cell or for the whole comb. The panel shows the total and splits it by cell, level, application and guardian.

## 15. The panel

**The panel's UX and UI are a first-class requirement.** The principles:
- **The map is the home screen.** Everything else opens from the map or from a command palette (Ctrl+K).
- **Live, not refreshed:** statuses, latency and alerts update as they happen.
- **Consequences first.** Every action shows before confirmation what it will do: which servers, how long, what traffic moves. Where it can, it offers undo.
- **The keyboard reaches everything.** Light and dark themes, and a layout that works on a phone.
- **Calm by default.** Healthy things stay quiet. Danger and outage stand out, and so does a split.

- **World map** (MapLibre GL with Protomaps tiles stored in S3):
  - cells at their cities, coloured by status;
  - faces as lines labelled with their latency;
  - zooming into a cell shows its servers and their links.
- **Server card:**
  - CPU, memory, disk and network;
  - containers and their health;
  - top processes, sampled by the agent;
  - recent errors from the logs;
  - cell, site, roles and level placements.
- **Everything else:** levels and applications, releases, guardians, ports, DNS, certificates, admins, costs, the audit log, the split banner and the conflict list, drills.
- **Every action** is available, within the admin's rights. The panel adapts to a phone screen.

## 16. Failure drills

- Scheduled by an admin, in production too: kill a server, cut a site, fail a cell over to a guardian and back.
- Every drill is announced in the admins' chat beforehand.
- A drill is skipped if anything is unhealthy when it is due, and stops at the first unexpected error.
- The report goes to the journal and the chat.

## 17. Repository layout **(eng.)**

```
celliary/
  Cargo.toml            workspace
  crates/
    celliary/           the binary: agent, panel, command line
    celliary-core/      types, hybrid logical clock, journal model, merge rules
    celliary-journal/   storage and replication of the journal
    celliary-manifest/  TOML manifest, docker-compose and Quadlet import
    celliary-agent/     server work: Quadlet, Envoy, firewall, Ansible, probes, metrics, logs
    celliary-cell/      the cell controller: placement, releases, repair, scaling, drills, alerts
    celliary-duty/      the duty interface every block runs inside the agent
    celliary-net/       Envoy routes, nftables, OpenZiti, faces, fast tunnels, the node API over OpenZiti
    celliary-secrets/   OpenBao, the secret store, certificates, DNS, the edge
    celliary-services/  etcd, PostgreSQL with Patroni, SeaweedFS, Iggy, RIVET, GreptimeDB, backups, guardians
    celliary-ops/       alert delivery, upgrades in waves, the Ansible base system
    celliary-trust/     keys, key files, passwords, one-time codes, sessions, root of trust
    celliary-obs/       GreptimeDB schema, writes and queries; Grafana dashboards
    celliary-panel/     the panel's server side and API
    celliary-ui/        the panel's browser side (Leptos)
    celliary-harness/   a simulated comb in one process
    celliary-sdk/       level 2: units, epochs, relocation, handoff, names
  deploy/dev/           GreptimeDB and Grafana for development
  deploy/harness/       a comb of real agents in Podman containers
  deploy/images/        the PostgreSQL image recipe
  ansible/              roles run by the agent with a local connection
  docs/
```

## 18. Testing

- **Unit and property tests** for every crate. The journal merge is tested by replaying random splits and checking that every cell ends in the same state.
- **Simulation.** `celliary-harness` runs a whole comb in one process: real agents and journals, simulated network latency, cuts and clocks, containers in memory. Scenarios run in paused time, in seconds: bootstrap, placement, releases and rollback, dead servers, site loss, split and merge, clock drift of a server and of a cell, a silent cell and its takeover.
- **Real tools.** Ignored tests write the generated configuration and run it through GreptimeDB, Envoy, Quadlet and nft ([operations.md](operations.md#checks-against-real-tools)).
- **Harness.** Privileged systemd containers in the Podman machine. It builds a comb of several cells with real OpenZiti, PostgreSQL, Iggy and SeaweedFS, and simulated latency between cells. Scenarios:
  - join from a password;
  - seamless release under load;
  - server death and replacement;
  - site loss;
  - cell failover to a hot and a cold guardian;
  - network split with conflicting actions on both sides, then the merge;
  - fast tunnels against OpenZiti;
  - Iggy with killed replicas;
  - clock drift: self-repair, then quarantine and return of a server and of a cell;
  - a comb with no PostgreSQL, and a comb with external S3 instead of SeaweedFS.
- **A real application.** A level 2 application, such as a messenger, passes its own end-to-end tests on Celliary.
- **Real servers.** The same scenarios on rented servers at two providers, on Debian 13 and Ubuntu 24.04.

## 19. What the final tests need

- Servers at real providers for the final tests.
- Accounts and keys:
  - a DNS provider's API (Cloudflare);
  - a chat for the alert bot;
  - an external channel (Telegram bot or e-mail);
  - an SMS or call provider;
  - an external S3, if one is wanted.
- A hardware key for the root of trust, or the choice of another adapter (section 10).
