# Install a private cell

Use the [graphical setup wizard](setup.md) for interactive installation. This guide covers the equivalent bootstrap command.

Run `celliary bootstrap` from a trusted operator machine. The first installation needs three distinct servers, one per site, Ubuntu 24.04 or Debian 13 with systemd, sudo or root access, and an SSH server. Use a firewall that permits SSH from your operator network and the selected UDP port between the three hosts. Keep service ports off the public internet. The installer leaves this firewall in place. Check the assigned sites and the availability of your recovery console before starting.

## Prepare the operator machine

Install the CLI with `cargo install celliary --locked` or build it with `cargo build --locked --release -p celliary`. On Linux the command uses its own executable by default. For a different target, pass `--binary` with a trusted build for the target Linux architecture. To serve the browser panel, build it with `bash crates/celliary-ui/build.sh` and pack it with `tar -C crates/celliary-ui/dist -czf panel.tar.gz .`. The panel API works without the archive.

Create an inventory outside the repository. Obtain each SSH host fingerprint from a trusted console, for example with `ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub` on the server. Replace the example values below. Use different keys for each host.

```toml
[[host]]
server = "alpha"
address = "192.0.2.11"
host_key = "SHA256:REPLACE_A"

[[host]]
server = "beta"
address = "192.0.2.12:22"
host_key = "SHA256:REPLACE_B"
user = "ubuntu"
identity = "/private/provider.key"

[[host]]
server = "gamma"
address = "192.0.2.13"
host_key = "SHA256:REPLACE_C"
password_file = "/private/gamma.pass"
```

Root and the operator identity are the defaults for the initial connection. A different user needs noninteractive sudo. Choose either an initial private key or a password file per server. If every host supplies an initial key or password file, omit `--identity` to generate an Ed25519 admin key. The check keeps it in memory. Applying saves it as `<out>/operator_ed25519` before provisioning admin access. Back it up with the initial state and use it for SSH. An existing operator identity must be an OpenSSH private key readable without prompting. Keep private files accessible only to the operator. Relative paths use the current working directory.

## Check and apply

```sh
umask 077
celliary bootstrap --inventory inventory.toml --identity ~/.ssh/operator \
  --out ./private --wireguard-port 51970 --check

celliary bootstrap --inventory inventory.toml --identity ~/.ssh/operator \
  --out ./private --wireguard-port 51970 --ui-archive panel.tar.gz
```

The read-only check measures the SSH endpoints before WireGuard exists. It requires ICMP and `ping`. Applying installs missing packages, brings up `wg-mesh` and checks the resulting private paths before installing agents. WireGuard private keys stay on their hosts. By default the first three inventory entries use 10.74.19.1 through 10.74.19.3, all are voters and workers, and the first two also provide entry. Use an explicit plan if these addresses overlap existing routes, if you need geographic metadata, or if the sites or roles differ.

| Option | Effect |
| --- | --- |
| `--plan comb.toml` | Use the [init topology](operations.md) with distinct private IPv4 addresses, matching server ids and no preassigned node keys. Without `--wireguard-port`, each address must already exist on its host. |
| `--max-rtt-ms 10` | Override the default 5 ms limit for mean round trips within each cell. Missing replies or an excessive mean stop installation. |
| `--require-data-mount` | Refuse an unmounted /var/lib/celliary and guard agent startup after a reboot. Prepare filesystems separately. |
| `--ssh-policy keys-only` | Default. Check a fresh public-key login and sudo as celliary-admin, disable root and password SSH, reload and verify again. A temporary systemd timer restores the previous drop-in if the new connection fails. |
| `--ssh-policy preserve` | Provision admin access while leaving sshd and the firewall unchanged. This does not undo previous hardening. |
| `--yes --root-password-file PATH --owner-password-file PATH` | Run without prompts using separate secret files to seal the local signing keys. |

To add a server to an existing comb use [join](operations.md). It shares both SSH policy and round-trip settings.

## Verify and resume

The installer records the signed journal and keys under `<out>/initial`. Back up this directory securely and keep the encrypted root and owner keys separate from their passwords. Only the individual node key goes to each host. The first agent imports the signed entries. Other agents fetch the journal from peers. The installer verifies the server identity, journal entry count, base playbook and admin access. It checks etcd cluster health, the local OpenBao health endpoint and the GreptimeDB frontend and flownode on their assigned hosts. It also confirms that the three metric rollups and log masking flow exist before reporting success.

```sh
ssh -i ~/.ssh/operator -N -L 7400:127.0.0.1:7400 celliary-admin@192.0.2.11
```

Open [the local panel](http://127.0.0.1:7400). The node API uses the private interface on port 7401. OpenZiti and automatic firewall takeover stay off in this private configuration. See the [pilot runbook](pilot.md) for overlay enrolment and the checks before a firewall change.

After an interruption, repeat the same command with the original inventory order, plan, options and output directory. The installer tries the verified admin login first. It reuses the journal, refuses conflicting identities and compares files by SHA-256. A changed topology, missing local recovery state for a running installation or conflicting mesh configuration requires operator review. Use the upgrade workflow for later releases.
