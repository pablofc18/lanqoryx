//! AF_PACKET socket bound to the LAN interface: receives ARP, DHCP and mDNS
//! frames (filtered in the kernel with classic BPF) and sends ARP requests.
//! Needs CAP_NET_RAW. It sees frames before netfilter, so a host firewall
//! that drops inbound mDNS or SSDP does not hide them.

use std::io;
use std::mem::{size_of, size_of_val, zeroed};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

use tokio::io::Interest;
use tokio::io::unix::AsyncFd;

const ETH_P_ALL: u16 = 0x0003;

/// Classic BPF: keep ARP, plus unfragmented IPv4 UDP to ports 67/68 (DHCP)
/// or from port 5353 (mDNS). Everything else stays in the kernel.
const FILTER: [libc::sock_filter; 15] = [
    op(0x28, 0, 0, 12),      //  0: A = ethertype
    op(0x15, 11, 0, 0x0806), //  1: ARP -> accept
    op(0x15, 0, 11, 0x0800), //  2: not IPv4 -> drop
    op(0x30, 0, 0, 23),      //  3: A = IP protocol
    op(0x15, 0, 9, 17),      //  4: not UDP -> drop
    op(0x28, 0, 0, 20),      //  5: A = flags + fragment offset
    op(0x45, 7, 0, 0x1fff),  //  6: fragment -> drop
    op(0xb1, 0, 0, 14),      //  7: X = IP header length
    op(0x48, 0, 0, 16),      //  8: A = UDP destination port
    op(0x15, 3, 0, 67),      //  9: DHCP server -> accept
    op(0x15, 2, 0, 68),      // 10: DHCP client -> accept
    op(0x48, 0, 0, 14),      // 11: A = UDP source port
    op(0x15, 0, 1, 5353),    // 12: mDNS -> accept, else drop
    op(0x06, 0, 0, 0x40000), // 13: accept
    op(0x06, 0, 0, 0),       // 14: drop
];

const fn op(code: u16, jt: u8, jf: u8, k: u32) -> libc::sock_filter {
    libc::sock_filter { code, jt, jf, k }
}

pub struct RawSocket {
    fd: AsyncFd<OwnedFd>,
}

impl RawSocket {
    /// Opens the socket on `ifindex`. Fails with `PermissionDenied` without CAP_NET_RAW.
    pub fn open(ifindex: u32) -> io::Result<Self> {
        let proto = ETH_P_ALL.to_be();
        // SAFETY: plain syscall; the fd is owned right after.
        let raw = unsafe {
            libc::socket(
                libc::AF_PACKET,
                libc::SOCK_RAW | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
                i32::from(proto),
            )
        };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` is a fresh, valid descriptor nobody else owns.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };

        // Attach the filter before binding so no unfiltered frame is queued.
        let prog = libc::sock_fprog {
            len: FILTER.len() as u16,
            filter: FILTER.as_ptr().cast_mut(),
        };
        // SAFETY: `prog` points to a valid program for the duration of the call.
        check(unsafe {
            libc::setsockopt(
                fd.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_ATTACH_FILTER,
                (&raw const prog).cast(),
                size_of_val(&prog) as libc::socklen_t,
            )
        })?;

        // SAFETY: zeroed sockaddr_ll is a valid starting value.
        let mut addr: libc::sockaddr_ll = unsafe { zeroed() };
        addr.sll_family = libc::AF_PACKET as u16;
        addr.sll_protocol = proto;
        addr.sll_ifindex = ifindex as i32;
        // SAFETY: `addr` is a valid sockaddr_ll of the size given.
        check(unsafe {
            libc::bind(
                fd.as_raw_fd(),
                (&raw const addr).cast(),
                size_of::<libc::sockaddr_ll>() as libc::socklen_t,
            )
        })?;

        // SAFETY: an OwnedFd keeps its descriptor open and unchanged until dropped.
        let fd = unsafe { AsyncFd::register(fd) }?;
        Ok(Self { fd })
    }

    /// Receives one frame into `buf`, returning its length.
    pub async fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        self.fd
            .async_io(Interest::READABLE, |fd| {
                // SAFETY: `buf` is valid for writes of its length.
                let n =
                    unsafe { libc::recv(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) };
                if n < 0 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(n as usize)
                }
            })
            .await
    }

    /// Sends a complete Ethernet frame out of the bound interface.
    pub async fn send(&self, frame: &[u8]) -> io::Result<()> {
        self.fd
            .async_io(Interest::WRITABLE, |fd| {
                // SAFETY: `frame` is valid for reads of its length.
                let n =
                    unsafe { libc::send(fd.as_raw_fd(), frame.as_ptr().cast(), frame.len(), 0) };
                if n < 0 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            })
            .await
    }
}

fn check(ret: libc::c_int) -> io::Result<()> {
    if ret < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inventory::mac::Mac;
    use crate::inventory::packet::tests::{PHONE, arp, udp_frame};

    /// Minimal interpreter for the opcodes `FILTER` uses, so the hand-written
    /// jump offsets are checked against real frames.
    fn run(prog: &[libc::sock_filter], pkt: &[u8]) -> u32 {
        let (mut a, mut x, mut pc) = (0u32, 0u32, 0usize);
        let byte = |o: usize| u32::from(*pkt.get(o).unwrap_or(&0));
        let half = |o: usize| (byte(o) << 8) | byte(o + 1);
        loop {
            let i = prog[pc];
            let k = i.k as usize;
            pc += 1;
            match i.code {
                0x28 => a = half(k),
                0x30 => a = byte(k),
                0x48 => a = half(x as usize + k),
                0xb1 => x = (byte(k) & 0x0f) * 4,
                0x15 | 0x45 => {
                    let hit = if i.code == 0x15 {
                        a == i.k
                    } else {
                        a & i.k != 0
                    };
                    pc += usize::from(if hit { i.jt } else { i.jf });
                }
                0x06 => return i.k,
                c => panic!("opcode {c:#x} not modelled"),
            }
        }
    }

    #[test]
    fn filter_accepts_what_we_parse_and_drops_the_rest() {
        let accept = |f: &[u8]| run(&FILTER, f) > 0;
        assert!(accept(&arp(1, PHONE, [192, 168, 1, 2], [192, 168, 1, 1])));
        assert!(accept(&udp_frame(PHONE, [0; 4], [255; 4], 68, 67, b"x")));
        assert!(accept(&udp_frame(
            PHONE,
            [192, 168, 1, 1],
            [255; 4],
            67,
            68,
            b"x"
        )));
        assert!(accept(&udp_frame(
            PHONE,
            [192, 168, 1, 9],
            [224, 0, 0, 251],
            5353,
            5353,
            b"x"
        )));

        assert!(!accept(&udp_frame(
            PHONE,
            [192, 168, 1, 9],
            [1, 1, 1, 1],
            40000,
            53,
            b"x"
        )));
        // A query *to* 5353 from an ephemeral port is not a response.
        assert!(!accept(&udp_frame(
            PHONE,
            [192, 168, 1, 9],
            [224, 0, 0, 251],
            40000,
            5353,
            b"x"
        )));
        let mut tcp = udp_frame(PHONE, [192, 168, 1, 9], [1, 1, 1, 1], 67, 67, b"x");
        tcp[23] = 6;
        assert!(!accept(&tcp));
        let mut frag = udp_frame(PHONE, [192, 168, 1, 9], [255; 4], 68, 67, b"x");
        frag[21] = 0x10; // fragment offset != 0
        assert!(!accept(&frag));
        let mut ipv6 = arp(1, Mac::BROADCAST, [0; 4], [0; 4]);
        ipv6[12..14].copy_from_slice(&0x86ddu16.to_be_bytes());
        assert!(!accept(&ipv6));
    }
}
