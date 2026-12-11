use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Metadata, Subscriber};
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer};

pub const DEFAULT_MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;

pub fn default_data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir).join("nacho");
    }
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(home).join(".local").join("share").join("nacho");
    }
    if let Some(dir) = std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("APPDATA"))
        .filter(|v| !v.is_empty())
    {
        return PathBuf::from(dir).join("nacho");
    }
    std::env::temp_dir().join("nacho")
}

pub fn default_log_path() -> PathBuf {
    default_data_dir().join("logs").join("diagnostics.jsonl")
}

pub fn init_tracing_default() {
    init_tracing(Some(default_log_path()));
}

pub fn init_tracing(log_path: Option<PathBuf>) {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let fmt_layer = tracing_subscriber::fmt::layer().with_filter(filter);
    let diag_layer = log_path.map(|path| DiagnosticLogLayer::new(path, DEFAULT_MAX_LOG_BYTES));
    let _ = tracing_subscriber::registry()
        .with(fmt_layer)
        .with(diag_layer)
        .try_init();
}

pub fn sanitize_url_for_log(raw: &str) -> String {
    let without_fragment = raw.split('#').next().unwrap_or(raw);
    let without_query = without_fragment.split('?').next().unwrap_or(without_fragment);
    let Some((scheme, rest)) = without_query.split_once("://") else {
        return without_query.to_owned();
    };
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host_part)| host_part);
    format!("{scheme}://{host}{path}")
}

#[derive(Clone)]
pub struct DiagnosticLogLayer {
    writer: Arc<Mutex<DiagnosticWriter>>,
}

impl DiagnosticLogLayer {
    pub fn new(path: PathBuf, max_bytes: u64) -> Self {
        Self {
            writer: Arc::new(Mutex::new(DiagnosticWriter {
                path,
                max_bytes: max_bytes.max(128),
            })),
        }
    }
}

impl<S: Subscriber> Layer<S> for DiagnosticLogLayer {
    fn enabled(&self, metadata: &Metadata<'_>, _ctx: Context<'_, S>) -> bool {
        is_diagnostic_level(metadata.level())
    }

    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let meta = event.metadata();
        if !is_diagnostic_level(meta.level()) {
            return;
        }
        let mut visitor = FieldCollector::default();
        event.record(&mut visitor);
        let record = json!({
            "ts": format_utc_now(),
            "level": meta.level().as_str(),
            "target": meta.target(),
            "message": visitor.message.unwrap_or_default(),
            "fields": Value::Object(visitor.fields),
        });
        let Ok(line) = serde_json::to_string(&record) else {
            return;
        };
        if let Ok(mut guard) = self.writer.lock() {
            guard.write_line(&line);
        }
    }
}

fn is_diagnostic_level(level: &Level) -> bool {
    matches!(*level, Level::WARN | Level::ERROR)
}

struct DiagnosticWriter {
    path: PathBuf,
    max_bytes: u64,
}

impl DiagnosticWriter {
    fn write_line(&mut self, line: &str) {
        if let Some(parent) = self.path.parent()
            && fs::create_dir_all(parent).is_err()
        {
            return;
        }
        let incoming = u64::try_from(line.len().saturating_add(1)).unwrap_or(u64::MAX);
        if self.should_rotate(incoming) {
            self.rotate();
        }
        let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        else {
            return;
        };
        let _ = writeln!(file, "{line}");
    }

    fn should_rotate(&self, incoming_bytes: u64) -> bool {
        fs::metadata(&self.path)
            .map(|m| m.len() > 0 && m.len().saturating_add(incoming_bytes) > self.max_bytes)
            .unwrap_or(false)
    }

    fn rotate(&self) {
        let rotated = rotated_path(&self.path);
        let _ = fs::remove_file(&rotated);
        let _ = fs::rename(&self.path, &rotated);
    }
}

fn rotated_path(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".1");
    PathBuf::from(os)
}

#[derive(Default)]
struct FieldCollector {
    message: Option<String>,
    fields: Map<String, Value>,
}

impl FieldCollector {
    fn record_value(&mut self, name: &str, value: Value) {
        if name == "message" {
            self.message = match value {
                Value::String(s) => Some(s),
                other => Some(other.to_string()),
            };
            return;
        }
        let safe_val = if is_sensitive_field(name) {
            Value::String("[REDACTED]".to_owned())
        } else {
            value
        };
        self.fields.insert(name.to_owned(), safe_val);
    }
}

impl Visit for FieldCollector {
    fn record_f64(&mut self, field: &Field, value: f64) {
        let val = serde_json::Number::from_f64(value)
            .map(Value::Number)
            .unwrap_or(Value::Null);
        self.record_value(field.name(), val);
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.record_value(field.name(), Value::Number(value.into()));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.record_value(field.name(), Value::Number(value.into()));
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.record_value(field.name(), Value::Bool(value));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.record_value(field.name(), Value::String(value.to_owned()));
    }

    fn record_error(&mut self, field: &Field, value: &(dyn std::error::Error + 'static)) {
        self.record_value(field.name(), Value::String(value.to_string()));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.record_value(field.name(), Value::String(format!("{value:?}")));
    }
}

fn is_sensitive_field(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("token")
        || lower.contains("secret")
        || lower.contains("password")
        || lower.contains("authorization")
        || lower.contains("api_key")
        || lower.contains("apikey")
        || lower.contains("cookie")
        || lower.contains("credential")
}

fn format_utc_now() -> String {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let total_secs = dur.as_secs();
    let millis = dur.subsec_millis();
    let days = (total_secs / 86_400) as i64;
    let rem = total_secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_log_path(label: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        std::env::temp_dir()
            .join(format!("nacho-diag-test-{label}-{}-{unique}", std::process::id()))
            .join("diagnostics.jsonl")
    }

    fn emit_sample_events() {
        tracing::info!("ignored info message");
        tracing::warn!(
            method = "GET",
            url = "https://example.test/health",
            api_key = "sk-secret",
            "upstream warning"
        );
        tracing::error!(
            service = "service.http",
            authorization = "Bearer topsecret",
            "first failure event with enough text to fill log"
        );
        tracing::error!(
            service = "service.http",
            "second failure event triggering rotation cleanly"
        );
    }

    fn parse_jsonl_records(contents: &[&str]) -> Vec<Value> {
        let mut records = Vec::new();
        for content in contents {
            for line in content.lines() {
                let val: Value = serde_json::from_str(line).expect("valid jsonl");
                assert!(val.get("ts").and_then(Value::as_str).is_some());
                assert!(val.get("target").and_then(Value::as_str).is_some());
                records.push(val);
            }
        }
        records
    }

    #[test]
    fn writes_warn_and_error_jsonl_redacts_secrets_and_rotates() {
        let log_path = temp_log_path("rotate");
        let rotated = rotated_path(&log_path);
        let layer = DiagnosticLogLayer::new(log_path.clone(), 420);
        let subscriber = tracing_subscriber::registry().with(layer);
        tracing::subscriber::with_default(subscriber, emit_sample_events);

        let rotated_content = fs::read_to_string(&rotated).expect("rotated file should exist");
        let active_content = fs::read_to_string(&log_path).expect("active file should exist");
        assert!(!rotated_content.contains("ignored info message"));
        assert!(!active_content.contains("ignored info message"));
        assert!(!rotated_content.contains("sk-secret"));
        assert!(!rotated_content.contains("topsecret"));
        assert!(!active_content.contains("topsecret"));

        let records = parse_jsonl_records(&[&rotated_content, &active_content]);
        assert_eq!(records.len(), 3);
        assert_eq!(records[0]["level"], json!("WARN"));
        assert_eq!(records[0]["message"], json!("upstream warning"));
        assert_eq!(records[0]["fields"]["api_key"], json!("[REDACTED]"));
        assert_eq!(records[1]["level"], json!("ERROR"));
        assert_eq!(records[1]["fields"]["authorization"], json!("[REDACTED]"));
        assert_eq!(records[2]["level"], json!("ERROR"));

        if let Some(parent) = log_path.parent() {
            let _ = fs::remove_dir_all(parent);
        }
    }

    #[test]
    fn sanitizes_urls_without_leaking_query_or_credentials() {
        assert_eq!(
            sanitize_url_for_log("https://user:pass@api.example.test/v1/items?token=abc#frag"),
            "https://api.example.test/v1/items"
        );
        assert_eq!(
            sanitize_url_for_log("http://127.0.0.1:7430/health"),
            "http://127.0.0.1:7430/health"
        );
    }
}
