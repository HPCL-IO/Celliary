use socket2::{Domain, Protocol, Socket, Type};
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

const ECHO_V4: (u8, u8) = (8, 0);
const ECHO_V6: (u8, u8) = (128, 129);

pub fn checksum(data: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    for chunk in data.chunks(2) {
        let word = match chunk {
            [a, b] => u16::from_be_bytes([*a, *b]),
            [a] => u16::from_be_bytes([*a, 0]),
            _ => 0,
        };
        sum += u32::from(word);
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

pub fn echo_request(v6: bool, ident: u16, seq: u16) -> Vec<u8> {
    let kind = if v6 { ECHO_V6.0 } else { ECHO_V4.0 };
    let mut packet = vec![kind, 0, 0, 0];
    packet.extend_from_slice(&ident.to_be_bytes());
    packet.extend_from_slice(&seq.to_be_bytes());
    packet.extend_from_slice(b"celliary-probe!!");
    if !v6 {
        let sum = checksum(&packet);
        packet[2..4].copy_from_slice(&sum.to_be_bytes());
    }
    packet
}

pub fn is_reply(packet: &[u8], v6: bool, raw: bool, ident: u16, seq: u16) -> bool {
    let body = if raw && !v6 {
        let header = usize::from(packet.first().copied().unwrap_or(0) & 0x0f) * 4;
        packet.get(header..).unwrap_or_default()
    } else {
        packet
    };
    let reply = if v6 { ECHO_V6.1 } else { 0 };
    body.len() >= 8
        && body[0] == reply
        && body[6..8] == seq.to_be_bytes()
        && (!raw || body[4..6] == ident.to_be_bytes())
}

fn open(v6: bool) -> Option<(Socket, bool)> {
    let (domain, protocol) = if v6 {
        (Domain::IPV6, Protocol::ICMPV6)
    } else {
        (Domain::IPV4, Protocol::ICMPV4)
    };
    if let Ok(s) = Socket::new(domain, Type::DGRAM, Some(protocol)) {
        return Some((s, false));
    }
    Socket::new(domain, Type::RAW, Some(protocol))
        .ok()
        .map(|s| (s, true))
}

pub async fn rtt_ms(ip: IpAddr, timeout: Duration) -> Option<f64> {
    let v6 = ip.is_ipv6();
    let (socket, raw) = open(v6)?;
    socket.set_nonblocking(true).ok()?;
    let socket = tokio::net::UdpSocket::from_std(std::net::UdpSocket::from(socket)).ok()?;
    let ident = (std::process::id() & 0xffff) as u16;
    let mut seed = [0u8; 2];
    getrandom::fill(&mut seed).ok()?;
    let seq = u16::from_be_bytes(seed);
    let packet = echo_request(v6, ident, seq);
    let started = Instant::now();
    socket.send_to(&packet, SocketAddr::new(ip, 0)).await.ok()?;
    let wait = async {
        let mut buf = [0u8; 512];
        loop {
            let (n, from) = socket.recv_from(&mut buf).await.ok()?;
            if from.ip() == ip && is_reply(&buf[..n], v6, raw, ident, seq) {
                return Some(started.elapsed().as_secs_f64() * 1000.0);
            }
        }
    };
    tokio::time::timeout(timeout, wait).await.ok().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_carry_a_valid_checksum_and_replies_are_matched() {
        let req = echo_request(false, 0x1234, 7);
        assert_eq!(req[0], 8);
        assert_eq!(checksum(&req), 0);
        assert_eq!(&req[4..8], &[0x12, 0x34, 0, 7]);
        let mut reply = req.clone();
        reply[0] = 0;
        assert!(is_reply(&reply, false, false, 1, 7));
        assert!(!is_reply(&reply, false, false, 1, 8));
        assert!(!is_reply(&req, false, false, 0x1234, 7));
        let mut with_ip = vec![0x45u8];
        with_ip.extend([0u8; 19]);
        with_ip.extend(&reply);
        assert!(is_reply(&with_ip, false, true, 0x1234, 7));
        assert!(!is_reply(&with_ip, false, true, 0x4321, 7));
        let v6 = echo_request(true, 1, 2);
        assert_eq!(v6[0], 128);
        let mut back = v6;
        back[0] = 129;
        assert!(is_reply(&back, true, false, 1, 2));
        assert_eq!(checksum(&[0xff]), !0xff00);
    }
}
