use super::{
    DENIED, Db, INVALID, MAX_INT, Result,
    devices::{equal, hash, secret_matches},
    valid_key,
};
use serde::Deserialize;
use serde_json::Value;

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
}

#[derive(Deserialize)]
pub(super) struct Challenge {
    pub nonce_sha256: String,
    pub expires_at_ms: i64,
}

pub(super) const CHALLENGE_TTL_MS: i64 = 300_000;

pub(super) fn challenge_key(challenge_id: &str) -> Result<String> {
    if !(16..=128).contains(&challenge_id.len())
        || !challenge_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(INVALID);
    }
    Ok(format!("nacho/enroll/{challenge_id}"))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct IssueChallenge {
    pub challenge_id: String,
    pub nonce_sha256: String,
}

impl IssueChallenge {
    pub fn validate(&self) -> Result<String> {
        let key = challenge_key(&self.challenge_id)?;
        if self.nonce_sha256.len() == 64
            && self
                .nonce_sha256
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            Ok(key)
        } else {
            Err(INVALID)
        }
    }
}

impl Enroll {
    pub fn challenge_key(&self) -> Result<Option<String>> {
        let Self::R2 { challenge_id, .. } = self else {
            return Ok(None);
        };
        challenge_key(challenge_id).map(Some)
    }

    fn name(&self) -> Result<&str> {
        let name = match self {
            Self::R2 { device_name, .. } | Self::Bootstrap { device_name, .. } => {
                device_name.trim()
            }
        };
        if !valid_key(name) || name.len() > 128 {
            return Err(INVALID);
        }
        Ok(name)
    }
}

impl Db {
    pub fn prune(&self, now: i64) -> Result<()> {
        self.rows(
            "DELETE FROM used_nonces WHERE expires_at_ms<=?",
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
        }
        self.mint(name, now)
    }
}
