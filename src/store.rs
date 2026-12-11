//! SQLite persistence. Single writer (the daemon), WAL so the web API can read
//! while probes write.

use std::path::Path;
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::Serialize;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions};

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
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
            .journal_mode(SqliteJournalMode::Wal);
        Self::connect(opts).await
    }

    /// Private in-memory database, for tests.
    #[cfg(test)]
    pub async fn memory() -> Result<Self> {
        Self::connect(SqliteConnectOptions::from_str("sqlite::memory:")?).await
    }

    async fn connect(opts: SqliteConnectOptions) -> Result<Self> {
        // One connection: SQLite has a single writer anyway, and an in-memory
        // database is private to its connection.
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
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
        assert_eq!(pts[1].loss, 0.0);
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
    async fn prune_removes_old_samples() {
        let db = Store::memory().await.unwrap();
        db.insert_samples(&[sample(1, "a", Some(1.0)), sample(100, "a", Some(1.0))])
            .await
            .unwrap();
        assert_eq!(db.prune_samples(50).await.unwrap(), 1);
        assert_eq!(db.series(0, 1000).await.unwrap().len(), 1);
    }
}
