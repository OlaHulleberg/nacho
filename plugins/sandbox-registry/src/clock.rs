pub(crate) fn current_now_ms(override_ms: Option<u64>) -> u64 {
    if let Some(ms) = override_ms
        && ms > 0
    {
        return ms;
    }
    system_now_ms()
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn system_now_ms() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |dur| dur.as_millis() as u64)
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn system_now_ms() -> u64 {
    0
}

pub(crate) fn period_for_ms(now_ms: u64) -> String {
    if now_ms == 0 {
        return "current".to_owned();
    }
    let days = (now_ms / 86_400_000) as i64;
    let (year, month) = civil_year_month_from_days(days);
    format!("{year:04}-{month:02}")
}

fn civil_year_month_from_days(days_since_epoch: i64) -> (i64, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(month <= 2);
    (year, month as u32)
}
