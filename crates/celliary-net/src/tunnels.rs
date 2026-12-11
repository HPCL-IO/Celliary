use crate::advice::{PathClass, PathStats, TunnelAdvice, TunnelPolicy};
use crate::firewall::server_ip;
use crate::mgmt::LinkStat;
use crate::wireguard::{TunnelBook, TunnelSide, WG_KEEPALIVE_S, endpoint};
use celliary_core::{CellId, CombState, Role, ServerId, ServerReport, ServerState, tunnel_key};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::net::IpAddr;

pub const PINNED: &str = "pinned";
pub const HANDSHAKE_FRESH_S: u64 = 180;
const WINDOW_MS: u64 = 15 * 60_000;
const WINDOW_SAMPLES: usize = 600;
const AUTO: [PathClass; 3] = [PathClass::Etcd, PathClass::PostgresSync, PathClass::Iggy];

pub fn class_name(class: PathClass) -> &'static str {
    match class {
        PathClass::PostgresSync => "postgres_sync",
        PathClass::Etcd => "etcd",
        PathClass::Iggy => "iggy",
        PathClass::Media => "media",
    }
}

#[derive(Clone, Debug, Default)]
struct Window {
    samples: VecDeque<(u64, f64)>,
    total: u64,
}

impl Window {
    fn push(&mut self, at: u64, value: f64) {
        if !value.is_finite() || value < 0.0 {
            return;
        }
        self.samples.push_back((at, value));
        self.total += 1;
        let horizon = at.saturating_sub(WINDOW_MS);
        while self.samples.front().is_some_and(|(t, _)| *t < horizon) {
            self.samples.pop_front();
        }
        while self.samples.len() > WINDOW_SAMPLES {
            self.samples.pop_front();
        }
    }

    fn stats(&self) -> Option<PathStats> {
        if self.samples.is_empty() {
            return None;
        }
        let mut sorted: Vec<f64> = self.samples.iter().map(|(_, v)| *v).collect();
        sorted.sort_by(f64::total_cmp);
        let pick = |q: f64| {
            let rank = ((q * sorted.len() as f64).ceil() as usize).clamp(1, sorted.len());
            sorted[rank - 1]
        };
        Some(PathStats {
            p50_ms: pick(0.5),
            p95_ms: pick(0.95),
            samples: sorted.len() as u64,
        })
    }
}

fn pair(a: &ServerId, b: &ServerId) -> (ServerId, ServerId) {
    if a <= b {
        (a.clone(), b.clone())
    } else {
        (b.clone(), a.clone())
    }
}

#[derive(Clone, Debug, Default)]
pub struct PathBook {
    direct: BTreeMap<(ServerId, ServerId), Window>,
    ziti: BTreeMap<(ServerId, ServerId), Window>,
    seen: BTreeMap<ServerId, u64>,
}

impl PathBook {
    pub fn observe_reports(&mut self, reports: &BTreeMap<ServerId, ServerReport>) {
        for (server, report) in reports {
            if self.seen.get(server).is_some_and(|at| *at >= report.at_ms) {
                continue;
            }
            self.seen.insert(server.clone(), report.at_ms);
            for (peer, rtt) in &report.rtt_ms {
                if peer != server && reports.contains_key(peer) {
                    self.direct
                        .entry(pair(server, peer))
                        .or_default()
                        .push(report.at_ms, *rtt);
                }
            }
        }
    }

    pub fn observe_links(&mut self, links: &[LinkStat], at_ms: u64) {
        let server = |router: &str| {
            router
                .strip_prefix("router.")
                .and_then(|s| ServerId::new(s).ok())
        };
        for link in links {
            if let (Some(a), Some(b), Some(ms)) =
                (server(&link.a), server(&link.b), link.latency_ms)
                && a != b
            {
                self.ziti.entry(pair(&a, &b)).or_default().push(at_ms, ms);
            }
        }
    }

    pub fn stats(&self, a: &ServerId, b: &ServerId) -> (Option<PathStats>, Option<PathStats>) {
        let key = pair(a, b);
        (
            self.ziti.get(&key).and_then(Window::stats),
            self.direct.get(&key).and_then(Window::stats),
        )
    }
}

pub fn classes_in_use(state: &CombState, cell: &CellId) -> BTreeSet<PathClass> {
    let mut out = BTreeSet::from([PathClass::Etcd]);
    for apps in state.apps.values() {
        for info in apps.values() {
            let Ok(m) = celliary_manifest::parse(&info.manifest) else {
                continue;
            };
            let here = m.app.cells.contains(cell)
                || m.components
                    .values()
                    .any(|c| c.scale.as_ref().is_some_and(|s| s.cells.contains(cell)));
            if !here {
                continue;
            }
            if !m.databases.is_empty() {
                out.insert(PathClass::PostgresSync);
            }
            if !m.queues.is_empty() {
                out.insert(PathClass::Iggy);
            }
        }
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunnelDecision {
    pub a: ServerId,
    pub b: ServerId,
    pub classes: BTreeSet<String>,
}

fn voters(state: &CombState, cell: &CellId) -> Vec<ServerId> {
    state
        .cell_servers(cell)
        .filter(|s| s.has(Role::Voter) && s.state == ServerState::Active && s.wg_public.is_some())
        .map(|s| s.id.clone())
        .collect()
}

pub fn decide(
    state: &CombState,
    cell: &CellId,
    book: &PathBook,
    policy: &TunnelPolicy,
) -> Vec<TunnelDecision> {
    let in_use = classes_in_use(state, cell);
    let voters = voters(state, cell);
    let mut out = Vec::new();
    for (i, a) in voters.iter().enumerate() {
        for b in &voters[i + 1..] {
            let current = state
                .tunnels
                .get(&tunnel_key(a, b))
                .map(|t| t.classes.clone())
                .unwrap_or_default();
            if current.contains(PINNED) {
                continue;
            }
            let (ziti, direct) = book.stats(a, b);
            let mut next = current.clone();
            for class in AUTO {
                let name = class_name(class).to_string();
                if !in_use.contains(&class) {
                    next.remove(&name);
                    continue;
                }
                let advice = match (&ziti, &direct) {
                    (Some(z), Some(d)) => policy.advise(class, z, d, current.contains(&name)),
                    _ => TunnelAdvice::Measure,
                };
                match advice {
                    TunnelAdvice::Direct { .. } => {
                        next.insert(name);
                    }
                    TunnelAdvice::Ziti { .. } => {
                        next.remove(&name);
                    }
                    TunnelAdvice::Measure => {}
                }
            }
            if next != current {
                out.push(TunnelDecision {
                    a: a.clone(),
                    b: b.clone(),
                    classes: next,
                });
            }
        }
    }
    for t in state.tunnels.values() {
        let gone = |s: &ServerId| {
            state
                .servers
                .get(s)
                .is_none_or(|i| i.state == ServerState::Removed)
        };
        let ours = [&t.a, &t.b]
            .iter()
            .any(|s| state.servers.get(*s).is_some_and(|i| &i.cell == cell));
        if ours && (gone(&t.a) || gone(&t.b)) {
            out.push(TunnelDecision {
                a: t.a.clone(),
                b: t.b.clone(),
                classes: BTreeSet::new(),
            });
        }
    }
    out
}

pub fn tunnel_book(state: &CombState) -> TunnelBook {
    let pairs = state.tunnels.values().filter(|t| {
        [&t.a, &t.b].iter().all(|s| {
            state
                .servers
                .get(*s)
                .is_some_and(|i| i.state != ServerState::Removed && i.wg_public.is_some())
        })
    });
    TunnelBook::build(pairs.map(|t| (t.a.clone(), t.b.clone()))).unwrap_or_default()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WantedTunnel {
    pub side: TunnelSide,
    pub peer_public: String,
    pub peer_ip: IpAddr,
    pub classes: BTreeSet<String>,
}

pub fn wanted_tunnels(state: &CombState, me: &ServerId) -> Vec<WantedTunnel> {
    let book = tunnel_book(state);
    book.sides(me)
        .into_iter()
        .filter_map(|side| {
            let peer = state.servers.get(&side.peer)?;
            let classes = state
                .tunnels
                .get(&tunnel_key(me, &side.peer))?
                .classes
                .clone();
            Some(WantedTunnel {
                peer_public: peer.wg_public.clone()?,
                peer_ip: server_ip(peer).ok()?,
                classes,
                side,
            })
        })
        .collect()
}

pub fn tunnel_address(state: &CombState, from: &ServerId, to: &ServerId) -> Option<IpAddr> {
    let book = tunnel_book(state);
    let tunnel = book.get(from, to)?;
    let side = tunnel.side(from).ok()?;
    Some(IpAddr::V4(side.peer_address))
}

fn args(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

pub fn up_commands(t: &WantedTunnel, key_file: &str, exists: bool) -> Vec<(String, Vec<String>)> {
    carrying_commands(t, key_file, exists, false)
}

pub fn carrying_commands(
    t: &WantedTunnel,
    key_file: &str,
    exists: bool,
    carry: bool,
) -> Vec<(String, Vec<String>)> {
    let dev = t.side.interface();
    let mut allowed = format!("{}/32", t.side.peer_address);
    if carry {
        allowed.push_str(&format!(",{}", host_prefix(t.peer_ip)));
    }
    let mut out = Vec::new();
    if !exists {
        out.push((
            "ip".into(),
            args(&["link", "add", "dev", &dev, "type", "wireguard"]),
        ));
    }
    let endpoint = endpoint(&t.peer_ip.to_string(), t.side.peer_port)
        .unwrap_or_else(|_| format!("{}:{}", t.peer_ip, t.side.peer_port));
    out.push((
        "wg".into(),
        args(&[
            "set",
            &dev,
            "listen-port",
            &t.side.port.to_string(),
            "private-key",
            key_file,
            "peer",
            &t.peer_public,
            "endpoint",
            &endpoint,
            "allowed-ips",
            &allowed,
            "persistent-keepalive",
            &WG_KEEPALIVE_S.to_string(),
        ]),
    ));
    out.push((
        "ip".into(),
        args(&[
            "address",
            "replace",
            &format!("{}/32", t.side.address),
            "peer",
            &format!("{}/32", t.side.peer_address),
            "dev",
            &dev,
        ]),
    ));
    out.push(("ip".into(), args(&["link", "set", "up", "dev", &dev])));
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PortRange {
    pub low: u16,
    pub high: u16,
}

impl PortRange {
    pub fn new(a: u16, b: u16) -> Self {
        Self {
            low: a.min(b),
            high: a.max(b),
        }
    }

    pub fn text(&self) -> String {
        if self.low == self.high {
            self.low.to_string()
        } else {
            format!("{}-{}", self.low, self.high)
        }
    }
}

pub const CLASS_RULE_PRIORITY: u32 = 7700;
pub const CLASS_TABLE_BASE: u32 = 77_000;

pub fn default_class_ports() -> BTreeMap<String, Vec<PortRange>> {
    BTreeMap::from([
        ("etcd".to_string(), vec![PortRange::new(2379, 2380)]),
        (
            "postgres_sync".to_string(),
            vec![PortRange::new(15_000, 15_999)],
        ),
        ("iggy".to_string(), vec![PortRange::new(16_000, 17_499)]),
    ])
}

pub fn carried_ranges(
    t: &WantedTunnel,
    ports: &BTreeMap<String, Vec<PortRange>>,
) -> Vec<PortRange> {
    let mut out: Vec<PortRange> = t
        .classes
        .iter()
        .filter_map(|c| ports.get(c))
        .flatten()
        .copied()
        .collect();
    out.sort();
    out.dedup();
    out
}

pub fn class_table(side: &TunnelSide) -> u32 {
    CLASS_TABLE_BASE + u32::from(side.slot)
}

fn host_prefix(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(v4) => format!("{v4}/32"),
        IpAddr::V6(v6) => format!("{v6}/128"),
    }
}

fn family(ip: IpAddr) -> &'static str {
    if ip.is_ipv4() { "-4" } else { "-6" }
}

pub fn class_route_commands(
    t: &WantedTunnel,
    me: IpAddr,
    ranges: &[PortRange],
) -> Vec<(String, Vec<String>)> {
    if ranges.is_empty() || me.is_ipv4() != t.peer_ip.is_ipv4() {
        return Vec::new();
    }
    let dev = t.side.interface();
    let fam = family(t.peer_ip);
    let table = class_table(&t.side).to_string();
    let peer = host_prefix(t.peer_ip);
    let mut out = vec![
        (
            "ip".to_string(),
            args(&[fam, "route", "flush", "table", &table]),
        ),
        (
            "ip".to_string(),
            args(&[
                fam,
                "route",
                "replace",
                &peer,
                "dev",
                &dev,
                "src",
                &me.to_string(),
                "table",
                &table,
            ]),
        ),
    ];
    let priority = CLASS_RULE_PRIORITY.to_string();
    for range in ranges {
        for direction in ["dport", "sport"] {
            out.push((
                "ip".to_string(),
                args(&[
                    fam,
                    "rule",
                    "add",
                    "priority",
                    &priority,
                    "to",
                    &peer,
                    "ipproto",
                    "tcp",
                    direction,
                    &range.text(),
                    "table",
                    &table,
                ]),
            ));
        }
    }
    if t.peer_ip.is_ipv4() {
        out.push((
            "sysctl".to_string(),
            args(&["-w", &format!("net.ipv4.conf.{dev}.rp_filter=2")]),
        ));
    }
    out
}

pub fn clear_rule_command(v6: bool) -> (String, Vec<String>) {
    let fam = if v6 { "-6" } else { "-4" };
    (
        "ip".into(),
        args(&[
            fam,
            "rule",
            "del",
            "priority",
            &CLASS_RULE_PRIORITY.to_string(),
        ]),
    )
}

pub fn down_command(dev: &str) -> (String, Vec<String>) {
    ("ip".into(), args(&["link", "del", "dev", dev]))
}

pub fn parse_interfaces(ip_link: &str) -> BTreeSet<String> {
    ip_link
        .lines()
        .filter_map(|l| l.split(':').nth(1))
        .map(|n| n.trim().split('@').next().unwrap_or_default().to_string())
        .filter(|n| n.starts_with("cwg"))
        .collect()
}

pub fn parse_handshakes(text: &str) -> BTreeMap<String, u64> {
    text.lines()
        .filter_map(|l| {
            let mut parts = l.split_whitespace();
            let key = parts.next()?.to_string();
            let at = parts.next()?.parse().ok()?;
            Some((key, at))
        })
        .collect()
}

pub fn stale_peers(peers: &str, wanted: &str) -> Vec<String> {
    peers
        .split_whitespace()
        .filter(|p| *p != wanted)
        .map(String::from)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::WgKeyPair;
    use celliary_core::fixture::Fixture;
    use celliary_core::{Action, AppId, Author, LevelId, LevelKind};

    fn s(id: &str) -> ServerId {
        ServerId::new(id).unwrap()
    }

    fn comb(with_db: bool) -> (Fixture, Vec<ServerId>) {
        let mut f = Fixture::new("acme");
        let mad = f.standard_cell("mad", "eu", "Madrid", 40.4, -3.7);
        f.standard_cell("lis", "eu", "Lisbon", 38.7, -9.1);
        let all: Vec<ServerId> = f.keys.keys().cloned().collect();
        for server in all {
            let key = WgKeyPair::generate();
            f.write(
                &server,
                Author::Node(server.clone()),
                Action::WgKeySet {
                    server: server.clone(),
                    public_key: key.public_key,
                },
            );
        }
        if with_db {
            f.root_write(Action::LevelCreate {
                level: LevelId::new("prod").unwrap(),
                name: "Production".into(),
                kind: LevelKind::Production,
                priority: 0,
                servers: None,
                domain_prefix: None,
                resource_share: 100,
            });
            f.write(
                &mad[0],
                Author::Admin(celliary_core::AdminId::new("owner").unwrap()),
                Action::AppDeploy {
                    level: LevelId::new("prod").unwrap(),
                    app: AppId::new("crm").unwrap(),
                    manifest: "[app]\nname = \"crm\"\ncells = [\"mad\"]\n\n[component.web]\nimage = \"x@sha256:1\"\nports = { http = 8080 }\n\n[database.main]\nkind = \"postgresql\"\n".into(),
                    version: "1".into(),
                },
            );
        }
        (f, mad)
    }

    #[test]
    fn a_tunnel_carries_the_ports_of_its_classes_between_the_plain_addresses() {
        let (mut f, mad) = comb(false);
        f.write(
            &mad[0],
            Author::Admin(celliary_core::AdminId::new("owner").unwrap()),
            Action::TunnelSet {
                a: mad[0].clone(),
                b: mad[1].clone(),
                classes: BTreeSet::from(["etcd".to_string(), "media".to_string()]),
            },
        );
        let state = f.state();
        let t = wanted_tunnels(&state, &mad[0]).remove(0);
        let ports = default_class_ports();
        assert_eq!(carried_ranges(&t, &ports), vec![PortRange::new(2380, 2379)]);
        let up = carrying_commands(&t, "/k", true, true);
        let wg = &up[0].1;
        let allowed = wg.iter().position(|a| a == "allowed-ips").unwrap();
        assert_eq!(
            wg[allowed + 1],
            format!("{}/32,{}/32", t.side.peer_address, t.peer_ip)
        );
        let me = crate::firewall::server_ip(&state.servers[&mad[0]]).unwrap();
        let table = class_table(&t.side).to_string();
        let cmds: Vec<String> = class_route_commands(&t, me, &carried_ranges(&t, &ports))
            .into_iter()
            .map(|(p, a)| format!("{p} {}", a.join(" ")))
            .collect();
        let dev = t.side.interface();
        assert_eq!(
            cmds,
            vec![
                format!("ip -4 route flush table {table}"),
                format!(
                    "ip -4 route replace {}/32 dev {dev} src {me} table {table}",
                    t.peer_ip
                ),
                format!(
                    "ip -4 rule add priority 7700 to {}/32 ipproto tcp dport 2379-2380 table {table}",
                    t.peer_ip
                ),
                format!(
                    "ip -4 rule add priority 7700 to {}/32 ipproto tcp sport 2379-2380 table {table}",
                    t.peer_ip
                ),
                format!("sysctl -w net.ipv4.conf.{dev}.rp_filter=2"),
            ]
        );
        let back = wanted_tunnels(&state, &mad[1]).remove(0);
        let them = crate::firewall::server_ip(&state.servers[&mad[1]]).unwrap();
        assert_eq!(class_table(&back.side), class_table(&t.side));
        assert!(
            class_route_commands(&back, them, &carried_ranges(&back, &ports))[1]
                .1
                .contains(&format!("{me}/32"))
        );
        let mut media = t.clone();
        media.classes = BTreeSet::from(["media".to_string()]);
        assert!(carried_ranges(&media, &ports).is_empty());
        assert!(class_route_commands(&media, me, &[]).is_empty());
        assert!(
            class_route_commands(&t, "2001:db8::1".parse().unwrap(), &[PortRange::new(1, 2)])
                .is_empty()
        );
        assert_eq!(
            clear_rule_command(false).1.join(" "),
            "-4 rule del priority 7700"
        );
        assert_eq!(PortRange::new(5, 5).text(), "5");
    }

    fn report(server: &str, at: u64, rtts: &[(&str, f64)]) -> (ServerId, ServerReport) {
        let mut r = ServerReport::empty(s(server), CellId::new("mad").unwrap(), at);
        for (peer, rtt) in rtts {
            r.rtt_ms.insert(s(peer), *rtt);
        }
        (s(server), r)
    }

    fn feed(book: &mut PathBook, from: u64, minutes: u64, direct: f64, ziti: f64) {
        for i in from * 6..(from + minutes) * 6 {
            let at = 1_000 + i * 10_000;
            let reports = BTreeMap::from([
                report("mad-a-1", at, &[("mad-b-1", direct), ("mad-c-1", direct)]),
                report("mad-b-1", at, &[("mad-a-1", direct), ("mad-c-1", direct)]),
                report("mad-c-1", at, &[]),
            ]);
            book.observe_reports(&reports);
            book.observe_reports(&reports);
            let link = |a: &str, b: &str| LinkStat {
                a: format!("router.{a}"),
                b: format!("router.{b}"),
                latency_ms: Some(ziti),
                state: "Connected".into(),
            };
            book.observe_links(
                &[
                    link("mad-a-1", "mad-b-1"),
                    link("mad-b-1", "mad-c-1"),
                    link("mad-a-1", "mad-c-1"),
                ],
                at,
            );
        }
    }

    #[test]
    fn windows_count_each_report_once() {
        let mut book = PathBook::default();
        feed(&mut book, 0, 2, 1.0, 3.0);
        let (ziti, direct) = book.stats(&s("mad-b-1"), &s("mad-a-1"));
        assert_eq!(direct.unwrap().samples, 24);
        assert_eq!(ziti.unwrap().samples, 12);
        assert_eq!(ziti.unwrap().p95_ms, 3.0);
    }

    #[test]
    fn slow_overlay_paths_get_tunnels_for_the_classes_in_use() {
        let (f, _) = comb(true);
        let state = f.state();
        let cell = CellId::new("mad").unwrap();
        assert_eq!(
            classes_in_use(&state, &cell),
            BTreeSet::from([PathClass::PostgresSync, PathClass::Etcd])
        );
        assert_eq!(
            classes_in_use(&state, &CellId::new("lis").unwrap()),
            BTreeSet::from([PathClass::Etcd])
        );
        let mut book = PathBook::default();
        let policy = TunnelPolicy::default();
        feed(&mut book, 0, 5, 1.0, 3.0);
        assert!(decide(&state, &cell, &book, &policy).is_empty());
        feed(&mut book, 5, 6, 1.0, 3.0);
        let decided = decide(&state, &cell, &book, &policy);
        assert_eq!(decided.len(), 3);
        assert!(decided.iter().all(
            |d| d.classes == BTreeSet::from(["etcd".to_string(), "postgres_sync".to_string()])
        ));
        let mut fast = PathBook::default();
        feed(&mut fast, 0, 11, 1.0, 1.05);
        assert!(decide(&state, &cell, &fast, &policy).is_empty());
    }

    #[test]
    fn open_tunnels_close_when_the_overlay_catches_up_but_pins_and_manual_classes_stay() {
        let (mut f, mad) = comb(false);
        let owner = Author::Admin(celliary_core::AdminId::new("owner").unwrap());
        f.write(
            &mad[0],
            owner.clone(),
            Action::TunnelSet {
                a: s("mad-a-1"),
                b: s("mad-b-1"),
                classes: BTreeSet::from(["etcd".into(), "media".into()]),
            },
        );
        f.write(
            &mad[0],
            owner,
            Action::TunnelSet {
                a: s("mad-a-1"),
                b: s("mad-c-1"),
                classes: BTreeSet::from(["etcd".into(), PINNED.into()]),
            },
        );
        let state = f.state();
        let mut book = PathBook::default();
        feed(&mut book, 0, 11, 1.0, 1.0);
        let decided = decide(
            &state,
            &CellId::new("mad").unwrap(),
            &book,
            &TunnelPolicy::default(),
        );
        assert_eq!(
            decided,
            [TunnelDecision {
                a: s("mad-a-1"),
                b: s("mad-b-1"),
                classes: BTreeSet::from(["media".into()]),
            }]
        );
    }

    #[test]
    fn tunnels_with_a_removed_end_are_dropped() {
        let (mut f, mad) = comb(false);
        f.write(
            &mad[0],
            Author::Admin(celliary_core::AdminId::new("owner").unwrap()),
            Action::TunnelSet {
                a: s("mad-a-1"),
                b: s("mad-b-2"),
                classes: BTreeSet::from(["media".into()]),
            },
        );
        let mut state = f.state();
        state.servers.get_mut(&s("mad-b-2")).unwrap().state = ServerState::Removed;
        let decided = decide(
            &state,
            &CellId::new("mad").unwrap(),
            &PathBook::default(),
            &TunnelPolicy::default(),
        );
        assert_eq!(decided.len(), 1);
        assert!(decided[0].classes.is_empty());
        assert!(wanted_tunnels(&state, &s("mad-a-1")).is_empty());
    }

    #[test]
    fn both_ends_agree_on_the_tunnel_and_its_commands() {
        let (mut f, mad) = comb(false);
        f.write(
            &mad[0],
            Author::Admin(celliary_core::AdminId::new("owner").unwrap()),
            Action::TunnelSet {
                a: s("mad-b-1"),
                b: s("mad-a-1"),
                classes: BTreeSet::from(["etcd".into()]),
            },
        );
        let state = f.state();
        let a = wanted_tunnels(&state, &s("mad-a-1"));
        let b = wanted_tunnels(&state, &s("mad-b-1"));
        assert_eq!((a.len(), b.len()), (1, 1));
        assert_eq!(a[0].side.address, b[0].side.peer_address);
        assert_eq!(a[0].side.port, b[0].side.peer_port);
        assert_eq!(
            a[0].peer_public,
            state.servers[&s("mad-b-1")].wg_public.clone().unwrap()
        );
        assert_eq!(
            tunnel_address(&state, &s("mad-a-1"), &s("mad-b-1")),
            Some(IpAddr::V4(b[0].side.address))
        );
        let cmds = up_commands(&a[0], "/var/lib/celliary/net/wg.key", false);
        let dev = a[0].side.interface();
        assert_eq!(
            cmds[0],
            (
                "ip".into(),
                args(&["link", "add", "dev", &dev, "type", "wireguard"])
            )
        );
        assert_eq!(cmds[1].0, "wg");
        assert!(cmds[1].1.contains(&"private-key".to_string()));
        assert!(cmds[1].1.contains(&format!(
            "{}:{}",
            state.servers[&s("mad-b-1")].address,
            a[0].side.peer_port
        )));
        assert_eq!(cmds.len(), 4);
        assert_eq!(up_commands(&a[0], "/k", true).len(), 3);
        assert_eq!(
            down_command("cwg7").1,
            args(&["link", "del", "dev", "cwg7"])
        );
    }

    #[test]
    fn parses_tool_output() {
        let ip = "5: cwg123: <POINTOPOINT,NOARP,UP,LOWER_UP> mtu 1420 qdisc noqueue state UNKNOWN mode DEFAULT\n    link/none \n7: wg0: <POINTOPOINT> mtu 1420\n9: cwg9@NONE: <POINTOPOINT>\n";
        assert_eq!(
            parse_interfaces(ip),
            BTreeSet::from(["cwg123".to_string(), "cwg9".to_string()])
        );
        let hs = parse_handshakes("abc=\t1765000000\nxyz=\t0\n");
        assert_eq!(hs["abc="], 1_765_000_000);
        assert_eq!(hs["xyz="], 0);
        assert_eq!(stale_peers("a= b=\n", "a="), ["b="]);
    }
}
