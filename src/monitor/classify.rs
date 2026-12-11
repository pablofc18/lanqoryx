//! Turns raw probe rounds into a network status, with hysteresis so a single
//! lost packet never opens an incident and a single good round never closes one.

use serde::Serialize;

/// Ordered by severity: a higher variant hides the ones below it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Ok,
    /// Everything answers, but slowly, or HTTPS fails.
    Degraded,
    /// The internet answers pings but names do not resolve.
    DnsDown,
    /// The router answers but nothing past it does: the ISP side.
    IspDown,
    /// Not even the router answers: cable, switch, WiFi or the router itself.
    LanDown,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Ok => "ok",
            Status::Degraded => "degraded",
            Status::DnsDown => "dns_down",
            Status::IspDown => "isp_down",
            Status::LanDown => "lan_down",
        }
    }
}

/// The outcome of one probe round, already reduced to what classification needs.
#[derive(Debug, Clone, Copy, Default)]
pub struct Round {
    pub gateway_rtt_ms: Option<f64>,
    /// Best RTT among the WAN targets; `None` when none answered.
    pub wan_rtt_ms: Option<f64>,
    pub dns_ok: bool,
    pub http_ok: bool,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Thresholds {
    pub lan_degraded_ms: f64,
    pub wan_degraded_ms: f64,
}

/// Classifies a single round, without memory.
pub fn instant(r: &Round, t: &Thresholds) -> Status {
    match (r.gateway_rtt_ms, r.wan_rtt_ms) {
        // Some routers drop pings to themselves, so a silent gateway only
        // means "LAN down" when the internet is silent too.
        (None, None) => Status::LanDown,
        (Some(_), None) => Status::IspDown,
        (gw, Some(wan)) => {
            if !r.dns_ok {
                Status::DnsDown
            } else if !r.http_ok
                || wan > t.wan_degraded_ms
                || gw.is_some_and(|g| g > t.lan_degraded_ms)
            {
                Status::Degraded
            } else {
                Status::Ok
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Transition {
    pub from: Status,
    pub to: Status,
}

/// Debounces instant statuses into a confirmed status.
#[derive(Debug)]
pub struct Classifier {
    confirmed: Status,
    open_after: u32,
    close_after: u32,
    ok_streak: u32,
    bad_streak: u32,
    worst: Status,
    last: Status,
    same_streak: u32,
}

impl Classifier {
    pub fn new(open_after: u32, close_after: u32) -> Self {
        Self {
            confirmed: Status::Ok,
            open_after: open_after.max(1),
            close_after: close_after.max(1),
            ok_streak: 0,
            bad_streak: 0,
            worst: Status::Ok,
            last: Status::Ok,
            same_streak: 0,
        }
    }

    pub fn confirmed(&self) -> Status {
        self.confirmed
    }

    /// Feeds one instant status; returns a transition when the confirmed status changes.
    pub fn push(&mut self, s: Status) -> Option<Transition> {
        if s == self.last {
            self.same_streak += 1;
        } else {
            self.last = s;
            self.same_streak = 1;
        }

        let target = if s == Status::Ok {
            self.ok_streak += 1;
            self.bad_streak = 0;
            self.worst = Status::Ok;
            (self.confirmed != Status::Ok && self.ok_streak >= self.close_after)
                .then_some(Status::Ok)
        } else {
            self.ok_streak = 0;
            self.bad_streak += 1;
            self.worst = self.worst.max(s);
            if self.confirmed == Status::Ok {
                // From healthy: open once bad rounds pile up, even if their
                // kind flickers (e.g. LAN down then ISP down while the router reboots).
                (self.bad_streak >= self.open_after).then_some(self.worst)
            } else {
                // Already in an incident: switch kind only when the new one is stable.
                (s != self.confirmed && self.same_streak >= self.open_after).then_some(s)
            }
        };

        let to = target?;
        let from = self.confirmed;
        self.confirmed = to;
        self.bad_streak = 0;
        self.worst = Status::Ok;
        Some(Transition { from, to })
    }
}

#[cfg(test)]
mod tests {
    use super::Status::*;
    use super::*;

    const T: Thresholds = Thresholds {
        lan_degraded_ms: 20.0,
        wan_degraded_ms: 150.0,
    };

    fn round(gw: Option<f64>, wan: Option<f64>, dns: bool, http: bool) -> Round {
        Round {
            gateway_rtt_ms: gw,
            wan_rtt_ms: wan,
            dns_ok: dns,
            http_ok: http,
        }
    }

    #[test]
    fn instant_classification() {
        assert_eq!(instant(&round(Some(1.0), Some(12.0), true, true), &T), Ok);
        assert_eq!(instant(&round(None, None, false, false), &T), LanDown);
        assert_eq!(instant(&round(Some(1.0), None, false, false), &T), IspDown);
        assert_eq!(
            instant(&round(Some(1.0), Some(12.0), false, true), &T),
            DnsDown
        );
        assert_eq!(
            instant(&round(Some(1.0), Some(400.0), true, true), &T),
            Degraded
        );
        assert_eq!(
            instant(&round(Some(60.0), Some(12.0), true, true), &T),
            Degraded
        );
        assert_eq!(
            instant(&round(Some(1.0), Some(12.0), true, false), &T),
            Degraded
        );
    }

    #[test]
    fn gateway_that_ignores_ping_is_not_an_outage() {
        assert_eq!(instant(&round(None, Some(12.0), true, true), &T), Ok);
    }

    fn feed(c: &mut Classifier, seq: &[Status]) -> Vec<Transition> {
        seq.iter().filter_map(|s| c.push(*s)).collect()
    }

    #[test]
    fn single_blip_is_ignored() {
        let mut c = Classifier::new(3, 3);
        assert!(feed(&mut c, &[Ok, IspDown, Ok, IspDown, IspDown, Ok]).is_empty());
        assert_eq!(c.confirmed(), Ok);
    }

    #[test]
    fn opens_and_closes_with_hysteresis() {
        let mut c = Classifier::new(3, 2);
        let t = feed(&mut c, &[IspDown, IspDown, IspDown, Ok, IspDown, Ok, Ok]);
        assert_eq!(
            t,
            vec![
                Transition {
                    from: Ok,
                    to: IspDown
                },
                Transition {
                    from: IspDown,
                    to: Ok
                },
            ]
        );
    }

    #[test]
    fn flickering_kinds_open_with_the_worst() {
        let mut c = Classifier::new(3, 3);
        let t = feed(&mut c, &[IspDown, LanDown, IspDown]);
        assert_eq!(
            t,
            vec![Transition {
                from: Ok,
                to: LanDown
            }]
        );
    }

    #[test]
    fn kind_changes_inside_an_incident_need_stability() {
        let mut c = Classifier::new(2, 2);
        feed(&mut c, &[LanDown, LanDown]);
        assert_eq!(c.confirmed(), LanDown);
        assert!(feed(&mut c, &[IspDown, LanDown, IspDown]).is_empty());
        let t = feed(&mut c, &[IspDown]);
        assert_eq!(
            t,
            vec![Transition {
                from: LanDown,
                to: IspDown
            }]
        );
    }
}
