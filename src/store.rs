//! `SQLite` persistence. Single writer (the daemon), WAL so the web API can read
//! while probes write.

use std::path::Path;
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::inventory::identity::Device;
use crate::inventory::mac::Mac;
use crate::upnp::PortMapping;
use anyhow::{Context, Result};
use serde::Serialize;
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions, SqliteSynchronous,
};

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, ms)
}

/// A duration in whole milliseconds, saturating at `i64::MAX` (292 million years).
pub fn ms(d: std::time::Duration) -> i64 {
    i64::try_from(d.as_millis()).unwrap_or(i64::MAX)
}

#[derive(Debug, Clone, Serialize)]
pub struct Sample {
    pub ts: i64,
    pub probe: String,
    pub ok: bool,
    pub rtt_ms: Option<f64>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Incident {
    pub id: i64,
    pub kind: String,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub detail: Option<String>,
}

/// One probe aggregated over one time bucket.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct SeriesPoint {
    pub probe: String,
    pub bucket: i64,
    pub avg_rtt_ms: Option<f64>,
    pub max_rtt_ms: Option<f64>,
    /// Fraction of failed probes in the bucket, 0.0 to 1.0.
    pub loss: f64,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct BufferbloatRun {
    pub ts: i64,
    pub idle_ms: f64,
    pub download_ms: f64,
    pub upload_ms: f64,
    pub download_mbps: f64,
    pub upload_mbps: f64,
    pub grade: String,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct StoredMapping {
    pub id: i64,
    pub protocol: String,
    pub external_port: u16,
    pub internal_client: String,
    pub internal_port: u16,
    pub description: String,
    pub enabled: bool,
    pub lease_secs: u32,
    pub remote_host: String,
    pub first_seen: i64,
    pub last_seen: i64,
    pub removed_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct PublicIp {
    pub ip: String,
    pub first_seen: i64,
    pub last_seen: i64,
}

#[derive(Debug, Clone, Serialize, serde::Deserialize, sqlx::FromRow)]
pub struct WifiTest {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub ts: i64,
    pub room: String,
    pub latency_ms: f64,
    pub p95_ms: f64,
    pub jitter_ms: f64,
    pub download_mbps: f64,
    pub upload_mbps: f64,
    #[serde(default)]
    pub client: Option<String>,
}

#[derive(Clone)]
pub struct Store {
    pool: SqlitePool,
}

impl Store {
    pub async fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let opts = SqliteConnectOptions::from_str("sqlite://")?
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            // With WAL this only syncs at checkpoints instead of on every
            // commit: still safe if lanqoryx crashes, and a power cut loses at
            // most the last few seconds of samples. Per-commit fsyncs can
            // stall for seconds on a busy copy-on-write filesystem like btrfs.
            .synchronous(SqliteSynchronous::Normal);
        // WAL lets the dashboard read while probes write.
        Self::connect(opts, 4).await
    }

    /// Private in-memory database, for tests.
    #[cfg(test)]
    pub async fn memory() -> Result<Self> {
        // An in-memory database is private to its connection.
        Self::connect(SqliteConnectOptions::from_str("sqlite::memory:")?, 1).await
    }

    async fn connect(opts: SqliteConnectOptions, connections: u32) -> Result<Self> {
        let pool = SqlitePoolOptions::new()
            .max_connections(connections)
            .connect_with(opts)
            .await
            .context("opening database")?;
        sqlx::migrate!()
            .run(&pool)
            .await
            .context("running migrations")?;
        Ok(Self { pool })
    }

    pub async fn insert_samples(&self, samples: &[Sample]) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        for s in samples {
            sqlx::query(
                "INSERT INTO samples (ts, probe, ok, rtt_ms, error) VALUES (?, ?, ?, ?, ?)",
            )
            .bind(s.ts)
            .bind(&s.probe)
            .bind(s.ok)
            .bind(s.rtt_ms)
            .bind(&s.error)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Per-probe aggregates since `since` (unix ms), in buckets of `bucket_ms`.
    pub async fn series(&self, since: i64, bucket_ms: i64) -> Result<Vec<SeriesPoint>> {
        Ok(sqlx::query_as(
            "SELECT probe, (ts / ?1) * ?1 AS bucket, AVG(rtt_ms) AS avg_rtt_ms,
                    MAX(rtt_ms) AS max_rtt_ms, 1.0 - AVG(ok) AS loss
             FROM samples WHERE ts >= ?2
             GROUP BY probe, bucket ORDER BY bucket",
        )
        .bind(bucket_ms.max(1))
        .bind(since)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn open_incident(&self, kind: &str, started_at: i64, detail: &str) -> Result<i64> {
        let id = sqlx::query("INSERT INTO incidents (kind, started_at, detail) VALUES (?, ?, ?)")
            .bind(kind)
            .bind(started_at)
            .bind(detail)
            .execute(&self.pool)
            .await?
            .last_insert_rowid();
        Ok(id)
    }

    pub async fn close_incident(&self, id: i64, ended_at: i64) -> Result<()> {
        sqlx::query("UPDATE incidents SET ended_at = ? WHERE id = ?")
            .bind(ended_at)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Closes incidents left open by a previous run at its last recorded sample,
    /// since nothing is known about the network after that.
    pub async fn close_dangling_incidents(&self) -> Result<u64> {
        let n = sqlx::query(
            "UPDATE incidents
             SET ended_at = MAX(started_at, COALESCE((SELECT MAX(ts) FROM samples), started_at)),
                 detail = COALESCE(detail || '; ', '') || 'closed when the monitor stopped'
             WHERE ended_at IS NULL",
        )
        .execute(&self.pool)
        .await?
        .rows_affected();
        Ok(n)
    }

    pub async fn incidents(&self, limit: i64) -> Result<Vec<Incident>> {
        Ok(sqlx::query_as(
            "SELECT id, kind, started_at, ended_at, detail FROM incidents
             ORDER BY started_at DESC LIMIT ?",
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn insert_bufferbloat(&self, r: &BufferbloatRun) -> Result<()> {
        sqlx::query(
            "INSERT INTO bufferbloat_runs
             (ts, idle_ms, download_ms, upload_ms, download_mbps, upload_mbps, grade)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(r.ts)
        .bind(r.idle_ms)
        .bind(r.download_ms)
        .bind(r.upload_ms)
        .bind(r.download_mbps)
        .bind(r.upload_mbps)
        .bind(&r.grade)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn bufferbloat_runs(&self, limit: i64) -> Result<Vec<BufferbloatRun>> {
        Ok(sqlx::query_as(
            "SELECT ts, idle_ms, download_ms, upload_ms, download_mbps, upload_mbps, grade
             FROM bufferbloat_runs ORDER BY ts DESC LIMIT ?",
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn devices(&self) -> Result<Vec<Device>> {
        Ok(sqlx::query_as("SELECT * FROM devices ORDER BY id")
            .fetch_all(&self.pool)
            .await?)
    }

    pub async fn device_macs(&self) -> Result<Vec<(Mac, i64)>> {
        let rows: Vec<(String, i64)> = sqlx::query_as("SELECT mac, device_id FROM device_macs")
            .fetch_all(&self.pool)
            .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(m, id)| Some((m.parse().ok()?, id)))
            .collect())
    }

    /// Inserts or updates a device. The user's label and `known` flag are
    /// owned by the API and never overwritten here.
    pub async fn save_device(&self, d: &Device) -> Result<()> {
        sqlx::query(
            "INSERT INTO devices (id, first_seen, last_seen, ip, hostname, mdns_name, services,
                                  vendor, vendor_class, dhcp_fingerprint, client_id, random_mac)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT (id) DO UPDATE SET
                last_seen = excluded.last_seen, ip = excluded.ip, hostname = excluded.hostname,
                mdns_name = excluded.mdns_name, services = excluded.services,
                vendor = excluded.vendor, vendor_class = excluded.vendor_class,
                dhcp_fingerprint = excluded.dhcp_fingerprint, client_id = excluded.client_id",
        )
        .bind(d.id)
        .bind(d.first_seen)
        .bind(d.last_seen)
        .bind(&d.ip)
        .bind(&d.hostname)
        .bind(&d.mdns_name)
        .bind(&d.services)
        .bind(&d.vendor)
        .bind(&d.vendor_class)
        .bind(&d.dhcp_fingerprint)
        .bind(&d.client_id)
        .bind(d.random_mac)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn add_device_mac(&self, mac: Mac, device_id: i64, ts: i64) -> Result<()> {
        sqlx::query(
            "INSERT OR IGNORE INTO device_macs (mac, device_id, first_seen) VALUES (?, ?, ?)",
        )
        .bind(mac.to_string())
        .bind(device_id)
        .bind(ts)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Updates what the user controls. Returns false when the device does not exist.
    pub async fn update_device_user_fields(
        &self,
        id: i64,
        label: Option<&str>,
        known: Option<bool>,
    ) -> Result<bool> {
        let n = sqlx::query(
            "UPDATE devices SET
                label = CASE WHEN ?2 THEN NULLIF(TRIM(?3), '') ELSE label END,
                known = COALESCE(?4, known)
             WHERE id = ?1",
        )
        .bind(id)
        .bind(label.is_some())
        .bind(label)
        .bind(known)
        .execute(&self.pool)
        .await?
        .rows_affected();
        Ok(n > 0)
    }

    pub async fn open_port_mappings(&self) -> Result<Vec<StoredMapping>> {
        Ok(sqlx::query_as(
            "SELECT * FROM port_mappings WHERE removed_at IS NULL ORDER BY external_port",
        )
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn insert_port_mapping(&self, m: &PortMapping, ts: i64) -> Result<i64> {
        Ok(sqlx::query(
            "INSERT INTO port_mappings (protocol, external_port, internal_client, internal_port,
                description, enabled, lease_secs, remote_host, first_seen, last_seen)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&m.protocol)
        .bind(m.external_port)
        .bind(&m.internal_client)
        .bind(m.internal_port)
        .bind(&m.description)
        .bind(m.enabled)
        .bind(m.lease_secs)
        .bind(&m.remote_host)
        .bind(ts)
        .bind(ts)
        .execute(&self.pool)
        .await?
        .last_insert_rowid())
    }

    pub async fn touch_port_mapping(&self, id: i64, m: &PortMapping, ts: i64) -> Result<()> {
        sqlx::query(
            "UPDATE port_mappings SET last_seen = ?, description = ?, enabled = ?, lease_secs = ?
             WHERE id = ?",
        )
        .bind(ts)
        .bind(&m.description)
        .bind(m.enabled)
        .bind(m.lease_secs)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn close_port_mapping(&self, id: i64, ts: i64) -> Result<()> {
        sqlx::query("UPDATE port_mappings SET removed_at = ? WHERE id = ?")
            .bind(ts)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Records the public IP. Returns true when it differs from the last one.
    pub async fn record_public_ip(&self, ip: &str, ts: i64) -> Result<bool> {
        let last: Option<(i64, String)> =
            sqlx::query_as("SELECT id, ip FROM public_ips ORDER BY id DESC LIMIT 1")
                .fetch_optional(&self.pool)
                .await?;
        match last {
            Some((id, last_ip)) if last_ip == ip => {
                sqlx::query("UPDATE public_ips SET last_seen = ? WHERE id = ?")
                    .bind(ts)
                    .bind(id)
                    .execute(&self.pool)
                    .await?;
                Ok(false)
            }
            last => {
                sqlx::query("INSERT INTO public_ips (ip, first_seen, last_seen) VALUES (?, ?, ?)")
                    .bind(ip)
                    .bind(ts)
                    .bind(ts)
                    .execute(&self.pool)
                    .await?;
                Ok(last.is_some())
            }
        }
    }

    pub async fn public_ips(&self, limit: i64) -> Result<Vec<PublicIp>> {
        Ok(sqlx::query_as(
            "SELECT ip, first_seen, last_seen FROM public_ips ORDER BY id DESC LIMIT ?",
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn insert_wifi_test(&self, t: &WifiTest) -> Result<i64> {
        Ok(sqlx::query(
            "INSERT INTO wifi_tests
             (ts, room, latency_ms, p95_ms, jitter_ms, download_mbps, upload_mbps, client)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(t.ts)
        .bind(&t.room)
        .bind(t.latency_ms)
        .bind(t.p95_ms)
        .bind(t.jitter_ms)
        .bind(t.download_mbps)
        .bind(t.upload_mbps)
        .bind(&t.client)
        .execute(&self.pool)
        .await?
        .last_insert_rowid())
    }

    pub async fn wifi_tests(&self, limit: i64) -> Result<Vec<WifiTest>> {
        Ok(
            sqlx::query_as("SELECT * FROM wifi_tests ORDER BY ts DESC LIMIT ?")
                .bind(limit)
                .fetch_all(&self.pool)
                .await?,
        )
    }

    pub async fn delete_wifi_test(&self, id: i64) -> Result<bool> {
        Ok(sqlx::query("DELETE FROM wifi_tests WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?
            .rows_affected()
            > 0)
    }

    pub async fn prune_samples(&self, older_than: i64) -> Result<u64> {
        Ok(sqlx::query("DELETE FROM samples WHERE ts < ?")
            .bind(older_than)
            .execute(&self.pool)
            .await?
            .rows_affected())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(ts: i64, probe: &str, rtt: Option<f64>) -> Sample {
        Sample {
            ts,
            probe: probe.into(),
            ok: rtt.is_some(),
            rtt_ms: rtt,
            error: None,
        }
    }

    #[tokio::test]
    async fn series_aggregates_per_bucket() {
        let db = Store::memory().await.unwrap();
        db.insert_samples(&[
            sample(1_000, "gateway", Some(1.0)),
            sample(2_000, "gateway", Some(3.0)),
            sample(3_000, "gateway", None),
            sample(3_000, "gateway", None),
            sample(61_000, "gateway", Some(5.0)),
        ])
        .await
        .unwrap();
        let pts = db.series(0, 60_000).await.unwrap();
        assert_eq!(pts.len(), 2);
        assert_eq!(pts[0].bucket, 0);
        assert_eq!(pts[0].avg_rtt_ms, Some(2.0));
        assert_eq!(pts[0].max_rtt_ms, Some(3.0));
        assert!((pts[0].loss - 0.5).abs() < 1e-9);
        assert_eq!(pts[1].bucket, 60_000);
        assert!(pts[1].loss.abs() < 1e-9);
    }

    #[tokio::test]
    async fn dangling_incidents_close_at_last_sample() {
        let db = Store::memory().await.unwrap();
        let id = db
            .open_incident("isp_down", 1_000, "wan silent")
            .await
            .unwrap();
        db.insert_samples(&[sample(9_000, "gateway", Some(1.0))])
            .await
            .unwrap();
        assert_eq!(db.close_dangling_incidents().await.unwrap(), 1);
        let inc = &db.incidents(10).await.unwrap()[0];
        assert_eq!(inc.id, id);
        assert_eq!(inc.ended_at, Some(9_000));
        assert!(inc.detail.as_deref().unwrap().contains("monitor stopped"));
    }

    #[tokio::test]
    async fn devices_roundtrip_and_user_fields_survive_updates() {
        use crate::inventory::identity::Inventory;
        use crate::inventory::packet::Observation;

        let db = Store::memory().await.unwrap();
        let mut inv = Inventory::default();
        let mac: Mac = "00:00:00:aa:bb:cc".parse().unwrap();
        let obs = Observation {
            mac: Some(mac),
            hostname: Some("printer".into()),
            ..Default::default()
        };
        let id = inv.observe(&obs, 1000).unwrap().device_id;
        db.save_device(&inv.devices[&id]).await.unwrap();
        db.add_device_mac(mac, id, 1000).await.unwrap();

        assert!(
            db.update_device_user_fields(id, Some(" Office printer "), Some(true))
                .await
                .unwrap()
        );
        assert!(
            !db.update_device_user_fields(999, None, Some(true))
                .await
                .unwrap()
        );

        inv.observe(&obs, 9000);
        db.save_device(&inv.devices[&id]).await.unwrap();
        let d = &db.devices().await.unwrap()[0];
        assert_eq!(d.last_seen, 9000);
        assert_eq!(d.label.as_deref(), Some("Office printer"));
        assert!(d.known);
        assert_eq!(db.device_macs().await.unwrap(), vec![(mac, id)]);

        // An empty label clears it; omitting it keeps it.
        db.update_device_user_fields(id, None, Some(false))
            .await
            .unwrap();
        assert_eq!(
            db.devices().await.unwrap()[0].label.as_deref(),
            Some("Office printer")
        );
        db.update_device_user_fields(id, Some("  "), None)
            .await
            .unwrap();
        assert_eq!(db.devices().await.unwrap()[0].label, None);
    }

    #[tokio::test]
    async fn public_ip_changes_are_detected() {
        let db = Store::memory().await.unwrap();
        assert!(!db.record_public_ip("83.40.1.2", 1).await.unwrap());
        assert!(!db.record_public_ip("83.40.1.2", 2).await.unwrap());
        assert!(db.record_public_ip("83.40.9.9", 3).await.unwrap());
        let ips = db.public_ips(10).await.unwrap();
        assert_eq!(ips.len(), 2);
        assert_eq!(ips[0].ip, "83.40.9.9");
        assert_eq!((ips[1].first_seen, ips[1].last_seen), (1, 2));
    }

    #[tokio::test]
    async fn file_database_takes_concurrent_writers() {
        let dir = std::env::temp_dir().join(format!("lanqoryx-test-{}", std::process::id()));
        let db = Store::open(&dir.join("t.db")).await.unwrap();
        let writers = (0..8).map(|i| {
            let db = db.clone();
            tokio::spawn(async move {
                for j in 0..25 {
                    db.insert_samples(&[sample(i * 100 + j, "gateway", Some(1.0))])
                        .await
                        .unwrap();
                }
            })
        });
        for w in writers {
            w.await.unwrap();
        }
        assert_eq!(db.prune_samples(i64::MAX).await.unwrap(), 200);
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn prune_removes_old_samples() {
        let db = Store::memory().await.unwrap();
        db.insert_samples(&[sample(1, "a", Some(1.0)), sample(100, "a", Some(1.0))])
            .await
            .unwrap();
        assert_eq!(db.prune_samples(50).await.unwrap(), 1);
        assert_eq!(db.series(0, 1000).await.unwrap().len(), 1);
    }
}
