# Harness: a comb of real agents in containers

Each server is a privileged Podman container with systemd and its own Podman inside, so the agent runs its duties and applications for real: Quadlet units, Envoy, nftables, OpenZiti, OpenBao, etcd, SeaweedFS, GreptimeDB, Ansible. Cells get latency between them with `tc netem` (about 16 ms round trip between Madrid and Frankfurt).

```sh
bash deploy/harness/harness.sh image        # the server image (Debian 13 with systemd and Podman)
bash deploy/harness/harness.sh build        # the Linux binary, built in a rust container
bash deploy/harness/harness.sh up           # six servers in two cells, with latency
bash deploy/harness/scenario.sh bootstrap   # init the comb, install and start the agents, sign in
```

- `HARNESS_CELLS="madrid frankfurt helsinki"` picks the cells (three sites each).
- `HARNESS_FIREWALL=true` lets the agents apply nftables. The panel's port is then closed to everything but the server itself, so the command line runs on `madrid-a-1` against `127.0.0.1:7400`, like an admin over an SSH tunnel.
- `HARNESS_GREPTIME=http://…` points the agents at a GreptimeDB.
- `state/agent-extra.toml` is appended to every agent's configuration.
- `state/` holds the run's generated keys, passwords and the built binary. It is not committed; delete it to start from nothing.
- `harness.sh cut A B` cuts cell A from cell B, `heal` undoes it, `ps` lists the servers, `down` removes them.
- `scenario.sh cli ARGS…` runs the command line as the signed-in owner; `scenario.sh logs SERVER` shows the agent's log.

The servers set `no_resource_limits = true`, because nested containers cannot set cgroup limits, and `repair_clock = false`, because the clock belongs to the host. The agent runs with `BUILDAH_ISOLATION=chroot`, because `RUN` steps of an image build cannot start a nested OCI runtime; the PostgreSQL image is built that way on the first server that needs it.

Rootless Podman allows 200 kernel keys per user. Every container takes one unless its Podman is told otherwise, so `containers.conf` turns keyrings off for the nested Podman. systemd inside a server would also give every service its own session keyring and an `invocation_id` key, about two keys per running service; the image sets `KeyringMode=inherit` for all services, so they take none. With that, a run of six servers and the console took eight keys on 2026-12-11. Check with `podman machine ssh cat /proc/key-users` (the line of uid 1000: used/200). If starting a container fails with `join keyctl … Disk quota exceeded`, stop containers you do not need; do not raise `kernel.keys.maxkeys` on a shared machine. A stopped container's key is freed only after `kernel.keys.gc_delay` (five minutes).
