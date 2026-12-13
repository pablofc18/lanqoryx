//! Turns captured Ethernet frames into observations about devices.
//! Pure functions over byte slices, so every parser is unit tested with
//! hand-built frames.

use std::net::Ipv4Addr;

use etherparse::{LinkSlice, NetSlice, SlicedPacket, TransportSlice};
use hickory_proto::op::Message;
use hickory_proto::rr::{Name, RData};

use super::mac::Mac;

pub const DHCP_SERVER_PORT: u16 = 67;
pub const DHCP_CLIENT_PORT: u16 = 68;
pub const MDNS_PORT: u16 = 5353;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Neighbor,
    Arp,
    Dhcp,
    Mdns,
}

/// Something learned about one device from one packet or table entry.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Observation {
    pub mac: Option<Mac>,
    pub ip: Option<Ipv4Addr>,
    pub source: Option<Source>,
    pub hostname: Option<String>,
    /// DHCP option 61: stable across MAC randomization on some clients.
    pub client_id: Option<String>,
    /// DHCP option 60, e.g. "android-dhcp-14" or "MSFT 5.0".
    pub vendor_class: Option<String>,
    /// DHCP option 55 as "1,3,6,15,...": fingerprints the OS.
    pub dhcp_fingerprint: Option<String>,
    /// Friendly names announced over mDNS, e.g. "Living Room TV".
    pub mdns_names: Vec<String>,
    /// mDNS service types, e.g. "_googlecast._tcp".
    pub services: Vec<String>,
}

impl Observation {
    fn new(mac: Mac, ip: Option<Ipv4Addr>, source: Source) -> Self {
        Self {
            mac: Some(mac),
            ip,
            source: Some(source),
            ..Default::default()
        }
    }
}

/// Parses one Ethernet frame. Returns `None` for anything uninteresting.
pub fn parse_frame(frame: &[u8]) -> Option<Observation> {
    let sliced = SlicedPacket::from_ethernet(frame).ok()?;
    let Some(LinkSlice::Ethernet2(eth)) = &sliced.link else {
        return None;
    };
    let src_mac = Mac(eth.source());

    match (&sliced.net, &sliced.transport) {
        (Some(NetSlice::Arp(arp)), _) => {
            let mac = Mac::from_slice(arp.sender_hw_addr())?;
            let ip: [u8; 4] = arp.sender_protocol_addr().try_into().ok()?;
            let ip = Ipv4Addr::from(ip);
            // ARP probes (RFC 5227) come from 0.0.0.0 while a device checks an address.
            let ip = (!ip.is_unspecified()).then_some(ip);
            mac.is_device()
                .then(|| Observation::new(mac, ip, Source::Arp))
        }
        (Some(NetSlice::Ipv4(ipv4)), Some(TransportSlice::Udp(udp))) => {
            let src_ip = ipv4.header().source_addr();
            let (sport, dport) = (udp.source_port(), udp.destination_port());
            if dport == DHCP_SERVER_PORT || dport == DHCP_CLIENT_PORT {
                parse_dhcp(udp.payload())
            } else if sport == MDNS_PORT {
                parse_mdns(src_mac, src_ip, udp.payload())
            } else {
                None
            }
        }
        _ => None,
    }
}

const DHCP_MAGIC: [u8; 4] = [99, 130, 83, 99];

/// Parses a BOOTP/DHCP message (RFC 2131/2132). Requests describe the client;
/// server ACKs tell which address it got.
pub fn parse_dhcp(p: &[u8]) -> Option<Observation> {
    if p.len() < 240 || p[236..240] != DHCP_MAGIC {
        return None;
    }
    let op = p[0];
    let (htype, hlen) = (p[1], p[2]);
    if htype != 1 || hlen != 6 {
        return None;
    }
    let mac = Mac::from_slice(&p[28..34])?;
    if !mac.is_device() {
        return None;
    }
    let ciaddr = Ipv4Addr::new(p[12], p[13], p[14], p[15]);
    let yiaddr = Ipv4Addr::new(p[16], p[17], p[18], p[19]);

    let mut obs = Observation::new(mac, None, Source::Dhcp);
    let mut msg_type = 0u8;
    let mut requested = None;
    let mut opts = &p[240..];
    while let Some((&code, rest)) = opts.split_first() {
        match code {
            0 => {
                opts = rest;
                continue;
            }
            255 => break,
            _ => {}
        }
        let (&len, rest) = rest.split_first()?;
        let val = rest.get(..len as usize)?;
        opts = &rest[len as usize..];
        match code {
            12 => obs.hostname = clean_text(val),
            50 if val.len() == 4 => requested = Some(Ipv4Addr::new(val[0], val[1], val[2], val[3])),
            53 if len == 1 => msg_type = val[0],
            55 => {
                let list: Vec<String> = val.iter().map(u8::to_string).collect();
                obs.dhcp_fingerprint = Some(list.join(","));
            }
            60 => obs.vendor_class = clean_text(val),
            61 => obs.client_id = Some(hex(val)),
            _ => {}
        }
    }

    obs.ip = match (op, msg_type) {
        // ACK from the server: the address the client now holds.
        (2, 5) => Some(yiaddr),
        (2, _) => return None,
        // Client messages: its current address, or the one it asks for.
        _ => Some(ciaddr).filter(|ip| !ip.is_unspecified()).or(requested),
    };
    if op == 2 {
        // Server replies carry no client identity besides the MAC.
        obs.hostname = None;
        obs.vendor_class = None;
        obs.dhcp_fingerprint = None;
        obs.client_id = None;
    }
    Some(obs)
}

/// Parses an mDNS response (RFC 6762/6763) for host names, friendly
/// instance names and service types.
pub fn parse_mdns(mac: Mac, src_ip: Ipv4Addr, p: &[u8]) -> Option<Observation> {
    if !mac.is_device() {
        return None;
    }
    let msg = Message::from_vec(p).ok()?;
    let mut obs = Observation::new(mac, Some(src_ip), Source::Mdns);
    let mut any = false;

    for rec in msg.answers.iter().chain(&msg.additionals) {
        let owner = labels(&rec.name);
        match &rec.data {
            RData::A(a) if a.0 == src_ip => {
                if let Some(host) = local_host(&owner) {
                    obs.hostname.get_or_insert(host);
                    any = true;
                }
            }
            // "_googlecast._tcp.local" -> "Living Room TV._googlecast._tcp.local"
            RData::PTR(ptr) if owner.len() == 3 && service_type(&owner).is_some() => {
                if owner[0] == "_services" {
                    continue; // service enumeration, says nothing about this host
                }
                push_unique(&mut obs.services, service_type(&owner).unwrap_or_default());
                let target = labels(&ptr.0);
                if target.len() == 4 && target[1..] == owner[..] {
                    push_name(&mut obs.mdns_names, &owner, &target[0]);
                }
                any = true;
            }
            // "Living Room TV._googlecast._tcp.local" -> host + port
            RData::SRV(srv) if owner.len() == 4 => {
                if let Some(service) = service_type(&owner[1..]) {
                    push_unique(&mut obs.services, service);
                    push_name(&mut obs.mdns_names, &owner[1..], &owner[0]);
                    any = true;
                }
                if let Some(host) = local_host(&labels(&srv.target)) {
                    obs.hostname.get_or_insert(host);
                }
            }
            _ => {}
        }
    }
    any.then_some(obs)
}

/// The raw labels of a name, so spaces and dots inside a label are kept as-is.
fn labels(name: &Name) -> Vec<String> {
    name.iter()
        .map(|l| String::from_utf8_lossy(l).into_owned())
        .collect()
}

/// `_googlecast._tcp` from `["_googlecast", "_tcp", "local"]`.
fn service_type(l: &[String]) -> Option<String> {
    match l {
        [svc, proto, local]
            if svc.starts_with('_')
                && matches!(proto.as_str(), "_tcp" | "_udp")
                && local == "local" =>
        {
            Some(format!("{svc}.{proto}"))
        }
        _ => None,
    }
}

/// `macbook-pro` from `["macbook-pro", "local"]`.
fn local_host(l: &[String]) -> Option<String> {
    match l {
        [host, local] if local == "local" && !host.is_empty() => Some(host.clone()),
        _ => None,
    }
}

/// Services whose instance name is the name of the device itself, such as
/// "Living Room TV". Others name something the device runs ("phpMyAdmin on
/// greg-iMac" for `_http._tcp`) or carry ids ("A1B2C3D4E5F6@Kitchen" for
/// `_raop._tcp`), so they never name a device.
const DEVICE_NAMING_SERVICES: &[&str] = &[
    "_airplay._tcp",
    "_companion-link._tcp",
    "_googlecast._tcp",
    "_spotify-connect._tcp",
    "_androidtvremote2._tcp",
    "_amzn-wplay._tcp",
    "_sonos._tcp",
    "_hap._tcp",
    "_ipp._tcp",
    "_printer._tcp",
    "_scanner._tcp",
    "_smb._tcp",
    "_device-info._tcp",
];

/// Records `instance` as a device name if its service names devices and the
/// name is meant for people. `service` is the labels after the instance.
fn push_name(names: &mut Vec<String>, service: &[String], instance: &str) {
    let names_device =
        service_type(service).is_some_and(|s| DEVICE_NAMING_SERVICES.contains(&s.as_str()));
    if names_device && is_friendly(instance) {
        push_unique(names, instance.to_owned());
    }
}

/// Whether a name a device announces is meant for people. Some names are
/// generated ids, such as Android's mDNS instance
/// `nearby-presence-nsd-75933f6d-51e6-482f-9324-495860a0857f` or a phone's DHCP
/// host name `76d98970-a226-4d7d-9f52-7829a878c353`: a run of 16 or more hex
/// digits, dashes ignored, with at least one digit in it.
pub fn is_friendly(name: &str) -> bool {
    let (mut run, mut digits) = (0, false);
    for c in name.chars() {
        if c == '-' {
            continue;
        }
        if c.is_ascii_hexdigit() {
            run += 1;
            digits |= c.is_ascii_digit();
            if run >= 16 && digits {
                return false;
            }
        } else {
            (run, digits) = (0, false);
        }
    }
    true
}

fn push_unique(v: &mut Vec<String>, s: String) {
    if !v.contains(&s) {
        v.push(s);
    }
}

fn clean_text(b: &[u8]) -> Option<String> {
    let s = String::from_utf8_lossy(b);
    let s = s.trim_matches(|c: char| c == '\0' || c.is_whitespace());
    (!s.is_empty()).then(|| s.chars().filter(|c| !c.is_control()).collect())
}

fn hex(b: &[u8]) -> String {
    use std::fmt::Write;
    b.iter()
        .fold(String::with_capacity(b.len() * 2), |mut s, x| {
            let _ = write!(s, "{x:02x}");
            s
        })
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use hickory_proto::op::{MessageType, OpCode};
    use hickory_proto::rr::Record;
    use hickory_proto::rr::rdata::{A, PTR, SRV};

    pub const PHONE: Mac = Mac([0x3c, 0x22, 0xfb, 0x01, 0x02, 0x03]);

    pub fn ethernet(src: Mac, ethertype: u16, payload: &[u8]) -> Vec<u8> {
        let mut f = Vec::new();
        f.extend_from_slice(&Mac::BROADCAST.0);
        f.extend_from_slice(&src.0);
        f.extend_from_slice(&ethertype.to_be_bytes());
        f.extend_from_slice(payload);
        f
    }

    pub fn arp(op: u16, sha: Mac, spa: [u8; 4], tpa: [u8; 4]) -> Vec<u8> {
        let mut a = vec![0, 1, 8, 0, 6, 4];
        a.extend_from_slice(&op.to_be_bytes());
        a.extend_from_slice(&sha.0);
        a.extend_from_slice(&spa);
        a.extend_from_slice(&[0; 6]);
        a.extend_from_slice(&tpa);
        ethernet(sha, 0x0806, &a)
    }

    pub fn udp_frame(
        src: Mac,
        sip: [u8; 4],
        dip: [u8; 4],
        sport: u16,
        dport: u16,
        payload: &[u8],
    ) -> Vec<u8> {
        let builder = etherparse::PacketBuilder::ethernet2(src.0, Mac::BROADCAST.0)
            .ipv4(sip, dip, 64)
            .udp(sport, dport);
        let mut out = Vec::new();
        builder.write(&mut out, payload).unwrap();
        out
    }

    pub fn dhcp(op: u8, mac: Mac, yiaddr: [u8; 4], options: &[(u8, &[u8])]) -> Vec<u8> {
        let mut p = vec![0u8; 240];
        p[0] = op;
        p[1] = 1;
        p[2] = 6;
        p[16..20].copy_from_slice(&yiaddr);
        p[28..34].copy_from_slice(&mac.0);
        p[236..240].copy_from_slice(&DHCP_MAGIC);
        for (code, val) in options {
            p.push(*code);
            p.push(u8::try_from(val.len()).expect("DHCP options hold at most 255 bytes"));
            p.extend_from_slice(val);
        }
        p.push(255);
        p
    }

    #[test]
    fn arp_reply_and_probe() {
        let o = parse_frame(&arp(2, PHONE, [192, 168, 1, 50], [192, 168, 1, 43])).unwrap();
        assert_eq!(o.mac, Some(PHONE));
        assert_eq!(o.ip, Some(Ipv4Addr::new(192, 168, 1, 50)));
        assert_eq!(o.source, Some(Source::Arp));

        let probe = parse_frame(&arp(1, PHONE, [0, 0, 0, 0], [192, 168, 1, 50])).unwrap();
        assert_eq!(probe.ip, None);
    }

    #[test]
    fn dhcp_request_describes_the_client() {
        let payload = dhcp(
            1,
            PHONE,
            [0; 4],
            &[
                (53, &[3]),
                (50, &[192, 168, 1, 77]),
                (12, b"Pixel-8"),
                (60, b"android-dhcp-14"),
                (55, &[1, 3, 6, 15, 26, 28, 51, 58, 59, 43]),
                (61, &[1, 0x3c, 0x22, 0xfb, 1, 2, 3]),
            ],
        );
        let frame = udp_frame(PHONE, [0; 4], [255; 4], 68, 67, &payload);
        let o = parse_frame(&frame).unwrap();
        assert_eq!(o.mac, Some(PHONE));
        assert_eq!(o.ip, Some(Ipv4Addr::new(192, 168, 1, 77)));
        assert_eq!(o.hostname.as_deref(), Some("Pixel-8"));
        assert_eq!(o.vendor_class.as_deref(), Some("android-dhcp-14"));
        assert_eq!(
            o.dhcp_fingerprint.as_deref(),
            Some("1,3,6,15,26,28,51,58,59,43")
        );
        assert_eq!(o.client_id.as_deref(), Some("013c22fb010203"));
    }

    #[test]
    fn dhcp_ack_gives_the_assigned_address() {
        let router = Mac([0x4c, 0xab, 0xf8, 0, 0, 1]);
        let payload = dhcp(2, PHONE, [192, 168, 1, 77], &[(53, &[5])]);
        let frame = udp_frame(router, [192, 168, 1, 1], [255; 4], 67, 68, &payload);
        let o = parse_frame(&frame).unwrap();
        assert_eq!(o.mac, Some(PHONE));
        assert_eq!(o.ip, Some(Ipv4Addr::new(192, 168, 1, 77)));
        // An OFFER is not an assignment.
        let offer = dhcp(2, PHONE, [192, 168, 1, 77], &[(53, &[2])]);
        assert!(parse_dhcp(&offer).is_none());
    }

    #[test]
    fn dhcp_rejects_garbage() {
        assert!(parse_dhcp(&[0; 100]).is_none());
        let mut truncated = dhcp(1, PHONE, [0; 4], &[(12, b"name")]);
        truncated.truncate(243);
        // Truncated option: no panic, no result.
        assert!(parse_dhcp(&truncated).is_none());
    }

    fn mdns_response(records: Vec<Record>) -> Vec<u8> {
        let mut m = Message::new(0, MessageType::Response, OpCode::Query);
        m.answers = records;
        m.to_vec().unwrap()
    }

    #[test]
    fn service_instance_names_do_not_name_the_device() {
        let ip = Ipv4Addr::new(192, 168, 1, 45);
        let inst =
            Name::from_labels([&b"phpMyAdmin on greg-iMac"[..], b"_http", b"_tcp", b"local"])
                .unwrap();
        let host = Name::from_ascii("greg-iMac.local.").unwrap();
        let payload = mdns_response(vec![
            Record::from_rdata(inst, 120, RData::SRV(SRV::new(0, 0, 80, host.clone()))),
            Record::from_rdata(host, 120, RData::A(A(ip))),
        ]);
        let frame = udp_frame(PHONE, ip.octets(), [224, 0, 0, 251], 5353, 5353, &payload);
        let o = parse_frame(&frame).unwrap();
        assert_eq!(o.hostname.as_deref(), Some("greg-iMac"));
        assert_eq!(o.services, vec!["_http._tcp".to_string()]);
        assert_eq!(o.mdns_names, Vec::<String>::new());
    }

    #[test]
    fn generated_instance_names_are_not_friendly() {
        assert!(is_friendly("Living Room TV"));
        assert!(is_friendly("HP LaserJet Pro [A1B2C3]"));
        assert!(is_friendly("face-bead-cafe-dead-beef"));
        assert!(!is_friendly(
            "nearby-presence-nsd-75933f6d-51e6-482f-9324-495860a0857f"
        ));
        assert!(!is_friendly("Chromecast-3f2a9c41b7d84e06a5c1d2e3f4a5b6c7"));
    }

    #[test]
    fn mdns_names_and_services() {
        let ip = Ipv4Addr::new(192, 168, 1, 60);
        let svc = Name::from_ascii("_googlecast._tcp.local.").unwrap();
        let inst =
            Name::from_labels([&b"Living Room TV"[..], b"_googlecast", b"_tcp", b"local"]).unwrap();
        let host = Name::from_ascii("chromecast-abc.local.").unwrap();
        let payload = mdns_response(vec![
            Record::from_rdata(svc.clone(), 120, RData::PTR(PTR(inst.clone()))),
            Record::from_rdata(inst, 120, RData::SRV(SRV::new(0, 0, 8009, host.clone()))),
            Record::from_rdata(host, 120, RData::A(A(ip))),
        ]);
        let frame = udp_frame(PHONE, ip.octets(), [224, 0, 0, 251], 5353, 5353, &payload);
        let o = parse_frame(&frame).unwrap();
        assert_eq!(o.ip, Some(ip));
        assert_eq!(o.hostname.as_deref(), Some("chromecast-abc"));
        assert_eq!(o.services, vec!["_googlecast._tcp".to_string()]);
        assert_eq!(o.mdns_names, vec!["Living Room TV".to_string()]);
    }

    #[test]
    fn mdns_service_enumeration_is_not_a_service() {
        let ip = Ipv4Addr::new(192, 168, 1, 61);
        let payload = mdns_response(vec![Record::from_rdata(
            Name::from_ascii("_services._dns-sd._udp.local.").unwrap(),
            120,
            RData::PTR(PTR(Name::from_ascii("_airplay._tcp.local.").unwrap())),
        )]);
        assert!(parse_mdns(PHONE, ip, &payload).is_none());
    }

    #[test]
    fn helpers() {
        let l = |s: &str| s.split('.').map(String::from).collect::<Vec<_>>();
        assert_eq!(
            service_type(&l("_ipp._tcp.local")),
            Some("_ipp._tcp".into())
        );
        assert_eq!(service_type(&l("example.com.x")), None);
        assert_eq!(local_host(&l("mac.local")), Some("mac".into()));
        assert_eq!(local_host(&l("a.b.local")), None);
        assert_eq!(clean_text(b"  name\0"), Some("name".into()));
        assert_eq!(clean_text(b"\0"), None);
    }
}
