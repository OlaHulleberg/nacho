use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use serde_json::{Value, json};

use crate::host::{Host, HostError};
use crate::{Connection, http::boat_json, ownership::get_bound};

pub const DEFAULT_IDLE_TTL_SECS: u64 = 60;
pub const DEFAULT_ACTIVE_OP_TTL_SECS: u64 = 300;
pub const DEFAULT_RENEW_INTERVAL_MS: u64 = 60_000;
pub const DEFAULT_MIN_RENEW_INTERVAL_MS: u64 = 1_000;
pub const DEFAULT_READY_POLL_INTERVAL_MS: u64 = 200;
pub const MAX_READY_POLL_INTERVAL_MS: u64 = 1_000;
pub const DEFAULT_READY_TIMEOUT_MS: u64 = 90_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LeasePolicy {
    pub active_ttl_override_secs: Option<u64>,
    pub renew_interval_ms: u64,
    pub min_renew_interval_ms: u64,
    pub ready_poll_interval_ms: u64,
    pub ready_timeout_ms: u64,
}

impl LeasePolicy {
    pub fn from_config(cfg: &Connection) -> Self {
        let renew_interval_ms = cfg
            .lease_renew_interval_ms
            .filter(|&v| v > 0)
            .unwrap_or(DEFAULT_RENEW_INTERVAL_MS);
        let min_renew_interval_ms = if renew_interval_ms < DEFAULT_MIN_RENEW_INTERVAL_MS {
            (renew_interval_ms / 4).max(25)
        } else {
            DEFAULT_MIN_RENEW_INTERVAL_MS
        };
        let ready_poll_interval_ms = cfg
            .ready_poll_interval_ms
            .filter(|&v| v > 0)
            .unwrap_or(DEFAULT_READY_POLL_INTERVAL_MS);
        let ready_timeout_ms = cfg
            .ready_timeout_ms
            .filter(|&v| v > 0)
            .unwrap_or(DEFAULT_READY_TIMEOUT_MS);
        Self {
            active_ttl_override_secs: cfg.lease_active_ttl_secs.filter(|&v| v > 0),
            renew_interval_ms,
            min_renew_interval_ms,
            ready_poll_interval_ms,
            ready_timeout_ms,
        }
    }

    pub fn active_ttl_secs(&self, idle_secs: u64) -> u64 {
        match self.active_ttl_override_secs {
            Some(secs) => secs.max(1),
            None => idle_secs.max(DEFAULT_ACTIVE_OP_TTL_SECS),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SandboxRecord {
    pub machine_type: Option<String>,
    pub labels: Value,
    pub id: String,
    pub state: String,
    pub archive_after: Option<String>,
    pub archive_after_ms: Option<u64>,
    pub ttl_seconds: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaseGrant {
    pub archive_after: Option<String>,
    pub archive_after_ms: Option<u64>,
    pub granted_window_ms: u64,
    pub effective_deadline_ms: u64,
}

pub struct EnsureLeaseReq<'a> {
    pub sandbox_id: &'a str,
    pub record: &'a SandboxRecord,
    pub op_ttl_secs: u64,
    pub force_extend: bool,
}

pub struct LeaseRunCtx<'a> {
    pub sandbox_id: &'a str,
    pub lease: &'a mut LeaseGrant,
    pub policy: &'a LeasePolicy,
    pub op_ttl_secs: u64,
}

pub fn is_active_state(state: &str) -> bool {
    matches!(state, "ready" | "running" | "idle" | "provisioned")
}

pub fn is_waking_state(state: &str) -> bool {
    matches!(
        state,
        "provisioning" | "cloning" | "resuming" | "starting" | "creating" | "pending" | "booting"
    )
}

pub fn is_stopped_state(state: &str) -> bool {
    matches!(state, "stopped" | "archived")
}

pub fn is_stopping_state(state: &str) -> bool {
    matches!(state, "archiving" | "stopping")
}

pub fn poll_backoff_ms(base_ms: u64, attempt: u64) -> u64 {
    let base = base_ms.max(1);
    let cap = base.max(MAX_READY_POLL_INTERVAL_MS);
    let scaled = match attempt {
        0 => base,
        1 => base.saturating_mul(3) / 2,
        2 => base.saturating_mul(5) / 2,
        _ => base.saturating_mul(5),
    };
    scaled.clamp(base, cap)
}

pub fn parse_sandbox_record(val: &Value) -> SandboxRecord {
    let sandbox = val.get("sandbox").unwrap_or(val);
    let id = sandbox
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let state = sandbox
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let archive_after = sandbox
        .get("archiveAfter")
        .or_else(|| val.get("archiveAfter"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let archive_after_ms = archive_after.as_deref().and_then(parse_iso_epoch_ms);
    let ttl_seconds = sandbox
        .get("ttlSeconds")
        .or_else(|| val.get("ttlSeconds"))
        .and_then(Value::as_u64);
    SandboxRecord {
        machine_type: sandbox["type"].as_str().map(str::to_owned),
        labels: sandbox["labels"].clone(),
        id,
        state,
        archive_after,
        archive_after_ms,
        ttl_seconds,
    }
}

pub async fn extend_lease<H: Host>(
    host: &H,
    cfg: &Connection,
    sandbox_id: &str,
    ttl_secs: u64,
) -> Result<LeaseGrant, HostError> {
    let path = format!("/sandboxes/{sandbox_id}");
    let body = json!({
        "ttlSeconds": ttl_secs.max(1),
        "extendOnly": true,
    });
    let val = boat_json(host, cfg, "PATCH", &path, Some(body)).await?;
    verify_lease_response(sandbox_id, &val, ttl_secs, now_epoch_ms())
}

pub fn verify_lease_response(
    sandbox_id: &str,
    val: &Value,
    requested_ttl_secs: u64,
    now_ms: u64,
) -> Result<LeaseGrant, HostError> {
    let rec = parse_sandbox_record(val);
    if !rec.id.is_empty() && rec.id != sandbox_id {
        return Err(HostError::new(
            "boat_ownership",
            "Lease grant for another sandbox",
        ));
    }
    if !rec.state.is_empty() && !is_active_state(&rec.state) && !is_waking_state(&rec.state) {
        return Err(HostError::new(
            "boat_lease_denied",
            format!(
                "Boat sandbox {sandbox_id} is `{}` and cannot hold an active lease",
                rec.state
            ),
        ));
    }
    if let Some(raw) = rec.archive_after {
        let Some(deadline_ms) = rec.archive_after_ms else {
            return Err(HostError::new(
                "boat_lease_invalid",
                format!("Boat returned unparseable archiveAfter `{raw}` for {sandbox_id}"),
            ));
        };
        if deadline_ms <= now_ms {
            return Err(HostError::new(
                "boat_lease_expired",
                format!("Boat lease grant for {sandbox_id} is already expired ({raw})"),
            ));
        }
        return Ok(LeaseGrant {
            archive_after: Some(raw),
            archive_after_ms: Some(deadline_ms),
            granted_window_ms: deadline_ms.saturating_sub(now_ms),
            effective_deadline_ms: deadline_ms,
        });
    }
    let fallback_secs = rec.ttl_seconds.unwrap_or(requested_ttl_secs).max(1);
    let granted_window_ms = fallback_secs.saturating_mul(1_000);
    Ok(LeaseGrant {
        archive_after: None,
        archive_after_ms: None,
        granted_window_ms,
        effective_deadline_ms: now_ms.saturating_add(granted_window_ms),
    })
}

pub async fn ensure_active_lease<H: Host>(
    host: &H,
    cfg: &Connection,
    req: &EnsureLeaseReq<'_>,
) -> Result<LeaseGrant, HostError> {
    if !req.force_extend
        && let Some(deadline_ms) = req.record.archive_after_ms
    {
        let now_ms = now_epoch_ms();
        let remaining_ms = deadline_ms.saturating_sub(now_ms);
        let min_desired_ms = (req.op_ttl_secs.saturating_mul(1_000).saturating_mul(3)) / 4;
        if remaining_ms > 0 && remaining_ms >= min_desired_ms {
            return Ok(LeaseGrant {
                archive_after: req.record.archive_after.clone(),
                archive_after_ms: Some(deadline_ms),
                granted_window_ms: remaining_ms,
                effective_deadline_ms: deadline_ms,
            });
        }
    }
    extend_lease(host, cfg, req.sandbox_id, req.op_ttl_secs).await
}

pub async fn wait_for_vm_ready<H: Host>(
    host: &H,
    cfg: &Connection,
    expected: &SandboxRecord,
    policy: &LeasePolicy,
) -> Result<SandboxRecord, HostError> {
    let sandbox_id = &expected.id;
    let started_ms = now_epoch_ms();
    let poll_ms = policy.ready_poll_interval_ms.max(1);
    let max_attempts = (policy.ready_timeout_ms / poll_ms).clamp(2, 600);
    for attempt in 0..=max_attempts {
        let Some((rec, _)) = get_bound(host, cfg, &expected.labels, sandbox_id).await? else {
            return Err(HostError::new(
                "boat_vm_not_found",
                format!("Boat VM {sandbox_id} disappeared while waiting for readiness"),
            ));
        };
        if is_active_state(&rec.state) {
            return Ok(rec);
        }
        if !rec.state.is_empty() && !is_waking_state(&rec.state) {
            return Err(non_ready_error(sandbox_id, &rec.state));
        }
        let elapsed = now_epoch_ms().saturating_sub(started_ms);
        if attempt == max_attempts || elapsed >= policy.ready_timeout_ms {
            return Err(ready_timeout_error(
                sandbox_id,
                policy.ready_timeout_ms,
                &rec.state,
            ));
        }
        let remaining = policy.ready_timeout_ms.saturating_sub(elapsed);
        sleep_ms(poll_backoff_ms(poll_ms, attempt).min(remaining)).await;
    }
    Err(HostError::new(
        "boat_vm_ready_timeout",
        format!("Boat VM {sandbox_id} readiness polling exhausted"),
    ))
}

pub async fn wait_for_vm_stopped<H: Host>(
    host: &H,
    cfg: &Connection,
    expected: &SandboxRecord,
    policy: &LeasePolicy,
) -> Result<SandboxRecord, HostError> {
    let sandbox_id = &expected.id;
    let started_ms = now_epoch_ms();
    let poll_ms = policy.ready_poll_interval_ms.max(1);
    let max_attempts = (policy.ready_timeout_ms / poll_ms).clamp(2, 600);
    let mut last_state = expected.state.clone();
    for attempt in 0..=max_attempts {
        let elapsed = now_epoch_ms().saturating_sub(started_ms);
        if attempt == max_attempts || elapsed >= policy.ready_timeout_ms {
            return Err(stopping_timeout_error(
                sandbox_id,
                policy.ready_timeout_ms,
                &last_state,
            ));
        }
        let remaining = policy.ready_timeout_ms.saturating_sub(elapsed);
        sleep_ms(poll_backoff_ms(poll_ms, attempt).min(remaining)).await;
        let Some((rec, _)) = get_bound(host, cfg, &expected.labels, sandbox_id).await? else {
            return Err(HostError::new(
                "boat_vm_not_found",
                format!("Boat VM {sandbox_id} disappeared while waiting to stop"),
            ));
        };
        if is_stopped_state(&rec.state)
            || is_active_state(&rec.state)
            || is_waking_state(&rec.state)
        {
            return Ok(rec);
        }
        if !is_stopping_state(&rec.state) {
            return Err(non_ready_error(sandbox_id, &rec.state));
        }
        last_state = rec.state;
    }
    Err(stopping_timeout_error(
        sandbox_id,
        policy.ready_timeout_ms,
        &last_state,
    ))
}

fn ready_timeout_error(sandbox_id: &str, timeout_ms: u64, state: &str) -> HostError {
    HostError::new(
        "boat_vm_ready_timeout",
        format!("Boat VM {sandbox_id} did not become ready within {timeout_ms}ms (last state: `{state}`)"),
    )
}

fn stopping_timeout_error(sandbox_id: &str, timeout_ms: u64, state: &str) -> HostError {
    HostError::new(
        "boat_vm_ready_timeout",
        format!(
            "Boat VM {sandbox_id} did not finish stopping within {timeout_ms}ms (last state: `{state}`)"
        ),
    )
}

fn non_ready_error(sandbox_id: &str, state: &str) -> HostError {
    HostError::new(
        "boat_vm_not_ready",
        format!("Boat VM {sandbox_id} entered non-ready state `{state}` while starting"),
    )
}

pub fn next_renewal_delay_ms(grant: &LeaseGrant, policy: &LeasePolicy, now_ms: u64) -> u64 {
    let remaining_ms = grant
        .archive_after_ms
        .map_or(grant.granted_window_ms, |deadline| {
            deadline.saturating_sub(now_ms)
        });
    let safe_half = (remaining_ms / 2).max(1);
    let target = policy.renew_interval_ms.min(safe_half);
    let floor = policy.min_renew_interval_ms.min(safe_half);
    target.max(floor)
}

pub async fn run_with_lease_renewal<H, F, T>(
    host: &H,
    cfg: &Connection,
    ctx: &mut LeaseRunCtx<'_>,
    op: F,
) -> Result<T, HostError>
where
    H: Host,
    F: Future<Output = Result<T, HostError>>,
{
    let mut op_fut = std::pin::pin!(op);
    loop {
        let delay_ms = next_renewal_delay_ms(ctx.lease, ctx.policy, now_epoch_ms());
        let sleep_fut = std::pin::pin!(sleep_ms(delay_ms));
        match select_first(op_fut.as_mut(), sleep_fut).await {
            SelectEither::Left(result) => return result,
            SelectEither::Right(()) => {
                *ctx.lease = extend_lease(host, cfg, ctx.sandbox_id, ctx.op_ttl_secs).await?;
            }
        }
    }
}

enum SelectEither<A, B> {
    Left(A),
    Right(B),
}

struct SelectFirst<A, B> {
    left: A,
    right: B,
}

impl<A, B> Future for SelectFirst<A, B>
where
    A: Future + Unpin,
    B: Future + Unpin,
{
    type Output = SelectEither<A::Output, B::Output>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if let Poll::Ready(val) = Pin::new(&mut self.left).poll(cx) {
            return Poll::Ready(SelectEither::Left(val));
        }
        if let Poll::Ready(val) = Pin::new(&mut self.right).poll(cx) {
            return Poll::Ready(SelectEither::Right(val));
        }
        Poll::Pending
    }
}

fn select_first<A, B>(left: A, right: B) -> SelectFirst<A, B>
where
    A: Future + Unpin,
    B: Future + Unpin,
{
    SelectFirst { left, right }
}

pub async fn join_both<A, B>(left: A, right: B) -> (A::Output, B::Output)
where
    A: Future,
    B: Future,
{
    let mut left_fut = std::pin::pin!(left);
    let mut right_fut = std::pin::pin!(right);
    match select_first(left_fut.as_mut(), right_fut.as_mut()).await {
        SelectEither::Left(left_out) => (left_out, right_fut.await),
        SelectEither::Right(right_out) => (left_fut.await, right_out),
    }
}

pub async fn race_guard<G, W, F>(guard: G, work: W, proceed: F) -> (G::Output, Option<W::Output>)
where
    G: Future,
    W: Future,
    F: FnOnce(&G::Output) -> bool,
{
    let mut guard_fut = std::pin::pin!(guard);
    let mut work_fut = std::pin::pin!(work);
    match select_first(guard_fut.as_mut(), work_fut.as_mut()).await {
        SelectEither::Left(guard_out) => {
            if proceed(&guard_out) {
                (guard_out, Some(work_fut.await))
            } else {
                (guard_out, None)
            }
        }
        SelectEither::Right(work_out) => {
            let guard_out = guard_fut.await;
            if proceed(&guard_out) {
                (guard_out, Some(work_out))
            } else {
                (guard_out, None)
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub async fn sleep_ms(ms: u64) {
    if ms == 0 {
        return;
    }
    if tokio::runtime::Handle::try_current().is_ok() {
        tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
    } else {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
}

#[cfg(all(target_arch = "wasm32", not(target_os = "unknown")))]
pub async fn sleep_ms(ms: u64) {
    if ms > 0 {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub async fn sleep_ms(ms: u64) {
    use js_sys::{Function, Promise, Reflect};
    use wasm_bindgen::closure::Closure;
    use wasm_bindgen::{JsCast, JsValue};

    struct TimeoutGuard {
        id: JsValue,
        _cb: Closure<dyn FnMut()>,
    }

    impl Drop for TimeoutGuard {
        fn drop(&mut self) {
            let global = js_sys::global();
            if let Ok(clear_fn) = Reflect::get(&global, &JsValue::from_str("clearTimeout"))
                && let Ok(func) = clear_fn.dyn_into::<Function>()
            {
                let _ = func.call1(&global, &self.id);
            }
        }
    }

    if ms == 0 {
        return;
    }
    let delay = i32::try_from(ms).unwrap_or(i32::MAX);
    let mut guard: Option<TimeoutGuard> = None;
    let promise = Promise::new(&mut |resolve, _reject| {
        let global = js_sys::global();
        if let Ok(set_timeout) = Reflect::get(&global, &JsValue::from_str("setTimeout"))
            && let Ok(func) = set_timeout.dyn_into::<Function>()
        {
            let cb = Closure::once(move || {
                let _ = resolve.call0(&JsValue::NULL);
            });
            let id = func
                .call2(
                    &global,
                    cb.as_ref().unchecked_ref(),
                    &JsValue::from_f64(f64::from(delay)),
                )
                .unwrap_or(JsValue::UNDEFINED);
            guard = Some(TimeoutGuard { id, _cb: cb });
        } else {
            let _ = resolve.call0(&JsValue::NULL);
        }
    });
    let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
    drop(guard);
}

pub fn parse_iso_epoch_ms(ts: &str) -> Option<u64> {
    let trimmed = ts.trim();
    let (date_str, time_and_tz) = trimmed.split_once('T')?;
    let (time_str, tz_offset_secs) = split_iso_tz(time_and_tz)?;
    let (year, month, day) = parse_ymd(date_str)?;
    let (hour, min, sec, millis) = parse_hms_ms(time_str)?;
    let days = days_from_civil(year, month, day);
    let secs = days
        .checked_mul(86_400)?
        .checked_add(i64::from(hour) * 3_600 + i64::from(min) * 60 + i64::from(sec))?
        .checked_sub(tz_offset_secs)?;
    let secs_u64 = u64::try_from(secs).ok()?;
    secs_u64.checked_mul(1_000)?.checked_add(u64::from(millis))
}

fn split_iso_tz(raw: &str) -> Option<(&str, i64)> {
    if let Some(stripped) = raw.strip_suffix('Z').or_else(|| raw.strip_suffix('z')) {
        return Some((stripped, 0));
    }
    let tz_pos = raw.rfind(['+', '-'])?;
    let sign = if raw.as_bytes().get(tz_pos) == Some(&b'-') {
        -1_i64
    } else {
        1_i64
    };
    let offset = &raw[tz_pos + 1..];
    let (oh, om) = offset.split_once(':')?;
    let hours: i64 = oh.parse().ok()?;
    let mins: i64 = om.parse().ok()?;
    if hours >= 24 || mins >= 60 {
        return None;
    }
    Some((&raw[..tz_pos], sign * (hours * 3_600 + mins * 60)))
}

fn parse_ymd(date: &str) -> Option<(i64, u32, u32)> {
    let mut parts = date.split('-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: u32 = parts.next()?.parse().ok()?;
    let day: u32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    Some((year, month, day))
}

fn parse_hms_ms(time: &str) -> Option<(u32, u32, u32, u32)> {
    let (main, frac) = match time.split_once('.') {
        Some((m, f)) => (m, Some(f)),
        None => (time, None),
    };
    let mut parts = main.split(':');
    let hour: u32 = parts.next()?.parse().ok()?;
    let min: u32 = parts.next()?.parse().ok()?;
    let sec: u32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || hour >= 24 || min >= 60 || sec > 60 {
        return None;
    }
    let millis = match frac {
        Some(raw) => parse_frac_millis(raw)?,
        None => 0,
    };
    Some((hour, min, sec, millis))
}

fn parse_frac_millis(raw: &str) -> Option<u32> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut val = 0_u32;
    let mut scale = 100_u32;
    for byte in raw.bytes().take(3) {
        val += u32::from(byte - b'0') * scale;
        scale /= 10;
    }
    Some(val)
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub fn now_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub fn now_epoch_ms() -> u64 {
    js_sys::Date::now() as u64
}

pub fn is_record_expired(record: &SandboxRecord, now_ms: u64) -> bool {
    record.archive_after_ms.is_some_and(|exp| exp <= now_ms)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{HostFuture, block_on};
    use nacho_contracts::http::HttpResponse;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    struct SeqHost {
        states: Mutex<Vec<String>>,
        labels: Value,
    }

    impl Host for SeqHost {
        fn call<'a>(
            &'a self,
            _: &'a str,
            _: &'a str,
            _: Value,
        ) -> HostFuture<'a, Result<Value, HostError>> {
            let state = {
                let mut seq = self.states.lock().unwrap_or_else(|e| e.into_inner());
                if seq.is_empty() {
                    "archived".to_owned()
                } else {
                    seq.remove(0)
                }
            };
            let body = json!({
                "ok": true,
                "sandbox": {
                    "id": "sbx_seq",
                    "state": state,
                    "labels": self.labels.clone()
                }
            })
            .to_string();
            let resp = HttpResponse {
                status: 200,
                headers: BTreeMap::new(),
                body,
            };
            let encoded = serde_json::to_value(resp).unwrap_or(Value::Null);
            Box::pin(async move { Ok(encoded) })
        }

        fn emit<'a>(&'a self, _: &'a str, _: Value) -> HostFuture<'a, Result<(), HostError>> {
            Box::pin(async { Ok(()) })
        }
    }

    #[test]
    fn poll_backoff_ramps_gently_and_respects_floor_and_cap() {
        assert_eq!(poll_backoff_ms(200, 0), 200);
        assert_eq!(poll_backoff_ms(200, 1), 300);
        assert_eq!(poll_backoff_ms(200, 2), 500);
        assert_eq!(poll_backoff_ms(200, 3), 1_000);
        assert_eq!(poll_backoff_ms(200, 10), 1_000);
        assert_eq!(poll_backoff_ms(2_000, 0), 2_000);
        assert_eq!(poll_backoff_ms(2_000, 5), 2_000);
        assert_eq!(poll_backoff_ms(1, 0), 1);
        assert_eq!(poll_backoff_ms(1, 3), 5);
    }

    #[test]
    fn wait_for_vm_stopped_waits_through_archiving_and_stopping_states() -> Result<(), HostError> {
        let cfg = Connection {
            api_key: "boat_test".into(),
            ready_poll_interval_ms: Some(1),
            ready_timeout_ms: Some(500),
            ..Default::default()
        };
        let policy = LeasePolicy::from_config(&cfg);
        let labels = json!({"nacho_managed": "true"});
        let expected = SandboxRecord {
            id: "sbx_seq".into(),
            state: "archiving".into(),
            labels: labels.clone(),
            ..Default::default()
        };
        let host = SeqHost {
            states: Mutex::new(vec![
                "archiving".into(),
                "stopping".into(),
                "archived".into(),
            ]),
            labels: labels.clone(),
        };
        let settled = block_on(wait_for_vm_stopped(&host, &cfg, &expected, &policy))?;
        assert_eq!(settled.state, "archived");

        let recovered_host = SeqHost {
            states: Mutex::new(vec!["archiving".into(), "ready".into()]),
            labels,
        };
        let recovered = block_on(wait_for_vm_stopped(&recovered_host, &cfg, &expected, &policy))?;
        assert_eq!(recovered.state, "ready");
        Ok(())
    }

    #[test]
    fn race_guard_cancels_work_when_guard_rejects_and_joins_when_allowed() {
        struct PendingOnce {
            polled: bool,
        }
        impl Future for PendingOnce {
            type Output = &'static str;
            fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
                if self.polled {
                    Poll::Ready("done")
                } else {
                    self.polled = true;
                    cx.waker().wake_by_ref();
                    Poll::Pending
                }
            }
        }
        struct NeverReady;
        impl Future for NeverReady {
            type Output = &'static str;
            fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
                Poll::Pending
            }
        }

        let (guard, skipped) = block_on(race_guard(async { false }, NeverReady, |ok| *ok));
        assert!(!guard);
        assert!(skipped.is_none());

        let (guard, completed) = block_on(race_guard(
            async { true },
            PendingOnce { polled: false },
            |ok| *ok,
        ));
        assert!(guard);
        assert_eq!(completed, Some("done"));

        let (a, b) = block_on(join_both(PendingOnce { polled: false }, async { 42 }));
        assert_eq!((a, b), ("done", 42));
    }
}
