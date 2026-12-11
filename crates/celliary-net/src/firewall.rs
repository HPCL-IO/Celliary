use crate::{NetError, TunnelSide};
use celliary_core::{
    CellId, CombState, PortRule, PortTarget, Proto, Role, ServerId, ServerInfo, ServerState,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt::Display;
use std::net::{IpAddr, SocketAddr};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InternalPorts {
    pub etcd_client: u16,
    pub etcd_peer: u16,
    pub ziti_edge: u16,
    pub ziti_link: u16,
    pub ziti_ctrl: u16,
    pub agent: u16,
    pub ssh: u16,
    pub envoy: (u16, u16),
}

pub const DEFAULT_AGENT_PORT: u16 = 7401;
pub const ENVOY_LISTEN_PORTS: (u16, u16) = (30_000, 39_999);

impl Default for InternalPorts {
    fn default() -> Self {
        Self {
            etcd_client: 2379,
            etcd_peer: 2380,
            ziti_edge: 3022,
            ziti_link: 10080,
            ziti_ctrl: 1280,
            agent: DEFAULT_AGENT_PORT,
            ssh: 22,
            envoy: ENVOY_LISTEN_PORTS,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PublicListener {
    pub port: u16,
    pub proto: Proto,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FirewallTunnel {
    pub side: TunnelSide,
    pub peer_ip: IpAddr,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FirewallInput {
    pub server: ServerId,
    pub cell: CellId,
    pub roles: BTreeSet<Role>,
    pub cell_peers: BTreeSet<IpAddr>,
    pub face_peers: BTreeSet<IpAddr>,
    pub comb_peers: BTreeSet<IpAddr>,
    pub overlay: bool,
    #[serde(default)]
    pub controller: bool,
    pub ports: InternalPorts,
    pub tunnels: Vec<FirewallTunnel>,
    pub public: Vec<PublicListener>,
    pub rules: Vec<PortRule>,
    #[serde(default)]
    pub voter_peers: BTreeSet<IpAddr>,
    #[serde(default)]
    pub openings: Vec<celliary_duty::Opening>,
    #[serde(default)]
    pub bootstrap_peers: BTreeSet<IpAddr>,
}

impl FirewallInput {
    pub fn from_comb(comb: &CombState, server: &ServerId) -> Result<Self, NetError> {
        let me = comb
            .servers
            .get(server)
            .filter(|s| s.state != ServerState::Removed)
            .ok_or_else(|| NetError::UnknownServer(server.clone()))?;
        let cell_peers = comb
            .cell_servers(&me.cell)
            .filter(|s| s.id != me.id)
            .map(server_ip)
            .collect::<Result<_, _>>()?;
        let voter_peers = comb
            .cell_servers(&me.cell)
            .filter(|s| s.id != me.id && s.has(Role::Voter) && s.state != ServerState::Removed)
            .map(server_ip)
            .collect::<Result<_, _>>()?;
        let comb_peers = comb
            .servers
            .values()
            .filter(|s| s.id != me.id && s.state != ServerState::Removed)
            .map(server_ip)
            .collect::<Result<_, _>>()?;
        let bootstrap_peers = comb
            .servers
            .values()
            .filter(|s| s.id != me.id && s.state != ServerState::Removed)
            .filter(|s| !crate::overlay::ready(s))
            .map(server_ip)
            .collect::<Result<_, _>>()?;
        let agent = me
            .address
            .trim()
            .parse::<SocketAddr>()
            .map(|a| a.port())
            .unwrap_or(DEFAULT_AGENT_PORT);
        Ok(Self {
            server: me.id.clone(),
            cell: me.cell.clone(),
            roles: me.roles.clone(),
            cell_peers,
            face_peers: BTreeSet::new(),
            comb_peers,
            overlay: crate::overlay::ready(me),
            controller: crate::cluster::is_controller(comb, &me.id),
            ports: InternalPorts {
                agent,
                ..InternalPorts::default()
            },
            tunnels: crate::tunnels::wanted_tunnels(comb, &me.id)
                .into_iter()
                .map(|t| FirewallTunnel {
                    side: t.side,
                    peer_ip: t.peer_ip,
                })
                .collect(),
            public: Vec::new(),
            rules: comb.ports.values().cloned().collect(),
            voter_peers,
            openings: Vec::new(),
            bootstrap_peers,
        })
    }

    pub fn add_face_cells<'a>(
        &mut self,
        comb: &CombState,
        cells: impl IntoIterator<Item = &'a CellId>,
    ) -> Result<(), NetError> {
        for cell in cells {
            for server in comb.cell_servers(cell) {
                self.face_peers.insert(server_ip(server)?);
            }
        }
        Ok(())
    }

    fn opens(&self, rule: &PortRule, now_ms: u64) -> bool {
        let live = rule.until_ms.is_none_or(|until| until > now_ms);
        let aimed = match &rule.target {
            PortTarget::Server { server } => server == &self.server,
            PortTarget::Cell { cell } => cell == &self.cell,
            PortTarget::Role { cell, role } => cell == &self.cell && self.roles.contains(role),
        };
        live && aimed
    }
}

pub fn server_ip(server: &ServerInfo) -> Result<IpAddr, NetError> {
    let address = server.address.trim();
    address
        .parse::<IpAddr>()
        .or_else(|_| address.parse::<SocketAddr>().map(|s| s.ip()))
        .map_err(|_| NetError::NotAnIp {
            server: server.id.clone(),
            address: server.address.clone(),
        })
}

pub fn nft_ruleset(input: &FirewallInput, now_ms: u64) -> String {
    let mut rules: Vec<String> = [
        "ct state established,related accept",
        "ct state invalid drop",
        "iif \"lo\" accept",
        "icmp type { destination-unreachable, time-exceeded, parameter-problem } accept",
        "icmp type echo-request limit rate 20/second accept",
        "icmpv6 type { destination-unreachable, packet-too-big, time-exceeded, parameter-problem, \
         nd-router-advert, nd-neighbor-solicit, nd-neighbor-advert } accept",
        "icmpv6 type echo-request limit rate 20/second accept",
    ]
    .map(String::from)
    .into();
    let p = input.ports;
    from_peers(
        &mut rules,
        &input.cell_peers,
        &BTreeSet::from([p.etcd_client, p.etcd_peer, p.ziti_edge, p.ziti_link]),
    );
    from_peers(
        &mut rules,
        &input.face_peers,
        &BTreeSet::from([p.ziti_link]),
    );
    let mut overlay = BTreeSet::from([p.ziti_link]);
    if input.controller {
        overlay.insert(p.ziti_ctrl);
    }
    from_peers(&mut rules, &input.comb_peers, &overlay);
    for (fam, list) in by_family(&input.cell_peers) {
        rules.push(format!(
            "{fam} saddr {} tcp dport {}-{} accept",
            set(&list),
            p.envoy.0,
            p.envoy.1
        ));
    }
    if input.overlay {
        for (fam, list) in by_family(&input.bootstrap_peers) {
            rules.push(format!(
                "{fam} saddr {} tcp dport {} accept comment \"servers not on OpenZiti yet\"",
                set(&list),
                p.agent
            ));
        }
    } else {
        from_peers(&mut rules, &input.comb_peers, &BTreeSet::from([p.agent]));
        rules.push(format!(
            "tcp dport {} accept comment \"ssh until the server talks over OpenZiti\"",
            p.ssh
        ));
    }
    let mut tunnels: Vec<&FirewallTunnel> = input.tunnels.iter().collect();
    tunnels.sort_by_key(|t| (t.side.slot, t.side.port, t.peer_ip));
    tunnels.dedup();
    for t in tunnels {
        rules.push(format!(
            "{} saddr {} udp dport {} accept",
            family(&t.peer_ip),
            t.peer_ip,
            t.side.port
        ));
        rules.push(format!(
            "iifname \"{}\" ip saddr {} accept",
            t.side.interface(),
            t.side.peer_address
        ));
        rules.push(format!(
            "iifname \"{}\" {} saddr {} accept",
            t.side.interface(),
            family(&t.peer_ip),
            t.peer_ip
        ));
    }
    if input.roles.contains(&Role::Entry) {
        let mut tcp = BTreeSet::from([80, 443, p.ziti_edge]);
        if input.controller {
            tcp.insert(p.ziti_ctrl);
        }
        let mut udp = BTreeSet::new();
        for listener in &input.public {
            match listener.proto {
                Proto::Tcp => tcp.insert(listener.port),
                Proto::Udp => udp.insert(listener.port),
            };
        }
        rules.push(format!("tcp dport {} accept", ports(&tcp)));
        if !udp.is_empty() {
            rules.push(format!("udp dport {} accept", ports(&udp)));
        }
    }
    let mut openings: Vec<&celliary_duty::Opening> = input.openings.iter().collect();
    openings.sort_by(|a, b| {
        (a.from, proto(a.proto), a.low, a.high).cmp(&(b.from, proto(b.proto), b.low, b.high))
    });
    openings.dedup_by(|a, b| {
        a.from == b.from && a.proto == b.proto && a.low == b.low && a.high == b.high
    });
    for o in openings {
        let rule = format!(
            "{} dport {} accept comment \"{}\"",
            proto(o.proto),
            o.ports(),
            o.note.replace('"', "'")
        );
        let peers = match o.from {
            celliary_duty::OpenFrom::Voters => &input.voter_peers,
            celliary_duty::OpenFrom::Cell => &input.cell_peers,
            celliary_duty::OpenFrom::Comb => &input.comb_peers,
            celliary_duty::OpenFrom::Containers => {
                rules.push(format!("iifname \"podman*\" {rule}"));
                continue;
            }
            celliary_duty::OpenFrom::Internet => {
                rules.push(rule);
                continue;
            }
        };
        for (fam, list) in by_family(peers) {
            rules.push(format!("{fam} saddr {} {rule}", set(&list)));
        }
    }
    let mut opened: Vec<&PortRule> = input
        .rules
        .iter()
        .filter(|r| input.opens(r, now_ms))
        .collect();
    opened.sort_by(|a, b| (a.port, proto(a.proto), &a.id).cmp(&(b.port, proto(b.proto), &b.id)));
    for rule in opened {
        rules.push(format!(
            "{} dport {} accept comment \"port-rule {}\"",
            proto(rule.proto),
            rule.port,
            rule.id
        ));
    }
    let body: String = rules.iter().map(|r| format!("\t\t{r}\n")).collect();
    format!(
        "table inet celliary\ndelete table inet celliary\n\ntable inet celliary {{\n\tchain input {{\n\
         \t\ttype filter hook input priority filter; policy drop;\n{body}\t}}\n}}\n"
    )
}

fn by_family(peers: &BTreeSet<IpAddr>) -> Vec<(&'static str, Vec<IpAddr>)> {
    let (v4, v6): (Vec<IpAddr>, Vec<IpAddr>) = peers.iter().partition(|a| a.is_ipv4());
    [("ip", v4), ("ip6", v6)]
        .into_iter()
        .filter(|(_, l)| !l.is_empty())
        .collect()
}

fn from_peers(rules: &mut Vec<String>, peers: &BTreeSet<IpAddr>, tcp: &BTreeSet<u16>) {
    for (fam, list) in by_family(peers) {
        rules.push(format!(
            "{fam} saddr {} tcp dport {} accept",
            set(&list),
            ports(tcp)
        ));
    }
}

fn family(ip: &IpAddr) -> &'static str {
    if ip.is_ipv4() { "ip" } else { "ip6" }
}

fn proto(p: Proto) -> &'static str {
    match p {
        Proto::Tcp => "tcp",
        Proto::Udp => "udp",
    }
}

fn ports(ports: &BTreeSet<u16>) -> String {
    let mut runs: Vec<(u16, u16)> = Vec::new();
    for &port in ports {
        match runs.last_mut() {
            Some((_, end)) if end.checked_add(1) == Some(port) => *end = port,
            _ => runs.push((port, port)),
        }
    }
    let items: Vec<String> = runs
        .into_iter()
        .map(|(a, b)| {
            if a == b {
                a.to_string()
            } else {
                format!("{a}-{b}")
            }
        })
        .collect();
    set(&items)
}

fn set<T: Display>(items: &[T]) -> String {
    match items {
        [one] => one.to_string(),
        _ => format!(
            "{{ {} }}",
            items
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TunnelBook;
    use celliary_core::ObjectId;
    use celliary_core::fixture::Fixture;

    const NOW: u64 = 1_765_000_000_000;

    fn comb() -> CombState {
        let mut f = Fixture::new("test");
        f.standard_cell("mad", "es", "Madrid", 40.4, -3.7);
        f.standard_cell("lis", "pt", "Lisbon", 38.7, -9.1);
        f.state()
    }

    fn s(id: &str) -> ServerId {
        ServerId::new(id).unwrap()
    }

    fn rule(
        id: &str,
        target: PortTarget,
        port: u16,
        proto: Proto,
        until_ms: Option<u64>,
    ) -> PortRule {
        PortRule {
            id: ObjectId::new(id).unwrap(),
            target,
            port,
            proto,
            until_ms,
            note: "\"quoted\" note".into(),
        }
    }

    fn input(server: &str) -> FirewallInput {
        FirewallInput::from_comb(&comb(), &s(server)).unwrap()
    }

    #[test]
    #[ignore = "writes sample rulesets to CELLIARY_NFT_SAMPLE_DIR for a check by the real nft"]
    fn write_sample_rulesets() {
        let Some(dir) = std::env::var_os("CELLIARY_NFT_SAMPLE_DIR").map(std::path::PathBuf::from)
        else {
            return;
        };
        std::fs::create_dir_all(&dir).unwrap();
        let mut entry = input("mad-a-1");
        entry.public = vec![
            PublicListener {
                port: 8443,
                proto: Proto::Tcp,
            },
            PublicListener {
                port: 4433,
                proto: Proto::Udp,
            },
        ];
        entry.face_peers.insert("2001:db8::7".parse().unwrap());
        std::fs::write(dir.join("entry.nft"), nft_ruleset(&entry, NOW)).unwrap();
        let mut worker = input("mad-b-2");
        worker.overlay = true;
        std::fs::write(dir.join("worker.nft"), nft_ruleset(&worker, NOW)).unwrap();
    }

    #[test]
    fn without_the_overlay_agents_reach_each_other_and_ssh_stays_open() {
        let fw = input("mad-a-2");
        assert!(!fw.overlay);
        assert_eq!(fw.comb_peers.len(), 11);
        let text = nft_ruleset(&fw, NOW);
        let peers: Vec<String> = fw.comb_peers.iter().map(ToString::to_string).collect();
        assert!(
            text.contains(&format!(
                "\t\tip saddr {{ {} }} tcp dport 7401 accept\n",
                peers.join(", ")
            )),
            "{text}"
        );
        assert!(text.contains(
            "\t\ttcp dport 22 accept comment \"ssh until the server talks over OpenZiti\"\n"
        ));
        let cell: Vec<String> = fw.cell_peers.iter().map(ToString::to_string).collect();
        assert!(text.contains(&format!(
            "\t\tip saddr {{ {} }} tcp dport 30000-39999 accept\n",
            cell.join(", ")
        )));
    }

    #[test]
    fn servers_on_the_overlay_close_the_node_api_and_ssh_except_to_servers_not_on_it_yet() {
        use celliary_core::{Action, Author};
        let mut f = Fixture::new("test");
        let mad = f.standard_cell("mad", "es", "Madrid", 40.4, -3.7);
        for server in &mad[..4] {
            for action in [
                Action::ZitiEnrolled {
                    server: server.clone(),
                    identity: format!("server.{server}"),
                },
                Action::OverlayReady {
                    server: server.clone(),
                },
            ] {
                f.write(server, Author::Node(server.clone()), action);
            }
        }
        let comb = f.state();
        let fw = FirewallInput::from_comb(&comb, &mad[0]).unwrap();
        assert!(fw.overlay);
        let late: BTreeSet<IpAddr> = mad[4..]
            .iter()
            .map(|s| server_ip(&comb.servers[s]).unwrap())
            .collect();
        assert_eq!(fw.bootstrap_peers, late);
        let text = nft_ruleset(&fw, NOW);
        let late: Vec<String> = late.iter().map(ToString::to_string).collect();
        assert!(
            text.contains(&format!(
                "\t\tip saddr {{ {} }} tcp dport 7401 accept comment \"servers not on OpenZiti yet\"\n",
                late.join(", ")
            )),
            "{text}"
        );
        assert_eq!(text.matches("dport 7401").count(), 1);
        assert!(!text.contains("dport 22 "));
        let waiting = FirewallInput::from_comb(&comb, &mad[5]).unwrap();
        assert!(!waiting.overlay);
        let text = nft_ruleset(&waiting, NOW);
        assert!(text.contains("tcp dport 22 accept"));
        let mut all = FirewallInput::from_comb(&comb, &mad[0]).unwrap();
        all.bootstrap_peers.clear();
        assert!(!nft_ruleset(&all, NOW).contains("7401"));
    }

    #[test]
    fn drops_by_default_and_keeps_the_essentials() {
        let mut fw = input("mad-a-2");
        fw.overlay = true;
        let text = nft_ruleset(&fw, NOW);
        assert!(text.starts_with(
            "table inet celliary\ndelete table inet celliary\n\ntable inet celliary {\n"
        ));
        assert!(text.contains("\t\ttype filter hook input priority filter; policy drop;\n"));
        for line in [
            "ct state established,related accept",
            "iif \"lo\" accept",
            "icmp type echo-request limit rate 20/second accept",
            "packet-too-big",
            "nd-neighbor-solicit",
        ] {
            assert!(text.contains(line), "{line}");
        }
        assert!(!text.contains("dport 22 "));
        assert!(!text.contains("dport { 80"));
        assert!(text.ends_with("\t}\n}\n"));
    }

    #[test]
    fn cell_peers_reach_internal_ports() {
        let fw = input("mad-a-2");
        assert_eq!(fw.cell_peers.len(), 5);
        let text = nft_ruleset(&fw, NOW);
        let peers: Vec<String> = fw.cell_peers.iter().map(ToString::to_string).collect();
        assert!(text.contains(&format!(
            "\t\tip saddr {{ {} }} tcp dport {{ 2379-2380, 3022, 10080 }} accept\n",
            peers.join(", ")
        )));
        let mut v6 = fw.clone();
        v6.cell_peers.insert("2001:db8::5".parse().unwrap());
        assert!(
            nft_ruleset(&v6, NOW).contains(
                "\t\tip6 saddr 2001:db8::5 tcp dport { 2379-2380, 3022, 10080 } accept\n"
            )
        );
    }

    #[test]
    fn face_peers_reach_the_link_port_only() {
        let comb = comb();
        let mut fw = FirewallInput::from_comb(&comb, &s("mad-a-2")).unwrap();
        fw.add_face_cells(&comb, [&CellId::new("lis").unwrap()])
            .unwrap();
        assert_eq!(fw.face_peers.len(), 6);
        let peers: Vec<String> = fw.face_peers.iter().map(ToString::to_string).collect();
        assert!(nft_ruleset(&fw, NOW).contains(&format!(
            "ip saddr {{ {} }} tcp dport 10080 accept",
            peers.join(", ")
        )));
    }

    #[test]
    fn entry_servers_open_web_and_public_listeners() {
        let listeners = vec![
            PublicListener {
                port: 8443,
                proto: Proto::Tcp,
            },
            PublicListener {
                port: 4433,
                proto: Proto::Udp,
            },
            PublicListener {
                port: 4434,
                proto: Proto::Udp,
            },
        ];
        let entry = FirewallInput {
            public: listeners.clone(),
            controller: false,
            ..input("mad-a-1")
        };
        let text = nft_ruleset(&entry, NOW);
        assert!(text.contains("\t\ttcp dport { 80, 443, 3022, 8443 } accept\n"));
        assert!(text.contains("\t\tudp dport 4433-4434 accept\n"));
        let worker = FirewallInput {
            public: listeners,
            ..input("mad-a-2")
        };
        let text = nft_ruleset(&worker, NOW);
        assert!(!text.contains("8443") && !text.contains("4433") && !text.contains("dport { 80"));
    }

    #[test]
    fn duty_openings_reach_only_the_servers_they_name() {
        use celliary_duty::{OpenFrom, Opening};
        let mut fw = input("mad-a-2");
        let voters = fw.voter_peers.clone();
        assert_eq!(voters.len(), 3);
        assert!(voters.iter().all(|v| fw.cell_peers.contains(v)));
        fw.openings = vec![
            Opening::range(OpenFrom::Voters, Proto::Tcp, 8200, 8201, "openbao"),
            Opening::tcp(OpenFrom::Cell, 9350, "seaweedfs \"filer\""),
            Opening::tcp(OpenFrom::Comb, 2379, "etcd"),
            Opening::tcp(OpenFrom::Containers, 7401, "app api"),
            Opening::udp(OpenFrom::Internet, 53, "dns"),
            Opening::udp(OpenFrom::Internet, 53, "dns"),
        ];
        let text = nft_ruleset(&fw, NOW);
        let voter_set = set(&voters.iter().collect::<Vec<_>>());
        assert!(text.contains(&format!(
            "ip saddr {voter_set} tcp dport 8200-8201 accept comment \"openbao\""
        )));
        assert!(text.contains("tcp dport 9350 accept comment \"seaweedfs 'filer'\""));
        assert!(text.contains("iifname \"podman*\" tcp dport 7401 accept"));
        assert_eq!(text.matches("udp dport 53 accept").count(), 1);
        assert!(text.contains(
            "		udp dport 53 accept comment \"dns\"
"
        ));
        let line = text
            .lines()
            .find(|l| l.contains("dport 2379 accept comment \"etcd\""))
            .unwrap();
        assert!(line.contains("10.0.0.") && line.matches("10.0.0.").count() > voters.len());
    }

    #[test]
    fn admin_rules_open_ports_until_they_expire() {
        let mad = CellId::new("mad").unwrap();
        let mut fw = input("mad-a-1");
        fw.rules = vec![
            rule(
                "ssh-a",
                PortTarget::Server {
                    server: s("mad-a-1"),
                },
                22,
                Proto::Tcp,
                None,
            ),
            rule(
                "ssh-b",
                PortTarget::Server {
                    server: s("mad-b-1"),
                },
                2222,
                Proto::Tcp,
                None,
            ),
            rule(
                "old",
                PortTarget::Cell { cell: mad.clone() },
                9000,
                Proto::Tcp,
                Some(NOW - 1),
            ),
            rule(
                "ending",
                PortTarget::Cell { cell: mad.clone() },
                9001,
                Proto::Tcp,
                Some(NOW),
            ),
            rule(
                "open",
                PortTarget::Cell { cell: mad.clone() },
                9002,
                Proto::Udp,
                Some(NOW + 1),
            ),
            rule(
                "voters",
                PortTarget::Role {
                    cell: mad.clone(),
                    role: Role::Voter,
                },
                9100,
                Proto::Tcp,
                None,
            ),
            rule(
                "spares",
                PortTarget::Role {
                    cell: mad,
                    role: Role::Spare,
                },
                9200,
                Proto::Tcp,
                None,
            ),
            rule(
                "lisbon",
                PortTarget::Cell {
                    cell: CellId::new("lis").unwrap(),
                },
                9300,
                Proto::Tcp,
                None,
            ),
        ];
        let text = nft_ruleset(&fw, NOW);
        let opened: Vec<&str> = text
            .lines()
            .filter(|l| l.contains("port-rule"))
            .map(str::trim)
            .collect();
        assert_eq!(
            opened,
            [
                "tcp dport 22 accept comment \"port-rule ssh-a\"",
                "udp dport 9002 accept comment \"port-rule open\"",
                "tcp dport 9100 accept comment \"port-rule voters\"",
            ]
        );
        assert!(!nft_ruleset(&fw, NOW + 2).contains("9002"));
        fw.server = s("mad-a-2");
        fw.roles = BTreeSet::from([Role::Worker]);
        fw.overlay = true;
        assert!(!nft_ruleset(&fw, NOW).contains("dport 22 "));
        assert!(!nft_ruleset(&fw, NOW).contains("9100"));
    }

    #[test]
    fn tunnels_accept_their_peer_only() {
        let comb = comb();
        let book = TunnelBook::build([(s("mad-a-2"), s("lis-a-2"))]).unwrap();
        let side = book.sides(&s("mad-a-2")).remove(0);
        let peer_ip = server_ip(&comb.servers[&s("lis-a-2")]).unwrap();
        let mut fw = FirewallInput::from_comb(&comb, &s("mad-a-2")).unwrap();
        fw.tunnels.push(FirewallTunnel {
            side: side.clone(),
            peer_ip,
        });
        let text = nft_ruleset(&fw, NOW);
        assert!(text.contains(&format!(
            "\t\tip saddr {peer_ip} udp dport {} accept\n",
            side.port
        )));
        assert!(text.contains(&format!(
            "\t\tiifname \"{}\" ip saddr {} accept\n",
            side.interface(),
            side.peer_address
        )));
        assert!(text.contains(&format!(
            "\t\tiifname \"{}\" ip saddr {peer_ip} accept\n",
            side.interface()
        )));
    }

    #[test]
    fn output_is_deterministic() {
        let comb = comb();
        let book = TunnelBook::build([(s("mad-a-1"), s("lis-a-1")), (s("mad-a-1"), s("mad-b-2"))])
            .unwrap();
        let mut fw = FirewallInput::from_comb(&comb, &s("mad-a-1")).unwrap();
        fw.tunnels = book
            .sides(&s("mad-a-1"))
            .into_iter()
            .map(|side| FirewallTunnel {
                peer_ip: server_ip(&comb.servers[&side.peer]).unwrap(),
                side,
            })
            .collect();
        fw.public = vec![
            PublicListener {
                port: 8443,
                proto: Proto::Tcp,
            },
            PublicListener {
                port: 4433,
                proto: Proto::Udp,
            },
        ];
        let mad = CellId::new("mad").unwrap();
        fw.rules = vec![
            rule(
                "b",
                PortTarget::Cell { cell: mad.clone() },
                9000,
                Proto::Tcp,
                None,
            ),
            rule(
                "a",
                PortTarget::Cell { cell: mad.clone() },
                9000,
                Proto::Tcp,
                None,
            ),
            rule("c", PortTarget::Cell { cell: mad }, 8000, Proto::Udp, None),
        ];
        let text = nft_ruleset(&fw, NOW);
        let mut shuffled = fw.clone();
        shuffled.tunnels.reverse();
        shuffled.public.reverse();
        shuffled.rules.rotate_left(1);
        assert_eq!(nft_ruleset(&shuffled, NOW), text);
        let a = text.find("port-rule a").unwrap();
        let b = text.find("port-rule b").unwrap();
        let c = text.find("port-rule c").unwrap();
        assert!(c < a && a < b);
    }

    #[test]
    fn needs_ip_addresses() {
        let mut comb = comb();
        comb.servers.get_mut(&s("mad-b-1")).unwrap().address = "mad-b-1.example.org".into();
        assert!(matches!(
            FirewallInput::from_comb(&comb, &s("mad-a-1")),
            Err(NetError::NotAnIp { server, .. }) if server == s("mad-b-1")
        ));
        comb.servers.get_mut(&s("mad-b-1")).unwrap().address = "10.1.2.3:22".into();
        assert!(
            FirewallInput::from_comb(&comb, &s("mad-a-1"))
                .unwrap()
                .cell_peers
                .contains(&"10.1.2.3".parse().unwrap())
        );
        assert!(FirewallInput::from_comb(&comb, &s("nowhere")).is_err());
    }

    #[test]
    fn every_router_may_dial_a_link_and_the_controller_seat_opens_its_port() {
        let comb = comb();
        let seat = crate::cluster::controller_seats(&comb).remove(0).server;
        let fw = FirewallInput::from_comb(&comb, &seat).unwrap();
        assert!(fw.controller);
        let peers: Vec<String> = fw.comb_peers.iter().map(ToString::to_string).collect();
        let text = nft_ruleset(&fw, NOW);
        assert!(text.contains(&format!(
            "		ip saddr {{ {} }} tcp dport {{ 1280, 10080 }} accept
",
            peers.join(", ")
        )));
        assert!(text.contains(
            "		tcp dport { 80, 443, 1280, 3022 } accept
"
        ));
        let other = comb
            .servers
            .values()
            .find(|s| {
                s.id != seat && s.roles.contains(&Role::Worker) && !s.roles.contains(&Role::Entry)
            })
            .unwrap();
        let fw = FirewallInput::from_comb(&comb, &other.id).unwrap();
        assert!(!fw.controller);
        let text = nft_ruleset(&fw, NOW);
        let peers: Vec<String> = fw.comb_peers.iter().map(ToString::to_string).collect();
        assert!(text.contains(&format!(
            "		ip saddr {{ {} }} tcp dport 10080 accept
",
            peers.join(", ")
        )));
        assert!(!text.contains("1280"));
    }

    #[test]
    fn tunnels_in_the_journal_reach_the_firewall() {
        use crate::WgKeyPair;
        use celliary_core::{Action, AdminId, Author};
        let mut f = Fixture::new("test");
        let mad = f.standard_cell("mad", "es", "Madrid", 40.4, -3.7);
        for server in [&mad[0], &mad[2]] {
            f.write(
                server,
                Author::Node(server.clone()),
                Action::WgKeySet {
                    server: server.clone(),
                    public_key: WgKeyPair::generate().public_key,
                },
            );
        }
        f.write(
            &mad[0],
            Author::Admin(AdminId::new("owner").unwrap()),
            Action::TunnelSet {
                a: mad[0].clone(),
                b: mad[2].clone(),
                classes: BTreeSet::from(["etcd".to_string()]),
            },
        );
        let comb = f.state();
        let a = FirewallInput::from_comb(&comb, &mad[0]).unwrap();
        let b = FirewallInput::from_comb(&comb, &mad[2]).unwrap();
        assert_eq!((a.tunnels.len(), b.tunnels.len()), (1, 1));
        assert_eq!(a.tunnels[0].side.port, b.tunnels[0].side.peer_port);
        assert_eq!(
            a.tunnels[0].peer_ip,
            server_ip(&comb.servers[&mad[2]]).unwrap()
        );
        assert!(
            FirewallInput::from_comb(&comb, &mad[1])
                .unwrap()
                .tunnels
                .is_empty()
        );
    }

    #[test]
    fn compresses_port_runs() {
        assert_eq!(ports(&BTreeSet::from([22])), "22");
        assert_eq!(
            ports(&BTreeSet::from([2379, 2380, 2381, 3022, 65535])),
            "{ 2379-2381, 3022, 65535 }"
        );
    }
}
