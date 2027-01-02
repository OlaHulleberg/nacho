CREATE TABLE IF NOT EXISTS devices (
    device_id TEXT PRIMARY KEY, name TEXT NOT NULL, token_hash TEXT UNIQUE NOT NULL,
    hydrated INTEGER NOT NULL DEFAULT 0, created_at_ms INTEGER NOT NULL,
    last_seen_ms INTEGER NOT NULL, revoked_at_ms INTEGER
);
CREATE TABLE IF NOT EXISTS used_nonces (nonce_hash TEXT PRIMARY KEY, expires_at_ms INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS nonce_expiry ON used_nonces(expires_at_ms);
CREATE TABLE IF NOT EXISTS config_items (
    collection TEXT NOT NULL, item_key TEXT NOT NULL, value_json TEXT, rev INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL, updated_by TEXT NOT NULL, PRIMARY KEY(collection, item_key)
);
CREATE INDEX IF NOT EXISTS config_rev ON config_items(rev);
CREATE TABLE IF NOT EXISTS threads (
    zone_id TEXT NOT NULL DEFAULT 'root',
    session_id TEXT PRIMARY KEY, title TEXT NOT NULL, title_source TEXT NOT NULL,
    kind TEXT NOT NULL, parent_session_id TEXT, forked_from_seq INTEGER,
    runtime_id TEXT NOT NULL, project_id TEXT, model_json TEXT,
    last_seq INTEGER NOT NULL, archived INTEGER NOT NULL DEFAULT 0,
    deleted INTEGER NOT NULL DEFAULT 0, created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL, rev INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS threads_rev ON threads(rev);
CREATE INDEX IF NOT EXISTS threads_deleted ON threads(deleted);
CREATE VIRTUAL TABLE IF NOT EXISTS thread_fts USING fts5(
    session_id UNINDEXED, title, body, tokenize='unicode61'
);
CREATE TABLE IF NOT EXISTS sync_meta (id INTEGER PRIMARY KEY CHECK(id=1), rev INTEGER NOT NULL);
INSERT OR IGNORE INTO sync_meta VALUES(1,0);
CREATE TABLE IF NOT EXISTS active_runs (session_id TEXT PRIMARY KEY, expires_at_ms INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS active_expiry ON active_runs(expires_at_ms);

CREATE TABLE IF NOT EXISTS decision_roots (
    zone_id TEXT NOT NULL DEFAULT 'root',
    root_session_id TEXT PRIMARY KEY, revision INTEGER NOT NULL,
    has_pending INTEGER NOT NULL, updated_at_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS plugins (
    plugin_id TEXT PRIMARY KEY, version TEXT NOT NULL, sha256 TEXT NOT NULL, size_bytes INTEGER NOT NULL,
    scope TEXT NOT NULL, provides TEXT NOT NULL, requires TEXT NOT NULL, events TEXT NOT NULL,
    enabled INTEGER NOT NULL, device_id TEXT, updated_at_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS plugin_meta (id INTEGER PRIMARY KEY CHECK(id=1), rev INTEGER NOT NULL);
INSERT OR IGNORE INTO plugin_meta VALUES(1,0);
