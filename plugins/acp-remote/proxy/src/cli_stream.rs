use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use nacho_contracts::acp_remote::{
    AcpHarnessProfile, AcpImageDelivery, AcpJsonlDialect, AcpMcpBinding, AcpMcpDelivery,
    AcpProxyTurnReq,
};
use nacho_contracts::llm::{ImageAttachment, PermissionMode};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};

use crate::state::{ProxyState, render_template};

pub(crate) struct CliSpec {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub stdin_payload: Option<String>,
    pub temp_files: Vec<PathBuf>,
}

pub(crate) async fn run_cli_stream(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    tx: &mpsc::UnboundedSender<Value>,
    mut cancel_rx: oneshot::Receiver<()>,
) -> Result<String, String> {
    if !req.ephemeral && req.harness.launch.persistent_stdin_turns {
        return crate::persistent_cli::run_persistent_cli(state, req, tx, cancel_rx).await;
    }
    let resume_id = if req.ephemeral || req.fresh {
        None
    } else {
        match state.external_id(&req.session_id).await {
            Some(id) => Some(id),
            None => req.external_session_id.clone(),
        }
    };
    let spec = build_cli_spec(req, resume_id.as_deref())?;
    let result = execute_cli_spec(state, req, &spec, tx, &mut cancel_rx).await;
    for path in &spec.temp_files {
        let _ = std::fs::remove_file(path);
    }
    result
}

pub(crate) async fn delete_cli_session(harness: &AcpHarnessProfile, ext_id: &str) {
    if harness.launch.delete_session_args.is_empty() || ext_id.trim().is_empty() {
        return;
    }
    let args: Vec<String> = harness
        .launch
        .delete_session_args
        .iter()
        .map(|arg| arg.replace("{session_id}", ext_id))
        .collect();
    let extra = &harness.launch.extra_path_dirs;
    let _ = Command::new(crate::auth::resolve_binary_with(&harness.command, extra))
        .args(&args)
        .env("PATH", crate::auth::extended_path_with(extra))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
}

pub(crate) fn build_cli_spec(
    req: &AcpProxyTurnReq,
    resume_id: Option<&str>,
) -> Result<CliSpec, String> {
    let launch = &req.harness.launch;
    let is_resume = resume_id.is_some();
    let mut args = if is_resume && !launch.resume_prefix_args.is_empty() {
        launch.resume_prefix_args.clone()
    } else {
        launch.base_args.clone()
    };
    let mut env = Vec::new();
    let mut temp_files = Vec::new();
    if !is_resume {
        args.extend(launch.first_turn_args.iter().cloned());
    }
    if let (Some(ext_id), Some(flag)) = (resume_id, launch.resume_flag.as_deref()) {
        args.push(flag.to_owned());
        args.push(ext_id.to_owned());
    }
    if req.fresh
        && let (Some(sys), Some(flag)) = (
            req.system_prompt.as_deref().filter(|s| !s.trim().is_empty()),
            launch.system_prompt_flag.as_deref(),
        )
    {
        args.push(flag.to_owned());
        args.push(sys.to_owned());
    }
    apply_tool_lockdown(req, req.mcp.as_ref(), is_resume, &mut args, &mut env);
    apply_permission_mode(req, req.mcp.as_ref(), &mut args, &mut env);
    if let Some(path) = apply_mcp_delivery(req, req.mcp.as_ref(), &mut args, &mut env)? {
        temp_files.push(path);
    }
    apply_model_and_effort_args(req, &mut args);
    args.extend(req.harness.args.iter().cloned());
    let stdin_payload = apply_images_and_prompt(req, resume_id, &mut args, &mut temp_files)?;
    Ok(CliSpec {
        program: req.harness.command.clone(),
        args,
        env,
        stdin_payload,
        temp_files,
    })
}

pub(crate) fn effort_str(effort: nacho_contracts::llm::ReasoningEffort) -> &'static str {
    match effort {
        nacho_contracts::llm::ReasoningEffort::Off => "off",
        nacho_contracts::llm::ReasoningEffort::Low => "low",
        nacho_contracts::llm::ReasoningEffort::Medium => "medium",
        nacho_contracts::llm::ReasoningEffort::High => "high",
        nacho_contracts::llm::ReasoningEffort::Extra => "max",
    }
}

pub(crate) fn apply_model_and_effort_args(req: &AcpProxyTurnReq, args: &mut Vec<String>) {
    if let Some(model) = req.model.as_deref().map(str::trim).filter(|s| !s.is_empty())
        && let Some(flag) = req.harness.model_flag.as_deref().filter(|s| !s.is_empty())
        && !args.iter().any(|a| a == flag)
    {
        args.push(flag.to_owned());
        args.push(model.to_owned());
    }
    let native = req
        .reasoning_effort_value
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let Some(level) = native.map(str::to_owned).or_else(|| {
        req.reasoning_effort
            .map(|effort| effort_str(effort).to_owned())
    }) {
        if let Some(flag) = req.harness.launch.effort_flag.as_deref().filter(|s| !s.is_empty()) {
            args.push(flag.to_owned());
            args.push(level);
        } else {
            for arg in &req.harness.launch.effort_args {
                args.push(arg.replace("{effort}", &level));
            }
        }
    }
}

fn apply_images_and_prompt(
    req: &AcpProxyTurnReq,
    resume_id: Option<&str>,
    args: &mut Vec<String>,
    temp_files: &mut Vec<PathBuf>,
) -> Result<Option<String>, String> {
    let launch = &req.harness.launch;
    let prompt = compose_prompt(req, resume_id.is_some());
    if !req.images.is_empty() {
        match &launch.image_delivery {
            AcpImageDelivery::TempFileFlag { flag } => {
                for (idx, img) in req.images.iter().enumerate() {
                    let path = write_temp_image(&req.session_id, req.turn_id, idx, img)?;
                    args.push(flag.clone());
                    args.push(path.to_string_lossy().into_owned());
                    temp_files.push(path);
                }
                if launch.prompt_flag.is_none() {
                    args.push("--".to_owned());
                }
            }
            AcpImageDelivery::StdinUserMessageJson { extra_args } => {
                args.extend(extra_args.iter().cloned());
                if let Some(ext_id) = resume_id
                    && launch.resume_positional_id
                {
                    args.push(ext_id.to_owned());
                }
                return Ok(Some(build_stdin_user_message(&req.images, &prompt)));
            }
            AcpImageDelivery::None | AcpImageDelivery::AcpPromptBlocks => {}
        }
    }
    if let Some(ext_id) = resume_id
        && launch.resume_positional_id
    {
        args.push(ext_id.to_owned());
    }
    if let Some(flag) = launch.prompt_flag.as_deref() {
        args.push(flag.to_owned());
    }
    args.push(prompt);
    Ok(None)
}

pub(crate) fn build_stdin_user_message(images: &[ImageAttachment], prompt: &str) -> String {
    let mut content = Vec::with_capacity(images.len() + 1);
    for img in images {
        content.push(json!({
            "type": "image",
            "source": {
                "type": "base64",
                "media_type": img.mime_type,
                "data": img.data_base64,
            }
        }));
    }
    content.push(json!({ "type": "text", "text": prompt }));
    let line = json!({
        "type": "user",
        "message": { "role": "user", "content": content }
    });
    format!("{line}\n")
}

pub(crate) fn write_temp_image(
    session_id: &str,
    turn_id: u64,
    idx: usize,
    img: &ImageAttachment,
) -> Result<PathBuf, String> {
    let bytes = STANDARD
        .decode(img.data_base64.trim())
        .map_err(|e| format!("invalid base64 image attachment: {e}"))?;
    let clean: String = session_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(40)
        .collect();
    let ext = image_extension(&img.mime_type);
    let nonce = random_nonce()?;
    let path = std::env::temp_dir().join(format!("nacho-img-{clean}-{turn_id}-{idx}-{nonce}.{ext}"));
    write_private_file(&path, &bytes)
        .map_err(|e| format!("failed to write image attachment: {e}"))?;
    Ok(path)
}

fn image_extension(media_type: &str) -> &'static str {
    match media_type.trim().to_ascii_lowercase().as_str() {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => "png",
    }
}

pub(crate) fn apply_tool_lockdown(
    req: &AcpProxyTurnReq,
    mcp: Option<&AcpMcpBinding>,
    is_resume: bool,
    args: &mut Vec<String>,
    env: &mut Vec<(String, String)>,
) {
    if !req.harness.disable_default_tools {
        return;
    }
    let launch = &req.harness.launch;
    env.push(("NACHO_DISABLE_DEFAULT_TOOLS".to_owned(), "1".to_owned()));
    for item in &launch.disable_tools_args {
        args.push(render_template(item, mcp));
    }
    if !is_resume {
        for item in &launch.disable_tools_first_turn_args {
            args.push(render_template(item, mcp));
        }
    }
    if mcp.is_some() && req.permission_mode != PermissionMode::Supervised {
        for item in &launch.disable_tools_with_mcp_args {
            args.push(render_template(item, mcp));
        }
    }
    for (k, v) in &launch.disable_tools_env {
        env.push((k.clone(), render_template(v, mcp)));
    }
}

pub(crate) fn apply_permission_mode(
    req: &AcpProxyTurnReq,
    mcp: Option<&AcpMcpBinding>,
    args: &mut Vec<String>,
    env: &mut Vec<(String, String)>,
) {
    let modes = &req.harness.launch.permission_modes;
    let Some(binding) = modes
        .get(&req.permission_mode)
        .or_else(|| modes.get(&PermissionMode::Supervised))
    else {
        return;
    };
    for item in &binding.args {
        args.push(render_template(item, mcp));
    }
    for (k, v) in &binding.env {
        env.push((k.clone(), render_template(v, mcp)));
    }
}

pub(crate) fn apply_mcp_delivery(
    req: &AcpProxyTurnReq,
    mcp: Option<&AcpMcpBinding>,
    args: &mut Vec<String>,
    env: &mut Vec<(String, String)>,
) -> Result<Option<PathBuf>, String> {
    let Some(mcp) = mcp else {
        return Ok(None);
    };
    match &req.harness.launch.mcp_delivery {
        AcpMcpDelivery::JsonFileFlag { flag, strict_args } => {
            let path = write_mcp_json_file(&req.session_id, req.turn_id, mcp)?;
            args.push(flag.clone());
            args.push(path.to_string_lossy().into_owned());
            if req.harness.disable_default_tools {
                for item in strict_args {
                    args.push(render_template(item, Some(mcp)));
                }
            }
            Ok(Some(path))
        }
        AcpMcpDelivery::TemplatedArgsAndEnv {
            args: tpl_args,
            env: tpl_env,
        } => {
            for item in tpl_args {
                args.push(render_template(item, Some(mcp)));
            }
            for (k, v) in tpl_env {
                env.push((k.clone(), render_template(v, Some(mcp))));
            }
            Ok(None)
        }
        AcpMcpDelivery::EnvOnly | AcpMcpDelivery::AcpSessionServers => {
            env.push(("NACHO_MCP_URL".to_owned(), mcp.url.clone()));
            env.push(("NACHO_MCP_TOKEN".to_owned(), mcp.token.clone()));
            Ok(None)
        }
    }
}

fn compose_prompt(req: &AcpProxyTurnReq, is_resume: bool) -> String {
    if req.harness.launch.system_prompt_flag.is_some() || is_resume || !req.fresh {
        return req.prompt.clone();
    }
    match req.system_prompt.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(sys) => format!("{sys}\n\n{}", req.prompt),
        None => req.prompt.clone(),
    }
}

pub(crate) fn write_mcp_json_file(
    session_id: &str,
    turn_id: u64,
    mcp: &AcpMcpBinding,
) -> Result<PathBuf, String> {
    let clean: String = session_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(48)
        .collect();
    let nonce = random_nonce()?;
    let path = std::env::temp_dir().join(format!("nacho-mcp-{clean}-{turn_id}-{nonce}.json"));
    let cfg = json!({
        "mcpServers": {
            &mcp.server_name: {
                "type": "http",
                "url": mcp.url,
                "headers": {
                    "Authorization": format!("Bearer {}", mcp.token)
                }
            }
        }
    });
    let text = serde_json::to_string(&cfg).map_err(|e| e.to_string())?;
    write_private_file(&path, text.as_bytes())
        .map_err(|e| format!("failed to write mcp config: {e}"))?;
    Ok(path)
}

fn random_nonce() -> Result<String, String> {
    let mut bytes = [0_u8; 8];
    getrandom::fill(&mut bytes).map_err(|err| format!("failed generating temp nonce: {err}"))?;
    let mut out = String::with_capacity(16);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    Ok(out)
}

fn write_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let mut file = opts.open(path)?;
    file.write_all(bytes)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum TurnLifecycle {
    #[default]
    Running,
    Completed,
}

#[derive(Default)]
pub(crate) struct StreamCollector {
    pub accumulated: String,
    pub final_result: Option<String>,
    pub last_error: Option<String>,
    pub lifecycle: TurnLifecycle,
    pub streamed_partial: bool,
    pub emitted_segment: bool,
    pub last_context_used: Option<u64>,
}

impl StreamCollector {
    pub(crate) fn push_delta(&mut self, text: &str, tx: &mpsc::UnboundedSender<Value>) {
        if text.is_empty() {
            return;
        }
        self.accumulated.push_str(text);
        let _ = tx.send(json!({ "type": "delta", "text": text }));
    }

    pub(crate) fn flush_segment(&mut self, tx: &mpsc::UnboundedSender<Value>) {
        let segment = std::mem::take(&mut self.accumulated);
        if !segment.trim().is_empty() {
            self.emitted_segment = true;
            let _ = tx.send(json!({ "type": "assistant_segment", "text": segment }));
        }
    }

    pub(crate) fn has_output(&self) -> bool {
        !self.accumulated.is_empty() || self.final_result.is_some() || self.emitted_segment
    }

    pub(crate) fn final_answer(self) -> String {
        self.final_result.unwrap_or(self.accumulated)
    }
}

async fn execute_cli_spec(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    spec: &CliSpec,
    tx: &mpsc::UnboundedSender<Value>,
    cancel_rx: &mut oneshot::Receiver<()>,
) -> Result<String, String> {
    let mut child = spawn_cli_child(req, spec)?;
    let _ = tx.send(json!({ "type": "status", "detail": "Thinking..." }));
    if let Some(payload) = &spec.stdin_payload
        && let Some(mut stdin) = child.stdin.take()
    {
        stdin
            .write_all(payload.as_bytes())
            .await
            .map_err(|e| format!("failed writing stdin payload: {e}"))?;
        let _ = stdin.shutdown().await;
    }
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "child stdout unavailable".to_owned())?;
    let mut lines = BufReader::new(stdout).lines();
    let mut collector = StreamCollector::default();
    loop {
        let next = tokio::select! {
            _ = &mut *cancel_rx => {
                let _ = child.kill().await;
                return Err("turn cancelled".to_owned());
            }
            line = lines.next_line() => line,
        };
        match next {
            Ok(Some(line)) => {
                process_stream_line(state, req, &line, tx, &mut collector).await;
                if req.ephemeral && collector.lifecycle == TurnLifecycle::Completed {
                    let _ = child.kill().await;
                    break;
                }
            }
            Ok(None) => break,
            Err(e) => return Err(format!("read error: {e}")),
        }
    }
    finish_cli_child(child, &spec.program, collector).await
}

fn spawn_cli_child(req: &AcpProxyTurnReq, spec: &CliSpec) -> Result<tokio::process::Child, String> {
    let extra = &req.harness.launch.extra_path_dirs;
    let mut cmd = Command::new(crate::auth::resolve_binary_with(&spec.program, extra));
    cmd.args(&spec.args)
        .env("PATH", crate::auth::extended_path_with(extra))
        .stdin(if spec.stdin_payload.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    crate::auth::apply_saved_env(&mut cmd, &req.harness.id);
    for (k, v) in &spec.env {
        cmd.env(k, v);
    }
    crate::complete::apply_env(&mut cmd, req);
    cmd.spawn()
        .map_err(|e| format!("failed to spawn `{}`: {e}", spec.program))
}

async fn finish_cli_child(
    mut child: tokio::process::Child,
    program: &str,
    collector: StreamCollector,
) -> Result<String, String> {
    let status = child
        .wait()
        .await
        .map_err(|e| format!("failed waiting for `{program}`: {e}"))?;
    if !status.success() && !collector.has_output() {
        return Err(collector
            .last_error
            .unwrap_or_else(|| format!("`{program}` exited with status {status}")));
    }
    if let Some(err) = collector.last_error.as_ref()
        && !collector.has_output()
    {
        return Err(err.clone());
    }
    Ok(collector.final_answer())
}

pub(crate) async fn process_stream_line(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    line: &str,
    tx: &mpsc::UnboundedSender<Value>,
    collector: &mut StreamCollector,
) {
    let dialect = req.harness.launch.jsonl_dialect;
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return;
    }
    if dialect == AcpJsonlDialect::PlainText {
        push_plain_line(trimmed, tx, collector);
        return;
    }
    let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
        push_plain_line(trimmed, tx, collector);
        return;
    };
    if !req.ephemeral && let Some(ext_id) = val
        .get("session_id")
        .or_else(|| val.get("thread_id"))
        .and_then(Value::as_str)
    {
        state
            .set_external_id(&req.session_id, ext_id.to_owned())
            .await;
    }
    match dialect {
        AcpJsonlDialect::AssistantContentStream => extract_assistant_stream(&val, tx, collector),
        AcpJsonlDialect::ThreadItemStream => extract_thread_item(&val, tx, collector),
        AcpJsonlDialect::PlainText => {}
    }
}

fn push_plain_line(
    trimmed: &str,
    tx: &mpsc::UnboundedSender<Value>,
    collector: &mut StreamCollector,
) {
    collector.accumulated.push_str(trimmed);
    collector.accumulated.push('\n');
    let _ = tx.send(json!({ "type": "delta", "text": format!("{trimmed}\n") }));
}

fn extract_assistant_stream(
    val: &Value,
    tx: &mpsc::UnboundedSender<Value>,
    collector: &mut StreamCollector,
) {
    match val.get("type").and_then(Value::as_str) {
        Some("stream_event") => extract_claude_stream_event(val, tx, collector),
        Some("assistant") => {
            if let Some(message) = val.get("message") {
                record_message_context_usage(message, collector);
            }
            let Some(items) = val
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(Value::as_array)
            else {
                return;
            };
            let had_partial = collector.streamed_partial;
            collector.streamed_partial = false;
            for item in items {
                emit_content_block(item, had_partial, tx, collector);
            }
        }
        Some("rate_limit_event") => {
            let windows = crate::usage_parse::parse_cli_rate_limit_event(val);
            if !windows.is_empty() {
                let _ = tx.send(json!({ "type": "rate_limits", "windows": windows }));
            }
        }
        Some("result") => {
            collector.lifecycle = TurnLifecycle::Completed;
            emit_cli_result_usage(val, tx, collector.last_context_used);
            let is_error = val.get("is_error").and_then(Value::as_bool).unwrap_or(false);
            if let Some(text) = val.get("result").and_then(Value::as_str)
                && !text.trim().is_empty()
            {
                if is_error {
                    collector.last_error = Some(text.to_owned());
                } else {
                    collector.final_result = Some(text.to_owned());
                }
            } else if is_error {
                collector.last_error = val
                    .get("errors")
                    .and_then(Value::as_array)
                    .and_then(|arr| arr.first())
                    .and_then(Value::as_str)
                    .map(str::to_owned);
            }
        }
        _ => {}
    }
}

fn record_message_context_usage(message: &Value, collector: &mut StreamCollector) {
    let Some(usage) = message.get("usage") else {
        return;
    };
    let input = usage.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
    let cached = usage
        .get("cache_read_input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_write = usage
        .get("cache_creation_input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let total = input.saturating_add(cached).saturating_add(cache_write);
    if total > 0 {
        collector.last_context_used = Some(total);
    }
}

fn emit_cli_result_usage(
    val: &Value,
    tx: &mpsc::UnboundedSender<Value>,
    last_context_used: Option<u64>,
) {
    let usage = val.get("usage");
    let model_usage = val.get("modelUsage").and_then(Value::as_object);
    let model = model_usage
        .and_then(|map| map.keys().next())
        .cloned();
    let (mut input, mut cached, mut cache_write, mut output) = match usage {
        Some(u) => (
            u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0),
            u.get("cache_read_input_tokens").and_then(Value::as_u64).unwrap_or(0),
            u.get("cache_creation_input_tokens").and_then(Value::as_u64).unwrap_or(0),
            u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0),
        ),
        None => (0, 0, 0, 0),
    };
    let mut cost = val.get("total_cost_usd").and_then(Value::as_f64);
    if input == 0 && cached == 0 && cache_write == 0 && output == 0
        && let Some(map) = model_usage
    {
        let mut sum_cost = 0.0;
        let mut saw_cost = false;
        for entry in map.values() {
            input += entry.get("inputTokens").and_then(Value::as_u64).unwrap_or(0);
            cached += entry
                .get("cacheReadInputTokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            cache_write += entry
                .get("cacheCreationInputTokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            output += entry.get("outputTokens").and_then(Value::as_u64).unwrap_or(0);
            if let Some(c) = entry.get("costUSD").and_then(Value::as_f64) {
                sum_cost += c;
                saw_cost = true;
            }
        }
        if cost.is_none() && saw_cost {
            cost = Some(sum_cost);
        }
    }
    if input == 0 && cached == 0 && cache_write == 0 && output == 0 && cost.is_none() {
        return;
    }
    let context_window = model_usage.and_then(extract_model_context_window);
    let total_input = input.saturating_add(cached).saturating_add(cache_write);
    let context_used = last_context_used.or_else(|| (total_input > 0).then_some(total_input));
    let _ = tx.send(json!({
        "type": "usage",
        "model": model,
        "input_tokens": total_input,
        "cached_input_tokens": cached,
        "cache_write_tokens": cache_write,
        "output_tokens": output,
        "reasoning_tokens": 0,
        "reported_cost_usd": cost,
        "context_used": context_used,
        "context_window": context_window,
    }));
}

fn extract_model_context_window(map: &serde_json::Map<String, Value>) -> Option<u64> {
    map.values()
        .filter_map(|entry| {
            entry
                .get("contextWindow")
                .or_else(|| entry.get("context_window"))
                .and_then(Value::as_u64)
                .filter(|&v| v > 0)
        })
        .max()
}

fn extract_claude_stream_event(
    val: &Value,
    tx: &mpsc::UnboundedSender<Value>,
    collector: &mut StreamCollector,
) {
    let Some(event) = val.get("event") else {
        return;
    };
    match event.get("type").and_then(Value::as_str) {
        Some("message_start") => {
            if let Some(message) = event.get("message") {
                record_message_context_usage(message, collector);
            }
        }
        Some("content_block_start") => {
            let Some(block) = event.get("content_block") else {
                return;
            };
            match block.get("type").and_then(Value::as_str) {
                Some("tool_use") => {
                    collector.flush_segment(tx);
                    let name = block.get("name").cloned().unwrap_or(Value::Null);
                    let _ = tx.send(json!({
                        "type": "tool_call",
                        "tool": name,
                        "arguments": block.get("input").cloned().unwrap_or(Value::Null),
                    }));
                }
                Some("thinking") => {
                    let _ = tx.send(json!({ "type": "status", "detail": "Thinking..." }));
                }
                _ => {}
            }
        }
        Some("content_block_delta") => {
            let Some(delta) = event.get("delta") else {
                return;
            };
            match delta.get("type").and_then(Value::as_str) {
                Some("text_delta") => {
                    if let Some(text) = delta.get("text").and_then(Value::as_str) {
                        collector.streamed_partial = true;
                        collector.push_delta(text, tx);
                    }
                }
                Some("thinking_delta") => {
                    if let Some(text) = delta.get("thinking").and_then(Value::as_str) {
                        let _ = tx.send(json!({ "type": "thinking", "detail": text }));
                    }
                }
                _ => {}
            }
        }
        _ => {}
    }
}

fn emit_content_block(
    item: &Value,
    had_partial: bool,
    tx: &mpsc::UnboundedSender<Value>,
    collector: &mut StreamCollector,
) {
    match item.get("type").and_then(Value::as_str) {
        Some("thinking") => {
            if let Some(text) = item.get("thinking").and_then(Value::as_str) {
                let _ = tx.send(json!({ "type": "thinking", "detail": text }));
            }
        }
        Some("tool_use") => {
            collector.flush_segment(tx);
            let _ = tx.send(json!({
                "type": "tool_call",
                "tool": item.get("name").cloned().unwrap_or(Value::Null),
                "arguments": item.get("input").cloned().unwrap_or(Value::Null),
            }));
        }
        _ => {
            if !had_partial
                && let Some(text) = item.get("text").and_then(Value::as_str)
            {
                collector.push_delta(text, tx);
            }
        }
    }
}

fn extract_thread_item(
    val: &Value,
    tx: &mpsc::UnboundedSender<Value>,
    collector: &mut StreamCollector,
) {
    match val.get("type").and_then(Value::as_str) {
        Some("turn.started") => {
            let _ = tx.send(json!({ "type": "status", "detail": "Thinking..." }));
        }
        Some("item.started") => {
            let Some(item) = val.get("item") else {
                return;
            };
            match item.get("type").and_then(Value::as_str) {
                Some("reasoning") => {
                    let _ = tx.send(json!({ "type": "status", "detail": "Thinking..." }));
                }
                Some("mcp_tool_call") => {
                    collector.flush_segment(tx);
                    let _ = tx.send(json!({
                        "type": "tool_call",
                        "tool": item.get("tool").cloned().unwrap_or(Value::Null),
                        "arguments": item.get("arguments").cloned().unwrap_or(Value::Null),
                    }));
                }
                Some("command_execution") => {
                    collector.flush_segment(tx);
                    let _ = tx.send(json!({
                        "type": "tool_call",
                        "tool": "run_command",
                        "arguments": item.get("command").cloned().unwrap_or(Value::Null),
                    }));
                }
                _ => {}
            }
        }
        Some("error") => {
            if let Some(msg) = val
                .get("message")
                .or_else(|| val.pointer("/error/message"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            {
                collector.last_error = Some(msg.to_owned());
            }
        }
        Some("turn.failed") => {
            if let Some(msg) = val
                .pointer("/error/message")
                .or_else(|| val.get("message"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            {
                collector.last_error = Some(msg.to_owned());
            }
        }
        Some("item.completed") => {
            let Some(item) = val.get("item") else {
                return;
            };
            extract_completed_thread_item(item, tx, collector);
        }
        _ => {}
    }
}

fn extract_completed_thread_item(
    item: &Value,
    tx: &mpsc::UnboundedSender<Value>,
    collector: &mut StreamCollector,
) {
    match item.get("type").and_then(Value::as_str) {
        Some("reasoning") => {
            if let Some(text) = item.get("text").and_then(Value::as_str) {
                let _ = tx.send(json!({ "type": "thinking", "detail": text }));
            }
        }
        Some("mcp_tool_call") => {
            collector.flush_segment(tx);
            let tool = item.get("tool").cloned().unwrap_or(Value::Null);
            let _ = tx.send(json!({
                "type": "tool_call",
                "tool": tool,
                "arguments": item.get("arguments").cloned().unwrap_or(Value::Null),
            }));
            if let Some(res) = item.get("result") {
                let _ = tx.send(json!({ "type": "tool_result", "tool": tool, "output": res }));
            }
        }
        _ => {
            if let Some(text) = item.get("text").and_then(Value::as_str) {
                collector.push_delta(text, tx);
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn streams_partial_deltas_and_inserts_paragraph_break_after_tool() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut collector = StreamCollector::default();
        extract_assistant_stream(
            &json!({
                "type": "stream_event",
                "event": {
                    "type": "content_block_delta",
                    "delta": { "type": "text_delta", "text": "Checking." }
                }
            }),
            &tx,
            &mut collector,
        );
        extract_assistant_stream(
            &json!({
                "type": "assistant",
                "message": { "content": [{ "type": "text", "text": "Checking." }] }
            }),
            &tx,
            &mut collector,
        );
        extract_assistant_stream(
            &json!({
                "type": "stream_event",
                "event": {
                    "type": "content_block_start",
                    "content_block": { "type": "tool_use", "name": "mcp__nacho__read_file", "input": {} }
                }
            }),
            &tx,
            &mut collector,
        );
        extract_assistant_stream(
            &json!({
                "type": "stream_event",
                "event": {
                    "type": "content_block_delta",
                    "delta": { "type": "text_delta", "text": "Done." }
                }
            }),
            &tx,
            &mut collector,
        );
        assert_eq!(collector.accumulated, "Done.");
        assert!(collector.emitted_segment);
        let mut events = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            events.push(ev);
        }
        let seg_pos = events
            .iter()
            .position(|e| e["type"] == "assistant_segment" && e["text"] == "Checking.");
        let tool_pos = events.iter().position(|e| e["type"] == "tool_call");
        assert!(seg_pos.is_some());
        assert!(seg_pos < tool_pos);
    }

    #[test]
    fn codex_thread_items_emit_status_tool_and_spaced_text() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut collector = StreamCollector::default();
        extract_thread_item(&json!({ "type": "turn.started" }), &tx, &mut collector);
        extract_thread_item(
            &json!({ "type": "item.completed", "item": { "type": "agent_message", "text": "Looking." } }),
            &tx,
            &mut collector,
        );
        extract_thread_item(
            &json!({ "type": "item.started", "item": { "type": "mcp_tool_call", "tool": "read_file", "arguments": {} } }),
            &tx,
            &mut collector,
        );
        extract_thread_item(
            &json!({ "type": "item.completed", "item": { "type": "agent_message", "text": "Found it." } }),
            &tx,
            &mut collector,
        );
        assert_eq!(collector.accumulated, "Found it.");
        let mut events = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            events.push(ev);
        }
        assert!(events.iter().any(|e| e["type"] == "status" && e["detail"] == "Thinking..."));
        let seg_pos = events
            .iter()
            .position(|e| e["type"] == "assistant_segment" && e["text"] == "Looking.");
        let tool_pos = events
            .iter()
            .position(|e| e["type"] == "tool_call" && e["tool"] == "read_file");
        assert!(seg_pos.is_some());
        assert!(seg_pos < tool_pos);
    }

    #[test]
    fn cli_result_usage_normalizes_input_tokens_to_total_prompt_tokens() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut collector = StreamCollector::default();
        extract_assistant_stream(
            &json!({
                "type": "result",
                "result": "ok",
                "total_cost_usd": 0.0125,
                "usage": {
                    "input_tokens": 120,
                    "cache_read_input_tokens": 4_000,
                    "cache_creation_input_tokens": 500,
                    "output_tokens": 80
                },
                "modelUsage": {
                    "claude-sonnet-4-6": {
                        "inputTokens": 120,
                        "cacheReadInputTokens": 4_000,
                        "cacheCreationInputTokens": 500,
                        "outputTokens": 80,
                        "costUSD": 0.0125
                    }
                }
            }),
            &tx,
            &mut collector,
        );
        let usage = rx.try_recv().unwrap();
        assert_eq!(usage["type"], "usage");
        assert_eq!(usage["model"], "claude-sonnet-4-6");
        assert_eq!(usage["input_tokens"], 4_620);
        assert_eq!(usage["cached_input_tokens"], 4_000);
        assert_eq!(usage["cache_write_tokens"], 500);
        assert_eq!(usage["output_tokens"], 80);
        assert_eq!(usage["reported_cost_usd"], 0.0125);
    }

    #[test]
    fn cli_model_usage_fallback_sums_total_prompt_tokens_across_models() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut collector = StreamCollector::default();
        extract_assistant_stream(
            &json!({
                "type": "result",
                "result": "ok",
                "modelUsage": {
                    "model-a": {
                        "inputTokens": 100,
                        "cacheReadInputTokens": 2_000,
                        "cacheCreationInputTokens": 300,
                        "outputTokens": 50,
                        "costUSD": 0.01
                    },
                    "model-b": {
                        "inputTokens": 40,
                        "cacheReadInputTokens": 500,
                        "cacheCreationInputTokens": 60,
                        "outputTokens": 20,
                        "costUSD": 0.005
                    }
                }
            }),
            &tx,
            &mut collector,
        );
        let usage = rx.try_recv().unwrap();
        assert_eq!(usage["type"], "usage");
        assert_eq!(usage["input_tokens"], 3_000);
        assert_eq!(usage["cached_input_tokens"], 2_500);
        assert_eq!(usage["cache_write_tokens"], 360);
        assert_eq!(usage["output_tokens"], 70);
        assert!((usage["reported_cost_usd"].as_f64().unwrap() - 0.015).abs() < 1e-9);
    }

    #[test]
    fn cli_multi_step_turn_uses_latest_message_usage_for_context_used() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut collector = StreamCollector::default();
        extract_assistant_stream(
            &json!({
                "type": "assistant",
                "message": {
                    "usage": {
                        "input_tokens": 200,
                        "cache_read_input_tokens": 10_000,
                        "cache_creation_input_tokens": 500
                    },
                    "content": []
                }
            }),
            &tx,
            &mut collector,
        );
        extract_assistant_stream(
            &json!({
                "type": "assistant",
                "message": {
                    "usage": {
                        "input_tokens": 300,
                        "cache_read_input_tokens": 12_000,
                        "cache_creation_input_tokens": 0
                    },
                    "content": []
                }
            }),
            &tx,
            &mut collector,
        );
        extract_assistant_stream(
            &json!({
                "type": "result",
                "result": "ok",
                "usage": {
                    "input_tokens": 500,
                    "cache_read_input_tokens": 22_000,
                    "cache_creation_input_tokens": 500,
                    "output_tokens": 120
                },
                "modelUsage": {
                    "claude-sonnet-4-6": { "contextWindow": 200_000 }
                }
            }),
            &tx,
            &mut collector,
        );
        let usage = rx.try_recv().unwrap();
        assert_eq!(usage["input_tokens"], 23_000);
        assert_eq!(usage["context_used"], 12_300);
        assert_eq!(usage["context_window"], 200_000);
    }
}
