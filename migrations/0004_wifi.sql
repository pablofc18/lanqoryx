-- One WiFi test run from a phone or laptop browser, labelled with a room.
CREATE TABLE wifi_tests (
    id             INTEGER PRIMARY KEY,
    ts             INTEGER NOT NULL,
    room           TEXT    NOT NULL,
    latency_ms     REAL    NOT NULL,   -- median round trip to this computer
    p95_ms         REAL    NOT NULL,
    jitter_ms      REAL    NOT NULL,
    download_mbps  REAL    NOT NULL,
    upload_mbps    REAL    NOT NULL,
    client         TEXT                -- browser user agent, to tell devices apart
);
CREATE INDEX wifi_tests_room ON wifi_tests (room, ts);
