use serde::{Deserialize, Serialize};

use crate::host::HostError;

const MINUTE_MS: u64 = 60_000;
const MAX_SEARCH_MINUTES: u64 = 366 * 24 * 60;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Trigger {
    At { run_at_ms: u64 },
    Every { every_ms: u64 },
    Cron { expression: String },
}

impl Trigger {
    pub(crate) fn validate(&self) -> Result<(), HostError> {
        match self {
            Trigger::At { run_at_ms } if *run_at_ms == 0 => Err(HostError::new(
                "invalid_trigger",
                "run_at_ms must be positive",
            )),
            Trigger::Every { every_ms } if *every_ms < 1_000 => Err(HostError::new(
                "invalid_trigger",
                "every_ms must be at least 1000",
            )),
            Trigger::Cron { expression } if parse_cron(expression).is_none() => Err(HostError::new(
                "invalid_trigger",
                "cron expression must have five valid fields (minute hour day month weekday)",
            )),
            _ => Ok(()),
        }
    }
}

pub(crate) fn first_run(trigger: &Trigger, now: u64) -> Option<u64> {
    if trigger.validate().is_err() {
        return None;
    }
    match trigger {
        Trigger::At { run_at_ms } => Some(*run_at_ms),
        Trigger::Every { every_ms } => Some(now.saturating_add(*every_ms)),
        Trigger::Cron { expression } => parse_cron(expression).and_then(|cron| next_cron(&cron, now)),
    }
}

pub(crate) fn next_run(trigger: &Trigger, due: Option<u64>, now: u64) -> Option<u64> {
    match trigger {
        Trigger::At { .. } => None,
        Trigger::Every { every_ms } => {
            let every = (*every_ms).max(1_000);
            let base = due.unwrap_or(now);
            if base > now {
                return Some(base);
            }
            let elapsed = now.saturating_sub(base);
            let steps = elapsed / every + 1;
            Some(base.saturating_add(steps.saturating_mul(every)))
        }
        Trigger::Cron { expression } => {
            parse_cron(expression).and_then(|cron| next_cron(&cron, now.max(due.unwrap_or(now))))
        }
    }
}

struct CronSpec {
    minute: Vec<u8>,
    hour: Vec<u8>,
    day: Vec<u8>,
    month: Vec<u8>,
    weekday: Vec<u8>,
    day_wildcard: bool,
    weekday_wildcard: bool,
}

fn parse_cron(expression: &str) -> Option<CronSpec> {
    let fields: Vec<&str> = expression.split_whitespace().collect();
    if fields.len() != 5 {
        return None;
    }
    let mut weekday = parse_field(fields[4], 0, 7)?;
    weekday = weekday
        .into_iter()
        .map(|value| if value == 7 { 0 } else { value })
        .collect();
    weekday.sort_unstable();
    weekday.dedup();
    Some(CronSpec {
        minute: parse_field(fields[0], 0, 59)?,
        hour: parse_field(fields[1], 0, 23)?,
        day: parse_field(fields[2], 1, 31)?,
        month: parse_field(fields[3], 1, 12)?,
        weekday,
        day_wildcard: fields[2].trim() == "*",
        weekday_wildcard: fields[4].trim() == "*",
    })
}

fn parse_field(field: &str, min: u8, max: u8) -> Option<Vec<u8>> {
    let mut values = Vec::new();
    for part in field.split(',') {
        if part.is_empty() {
            return None;
        }
        let (range, step, has_step) = match part.split_once('/') {
            Some((range, step)) => {
                let parsed: u8 = step.parse().ok()?;
                if parsed == 0 {
                    return None;
                }
                (range, parsed, true)
            }
            None => (part, 1, false),
        };
        let (start, end) = if range == "*" {
            (min, max)
        } else if let Some((left, right)) = range.split_once('-') {
            (left.parse().ok()?, right.parse().ok()?)
        } else {
            let value: u8 = range.parse().ok()?;
            if has_step {
                (value, max)
            } else {
                (value, value)
            }
        };
        if start < min || end > max || start > end {
            return None;
        }
        let mut value = start;
        loop {
            if !values.contains(&value) {
                values.push(value);
            }
            let Some(next) = value.checked_add(step) else {
                break;
            };
            if next > end {
                break;
            }
            value = next;
        }
    }
    values.sort_unstable();
    Some(values)
}

fn next_cron(cron: &CronSpec, after_ms: u64) -> Option<u64> {
    let mut stamp = (after_ms / MINUTE_MS)
        .saturating_add(1)
        .saturating_mul(MINUTE_MS);
    for _ in 0..MAX_SEARCH_MINUTES {
        if cron_matches(cron, stamp) {
            return Some(stamp);
        }
        stamp = stamp.saturating_add(MINUTE_MS);
    }
    None
}

fn cron_matches(cron: &CronSpec, stamp_ms: u64) -> bool {
    let minutes = stamp_ms / MINUTE_MS;
    let minute = (minutes % 60) as u8;
    let hours = minutes / 60;
    let hour = (hours % 24) as u8;
    let days = hours / 24;
    let (year, month, day) = civil_from_days(days as i64);
    let weekday = ((days + 4) % 7) as u8;
    let day_matches = cron.day.contains(&day);
    let weekday_matches = cron.weekday.contains(&weekday);
    let calendar_matches = if cron.day_wildcard && cron.weekday_wildcard {
        true
    } else if cron.day_wildcard {
        weekday_matches
    } else if cron.weekday_wildcard {
        day_matches
    } else {
        day_matches || weekday_matches
    };
    cron.minute.contains(&minute)
        && cron.hour.contains(&hour)
        && cron.month.contains(&month)
        && calendar_matches
        && u16::try_from(year).is_ok_and(|year| year <= 9999)
}

fn civil_from_days(days: i64) -> (i64, u8, u8) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    if month <= 2 {
        year += 1;
    }
    (year, month as u8, day as u8)
}
