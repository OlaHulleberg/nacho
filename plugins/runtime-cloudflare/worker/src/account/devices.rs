use super::{DENIED, Db, INVALID, Result, STORAGE, flag, valid_key};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub(super) fn hash(input: &str) -> String {
    hex_lower(Sha256::digest(input.as_bytes()))
}

pub(super) fn equal(left: &str, right: &str) -> bool {
    super::equal_bytes(left.as_bytes(), right.as_bytes())
}

pub(crate) fn secret_matches(input: &str, expected: Option<&str>) -> bool {
    expected.is_some_and(|s| !s.trim().is_empty() && equal(&hash(input), &hash(s)))
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|_| STORAGE)?;
    Ok(bytes)
}

pub(super) fn hex<const N: usize>() -> Result<String> {
    use std::fmt::Write;
    let mut out = String::with_capacity(N * 2);
    for byte in random::<N>()? {
        write!(out, "{byte:02x}").map_err(|_| STORAGE)?;
    }
    Ok(out)
}

impl Db {
    pub fn mint(&self, name: &str, now: i64) -> Result<Value> {
        let id = format!("dev_{}", hex::<8>()?);
        let token = format!("ndev_{}", hex::<32>()?);
        self.rows(
            "INSERT INTO devices(device_id,name,token_hash,created_at_ms,last_seen_ms)
             VALUES(?,?,?,?,?)",
            vec![
                id.as_str().into(),
                name.into(),
                hash(&token).into(),
                now.into(),
                now.into(),
            ],
        )?;
        Ok(json!({"device_id":id,"device_token":token,"rev":self.rev()?}))
    }

    pub fn verify(&self, token: &str, now: i64) -> Result<Value> {
        let digest = hash(token);
        let mut rows = self.rows(
            "SELECT device_id,hydrated,last_seen_ms,token_hash FROM devices
            WHERE token_hash=? AND revoked_at_ms IS NULL",
            vec![digest.as_str().into()],
        )?;
        let Some(row) = rows
            .pop()
            .filter(|r| r["token_hash"].as_str().is_some_and(|s| equal(s, &digest)))
        else {
            return Ok(json!({"valid":false}));
        };
        let id = row["device_id"].as_str().ok_or(STORAGE)?;
        if now - row["last_seen_ms"].as_i64().ok_or(STORAGE)? >= 60_000 {
            self.rows(
                "UPDATE devices SET last_seen_ms=? WHERE device_id=?",
                vec![now.into(), id.into()],
            )?;
        }
        Ok(json!({"valid":true,"device_id":id,"hydrated":row["hydrated"]==1}))
    }

    pub fn active(&self, id: &str) -> Result<bool> {
        self.rows(
            "SELECT hydrated FROM devices WHERE device_id=? AND revoked_at_ms IS NULL",
            vec![id.into()],
        )?
        .pop()
        .map(|row| row["hydrated"] == 1)
        .ok_or(DENIED)
    }

    pub fn devices(&self, current: &str) -> Result<Value> {
        let mut rows = self.rows(
            "SELECT device_id,name,hydrated,created_at_ms,last_seen_ms,revoked_at_ms
            FROM devices ORDER BY created_at_ms,device_id",
            vec![],
        )?;
        for row in &mut rows {
            flag(row, "hydrated");
            row["current"] = json!(row["device_id"] == current);
        }
        Ok(json!({"devices":rows}))
    }

    pub fn revoke(&self, id: &str, now: i64) -> Result<Value> {
        if !valid_key(id) {
            return Err(INVALID);
        }
        self.rows(
            "UPDATE devices SET revoked_at_ms=? WHERE device_id=? AND revoked_at_ms IS NULL",
            vec![now.into(), id.into()],
        )?;
        Ok(json!({"ok":true}))
    }
}

fn hex_lower(bytes: impl AsRef<[u8]>) -> String {
    use std::fmt::Write as _;
    let bytes = bytes.as_ref();
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}
