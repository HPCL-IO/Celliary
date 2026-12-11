# Celliary as a platform

Status: concept, 2026-12-10, revised 2026-12-11. The first write-up of the idea, a draft for discussion before version 1 was specified. [specification.md](specification.md) is the plan of record now; where the words differ, the specification wins (it keeps a journal of signed actions instead of a global directory, and calls the partner cell a guardian). Nothing here is a decision, except the rule below.

**Celliary does not use Kubernetes, now or later.** Kubernetes appears in this document only as a comparison.

## 1. The idea

Kubernetes decides where a container runs. Celliary decides where each user's data lives, where each request goes, when the data moves closer to its user, and where it comes back after a cell is lost.

The idea is a system that does this work by itself, for any application built on it, the way Kubernetes does it for containers. The operator describes the comb they want: cells of three sites each, spread over the world, with guardian cells for one another. Celliary builds it, routes requests to the right cell, moves data and recovers from failures, and asks a human only where a wrong automatic answer could lose data.

## 2. Without Kubernetes

Most of what Kubernetes does is placement: deciding which server runs which container. A cell barely has that problem, because placement inside a cell is close to a fixed rule:
- one server on each site runs the voters: etcd, the PostgreSQL members, a SeaweedFS master;
- the workers of the cell run the copies of the applications' stateless services.

The tools a cell can run on are plain and well known:
- Ansible brings a server to its description and exits.
- systemd with Podman Quadlet units keeps each container running on its own server.
- Patroni, through the cell's etcd, elects the PostgreSQL primary. etcd and the SeaweedFS masters keep their own quorums.
- Envoy on every server sends database connections to the primary and requests to live servers.

Each of these sees one server or one database. Nothing watches the whole cell or the whole comb all the time. Celliary adds that part itself, on plain servers, next to the tools above.

Kubernetes would not help between cells either. It works inside one cluster and does not know which data a container is responsible for. Multi-cluster tools such as Karmada and Open Cluster Management copy workloads to several clusters, but they do not give a piece of data one owner or move it between clusters.

Closest existing systems:

| System | What it shares with Celliary | What it lacks |
|---|---|---|
| Cloudflare Durable Objects | Each object lives in one place, and requests for it are routed there. | Runs only on Cloudflare's network. |
| Microsoft Orleans | The runtime places each virtual actor and routes calls to it. | Works within a cluster; no planet-wide placement, relocation or partner failover. |
| Vitess | Cells as failure domains, a global topology in etcd plus a local one per cell, and resharding that moves data. | A database layer for MySQL, not an application platform. |

None of them runs on the operator's own servers across continents with cells of three sites, relocation of single users and failover to a partner cell.

## 3. Vocabulary

Kubernetes made its words the industry's words: pod, node, deployment, service. Celliary has its own words for the shape of a deployment: comb, cell, site, edge, link, cell map, epoch, handoff, guardian cell, relocation. A platform needs a few more for what applications and operators work with.

| Term | Meaning |
|---|---|
| Unit | Anything with exactly one owning cell at a time: an account, a group, a ledger; later an attachment or a call room. |
| Kind | A type of unit that an application declares, with the handlers the platform calls for it. |
| Owner | The cell and epoch of a unit, as the platform records them. |
| Place | The answer to "where is this unit": here, fenced while it moves, in another cell, or unknown. |
| Bundle | All the state of one unit in one blob with a digest. Relocation and guardian replication carry bundles. |
| Spec | The desired state of the comb: cells, sites, servers, guardians, image digests and policies. |
| Controller | A loop that compares the comb with the spec and acts to close the difference. |
| Control | A cell-wide switch, halt or quarantine, that every server of the cell confirms. |
| Placement policy | Rules for choosing and changing a unit's home cell: jurisdiction, distance to its devices, cell capacity. |

## 4. The boundary between platform and application

| The platform does | The application provides |
|---|---|
| Keeps the owner and epoch of every unit and changes them with compare-and-swap. | Its kinds of units, and how to find the unit a request belongs to (for example, the account of a device). |
| Keeps global uniqueness indexes. | Which names must be unique across the comb. |
| Routes a request to the owner's cell, answers `moved` and `fenced`, and teaches edge caches the new owner. | Its own API and data model inside a cell. |
| Hands off opaque records between cells: durable, in order per pair of cells, exactly once per recipient and operation. | What a handed-off record means when it arrives. |
| Relocates a unit and replicates it to the guardian cell. | Export, import and digest of the bundle of one unit. |
| Fails a cell over to its guardian and fences the old owner with epochs. | Nothing beyond the bundle functions. |
| Halts or quarantines a cell, with confirmation from every server. | Nothing. |
| Signs the cell map, runs the links with mutual TLS, issues certificates. | Nothing. |
| Joins servers, rolls out images, reports status. | Its container images and health checks. |

What stays in the application: its protocols, its security model and its data inside a cell. A messenger, for example, keeps its end-to-end encryption, group keys and recovery to itself; Celliary only sees opaque bundles and records.

## 5. What plain tools lack

Plain tools can already run one cell: they keep containers and databases alive and route around failed servers. What they do not have, and what makes a platform:
- interfaces through which an application declares its kinds, bundles and handoff handlers;
- a declarative spec of the comb;
- a controller that runs all the time and acts on the spec;
- relocation of single units and failover of a whole cell to its guardian, with epochs that fence the old owner.

Without them, an operator runs every change by hand: joining servers, deploying, failing over, relocating.

## 6. What "does it by itself" means

The model is desired state and reconciliation. The operator changes the spec; a controller keeps comparing the comb with it and acts. The rule for what it may do alone: automate what has one safe answer and can be undone; leave to a human what could give a unit two owners or lose data.

| Event | With plain tools | With a controller |
|---|---|---|
| New image version | An operator pushes the image and redeploys. | The spec gets a new digest; the controller rolls it out one server at a time and stops at the first failed canary. |
| New server | An operator installs it and types the provider's password. | The same: the password stays with a human. After the checks pass, the controller adds the server where the spec places it. |
| Site lost inside a cell | Patroni promotes a standby; Envoy stops using the lost servers. | The same, and the controller reports what was lost and what is degraded. |
| Process or container failure | systemd restarts it; traffic goes around it. | The same, and the controller replaces a server that keeps failing if the spec has a spare. |
| Cell lost | An operator decides and runs failover. | The controller detects it, prepares failover to the guardian, checks the guardian's lag and asks the operator to confirm. |
| Users far from their home cell | An operator relocates them one by one. | The controller proposes relocations from the placement policy; later it performs them within a budget the operator sets. |
| Cell near its maximum size | Nobody notices in time. | The controller warns and proposes opening a new cell in the region. |

The controller is not on the path of traffic. If it stops, the comb keeps serving requests and only stops changing. It acts only through the same signed, authenticated operations an operator uses.

## 7. Steps

1. **Vocabulary and boundary.** This document. Done when the words in section 3 are agreed.
2. **Library.** The SDK: crates with interfaces for kinds, bundles and handoff handlers, depending on no application. Done when an application can declare its units without platform code knowing about it.
3. **Spec and controller.** A declarative spec of the comb and a controller that runs all the time. Start with rollouts and health, then server intake, capacity warnings and relocation proposals. Done when, in the test harness, changing an image digest in the spec rolls it out; killing a site is reported and recovers; killing a cell produces a failover proposal that a human confirms.
4. **Applications.** A first application with units (a messenger, for example), then applications with other kinds of units: files, call rooms, ledgers. Done when each has an owner per unit and comes back in the guardian cell after its cell is lost.

Steps 1 and 2 are cheap. Step 3 is the largest and is what "does it by itself" means. Step 4 tests whether the platform is really general: a platform tried on one application is shaped by that application.

## 8. Principles

- **Deployment first.** A first real deployment comes before new features.
- **General by proof.** The SDK's interfaces are checked against a second kind of application before they are called stable.
- **Failover with a human.** A whole cell moves to its guardian after a human confirms it.
- **Placement by rule.** Placement stays close to a fixed rule. Celliary does not grow into a general container scheduler.

## 9. Next

- **Placement policies.** A language that describes them: jurisdiction, distance, capacity, cost.
