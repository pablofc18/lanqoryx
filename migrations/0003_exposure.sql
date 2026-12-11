-- Port mappings seen on the router through UPnP. removed_at is NULL while open.
CREATE TABLE port_mappings (
    id               INTEGER PRIMARY KEY,
    protocol         TEXT    NOT NULL,
    external_port    INTEGER NOT NULL,
    internal_client  TEXT    NOT NULL,
    internal_port    INTEGER NOT NULL,
    description      TEXT    NOT NULL,
    enabled          INTEGER NOT NULL,
    lease_secs       INTEGER NOT NULL,
    remote_host      TEXT    NOT NULL,
    first_seen       INTEGER NOT NULL,
    last_seen        INTEGER NOT NULL,
    removed_at       INTEGER
);
CREATE INDEX port_mappings_open ON port_mappings (removed_at);

-- One row per period with the same public IP.
CREATE TABLE public_ips (
    id          INTEGER PRIMARY KEY,
    ip          TEXT    NOT NULL,
    first_seen  INTEGER NOT NULL,
    last_seen   INTEGER NOT NULL
);
