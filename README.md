# Celliary

Celliary runs applications on plain servers grouped into cells across the planet. It has no centre and does not use Kubernetes. An operator gives it servers by address and password. Celliary then:

- joins them and places the services;
- releases new versions without interruption;
- keeps a signed journal of every change, which works on both sides of a network split;
- repairs what it can;
- shows the whole fleet on a world map.

**Status.** Version 1 is complete and is tested as a whole comb of real agents in containers, with the firewall, OpenZiti, WireGuard, OpenBao, etcd, PostgreSQL and GreptimeDB. The [roadmap](docs/operations.md#roadmap) lists what comes next.

Read more:

- [docs/specification.md](docs/specification.md): what version 1 is.
- [docs/operations.md](docs/operations.md): how to run it.
- [docs/pilot.md](docs/pilot.md): the runbook for a first comb on three plain servers and a build server.
- [docs/whitepaper.md](docs/whitepaper.md): why Celliary is not built on Kubernetes.
- [docs/concept.md](docs/concept.md): the first write-up of the idea and its vocabulary.

## Try it on one machine

```sh
cargo build --release
bash crates/celliary-ui/build.sh
./target/release/celliary demo --cells 3 --ui crates/celliary-ui/dist
```

`build.sh` compiles the panel to WebAssembly into `crates/celliary-ui/dist`. On its first run it adds the `wasm32-unknown-unknown` target, installs the matching `wasm-bindgen-cli`, and downloads MapLibre GL with npm and the Natural Earth map outlines with curl.

The demo starts a comb of three cells with six servers each, all on `127.0.0.1`, with containers simulated in memory. It prints a panel address per cell and a generated password for the `owner` admin. Every run starts a new comb, so `--data` must name an empty or new folder.

The panel also has an offline demo that needs no server: open `dist/index.html` through any static file server with `?demo=1`.

To see metrics, logs and traces as well, run GreptimeDB and Grafana from [deploy/dev](deploy/dev/compose.yaml):

```sh
cd deploy/dev
celliary grafana --greptime http://greptimedb:4000 --out grafana
podman compose up -d
celliary demo --cells 3 --greptime http://127.0.0.1:14000 --ui ../../crates/celliary-ui/dist
```

## Commands

| Command | Does |
|---|---|
| `celliary init` | Creates a comb from a plan: cells, sites, the first servers, the owner. Signs the first journal entries with the root key. |
| `celliary agent` | Runs on every server: journal, gossip, cell controller, containers, Envoy, firewall, clock repair, telemetry. On voters it also serves the panel. |
| `celliary join` | Joins a new server over SSH with the provider's password, once, then closes password login. |
| `celliary login`, `logout`, `password` | Signs in to a panel API with a key file, or with a password and a one-time code. |
| `celliary status`, `journal` | Cells, alerts, the split banner; the audit log. |
| `celliary deploy`, `act`, `failover`, `root-sign` | Changes the comb. Every change shows its consequences first. |
| `celliary grafana` | Writes Grafana provisioning for the GreptimeDB store. |
| `celliary demo` | A local comb for trying Celliary. |

## Repository

| Crate | Holds |
|---|---|
| `celliary-core` | Types, hybrid logical clock, actions, signed entries, the replayed state, health. |
| `celliary-journal` | Storage (redb) and replication of the journal. |
| `celliary-trust` | Keys, key files, passwords, one-time codes, sessions, root-of-trust adapters, threshold signatures. |
| `celliary-manifest` | Application manifests in TOML; import from docker-compose and Quadlet; Quadlet units. |
| `celliary-duty` | The interface every block plugs into: duties, firewall openings, the node handle. |
| `celliary-net` | Envoy routes, nftables rules, the port book, WireGuard tunnels, OpenZiti state and its duty, faces. |
| `celliary-secrets` | OpenBao, application secrets, certificates with ACME, the edge, DNS. |
| `celliary-services` | etcd, PostgreSQL with Patroni and pgBackRest, SeaweedFS, Iggy, RIVET, GreptimeDB; backups and guardians. |
| `celliary-ops` | Alert channels and on-duty shifts, upgrades in waves, the base system with Ansible. |
| `celliary-sdk` | Level 2: units, epochs, relocation, names, queues, the cell map. |
| `celliary-obs` | GreptimeDB schema, writes and queries; Grafana dashboards. |
| `celliary-cell` | The cell controller: placement, releases, dead servers, scaling, clocks, drills, alerts. |
| `celliary-agent` | The server agent and its signed node API. |
| `celliary-panel` | The panel's HTTP API, with its OpenAPI description. |
| `celliary-ui` | The panel in the browser (Leptos). |
| `celliary-harness` | A simulated comb in one process, for scenario tests; `deploy/harness` runs real agents in containers. |
| `celliary` | The binary. |

```sh
cargo test --workspace --no-fail-fast
```

Tests that need GreptimeDB, Envoy, Podman or another real tool are marked `ignore`. [docs/operations.md](docs/operations.md#checks-against-real-tools) says how to run them. [CONTRIBUTING.md](CONTRIBUTING.md) lists every check a change must pass.

## Contributing and security

Issues and pull requests are welcome; start with [CONTRIBUTING.md](CONTRIBUTING.md). Report vulnerabilities privately, as [SECURITY.md](SECURITY.md) describes, not in public issues.

## License

Celliary is licensed under the [Apache License, Version 2.0](LICENSE). Unless you state otherwise, any contribution you submit for inclusion in Celliary is licensed the same way, without additional terms or conditions.
