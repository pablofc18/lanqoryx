-- One row per probe execution.
CREATE TABLE samples (
    ts      INTEGER NOT NULL,          -- unix ms
    probe   TEXT    NOT NULL,          -- e.g. gateway, wan:1.1.1.1, dns:system
    ok      INTEGER NOT NULL,          -- 0/1
    rtt_ms  REAL,                      -- NULL when the probe failed
    error   TEXT
);
CREATE INDEX samples_ts ON samples (ts);

-- A period with a confirmed non-ok status. ended_at is NULL while open.
CREATE TABLE incidents (
    id          INTEGER PRIMARY KEY,
    kind        TEXT    NOT NULL,      -- degraded | dns_down | isp_down | lan_down
    started_at  INTEGER NOT NULL,
    ended_at    INTEGER,
    detail      TEXT
);
CREATE INDEX incidents_started ON incidents (started_at);

CREATE TABLE bufferbloat_runs (
    id                INTEGER PRIMARY KEY,
    ts                INTEGER NOT NULL,
    idle_ms           REAL    NOT NULL,
    download_ms       REAL    NOT NULL,
    upload_ms         REAL    NOT NULL,
    download_mbps     REAL    NOT NULL,
    upload_mbps       REAL    NOT NULL,
    grade             TEXT    NOT NULL
);
