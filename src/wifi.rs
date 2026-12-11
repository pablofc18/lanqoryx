//! WiFi survey from a phone's browser. This computer is wired, so the
//! wireless hop is the bottleneck between the phone and it: the browser
//! measures latency over a WebSocket echo and throughput with parallel
//! downloads and uploads, and reports the result per room.

use std::net::{IpAddr, SocketAddr};
use std::sync::LazyLock;

use anyhow::Result;
use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures::StreamExt;
use qrcode::QrCode;
use qrcode::render::svg;
use serde::{Deserialize, Serialize};

use crate::monitor::bufferbloat::filler;
use crate::store::{WifiTest, now_ms};
use crate::web::{ApiError, AppState};

/// Never stream more than this per download request.
const MAX_DOWNLOAD: u64 = 256 * 1024 * 1024;
const CHUNK: usize = 64 * 1024;
static PAYLOAD: LazyLock<Bytes> = LazyLock::new(|| Bytes::from(filler(CHUNK)));

/// The address a phone on the LAN can open, if the server listens beyond loopback.
pub fn lan_url(listen: SocketAddr, lan_ip: Option<IpAddr>) -> Option<String> {
    let ip = match listen.ip() {
        ip if ip.is_loopback() => return None,
        ip if ip.is_unspecified() => lan_ip?,
        ip => ip,
    };
    Some(format!(
        "http://{}/wifi",
        SocketAddr::new(ip, listen.port())
    ))
}

#[derive(Serialize)]
pub struct Info {
    /// URL to open on the phone; `None` while the server only listens on loopback.
    url: Option<String>,
}

pub async fn info(State(s): State<AppState>) -> Json<Info> {
    Json(Info {
        url: s.wifi_url.clone(),
    })
}

pub async fn qr(State(s): State<AppState>) -> Response {
    let Some(url) = &s.wifi_url else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match QrCode::new(url.as_bytes()) {
        Ok(code) => {
            let svg = code
                .render::<svg::Color<'_>>()
                .min_dimensions(200, 200)
                .dark_color(svg::Color("#1c2633"))
                .light_color(svg::Color("#f8fafb"))
                .build();
            ([(header::CONTENT_TYPE, "image/svg+xml")], svg).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// Echoes every text or binary message, for round-trip timing.
pub async fn ws(upgrade: WebSocketUpgrade) -> Response {
    upgrade.on_upgrade(echo)
}

async fn echo(mut socket: WebSocket) {
    while let Some(Ok(msg)) = socket.recv().await {
        let reply = match msg {
            Message::Text(_) | Message::Binary(_) => msg,
            Message::Close(_) => break,
            Message::Ping(_) | Message::Pong(_) => continue,
        };
        if socket.send(reply).await.is_err() {
            break;
        }
    }
}

#[derive(Deserialize)]
pub struct DownloadQuery {
    bytes: u64,
}

/// Streams `bytes` of incompressible data.
pub async fn download(Query(q): Query<DownloadQuery>) -> Response {
    let total = q.bytes.min(MAX_DOWNLOAD);
    let chunk = CHUNK as u64;
    let stream = futures::stream::iter((0..total.div_ceil(chunk)).map(move |i| {
        let left = total - i * chunk;
        let len = usize::try_from(left.min(chunk)).expect("at most one chunk");
        Ok::<_, std::io::Error>(PAYLOAD.slice(..len))
    }));
    (
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_string()),
            (header::CACHE_CONTROL, "no-store".to_string()),
            (header::CONTENT_LENGTH, total.to_string()),
        ],
        Body::from_stream(stream),
    )
        .into_response()
}

#[derive(Serialize)]
pub struct Uploaded {
    bytes: u64,
}

/// Reads and discards the request body, counting it.
pub async fn upload(body: Body) -> Json<Uploaded> {
    let mut stream = body.into_data_stream();
    let mut bytes = 0u64;
    while let Some(Ok(chunk)) = stream.next().await {
        bytes += chunk.len() as u64;
    }
    Json(Uploaded { bytes })
}

pub async fn results(State(s): State<AppState>) -> Result<Json<Vec<WifiTest>>, ApiError> {
    Ok(Json(s.store.wifi_tests(500).await?))
}

pub async fn save(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(mut t): Json<WifiTest>,
) -> Result<StatusCode, ApiError> {
    t.room = t.room.trim().to_string();
    if !valid(&t) {
        return Ok(StatusCode::UNPROCESSABLE_ENTITY);
    }
    t.ts = now_ms();
    t.client = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(|ua| ua.chars().take(200).collect());
    s.store.insert_wifi_test(&t).await?;
    Ok(StatusCode::CREATED)
}

pub async fn delete(
    State(s): State<AppState>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    Ok(if s.store.delete_wifi_test(id).await? {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    })
}

fn valid(t: &WifiTest) -> bool {
    let in_range = |v: f64, max: f64| v.is_finite() && (0.0..=max).contains(&v);
    let room_len = t.room.chars().count();
    (1..=40).contains(&room_len)
        && in_range(t.latency_ms, 60_000.0)
        && in_range(t.p95_ms, 60_000.0)
        && in_range(t.jitter_ms, 60_000.0)
        && in_range(t.download_mbps, 100_000.0)
        && in_range(t.upload_mbps, 100_000.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test(room: &str, mbps: f64) -> WifiTest {
        WifiTest {
            id: 0,
            ts: 0,
            room: room.into(),
            latency_ms: 4.0,
            p95_ms: 9.0,
            jitter_ms: 1.0,
            download_mbps: mbps,
            upload_mbps: mbps,
            client: None,
        }
    }

    #[test]
    fn validation() {
        assert!(valid(&test("Kitchen", 300.0)));
        assert!(!valid(&test("", 300.0)));
        assert!(!valid(&test(&"x".repeat(41), 300.0)));
        assert!(!valid(&test("Kitchen", f64::NAN)));
        assert!(!valid(&test("Kitchen", -1.0)));
    }

    #[test]
    fn lan_urls() {
        let lan = Some(IpAddr::from([192, 168, 1, 43]));
        assert_eq!(lan_url("127.0.0.1:7878".parse().unwrap(), lan), None);
        assert_eq!(
            lan_url("0.0.0.0:7878".parse().unwrap(), lan).as_deref(),
            Some("http://192.168.1.43:7878/wifi")
        );
        assert_eq!(lan_url("0.0.0.0:7878".parse().unwrap(), None), None);
        assert_eq!(
            lan_url("192.168.1.43:80".parse().unwrap(), None).as_deref(),
            Some("http://192.168.1.43:80/wifi")
        );
    }

    #[tokio::test]
    async fn download_streams_exactly_the_requested_size() {
        use http_body_util::BodyExt;
        let resp = download(Query(DownloadQuery { bytes: 150_000 })).await;
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(body.len(), 150_000);
    }
}
