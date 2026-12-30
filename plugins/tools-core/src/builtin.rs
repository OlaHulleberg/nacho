use nacho_contracts::exec::{ComputeTier, ExecBackendHint};
use nacho_contracts::llm::ToolDef;
use nacho_contracts::permissions::{PermissionReq, RegisterPermissionReq};
use serde::Deserialize;
use serde_json::json;

pub(crate) const READ_FILE: &str = "read_file";
pub(crate) const ATTACH_FILE: &str = "attach_file";
pub(crate) const WRITE_FILE: &str = "write_file";
pub(crate) const EDIT_FILE: &str = "edit_file";
pub(crate) const RUN_COMMAND: &str = "run_command";
pub(crate) const CODE_EXEC: &str = "code_exec";

#[derive(Debug, Deserialize)]
pub(crate) struct ReadArgs {
    pub path: String,
    #[serde(default)]
    pub start_line: Option<u32>,
    #[serde(default)]
    pub end_line: Option<u32>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct WriteArgs {
    pub expected_sha256: Option<String>,
    #[serde(default)]
    pub expected_absent: bool,
    pub path: String,
    pub content: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct EditArgs {
    pub expected_sha256: Option<String>,
    #[serde(default)]
    pub expected_absent: bool,
    pub path: String,
    pub old_text: String,
    pub new_text: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct RunArgs {
    pub command: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub backend: Option<String>,
    #[serde(default)]
    pub compute_tier: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct CodeArgs {
    #[serde(alias = "command")]
    pub code: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub backend: Option<String>,
    #[serde(default)]
    pub compute_tier: Option<String>,
}

pub(crate) fn definitions() -> Vec<ToolDef> {
    vec![
        read_definition(),
        ToolDef {
            name: ATTACH_FILE.to_owned(),
            description: "Attach a downloadable snapshot of a finished file (up to 512 MiB from a Linux sandbox with cloud object storage, 4 MiB inline) below your final answer. Call once per deliverable before replying; mentioning a path does not attach it. Do not attach incidental source changes or secrets. Use source=container for files generated in a Linux sandbox (put large deliverables under dist/ to keep them out of source sync); workspace for write_file, isolate or local files.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Workspace-relative path to the completed file" },
                    "source": { "type": "string", "enum": ["workspace", "container"], "description": "Where the file was created (default: workspace)" }
                },
                "required": ["path"]
            }),
        },
        write_definition(),
        edit_definition(),
        run_definition(),
        code_definition(),
    ]
}

fn read_definition() -> ToolDef {
    ToolDef {
        name: READ_FILE.to_owned(),
        description: "Read text (optionally by line range) or view a PNG, JPEG, GIF or WebP image up to 2 MiB from the active project or sandbox.".to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Path relative to the project root" },
                "start_line": { "type": "integer", "description": "First line to return" },
                "end_line": { "type": "integer", "description": "Last line to return" }
            },
            "required": ["path"]
        }),
    }
}

fn write_definition() -> ToolDef {
    ToolDef {
        name: WRITE_FILE.to_owned(),
        description: "Create or overwrite a file with the given content.".to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "expected_sha256": {"type":"string","description":"Local file SHA-256 precondition"},
                "expected_absent": {"type":"boolean","description":"Require absent local file"},
                "content": { "type": "string" }
            },
            "required": ["path", "content"]
        }),
    }
}

fn edit_definition() -> ToolDef {
    ToolDef {
        name: EDIT_FILE.to_owned(),
        description: "Replace an exact snippet in a file without rewriting the whole file."
            .to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "expected_sha256": {"type":"string","description":"Local file SHA-256 precondition"},
                "expected_absent": {"type":"boolean","description":"Require absent local file"},
                "old_text": { "type": "string" },
                "new_text": { "type": "string" }
            },
            "required": ["path", "old_text", "new_text"]
        }),
    }
}

fn run_definition() -> ToolDef {
    ToolDef {
        name: RUN_COMMAND.to_owned(),
        description: "Run a shell command in the project or cloud workspace and return its output. Use this for file inspection (ls, find, grep, rg, cat, wc, sed, awk, jq) as well as builds and tests. On cloud runtimes, fast POSIX commands run instantly in the lightweight isolate while heavy builds/compilers (cargo, npm, pytest, git, etc.) escalate automatically or when backend is set to \"container\". Always provide a concise human-readable description.".to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {
                "command": { "type": "string", "description": "Shell command to execute" },
                "description": { "type": "string", "description": "Short 3-7 word description of what this command does" },
                "timeout_ms": { "type": "integer", "description": format!("Optional timeout in milliseconds (up to {} for builds)", nacho_contracts::exec::MAX_COMMAND_TIMEOUT_MS) },
                "backend": {
                    "type": "string",
                    "enum": ["auto", "isolate", "container"],
                    "description": "Execution tier on cloud runtimes: auto (isolate-first with container escalation), isolate (fast zero-container POSIX), or container (full Linux build environment)"
                },
                "compute_tier": {
                    "type": "string",
                    "enum": ["small", "standard", "large"],
                    "description": "Optional sandbox compute size: small (lightweight default), standard (medium builds/tests), or large (heavy compilation/memory workloads). Setting standard or large escalates to a Linux sandbox."
                }
            },
            "required": ["command", "description"]
        }),
    }
}

fn code_definition() -> ToolDef {
    ToolDef {
        name: CODE_EXEC.to_owned(),
        description: "Execute JavaScript (language: \"js\", with await fs.read(path), await fs.exists(path), await fs.list(prefix), fs.write(path,text), fs.remove(path), bounded workspace I/O, console, await listTools() for schemas, await tools.name(args) or await callTool(name,args) for harness tools, internet fetch() on cloud) or shell commands (language: \"sh\") against the session workspace. Always provide a concise human-readable description."
            .to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {
                "code": { "type": "string", "description": "Code or shell script to run" },
                "description": { "type": "string", "description": "Short 3-7 word description of what this execution does" },
                "language": { "type": "string", "description": "Use \"js\" for JavaScript isolate or \"sh\" for shell" },
                "timeout_ms": { "type": "integer", "description": format!("Optional timeout in milliseconds (up to {} for builds)", nacho_contracts::exec::MAX_COMMAND_TIMEOUT_MS) },
                "backend": {
                    "type": "string",
                    "enum": ["auto", "isolate", "container", "local_wasm"]
                },
                "compute_tier": {
                    "type": "string",
                    "enum": ["small", "standard", "large"],
                    "description": "Optional sandbox compute size: small (lightweight default), standard (medium builds/tests), or large (heavy compilation/memory workloads)"
                }
            },
            "required": ["code", "description"]
        }),
    }
}

pub(crate) fn parse_backend(value: Option<&str>) -> ExecBackendHint {
    match value {
        Some("isolate") => ExecBackendHint::Isolate,
        Some("container") => ExecBackendHint::Container,
        Some("local_wasm") => ExecBackendHint::LocalWasm,
        _ => ExecBackendHint::Auto,
    }
}

pub(crate) fn parse_compute_tier(value: Option<&str>) -> Option<ComputeTier> {
    let trimmed = value?.trim();
    if trimmed.eq_ignore_ascii_case("small") {
        Some(ComputeTier::Small)
    } else if trimmed.eq_ignore_ascii_case("standard") {
        Some(ComputeTier::Standard)
    } else if trimmed.eq_ignore_ascii_case("large") {
        Some(ComputeTier::Large)
    } else {
        None
    }
}

pub(crate) fn slice_lines(content: &str, start: Option<u32>, end: Option<u32>) -> String {
    let lines: Vec<&str> = content.lines().collect();
    let total = lines.len() as u32;
    let first = start.unwrap_or(1).max(1);
    let last = end.unwrap_or(total).min(total);
    if first > total || last < first {
        return String::new();
    }
    lines
        .iter()
        .enumerate()
        .filter(|(index, _)| {
            let number = *index as u32 + 1;
            number >= first && number <= last
        })
        .map(|(_, line)| *line)
        .collect::<Vec<&str>>()
        .join("\n")
}

pub(crate) fn diff_counts(old_text: &str, new_text: &str) -> (u32, u32) {
    let old_lines: Vec<&str> = old_text.lines().collect();
    let new_lines: Vec<&str> = new_text.lines().collect();
    if old_lines.len() > 1200 || new_lines.len() > 1200 {
        return (new_lines.len() as u32, old_lines.len() as u32);
    }
    let mut table = vec![vec![0u32; new_lines.len() + 1]; old_lines.len() + 1];
    for (old_index, old_line) in old_lines.iter().enumerate() {
        for (new_index, new_line) in new_lines.iter().enumerate() {
            table[old_index + 1][new_index + 1] = if old_line == new_line {
                table[old_index][new_index] + 1
            } else {
                table[old_index][new_index + 1].max(table[old_index + 1][new_index])
            };
        }
    }
    let common = table[old_lines.len()][new_lines.len()];
    (
        new_lines.len() as u32 - common,
        old_lines.len() as u32 - common,
    )
}

pub async fn register(host: &impl crate::host::Host) {
    for (id, label, order) in [
        ("tools.fs_read", "Read files", 0),
        ("tools.fs_write", "Write and edit files", 1),
        ("tools.shell", "Run shell commands", 2),
        ("tools.code_exec", "Execute code", 3),
        ("tools.attach_file", "Attach files", 4),
    ] {
        let req = RegisterPermissionReq::tool_gate(crate::manifest::ID, "Tools", id, label, order);
        let _ = crate::host::call_void(
            host,
            nacho_contracts::services::PERMISSIONS,
            "register",
            &req,
        )
        .await;
    }
}
pub fn permission(name: &str) -> Option<PermissionReq> {
    Some(PermissionReq::enabled(match name {
        READ_FILE => "tools.fs_read",
        WRITE_FILE | EDIT_FILE => "tools.fs_write",
        RUN_COMMAND => "tools.shell",
        CODE_EXEC => "tools.code_exec",
        ATTACH_FILE => "tools.attach_file",
        _ => return None,
    }))
}
