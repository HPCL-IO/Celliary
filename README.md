<p align="center">
  <img src="crates/celliary-ui/static/favicon.svg" width="88" height="88" alt="Celliary logo">
</p>

<h1 align="center">Celliary</h1>

<p align="center">
  <strong>Applications on plain servers, in cells across the planet.</strong><br>
  No centre and no Kubernetes: one Rust binary that keeps working on both sides of a network split.
</p>

<p align="center">
  <a href="https://github.com/HPCL-IO/Celliary/actions/workflows/ci.yml"><img src="https://github.com/HPCL-IO/Celliary/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-blue" alt="License: Apache-2.0"></a>
  <a href="https://crates.io/crates/celliary"><img src="https://img.shields.io/crates/v/celliary?label=version&color=2f57e0" alt="Version on crates.io"></a>
  <a href="https://www.rust-lang.org"><img src="https://img.shields.io/badge/rust-1.96%2B-dea584?logo=rust&logoColor=white" alt="Rust 1.96 or later"></a>
  <a href="docs/pilot.md"><img src="https://img.shields.io/badge/servers-Debian%2013%20%7C%20Ubuntu%2024.04-1f8fa6" alt="Servers: Debian 13 or Ubuntu 24.04"></a>
  <a href="CONTRIBUTING.md"><img src="https://img.shields.io/badge/PRs-welcome-brightgreen" alt="Pull requests welcome"></a>
</p>

<p align="center">
  <a href="#quick-start">Quick start</a> ·
  <a href="docs/whitepaper.md">White paper</a> ·
  <a href="docs/specification.md">Specification</a> ·
  <a href="docs/operations.md">Operations</a> ·
  <a href="docs/pilot.md">Pilot runbook</a> ·
  <a href="docs/operations.md#roadmap">Roadmap</a>
</p>

<p align="center">
  <img src="docs/images/panel-map.png" alt="The Celliary panel: six cells on a world map with the latency between them, during a network split" width="100%">
  <br>
  <sub>The panel's offline demo during a network split: the reachable cells keep full rights, and their changes merge when Singapore reconnects.</sub>
</p>

## What it does

An operator gives Celliary servers by address and password. Celliary does the rest.

- **No centre.** Every change is a signed entry in a journal that every server keeps. During a network split both sides keep full rights, and their changes merge when they meet again.
- **Data has a home.** Each piece of data lives in one home cell near its users. A guardian cell holds the cell's backups, takes it over when the cell is lost, and hands the data back when it returns.
- **Servers by address and password.** Celliary joins a server over SSH, closes password login and places the services on it.
- **Releases without interruption.** New versions of an application roll out without downtime and roll back the same way; Celliary upgrades itself in waves.
- **Services included.** PostgreSQL with Patroni, S3, queues and caches turn on with a couple of lines in an application's manifest. Secrets, certificates, DNS, alerts with on-duty shifts, metrics, logs and traces are part of Celliary.
- **One map for the fleet.** The panel shows every cell on a world map with its health, latency, releases, costs and traces.

## How it works

A **comb** is one Celliary installation. It is made of **cells**: three sites with a configurable round-trip limit (5 ms by default), which run the stateful services for what the cell hosts. Cells reach each other over OpenZiti, and traffic between them follows measured latency. Every server keeps a copy of the signed **action journal**, and the state of the comb is the replay of that journal, so any voter serves the panel. A **guardian** cell holds the backups of another cell and can take it over.

```mermaid
flowchart LR
    subgraph madrid["Cell Madrid"]
        direction TB
        ma["Site A"] ~~~ mb["Site B"] ~~~ mc["Site C"]
    end
    subgraph frankfurt["Cell Frankfurt"]
        direction TB
        fa["Site A"] ~~~ fb["Site B"] ~~~ fc["Site C"]
    end
    subgraph virginia["Cell Virginia"]
        direction TB
        va["Site A"] ~~~ vb["Site B"] ~~~ vc["Site C"]
    end
    madrid <-->|signed journal| frankfurt
    frankfurt <-->|signed journal| virginia
    madrid -.->|backups to its guardian| frankfurt
```

The [specification](docs/specification.md) defines every term, and the [white paper](docs/whitepaper.md) explains why Celliary is built this way rather than on Kubernetes.

## Built on proven tools

Celliary is the layer that ties these tools together. It runs them as they are released.

| Area | Tools |
|---|---|
| Network | OpenZiti, WireGuard, Envoy, nftables |
| Containers | Podman with Quadlet |
| Data | PostgreSQL with Patroni and pgBackRest, etcd, SeaweedFS (S3), Apache Iggy, RIVET |
| Secrets and edge | OpenBao, ACME certificates, Hickory DNS |
| Observability | GreptimeDB, OpenTelemetry, Grafana |
| Base system | Ansible, chrony, systemd |

## Quick start

You need Rust 1.96 or later. The panel build also uses npm and curl.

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

For real servers, download the archive for your system from the [latest release](https://github.com/HPCL-IO/Celliary/releases/latest) or run `cargo install celliary --locked`. Start the [graphical setup wizard](docs/setup.md) with `celliary setup` or double-click `celliary.exe` on Windows. See [automated installation](docs/bootstrap.md) for the command-line workflow. The [pilot runbook](docs/pilot.md) covers manual deployment and OpenZiti.

For an existing cell, use [Celliary Connect](docs/connect.md) from the same release. Move `celliary-connect.exe` on Windows or `celliary-connect` on Linux to any folder. Launch it to open the panel through a private SSH tunnel. Run it again to reopen the same connection. The tray menu lets you switch profiles or disconnect. Linux also supports desktops without a tray.

## Documentation

| Document | What it covers |
|---|---|
| [White paper](docs/whitepaper.md) | Why Celliary exists, and why it is not built on Kubernetes. |
| [Specification](docs/specification.md) | What version 1 is: the rules of the design. |
| [Operations](docs/operations.md) | Creating a comb, adding servers, deploying applications and watching them; the roadmap. |
| [Graphical setup](docs/setup.md) | The local wizard: host preparation, the first cell, adding servers, opening the panel. |
| [Automated installation](docs/bootstrap.md) | The same installation from the command line with `celliary bootstrap`. |
| [Celliary Connect](docs/connect.md) | The desktop client for Windows and Linux that opens a private panel. |
| [Pilot runbook](docs/pilot.md) | A first comb on three plain servers and a build server. |
| [Concept](docs/concept.md) | The first write-up of the idea and its vocabulary. |
| Blocks | [Network](docs/net.md) · [Secrets](docs/secrets.md) · [Services](docs/services.md) · [SDK](docs/sdk.md) · [Access](docs/access.md) · [Operations duties](docs/ops.md) |

## Commands

| Command | Does |
|---|---|
| `celliary init` | Creates a comb from a plan: cells, sites, the first servers, the owner. Signs the first journal entries with the root key. |
| `celliary agent` | Runs on every server: journal, gossip, cell controller, containers, Envoy, firewall, clock repair, telemetry. On voters it also serves the panel. |
| `celliary-connect` | Opens an existing voter panel over SSH and keeps the connection available. |
| `celliary setup` | Opens the local wizard for host preparation, the first cell, server admission and private panel access. |
| `celliary bootstrap` | Provisions the first cell from an SSH inventory and verifies agent health. |
| `celliary join` | Adds a server to an existing cell over SSH with key or password authentication. |
| `celliary login`, `logout`, `password` | Signs in to a panel API with a key file, or with a password and a one-time code. |
| `celliary status`, `network`, `journal` | Cell health, [network status](docs/net.md), alerts and the audit log. |
| `celliary deploy`, `act`, `failover`, `root-sign` | Changes the comb. Every change shows its consequences first. |
| `celliary grafana` | Writes Grafana provisioning for the GreptimeDB store. |
| `celliary demo` | A local comb for trying Celliary. |

## Repository

<details>
<summary>Seventeen crates in one Cargo workspace</summary>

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
| `celliary` | The `celliary` command, the setup wizard and Celliary Connect. |

</details>

```sh
cargo test --workspace --no-fail-fast
```

Tests that need GreptimeDB, Envoy, Podman or another real tool are marked `ignore`. [docs/operations.md](docs/operations.md#checks-against-real-tools) says how to run them, and [deploy/harness](deploy/harness/README.md) runs a whole comb of real agents in containers. [CONTRIBUTING.md](CONTRIBUTING.md) lists every check a change must pass.

## Status

Version 1 is complete and is tested as a whole comb of real agents in containers, with the firewall, OpenZiti, WireGuard, OpenBao, etcd, PostgreSQL and GreptimeDB. The [roadmap](docs/operations.md#roadmap) lists what comes next.

## Contributing and security

Issues and pull requests are welcome; start with [CONTRIBUTING.md](CONTRIBUTING.md). Report vulnerabilities privately, as [SECURITY.md](SECURITY.md) describes, not in public issues.

## License

Celliary is licensed under the [Apache License, Version 2.0](LICENSE). Unless you state otherwise, any contribution you submit for inclusion in Celliary is licensed the same way, without additional terms or conditions.
