CREATE TABLE IF NOT EXISTS github_cloud_account (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    connected INTEGER NOT NULL DEFAULT 0,
    token TEXT,
    refresh_token TEXT,
    token_expires_at_ms INTEGER,
    refresh_token_expires_at_ms INTEGER,
    auth_mode TEXT,
    identity TEXT,
    identity_id INTEGER,
    identity_name TEXT,
    identity_email TEXT,
    app_id TEXT,
    installation_id TEXT,
    credential_generation INTEGER NOT NULL DEFAULT 0,
    policy TEXT NOT NULL DEFAULT 'full_access',
    policy_revision INTEGER NOT NULL DEFAULT 0,
    git_name_override TEXT,
    git_email_override TEXT,
    git_identity_revision INTEGER NOT NULL DEFAULT 0,
    coauthor_commits INTEGER NOT NULL DEFAULT 1,
    repo_policies_json TEXT NOT NULL DEFAULT '[]',
    warning TEXT,
    created_at_ms INTEGER NOT NULL DEFAULT 0,
    updated_at_ms INTEGER NOT NULL DEFAULT 0,
    disconnected_at_ms INTEGER
);

CREATE TABLE IF NOT EXISTS github_cloud_device_flow (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    device_code TEXT NOT NULL,
    user_code TEXT NOT NULL,
    verification_uri TEXT NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    interval_secs INTEGER NOT NULL DEFAULT 5,
    last_poll_ms INTEGER NOT NULL DEFAULT 0,
    created_at_ms INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS github_managed_hooks (
    id TEXT PRIMARY KEY,
    route TEXT NOT NULL UNIQUE,
    record TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS github_hook_inbox (
    receipt INTEGER PRIMARY KEY AUTOINCREMENT,
    hook TEXT NOT NULL,
    delivery TEXT NOT NULL,
    event TEXT NOT NULL,
    body TEXT NOT NULL,
    created_ms INTEGER NOT NULL,
    UNIQUE (hook, delivery)
);
CREATE INDEX IF NOT EXISTS github_hook_inbox_expiry ON github_hook_inbox(created_ms);
