//! Unprivileged ICMP echo over Linux "ping sockets" (`SOCK_DGRAM` + `IPPROTO_ICMP`).
//! Allowed when the user's group is inside `net.ipv4.ping_group_range`; no
//! `CAP_NET_RAW` needed. The kernel owns the identifier field and routes
//! replies back to the socket that sent the request.

use std::net::{IpAddr, SocketAddr, UdpSocket as StdUdpSocket};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;
use tokio::time::timeout;

const ECHO_REQUEST_V4: u8 = 8;
const ECHO_REPLY_V4: u8 = 0;
const ECHO_REQUEST_V6: u8 = 128;
const ECHO_REPLY_V6: u8 = 129;
const PAYLOAD: &[u8] = b"lanqoryx-probe!!";

/// Sends one echo request and returns the round-trip time, or `None` on timeout.
pub async fn ping(target: IpAddr, seq: u16, wait: Duration) -> Result<Option<Duration>> {
    let (domain, proto, request, reply) = match target {
        IpAddr::V4(_) => (
            Domain::IPV4,
            Protocol::ICMPV4,
            ECHO_REQUEST_V4,
            ECHO_REPLY_V4,
        ),
        IpAddr::V6(_) => (
            Domain::IPV6,
            Protocol::ICMPV6,
            ECHO_REQUEST_V6,
            ECHO_REPLY_V6,
        ),
    };
    let sock = Socket::new(domain, Type::DGRAM, Some(proto)).context(
        "opening ICMP datagram socket; check `sysctl net.ipv4.ping_group_range` includes your group",
    )?;
    sock.set_nonblocking(true)?;
    let sock = UdpSocket::from_std(StdUdpSocket::from(sock))?;

    let packet = echo_request(request, seq);
    let start = Instant::now();
    sock.send_to(&packet, SocketAddr::new(target, 0)).await?;

    let mut buf = [0u8; 512];
    let deadline = start + wait;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match timeout(left, sock.recv_from(&mut buf)).await {
            Err(_) => return Ok(None),
            Ok(Err(e)) => return Err(e.into()),
            Ok(Ok((n, from))) => {
                if from.ip() == target && is_reply_to(&buf[..n], reply, seq) {
                    return Ok(Some(start.elapsed()));
                }
                // A stale reply, or one meant for another host: keep waiting.
            }
        }
    }
}

/// Builds an ICMP echo request. The identifier is left at zero because the
/// kernel rewrites it; it also recomputes the checksum for ping sockets, but
/// filling it in keeps the packet valid on its own.
fn echo_request(kind: u8, seq: u16) -> Vec<u8> {
    let mut p = Vec::with_capacity(8 + PAYLOAD.len());
    p.extend_from_slice(&[kind, 0, 0, 0, 0, 0]);
    p.extend_from_slice(&seq.to_be_bytes());
    p.extend_from_slice(PAYLOAD);
    let sum = checksum(&p);
    p[2..4].copy_from_slice(&sum.to_be_bytes());
    p
}

fn is_reply_to(data: &[u8], reply: u8, seq: u16) -> bool {
    data.len() >= 8 && data[0] == reply && data[1] == 0 && data[6..8] == seq.to_be_bytes()
}

/// RFC 1071 Internet checksum.
fn checksum(data: &[u8]) -> u16 {
    let mut sum: u32 = data
        .chunks(2)
        .map(|c| u32::from(u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)])))
        .sum();
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !u16::try_from(sum).expect("carries folded into 16 bits")
}

/// Fails early with a clear message when ping sockets are not allowed.
pub fn check_permission() -> Result<()> {
    match Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::ICMPV4)) {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => bail!(
            "ICMP ping sockets are not allowed for this user. Run \
             `sudo sysctl -w net.ipv4.ping_group_range=\"0 2147483647\"`"
        ),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_checksum_verifies() {
        let p = echo_request(ECHO_REQUEST_V4, 0x1234);
        assert_eq!(p[0], 8);
        assert_eq!(&p[6..8], &[0x12, 0x34]);
        // A packet that includes its own checksum sums to zero.
        assert_eq!(checksum(&p), 0);
    }

    #[test]
    fn checksum_matches_rfc1071_example() {
        // Example from RFC 1071 section 3: sum 0xddf2, checksum 0x220d.
        assert_eq!(
            checksum(&[0x00, 0x01, 0xf2, 0x03, 0xf4, 0xf5, 0xf6, 0xf7]),
            0x220d
        );
    }

    #[test]
    fn reply_matching() {
        let mut r = echo_request(ECHO_REPLY_V4, 7);
        assert!(is_reply_to(&r, ECHO_REPLY_V4, 7));
        assert!(!is_reply_to(&r, ECHO_REPLY_V4, 8));
        r[0] = ECHO_REQUEST_V4;
        assert!(!is_reply_to(&r, ECHO_REPLY_V4, 7));
        assert!(!is_reply_to(&r[..4], ECHO_REPLY_V4, 7));
    }

    #[tokio::test]
    #[ignore = "needs ping sockets allowed by net.ipv4.ping_group_range"]
    async fn pings_localhost() {
        let rtt = ping(IpAddr::from([127, 0, 0, 1]), 1, Duration::from_secs(1)).await;
        assert!(rtt.unwrap().is_some());
    }
}
