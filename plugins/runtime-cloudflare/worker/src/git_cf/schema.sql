CREATE TABLE IF NOT EXISTS git_binding (
    session_id TEXT PRIMARY KEY,
    workspace_session_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    owner TEXT NOT NULL,
    repo TEXT NOT NULL,
    repo_id INTEGER,
    origin TEXT NOT NULL,
    binding_generation INTEGER NOT NULL,
    credential_generation INTEGER NOT NULL DEFAULT 0,
    policy_revision INTEGER NOT NULL DEFAULT 0,
    provider_id TEXT NOT NULL DEFAULT '',
    provider_service TEXT NOT NULL DEFAULT '',
    instance_id TEXT NOT NULL DEFAULT '',
    instance_generation INTEGER NOT NULL DEFAULT 0,
    boot_id TEXT,
    updated_at_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS git_invocation (
    zone_id TEXT NOT NULL DEFAULT 'root',
    invocation_id TEXT PRIMARY KEY,
    handle_digest TEXT UNIQUE,
    capability_digest TEXT UNIQUE,
    kind TEXT NOT NULL,
    logical_session_id TEXT NOT NULL,
    root_session_id TEXT NOT NULL,
    workspace_session_id TEXT NOT NULL,
    binding_generation INTEGER NOT NULL,
    credential_generation INTEGER,
    policy_revision INTEGER,
    owner TEXT NOT NULL,
    repo TEXT NOT NULL,
    provider_id TEXT NOT NULL DEFAULT '',
    provider_service TEXT NOT NULL DEFAULT '',
    instance_id TEXT NOT NULL DEFAULT '',
    instance_generation INTEGER NOT NULL DEFAULT 0,
    boot_id TEXT,
    turn_id TEXT,
    call_id TEXT,
    external INTEGER NOT NULL DEFAULT 0,
    scope_read INTEGER NOT NULL DEFAULT 1,
    scope_intent INTEGER NOT NULL DEFAULT 0,
    deadline_ms INTEGER NOT NULL,
    state TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    closed_at_ms INTEGER
);
CREATE INDEX IF NOT EXISTS git_invocation_deadline ON git_invocation(deadline_ms);
CREATE TABLE IF NOT EXISTS git_permit (
    permit_id TEXT PRIMARY KEY,
    invocation_id TEXT NOT NULL,
    decision_id TEXT,
    write_request_id TEXT,
    authorization TEXT NOT NULL,
    binding_generation INTEGER NOT NULL,
    credential_generation INTEGER NOT NULL,
    policy_revision INTEGER NOT NULL,
    owner TEXT NOT NULL,
    repo TEXT NOT NULL,
    repo_id INTEGER,
    ref_name TEXT NOT NULL,
    old_oid TEXT NOT NULL,
    new_oid TEXT NOT NULL,
    proof_verdict TEXT,
    issued_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    state TEXT NOT NULL,
    claimed_at_ms INTEGER,
    spent_at_ms INTEGER,
    updated_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS git_permit_invocation ON git_permit(invocation_id, state);
CREATE INDEX IF NOT EXISTS git_permit_expiry ON git_permit(expires_at_ms);
CREATE TABLE IF NOT EXISTS git_intent_pending (
    invocation_id TEXT PRIMARY KEY,
    request_id TEXT NOT NULL,
    summary TEXT NOT NULL,
    detail TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS git_finish_result (
    invocation_id TEXT PRIMARY KEY,
    response_json TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
);
