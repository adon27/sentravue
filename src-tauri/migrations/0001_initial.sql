-- Sentravue initial schema.
-- Timestamps are UTC, stored as ISO-8601 text (portable to PostgreSQL timestamptz).

CREATE TABLE roles (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    name        TEXT NOT NULL UNIQUE,
    description TEXT NOT NULL DEFAULT '',
    is_builtin  INTEGER NOT NULL DEFAULT 0,
    created_at  TEXT NOT NULL
);

-- One row per granted permission. Permission names are defined in
-- src/security/permissions.rs.
CREATE TABLE role_permissions (
    role_id    INTEGER NOT NULL REFERENCES roles(id) ON DELETE CASCADE,
    permission TEXT NOT NULL,
    PRIMARY KEY (role_id, permission)
);

CREATE TABLE users (
    id                   INTEGER PRIMARY KEY AUTOINCREMENT,
    username             TEXT NOT NULL UNIQUE COLLATE NOCASE,
    display_name         TEXT NOT NULL DEFAULT '',
    password_hash        TEXT NOT NULL,
    role_id              INTEGER NOT NULL REFERENCES roles(id),
    is_active            INTEGER NOT NULL DEFAULT 1,
    must_change_password INTEGER NOT NULL DEFAULT 0,
    failed_attempts      INTEGER NOT NULL DEFAULT 0,
    locked_until         TEXT,
    last_login_at        TEXT,
    created_at           TEXT NOT NULL,
    updated_at           TEXT NOT NULL
);

-- Nested organisation: site / building / floor / department / custom.
CREATE TABLE device_groups (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    parent_id  INTEGER REFERENCES device_groups(id) ON DELETE CASCADE,
    name       TEXT NOT NULL,
    kind       TEXT NOT NULL DEFAULT 'custom',
    sort_order INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL
);
CREATE INDEX idx_device_groups_parent ON device_groups(parent_id);

CREATE TABLE devices (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    name             TEXT NOT NULL,
    kind             TEXT NOT NULL,             -- ip_camera | nvr | dvr | hybrid_dvr
    driver           TEXT NOT NULL,             -- onvif | rtsp | dahua | hikvision
    manufacturer     TEXT NOT NULL DEFAULT '',
    model            TEXT NOT NULL DEFAULT '',
    firmware         TEXT NOT NULL DEFAULT '',
    serial_number    TEXT NOT NULL DEFAULT '',
    host             TEXT NOT NULL,
    http_port        INTEGER NOT NULL DEFAULT 80,
    rtsp_port        INTEGER NOT NULL DEFAULT 554,
    use_https        INTEGER NOT NULL DEFAULT 0,
    username         TEXT NOT NULL DEFAULT '',
    -- DPAPI-protected blob. Never plaintext.
    password_enc     BLOB,
    rtsp_transport   TEXT NOT NULL DEFAULT 'tcp', -- tcp | udp
    group_id         INTEGER REFERENCES device_groups(id) ON DELETE SET NULL,
    enabled          INTEGER NOT NULL DEFAULT 1,
    status           TEXT NOT NULL DEFAULT 'unknown', -- unknown | online | offline | auth_failed | error
    status_detail    TEXT NOT NULL DEFAULT '',
    last_seen_at     TEXT,
    notes            TEXT NOT NULL DEFAULT '',
    created_at       TEXT NOT NULL,
    updated_at       TEXT NOT NULL,
    UNIQUE (host, http_port, rtsp_port, driver)
);
CREATE INDEX idx_devices_group ON devices(group_id);
CREATE INDEX idx_devices_status ON devices(status);

CREATE TABLE channels (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    device_id        INTEGER NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    channel_number   INTEGER NOT NULL,
    name             TEXT NOT NULL,
    enabled          INTEGER NOT NULL DEFAULT 1,
    -- Stream locations. For ONVIF these are filled from GetStreamUri; for
    -- RTSP devices they are entered or generated from a URL template.
    -- They never contain credentials.
    main_stream_url  TEXT NOT NULL DEFAULT '',
    sub_stream_url   TEXT NOT NULL DEFAULT '',
    onvif_main_token TEXT NOT NULL DEFAULT '',
    onvif_sub_token  TEXT NOT NULL DEFAULT '',
    ptz_capable      INTEGER NOT NULL DEFAULT 0,
    codec            TEXT NOT NULL DEFAULT '',
    width            INTEGER NOT NULL DEFAULT 0,
    height           INTEGER NOT NULL DEFAULT 0,
    status           TEXT NOT NULL DEFAULT 'unknown',
    created_at       TEXT NOT NULL,
    updated_at       TEXT NOT NULL,
    UNIQUE (device_id, channel_number)
);
CREATE INDEX idx_channels_device ON channels(device_id);

-- Scoped access. A role with no rows here has no channel access unless it
-- holds the 'channels.all' permission.
CREATE TABLE role_channel_access (
    role_id    INTEGER NOT NULL REFERENCES roles(id) ON DELETE CASCADE,
    channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    PRIMARY KEY (role_id, channel_id)
);
CREATE TABLE role_group_access (
    role_id  INTEGER NOT NULL REFERENCES roles(id) ON DELETE CASCADE,
    group_id INTEGER NOT NULL REFERENCES device_groups(id) ON DELETE CASCADE,
    PRIMARY KEY (role_id, group_id)
);

CREATE TABLE layouts (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id     INTEGER REFERENCES users(id) ON DELETE CASCADE, -- NULL = shared
    name        TEXT NOT NULL,
    rows        INTEGER NOT NULL,
    cols        INTEGER NOT NULL,
    -- JSON array of {index, channel_id, row_span, col_span}
    tiles       TEXT NOT NULL DEFAULT '[]',
    is_favorite INTEGER NOT NULL DEFAULT 0,
    sort_order  INTEGER NOT NULL DEFAULT 0,
    created_at  TEXT NOT NULL,
    updated_at  TEXT NOT NULL
);
CREATE INDEX idx_layouts_user ON layouts(user_id);

CREATE TABLE events (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    occurred_at     TEXT NOT NULL,
    kind            TEXT NOT NULL,   -- device_offline | device_online | video_loss | motion | storage_warning | ...
    severity        TEXT NOT NULL,   -- info | warning | critical
    source          TEXT NOT NULL DEFAULT 'system', -- system | onvif | dahua | hikvision
    device_id       INTEGER REFERENCES devices(id) ON DELETE SET NULL,
    channel_id      INTEGER REFERENCES channels(id) ON DELETE SET NULL,
    message         TEXT NOT NULL,
    details         TEXT NOT NULL DEFAULT '{}',
    acknowledged_by INTEGER REFERENCES users(id) ON DELETE SET NULL,
    acknowledged_at TEXT
);
CREATE INDEX idx_events_time ON events(occurred_at);
CREATE INDEX idx_events_kind ON events(kind);
CREATE INDEX idx_events_device ON events(device_id);
CREATE INDEX idx_events_channel ON events(channel_id);
CREATE INDEX idx_events_unack ON events(acknowledged_at) WHERE acknowledged_at IS NULL;

CREATE TABLE storage_locations (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    name          TEXT NOT NULL,
    path          TEXT NOT NULL UNIQUE,
    enabled       INTEGER NOT NULL DEFAULT 1,
    -- Stop recording / raise alerts when free space drops below this.
    min_free_gb   INTEGER NOT NULL DEFAULT 10,
    retention_days INTEGER NOT NULL DEFAULT 30,
    created_at    TEXT NOT NULL
);

CREATE TABLE recording_schedules (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    channel_id  INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    mode        TEXT NOT NULL,       -- continuous | scheduled | event
    profile     TEXT NOT NULL DEFAULT 'main',
    -- JSON: 7 arrays of [startMinute, endMinute] ranges (Mon..Sun). Ignored for continuous.
    weekly      TEXT NOT NULL DEFAULT '[]',
    enabled     INTEGER NOT NULL DEFAULT 1,
    created_at  TEXT NOT NULL,
    UNIQUE (channel_id)
);

-- Metadata only. Video data lives on disk.
CREATE TABLE recordings (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    channel_id   INTEGER REFERENCES channels(id) ON DELETE SET NULL,
    location_id  INTEGER REFERENCES storage_locations(id) ON DELETE SET NULL,
    file_path    TEXT NOT NULL UNIQUE,
    started_at   TEXT NOT NULL,
    ended_at     TEXT,
    trigger      TEXT NOT NULL,      -- manual | continuous | scheduled | event
    codec        TEXT NOT NULL DEFAULT '',
    size_bytes   INTEGER NOT NULL DEFAULT 0,
    frame_count  INTEGER NOT NULL DEFAULT 0,
    sha256       TEXT,               -- set when the segment is finalised
    status       TEXT NOT NULL DEFAULT 'recording' -- recording | complete | corrupt | missing
);
CREATE INDEX idx_recordings_channel_time ON recordings(channel_id, started_at);
CREATE INDEX idx_recordings_status ON recordings(status);

CREATE TABLE settings (
    key        TEXT PRIMARY KEY,
    value      TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

-- Per-user preferences (theme, last layout, ...).
CREATE TABLE user_preferences (
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    key     TEXT NOT NULL,
    value   TEXT NOT NULL,
    PRIMARY KEY (user_id, key)
);

-- Networks the administrator has authorised for discovery scans (CIDR).
CREATE TABLE authorized_networks (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    cidr       TEXT NOT NULL UNIQUE,
    label      TEXT NOT NULL DEFAULT '',
    created_by INTEGER REFERENCES users(id) ON DELETE SET NULL,
    created_at TEXT NOT NULL
);

-- Append-only audit trail. Each row's hash covers its content plus the
-- previous row's hash, so removal or alteration breaks the chain.
CREATE TABLE audit_log (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    occurred_at TEXT NOT NULL,
    user_id     INTEGER,
    username    TEXT NOT NULL DEFAULT '',
    action      TEXT NOT NULL,
    target      TEXT NOT NULL DEFAULT '',
    outcome     TEXT NOT NULL DEFAULT 'success', -- success | failure | denied
    details     TEXT NOT NULL DEFAULT '{}',
    prev_hash   TEXT NOT NULL,
    hash        TEXT NOT NULL
);
CREATE INDEX idx_audit_time ON audit_log(occurred_at);
CREATE INDEX idx_audit_action ON audit_log(action);
CREATE INDEX idx_audit_user ON audit_log(user_id);

-- Application-level tamper resistance: rows cannot be changed. Deletion is
-- only possible through the retention routine, which sets the purge marker
-- inside the same transaction and records its own audit entry.
CREATE TABLE audit_purge_marker (
    id      INTEGER PRIMARY KEY CHECK (id = 1),
    allowed INTEGER NOT NULL DEFAULT 0
);
INSERT INTO audit_purge_marker (id, allowed) VALUES (1, 0);

CREATE TRIGGER audit_log_no_update
BEFORE UPDATE ON audit_log
BEGIN
    SELECT RAISE(ABORT, 'audit records are immutable');
END;

CREATE TRIGGER audit_log_no_delete
BEFORE DELETE ON audit_log
WHEN (SELECT allowed FROM audit_purge_marker WHERE id = 1) = 0
BEGIN
    SELECT RAISE(ABORT, 'audit records cannot be deleted');
END;
