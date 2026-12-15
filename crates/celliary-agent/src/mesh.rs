//! Read-only status of the private network used before OpenZiti is enabled.
//! The bootstrap mesh is independent of the journal's managed fast tunnels.
use crate::{Duty, DutyCtx, DutyOutcome, NodeHandle, Runner};
use async_trait::async_trait;
use celliary_core::{Role, ServerId, ServerInfo, ServerReport, ServerState};
use celliary_duty::DutyError;
use futures::{StreamExt, stream};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;
use tokio::time::timeout;

const DEVICE: &str = "wg-mesh";
const MAX_SAMPLE_MS: u64 = 45_000;
const MAX_HANDSHAKE_MS: u64 = 180_000;
const QUERY: &str = "mesh_sample";

#[derive(Clone, Default, Serialize, Deserialize)]
struct ObserverSample {
    at_ms: u64,
    interface: Interface,
    peers: BTreeMap<ServerId, Peer>,
}

#[derive(Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Interface {
    Up,
    Down,
    Absent,
    #[default]
    Unknown,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Peer {
    handshake_ms: Option<u64>,
    rx: Option<u64>,
    tx: Option<u64>,
}

#[derive(Default)]
pub(crate) struct Observer(RwLock<ObserverSample>);

fn address(value: &str) -> Option<IpAddr> {
    value
        .parse()
        .ok()
        .or_else(|| value.parse::<SocketAddr>().ok().map(|a| a.ip()))
}

// Join the three read-only wg outputs locally. Public keys are temporary join
// keys only. Never request a dump, which would include private key material.
fn peers(
    servers: &BTreeMap<IpAddr, ServerId>,
    allowed: &str,
    handshakes: &str,
    transfers: &str,
) -> BTreeMap<ServerId, Peer> {
    let mut data = BTreeMap::new();
    for line in handshakes.lines() {
        let mut fields = line.split_whitespace();
        if let (Some(key), Some(seconds)) = (fields.next(), fields.next()) {
            data.entry(key).or_insert_with(Peer::default).handshake_ms = seconds
                .parse::<u64>()
                .ok()
                .and_then(|n| n.checked_mul(1000));
        }
    }
    for line in transfers.lines() {
        let mut fields = line.split_whitespace();
        if let Some(key) = fields.next() {
            let peer = data.entry(key).or_default();
            peer.rx = fields.next().and_then(|n| n.parse().ok());
            peer.tx = fields.next().and_then(|n| n.parse().ok());
        }
    }
    let mut out = BTreeMap::new();
    for line in allowed.lines() {
        let mut fields = line.split_whitespace();
        let Some(key) = fields.next() else { continue };
        for field in fields {
            let Some((ip, prefix)) = field.trim_end_matches(',').split_once('/') else {
                continue;
            };
            let Ok(ip) = ip.parse::<IpAddr>() else {
                continue;
            };
            if prefix == if ip.is_ipv4() { "32" } else { "128" }
                && let Some(id) = servers.get(&ip)
            {
                out.insert(id.clone(), data.get(key).cloned().unwrap_or_default());
            }
        }
    }
    out
}

async fn sample(
    runner: &dyn Runner,
    servers: &BTreeMap<IpAddr, ServerId>,
) -> Option<ObserverSample> {
    let mut value = ObserverSample::default();
    if !tokio::fs::try_exists("/sys/class/net/wg-mesh").await.ok()? {
        value.interface = if tokio::fs::try_exists("/etc/wireguard/wg-mesh.conf")
            .await
            .ok()?
        {
            Interface::Down
        } else {
            Interface::Absent
        };
        return Some(value);
    }
    let flags = tokio::fs::read_to_string("/sys/class/net/wg-mesh/flags")
        .await
        .ok()?;
    if u32::from_str_radix(flags.trim().trim_start_matches("0x"), 16).ok()? & 1 == 0 {
        value.interface = Interface::Down;
        return Some(value);
    }
    let (allowed, handshakes, transfers) = tokio::join!(
        runner.exec("wg", &["show", DEVICE, "allowed-ips"]),
        runner.exec("wg", &["show", DEVICE, "latest-handshakes"]),
        runner.exec("wg", &["show", DEVICE, "transfer"])
    );
    value.peers = peers(servers, &allowed.ok()?, &handshakes.ok()?, &transfers.ok()?);
    value.interface = Interface::Up;
    Some(value)
}

fn fresh(time: u64, now: u64, limit: u64) -> bool {
    time != 0 && time <= now.saturating_add(5_000) && now.saturating_sub(time) <= limit
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Health {
    Healthy,
    Missing,
    Down,
    Never,
    Stale,
    Unknown,
}

#[derive(Serialize)]
struct End<'a> {
    server: &'a ServerId,
    status: Health,
    rtt_ms: Option<f64>,
    #[serde(flatten)]
    peer: Peer,
}

fn end<'a>(
    now: u64,
    me: &'a ServerId,
    other: &ServerId,
    sample: &ObserverSample,
    report: Option<&ServerReport>,
    mesh: bool,
) -> End<'a> {
    let rtt_ms = report
        .filter(|r| fresh(r.at_ms, now, MAX_SAMPLE_MS))
        .filter(|r| {
            r.seen
                .get(other)
                .is_some_and(|seen| fresh(*seen, now, MAX_SAMPLE_MS))
        })
        .and_then(|r| r.rtt_ms.get(other).copied())
        .filter(|v| v.is_finite() && *v >= 0.0);
    let entry = sample.peers.get(other);
    let status = match sample.interface {
        Interface::Unknown => Health::Unknown,
        Interface::Down => Health::Down,
        Interface::Absent if mesh => Health::Missing,
        Interface::Absent if rtt_ms.is_some() => Health::Healthy,
        Interface::Absent => Health::Unknown,
        Interface::Up if entry.is_none() => Health::Missing,
        Interface::Up => match entry.and_then(|e| e.handshake_ms) {
            None => Health::Unknown,
            Some(0) => Health::Never,
            Some(t) if fresh(t, now, MAX_HANDSHAKE_MS) => Health::Healthy,
            Some(_) => Health::Stale,
        },
    };
    End {
        server: me,
        status,
        rtt_ms,
        peer: entry.cloned().unwrap_or_default(),
    }
}

fn view(
    now: u64,
    cell: &str,
    mut samples: BTreeMap<ServerId, ObserverSample>,
    reports: &BTreeMap<ServerId, ServerReport>,
) -> Value {
    for s in samples.values_mut() {
        if !fresh(s.at_ms, now, MAX_SAMPLE_MS) {
            *s = ObserverSample::default();
        }
    }
    let mesh = samples
        .values()
        .any(|s| matches!(s.interface, Interface::Up | Interface::Down));
    let mut links = Vec::new();
    let mut servers = Vec::new();
    for (i, (a, left)) in samples.iter().enumerate() {
        servers.push(json!({"server":a, "interface":left.interface, "at_ms":left.at_ms}));
        for (b, right) in samples.iter().skip(i + 1) {
            links.push([
                end(now, a, b, left, reports.get(a), mesh),
                end(now, b, a, right, reports.get(b), mesh),
            ]);
        }
    }
    json!({"private_network":{
        "cell":cell, "wireguard":mesh, "servers":servers, "links":links,
        "at_ms":now, "handshake_limit_ms":MAX_HANDSHAKE_MS
    }})
}

impl Observer {
    async fn read(&self, node: &dyn NodeHandle, peer: &ServerId) -> Option<ObserverSample> {
        if *peer == node.server() {
            return Some(self.0.read().clone());
        }
        let bytes = timeout(
            Duration::from_secs(2),
            node.call(peer, "net", QUERY, vec![]),
        )
        .await
        .ok()?
        .ok()?;
        serde_json::from_slice(&bytes).ok()
    }
}

#[async_trait]
impl Duty for Observer {
    fn name(&self) -> &'static str {
        "net"
    }

    async fn tick(&self, ctx: &DutyCtx<'_>) -> DutyOutcome {
        let mut value = if ctx.node.simulated() {
            ObserverSample::default()
        } else {
            let servers = ctx
                .state
                .cell_servers(ctx.cell)
                .filter_map(|s| address(&s.address).map(|ip| (ip, s.id.clone())))
                .collect();
            timeout(
                Duration::from_secs(2),
                sample(ctx.node.runner().as_ref(), &servers),
            )
            .await
            .ok()
            .flatten()
            .unwrap_or_default()
        };
        value.at_ms = ctx.node.now_ms();
        *self.0.write() = value;
        DutyOutcome::default()
    }

    async fn handle(
        &self,
        node: &dyn NodeHandle,
        from: &ServerInfo,
        call: &str,
        _body: &[u8],
    ) -> Result<Vec<u8>, DutyError> {
        if call != QUERY {
            return Err(DutyError::NotFound(format!("net/{call}")));
        }
        if from.cell != node.cell() || !from.has(Role::Voter) || from.state != ServerState::Active {
            return Err(DutyError::Forbidden(
                "only an active voter in this cell can read the mesh".into(),
            ));
        }
        serde_json::to_vec(&*self.0.read()).map_err(|e| DutyError::Failed(e.to_string()))
    }

    async fn local(
        &self,
        node: &dyn NodeHandle,
        call: &str,
        _body: Value,
    ) -> Result<Value, DutyError> {
        if call != "status" {
            return Err(DutyError::BadRequest(
                "OpenZiti is disabled on this server".into(),
            ));
        }
        let cell = node.cell();
        let state = node.state();
        let members: Vec<_> = state
            .cell_servers(&cell)
            .map(|s| (s.id.clone(), s.state == ServerState::Active))
            .collect();
        let mut samples: BTreeMap<_, _> = members
            .iter()
            .map(|(id, _)| (id.clone(), ObserverSample::default()))
            .collect();
        let calls = stream::iter(members)
            .filter(|(_, active)| std::future::ready(*active))
            .map(|(id, _)| async move {
                let sample = self.read(node, &id).await.unwrap_or_default();
                (id, sample)
            })
            .buffer_unordered(12);
        // Bound the whole collection as well as each remote request. An
        // unavailable or older voter must never turn into a healthy zero.
        let _ = timeout(Duration::from_secs(3), async {
            futures::pin_mut!(calls);
            while let Some((id, sample)) = calls.next().await {
                samples.insert(id, sample);
            }
        })
        .await;
        Ok(view(node.now_ms(), cell.as_str(), samples, &node.reports()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use celliary_core::CellId;

    fn id(n: &str) -> ServerId {
        ServerId::new(n).unwrap()
    }

    #[test]
    fn only_matching_host_routes_leave_the_node() {
        let servers = BTreeMap::from([
            (address("10.2.0.1:7401").unwrap(), id("one")),
            (address("[fd00::2]:7401").unwrap(), id("two")),
            (address("10.2.0.3").unwrap(), id("three")),
        ]);
        let parsed = peers(
            &servers,
            "key1\t10.2.0.1/32, 192.0.2.1/32\nkey2\tfd00::2/128\nkey3\t10.2.0.3/24\nother\t10.2.0.4/32",
            "key2\t0\nother\t46\nkey1\t45\nkey3\t12",
            "key2\t3\t4\nkey1\t1234567890\t123\nother\t6\t1",
        );
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[&id("one")].handshake_ms, Some(45_000));
        assert_eq!(parsed[&id("one")].rx, Some(1234567890));
        assert_eq!(parsed[&id("two")].tx, Some(4));
        let wire = serde_json::to_string(&parsed).unwrap();
        for hidden in ["key1", "key2", "other", "10.2.", "fd00"] {
            assert!(!wire.contains(hidden));
        }
    }

    const NOW: u64 = 999_000;

    fn up(other: &str, handshake_ms: Option<u64>) -> ObserverSample {
        ObserverSample {
            at_ms: NOW,
            interface: Interface::Up,
            peers: BTreeMap::from([(
                id(other),
                Peer {
                    handshake_ms,
                    ..Default::default()
                },
            )]),
        }
    }

    #[test]
    fn distinguishes_both_ends_and_does_not_reuse_missing_reports() {
        let mut samples = BTreeMap::from([
            (id("one"), up("two", Some(NOW))),
            (id("two"), up("one", Some(NOW - 1_000))),
            (id("z"), ObserverSample::default()),
        ]);
        let v = view(NOW, "west", samples.clone(), &BTreeMap::new());
        let pairs = &v["private_network"]["links"];
        assert_eq!(pairs.as_array().unwrap().len(), 3);
        assert_eq!(pairs[0][0]["status"], "healthy");
        assert_eq!(pairs[0][1]["status"], "healthy");
        assert_eq!(pairs[1][0]["status"], "missing");
        assert_eq!(pairs[1][1]["status"], "unknown");
        samples.get_mut(&id("two")).unwrap().at_ms -= MAX_SAMPLE_MS + 1;
        let v = view(NOW, "west", samples, &BTreeMap::new());
        let right = &v["private_network"]["links"][0][1];
        assert_eq!(right["status"], "unknown");
        assert!(right["handshake_ms"].is_null());
    }

    #[test]
    fn down_stale_and_unreadable_are_distinct() {
        let a = id("one");
        let b = id("two");
        let health = |s: &ObserverSample| end(NOW, &a, &b, s, None, true).status;
        assert_eq!(
            health(&up("two", Some(NOW - MAX_HANDSHAKE_MS - 1))),
            Health::Stale
        );
        assert_eq!(health(&up("two", Some(NOW + 20_000))), Health::Stale);
        assert_eq!(health(&up("two", Some(0))), Health::Never);
        assert_eq!(health(&up("two", None)), Health::Unknown);
        let mut s = up("two", Some(NOW));
        s.interface = Interface::Down;
        assert_eq!(health(&s), Health::Down);
        s.interface = Interface::Unknown;
        assert_eq!(health(&s), Health::Unknown);
    }

    #[test]
    fn private_lan_needs_fresh_rtt_and_cannot_mask_a_missing_mesh() {
        let a = id("one");
        let b = id("two");
        let mut report = ServerReport::empty(a.clone(), CellId::new("west").unwrap(), NOW);
        let s = ObserverSample {
            at_ms: NOW,
            interface: Interface::Absent,
            ..Default::default()
        };
        report.rtt_ms.insert(b.clone(), 8.5);
        report.seen.insert(b.clone(), NOW);
        assert_eq!(
            end(NOW, &a, &b, &s, Some(&report), false).status,
            Health::Healthy
        );
        assert_eq!(
            end(NOW, &a, &b, &s, Some(&report), true).status,
            Health::Missing
        );
        report.seen.insert(b.clone(), NOW - MAX_SAMPLE_MS - 1);
        assert_eq!(
            end(NOW, &a, &b, &s, Some(&report), false).status,
            Health::Unknown
        );
        assert!(end(NOW, &a, &b, &s, Some(&report), false).rtt_ms.is_none());
    }
}
