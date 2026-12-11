# Celliary: why we did not build on Kubernetes

White paper, version 1, 2026-12-11.

**In short.** Celliary runs applications across the planet on plain servers from any provider. It has no centre, it keeps working on both sides of a network split, and every piece of data has one home cell near its users. Kubernetes is built around the opposite: one cluster in one region, ruled by one quorum. To make it do our job we would need about twenty add-on projects, plus a layer of our own to tie them together, and that layer is the hard part. So we wrote that layer as the whole product. Underneath it we kept the proven tools. Where Kubernetes would sit, there is one Rust binary that we can test as a whole.

## 1. The job

Celliary exists to run one kind of system well: a service whose users are spread over many countries. A messenger, a lending platform or a company's internal tools can all be such a service. It must:

- run on rented servers from any provider, not on one cloud;
- keep each user's data in one home cell near that user, and move it when the user moves;
- survive the loss of a server, a site or a whole cell, with backups kept in neighbouring cells that can take over;
- keep working during a network split: an admin on either side keeps full rights, and the two sides merge afterwards;
- have no centre: an admin who reaches any cell gets the same panel and can do everything;
- expose no ports on servers, except on the servers that face the internet;
- release new versions without interrupting anyone.

## 2. What Kubernetes is good at

Inside one cluster in one region, Kubernetes is excellent. It schedules containers, restarts them, rolls out new versions and has the largest ecosystem in the industry. If your job fits in one region on a managed cloud, use it. Our objection is not to its quality. Its model is a different one from ours.

## 3. Where the job and Kubernetes part ways

**A cluster stops at a region.** Kubernetes documents one cluster across the failure zones of one region, and AWS advises against stretching a cluster across regions. Its store, etcd, explains why. The election timeout must be at least ten times the round trip between members. That round trip is about 130 ms across the United States and 350–400 ms between the US and Japan. Detecting a failure would then take seconds, and every write would wait for an ocean. So a planet means many clusters. Kubernetes itself does not run many clusters as one: its federation project, KubeFed, was archived in 2023. The successors, Karmada and Open Cluster Management, run a control plane of their own above the clusters, and that control plane is a new centre.

**It has a centre by design.** In a cluster, the API server and the majority of etcd decide everything. During a split, the minority side cannot change anything. We decided the opposite: both sides keep full rights, and their changes merge when the network heals. A store built on a quorum cannot do that. It needs a different data model, a signed journal that every server replicates and merges.

**It does not know that data has a home.** Kubernetes places pods. It has no notion that one group of accounts belongs to Madrid and must move to Warsaw with the old owner fenced off. Nor does it know that a lost cell should be taken over by its nearest healthy neighbour. Velero can restore objects into another cluster, but nothing decides when to do it or stops the old owner from coming back.

**Its network is flat and open.** Within a cluster every pod can reach every other pod, and the API server and every kubelet listen on the network. Joining clusters takes another project, such as Submariner, Cilium ClusterMesh or Istio multi-cluster. We want servers with no open ports, and routes between cells that follow measured latency.

## 4. What "Kubernetes plus plugins" would take

| What we need | What we would add to Kubernetes |
|---|---|
| Many regions as one system | Karmada or Open Cluster Management, with its own host cluster |
| Network between clusters | Submariner, Cilium ClusterMesh or Istio multi-cluster |
| Load balancing on plain servers | MetalLB |
| Entry, certificates, DNS | An ingress controller, cert-manager, external-dns |
| PostgreSQL with failover | CloudNativePG or the Zalando operator |
| Object storage | Rook with Ceph, or SeaweedFS with its CSI driver |
| Secrets | OpenBao and the External Secrets Operator |
| Backups to other regions | Velero |
| Releases to every cluster | Argo CD or Flux |
| Metrics, logs, traces | Prometheus operator, Thanos, Loki, Tempo, Grafana |
| Failure drills | Chaos Mesh or LitmusChaos |
| Cost per region | OpenCost |

That is about twenty projects on top of Kubernetes, and every cluster also runs its own control plane before it runs any of our work. Each project has its own controllers, custom resources, release cadence and compatibility matrix. Kubernetes itself ships three minor releases a year and patches each for about a year, so every upgrade is a matrix of versions to test.

The count is not the main problem. The seams are. Take a single event, "the Madrid cell is gone, its guardian in Paris takes over". It touches the multi-cluster manager, the backups, the database operator, DNS, the mesh and the release tool. None of them knows the others' model. The logic that ties them together is exactly what would make the system work, and we would still have to write it. It would then live in scripts and controllers spread across the seams of projects we do not control. Kubernetes plus plugins does not remove our work. It hides that work in places where it is hardest to test.

## 5. What we built instead

**One binary.** `celliary` is written in Rust. On every server it runs as the agent. On an admin's machine it is the command line. One agent per cell acts as the cell's controller, and the agents on voting servers also serve the panel.

**A journal, not a central store.** Every change to the comb is a signed entry in a journal. Every server keeps a copy and replicates it to the others. The state of the comb is the replay of the journal, so any server can serve the panel. After a split, merging is the union of entries, and when two entries touch the same thing the later one wins. Writes stop only when a server's clock cannot be trusted.

**Quorums stay small.** A cell is three sites no more than 5 ms apart. Everything that needs a majority, such as etcd or a PostgreSQL cluster with Patroni, lives inside one cell, where the latency allows it. Nothing that needs a majority spans the planet.

**A controller that is a function.** The cell controller is a pure function. It takes the journal state and the live reports and returns actions. Placement spreads copies over sites and uses rendezvous hashing, so losing a server moves only the copies that server ran. It also runs blue-green releases with a canary and rollback, replaces dead servers, scales, repairs clocks and quarantines servers whose clocks stay wrong, runs failure drills and raises alerts.

**Plain Linux underneath.** The agent applies the plan with tools every Linux admin knows: Podman with Quadlet units under systemd, Envoy for traffic, nftables for the firewall.

**Proven tools as parts, not as platforms.** We did not rewrite what already works. OpenZiti carries the network. etcd, PostgreSQL with Patroni, SeaweedFS or any S3 storage, OpenBao, GreptimeDB and Apache Iggy do what they do best. We call them as they are, and adapters make each of them replaceable. The only thing we wrote is what none of them has: the comb itself, meaning cells, homes, guardians, the journal and the controller.

**A whole planet in one test.** The controller is a pure function and the outside world sits behind interfaces. So a whole comb runs inside one process, with network splits, the loss of a site, clock drift and a takeover by a guardian, the same way every time. Version 1 has 498 automated tests, and a harness runs a whole comb of real agents in containers. With Kubernetes plus plugins, the same test would need a dozen real clusters and would still not repeat exactly.

## 6. Side by side

| | Kubernetes plus plugins | Celliary |
|---|---|---|
| Across the planet | Many clusters under a manager that is itself a centre | One comb of cells sized by latency, with no centre |
| During a split | The minority side cannot change anything | Both sides keep full rights, then merge |
| Data with a home | Not modelled | Cells, homes, guardians, takeover |
| Open ports | API server and kubelets listen, mesh optional | None, except on servers that face the internet |
| What to upgrade | Kubernetes and about twenty projects, per cluster | One binary and a set of pinned tools |
| Testing the whole system | Real clusters | One process, repeatable |

Kubernetes is the right answer to "run containers in a region". Celliary answers a different question: run a service across the planet with no centre, and keep every user's data at home.

## Sources

- Kubernetes, running in multiple zones: https://kubernetes.io/docs/setup/best-practices/multiple-zones/
- AWS, Amazon EKS clusters across zones: https://aws.amazon.com/blogs/containers/amazon-eks-cluster-multi-zone-auto-scaling-groups/
- etcd, tuning: https://etcd.io/docs/v3.6/tuning/
- SIG Multicluster, archiving KubeFed: https://multicluster.sigs.k8s.io/blog/2022/2022-11-16_archiving-kubefed-on-jan-3-2023/
- Kubernetes, release cycle and patch support: https://kubernetes.io/releases/
