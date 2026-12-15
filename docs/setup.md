# Graphical setup

Run Setup on a trusted operator computer. Double-click `celliary.exe` on Windows or run `celliary setup` on any supported desktop. The wizard runs in the local browser and works before the first server has a panel. Install the CLI with `cargo install celliary --locked` if needed.

Setup listens on a random loopback port. Keep the launcher open. If the browser does not start, use the private link printed in the launcher. `--no-open` prints the link directly. Keep it private. Each launch uses a new session key. Exit closes Setup and its tunnel. An idle session expires after 30 minutes without a setup request, even while you use the separate panel. Never expose the setup port through a reverse proxy.

## First cell

1. **SSH access**. Enter each server ID and endpoint or import a [bootstrap inventory](bootstrap.md). Use **Read key** and compare the result with a trusted console before entering credentials. Select an existing operator key, an initial key, a password or a local password file. Non-root accounts need passwordless sudo. When all three hosts have independent credentials, leaving the operator key empty generates one on installation.
2. **Host preparation**. Inspect each host. The report lists the OS, memory, devices, serial numbers, mount and reboot status. Skip optional maintenance on ready hosts. See the precautions below.
3. **Network & access**. Choose an existing private network or create WireGuard. Set the private addresses on the SSH screen. The first three servers define three sites. Choose their IDs and roles, then place any extra workers at a listed site. A topology plan overrides these fields for custom or multi-cell layouts. Set the maximum mean RTT in milliseconds and choose the SSH policy.
4. **Files & keys**. Select a trusted Linux agent for the target architecture. Setup can pack the built panel directory or accept a trusted tar.gz with index.html at its root. Use [the panel build](../README.md#quick-start) to produce the directory. The archive path needs the local tar utility. Leaving the panel empty installs only the API. Select a private recovery directory and use distinct passwords for the root and owner keys.
5. **Review & install**. Read the summary and select **Run checks**. Review each host and route. With new WireGuard, checks cover the transport addresses. Apply measures the private paths before installing agents. After a successful check, type `APPLY` and select **Install cell**. Changes to settings or input files require another check. Approval expires after ten minutes and is consumed once.

**Keys only** verifies a new operator login and sudo access before disabling password, keyboard-interactive and direct root SSH access. The SSH service stays available to the operator. **Preserve** leaves sshd settings in place. It does not revert earlier policy changes.

### Optional preparation

Keep provider console access and backups available. Each operation requires a recent inspection and a typed confirmation naming the selected server. Reinspect after each change.

- **Upgrade** schedules an Ubuntu 22.04 to 24.04 release upgrade on a fresh host with at least 10 GiB available. Check the status by inspecting again. If package updates need a reboot, use the separate reboot action and repeat the upgrade. Do not restart a host during an active upgrade.
- **Create an ext4 data volume** permanently formats a blank whole device, mounts it at `/var/lib/celliary` and records its UUID in fstab. Verify both the device and the hardware serial against the provider inventory. Setup refuses partitions, known signatures, active holders and a populated mount directory. A disk without signatures may still contain data. Choose **Require a separate volume** to enforce the mount at startup.
- **Protect private service ports** installs a dedicated nftables table and checks a fresh SSH login before enabling it persistently. Use it with the managed mesh. Review the peer IPs, UDP port and SSH port first. Your upstream firewall must permit SSH from the operator, ICMP for checks and the chosen UDP port between peers. Provider rules remain under your control.

## Panel and server admission

For daily access use [Celliary Connect](connect.md). You can move the standalone Windows executable without moving the SSH identity or the recovery directory.

Select **Panel**, choose a voter or enter it manually, then select **Connect panel** and **Open panel**. The wizard verifies the pinned SSH key and forwards the remote loopback panel over SSH. Choose **Key file** in the panel and unlock `initial/owner.json` locally. Disconnect when finished.

Select **Add server** in Setup. In a panel opened from Setup, the cell's **Add server** button also selects the cell in the wizard. Review the site and roles. Connect the voter first, then supply the new host credentials, an unused private IP, the current operator SSH key and an administrator key file. The wizard signs a login challenge locally, checks admission and asks for confirmation. A plan requiring additional root or split approval stops for review.

Choose the existing network when the host already has its private IP. To extend a Celliary WireGuard mesh, provide the SSH inventory of all current cell members and the common UDP port. Setup checks the inventory against cell state, checks the managed interfaces and measures the transport before applying. It starts WireGuard on the new host, adds a dedicated peer unit and a single host route to each current member, then checks private RTT. Review upstream allowlists first. If interrupted, inspect the affected hosts before retrying. Changes already made to other servers can persist. Keep an updated inventory for further admissions.

## Recovery and operator kits

Protect the entire output directory, especially `initial/` and any generated `operator_ed25519`. Back it up independently. Setup saves host addresses, fingerprints, settings and file paths in `setup-profile.json`. It omits passwords and private key contents. **Open saved setup** selects this directory. Use the original plan and key material to resume. During partial recovery, supply the initial credentials again on servers that have yet to receive the operator key.

For a prepared kit, use `celliary setup --kit PATH`. The wizard looks for `inventory.toml`, `plan.toml`, `celliary-linux-amd64`, `panel.tar.gz` or `dist/`, and a recovery directory at `pilot/`. An optional `setup.json` can supply defaults.

```json
{
  "identity": "/home/operator/.ssh/id_ed25519",
  "port": 51970,
  "latency": 5,
  "mount": true,
  "cell": "first",
  "site": "site-1"
}
```

Keep credentials outside the kit settings. An existing recovery profile takes precedence over kit defaults. No setup task changes a server just by opening a profile.
