# Pilot runbook: three servers and a build server

For a private first cell, [automated installation](bootstrap.md) handles the host setup, keys, journal and agents. The manual procedure below also covers the transition to OpenZiti.

How to bring up a first comb on plain rented servers: one cell of three servers on three sites, a build server next to it, and off-site backup storage at another provider. The sizes are an estimate for a few hundred users of one application; they have not been load tested. [operations.md](operations.md) is the general guide; this page is the order of work for the pilot.

## 1. What to order

| What | Count | Size | Notes |
|---|---|---|---|
| Cell servers | 3 | 8 vCPU, 32 GB memory, 100 GB system disk, 1 TB NVMe data disk, public IPv4 | Debian 13, root login with a password. Three sites (separate data centres or availability zones) with a round trip of 5 ms or less between them. |
| Build server | 1 | 8 vCPU, 16 GB memory, 500 GB disk | Debian 13. Woodpecker, zot and the interim Grafana. Not part of the comb. |
| Off-site storage | 1 bucket | 1–2 TB | S3 at another provider, reachable with path-style requests (`https://<endpoint>/<bucket>/<key>`). |

Ask for ordinary servers: no provider agents. If the provider has its own firewall (security groups), allow all traffic between the three cell servers, and from the internet TCP 22 (during setup), 80, 443, 1280 and 3022. The agent's nftables does the rest once it is switched on (step 6); until then the node API (7401) is open, so without a provider firewall keep steps 4 to 6 short.

In this runbook the cell is `pilot`, the sites `pilot-a`, `pilot-b`, `pilot-c`, and the servers `pilot-a-1` (203.0.113.11), `pilot-b-1` (203.0.113.12) and `pilot-c-1` (203.0.113.13). All three are voters and workers; `pilot-a-1` and `pilot-b-1` are also entry servers. Staging is a level on the same servers.

## 2. On your own machine

1. Build the binary and the panel on Linux (the build server will do):

   ```sh
   cargo build --release -p celliary
   CARGO_TARGET_DIR=target bash crates/celliary-ui/build.sh     # writes crates/celliary-ui/dist
   ```

2. Write `pilot.toml`:

   ```toml
   comb = "acme"
   name = "Acme"

   [[cell]]
   id = "pilot"
   name = "Pilot"
   zone = "eu"
   city = "Frankfurt"
   lat = 50.11
   lon = 8.68

   [[cell.site]]
   id = "pilot-a"
   city = "Frankfurt"
   lat = 50.11
   lon = 8.68
   # [[cell.site]] pilot-b and pilot-c the same way

   [[server]]
   id = "pilot-a-1"
   cell = "pilot"
   site = "pilot-a"
   address = "203.0.113.11"
   roles = ["voter", "worker", "entry"]
   cpu = 8
   memory_mb = 32768
   disk_gb = 1100
   # pilot-b-1: roles voter, worker, entry; pilot-c-1: roles voter, worker
   ```

3. Create the comb. Keep `root.key` offline (a USB key in a safe): it signs comb-wide changes and is the only key that opens the off-site escrow (step 8).

   ```sh
   celliary init --plan pilot.toml --root-key root.key --owner-key owner.key --out genesis
   ```

4. Write one `agent-<server>.toml` per server, as in [operations.md](operations.md#agent-configuration), with these values:

   ```toml
   server = "pilot-a-1"
   cell = "pilot"
   anchor = "<root public key printed by init>"
   key_file = "/var/lib/celliary/node.key"
   data_dir = "/var/lib/celliary"
   listen = "0.0.0.0:7401"
   panel_listen = "127.0.0.1:7400"   # through an SSH tunnel, later through OpenZiti
   ui_dir = "/usr/local/share/celliary/ui"
   bootstrap = ["203.0.113.12:7401", "203.0.113.13:7401"]   # the other two
   greptime = "http://203.0.113.11:4000"
   runner = "podman"
   unit_dir = "/etc/containers/systemd"
   apply_firewall = false          # true in step 6, once you can reach the comb through OpenZiti
   repair_clock = true

   [[services.extra_repos]]
   name = "offsite"
   endpoint = "<off-site S3 endpoint>"
   region = "<its region>"
   bucket = "<the bucket>"
   secret_ref = "shared/s3/offsite"
   retention_full = 4
   ```

## 3. Prepare each cell server

Log in once as root with the provider's password. On each server:

```sh
# the data disk holds the journal, OpenBao, etcd, PostgreSQL, SeaweedFS, Iggy and GreptimeDB
mkfs.ext4 -L celliary-data /dev/nvme1n1          # check the device name with lsblk first
mkdir -p /var/lib/celliary
echo 'LABEL=celliary-data /var/lib/celliary ext4 defaults,noatime 0 2' >> /etc/fstab
mount /var/lib/celliary

apt-get update && apt-get install -y podman ansible-core nftables chrony wireguard-tools

useradd -m -s /bin/bash celliary-admin
install -d -m 700 -o celliary-admin -g celliary-admin /home/celliary-admin/.ssh
echo '<your SSH public key>' > /home/celliary-admin/.ssh/authorized_keys
chown celliary-admin: /home/celliary-admin/.ssh/authorized_keys
chmod 600 /home/celliary-admin/.ssh/authorized_keys
echo 'celliary-admin ALL=(ALL) NOPASSWD:ALL' > /etc/sudoers.d/celliary-admin
chmod 440 /etc/sudoers.d/celliary-admin
install -d -m 755 /etc/celliary /usr/local/share/celliary/ui
```

The user `celliary-admin` matters: on the agent's first start the base playbook turns off root login and passwords over SSH.

From your machine, copy the files (repeat for each server with its own key and config):

```sh
scp target/release/celliary root@203.0.113.11:/usr/local/bin/celliary
scp genesis/pilot-a-1.key root@203.0.113.11:/var/lib/celliary/node.key
scp agent-pilot-a-1.toml root@203.0.113.11:/etc/celliary/agent.toml
scp -r crates/celliary-ui/dist/. root@203.0.113.11:/usr/local/share/celliary/ui/
scp genesis/genesis.json root@203.0.113.11:/root/genesis.json    # first server only
```

Then, on the server: `chmod 600 /var/lib/celliary/node.key`, and install the unit `/etc/systemd/system/celliary-agent.service` from [operations.md](operations.md#create-a-comb).

## 4. First start

1. On `pilot-a-1`, start the agent once with the genesis entries, wait for the line `celliary agent started`, then stop it with Ctrl-C:

   ```sh
   celliary agent --config /etc/celliary/agent.toml --seed /root/genesis.json
   ```

2. On all three: `systemctl daemon-reload && systemctl enable --now celliary-agent`. The other two fetch the journal from the first.
3. Watch it come up from your machine through an SSH tunnel:

   ```sh
   ssh -L 7400:127.0.0.1:7400 celliary-admin@203.0.113.11
   celliary login --api 127.0.0.1:7400 --admin owner --key-file owner.key
   celliary password --totp
   celliary status
   ```

   In the panel (`http://localhost:7400`), within about ten minutes, the servers report:
   - `ansible`: the base playbook ran;
   - `etcd` on all three, then `openbao` `unsealed` on all three;
   - `postgres-image`: one server builds the PostgreSQL image (a few minutes), the other two copy it from it;
   - the OpenZiti controller, routers and identities in `GET /api/v1/net/status`; each server writes `overlay_ready` once its node API answers through OpenZiti.
4. Add a passkey for `owner` on the admins screen while you are on `localhost`.

## 5. Reach the comb through OpenZiti

1. Enrol your laptop: `POST /api/v1/net/devices` with `{"device": "laptop"}` (comb-wide admins). Save the returned token as `laptop.jwt`; it is shown once.
2. Enrol it with the OpenZiti tunneler (Ziti Desktop Edge on Windows and macOS, `ziti-edge-tunnel enroll --jwt laptop.jwt --identity laptop.json` and `ziti-edge-tunnel run -i laptop.json` on Linux).
3. Check both ways in:
   - `ssh celliary-admin@ssh.pilot-a-1.celliary`;
   - the panel at `http://panel.celliary:7400`. Passkeys work only on `localhost` or HTTPS, so on this address sign in with the key file or the password, or keep using an SSH tunnel through `ssh.pilot-a-1.celliary`.

## 6. Close the servers

Once both work from the laptop, set `apply_firewall = true` in `/etc/celliary/agent.toml` on each server and restart the agents one at a time (`systemctl restart celliary-agent`, waiting for the server to report healthy before the next). From then on:

- SSH and the node API are closed to the internet; only the entry servers answer on 80, 443, 1280 and 3022;
- a server that stops reaching its peers through OpenZiti for a minute opens the node API (and SSH) to them again by itself, so a broken overlay never cuts the cell apart;
- the panel listens on 127.0.0.1 only; reach it through OpenZiti, or an SSH tunnel through OpenZiti.

## 7. Domains and certificates

1. Choose DNS: `PUT /api/v1/dns` with `{"mode": "provider", "provider": "cloudflare", "token": "..."}`, or `manual` and create the records `GET /api/v1/dns/records` lists, or `own` and delegate the zone to the two entry servers. See [secrets.md](secrets.md#dns).
2. Certificates come from Let's Encrypt by themselves once a domain points at the entry servers.

## 8. Off-site backups

1. Store the off-site bucket's keys in every cell: `celliary s3-keys offsite --access-key <id>` (asks for the secret key).
2. From then on:
   - pgBackRest writes PostgreSQL backups and WAL to the off-site bucket, encrypted with the cell's key;
   - the controller writes `celliary-escrow/pilot.json` to the same bucket every 10 minutes: the cell's service secrets, among them that key, sealed to the root key;
   - `GET /api/v1/services/backups` shows the last backup per repository; `POST /api/v1/services/backups/run` runs one now, `POST /api/v1/services/restore-checks/run` restores the latest into a scratch container.
3. If all three servers are lost, download `celliary-escrow/pilot.json` and run `celliary escrow-open pilot.json --root-key root.key`. Its `services/pilot/backup` entry (field `cipher_pass`) is the `repo-cipher-pass` pgBackRest needs to restore from the bucket.

With one cell there is no guardian, so S3 buckets of applications and the GreptimeDB data are not copied off-site; SeaweedFS keeps each object on two sites of the cell. A second cell as a hot guardian is the step after the pilot.

## 9. The build server

It is a plain Debian server, not part of the comb:

- **zot** as the registry for application images. Applications reference their images there in their manifests.
- **Woodpecker** builds and pushes them.
- **Grafana**, until the panel's own screens are enough: `celliary grafana --greptime http://203.0.113.11:4000 --out /etc/grafana/provisioning` writes its data source and dashboards ([operations.md](operations.md#observability)).

## 10. Drills before the first application

Run each drill from the panel (drills screen) or as a `drill_schedule` action; the channels announce it a day ahead and report it afterwards. Measure and write down the results.

| Drill | What to watch |
|---|---|
| Kill a worker's agent (`systemctl stop celliary-agent` on `pilot-c-1`) | The controller declares it dead after two minutes and moves its components; applications keep answering. |
| Kill the controller's agent | Another voter becomes the controller once the old one has been silent for two minutes; no action is lost. |
| Cut a site (block one server's traffic to the other two) | etcd, PostgreSQL and OpenBao keep a majority; writes go on; the cut server comes back and catches up. |
| Upgrade Celliary (`celliary upgrade`) | Servers drain and restart one at a time; the panel stays reachable. |
| Restore check | `POST /api/v1/services/restore-checks/run` ends with `RestoreChecked` and the expected table counts. |
| Escrow | Download the escrow and open it with the root key on an offline machine. |

## 11. The first application

Deploy it as a level `prod` (and `staging`) with `celliary deploy`, from its manifest or its compose file ([operations.md](operations.md#deploy-an-application)). Its PostgreSQL, buckets, queues and secrets come from the bundled services; it needs no knowledge of Celliary.
