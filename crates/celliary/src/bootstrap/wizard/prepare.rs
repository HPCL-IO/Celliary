use super::{
    Result,
    install::{Form, path},
    progress,
};
use crate::join::{self, Auth, Ssh};
use serde_json::{Value, json};
use std::net::Ipv4Addr;

const INSPECT: &str = r#"set -eu
. /etc/os-release
printf 'OS %s %s\n' "$ID" "$VERSION_ID"
printf 'CPU %s\n' "$(nproc)"
printf 'Memory %s MiB\n' "$(awk '/MemTotal/ { print int($2/1024) }' /proc/meminfo)"
if test -e /etc/celliary/agent.toml || test -e /var/lib/celliary/node.key; then echo 'Agent already configured'; fi
if test -e /var/run/reboot-required; then echo 'Reboot required'; fi
if test -e /var/log/celliary-prepare.status; then tail -1 /var/log/celliary-prepare.status; fi
if mountpoint -q /var/lib/celliary; then echo 'Data volume mounted'; else echo 'No separate data volume'; fi
if command -v nft >/dev/null && nft list table inet celliary_setup >/dev/null 2>&1; then echo 'Celliary host filter active'; fi
lsblk --nodeps -e 7 -o NAME,TYPE,SIZE,SERIAL,FSTYPE,MOUNTPOINT
"#;

const FORMAT: &str = r#"set -eu
test ! -e /etc/celliary/agent.toml
test ! -e /var/lib/celliary/node.key
test -b "$dev"
test ! -L "$dev"
test "$(lsblk -nd -o TYPE "$dev")" = disk
test "$(lsblk -nd -o SERIAL "$dev" | xargs)" = "$serial"
test "$(lsblk -nd -o RO "$dev")" = 0
test "$(lsblk -nr -o NAME "$dev" | wc -l)" = 1
test -z "$(lsblk -n -o MOUNTPOINTS "$dev" | tr -d '[:space:]')"
name=$(basename "$dev")
holders=$(ls -A "/sys/class/block/$name/holders/")
test -z "$holders"
signatures=$(wipefs -n --noheadings -o TYPE "$dev")
test -z "$signatures"
test ! -L /var/lib/celliary
if test -e /var/lib/celliary; then test -z "$(ls -A /var/lib/celliary)"; fi
if findmnt -rn --mountpoint /var/lib/celliary >/dev/null || grep -Eq '^[^#]+[[:space:]]/var/lib/celliary[[:space:]]' /etc/fstab; then exit 1; fi
mkfs.ext4 -q -L celliary "$dev" </dev/null
uuid=$(blkid -s UUID -o value "$dev")
test -n "$uuid"
install -d -m 755 /var/lib/celliary
mount -t ext4 -o nodev,nosuid "UUID=$uuid" /var/lib/celliary
printf 'UUID=%s /var/lib/celliary ext4 defaults,nodev,nosuid 0 2\n' "$uuid" >> /etc/fstab
systemctl daemon-reload
mountpoint -q /var/lib/celliary
"#;

const UPGRADE: &str = r#"set -eu
. /etc/os-release
test "$ID" = ubuntu
test "$VERSION_ID" = 22.04
test ! -e /etc/celliary/agent.toml
test ! -e /var/lib/celliary/node.key
test "$(df -Pk / | awk 'NR==2{print $4}')" -gt 10485760
test ! -e /var/run/reboot-required
mkdir /run/celliary-upgrade
cat > /run/celliary-upgrade/run <<'SCRIPT'
set -eu
export DEBIAN_FRONTEND=noninteractive NEEDRESTART_MODE=a
status=/var/log/celliary-prepare.status
trap 'echo "Upgrade stopped. Inspect the celliary-upgrade journal." > "$status"' EXIT
echo "Updating packages" > "$status"
apt-get update
apt-get -y --no-remove -o Dpkg::Options::=--force-confold dist-upgrade
apt-get -y --no-remove install update-manager-core
if test -e /var/run/reboot-required; then
    trap - EXIT
    echo "Reboot and run upgrade again to continue" > "$status"
    exit 0
fi
echo "Upgrading Ubuntu" > "$status"
do-release-upgrade -f DistUpgradeViewNonInteractive
. /etc/os-release
test "$VERSION_ID" = 24.04
trap - EXIT
echo "Upgrade completed. Reboot and inspect the host." > "$status"
SCRIPT
systemd-run --unit=celliary-upgrade --collect /bin/bash /run/celliary-upgrade/run
"#;

const FIREWALL: &str = r#"set -eu
if ! command -v nft >/dev/null; then apt-get update -q && DEBIAN_FRONTEND=noninteractive apt-get -y --no-remove install nftables; fi
test ! -e /etc/celliary-setup.nft
test ! -e /etc/systemd/system/celliary-setup-filter.service
if nft list table inet celliary_setup >/dev/null 2>&1; then exit 1; fi
cat > /etc/celliary-setup.nft
nft -c -f /etc/celliary-setup.nft
cat > /etc/systemd/system/celliary-setup-filter.service <<'UNIT'
[Unit]
Description=Private cell host filter
After=nftables.service
Before=celliary-agent.service
[Service]
Type=oneshot
ExecStart=/usr/sbin/nft -f /etc/celliary-setup.nft
ExecStop=/usr/sbin/nft delete table inet celliary_setup
RemainAfterExit=yes
[Install]
WantedBy=multi-user.target
UNIT
systemctl daemon-reload
systemd-run --unit=celliary-filter-restore --on-active=120 /bin/systemctl disable --now celliary-setup-filter.service
systemctl start celliary-setup-filter.service
"#;

fn disk(device: &str, serial: &str) -> Result<String> {
    let name = device.strip_prefix("/dev/").unwrap_or_default();
    if name.is_empty()
        || !name.bytes().all(|c| c.is_ascii_alphanumeric())
        || serial.len() < 3
        || !serial
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
    {
        return Err("Enter the whole device path and its exact hardware serial.".into());
    }
    Ok(format!("dev={device}\nserial={serial}\n{FORMAT}"))
}

fn rules(hosts: &[String], port: Option<u16>) -> Result<String> {
    let port = port.filter(|p| *p > 0).ok_or("Enter the mesh UDP port.")?;
    let ips = hosts
        .iter()
        .map(|ip| {
            ip.parse::<Ipv4Addr>()
                .map(|ip| ip.to_string())
                .map_err(|_| "Check the peer IPv4 addresses.".to_string())
        })
        .collect::<Result<Vec<_>>>()?;
    if ips.is_empty() {
        return Err("Enter the other peers' IPv4 addresses.".into());
    }
    Ok(format!(
        r#"table inet celliary_setup {{
  set peers {{ type ipv4_addr; elements = {{ {} }} }}
  chain input {{
    type filter hook input priority 5; policy accept;
    iifname "lo" accept
    iifname "wg-mesh" accept
    ip saddr @peers udp dport {port} accept
    udp dport {port} drop
    tcp dport {{ 2379,2380,3001,3002,4000,4001,4002,4003,4010,4011,5432,7400,7401,8200,8201 }} drop
  }}
}}
"#,
        ips.join(", ")
    ))
}

pub(super) async fn run(mut f: Form, inspect: bool, confirmation: &str) -> Result<Value> {
    if f.hosts.len() != 1 {
        return Err("Select a single host.".into());
    }
    let h = f.hosts.pop().unwrap().host()?;
    let password;
    let auth = if let Some(secret) = &h.password {
        Auth::Password(secret)
    } else if let Some(file) = &h.password_file {
        password = zeroize::Zeroizing::new(crate::read_secret("", Some(file))?);
        Auth::Password(&password)
    } else {
        let id = h
            .identity
            .or_else(|| path(&f.identity))
            .ok_or("Choose an SSH key.")?;
        Auth::Key(join::identity(&id)?)
    };
    let login = || {
        Ssh::connect(
            &h.address,
            h.user.as_deref().unwrap_or("root"),
            match &auth {
                Auth::Key(k) => Auth::Key(k.clone()),
                Auth::Password(s) => Auth::Password(s),
            },
            Some(h.host_key.clone()),
        )
    };
    let ssh = login().await?;
    if inspect {
        let facts = ssh.must(INSPECT, None).await?;
        return Ok(json!({"facts":facts,"server":h.server}));
    }
    let expected = if f.action == "disk" {
        format!("ERASE {} {}", h.server, f.serial)
    } else {
        format!("{} {}", f.action.to_uppercase(), h.server)
    };
    if confirmation != expected {
        return Err("Confirmation does not match the host and action.".into());
    }
    progress(format!("{} · {}", h.server, f.action));
    let note = match f.action.as_str() {
        "disk" => {
            let command = disk(&f.disk, &f.serial)?;
            ssh.must(&command,None).await.map_err(|_|"Disk preparation stopped. Inspect the serial, signatures, mount and fstab before proceeding.")?;
            "Data volume mounted and registered."
        }
        "upgrade" => {
            ssh.must(UPGRADE,None).await.map_err(|_|"Upgrade requires a fresh Ubuntu 22.04 host, 10 GiB free and no pending reboot or other upgrade.")?;
            "Upgrade scheduled. Inspect this host for progress and reboot instructions."
        }
        "reboot" => {
            ssh.must("set -eu; test ! -e /etc/celliary/agent.toml; if systemctl is-active --quiet celliary-upgrade.service; then exit 1; fi; systemd-run --on-active=5 /bin/systemctl reboot",None).await?;
            "Reboot scheduled. Wait for SSH, verify the host fingerprint and inspect again."
        }
        "firewall" => {
            let text = rules(&f.firewall_peers, f.port)?;
            ssh.must(FIREWALL, Some(text.as_bytes())).await?;
            progress("Reconnecting before persisting the host filter");
            let fresh = login()
                .await
                .map_err(|_| "SSH verification failed. Automatic filter rollback is pending.")?;
            fresh.must("set -eu; systemctl is-active --quiet celliary-filter-restore.timer; systemctl is-active --quiet celliary-setup-filter.service; systemctl enable celliary-setup-filter.service; systemctl stop celliary-filter-restore.timer",None).await?;
            "Host filter active. Check the upstream firewall separately."
        }
        _ => return Err("Choose a preparation task.".into()),
    };
    Ok(json!({"message":note}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preparation_uses_fixed_actions_and_validated_arguments() {
        for input in ["/dev/sda;true", "/dev/a/b", "/dev/../sda", "sda", "/dev/"] {
            assert!(disk(input, "serial").is_err());
        }
        assert!(disk("/dev/nvme1n1", "serial\\example").is_err());
        let script = disk("/dev/nvme1n1", "serial-123").unwrap();
        let format = script.find("mkfs.ext4").unwrap();
        assert!(script.find("wipefs -n").unwrap() < format);
        assert!(script.find("holders").unwrap() < format);
        assert!(script.find("SERIAL").unwrap() < format);
        assert!(rules(&["192.0.2.2, drop".into()], Some(51970)).is_err());
        assert!(rules(&[], Some(51970)).is_err());
        let filter = rules(&["192.0.2.2".into()], Some(51970)).unwrap();
        assert!(filter.contains("ip saddr @peers udp dport 51970 accept"));
        assert!(!filter.contains("flush"));
    }
}
