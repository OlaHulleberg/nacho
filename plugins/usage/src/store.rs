use nacho_contracts::services;
use nacho_contracts::storage::{KvGetReq, KvGetRes, KvPutReq};
use nacho_contracts::usage::{UsageLimitSnapshot, UsageRecord};
use serde::{Deserialize, Serialize};

use crate::host::{Host, HostError, call_json, call_void, encode, now_ms};
use crate::manifest::{LIMITS_KEY, NAMESPACE, RECORDS_KEY, STATE_KEY};

const RETENTION_MS: u64 = 90 * 24 * 3_600 * 1_000;
const MAX_RECORDS: usize = 5_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum UsageTab {
    #[default]
    Limits,
    Cost,
    Tokens,
}

impl UsageTab {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "limits" => Some(Self::Limits),
            "cost" => Some(Self::Cost),
            "tokens" => Some(Self::Tokens),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum UsagePeriod {
    H24,
    #[default]
    D7,
    D30,
    D90,
}

impl UsagePeriod {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "24h" | "h24" => Some(Self::H24),
            "7d" | "d7" => Some(Self::D7),
            "30d" | "d30" => Some(Self::D30),
            "90d" | "d90" => Some(Self::D90),
            _ => None,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::H24 => "24h",
            Self::D7 => "7d",
            Self::D30 => "30d",
            Self::D90 => "90d",
        }
    }

    pub(crate) fn duration_ms(self) -> u64 {
        match self {
            Self::H24 => 24 * 3_600 * 1_000,
            Self::D7 => 7 * 24 * 3_600 * 1_000,
            Self::D30 => 30 * 24 * 3_600 * 1_000,
            Self::D90 => 90 * 24 * 3_600 * 1_000,
        }
    }

    pub(crate) fn bucket_count(self) -> usize {
        match self {
            Self::H24 => 24,
            Self::D7 => 7,
            Self::D30 => 30,
            Self::D90 => 30,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Breakdown {
    #[default]
    Model,
    Provider,
    Time,
}

pub(crate) const REFRESH_INFLIGHT_TIMEOUT_MS: u64 = 45_000;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct UsageViewState {
    pub tab: UsageTab,
    pub period: UsagePeriod,
    pub breakdown: Breakdown,
    pub env_filter: Option<String>,
    pub provider_filter: Option<String>,
    pub status_message: Option<String>,
    pub status_is_error: bool,
    pub refreshed_at_ms: Option<u64>,
    pub auto_refreshed_at_ms: Option<u64>,
    pub refreshing_since_ms: Option<u64>,
}

impl UsageViewState {
    pub(crate) fn is_refreshing(&self, now_ms: u64) -> bool {
        self.refreshing_since_ms
            .is_some_and(|started| now_ms.saturating_sub(started) < REFRESH_INFLIGHT_TIMEOUT_MS)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct CachedLimits {
    pub snapshots: Vec<UsageLimitSnapshot>,
    pub checked_at_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct StoredRecords {
    records: Vec<UsageRecord>,
}

pub(crate) async fn load_state<H: Host>(host: &H) -> UsageViewState {
    kv_get(host, STATE_KEY).await.unwrap_or_default()
}

pub(crate) async fn save_state<H: Host>(
    host: &H,
    state: &UsageViewState,
) -> Result<(), HostError> {
    kv_put(host, STATE_KEY, state).await
}

pub(crate) async fn load_limits<H: Host>(host: &H) -> CachedLimits {
    kv_get(host, LIMITS_KEY).await.unwrap_or_default()
}

pub(crate) async fn save_limits<H: Host>(
    host: &H,
    limits: &CachedLimits,
) -> Result<(), HostError> {
    kv_put(host, LIMITS_KEY, limits).await
}

pub(crate) async fn load_records<H: Host>(host: &H) -> Vec<UsageRecord> {
    let mut records = local_records(host).await;
    let req = nacho_contracts::storage::LogTailReq {
        stream: nacho_contracts::usage::REMOTE_USAGE_STREAM.to_owned(),
        limit: MAX_RECORDS,
    };
    if let Ok(tail) = call_json::<_, _, nacho_contracts::storage::LogReadRes>(
        host,
        services::STORAGE,
        "log_tail",
        &req,
    )
    .await
    {
        records.extend(
            tail.entries
                .into_iter()
                .filter_map(|e| serde_json::from_value::<UsageRecord>(e.data).ok()),
        );
        records.sort_by_key(|r| r.timestamp_ms);
        prune_records(&mut records, now_ms());
    }
    records
}

async fn local_records<H: Host>(host: &H) -> Vec<UsageRecord> {
    kv_get::<_, StoredRecords>(host, RECORDS_KEY)
        .await
        .map(|s| s.records)
        .unwrap_or_default()
}

pub(crate) async fn append_record<H: Host>(
    host: &H,
    mut record: UsageRecord,
) -> Result<(), HostError> {
    let current = now_ms();
    if record.timestamp_ms == 0 {
        record.timestamp_ms = current;
    }
    let mut records = local_records(host).await;
    records.push(record);
    prune_records(&mut records, current);
    kv_put(host, RECORDS_KEY, &StoredRecords { records }).await
}

pub(crate) fn prune_records(records: &mut Vec<UsageRecord>, now: u64) {
    if now > RETENTION_MS {
        let cutoff = now - RETENTION_MS;
        records.retain(|rec| rec.timestamp_ms == 0 || rec.timestamp_ms >= cutoff);
    }
    if records.len() > MAX_RECORDS {
        let excess = records.len() - MAX_RECORDS;
        records.drain(..excess);
    }
}

async fn kv_get<H, T>(host: &H, key: &str) -> Option<T>
where
    H: Host,
    T: serde::de::DeserializeOwned,
{
    let req = KvGetReq {
        namespace: NAMESPACE.to_owned(),
        key: key.to_owned(),
    };
    let res: KvGetRes = call_json(host, services::STORAGE, "kv_get", &req).await.ok()?;
    res.value.and_then(|v| serde_json::from_value(v).ok())
}

async fn kv_put<H, T>(host: &H, key: &str, value: &T) -> Result<(), HostError>
where
    H: Host,
    T: Serialize,
{
    let req = KvPutReq {
        namespace: NAMESPACE.to_owned(),
        key: key.to_owned(),
        value: encode(value)?,
    };
    call_void(host, services::STORAGE, "kv_put", &req).await
}
