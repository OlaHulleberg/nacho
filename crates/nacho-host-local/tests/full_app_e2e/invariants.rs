use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;

use crate::harness::boundary::WorkspaceAccessSpy;

#[derive(Debug, Clone, Serialize)]
pub struct DiagnosticEntry {
    pub ts: String,
    pub level: String,
    pub target: String,
    pub message: String,
    pub fields: Value,
}

#[derive(Debug, Clone, Serialize)]
pub struct InvariantReport {
    pub ok: bool,
    pub total_entries: usize,
    pub error_count: usize,
    pub warn_count: usize,
    pub violations: Vec<String>,
    pub warnings: Vec<String>,
}

pub struct DiagnosticsMonitor {
    path: PathBuf,
    offset: usize,
}

impl DiagnosticsMonitor {
    pub fn new(path: PathBuf) -> Self {
        let offset = std::fs::read_to_string(&path).map_or(0, |s| s.len());
        Self { path, offset }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn read_since_start(&self) -> Vec<DiagnosticEntry> {
        let Ok(raw) = std::fs::read_to_string(&self.path) else {
            return Vec::new();
        };
        let slice = raw.get(self.offset..).unwrap_or(raw.as_str());
        slice
            .lines()
            .filter_map(|line| {
                let val: Value = serde_json::from_str(line).ok()?;
                Some(DiagnosticEntry {
                    ts: val["ts"].as_str().unwrap_or_default().to_owned(),
                    level: val["level"].as_str().unwrap_or_default().to_owned(),
                    target: val["target"].as_str().unwrap_or_default().to_owned(),
                    message: val["message"].as_str().unwrap_or_default().to_owned(),
                    fields: val["fields"].clone(),
                })
            })
            .collect()
    }

    pub fn evaluate(&self, spy: Option<&WorkspaceAccessSpy>) -> InvariantReport {
        let entries = self.read_since_start();
        let mut violations = Vec::new();
        let mut warnings = Vec::new();
        let mut error_count = 0;
        let mut warn_count = 0;
        for entry in &entries {
            let line = format!("{} [{}] {} {}", entry.level, entry.target, entry.message, entry.fields);
            if entry.level == "ERROR" {
                error_count += 1;
                violations.push(format!("ERROR diagnostic: {line}"));
            } else if entry.level == "WARN" {
                warn_count += 1;
                warnings.push(line.clone());
            }
            if is_forbidden_diagnostic(&entry.message, &entry.fields) {
                violations.push(format!("Forbidden runtime fault: {line}"));
            }
        }
        if let Some(spy) = spy {
            check_appimage_fs_leaks(spy, &mut violations);
        }
        InvariantReport {
            ok: violations.is_empty(),
            total_entries: entries.len(),
            error_count,
            warn_count,
            violations,
            warnings,
        }
    }
}

fn is_forbidden_diagnostic(message: &str, fields: &Value) -> bool {
    let combined = format!("{message} {fields}").to_ascii_lowercase();
    combined.contains("timed out after 30000ms")
        || combined.contains("recovered interrupted wasm plugin instance")
        || combined.contains("hermetic_egress_blocked")
        || combined.contains("overloaded handling")
        || combined.contains("lifecycle_timeout")
        || combined.contains("workspace directory not found")
        || combined.contains("returned status 5")
}

fn check_appimage_fs_leaks(spy: &WorkspaceAccessSpy, violations: &mut Vec<String>) {
    for (root, path) in spy.reads() {
        if root.contains("/.mount_") || path.contains("/.mount_") {
            violations.push(format!(
                "fs_local.read touched AppImage mount path: root={root} path={path}"
            ));
        }
    }
    for root in spy.lists() {
        if root.contains("/.mount_") {
            violations.push(format!("fs_local.list touched AppImage mount path: root={root}"));
        }
    }
}
