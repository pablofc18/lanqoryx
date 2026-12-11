//! `UPnP` IGD client: finds the router's Internet Gateway Device and asks it
//! which ports devices on the LAN have opened to the internet. Written by
//! hand (SSDP + device description + SOAP), since only four actions are needed.

pub mod audit;
pub mod xml;

use std::collections::HashMap;
use std::fmt::Write;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket as StdUdpSocket};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use reqwest::Url;
use serde::Serialize;
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;

const SSDP: SocketAddr = SocketAddr::new(
    std::net::IpAddr::V4(Ipv4Addr::new(239, 255, 255, 250)),
    1900,
);
const IGD_TARGETS: &[&str] = &[
    "urn:schemas-upnp-org:device:InternetGatewayDevice:1",
    "urn:schemas-upnp-org:device:InternetGatewayDevice:2",
];
const WAN_CONNECTIONS: &[&str] = &[
    "urn:schemas-upnp-org:service:WANIPConnection:2",
    "urn:schemas-upnp-org:service:WANIPConnection:1",
    "urn:schemas-upnp-org:service:WANPPPConnection:1",
];
const WAN_COMMON: &str = "urn:schemas-upnp-org:service:WANCommonInterfaceConfig:1";

/// Error 713 (`SpecifiedArrayIndexInvalid`) ends the port mapping list.
pub const ERR_ARRAY_INDEX_INVALID: u32 = 713;
/// Some routers answer 714 (`NoSuchEntryInArray`) instead.
pub const ERR_NO_SUCH_ENTRY: u32 = 714;
/// Never list more than this many mappings, whatever the router says.
const MAX_MAPPINGS: u32 = 1024;

#[derive(Debug, Clone)]
pub struct Service {
    pub service_type: String,
    pub control_url: Url,
}

#[derive(Debug, Clone)]
pub struct Gateway {
    pub friendly_name: Option<String>,
    pub model: Option<String>,
    pub wan: Service,
    pub wan_common: Option<Service>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PortMapping {
    pub protocol: String,
    pub external_port: u16,
    pub internal_client: String,
    pub internal_port: u16,
    pub description: String,
    pub enabled: bool,
    /// Seconds; 0 means permanent.
    pub lease_secs: u32,
    /// Empty means "any remote host".
    pub remote_host: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpnpError {
    pub code: u32,
    pub description: String,
}

impl std::fmt::Display for UpnpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "UPnP error {} ({})", self.code, self.description)
    }
}

/// Looks for an IGD with SSDP, both multicast and unicast to the gateway.
/// Returns the description URL, preferring one served by `gateway`.
pub async fn discover(local: Ipv4Addr, gateway: Ipv4Addr, wait: Duration) -> Result<Option<Url>> {
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    s.set_nonblocking(true)?;
    s.set_multicast_if_v4(&local)?;
    s.bind(&SocketAddr::from((local, 0)).into())?;
    let sock = UdpSocket::from_std(StdUdpSocket::from(s))?;

    for st in IGD_TARGETS {
        let msg = m_search(&SSDP.to_string(), st);
        sock.send_to(msg.as_bytes(), SSDP).await?;
        let uni = SocketAddr::from((gateway, 1900));
        sock.send_to(m_search(&uni.to_string(), st).as_bytes(), uni)
            .await?;
    }

    let mut found: Option<Url> = None;
    let mut buf = [0u8; 2048];
    let deadline = tokio::time::Instant::now() + wait;
    while let Ok(Ok((n, _))) = tokio::time::timeout_at(deadline, sock.recv_from(&mut buf)).await {
        let Some(loc) = location_header(&String::from_utf8_lossy(&buf[..n])) else {
            continue;
        };
        let Ok(url) = Url::parse(&loc) else { continue };
        if url.host_str() == Some(&gateway.to_string()) {
            return Ok(Some(url));
        }
        found.get_or_insert(url);
    }
    Ok(found)
}

fn m_search(host: &str, st: &str) -> String {
    format!(
        "M-SEARCH * HTTP/1.1\r\nHOST: {host}\r\nMAN: \"ssdp:discover\"\r\nMX: 2\r\nST: {st}\r\n\r\n"
    )
}

/// The LOCATION header of an SSDP response.
pub fn location_header(resp: &str) -> Option<String> {
    let mut lines = resp.lines();
    let status = lines.next()?;
    if !status.starts_with("HTTP/1.1 200") && !status.starts_with("NOTIFY") {
        return None;
    }
    lines
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.trim().eq_ignore_ascii_case("location"))
        .map(|(_, v)| v.trim().to_string())
}

/// Fetches and parses the device description.
pub async fn describe(http: &reqwest::Client, location: Url) -> Result<Gateway> {
    let body = http
        .get(location.clone())
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    parse_description(&body, &location)
}

pub fn parse_description(body: &str, location: &Url) -> Result<Gateway> {
    let root = xml::parse(body).context("device description is not valid XML")?;
    let base = root
        .descendants("URLBase")
        .next()
        .and_then(|n| Url::parse(n.text.trim()).ok())
        .unwrap_or_else(|| location.clone());

    let services: Vec<(String, String)> = root
        .descendants("service")
        .filter_map(|s| {
            Some((
                s.child_text("serviceType")?.to_string(),
                s.child_text("controlURL")?.to_string(),
            ))
        })
        .collect();
    let find = |wanted: &str| -> Option<Service> {
        let (t, url) = services.iter().find(|(t, _)| t == wanted)?;
        Some(Service {
            service_type: t.clone(),
            control_url: base.join(url).ok()?,
        })
    };
    let wan = WAN_CONNECTIONS
        .iter()
        .find_map(|t| find(t))
        .ok_or_else(|| {
            anyhow!("the gateway offers no WANIPConnection or WANPPPConnection service")
        })?;
    let root_device = root.descendants("device").next();
    Ok(Gateway {
        friendly_name: root_device
            .and_then(|d| d.child_text("friendlyName"))
            .map(str::to_string),
        model: root_device
            .and_then(|d| d.child_text("modelName"))
            .map(str::to_string),
        wan_common: find(WAN_COMMON),
        wan,
    })
}

/// Calls a SOAP action. The outer error is transport or parsing; the inner
/// one is a `UPnP` fault returned by the device.
pub async fn call(
    http: &reqwest::Client,
    svc: &Service,
    action: &str,
    args: &[(&str, &str)],
) -> Result<std::result::Result<HashMap<String, String>, UpnpError>> {
    let mut body = String::new();
    for (k, v) in args {
        let _ = write!(body, "<{k}>{}</{k}>", escape(v));
    }
    let envelope = format!(
        "<?xml version=\"1.0\"?>\
         <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
         s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
         <s:Body><u:{action} xmlns:u=\"{st}\">{body}</u:{action}></s:Body></s:Envelope>",
        st = svc.service_type
    );
    let resp = http
        .post(svc.control_url.clone())
        .header("Content-Type", "text/xml; charset=\"utf-8\"")
        .header("SOAPAction", format!("\"{}#{action}\"", svc.service_type))
        .body(envelope)
        .send()
        .await?;
    let status = resp.status();
    let text = resp.text().await?;
    parse_soap_response(&text, action, status.as_u16())
}

pub fn parse_soap_response(
    text: &str,
    action: &str,
    status: u16,
) -> Result<std::result::Result<HashMap<String, String>, UpnpError>> {
    let root = xml::parse(text).with_context(|| format!("{action}: response is not valid XML"))?;
    if let Some(err) = root.descendants("UPnPError").next() {
        return Ok(Err(UpnpError {
            code: err
                .child_text("errorCode")
                .and_then(|c| c.parse().ok())
                .unwrap_or(0),
            description: err.child_text("errorDescription").unwrap_or("").to_string(),
        }));
    }
    if status != 200 {
        bail!("{action}: HTTP {status}");
    }
    let wanted = format!("{action}Response");
    let resp = root
        .descendants(&wanted)
        .next()
        .ok_or_else(|| anyhow!("{action}: no {wanted} in the answer"))?;
    Ok(Ok(resp
        .children
        .iter()
        .map(|c| (c.name.clone(), c.text.trim().to_string()))
        .collect()))
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub async fn external_ip(http: &reqwest::Client, gw: &Gateway) -> Result<Option<Ipv4Addr>> {
    let out = call(http, &gw.wan, "GetExternalIPAddress", &[])
        .await?
        .map_err(|e| anyhow!(e))?;
    Ok(out
        .get("NewExternalIPAddress")
        .and_then(|ip| ip.parse().ok()))
}

/// Total bytes (received, sent) through the WAN since the router booted.
pub async fn wan_bytes(http: &reqwest::Client, gw: &Gateway) -> Option<(u64, u64)> {
    let svc = gw.wan_common.as_ref()?;
    let get = |action: &'static str, field: &'static str| async move {
        let out = call(http, svc, action, &[]).await.ok()?.ok()?;
        out.get(field)?.parse::<u64>().ok()
    };
    Some((
        get("GetTotalBytesReceived", "NewTotalBytesReceived").await?,
        get("GetTotalBytesSent", "NewTotalBytesSent").await?,
    ))
}

pub async fn port_mappings(http: &reqwest::Client, gw: &Gateway) -> Result<Vec<PortMapping>> {
    let mut out = Vec::new();
    for i in 0..MAX_MAPPINGS {
        let idx = i.to_string();
        let r = call(
            http,
            &gw.wan,
            "GetGenericPortMappingEntry",
            &[("NewPortMappingIndex", &idx)],
        )
        .await?;
        match r {
            Ok(m) => out.push(mapping_from(&m)),
            Err(e) if e.code == ERR_ARRAY_INDEX_INVALID || e.code == ERR_NO_SUCH_ENTRY => break,
            Err(e) => return Err(anyhow!(e)),
        }
    }
    Ok(out)
}

fn mapping_from(m: &HashMap<String, String>) -> PortMapping {
    let s = |k: &str| m.get(k).cloned().unwrap_or_default();
    PortMapping {
        protocol: s("NewProtocol").to_ascii_uppercase(),
        external_port: s("NewExternalPort").parse().unwrap_or(0),
        internal_client: s("NewInternalClient"),
        internal_port: s("NewInternalPort").parse().unwrap_or(0),
        description: s("NewPortMappingDescription"),
        enabled: matches!(s("NewEnabled").as_str(), "1" | "true" | "yes"),
        lease_secs: s("NewLeaseDuration").parse().unwrap_or(0),
        remote_host: s("NewRemoteHost"),
    }
}

/// True for the shared address space ISPs use for carrier-grade NAT (RFC 6598).
pub fn is_cgnat(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 100 && (64..128).contains(&o[1])
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub const DESCRIPTION: &str = r#"<?xml version="1.0"?>
<root xmlns="urn:schemas-upnp-org:device-1-0">
  <device>
    <deviceType>urn:schemas-upnp-org:device:InternetGatewayDevice:1</deviceType>
    <friendlyName>Home Gateway</friendlyName>
    <modelName>HGU</modelName>
    <deviceList><device>
      <deviceType>urn:schemas-upnp-org:device:WANDevice:1</deviceType>
      <serviceList><service>
        <serviceType>urn:schemas-upnp-org:service:WANCommonInterfaceConfig:1</serviceType>
        <controlURL>/ctl/CmnIfCfg</controlURL>
      </service></serviceList>
      <deviceList><device>
        <deviceType>urn:schemas-upnp-org:device:WANConnectionDevice:1</deviceType>
        <serviceList><service>
          <serviceType>urn:schemas-upnp-org:service:WANIPConnection:1</serviceType>
          <controlURL>/ctl/IPConn</controlURL>
        </service></serviceList>
      </device></deviceList>
    </device></deviceList>
  </device>
</root>"#;

    #[test]
    fn description_finds_services_and_resolves_urls() {
        let loc = Url::parse("http://192.168.1.1:5000/rootDesc.xml").unwrap();
        let gw = parse_description(DESCRIPTION, &loc).unwrap();
        assert_eq!(gw.friendly_name.as_deref(), Some("Home Gateway"));
        assert_eq!(gw.model.as_deref(), Some("HGU"));
        assert_eq!(
            gw.wan.control_url.as_str(),
            "http://192.168.1.1:5000/ctl/IPConn"
        );
        assert_eq!(gw.wan_common.unwrap().control_url.path(), "/ctl/CmnIfCfg");
    }

    #[test]
    fn description_without_wan_service_is_an_error() {
        let loc = Url::parse("http://192.168.1.1/d.xml").unwrap();
        assert!(parse_description("<root><device/></root>", &loc).is_err());
    }

    #[test]
    fn soap_success_and_fault() {
        let ok = r#"<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/"><s:Body>
            <u:GetExternalIPAddressResponse xmlns:u="urn:schemas-upnp-org:service:WANIPConnection:1">
            <NewExternalIPAddress>83.40.1.2</NewExternalIPAddress>
            </u:GetExternalIPAddressResponse></s:Body></s:Envelope>"#;
        let r = parse_soap_response(ok, "GetExternalIPAddress", 200)
            .unwrap()
            .unwrap();
        assert_eq!(r["NewExternalIPAddress"], "83.40.1.2");

        let fault = r#"<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/"><s:Body><s:Fault>
            <faultcode>s:Client</faultcode><faultstring>UPnPError</faultstring><detail>
            <UPnPError xmlns="urn:schemas-upnp-org:control-1-0"><errorCode>713</errorCode>
            <errorDescription>SpecifiedArrayIndexInvalid</errorDescription></UPnPError>
            </detail></s:Fault></s:Body></s:Envelope>"#;
        let e = parse_soap_response(fault, "GetGenericPortMappingEntry", 500)
            .unwrap()
            .unwrap_err();
        assert_eq!(e.code, 713);
    }

    #[test]
    fn ssdp_location() {
        let r = "HTTP/1.1 200 OK\r\nCACHE-CONTROL: max-age=120\r\nLocation: http://192.168.1.1:5000/rootDesc.xml\r\n\r\n";
        assert_eq!(
            location_header(r).as_deref(),
            Some("http://192.168.1.1:5000/rootDesc.xml")
        );
        assert_eq!(
            location_header("M-SEARCH * HTTP/1.1\r\nLOCATION: x\r\n"),
            None
        );
    }

    #[test]
    fn cgnat_range() {
        assert!(is_cgnat(Ipv4Addr::new(100, 64, 0, 1)));
        assert!(is_cgnat(Ipv4Addr::new(100, 127, 255, 254)));
        assert!(!is_cgnat(Ipv4Addr::new(100, 128, 0, 1)));
        assert!(!is_cgnat(Ipv4Addr::new(83, 40, 1, 2)));
    }

    /// A fake IGD over real HTTP: description, external IP and two mappings.
    async fn fake_router() -> Url {
        use axum::Router;
        use axum::http::{HeaderMap, StatusCode};
        use axum::routing::{get, post};

        async fn control(headers: HeaderMap, body: String) -> (StatusCode, String) {
            let action = headers["soapaction"].to_str().unwrap().to_string();
            let wrap = |inner: String| {
                format!(
                    r#"<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/"><s:Body>{inner}</s:Body></s:Envelope>"#
                )
            };
            if action.ends_with("#GetExternalIPAddress\"") {
                return (StatusCode::OK, wrap(
                    "<u:GetExternalIPAddressResponse><NewExternalIPAddress>100.72.3.4</NewExternalIPAddress></u:GetExternalIPAddressResponse>".into(),
                ));
            }
            let idx: usize = body
                .split("<NewPortMappingIndex>")
                .nth(1)
                .unwrap()
                .split('<')
                .next()
                .unwrap()
                .parse()
                .unwrap();
            let entries = [
                ("UDP", 3074, "192.168.1.50", "Teredo &amp; Xbox"),
                ("TCP", 32400, "192.168.1.10", "Plex"),
            ];
            match entries.get(idx) {
                Some((p, port, client, desc)) => (StatusCode::OK, wrap(format!(
                    "<u:GetGenericPortMappingEntryResponse><NewRemoteHost></NewRemoteHost>\
                     <NewExternalPort>{port}</NewExternalPort><NewProtocol>{p}</NewProtocol>\
                     <NewInternalPort>{port}</NewInternalPort><NewInternalClient>{client}</NewInternalClient>\
                     <NewEnabled>1</NewEnabled><NewPortMappingDescription>{desc}</NewPortMappingDescription>\
                     <NewLeaseDuration>0</NewLeaseDuration></u:GetGenericPortMappingEntryResponse>"
                ))),
                None => (StatusCode::INTERNAL_SERVER_ERROR, wrap(
                    "<s:Fault><detail><UPnPError><errorCode>713</errorCode>\
                     <errorDescription>SpecifiedArrayIndexInvalid</errorDescription></UPnPError></detail></s:Fault>".into(),
                )),
            }
        }

        let app = Router::new()
            .route("/rootDesc.xml", get(|| async { DESCRIPTION }))
            .route("/ctl/IPConn", post(control));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Url::parse(&format!("http://{addr}/rootDesc.xml")).unwrap()
    }

    #[tokio::test]
    async fn audits_a_fake_router_over_http() {
        let http = reqwest::Client::new();
        let gw = describe(&http, fake_router().await).await.unwrap();
        assert_eq!(
            external_ip(&http, &gw).await.unwrap(),
            Some(Ipv4Addr::new(100, 72, 3, 4))
        );
        let maps = port_mappings(&http, &gw).await.unwrap();
        assert_eq!(maps.len(), 2);
        assert_eq!(maps[0].protocol, "UDP");
        assert_eq!(maps[0].external_port, 3074);
        assert_eq!(maps[0].internal_client, "192.168.1.50");
        assert_eq!(maps[0].description, "Teredo & Xbox");
        assert!(maps[0].enabled);
        assert_eq!(maps[1].description, "Plex");
    }

    #[test]
    fn escapes_arguments() {
        assert_eq!(escape("a<b>&c"), "a&lt;b&gt;&amp;c");
    }
}
