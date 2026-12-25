# Network: OpenZiti and WireGuard fast tunnels

How the `net` duty builds the OpenZiti network of a comb and the WireGuard fast tunnels inside cells. The rules are in [specification.md](specification.md), sections 3, 5 (join step 4), 7 and 11. The code is in `crates/celliary-net`; the panel API is in `crates/celliary-panel/src/api_net.rs`.

## Private networks during bootstrap

Setup starts agents with `net.enabled = false`. In this mode the Network page
and `celliary network` show observations for the connected cell. OpenZiti
enrolment and changes to managed tunnels are unavailable in this view.
The existing `GET /api/v1/net/status` response contains `private_network`.
The separate `/net/tunnels` collection remains the list of managed tunnels.

Each agent samples `wg-mesh` every ten seconds. It matches individual IPv4
and IPv6 host routes to server addresses. WireGuard keys stay on that server.
An active voter in the same cell can request the latest sample. A link is
healthy when both interfaces are up and both handshakes are at most three
minutes old. Missing, unreadable and expired reports appear separately.
The agent reads only the `allowed-ips`, `latest-handshakes` and `transfer`
views of `wg show`. The `dump` view contains the private key and is not used.
A voter waits up to two seconds for each server and three seconds for the
whole cell. A server that has not answered by then is shown as unknown.
Samples and latency observations expire after 45 seconds. Received and sent
bytes are cumulative peer counters and can reset when the interface restarts.

On a private LAN without `wg-mesh`, the panel uses recent round-trip
measurements from each server. It never changes routing or keys to test
connectivity. On an older agent without these reports the panel asks for
an agent update. Upgrade the agents and the web assets together.

## What it does

### Controllers

- A comb runs one OpenZiti controller cluster (Raft). It has 1 controller with one or two cells, 3 with three or four cells, and 5 with five or more.
- Each controller sits in a different cell, on a voter that is active or quarantined and has an IP address. Entry voters are preferred, because admin devices reach the controller's client API from the internet.
- **The rule** (`cluster::controller_seats`). Every cell gets the score SHA-256 of `celliary-ziti-controller`, the comb id and the cell id. The cells with the highest scores get the seats. Inside a cell, the voter with the highest score of comb, cell and server id gets the seat. This is rendezvous hashing: a new cell moves at most one seat, a cell that leaves moves at most one, and a dead controller moves inside its own cell. Every server computes the same seats from the journal.
- The first seat whose server is active is the **applier**. Only it applies services and policies and adds or removes cluster members.
- The Raft node of server `mad-a-1` is `ctrl-mad-a-1`. It advertises the server's IP address and port 1280.
- Unit `celliary-net-ziti-controller`, image `openziti/ziti-controller:2.0.9`, host network, data in `data_dir/net/ziti/controller`.

### Bootstrap and joining

- **Bootstrap.** The first seat bootstraps when no server in the journal is enrolled and every other seat answers that it has no controller. It generates the admin password, keeps it in the secret store at `net/ziti/admin` (key `password`), and hands it to the controller once through `data_dir/net/ziti/controller.env` (mode 0600). The file is emptied after the applier first signs in.
- **Joining.** Every other seat asks a seat that has a controller for the cluster's root CA and the admin password, with the duty call `net/ca`. Only seats may ask. The answer is sealed to a one-off X25519 key of the asking server (ChaCha20-Poly1305) and signed with the answering server's Ed25519 key. The joiner writes the CA to `controller/join` and starts with `ZITI_BOOTSTRAP_CLUSTER=false`; the applier then runs `ziti agent cluster add tls:<ip>:1280`.
- A server that loses its seat stops its controller and moves its data to `controller.retired-<time>`. The applier removes it from the cluster.
- The mode (bootstrap or join) is kept in `controller/celliary-mode`, so the unit does not change after a restart.

### Routers, identities and enrolment

- Every server runs a router (`celliary-net-ziti-router`) and a tunneler (`celliary-net-ziti-tunnel`, `ziti-edge-tunnel`). Edge listeners are on port 3022; entry servers open it to the internet, the others to their cell.
- **Enrolment.** A server without identity files calls the applier's `net/enrol`. The applier makes sure `router.<server>` and `server.<server>` exist (it re-enrols them if they do), and returns both one-time tokens, sealed and signed as above. The server writes its router configuration, enrols the router and the identity with the `ziti` command from the router image, deletes the tokens and writes `ziti_enrolled` with the identity name. Files stay in `data_dir/net/ziti/router` and `data_dir/net/ziti/tunnel`.
- **Admin devices.** A comb-wide admin creates a token for a device with `POST /api/v1/net/devices`. The identity is `admin.<admin>.<device>` with the admin's attributes. The token is returned once and is never written to the journal. A device follows its admin: its attributes change with the admin, and it is deleted when the admin is revoked. A device that is already enrolled cannot get a second token; use another device name.

### Services and policies

- Every minute the applier computes the desired state (`ziti::desired_state`) from the journal and the placement, refuses it if any policy would connect two levels (`check_level_isolation`), and applies the difference through the management API.
- Only entities tagged `celliary` are changed or deleted. An entity with a desired name that Celliary does not manage stops the apply with an error.
- Order: configs, services, identities, routers, service policies, router policies, service router policies; deletions in the reverse order. Role names are turned into ids (`@<id>`) and config type names into type ids.
- The panel is the service `celliary.panel` on port 7400, bound by voters and dialled by admins.
- **Application ports.** Every TCP port of every component gets one comb-wide port in 30000–39999, the **port book** (`book::port_book`: a stable hash of `level/app/component/port` with linear probing, over the current and previous manifests, so a port keeps its number across releases). The agent's Envoy listens on that port on every server that runs a copy and balances over the copies there. Each component port is one OpenZiti service, `<service>.<port>`, whose `host.v1` config points at `127.0.0.1:<booked port>`.

### The node API and SSH over OpenZiti

- **Node addresses.** Every server gets a fixed address in 100.96.0.0/16, hashed from the comb and server ids (`overlay::NodeBook`). When two servers hash to the same address, the one that joined later takes the next free one, so every server computes the same book from the journal and earlier servers keep theirs.
- **Services.** Each server hosts two services through its `server.<id>` identity:
  - `celliary.node.<id>`, intercepted at the server's node address on the agent port and hosted at `127.0.0.1:7401`;
  - `celliary.ssh.<id>`, intercepted as `ssh.<id>.<dns suffix>` on port 22 and hosted at `127.0.0.1:22`.
- **Who may dial.** Every server (`#server`) dials the node services. Only devices of comb-wide admins with the role `admin` carry the attribute `ssh` and dial the SSH services.
- **Proof.** Once its identity is enrolled, the agent calls its own node API through its node address. When the answer is a signed pong from itself, it writes `overlay_ready`. From then on, peers that are also ready are called at their node addresses, and the server's firewall closes the node API and SSH (next section).
- **Fallback.** A peer that does not answer over OpenZiti for 60 seconds is called at its plain address again, and the node API opens to that peer's address only. When the server's own check fails for 60 seconds, it calls every peer directly and opens the node API and SSH again, until the check passes.
- **Re-joining.** A server that joins again with a new key starts without `overlay_ready`; the flag stays only when the key is the same.
- **SSH for admins.** Enrol a device (`POST /api/v1/net/devices`), run `ziti-edge-tunnel` with it, and connect with `ssh celliary-admin@ssh.<server>.celliary`.

### Router links follow faces

- Each server keeps a `FaceTracker` fed with the cell round trips of its cell's reports, recomputed every minute. A closer cell replaces a face only when it is 20% closer for five minutes.
- The router dials the listeners of its own cell and of its faces (link groups `cell-<id>`); its listener is in the group of its own cell. The faces are reported as the service `ziti-faces`.
- Link port 10080 is open to every server of the comb, because faces are not symmetric: another cell may dial this one.

### WireGuard fast tunnels

- Each server keeps its WireGuard key in `data_dir/net/wg.key` (mode 0600) and writes `wg_key_set` with the public key.
- The cell controller measures every pair of voters in its cell: direct round trips from the reports, and OpenZiti link latencies from the applier (`net/links`) every 10 seconds. With 60 samples on both paths it asks `advice.rs` per class and writes `tunnel_set` as the controller.
- Classes: `etcd` always; `postgres_sync` when an app in the cell has a PostgreSQL database; `iggy` when it has a queue; `media` only by an admin. A tunnel with the class `pinned` is set by an admin and the controller leaves it alone. A tunnel with an end that was removed is deleted.
- Each end applies its side with `ip link add dev cwgN type wireguard`, `wg set cwgN listen-port … private-key data_dir/net/wg.key peer … endpoint … allowed-ips …/32 persistent-keepalive 25`, `ip address replace … peer …/32 dev cwgN` and `ip link set up dev cwgN`. It removes `cwg*` interfaces that are no longer wanted.
- Addresses come from 10.77.0.0/16 and ports from 51820–52843, both hashed per pair, so a tunnel keeps them when others come and go (unless two pairs collide).
- Each end reports the tunnel as the service `wg-<peer>` (kind `wireguard`), healthy when the last handshake is under 180 seconds old.
- **Services through the tunnel.** Services keep the servers' addresses; the routing table sends their ports into the tunnel. Each end adds a routing table per tunnel (77000 + slot) with a route to the peer through `cwgN`, with its own public address as the source, and rules at priority 7700 for TCP to the peer on the ports of the tunnel's classes, both as destination and as source port. It sets `rp_filter=2` on the interface. The ports per class come from the `[services.ports]` section: `etcd` the client and peer ports, `postgres_sync` the PostgreSQL and Patroni slots, `iggy` the TCP, HTTP and replication slots. When a class leaves the tunnel, its rules are removed and traffic goes back to the plain path. An admin can set the ranges in `[net.class_ports]`.

### Firewall

`FirewallInput::from_comb` now also opens:

- port 10080 to every server of the comb;
- port 1280 to every server of the comb on controller seats, and to the internet on entry seats;
- the UDP port and the interface of each tunnel to its peer only.

Once a server has written `overlay_ready` and its own check passes:

- the node API (7401) is open only to servers of the comb that are not on OpenZiti yet (new servers that join, and peers in fallback);
- SSH is closed; admins reach it through the `celliary.ssh.<id>` service.

Before that, and whenever its own check fails for 60 seconds, the node API is open to every server of the comb and SSH is open.

### Simulated mode

With the memory runner the duty writes `wg_key_set` with a key kept in memory and `ziti_enrolled` with the identity `server.<id>` as soon as the comb has a controller seat. It runs no tools and writes no files. `GET /api/v1/net/status` shows the desired services and routers with `simulated: true`. Device tokens are refused.

## Configuration

In the agent configuration, section `[net]`. Every field is optional.

```toml
[net]
enabled = true                 # false: no OpenZiti and no tunnels on this server
wireguard = true               # apply WireGuard tunnels
tunneler = "run"               # "run" (intercepts, needs NET_ADMIN) or "run-host" (hosts only)
trust_domain = "celliary-acme" # default: celliary-<comb id>
dns_suffix = "celliary"        # services resolve as <component>.<app>.<level>.celliary
panel_port = 7400
apply_every_ms = 60000

[net.ports]
controller = 1280
edge = 3022
link = 10080

[net.class_ports]              # optional: TCP ports each tunnel class carries
etcd = [{ low = 2379, high = 2380 }]   # default: taken from [services.ports]

[net.images]
controller = "docker.io/openziti/ziti-controller:2.0.9"
router = "docker.io/openziti/ziti-router:2.0.9"
tunnel = "docker.io/openziti/ziti-edge-tunnel:1.23.3"
```

The firewall uses the default ports; change them only together with the firewall.

## Panel API

| Method | Path | What |
|---|---|---|
| GET | `/api/v1/net/status` | Controllers, cluster members, routers, enrolled identities, services and the last apply with its errors, as the applier sees them. |
| GET | `/api/v1/net/tunnels` | Tunnels with their classes and the health each end reports. |
| PUT | `/api/v1/net/tunnels/{a}/{b}` | Set the classes of a tunnel: `{"classes": ["media", "pinned"]}`. No classes removes it. Needs the right to write `tunnel_set`. |
| POST | `/api/v1/net/devices` | `{"device": "laptop"}`. Comb-wide admins only. Returns `{identity, jwt}` once, with `Cache-Control: no-store`. |

## How to check

| What | How |
|---|---|
| Unit and property tests | `cargo test -p celliary-net` and `cargo test -p celliary-panel api_net` |
| Controller, routers, enrolment, policies, links against the official images | `cargo test -p celliary-net --test real openziti -- --ignored --test-threads=1` (Podman, uses port 18081 and containers named `celliary-net-real-*`, removed afterwards) |
| A second controller joins with the shared root CA | `cargo test -p celliary-net --test real a_second_controller -- --ignored` (Podman, containers `celliary-net-join-*`) |
| Quadlet accepts the units | `CELLIARY_NET_QUADLET_DIR=/tmp/units cargo test -p celliary-net --lib write_sample_units -- --ignored`, then `QUADLET_UNIT_DIRS=/tmp/units /usr/libexec/podman/quadlet -dryrun` |
| WireGuard commands between two containers | `cargo test -p celliary-net --test real wireguard -- --ignored --test-threads=1` (Podman with NET_ADMIN; installs `wireguard-tools` with apt inside throwaway containers) |
| On a server | `podman ps --filter label=celliary.system=net`, `podman exec celliary-net-ziti-controller ziti agent cluster list`, `wg show`, `GET /api/v1/net/status` |

The OpenZiti test starts a controller with the environment rendered by `controller_unit`, applies a comb with two levels through the management client, enrols two routers, three servers and an admin device, and checks that a production server reaches a production service while a development server and an admin device do not. It also checks that a second apply changes nothing, and reads the router link latencies and the cluster table. The WireGuard test runs the exact `ip` and `wg` commands of `up_commands` in two containers, pings across the tunnel, reads the handshake and removes the interface.

The duty's bootstrap and join flow for controller seats is tested with a fake runner, and a Podman test shows that a controller started with the rendered join environment joins the cluster after `ziti agent cluster add`.

## Notes

- The cell controller uses the default advice rules.
- An admin device keeps its identity until the admin is revoked.
