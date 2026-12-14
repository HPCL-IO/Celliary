# Operating Celliary

How to create a comb, add servers, deploy applications and watch them. [specification.md](specification.md) explains why things work this way. The [roadmap](#roadmap) lists what comes next.

## Servers

| | Needed |
|---|---|
| Operating system | Debian 13 or Ubuntu 24.04, with Podman 5 and systemd |
| Size | 2 CPU, 2 GB memory and 20 GB disk at least |
| Cell | Three sites, each a separate data centre or at least a separate physical host |
| Round trip | 5 ms by default, adjustable with `--max-rtt-ms` |
| Voters | One voter on each site of a cell |

## Create a comb

1. Write the plan: the comb, its cells and sites, and its first servers, at least one voter per site.

   ```toml
   comb = "acme"
   name = "Acme"

   [[cell]]
   id = "madrid"
   name = "Madrid"
   zone = "eu"
   city = "Madrid"
   lat = 40.42
   lon = -3.70
   guardians = ["frankfurt"]

   [[cell.site]]
   id = "madrid-a"
   city = "Madrid"
   lat = 40.42
   lon = -3.70

   # two more [[cell.site]] blocks: madrid-b, madrid-c

   [[server]]
   id = "madrid-a-1"
   cell = "madrid"
   site = "madrid-a"
   address = "10.0.1.11"
   roles = ["voter", "worker", "entry"]
   cpu = 8
   memory_mb = 16384
   disk_gb = 200

   # one voter on madrid-b and one on madrid-c
   ```

2. Run `init` on your own machine, not on a server:

   ```sh
   celliary init --plan comb.toml --root-key root.key --owner-key owner.key --out genesis
   ```

   - **Root key.** `init` creates it, sealed with a password it asks for. Keep it offline: it signs the cell map and comb-wide grants, and nothing else needs it day to day.
   - **Owner key.** The key file of the first admin, `owner`. It is the way into the panel until you set a password.
   - **Genesis.** `genesis/genesis.json` holds the first journal entries, and `genesis/<server>.key` the keys of the servers listed in the plan.
   - **Anchor.** The root public key, which `init` prints. Every agent's config needs it.

3. On each server of the plan:
   - copy the binary to `/usr/local/bin/celliary`;
   - copy its key to `/var/lib/celliary/node.key`, mode 0600;
   - write `/etc/celliary/agent.toml` (next section);
   - install the unit `/etc/systemd/system/celliary-agent.service`:

   ```ini
   [Unit]
   Description=Celliary agent
   After=network-online.target
   Wants=network-online.target

   [Service]
   ExecStart=/usr/local/bin/celliary agent --config /etc/celliary/agent.toml
   Restart=always
   RestartSec=3
   LimitNOFILE=65536

   [Install]
   WantedBy=multi-user.target
   ```

4. Start the first voter once with the genesis entries, then start the others normally. They fetch the journal from the first one.

   ```sh
   celliary agent --config /etc/celliary/agent.toml --seed genesis.json
   systemctl enable --now celliary-agent
   ```

## Agent configuration

```toml
server = "madrid-a-1"
cell = "madrid"
anchor = "<root public key printed by init>"
key_file = "/var/lib/celliary/node.key"
data_dir = "/var/lib/celliary"
listen = "0.0.0.0:7401"                    # node API, signed requests only
panel_listen = "0.0.0.0:7400"              # voters only: the panel and its API
ui_dir = "/usr/local/share/celliary/ui"    # the built panel UI
bootstrap = ["10.0.1.11:7401"]             # agents to fetch the journal from
etcd = []                                  # optional: etcd endpoints for the controller lease
greptime = "http://10.0.1.11:4000"         # optional: metrics, logs and traces
runner = "podman"                          # or "memory" for tests
unit_dir = "/etc/containers/systemd"
apply_firewall = true
repair_clock = true
no_resource_limits = false                 # true only in test containers without cgroup limits

[timing]                                   # milliseconds; these are the defaults
gossip_ms = 2000
probe_ms = 10000
control_ms = 5000
apply_ms = 5000
request_timeout_ms = 5000

[passkeys]                                 # see access.md
[net]                                      # see net.md
[secrets]                                  # see secrets.md
[services]                                 # see services.md
[ops]                                      # see ops.md
[sdk]                                      # see sdk.md
```

Every section is optional and safe by default. A key the agent does not know is logged as a warning and ignored, so a configuration written for a newer version still starts an older one.

### What the agent does

- Keeps a copy of the journal in `data_dir/journal.redb` and exchanges entries with its peers.
- **Probes.** Probes the servers of its cell, and two of every other cell, for round trip and clock offset.
- **Controller.** On one voter per cell it acts as the cell controller, which places components, runs releases, declares dead servers, scales, quarantines bad clocks and raises alerts. The voter holds the lease in etcd if `etcd` is set; otherwise the controller is the live voter with the lowest id.
- **Containers.** Runs the components placed on its server as Quadlet units, blue-green per copy.
- **Envoy.** Runs Envoy as the unit `celliary-envoy`, on the host network, with listeners and clusters written to `data_dir/envoy`. Each TCP port of a component listens on its booked port (30000–39999, the same on every server of the comb; see [net.md](net.md)) and balances over the copies on this server.
- **Duties.** Runs the work of the blocks below on every server: OpenZiti and WireGuard, OpenBao and certificates, data services and backups, alerts and upgrades, the level 2 SDK.
- **Firewall.** With `apply_firewall`, applies nftables rules with a default of drop. These ports stay open:
  - the node API (7401): once the server talks to its peers over OpenZiti, only to servers that are not on OpenZiti yet (new servers, and peers in fallback); before that, to every server of the comb ([net.md](net.md), "The node API and SSH over OpenZiti");
  - booked application ports, to the servers of the cell;
  - etcd and OpenZiti, to the servers of the cell;
  - WireGuard tunnel ports, to the other end of each tunnel;
  - the web and public ports, on entry servers;
  - SSH, until the server talks over OpenZiti; then admins reach it as `ssh.<server>.celliary` through an enrolled admin device;
  - ports that duties declare: OpenBao to the voters of the cell; DNS (53) on entry servers when the comb runs its own DNS; PostgreSQL, Patroni, Iggy, RIVET, SeaweedFS and GreptimeDB to the cell, and the ports that standbys and backups need to the comb (see [services.md](services.md)); the agent's port 7401 to the server's own containers;
  - ports that admins open with `port_open` actions.
- **Clock.** With `repair_clock`, repairs the clock in five fixed steps when it drifts, then reports to the controller.

## Sign in

```sh
celliary login --api 10.0.1.11:7400 --admin owner --key-file owner.key
celliary password --totp      # set a password and a one-time code app
celliary login --api 10.0.1.11:7400 --admin owner
```

The session is kept in `~/.config/celliary/session.json`; `CELLIARY_HOME` moves it. The panel is the same address in a browser.

With the firewall on, the panel port is closed until you open it. Reach it through an SSH tunnel, or open it to your address for a while with a port rule:

```json
{ "type": "port_open", "rule": { "id": "panel-office", "target": { "kind": "role", "cell": "madrid", "role": "voter" },
  "port": 7400, "proto": "tcp", "until_ms": 1797000000000, "note": "panel from the office" } }
```

## Add a server

```sh
celliary join --address 203.0.113.7 --server madrid-b-2 --cell madrid --site madrid-b \
  --roles worker --host-key "$HOST_KEY" --admin-identity ~/.ssh/id_ed25519 --binary target/x86_64-unknown-linux-gnu/release/celliary
```

`join` asks for the provider's root password and uses it once. It then:

1. Checks the system, the size and the round trip to the cell.
2. Sets up and verifies `celliary-admin`, applies the SSH policy, installs the binary and creates the node key.
3. Installs `ansible-core` from the distribution's mirror if it is missing, so the base playbook can run on the agent's first start.
4. Writes the agent config and unit, records the server in the journal and starts the agent.

Until the new server is on OpenZiti, the others keep the node API open to its address, so it can fetch the journal and enrol.

Set `HOST_KEY` to the verified SHA256 fingerprint. Supply `--password-file` to read the initial password from a file, or `--identity` for key authentication. The installer verifies a fresh login with sudo as `celliary-admin` before disabling root and password login. Use `--ssh-policy preserve` to leave the SSH daemon and firewall alone. See [automated installation](bootstrap.md) for policy details.

## Deploy an application

A manifest in TOML:

```toml
[app]
name = "shop"
cells = ["madrid"]

[component.web]
image = "registry.example/shop-web@sha256:4be1c0de"
ports = { http = 8080 }
health = { http = "/ready" }
resources = { cpu = 1.0, memory = "1GiB" }
public = { domain = "shop.example.org", port = "http" }
drain = "10s"

[component.web.scale]
min = 2
max = 6
cpu_above = 0.75
```

```sh
celliary act level.json        # once: create the level
celliary deploy --level prod --file shop.toml --version 1.4.2
celliary deploy --level prod --file shop.toml --version 1.4.3 --release
```

`level.json`:

```json
{ "type": "level_create", "level": "prod", "name": "Production", "kind": { "kind": "production" },
  "priority": 10, "servers": null, "domain_prefix": null, "resource_share": 100 }
```

- **Other formats.** `--format compose` reads a docker-compose file; `--format quadlet` reads Quadlet units separated by `---`.
- **Releases.** `--release` rolls out with a canary, then the canary's cell, then the other cells in waves. A version whose copies fail rolls back by itself. The release is written before the new version, so no server switches before the canary; the panel's deploy form does the same when "Roll out with a canary release" is ticked. Without a release every server switches at once.
- **Consequences first.** Every command that changes the comb shows its consequences and asks before writing. `--yes` skips the question.

## Other actions

- **`act FILE`.** Performs any journal action written as JSON. Use `-` to read standard input.
- **Splits.** An action that needs confirmation during a split asks for `--split-confirmed`.
- **Root actions.** An action that needs the root key asks for `--root-key root.key`. Another admin can sign it on their machine with `celliary root-sign`.
- **Failover.** `celliary failover --cell madrid --guardian frankfurt` lets a guardian serve a cell in outage.
- **Status and audit.** `celliary status` shows cells, alerts and the split banner; `celliary journal` shows the audit log.
- **Keys of outside S3.** `celliary s3-keys offsite --access-key <id>` stores the keys of an off-site backup bucket or a cell's external S3 in every cell, at `shared/s3/offsite` ([services.md](services.md#backups)).
- **Escrow.** `celliary escrow-open celliary-escrow/<cell>.json --root-key root.key` opens a cell's sealed service secrets from an off-site repository, after the cell is lost.

The panel's API is described in OpenAPI at `/api/v1/openapi.json`, and the node API at `/agent/v1/openapi.json`.

## Blocks

| Block | What it does | Document |
|---|---|---|
| net | OpenZiti controllers, routers, identities and services; WireGuard fast tunnels; the port book | [net.md](net.md) |
| secrets | OpenBao in every cell, application secrets, rotation, ACME and uploaded certificates, the edge, DNS | [secrets.md](secrets.md) |
| services | etcd, PostgreSQL with Patroni and pgBackRest, SeaweedFS S3, Iggy, RIVET, GreptimeDB; backups, restore checks, guardians | [services.md](services.md) |
| ops | alert channels, on-duty shifts, acknowledgement and escalation; Celliary upgrades in waves; the base system with Ansible | [ops.md](ops.md) |
| sdk | level 2: units, home cells, epochs, relocation, failover, names, queues, the cell map | [sdk.md](sdk.md) |
| access | sign-in with passkeys, hardware keys and key files; scoped admins | [access.md](access.md) |

Each block is a set of duties inside the agent, a section of `agent.toml`, panel endpoints under `/api/v1/<block>` and journal actions. [deploy/harness](../deploy/harness) runs a whole comb of agents in Podman containers with systemd, nested Podman and network latency between cells.

## Observability

Celliary keeps metrics, logs and traces in GreptimeDB.

- **What the agents write.** Every agent writes node, container and probe metrics and its own errors to the database `celliary`.
- **Applications.** Applications send OpenTelemetry traces and logs to GreptimeDB's OTLP endpoint, `/v1/otlp`, with the header `x-greptime-pipeline-name: greptime_trace_v1` for traces.
- **Schema.** The schema is created by the agents. GreptimeDB flows keep five-minute rollups for a year and a masked copy of the logs. A flow also keeps per-service request, error and latency figures once traces arrive.
- **Where to look.** The panel's service, map, trace, slow-request, error, log and server views read GreptimeDB directly.

Grafana is the interim second view:

```sh
celliary grafana --greptime http://greptimedb:4000 --out /etc/grafana/provisioning
```

This writes the data sources and two dashboards, cells and services. The GreptimeDB plugin is not in Grafana's catalog. Install it from its release:

```
GF_PLUGINS_PREINSTALL_SYNC=info8fcc-greptimedb-datasource@3.1.0@https://github.com/GreptimeTeam/greptimedb-grafana-datasource/releases/download/v3.1.0/info8fcc-greptimedb-datasource.zip
```

[deploy/dev/compose.yaml](../deploy/dev/compose.yaml) runs GreptimeDB 1.3.2 and Grafana on `127.0.0.1:14000` and `127.0.0.1:13300` for development.

## Checks against real tools

The normal test suite needs nothing installed. These checks run the generated configuration through the real tools:

| Check | How |
|---|---|
| GreptimeDB schema, writes, queries, flows, masking | `CELLIARY_GREPTIME_URL=http://127.0.0.1:14000 cargo test -p celliary-obs --test greptime -- --ignored` |
| Envoy accepts the bootstrap, listeners and clusters | `CELLIARY_ENVOY_SAMPLE_DIR=/tmp/envoy cargo test -p celliary-net --test envoy_sample -- --ignored`, then run `envoyproxy/envoy:distroless-v1.39.6 -c /etc/celliary-envoy/envoy.json` with that folder mounted there. Its log should show the clusters and listeners added. |
| Quadlet accepts the units | `CELLIARY_QUADLET_SAMPLE_DIR=/tmp/units cargo test -p celliary-harness --test scenarios write_sample_quadlet_units -- --ignored`, then `QUADLET_UNIT_DIRS=/tmp/units /usr/libexec/podman/quadlet -dryrun` |
| A whole comb of real agents | [deploy/harness](../deploy/harness/README.md): servers in Podman containers with systemd and nested Podman, latency between cells, every duty running for real |
| OpenZiti, WireGuard tunnels and class routes | `cargo test -p celliary-net --test real -- --ignored --test-threads=1` |
| OpenBao (join, rekey, Raft pruning, unsealing, audit), ACME against Pebble, the Envoy edge, the DNS zone | `cargo test -p celliary-secrets --test real -- --ignored --test-threads=1` |
| etcd, Iggy cluster, SeaweedFS, guardian hand-back and escrow, Patroni with pgBackRest | `cargo test -p celliary-services --test real_tools -- --ignored --test-threads=1` |
| E-mail delivery, the base system with Ansible, rollback of a failed upgrade | `cargo test -p celliary-ops --test real_tools -- --ignored --test-threads=1` |

They start containers with rootless Podman; on a machine where other containers use most of the 200 kernel keys, run one file at a time.

## Caches and DNS providers

- **Caches** run RIVET, a separate project. Its release ships an OCI archive: load it on the voters with `podman load -i rivet-0.2.0-linux-amd64.oci.tar` and set `services.images.rivet = "localhost/rivet:0.2.0"`. Until the setting is made, caches are reported as not available.
- **DNS.** Celliary manages records through the Cloudflare API. With another provider, use `manual` or `own` DNS.

[pilot.md](pilot.md) is the runbook for a first comb on plain servers.

## Roadmap

Version 1 builds every block of the specification. Next:

- **Images and DNS.** The RIVET image handed from server to server and published to a registry; API clients for more DNS providers, as combs name the providers they use.
- **SDK.** Partner replication of bundles to hot guardians; links; access tokens with per-cell spent sets ([specification.md](specification.md), section 12).
- **Access.** Attestation narrowed to models (AAGUIDs) and checked against the FIDO Metadata Service; a grant's adapters changed in place.
- **Network.** A harness scenario with OpenZiti controller seats moving between servers; a setting for the cell controller's advice rules; removal of a single admin device.
