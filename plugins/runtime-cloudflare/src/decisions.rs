use std::collections::{BTreeMap, BTreeSet};

use nacho_contracts::decision::{DecisionKind, DecisionRecord, DecisionStatus, ListDecisionsRes};
use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::runtime::RuntimeDecisionActionReq;
use nacho_contracts::services;
use nacho_contracts::storage::{KvDeleteReq, KvListReq, KvListRes};
use nacho_contracts::topics;
use nacho_contracts::ui::{UiActionReq, UiActionRes};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::api::{self, CloudflareConfig};
use crate::host::{Host, HostError, call_json};
use crate::manifest::{NAMESPACE, RUNTIME_ID};

const PROJECTION_NAMESPACE: &str = "decision_projections";
const ROOT_STATE_PREFIX: &str = "decisions_roots:";
const DECISIONS_PLUGIN_ID: &str = "nacho.decisions";
const PAGE_LIMIT: usize = 200;
const ACTION_TIMEOUT_MS: u64 = 30_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct DecisionRoot {
    pub root_session_id: String,
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub has_pending: bool,
    #[serde(default)]
    pub updated_at_ms: u64,
    #[serde(default)]
    pub deleted: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct RootsPage {
    #[serde(default)]
    roots: Vec<DecisionRoot>,
    #[serde(default)]
    next: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct RootMarker {
    #[serde(default)]
    revision: u64,
    #[serde(default)]
    has_pending: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct RootsState {
    #[serde(default)]
    roots: BTreeMap<String, RootMarker>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProjectionEntry {
    deployment: String,
    root_session_id: String,
    runtime_id: String,
    decision: DecisionRecord,
    #[serde(default)]
    fetched_at_ms: u64,
}

fn invalid(message: &str) -> HostError {
    HostError::new("invalid_request", message)
}

fn deployment_key(config: &CloudflareConfig) -> String {
    config
        .deployment_id
        .as_deref()
        .or(config.account_id.as_deref())
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(config.worker_url.trim())
        .to_owned()
}

fn roots_state_key(config: &CloudflareConfig) -> String {
    format!("{ROOT_STATE_PREFIX}{}", deployment_key(config))
}

fn encode_segment(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn projection_key(deployment: &str, root: &str, decision: &str) -> String {
    format!(
        "{}/{}/{}",
        encode_segment(deployment),
        encode_segment(root),
        encode_segment(decision)
    )
}

pub(crate) fn safe_session_id(value: &str) -> bool {
    let trimmed = value.trim();
    !trimmed.is_empty()
        && trimmed.len() <= 256
        && trimmed != "."
        && trimmed != ".."
        && !matches!(trimmed, "account-v1" | "ui" | "sandbox-pool")
        && trimmed
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn safe_decision_id(value: &str) -> bool {
    let trimmed = value.trim();
    !trimmed.is_empty()
        && trimmed.len() <= 256
        && !trimmed
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace() || matches!(ch, '/' | '\\' | '?' | '#'))
}

fn redact(record: &mut DecisionRecord) {
    record.request.handler = Default::default();
}

async fn worker_get<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    url: &str,
) -> Result<Value, HostError> {
    let request = HttpRequest {
        method: "GET".to_owned(),
        url: url.to_owned(),
        headers: api::auth_headers(config),
        body: None,
        timeout_ms: Some(20_000),
    };
    let response: HttpResponse = call_json(host, services::HTTP, "request", &request).await?;
    api::report_http_status(host, config, response.status).await;
    if !(200..300).contains(&response.status) {
        return Err(HostError::new(
            "cloudflare_http",
            format!("Worker returned HTTP {}.", response.status),
        ));
    }
    serde_json::from_str(&response.body)
        .map_err(|error| HostError::new("cloudflare_decode", error.to_string()))
}

async fn worker_post<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    url: &str,
    body: &impl Serialize,
    timeout_ms: u64,
) -> Result<HttpResponse, HostError> {
    let serialized = serde_json::to_string(body)
        .map_err(|error| HostError::new("serialize", error.to_string()))?;
    let mut headers = api::auth_headers(config);
    headers.insert("content-type".to_owned(), "application/json".to_owned());
    let request = HttpRequest {
        method: "POST".to_owned(),
        url: url.to_owned(),
        headers,
        body: Some(serialized),
        timeout_ms: Some(timeout_ms),
    };
    let response: HttpResponse = call_json(host, services::HTTP, "request", &request).await?;
    api::report_http_status(host, config, response.status).await;
    Ok(response)
}

async fn fetch_roots<H: Host>(
    host: &H,
    config: &CloudflareConfig,
) -> Result<Vec<DecisionRoot>, HostError> {
    let base = config.worker_url.trim_end_matches('/');
    let mut after: Option<String> = None;
    let mut roots = Vec::new();
    for _ in 0..100 {
        let mut url = format!("{base}/sync/decision-roots?limit={PAGE_LIMIT}");
        if let Some(cursor) = after.as_deref() {
            url.push_str("&after=");
            url.push_str(&encode_segment(cursor));
        }
        let page: RootsPage = serde_json::from_value(worker_get(host, config, &url).await?)
            .map_err(|error| HostError::new("cloudflare_decode", error.to_string()))?;
        roots.extend(page.roots);
        let Some(next) = page.next.filter(|value| !value.trim().is_empty()) else {
            return Ok(roots);
        };
        if after.as_deref() == Some(next.as_str()) {
            return Err(HostError::new(
                "cloudflare_decisions",
                "Decision root pagination did not advance.",
            ));
        }
        after = Some(next);
    }
    Err(HostError::new(
        "cloudflare_decisions",
        "Decision root pagination exceeded the limit.",
    ))
}

async fn fetch_pending<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    root: &str,
) -> Result<Vec<DecisionRecord>, HostError> {
    if !safe_session_id(root) {
        return Err(invalid("Invalid cloud decision root."));
    }
    let url = api::worker_endpoint(config, root, "service/service.decisions/list");
    let response = worker_post(
        host,
        config,
        &url,
        &json!({"session_id": root, "include_resolved": false}),
        20_000,
    )
    .await?;
    if !(200..300).contains(&response.status) {
        return Err(HostError::new(
            "cloudflare_http",
            format!("Worker returned HTTP {}.", response.status),
        ));
    }
    let parsed: ListDecisionsRes = serde_json::from_str(&response.body)
        .map_err(|error| HostError::new("cloudflare_decode", error.to_string()))?;
    Ok(parsed
        .decisions
        .into_iter()
        .filter(|record| safe_decision_id(&record.id))
        .collect())
}

async fn list_projections<H: Host>(host: &H) -> Result<Vec<(String, ProjectionEntry)>, HostError> {
    let request = KvListReq {
        namespace: PROJECTION_NAMESPACE.to_owned(),
        prefix: String::new(),
    };
    let listed: KvListRes = call_json(host, services::STORAGE, "kv_list", &request).await?;
    let mut out = Vec::with_capacity(listed.entries.len());
    for entry in listed.entries {
        if let Ok(value) = serde_json::from_value::<ProjectionEntry>(entry.value) {
            out.push((entry.key, value));
        }
    }
    Ok(out)
}

async fn delete_projection<H: Host>(host: &H, key: &str) -> Result<(), HostError> {
    let request = KvDeleteReq {
        namespace: PROJECTION_NAMESPACE.to_owned(),
        key: key.to_owned(),
    };
    let _ = call_json::<_, _, Value>(host, services::STORAGE, "kv_delete", &request).await?;
    Ok(())
}

async fn put_projection<H: Host>(host: &H, key: &str, entry: &ProjectionEntry) -> Result<(), HostError> {
    crate::store::put_ephemeral(host, PROJECTION_NAMESPACE, key, entry).await
}

async fn emit_decisions_updated<H: Host>(host: &H) {
    let _ = host
        .emit(
            topics::UI_UPDATED,
            json!({"kind": "state", "plugin_id": DECISIONS_PLUGIN_ID}),
        )
        .await;
}

fn projection_entry(
    deployment: &str,
    root: &str,
    record: DecisionRecord,
) -> ProjectionEntry {
    ProjectionEntry {
        deployment: deployment.to_owned(),
        root_session_id: root.to_owned(),
        runtime_id: RUNTIME_ID.to_owned(),
        decision: record,
        fetched_at_ms: crate::release::now_ms().max(0) as u64,
    }
}

async fn replace_root<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    root: &str,
    records: Vec<DecisionRecord>,
) -> Result<bool, HostError> {
    let deployment = deployment_key(config);
    let existing: BTreeMap<String, (String, DecisionRecord)> = list_projections(host)
        .await?
        .into_iter()
        .filter(|(_, entry)| entry.deployment == deployment && entry.root_session_id == root)
        .map(|(key, entry)| (entry.decision.id.clone(), (key, entry.decision)))
        .collect();
    let mut remaining = existing;
    let mut changed = false;
    for mut record in records {
        redact(&mut record);
        let id = record.id.clone();
        if let Some((_, old)) = remaining.remove(&id)
            && serde_json::to_value(&old).ok() == serde_json::to_value(&record).ok()
        {
            continue;
        }
        let key = projection_key(&deployment, root, &id);
        put_projection(host, &key, &projection_entry(&deployment, root, record)).await?;
        changed = true;
    }
    for (key, _) in remaining.into_values() {
        delete_projection(host, &key).await?;
        changed = true;
    }
    if changed {
        emit_decisions_updated(host).await;
    }
    Ok(changed)
}

pub(crate) async fn clear_root<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    root: &str,
) -> Result<bool, HostError> {
    let deployment = deployment_key(config);
    let keys: Vec<String> = list_projections(host)
        .await?
        .into_iter()
        .filter(|(_, entry)| entry.deployment == deployment && entry.root_session_id == root)
        .map(|(key, _)| key)
        .collect();
    let changed = !keys.is_empty();
    for key in keys {
        delete_projection(host, &key).await?;
    }
    if changed {
        emit_decisions_updated(host).await;
    }
    Ok(changed)
}

async fn load_state<H: Host>(host: &H, config: &CloudflareConfig) -> RootsState {
    crate::store::get(host, NAMESPACE, &roots_state_key(config))
        .await
        .ok()
        .flatten()
        .unwrap_or_default()
}

async fn save_state<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    state: &RootsState,
) -> Result<(), HostError> {
    crate::store::put(host, NAMESPACE, &roots_state_key(config), state).await
}

async fn refresh_root_with_error<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    root: &str,
) -> Result<Vec<DecisionRecord>, HostError> {
    let records = fetch_pending(host, config, root).await?;
    replace_root(host, config, root, records.clone()).await?;
    Ok(records)
}

async fn root_projected<H: Host>(
    host: &H,
    deployment: &str,
    root: &str,
) -> Result<bool, HostError> {
    Ok(list_projections(host).await?.into_iter().any(|(_, entry)| {
        entry.deployment == deployment && entry.root_session_id == root
    }))
}

pub(crate) async fn clear_all<H: Host>(host: &H) {
    let Ok(entries) = list_projections(host).await else {
        return;
    };
    let mut changed = false;
    for (key, _) in entries {
        if delete_projection(host, &key).await.is_ok() {
            changed = true;
        }
    }
    let keys: Vec<String> = call_json::<_, _, KvListRes>(
        host,
        services::STORAGE,
        "kv_list",
        &KvListReq {
            namespace: NAMESPACE.to_owned(),
            prefix: ROOT_STATE_PREFIX.to_owned(),
        },
    )
    .await
    .ok()
    .map(|listed| listed.entries.into_iter().map(|entry| entry.key).collect())
    .unwrap_or_default();
    for key in keys {
        let _ = call_json::<_, _, Value>(
            host,
            services::STORAGE,
            "kv_delete",
            &json!({"namespace": NAMESPACE, "key": key}),
        )
        .await;
    }
    if changed {
        emit_decisions_updated(host).await;
    }
}

async fn clear_other_deployments<H: Host>(
    host: &H,
    deployment: &str,
) -> Result<bool, HostError> {
    let mut changed = false;
    for (key, entry) in list_projections(host).await? {
        if entry.deployment != deployment {
            delete_projection(host, &key).await?;
            changed = true;
        }
    }
    if changed {
        emit_decisions_updated(host).await;
    }
    Ok(changed)
}

async fn clear_unknown_roots<H: Host>(
    host: &H,
    deployment: &str,
    roots: &BTreeMap<String, DecisionRoot>,
    state: &mut RootsState,
) -> Result<(), HostError> {
    let stale: Vec<(String, String)> = list_projections(host)
        .await?
        .into_iter()
        .filter(|(_, entry)| {
            entry.deployment == deployment
                && !roots
                    .get(&entry.root_session_id)
                    .is_some_and(|root| root.has_pending && !root.deleted)
        })
        .map(|(key, entry)| (key, entry.root_session_id))
        .collect();
    let mut changed = false;
    let mut stale_roots = BTreeSet::new();
    for (key, root) in stale {
        delete_projection(host, &key).await?;
        stale_roots.insert(root);
        changed = true;
    }
    for root in stale_roots {
        state.roots.remove(&root);
    }
    for (root, marker) in &mut state.roots {
        if !roots.contains_key(root) {
            marker.has_pending = false;
        }
    }
    state.roots.retain(|root, marker| {
        marker.has_pending || roots.contains_key(root)
    });
    if changed {
        emit_decisions_updated(host).await;
    }
    Ok(())
}

pub(crate) async fn reconcile<H: Host>(
    host: &H,
    config: &CloudflareConfig,
) -> Result<(), HostError> {
    let deployment = deployment_key(config);
    clear_other_deployments(host, &deployment).await?;
    let listed = fetch_roots(host, config).await?;
    let roots: BTreeMap<String, DecisionRoot> = listed
        .into_iter()
        .filter(|root| safe_session_id(&root.root_session_id))
        .map(|root| (root.root_session_id.clone(), root))
        .collect();
    let mut state = load_state(host, config).await;
    clear_unknown_roots(host, &deployment, &roots, &mut state).await?;
    for (root, item) in &roots {
        let previous = state.roots.get(root).cloned().unwrap_or_default();
        if item.deleted || !item.has_pending {
            if previous.has_pending {
                clear_root(host, config, root).await?;
            }
            state.roots.insert(
                root.clone(),
                RootMarker {
                    revision: item.revision,
                    has_pending: false,
                },
            );
            continue;
        }
        let unchanged = previous.has_pending
            && previous.revision >= item.revision
            && root_projected(host, &deployment, root).await?;
        if unchanged {
            continue;
        }
        if let Ok(records) = refresh_root_with_error(host, config, root).await {
            state.roots.insert(
                root.clone(),
                RootMarker {
                    revision: item.revision,
                    has_pending: !records.is_empty(),
                },
            );
        }
    }
    save_state(host, config, &state).await
}

pub(crate) async fn reconcile_root<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    root: &str,
) -> Result<(), HostError> {
    if !safe_session_id(root) || !supported(config) {
        return Ok(());
    }
    match refresh_root_with_error(host, config, root).await {
        Ok(records) => {
            let mut state = load_state(host, config).await;
            let previous = state.roots.get(root).cloned().unwrap_or_default();
            state.roots.insert(
                root.to_owned(),
                RootMarker {
                    revision: previous.revision,
                    has_pending: !records.is_empty(),
                },
            );
            save_state(host, config, &state).await
        }
        Err(_) => Ok(()),
    }
}

pub(crate) async fn handle_changed<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    frame: &Value,
) -> Result<(), HostError> {
    let Some(root) = frame
        .get("root_session_id")
        .and_then(Value::as_str)
        .filter(|value| safe_session_id(value))
    else {
        return Ok(());
    };
    let deleted = frame.get("deleted").and_then(Value::as_bool).unwrap_or(false);
    let has_pending = frame
        .get("has_pending")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let revision = frame.get("revision").and_then(Value::as_u64);
    let mut state = load_state(host, config).await;
    if deleted || !has_pending {
        clear_root(host, config, root).await?;
        state.roots.insert(
            root.to_owned(),
            RootMarker {
                revision: revision.unwrap_or_default(),
                has_pending: false,
            },
        );
        return save_state(host, config, &state).await;
    }
    let previous = state.roots.get(root).cloned().unwrap_or_default();
    let deployment = deployment_key(config);
    if revision.is_some_and(|value| previous.has_pending && value <= previous.revision)
        && root_projected(host, &deployment, root).await?
    {
        return Ok(());
    }
    let records = refresh_root_with_error(host, config, root).await?;
    state.roots.insert(
        root.to_owned(),
        RootMarker {
            revision: revision.unwrap_or(previous.revision),
            has_pending: !records.is_empty(),
        },
    );
    save_state(host, config, &state).await
}

pub(crate) fn supported(config: &CloudflareConfig) -> bool {
    config.observed.as_ref().is_some_and(|observed| {
        observed
            .capabilities
            .iter()
            .any(|capability| capability == "cloud_decisions_v1")
    })
}

pub(crate) async fn on_account_open<H: Host>(
    host: &H,
    config: &CloudflareConfig,
) {
    if !supported(config) {
        return;
    }
    let _ = reconcile(host, config).await;
}

pub(crate) async fn on_session_deleted<H: Host>(host: &H, session_id: &str) {
    if !safe_session_id(session_id) {
        return;
    }
    let Ok(entries) = list_projections(host).await else {
        return;
    };
    let mut changed = false;
    for (key, entry) in entries {
        if (entry.root_session_id == session_id
            || entry.decision.request.root_session_id == session_id
            || entry.decision.request.session_id == session_id)
            && delete_projection(host, &key).await.is_ok()
        {
            changed = true;
        }
    }
    if changed {
        emit_decisions_updated(host).await;
    }
}

pub(crate) async fn reconcile_assignments<H: Host>(host: &H) {
    let Ok(entries) = list_projections(host).await else {
        return;
    };
    let assignments: BTreeMap<String, Value> = call_json::<_, _, KvListRes>(
        host,
        services::STORAGE,
        "kv_list",
        &KvListReq {
            namespace: "runtime_threads".to_owned(),
            prefix: String::new(),
        },
    )
    .await
    .ok()
    .map(|listed| {
        listed
            .entries
            .into_iter()
            .map(|entry| (entry.key, entry.value))
            .collect()
    })
    .unwrap_or_default();
    let mut changed = false;
    for (key, entry) in entries {
        let assigned = assignments
            .get(&entry.root_session_id)
            .and_then(Value::as_str);
        if assigned.is_some_and(|runtime| runtime != RUNTIME_ID) && delete_projection(host, &key).await.is_ok() {
            changed = true;
        }
    }
    if changed {
        emit_decisions_updated(host).await;
    }
}

fn valid_action_id(action_id: &str, decision_id: &str) -> bool {
    let id = action_id.trim();
    if matches!(
        id,
        "resolve"
            | "select_option"
            | "previous_step"
            | "next_step"
            | "accept"
            | "reject"
            | "always"
            | "always_accept"
            | "always_accept_thread"
    ) {
        return true;
    }
    id.strip_prefix("submit_text:")
        .is_some_and(|target| target == decision_id)
}

fn valid_action_payload(
    action_id: &str,
    decision_id: &str,
    payload: &Value,
) -> bool {
    let Some(object) = payload.as_object() else {
        return false;
    };
    if let Some(request_id) = object.get("request_id").and_then(Value::as_str)
        && request_id != decision_id
    {
        return false;
    }
    if action_id.starts_with("submit_text:") && !action_id.ends_with(decision_id) {
        return false;
    }
    if let Some(field_id) = object.get("field_id").and_then(Value::as_str)
        && !field_id.starts_with(&format!("decision-{decision_id}-"))
    {
        return false;
    }
    true
}

async fn refresh_after_action<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    root: &str,
) {
    let Ok(records) = refresh_root_with_error(host, config, root).await else {
        return;
    };
    let mut state = load_state(host, config).await;
    if let Some(marker) = state.roots.get_mut(root) {
        marker.has_pending = !records.is_empty();
        let _ = save_state(host, config, &state).await;
    }
}

async fn post_action<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    root: &str,
    request: &UiActionReq,
) -> Result<HttpResponse, HostError> {
    let url = api::worker_endpoint(config, root, "ui/action");
    worker_post(host, config, &url, request, ACTION_TIMEOUT_MS).await
}

fn failed(message: &str) -> UiActionRes {
    UiActionRes {
        ok: false,
        message: Some(message.to_owned()),
        data: Value::Null,
    }
}

fn response_message(response: &HttpResponse) -> String {
    serde_json::from_str::<Value>(&response.body)
        .ok()
        .and_then(|value| {
            value["message"]
                .as_str()
                .or_else(|| value["error"].as_str())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| format!("Cloud decision action failed (HTTP {}).", response.status))
}

fn parse_action_response(response: &HttpResponse) -> UiActionRes {
    serde_json::from_str::<UiActionRes>(&response.body).unwrap_or_else(|_| {
        failed("Cloud decision returned an invalid response.")
    })
}

async fn validate_action_target<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    request: &RuntimeDecisionActionReq,
) -> Result<(String, ProjectionEntry), UiActionRes> {
    if !request.runtime_id.trim().is_empty() && request.runtime_id != RUNTIME_ID {
        return Err(failed("This decision belongs to another runtime."));
    }
    if !safe_session_id(&request.root_session_id) {
        return Err(failed("This decision has an invalid thread route."));
    }
    if !safe_decision_id(&request.decision_id) {
        return Err(failed("This decision has an invalid identifier."));
    }
    if !valid_action_id(&request.action_id, &request.decision_id)
        || !valid_action_payload(&request.action_id, &request.decision_id, &request.payload)
    {
        return Err(failed("This decision action is not valid."));
    }
    let entries = list_projections(host)
        .await
        .map_err(|_| failed("Cloud decision projection is unavailable."))?;
    let deployment = deployment_key(config);
    entries
        .into_iter()
        .find(|(_, entry)| {
            entry.deployment == deployment
                && entry.runtime_id == RUNTIME_ID
                && entry.root_session_id == request.root_session_id
                && entry.decision.id == request.decision_id
        })
        .ok_or_else(|| failed("This decision changed or is no longer pending."))
}

fn confirms_submission(entry: &ProjectionEntry, response: &UiActionRes) -> bool {
    if !response.ok || !matches!(entry.decision.request.kind, DecisionKind::Questionnaire { .. }) {
        return false;
    }
    let Ok(record) = serde_json::from_value::<DecisionRecord>(response.data.clone()) else {
        return false;
    };
    record.id == entry.decision.id
        && record.created_at_ms == entry.decision.created_at_ms
        && record.request.session_id == entry.decision.request.session_id
        && record.request.root_session_id == entry.decision.request.root_session_id
        && record.status == DecisionStatus::Resolved
}

pub(crate) async fn decision_action<H: Host>(
    host: &H,
    request: RuntimeDecisionActionReq,
) -> Result<UiActionRes, HostError> {
    let config = api::load_config(host).await?;
    let (key, entry) = match validate_action_target(host, &config, &request).await {
        Ok(target) => target,
        Err(response) => {
            refresh_after_action(host, &config, &request.root_session_id).await;
            return Ok(response);
        }
    };
    let ui_request = UiActionReq {
        surface_id: String::new(),
        plugin_id: DECISIONS_PLUGIN_ID.to_owned(),
        service: services::DECISIONS.to_owned(),
        action_id: request.action_id.clone(),
        payload: request.payload.clone(),
    };
    let result = post_action(host, &config, &request.root_session_id, &ui_request).await;
    let response = match result {
        Ok(response) if (200..300).contains(&response.status) => parse_action_response(&response),
        Ok(response) => failed(&response_message(&response)),
        Err(_) => failed("Cloud decision action could not be delivered. Check the connection and try again."),
    };
    if request.action_id == "resolve"
        && confirms_submission(&entry, &response)
        && delete_projection(host, &key).await.is_ok()
    {
        emit_decisions_updated(host).await;
    } else {
        refresh_after_action(host, &config, &request.root_session_id).await;
    }
    Ok(response)
}
