//! A new mesh member gets the original wg-quick layout. Each existing host
//! gains an independent peer unit, so the original config and live links stay intact.
use super::{Result, progress};
use crate::{
    access, bootstrap,
    join::{self, Ssh},
};
use russh::keys::PrivateKey;
use serde::Deserialize;
use serde_json::Value;
use std::{collections::BTreeSet, net::Ipv4Addr, sync::Arc};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Peer {
    server: String,
    address: String,
    pin: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Extension {
    hosts: Vec<Peer>,
    port: u16,
}

struct Link {
    ssh: Ssh,
    endpoint: Ipv4Addr,
    address: Ipv4Addr,
    public: String,
}

pub(crate) struct Network {
    links: Vec<Link>,
    port: u16,
    endpoint: Ipv4Addr,
    address: Ipv4Addr,
}

fn public_key(text: &str) -> Result<String> {
    let key = text.trim();
    if key.len() != 44
        || !key.ends_with('=')
        || !key[..43]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'+'))
    {
        return Err("Unexpected WireGuard public key.".into());
    }
    Ok(key.to_owned())
}

impl Extension {
    pub(crate) async fn inspect(
        &self,
        state: &Value,
        cell: &str,
        key: &Arc<PrivateKey>,
        target: &str,
        address: Ipv4Addr,
    ) -> Result<Network> {
        let endpoint = bootstrap::endpoint(target)?;
        let mut seen = BTreeSet::from([endpoint]);
        let mut ids = BTreeSet::new();
        let count = state["servers"]
            .as_object()
            .ok_or("No server inventory.")?
            .values()
            .filter(|s| s["cell"] == cell)
            .count();
        if self.port == 0 || count == 0 || count != self.hosts.len() {
            return Err("Load exactly the current cell's SSH hosts for mesh expansion.".into());
        }
        let mut links = Vec::new();
        for peer in &self.hosts {
            let remote = &state["servers"][&peer.server];
            let ip = bootstrap::endpoint(&peer.address)?;
            let private: Ipv4Addr = remote["address"]
                .as_str()
                .and_then(|s| s.parse().ok())
                .ok_or("Unknown mesh participant.")?;
            if remote["cell"] != cell
                || !private.is_private()
                || address == private
                || !seen.insert(ip)
                || !ids.insert(&peer.server)
                || !peer.pin.starts_with("SHA256:")
            {
                return Err(
                    "Every mesh endpoint must match a distinct server in the selected cell.".into(),
                );
            }
            progress(format!("{} · checking existing mesh access", peer.server));
            let ssh = access::verify(&peer.address, &peer.pin, key).await?;
            let verify = format!(
                r#"set -eu
test -s /etc/wireguard/wg-mesh.key
systemctl is-active --quiet wg-quick@wg-mesh
test "$(wg show wg-mesh listen-port)" = {}
ip -4 -o address show dev wg-mesh | grep -Fq ' {private}/32'
test "$(wg pubkey < /etc/wireguard/wg-mesh.key)" = "$(wg show wg-mesh public-key)"
if test -f /etc/celliary-setup.nft; then nft list set inet celliary_setup peers >/dev/null; fi
if ! test -f /etc/systemd/system/celliary-peer-{address}.service; then
    test -z "$(ip -4 route show exact {address}/32)"
    if wg show wg-mesh allowed-ips | grep -Fq '{address}/32'; then exit 1; fi
fi
wg show wg-mesh public-key"#,
                self.port
            );
            let public = public_key(&ssh.must(&verify, None).await.map_err(|_| {
                format!(
                    "{} does not match the managed mesh, port or available route.",
                    peer.server
                )
            })?)?;
            links.push(Link {
                ssh,
                endpoint: ip,
                address: private,
                public,
            });
        }
        Ok(Network {
            links,
            port: self.port,
            endpoint,
            address,
        })
    }
}

fn peer_unit(address: Ipv4Addr, endpoint: Ipv4Addr, port: u16, key: &str) -> String {
    format!(
        r#"[Unit]
Description=Celliary mesh peer {address}
After=wg-quick@wg-mesh.service celliary-setup-filter.service
PartOf=wg-quick@wg-mesh.service
[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/usr/bin/wg set wg-mesh peer {key} allowed-ips {address}/32 endpoint {endpoint}:{port} persistent-keepalive 25
ExecStart=/bin/bash -ec 'if ! ip -4 route show exact {address}/32 | grep -Fq "dev wg-mesh"; then ip -4 route add {address}/32 dev wg-mesh; fi'
ExecStart=/bin/bash -ec 'if test -f /etc/celliary-setup.nft; then nft add element inet celliary_setup peers "{{ {endpoint} }}"; fi'
[Install]
WantedBy=wg-quick@wg-mesh.service
"#
    )
}

impl Network {
    pub(crate) async fn check_transport(&self, ssh: &Ssh, limit: f64) -> Result<()> {
        ssh.must(
            "test ! -e /etc/wireguard/wg-mesh.conf || test -s /etc/wireguard/wg-mesh.key",
            None,
        )
        .await?;
        let endpoints = self
            .links
            .iter()
            .map(|l| l.endpoint.to_string())
            .collect::<Vec<_>>();
        progress("Testing peer transport before WireGuard setup");
        join::check_rtt(ssh, &endpoints, limit).await
    }
    pub(crate) async fn apply(&self, ssh: &Ssh) -> Result<()> {
        let key = public_key(&ssh.must(bootstrap::WG_KEY, None).await?)?;
        let mut config = format!(
            "Address = {}/32\nListenPort = {}\n",
            self.address, self.port
        );
        for link in &self.links {
            if link.public == key {
                return Err("Duplicate WireGuard public key.".into());
            }
            config.push_str(&format!("\n[Peer]\nPublicKey = {}\nAllowedIPs = {}/32\nEndpoint = {}:{}\nPersistentKeepalive = 25\n",link.public,link.address,link.endpoint,self.port));
        }
        ssh.must(bootstrap::WG_APPLY, Some(config.as_bytes()))
            .await?;
        let unit = peer_unit(self.address, self.endpoint, self.port, &key);
        for link in &self.links {
            progress(format!(
                "{} · adding private route to {}",
                link.address, self.address
            ));
            let script = format!(
                r#"set -eu
unit=celliary-peer-{}.service
cd /etc/systemd/system
tmp=$(mktemp .celliary-peer.XXXXXX)
trap 'rm -f "$tmp"' EXIT
cat > "$tmp"
if test -e "$unit"; then
    cmp -s "$unit" "$tmp"
else
    test -z "$(ip -4 route show exact {}/32)"
    if wg show wg-mesh peers | grep -Fxq '{}'; then exit 1; fi
    chmod 644 "$tmp"
    ln "$tmp" "$unit"
fi
systemctl daemon-reload
systemctl enable --now "$unit"
"#,
                self.address, self.address, key
            );
            link.ssh.must(&script, Some(unit.as_bytes())).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn peer_units_add_only_one_route_and_reject_malformed_keys() {
        let key = format!("{}=", "A".repeat(43));
        assert!(public_key(&key).is_ok());
        assert!(public_key(&key.replace('A', ";")).is_err());
        let unit = peer_unit(
            "10.74.19.4".parse().unwrap(),
            "192.0.2.4".parse().unwrap(),
            51970,
            &key,
        );
        assert!(unit.contains("allowed-ips 10.74.19.4/32 endpoint 192.0.2.4:51970"));
        assert!(!unit.contains("replace"));
        assert!(!unit.contains("restart"));
    }
}
