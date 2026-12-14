use super::{
    DENIED, Db, INVALID, MAX_INT, Result,
    devices::{equal, hash, random, secret_matches},
    valid_key,
};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub(super) enum Enroll {
    R2 {
        device_name: String,
        challenge_id: String,
        nonce: String,
    },
    Bootstrap {
        device_name: String,
        bootstrap_token: String,
    },
    Pair {
        device_name: String,
        pair_code: String,
    },
}

#[derive(Deserialize)]
pub(super) struct Challenge {
    pub nonce_sha256: String,
    pub expires_at_ms: i64,
}

impl Enroll {
    pub fn challenge_key(&self) -> Result<Option<String>> {
        let Self::R2 { challenge_id, .. } = self else {
            return Ok(None);
        };
        if !(16..=128).contains(&challenge_id.len())
            || !challenge_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            return Err(INVALID);
        }
        Ok(Some(format!("nacho/enroll/{challenge_id}")))
    }

    fn name(&self) -> Result<&str> {
        let name = match self {
            Self::R2 { device_name, .. }
            | Self::Bootstrap { device_name, .. }
            | Self::Pair { device_name, .. } => device_name.trim(),
        };
        if !valid_key(name) || name.len() > 128 {
            return Err(INVALID);
        }
        Ok(name)
    }
}

fn normalized(code: &str) -> String {
    code.chars()
        .filter(|c| !c.is_ascii_whitespace() && *c != '-')
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

impl Db {
    pub fn prune(&self, now: i64) -> Result<()> {
        self.rows(
            "DELETE FROM used_nonces WHERE expires_at_ms<=?",
            vec![now.into()],
        )?;
        self.rows(
            "DELETE FROM pair_codes WHERE expires_at_ms<=?",
            vec![now.into()],
        )?;
        Ok(())
    }

    fn burn(&self, digest: String, expires: i64) -> Result<()> {
        let inserted = self.rows(
            "INSERT OR IGNORE INTO used_nonces VALUES(?,?) RETURNING 1 AS used",
            vec![digest.into(), expires.into()],
        )?;
        inserted.first().map(|_| ()).ok_or(DENIED)
    }

    fn consume_code(&self, code: &str, now: i64) -> Result<()> {
        let digest = hash(&normalized(code));
        let row = self
            .rows(
                "DELETE FROM pair_codes WHERE code_hash=? AND expires_at_ms>? RETURNING code_hash",
                vec![digest.as_str().into(), now.into()],
            )?
            .pop()
            .ok_or(DENIED)?;
        if equal(row["code_hash"].as_str().unwrap_or_default(), &digest) {
            Ok(())
        } else {
            Err(DENIED)
        }
    }

    pub fn enroll(
        &self,
        req: Enroll,
        challenge: Option<Challenge>,
        bootstrap: Option<&str>,
        now: i64,
    ) -> Result<Value> {
        let name = req.name()?;
        self.prune(now)?;
        match &req {
            Enroll::R2 { nonce, .. } => {
                req.challenge_key()?;
                let proof = challenge.ok_or(DENIED)?;
                let digest = hash(nonce);
                if nonce.is_empty()
                    || !(now + 1..=MAX_INT).contains(&proof.expires_at_ms)
                    || !equal(&digest, &proof.nonce_sha256)
                {
                    return Err(DENIED);
                }
                self.burn(digest, proof.expires_at_ms)?;
            }
            Enroll::Bootstrap {
                bootstrap_token, ..
            } => {
                if !secret_matches(bootstrap_token, bootstrap) {
                    return Err(DENIED);
                }
                self.burn(hash(bootstrap_token), MAX_INT)?;
            }
            Enroll::Pair { pair_code, .. } => self.consume_code(pair_code, now)?,
        }
        self.mint(name, now)
    }

    pub fn pair_code(&self, now: i64) -> Result<Value> {
        const ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
        let mut code: String = random::<8>()?
            .iter()
            .map(|b| ALPHABET[(b & 31) as usize] as char)
            .collect();
        let expires = now + 300_000;
        self.prune(now)?;
        self.rows(
            "INSERT INTO pair_codes VALUES(?,?)",
            vec![hash(&code).into(), expires.into()],
        )?;
        code.insert(4, '-');
        Ok(json!({"pair_code":code,"expires_at_ms":expires}))
    }
}
