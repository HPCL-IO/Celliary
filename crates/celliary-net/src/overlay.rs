use celliary_core::{CombState, ServerId, ServerInfo, ServerState};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::net::{Ipv4Addr, SocketAddr};

pub const NODE_NETWORK: Ipv4Addr = Ipv4Addr::new(100, 96, 0, 0);
pub const NODE_PREFIX: u8 = 16;
pub const TUNNELER_DNS_RANGE: &str = "100.64.0.1/16";
pub const NODE_ATTRIBUTE: &str = "celliary-node";
pub const SSH_ATTRIBUTE: &str = "celliary-ssh";
pub const SSH_PORT: u16 = 22;
const SLOTS: u32 = (1 << (32 - NODE_PREFIX as u32)) - 2;

pub fn node_service(server: &ServerId) -> String {
    format!("celliary.node.{server}")
}

pub fn ssh_service(server: &ServerId) -> String {
    format!("celliary.ssh.{server}")
}

pub fn ssh_host(server: &ServerId, dns_suffix: &str) -> String {
    format!("ssh.{server}.{dns_suffix}")
}

pub fn agent_port(server: &ServerInfo, default: u16) -> u16 {
    server
        .address
        .trim()
        .parse::<SocketAddr>()
        .map(|a| a.port())
        .unwrap_or(default)
}

pub fn ready(server: &ServerInfo) -> bool {
    server.overlay && server.ziti.is_some() && server.state != ServerState::Removed
}

fn slot(comb: &str, server: &ServerId) -> u32 {
    let d = Sha256::digest(format!("celliary-node-address\n{comb}\n{server}").as_bytes());
    u32::from_be_bytes([d[0], d[1], d[2], d[3]]) % SLOTS
}

fn address(slot: u32) -> Ipv4Addr {
    Ipv4Addr::from(u32::from(NODE_NETWORK) + slot + 1)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NodeBook {
    addresses: BTreeMap<ServerId, Ipv4Addr>,
}

impl NodeBook {
    pub fn build(state: &CombState) -> Self {
        let comb = state
            .comb
            .as_ref()
            .map(|c| c.id.to_string())
            .unwrap_or_default();
        let mut servers: Vec<&ServerInfo> = state.servers.values().collect();
        servers.sort_by(|a, b| (a.joined, &a.id).cmp(&(b.joined, &b.id)));
        let mut taken = BTreeSet::new();
        let mut addresses = BTreeMap::new();
        for s in servers {
            if taken.len() as u32 >= SLOTS {
                break;
            }
            let mut i = slot(&comb, &s.id);
            while !taken.insert(i) {
                i = (i + 1) % SLOTS;
            }
            addresses.insert(s.id.clone(), address(i));
        }
        Self { addresses }
    }

    pub fn address(&self, server: &ServerId) -> Option<Ipv4Addr> {
        self.addresses.get(server).copied()
    }

    pub fn endpoint(&self, server: &ServerInfo, default_port: u16) -> Option<String> {
        self.address(&server.id)
            .map(|ip| format!("{ip}:{}", agent_port(server, default_port)))
    }

    pub fn len(&self) -> usize {
        self.addresses.len()
    }

    pub fn is_empty(&self) -> bool {
        self.addresses.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use celliary_core::fixture::Fixture;
    use celliary_core::{Action, Author, Role};

    fn s(id: &str) -> ServerId {
        ServerId::new(id).unwrap()
    }

    #[test]
    fn every_server_gets_its_own_address_in_the_node_network() {
        let mut f = Fixture::new("acme");
        f.standard_cell("mad", "eu", "Madrid", 40.4, -3.7);
        f.standard_cell("fra", "eu", "Frankfurt", 50.1, 8.7);
        let state = f.state();
        let book = NodeBook::build(&state);
        assert_eq!(book.len(), state.servers.len());
        let all: BTreeSet<Ipv4Addr> = state
            .servers
            .keys()
            .map(|id| book.address(id).unwrap())
            .collect();
        assert_eq!(all.len(), state.servers.len());
        for ip in all {
            assert_eq!(u32::from(ip) >> 16, u32::from(NODE_NETWORK) >> 16);
            assert!(ip.octets()[2..] != [0, 0] && ip.octets()[2..] != [255, 255]);
        }
        let mad = &state.servers[&s("mad-a-1")];
        assert_eq!(
            book.endpoint(mad, 7401).unwrap(),
            format!("{}:7401", book.address(&mad.id).unwrap())
        );
        assert_eq!(NodeBook::build(&state), book);
    }

    #[test]
    fn earlier_servers_keep_their_address_when_others_collide() {
        let mut taken = BTreeMap::new();
        let mut first = None;
        let mut second = None;
        for i in 0..200_000u32 {
            let id = s(&format!("x-{i}"));
            let k = slot("acme", &id);
            if let Some(prev) = taken.insert(k, id.clone()) {
                first = Some(prev);
                second = Some(id);
                break;
            }
        }
        let (first, second) = (first.unwrap(), second.unwrap());
        let mut f = Fixture::new("acme");
        f.add_cell(
            "mad",
            "eu",
            "Madrid",
            40.4,
            -3.7,
            &[celliary_core::fixture::SiteSpec {
                id: "mad-a",
                city: "Madrid",
                lat: 40.4,
                lon: -3.7,
            }],
        );
        let a = f.add_server(first.as_str(), "mad", "mad-a", &[Role::Voter, Role::Worker]);
        let before = NodeBook::build(&f.state()).address(&a).unwrap();
        let b = f.add_server(second.as_str(), "mad", "mad-a", &[Role::Worker]);
        let book = NodeBook::build(&f.state());
        assert_eq!(book.address(&a), Some(before));
        assert_eq!(u32::from(book.address(&b).unwrap()), u32::from(before) + 1);
    }

    #[test]
    fn only_servers_that_proved_the_overlay_are_ready() {
        let mut f = Fixture::new("acme");
        let mad = f.standard_cell("mad", "eu", "Madrid", 40.4, -3.7);
        assert!(!ready(&f.state().servers[&mad[0]]));
        f.write(
            &mad[0],
            Author::Node(mad[0].clone()),
            Action::ZitiEnrolled {
                server: mad[0].clone(),
                identity: "server.mad-a-1".into(),
            },
        );
        assert!(!ready(&f.state().servers[&mad[0]]));
        f.write(
            &mad[0],
            Author::Node(mad[0].clone()),
            Action::OverlayReady {
                server: mad[0].clone(),
            },
        );
        assert!(ready(&f.state().servers[&mad[0]]));
        f.write(
            &mad[1],
            Author::Node(mad[1].clone()),
            Action::OverlayReady {
                server: mad[1].clone(),
            },
        );
        assert!(!ready(&f.state().servers[&mad[1]]));
    }
}
