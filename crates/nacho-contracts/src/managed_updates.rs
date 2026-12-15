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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_auto_update: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetManagedUpdatePolicyReq {
    pub id: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListManagedUpdatesReq {
    #[serde(default)]
    pub sidebar_only: bool,
    #[serde(default)]
    pub cached_only: bool,
}

pub type ListManagedUpdatesRes = Vec<ManagedUpdate>;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedUpdateReq {
    pub id: String,
    #[serde(default)]
    pub background: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ids: Vec<String>,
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
pub struct ManagedUpdateItemRes {
    pub id: String,
    pub ok: bool,
    #[serde(default)]
    pub outcome: ManagedUpdateOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedUpdateRes {
    pub ok: bool,
    #[serde(default)]
    pub outcome: ManagedUpdateOutcome,
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<ManagedUpdateItemRes>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{from_value, json, to_value};

    #[test]
    fn legacy_requests_are_foreground_and_responses_preserve_success() -> serde_json::Result<()> {
        let request: ManagedUpdateReq = from_value(json!({"id":"item"}))?;
        assert!(!request.background);
        assert!(request.ids.is_empty());
        for ok in [true, false] {
            let result: ManagedUpdateRes = from_value(json!({"ok":ok}))?;
            assert_eq!(result.ok, ok);
            assert_eq!(result.outcome, ManagedUpdateOutcome::Applied);
            assert!(result.items.is_empty());
        }
        Ok(())
    }

    #[test]
    fn background_and_outcomes_round_trip() -> serde_json::Result<()> {
        let request = ManagedUpdateReq {
            id: "item".into(),
            background: true,
            ids: Vec::new(),
        };
        let wire = to_value(&request)?;
        assert_eq!(wire["background"], true);
        assert!(wire.get("ids").is_none());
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
                items: Vec::new(),
            };
            let wire = to_value(&result)?;
            assert_eq!(wire["outcome"], name);
            assert!(wire.get("items").is_none());
            assert_eq!(from_value::<ManagedUpdateRes>(wire)?, result);
        }
        Ok(())
    }

    #[test]
    fn batched_request_and_response_round_trip() -> serde_json::Result<()> {
        let request = ManagedUpdateReq {
            id: "*".into(),
            background: false,
            ids: vec!["claude".into(), "codex".into()],
        };
        let wire = to_value(&request)?;
        assert_eq!(wire["id"], "*");
        assert_eq!(wire["ids"], json!(["claude", "codex"]));
        assert_eq!(from_value::<ManagedUpdateReq>(wire)?, request);
        let result = ManagedUpdateRes {
            ok: true,
            outcome: ManagedUpdateOutcome::Applied,
            message: Some("Checked 2 items".into()),
            items: vec![
                ManagedUpdateItemRes {
                    id: "claude".into(),
                    ok: true,
                    outcome: ManagedUpdateOutcome::Applied,
                    message: None,
                },
                ManagedUpdateItemRes {
                    id: "codex".into(),
                    ok: true,
                    outcome: ManagedUpdateOutcome::UpToDate,
                    message: None,
                },
            ],
        };
        let wire = to_value(&result)?;
        assert_eq!(wire["items"].as_array().map(Vec::len), Some(2));
        assert_eq!(from_value::<ManagedUpdateRes>(wire)?, result);
        Ok(())
    }

    #[test]
    fn default_managed_update_omits_remote_auto_update_on_the_wire() -> serde_json::Result<()> {
        let update = ManagedUpdate::default();
        let wire = to_value(&update)?;
        assert!(wire.get("remote_auto_update").is_none());
        assert_eq!(from_value::<ManagedUpdate>(wire)?, update);
        Ok(())
    }

    #[test]
    fn remote_auto_update_round_trips() -> serde_json::Result<()> {
        for enabled in [true, false] {
            let update = ManagedUpdate {
                remote_auto_update: Some(enabled),
                ..Default::default()
            };
            let wire = to_value(&update)?;
            assert_eq!(wire["remote_auto_update"], enabled);
            assert_eq!(from_value::<ManagedUpdate>(wire)?, update);
        }
        Ok(())
    }

    #[test]
    fn managed_update_policy_request_round_trips() -> serde_json::Result<()> {
        let request = SetManagedUpdatePolicyReq {
            id: "worker".into(),
            enabled: true,
        };
        let wire = to_value(&request)?;
        assert_eq!(wire, json!({"id":"worker","enabled":true}));
        assert_eq!(from_value::<SetManagedUpdatePolicyReq>(wire)?, request);
        Ok(())
    }
}
