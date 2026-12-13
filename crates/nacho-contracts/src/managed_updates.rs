use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateStatus {
    #[default]
    Unchecked,
    Current,
    Available,
    Updating,
    Failed,
    Pinned,
    Unavailable,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedUpdate {
    pub id: String,
    pub label: String,
    pub category: String,
    pub target: String,
    pub current_version: Option<String>,
    pub current_build_id: Option<String>,
    pub latest_version: Option<String>,
    pub latest_build_id: Option<String>,
    pub status: UpdateStatus,
    #[serde(default)]
    pub auto_update: bool,
    #[serde(default)]
    pub can_apply: bool,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListManagedUpdatesReq {
    #[serde(default)]
    pub sidebar_only: bool,
    #[serde(default)]
    pub cached_only: bool,
}

pub type ListManagedUpdatesRes = Vec<ManagedUpdate>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedUpdateReq {
    pub id: String,
    #[serde(default)]
    pub background: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManagedUpdateOutcome {
    #[default]
    Applied,
    UpToDate,
    DeferredBusy,
    Skipped,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedUpdateRes {
    pub ok: bool,
    #[serde(default)]
    pub outcome: ManagedUpdateOutcome,
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedUpdateNotice {
    pub message: String,
    pub running: bool,
    pub warning: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{from_value, json, to_value};

    #[test]
    fn legacy_requests_are_foreground_and_responses_preserve_success() -> serde_json::Result<()> {
        let request: ManagedUpdateReq = from_value(json!({"id":"item"}))?;
        assert!(!request.background);
        for ok in [true, false] {
            let result: ManagedUpdateRes = from_value(json!({"ok":ok}))?;
            assert_eq!(result.ok, ok);
            assert_eq!(result.outcome, ManagedUpdateOutcome::Applied);
        }
        Ok(())
    }

    #[test]
    fn background_and_outcomes_round_trip() -> serde_json::Result<()> {
        let request = ManagedUpdateReq {
            id: "item".into(),
            background: true,
        };
        let wire = to_value(&request)?;
        assert_eq!(wire["background"], true);
        assert_eq!(from_value::<ManagedUpdateReq>(wire)?, request);
        for (outcome, name) in [
            (ManagedUpdateOutcome::Applied, "applied"),
            (ManagedUpdateOutcome::UpToDate, "up_to_date"),
            (ManagedUpdateOutcome::DeferredBusy, "deferred_busy"),
            (ManagedUpdateOutcome::Skipped, "skipped"),
            (ManagedUpdateOutcome::Failed, "failed"),
        ] {
            let result = ManagedUpdateRes {
                ok: outcome != ManagedUpdateOutcome::Failed,
                outcome,
                message: None,
            };
            let wire = to_value(&result)?;
            assert_eq!(wire["outcome"], name);
            assert_eq!(from_value::<ManagedUpdateRes>(wire)?, result);
        }
        Ok(())
    }
}
