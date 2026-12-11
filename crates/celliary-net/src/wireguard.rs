use crate::NetError;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use celliary_core::ServerId;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use x25519_dalek::{PublicKey, StaticSecret};

pub const TUNNEL_NETWORK: Ipv4Addr = Ipv4Addr::new(10, 77, 0, 0);
pub const TUNNEL_SLOTS: u16 = 1 << 15;
pub const WG_PORT_BASE: u16 = 51820;
pub const WG_PORTS: u16 = 1024;
pub const WG_KEEPALIVE_S: u16 = 25;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WgKeyPair {
    pub private_key: String,
    pub public_key: String,
}

impl WgKeyPair {
    pub fn generate() -> Self {
        let mut bytes = StaticSecret::random().to_bytes();
        bytes[0] &= 248;
        bytes[31] &= 127;
        bytes[31] |= 64;
        Self::from_bytes(bytes)
    }

    pub fn from_private(private_key: &str) -> Result<Self, NetError> {
        decode_key(private_key).map(Self::from_bytes)
    }

    fn from_bytes(bytes: [u8; 32]) -> Self {
        let secret = StaticSecret::from(bytes);
        Self {
            private_key: STANDARD.encode(secret.as_bytes()),
            public_key: STANDARD.encode(PublicKey::from(&secret).as_bytes()),
        }
    }
}

impl fmt::Debug for WgKeyPair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WgKeyPair")
            .field("public_key", &self.public_key)
            .finish_non_exhaustive()
    }
}

pub fn decode_key(key: &str) -> Result<[u8; 32], NetError> {
    STANDARD
        .decode(key.trim())
        .ok()
        .and_then(|raw| raw.try_into().ok())
        .ok_or(NetError::InvalidKey)
}

pub fn interface_name(slot: u16) -> String {
    format!("cwg{slot}")
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tunnel {
    pub a: ServerId,
    pub b: ServerId,
    pub slot: u16,
    pub port_a: u16,
    pub port_b: u16,
}

impl Tunnel {
    pub fn interface(&self) -> String {
        interface_name(self.slot)
    }

    pub fn address_a(&self) -> Ipv4Addr {
        slot_address(self.slot, 0)
    }

    pub fn address_b(&self) -> Ipv4Addr {
        slot_address(self.slot, 1)
    }

    pub fn side(&self, server: &ServerId) -> Result<TunnelSide, NetError> {
        let mut near = (&self.a, self.address_a(), self.port_a);
        let mut far = (&self.b, self.address_b(), self.port_b);
        if server == &self.b {
            std::mem::swap(&mut near, &mut far);
        } else if server != &self.a {
            return Err(NetError::NotTunnelEnd(server.clone()));
        }
        Ok(TunnelSide {
            slot: self.slot,
            server: near.0.clone(),
            address: near.1,
            port: near.2,
            peer: far.0.clone(),
            peer_address: far.1,
            peer_port: far.2,
        })
    }
}

fn slot_address(slot: u16, end: u32) -> Ipv4Addr {
    Ipv4Addr::from(u32::from(TUNNEL_NETWORK) + u32::from(slot) * 2 + end)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunnelSide {
    pub slot: u16,
    pub server: ServerId,
    pub address: Ipv4Addr,
    pub port: u16,
    pub peer: ServerId,
    pub peer_address: Ipv4Addr,
    pub peer_port: u16,
}

impl TunnelSide {
    pub fn interface(&self) -> String {
        interface_name(self.slot)
    }

    pub fn config(
        &self,
        private_key: &str,
        peer_public_key: &str,
        peer_host: &str,
    ) -> Result<String, NetError> {
        let private_key = STANDARD.encode(decode_key(private_key)?);
        let peer_public_key = STANDARD.encode(decode_key(peer_public_key)?);
        let endpoint = endpoint(peer_host, self.peer_port)?;
        Ok(format!(
            "[Interface]\nPrivateKey = {private_key}\nAddress = {}/32\nListenPort = {}\n\n\
             [Peer]\nPublicKey = {peer_public_key}\nAllowedIPs = {}/32\nEndpoint = {endpoint}\n\
             PersistentKeepalive = {WG_KEEPALIVE_S}\n",
            self.address, self.port, self.peer_address,
        ))
    }
}

pub fn endpoint(host: &str, port: u16) -> Result<String, NetError> {
    let host = host.trim();
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(SocketAddr::new(ip, port).to_string());
    }
    let hostname = !host.is_empty()
        && host.len() <= 253
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
    if hostname {
        Ok(format!("{host}:{port}"))
    } else {
        Err(NetError::InvalidEndpoint(host.to_string()))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(into = "Vec<Tunnel>", try_from = "Vec<Tunnel>")]
pub struct TunnelBook {
    tunnels: BTreeMap<(ServerId, ServerId), Tunnel>,
    slots: BTreeSet<u16>,
    ports: BTreeMap<ServerId, BTreeSet<u16>>,
}

impl TunnelBook {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn build(pairs: impl IntoIterator<Item = (ServerId, ServerId)>) -> Result<Self, NetError> {
        let pairs: BTreeSet<(ServerId, ServerId)> =
            pairs.into_iter().map(|(a, b)| ordered(&a, &b)).collect();
        let mut book = Self::new();
        for (a, b) in &pairs {
            book.assign(a, b)?;
        }
        Ok(book)
    }

    pub fn assign(&mut self, a: &ServerId, b: &ServerId) -> Result<&Tunnel, NetError> {
        if a == b {
            return Err(NetError::SelfTunnel(a.clone()));
        }
        let key = ordered(a, b);
        if !self.tunnels.contains_key(&key) {
            let slot = self.free_slot(&key)?;
            let port_a = self.free_port(&key.0, &key.1)?;
            let port_b = self.free_port(&key.1, &key.0)?;
            self.insert(Tunnel {
                a: key.0.clone(),
                b: key.1.clone(),
                slot,
                port_a,
                port_b,
            });
        }
        Ok(&self.tunnels[&key])
    }

    pub fn release(&mut self, a: &ServerId, b: &ServerId) -> Option<Tunnel> {
        let tunnel = self.tunnels.remove(&ordered(a, b))?;
        self.slots.remove(&tunnel.slot);
        for (server, port) in [(&tunnel.a, tunnel.port_a), (&tunnel.b, tunnel.port_b)] {
            if let Some(used) = self.ports.get_mut(server) {
                used.remove(&port);
                if used.is_empty() {
                    self.ports.remove(server);
                }
            }
        }
        Some(tunnel)
    }

    pub fn get(&self, a: &ServerId, b: &ServerId) -> Option<&Tunnel> {
        self.tunnels.get(&ordered(a, b))
    }

    pub fn iter(&self) -> impl Iterator<Item = &Tunnel> {
        self.tunnels.values()
    }

    pub fn sides(&self, server: &ServerId) -> Vec<TunnelSide> {
        self.tunnels
            .values()
            .filter_map(|t| t.side(server).ok())
            .collect()
    }

    pub fn len(&self) -> usize {
        self.tunnels.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tunnels.is_empty()
    }

    fn free_slot(&self, (a, b): &(ServerId, ServerId)) -> Result<u16, NetError> {
        let digest = Sha256::digest(format!("celliary-wg/{a}/{b}").as_bytes());
        let start = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]])
            % u32::from(TUNNEL_SLOTS);
        (0..u32::from(TUNNEL_SLOTS))
            .map(|i| ((start + i) % u32::from(TUNNEL_SLOTS)) as u16)
            .find(|slot| !self.slots.contains(slot))
            .ok_or(NetError::TunnelSpaceFull)
    }

    fn free_port(&self, server: &ServerId, peer: &ServerId) -> Result<u16, NetError> {
        let digest = Sha256::digest(format!("celliary-wg-port/{server}/{peer}").as_bytes());
        let start = u16::from_be_bytes([digest[0], digest[1]]) % WG_PORTS;
        (0..WG_PORTS)
            .map(|i| WG_PORT_BASE + (start + i) % WG_PORTS)
            .find(|port| !self.port_taken(server, *port))
            .ok_or_else(|| NetError::TunnelPortsFull(server.clone()))
    }

    fn port_taken(&self, server: &ServerId, port: u16) -> bool {
        self.ports
            .get(server)
            .is_some_and(|used| used.contains(&port))
    }

    fn insert(&mut self, tunnel: Tunnel) {
        self.slots.insert(tunnel.slot);
        self.ports
            .entry(tunnel.a.clone())
            .or_default()
            .insert(tunnel.port_a);
        self.ports
            .entry(tunnel.b.clone())
            .or_default()
            .insert(tunnel.port_b);
        self.tunnels
            .insert((tunnel.a.clone(), tunnel.b.clone()), tunnel);
    }
}

impl From<TunnelBook> for Vec<Tunnel> {
    fn from(book: TunnelBook) -> Self {
        book.tunnels.into_values().collect()
    }
}

impl TryFrom<Vec<Tunnel>> for TunnelBook {
    type Error = NetError;

    fn try_from(list: Vec<Tunnel>) -> Result<Self, NetError> {
        let mut book = Self::new();
        for tunnel in list {
            let bad = |why: &str| {
                NetError::InvalidTunnelBook(format!("tunnel {}-{}: {why}", tunnel.a, tunnel.b))
            };
            if tunnel.a >= tunnel.b {
                return Err(bad("ends are not in order"));
            }
            if tunnel.slot >= TUNNEL_SLOTS {
                return Err(bad("slot outside 10.77.0.0/16"));
            }
            if book
                .tunnels
                .contains_key(&(tunnel.a.clone(), tunnel.b.clone()))
            {
                return Err(bad("listed twice"));
            }
            if book.slots.contains(&tunnel.slot) {
                return Err(bad("slot already taken"));
            }
            if book.port_taken(&tunnel.a, tunnel.port_a)
                || book.port_taken(&tunnel.b, tunnel.port_b)
            {
                return Err(bad("port already taken"));
            }
            book.insert(tunnel);
        }
        Ok(book)
    }
}

fn ordered(a: &ServerId, b: &ServerId) -> (ServerId, ServerId) {
    if a <= b {
        (a.clone(), b.clone())
    } else {
        (b.clone(), a.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn s(id: &str) -> ServerId {
        ServerId::new(id).unwrap()
    }

    fn hex_to_b64(hex: &str) -> String {
        let bytes: Vec<u8> = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect();
        STANDARD.encode(bytes)
    }

    #[test]
    fn derives_public_keys_like_rfc_7748() {
        let pair = WgKeyPair::from_private(&hex_to_b64(
            "77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a",
        ))
        .unwrap();
        assert_eq!(
            pair.public_key,
            hex_to_b64("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a")
        );
        assert_eq!(
            WgKeyPair::from_private("not a key"),
            Err(NetError::InvalidKey)
        );
        assert_eq!(
            WgKeyPair::from_private(&STANDARD.encode([1u8; 31])),
            Err(NetError::InvalidKey)
        );
    }

    #[test]
    fn generates_clamped_base64_keys() {
        let pair = WgKeyPair::generate();
        assert_eq!((pair.private_key.len(), pair.public_key.len()), (44, 44));
        let raw = decode_key(&pair.private_key).unwrap();
        assert_eq!((raw[0] & 7, raw[31] & 128, raw[31] & 64), (0, 0, 64));
        assert_eq!(WgKeyPair::from_private(&pair.private_key).unwrap(), pair);
        assert_ne!(WgKeyPair::generate(), pair);
        assert!(!format!("{pair:?}").contains(&pair.private_key));
    }

    #[test]
    fn writes_both_sides_of_a_tunnel() {
        let mut book = TunnelBook::new();
        let tunnel = book.assign(&s("mad-b-1"), &s("mad-a-1")).unwrap().clone();
        assert_eq!(
            (tunnel.a.as_str(), tunnel.b.as_str()),
            ("mad-a-1", "mad-b-1")
        );
        assert!(
            [tunnel.port_a, tunnel.port_b]
                .iter()
                .all(|p| (WG_PORT_BASE..WG_PORT_BASE + WG_PORTS).contains(p))
        );
        let (ka, kb) = (WgKeyPair::generate(), WgKeyPair::generate());
        let a = tunnel.side(&s("mad-a-1")).unwrap();
        let b = tunnel.side(&s("mad-b-1")).unwrap();
        assert_eq!((a.address, a.peer_address), (b.peer_address, b.address));
        assert_eq!(a.address, tunnel.address_a());
        assert_eq!(u32::from(a.address) >> 16, u32::from(TUNNEL_NETWORK) >> 16);
        assert_eq!(a.interface(), tunnel.interface());
        let text = a
            .config(&ka.private_key, &kb.public_key, "203.0.113.7")
            .unwrap();
        assert_eq!(
            text,
            format!(
                "[Interface]\nPrivateKey = {}\nAddress = {}/32\nListenPort = {}\n\n[Peer]\nPublicKey = {}\n\
                 AllowedIPs = {}/32\nEndpoint = 203.0.113.7:{}\nPersistentKeepalive = 25\n",
                ka.private_key, a.address, tunnel.port_a, kb.public_key, b.address, tunnel.port_b
            )
        );
        let back = b
            .config(&kb.private_key, &ka.public_key, "2001:db8::7")
            .unwrap();
        assert!(back.contains(&format!("Endpoint = [2001:db8::7]:{}\n", tunnel.port_a)));
        assert!(back.contains(&format!("AllowedIPs = {}/32\n", a.address)));
        assert!(
            b.config(&kb.private_key, &ka.public_key, "mad-a-1.example.org")
                .is_ok()
        );
        assert_eq!(
            b.config(&kb.private_key, &ka.public_key, "x\nPostUp = rm"),
            Err(NetError::InvalidEndpoint("x\nPostUp = rm".into()))
        );
        assert_eq!(
            b.config("bad", &ka.public_key, "10.0.0.1"),
            Err(NetError::InvalidKey)
        );
        assert_eq!(
            tunnel.side(&s("lis-a-1")),
            Err(NetError::NotTunnelEnd(s("lis-a-1")))
        );
        assert_eq!(
            book.assign(&s("x"), &s("x")).unwrap_err(),
            NetError::SelfTunnel(s("x"))
        );
    }

    fn mesh(servers: &[ServerId], reach: usize, skip: usize) -> Vec<(ServerId, ServerId)> {
        let n = servers.len();
        (0..n)
            .flat_map(|i| (skip + 1..=skip + reach).map(move |d| (i, (i + d) % n)))
            .map(|(i, j)| (servers[i].clone(), servers[j].clone()))
            .collect()
    }

    #[test]
    fn addresses_are_unique_and_stable_over_2000_servers() {
        let servers: Vec<ServerId> = (0..2000).map(|i| s(&format!("s-{i:04}"))).collect();
        let pairs = mesh(&servers, 5, 0);
        let book = TunnelBook::build(pairs.clone()).unwrap();
        assert_eq!(book.len(), 10_000);
        let addresses: HashSet<Ipv4Addr> = book
            .iter()
            .flat_map(|t| [t.address_a(), t.address_b()])
            .collect();
        assert_eq!(addresses.len(), 20_000);
        assert!(addresses.iter().all(|a| a.octets()[..2] == [10, 77]));
        for server in &servers {
            let sides = book.sides(server);
            let ports: HashSet<u16> = sides.iter().map(|side| side.port).collect();
            let names: HashSet<String> = sides.iter().map(TunnelSide::interface).collect();
            assert_eq!((ports.len(), names.len()), (sides.len(), sides.len()));
        }

        let reversed =
            TunnelBook::build(pairs.iter().rev().map(|(a, b)| (b.clone(), a.clone()))).unwrap();
        assert_eq!(reversed, book);

        let mut grown = book.clone();
        for (a, b) in pairs.iter().step_by(50) {
            grown.release(a, b).unwrap();
        }
        for (a, b) in mesh(&servers, 1, 6).iter().step_by(10) {
            grown.assign(a, b).unwrap();
        }
        for (a, b) in pairs
            .iter()
            .enumerate()
            .filter(|(i, _)| i % 50 != 0)
            .map(|(_, p)| p)
        {
            assert_eq!(grown.get(a, b), book.get(a, b));
        }
        let addresses: HashSet<Ipv4Addr> = grown
            .iter()
            .flat_map(|t| [t.address_a(), t.address_b()])
            .collect();
        assert_eq!(addresses.len(), grown.len() * 2);
    }

    #[test]
    fn the_book_round_trips_through_json_and_rejects_clashes() {
        let book =
            TunnelBook::build([(s("a"), s("b")), (s("a"), s("c")), (s("b"), s("c"))]).unwrap();
        let json = serde_json::to_string(&book).unwrap();
        assert_eq!(serde_json::from_str::<TunnelBook>(&json).unwrap(), book);
        let mut list: Vec<Tunnel> = book.clone().into();
        list[1].slot = list[0].slot;
        assert!(
            serde_json::from_str::<TunnelBook>(&serde_json::to_string(&list).unwrap()).is_err()
        );
        let mut list: Vec<Tunnel> = book.into();
        list[1].port_a = list[0].port_a;
        assert!(TunnelBook::try_from(list).is_err());
    }
}
