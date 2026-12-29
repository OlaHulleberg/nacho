pub const PAUSED: &str = "CREATE TABLE IF NOT EXISTS paused_for_update(session_id TEXT PRIMARY KEY,root_id TEXT NOT NULL,update_id TEXT NOT NULL,kind TEXT NOT NULL,harness_id TEXT,paused_at_ms INTEGER NOT NULL)";
pub const ACTIVE: &str = "CREATE TABLE IF NOT EXISTS active_turns(session_id TEXT PRIMARY KEY,root_id TEXT NOT NULL,harness_id TEXT,last_seen_ms INTEGER NOT NULL)";
pub const RECORD: &str = "INSERT OR REPLACE INTO active_turns VALUES(?,?,NULLIF(?,''),?)";
pub const FINISH: &str = "DELETE FROM active_turns WHERE session_id=?";
pub const QUEUE: &str = "INSERT OR REPLACE INTO paused_for_update(session_id,root_id,update_id,kind,harness_id,paused_at_ms) VALUES(?,?,?,?,NULLIF(?,''),?)";
pub const LIST: &str = "SELECT session_id,root_id,kind,update_id FROM paused_for_update WHERE update_id=? ORDER BY paused_at_ms ASC";
pub const UNQUEUE: &str = "DELETE FROM paused_for_update WHERE session_id=? AND update_id=?";
pub const INTENTS: &str = "CREATE TABLE IF NOT EXISTS pending_turn_intents(session_id TEXT PRIMARY KEY,method TEXT NOT NULL,payload TEXT NOT NULL,kind TEXT NOT NULL,turn_id INTEGER NOT NULL,update_id TEXT NOT NULL DEFAULT '',resumed_id TEXT NOT NULL DEFAULT '')";
pub const PERSIST: &str = "INSERT INTO pending_turn_intents(session_id,method,payload,kind,turn_id)
    VALUES(?,?,?,?,?)
    ON CONFLICT(session_id) DO UPDATE SET method=excluded.method,payload=excluded.payload,
        kind=excluded.kind,turn_id=excluded.turn_id,resumed_id=''
    WHERE pending_turn_intents.update_id=''";
pub const CLEAR: &str = "DELETE FROM pending_turn_intents WHERE session_id=?";
pub const PAUSE: &str = "UPDATE pending_turn_intents SET method='resume',kind='paused_mid_turn',payload=? WHERE session_id=?";

pub fn check_persisted(written: usize) -> Result<(), nacho_kernel::KernelError> {
    if written == 0 {
        return Err(nacho_kernel::KernelError::plugin(
            "turn_busy",
            "Thread already has a pending turn",
        ));
    }
    Ok(())
}

