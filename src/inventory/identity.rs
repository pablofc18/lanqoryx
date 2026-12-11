//! Folds observations into devices. A device can own several MACs: phones
//! and laptops use a randomized ("private") MAC per network and may rotate
//! it, so a new random MAC is attached to an existing device when its DHCP
//! client identifier or a distinctive host name matches.

use std::collections::HashMap;

use serde::Serialize;

use super::mac::Mac;
use super::packet::Observation;

#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
pub struct Device {
    pub id: i64,
    pub first_seen: i64,
    pub last_seen: i64,
    pub ip: Option<String>,
    pub hostname: Option<String>,
    /// Friendly mDNS instance name, e.g. "Living Room TV".
    pub mdns_name: Option<String>,
    /// Comma-separated mDNS service types.
    pub services: String,
    pub vendor: Option<String>,
    pub vendor_class: Option<String>,
    pub dhcp_fingerprint: Option<String>,
    pub client_id: Option<String>,
    pub random_mac: bool,
    /// Name given by the user.
    pub label: Option<String>,
    /// The user confirmed this device belongs here.
    pub known: bool,
}

/// What an observation changed.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub device_id: i64,
    pub is_new: bool,
    /// A MAC seen for the first time, attached to this device.
    pub new_mac: Option<Mac>,
    /// Any persisted field other than `last_seen` changed.
    pub fields_changed: bool,
}

/// Host names too common to identify a single device.
const GENERIC_HOSTNAMES: &[&str] = &[
    "android",
    "galaxy",
    "ipad",
    "iphone",
    "localhost",
    "macbook",
    "macbook-air",
    "macbook-pro",
    "unknown",
    "espressif",
    "raspberrypi",
];

#[derive(Debug, Default)]
pub struct Inventory {
    pub devices: HashMap<i64, Device>,
    pub by_mac: HashMap<Mac, i64>,
    next_id: i64,
}

impl Inventory {
    pub fn load(devices: Vec<Device>, macs: Vec<(Mac, i64)>) -> Self {
        let next_id = devices.iter().map(|d| d.id).max().unwrap_or(0) + 1;
        Self {
            devices: devices.into_iter().map(|d| (d.id, d)).collect(),
            by_mac: macs.into_iter().collect(),
            next_id,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.devices.is_empty()
    }

    /// Applies one observation at time `now` (unix ms).
    pub fn observe(&mut self, obs: &Observation, now: i64) -> Option<Change> {
        let mac = obs.mac.filter(|m| m.is_device())?;

        let (id, is_new, new_mac) = match self.by_mac.get(&mac) {
            Some(id) => (*id, false, None),
            None => {
                if let Some(id) = self.match_randomized(mac, obs) {
                    self.by_mac.insert(mac, id);
                    (id, false, Some(mac))
                } else {
                    let id = self.next_id;
                    self.next_id += 1;
                    self.devices.insert(
                        id,
                        Device {
                            id,
                            first_seen: now,
                            last_seen: now,
                            ip: None,
                            hostname: None,
                            mdns_name: None,
                            services: String::new(),
                            vendor: mac.vendor().map(str::to_string),
                            vendor_class: None,
                            dhcp_fingerprint: None,
                            client_id: None,
                            random_mac: mac.is_locally_administered(),
                            label: None,
                            known: false,
                        },
                    );
                    self.by_mac.insert(mac, id);
                    (id, true, Some(mac))
                }
            }
        };

        let d = self.devices.get_mut(&id).expect("indexed device exists");
        let before = d.clone();
        d.last_seen = d.last_seen.max(now);
        if let Some(ip) = obs.ip {
            d.ip = Some(ip.to_string());
        }
        set_if_some(&mut d.hostname, obs.hostname.as_ref());
        set_if_some(&mut d.vendor_class, obs.vendor_class.as_ref());
        set_if_some(&mut d.dhcp_fingerprint, obs.dhcp_fingerprint.as_ref());
        set_if_some(&mut d.client_id, obs.client_id.as_ref());
        if let Some(name) = obs.mdns_names.first() {
            d.mdns_name = Some(name.clone());
        }
        for svc in &obs.services {
            if !d.services.split(',').any(|s| s == svc) {
                if !d.services.is_empty() {
                    d.services.push(',');
                }
                d.services.push_str(svc);
            }
        }
        if d.vendor.is_none() && !mac.is_locally_administered() {
            d.vendor = mac.vendor().map(str::to_string);
        }

        let fields_changed = {
            let mut a = before.clone();
            a.last_seen = d.last_seen;
            a != *d
        };
        Some(Change {
            device_id: id,
            is_new,
            new_mac,
            fields_changed,
        })
    }

    /// Finds the device a never-seen randomized MAC most likely belongs to.
    fn match_randomized(&self, mac: Mac, obs: &Observation) -> Option<i64> {
        if !mac.is_locally_administered() {
            return None;
        }
        let candidates = || self.devices.values().filter(|d| d.random_mac);
        // DHCP option 61. When it embeds the MAC it changes with the MAC and
        // never matches; opaque identifiers (DUIDs) survive a rotation.
        if let Some(cid) = &obs.client_id
            && let Some(d) = candidates().find(|d| d.client_id.as_deref() == Some(cid))
        {
            return Some(d.id);
        }
        let host = obs.hostname.as_deref()?;
        if GENERIC_HOSTNAMES.contains(&host.to_ascii_lowercase().as_str()) {
            return None;
        }
        let mut same = candidates().filter(|d| {
            d.hostname
                .as_deref()
                .is_some_and(|h| h.eq_ignore_ascii_case(host))
        });
        match (same.next(), same.next()) {
            (Some(d), None) => Some(d.id),
            _ => None, // none, or ambiguous
        }
    }

    /// MACs per device id, for display.
    pub fn macs_of(&self, id: i64) -> Vec<Mac> {
        let mut v: Vec<Mac> = self
            .by_mac
            .iter()
            .filter(|(_, d)| **d == id)
            .map(|(m, _)| *m)
            .collect();
        v.sort();
        v
    }
}

fn set_if_some(slot: &mut Option<String>, value: Option<&String>) {
    if let Some(v) = value
        && slot.as_ref() != Some(v)
    {
        *slot = Some(v.clone());
    }
}

#[cfg(test)]
fn mac_hex(m: Mac) -> String {
    use std::fmt::Write;
    m.0.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;
    use crate::inventory::packet::Source;

    const PRINTER: Mac = Mac([0x00, 0x00, 0x00, 0xaa, 0xbb, 0xcc]); // Xerox OUI
    const RAND_A: Mac = Mac([0xda, 0x01, 0x02, 0x03, 0x04, 0x05]);
    const RAND_B: Mac = Mac([0x6e, 0x09, 0x08, 0x07, 0x06, 0x05]);

    fn obs(mac: Mac) -> Observation {
        Observation {
            mac: Some(mac),
            source: Some(Source::Arp),
            ..Default::default()
        }
    }

    #[test]
    fn new_device_gets_vendor_and_flags() {
        let mut inv = Inventory::default();
        let mut o = obs(PRINTER);
        o.ip = Some(Ipv4Addr::new(192, 168, 1, 20));
        let c = inv.observe(&o, 1000).unwrap();
        assert!(c.is_new);
        assert_eq!(c.new_mac, Some(PRINTER));
        let d = &inv.devices[&c.device_id];
        assert_eq!(d.vendor.as_deref(), Some("XEROX CORPORATION"));
        assert_eq!(d.ip.as_deref(), Some("192.168.1.20"));
        assert!(!d.random_mac);
    }

    #[test]
    fn repeated_sighting_only_moves_last_seen() {
        let mut inv = Inventory::default();
        inv.observe(&obs(PRINTER), 1000);
        let c = inv.observe(&obs(PRINTER), 5000).unwrap();
        assert!(!c.is_new && !c.fields_changed && c.new_mac.is_none());
        assert_eq!(inv.devices[&c.device_id].last_seen, 5000);
        assert_eq!(inv.devices[&c.device_id].first_seen, 1000);
    }

    #[test]
    fn rotated_random_mac_joins_by_hostname() {
        let mut inv = Inventory::default();
        let mut a = obs(RAND_A);
        a.hostname = Some("Pablos-Pixel".into());
        let first = inv.observe(&a, 1000).unwrap();
        let mut b = obs(RAND_B);
        b.hostname = Some("pablos-pixel".into());
        let second = inv.observe(&b, 2000).unwrap();
        assert!(!second.is_new);
        assert_eq!(second.device_id, first.device_id);
        assert_eq!(second.new_mac, Some(RAND_B));
        assert_eq!(inv.macs_of(first.device_id), vec![RAND_B, RAND_A]);
    }

    #[test]
    fn generic_or_ambiguous_hostnames_do_not_merge() {
        let mut inv = Inventory::default();
        let mut a = obs(RAND_A);
        a.hostname = Some("iPhone".into());
        inv.observe(&a, 1000);
        let mut b = obs(RAND_B);
        b.hostname = Some("iPhone".into());
        assert!(inv.observe(&b, 2000).unwrap().is_new);
    }

    #[test]
    fn opaque_client_id_merges_but_mac_based_one_does_not() {
        // Opaque identifier, kept across MAC rotation: same device.
        let mut inv = Inventory::default();
        let mut a = obs(RAND_A);
        a.client_id = Some("ff00112233".into());
        let first = inv.observe(&a, 1000).unwrap();
        let mut b = obs(RAND_B);
        b.client_id = Some("ff00112233".into());
        assert_eq!(inv.observe(&b, 2000).unwrap().device_id, first.device_id);

        let mut inv = Inventory::default();
        let mut a = obs(RAND_A);
        a.client_id = Some(format!("01{}", mac_hex(RAND_A)));
        inv.observe(&a, 1000);
        let mut b = obs(RAND_B);
        // MAC-based identifier: rotates with the MAC, so it cannot link them.
        b.client_id = Some(format!("01{}", mac_hex(RAND_B)));
        assert!(inv.observe(&b, 2000).unwrap().is_new);
    }

    #[test]
    fn vendor_macs_never_merge() {
        let mut inv = Inventory::default();
        let mut a = obs(RAND_A);
        a.hostname = Some("nas".into());
        inv.observe(&a, 1000);
        let mut p = obs(PRINTER);
        p.hostname = Some("nas".into());
        assert!(inv.observe(&p, 2000).unwrap().is_new);
    }

    #[test]
    fn services_accumulate_without_duplicates() {
        let mut inv = Inventory::default();
        let mut o = obs(PRINTER);
        o.services = vec!["_ipp._tcp".into()];
        let id = inv.observe(&o, 1).unwrap().device_id;
        o.services = vec!["_ipp._tcp".into(), "_http._tcp".into()];
        let c = inv.observe(&o, 2).unwrap();
        assert!(c.fields_changed);
        assert_eq!(inv.devices[&id].services, "_ipp._tcp,_http._tcp");
    }

    #[test]
    fn multicast_and_missing_macs_are_ignored() {
        let mut inv = Inventory::default();
        assert!(inv.observe(&obs(Mac::BROADCAST), 1).is_none());
        assert!(inv.observe(&Observation::default(), 1).is_none());
    }
}
