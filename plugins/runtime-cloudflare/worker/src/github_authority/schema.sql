CREATE TABLE IF NOT EXISTS github_cloud_account (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    connected INTEGER NOT NULL DEFAULT 0,
    token TEXT,
    auth_mode TEXT,
    identity TEXT,
    app_id TEXT,
    installation_id TEXT,
    credential_generation INTEGER NOT NULL DEFAULT 0,
    policy TEXT NOT NULL DEFAULT 'full_access',
    policy_revision INTEGER NOT NULL DEFAULT 0,
    repo_policies_json TEXT NOT NULL DEFAULT '[]',
    warning TEXT,
    created_at_ms INTEGER NOT NULL DEFAULT 0,
    updated_at_ms INTEGER NOT NULL DEFAULT 0,
    disconnected_at_ms INTEGER
)
