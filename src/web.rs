//! Web UI and JSON API, served by the daemon.

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use std::sync::Mutex;

use crate::inventory::{Capture, DeviceView, SharedInventory};
use crate::monitor::SharedLive;
use crate::monitor::bufferbloat::{self, Phase};
use std::time::Duration;

use crate::store::{BufferbloatRun, Store, ms, now_ms};

#[derive(Clone)]
pub struct AppState {
    pub store: Store,
    pub live: SharedLive,
    pub interval_secs: u64,
    pub bufferbloat_target: std::net::IpAddr,
    pub bufferbloat: Arc<Mutex<BufferbloatState>>,
    pub inventory: SharedInventory,
    pub exposure: crate::upnp::audit::SharedExposure,
    /// Where phones reach the WiFi test, when the server listens on the LAN.
    pub wifi_url: Option<String>,
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct BufferbloatState {
    pub running: Option<Phase>,
    pub error: Option<String>,
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route(
            "/",
            get(|| async { asset("text/html; charset=utf-8", INDEX_HTML) }),
        )
        .route("/app.css", get(|| async { asset("text/css", APP_CSS) }))
        .route(
            "/theme.js",
            get(|| async { asset("text/javascript", THEME_JS) }),
        )
        .route(
            "/app.js",
            get(|| async { asset("text/javascript", APP_JS) }),
        )
        .route(
            "/vendor/uplot.css",
            get(|| async { asset("text/css", UPLOT_CSS) }),
        )
        .route(
            "/vendor/uplot.js",
            get(|| async { asset("text/javascript", UPLOT_JS) }),
        )
        .route(
            "/vendor/atkinson-400.woff2",
            get(|| async { font(FONT_400) }),
        )
        .route(
            "/vendor/atkinson-700.woff2",
            get(|| async { font(FONT_700) }),
        )
        .route("/api/status", get(status))
        .route("/api/series", get(series))
        .route("/api/incidents", get(incidents))
        .route(
            "/api/bufferbloat",
            get(bufferbloat_get).post(bufferbloat_start),
        )
        .route("/api/devices", get(devices))
        .route("/api/exposure", get(exposure))
        .route(
            "/wifi",
            get(|| async { asset("text/html; charset=utf-8", WIFI_HTML) }),
        )
        .route(
            "/wifi.js",
            get(|| async { asset("text/javascript", WIFI_JS) }),
        )
        .route("/api/wifi", get(crate::wifi::info))
        .route("/api/wifi/qr.svg", get(crate::wifi::qr))
        .route("/api/wifi/ws", get(crate::wifi::ws))
        .route("/api/wifi/download", get(crate::wifi::download))
        .route(
            "/api/wifi/upload",
            axum::routing::post(crate::wifi::upload)
                .layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .route(
            "/api/wifi/results",
            get(crate::wifi::results).post(crate::wifi::save),
        )
        .route(
            "/api/wifi/results/{id}",
            axum::routing::delete(crate::wifi::delete),
        )
        .route("/api/devices/{id}", axum::routing::patch(device_update))
        .with_state(state)
}

const INDEX_HTML: &str = include_str!("../web/index.html");
const APP_CSS: &str = include_str!("../web/app.css");
const APP_JS: &str = include_str!("../web/app.js");
const THEME_JS: &str = include_str!("../web/theme.js");
const WIFI_HTML: &str = include_str!("../web/wifi.html");
const WIFI_JS: &str = include_str!("../web/wifi.js");
const UPLOT_CSS: &str = include_str!("../web/vendor/uPlot.min.css");
const UPLOT_JS: &str = include_str!("../web/vendor/uPlot.iife.min.js");
const FONT_400: &[u8] = include_bytes!("../web/vendor/atkinson-400.woff2");
const FONT_700: &[u8] = include_bytes!("../web/vendor/atkinson-700.woff2");

fn asset(content_type: &'static str, body: &'static str) -> Response {
    ([(header::CONTENT_TYPE, content_type)], body).into_response()
}

fn font(body: &'static [u8]) -> Response {
    (
        [
            (header::CONTENT_TYPE, "font/woff2"),
            (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
        ],
        body,
    )
        .into_response()
}

#[derive(Serialize)]
struct DevicesResponse {
    capture: Capture,
    devices: Vec<DeviceView>,
}

async fn devices(State(s): State<AppState>) -> Json<DevicesResponse> {
    let st = s.inventory.read().await;
    Json(DevicesResponse {
        capture: st.capture,
        devices: st.views(now_ms()),
    })
}

async fn exposure(State(s): State<AppState>) -> Json<crate::upnp::audit::Exposure> {
    Json(s.exposure.read().await.clone())
}

#[derive(Deserialize)]
struct DeviceUpdate {
    /// New name; an empty string clears it.
    label: Option<String>,
    known: Option<bool>,
}

async fn device_update(
    State(s): State<AppState>,
    Path(id): Path<i64>,
    Json(u): Json<DeviceUpdate>,
) -> Result<StatusCode, ApiError> {
    if u.label.as_ref().is_some_and(|l| l.chars().count() > 80) {
        return Ok(StatusCode::UNPROCESSABLE_ENTITY);
    }
    if !s
        .store
        .update_device_user_fields(id, u.label.as_deref(), u.known)
        .await?
    {
        return Ok(StatusCode::NOT_FOUND);
    }
    let mut st = s.inventory.write().await;
    if let Some(d) = st.inventory.devices.get_mut(&id) {
        if let Some(label) = &u.label {
            let label = label.trim();
            d.label = (!label.is_empty()).then(|| label.to_string());
        }
        if let Some(known) = u.known {
            d.known = known;
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

pub struct ApiError(anyhow::Error);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        tracing::error!("api: {:#}", self.0);
        (StatusCode::INTERNAL_SERVER_ERROR, format!("{:#}", self.0)).into_response()
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        Self(e)
    }
}

type ApiResult<T> = Result<Json<T>, ApiError>;

async fn status(State(s): State<AppState>) -> Json<crate::monitor::Live> {
    Json(s.live.read().await.clone())
}

#[derive(Deserialize)]
struct SeriesQuery {
    #[serde(default = "default_minutes")]
    minutes: i64,
}

fn default_minutes() -> i64 {
    60
}

#[derive(Serialize)]
struct SeriesResponse {
    bucket_ms: i64,
    since: i64,
    points: Vec<crate::store::SeriesPoint>,
}

async fn series(
    State(s): State<AppState>,
    Query(q): Query<SeriesQuery>,
) -> ApiResult<SeriesResponse> {
    let minutes = q.minutes.clamp(5, 60 * 24 * 30);
    let span_ms = minutes * 60_000;
    // About 300 points per chart, never finer than one probe round.
    let bucket_ms = (span_ms / 300).max(ms(Duration::from_secs(s.interval_secs)));
    let since = now_ms() - span_ms;
    let points = s.store.series(since, bucket_ms).await?;
    Ok(Json(SeriesResponse {
        bucket_ms,
        since,
        points,
    }))
}

async fn incidents(State(s): State<AppState>) -> ApiResult<Vec<crate::store::Incident>> {
    Ok(Json(s.store.incidents(100).await?))
}

#[derive(Serialize)]
struct BufferbloatResponse {
    #[serde(flatten)]
    state: BufferbloatState,
    runs: Vec<BufferbloatRun>,
}

async fn bufferbloat_get(State(s): State<AppState>) -> ApiResult<BufferbloatResponse> {
    let state = lock(&s.bufferbloat).clone();
    let runs = s.store.bufferbloat_runs(20).await?;
    Ok(Json(BufferbloatResponse { state, runs }))
}

async fn bufferbloat_start(State(s): State<AppState>) -> StatusCode {
    {
        let mut st = lock(&s.bufferbloat);
        if st.running.is_some() {
            return StatusCode::CONFLICT;
        }
        st.running = Some(Phase::Idle);
        st.error = None;
    }
    tokio::spawn(async move {
        let shared = s.bufferbloat.clone();
        let progress = move |p: Phase| {
            lock(&shared).running = Some(p);
        };
        let result = bufferbloat::run(s.bufferbloat_target, progress).await;
        let error = match result {
            Ok(run) => s.store.insert_bufferbloat(&run).await.err(),
            Err(e) => Some(e),
        };
        let mut st = lock(&s.bufferbloat);
        st.running = None;
        st.error = error.map(|e| format!("{e:#}"));
    });
    StatusCode::ACCEPTED
}

/// The state is plain data, so a panic elsewhere cannot leave it inconsistent.
fn lock(m: &Mutex<BufferbloatState>) -> std::sync::MutexGuard<'_, BufferbloatState> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}
