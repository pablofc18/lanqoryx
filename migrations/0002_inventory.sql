-- A physical device. It may own several MACs (randomized MACs rotate).
CREATE TABLE devices (
    id                INTEGER PRIMARY KEY,
    first_seen        INTEGER NOT NULL,
    last_seen         INTEGER NOT NULL,
    ip                TEXT,
    hostname          TEXT,
    mdns_name         TEXT,
    services          TEXT    NOT NULL DEFAULT '',
    vendor            TEXT,
    vendor_class      TEXT,
    dhcp_fingerprint  TEXT,
    client_id         TEXT,
    random_mac        INTEGER NOT NULL DEFAULT 0,
    label             TEXT,
    known             INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE device_macs (
    mac         TEXT    PRIMARY KEY,   -- aa:bb:cc:dd:ee:ff
    device_id   INTEGER NOT NULL REFERENCES devices (id) ON DELETE CASCADE,
    first_seen  INTEGER NOT NULL
);
CREATE INDEX device_macs_device ON device_macs (device_id);
