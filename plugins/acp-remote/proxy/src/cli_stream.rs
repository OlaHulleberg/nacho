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
use crate::turn::{self, Events, Reply};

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
) -> crate::turn::Outcome {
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
    if req.harness.launch.jsonl_dialect == AcpJsonlDialect::AssistantContentStream {
        crate::speed::control_args(req.service_tier.as_deref(), args);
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

#[derive(Default)]
pub(crate) struct StreamCollector {
    pub result: Option<Reply>,
    pub session: Option<String>,
    pub current: crate::claude_events::ClaudeEvents,
    thread: crate::codex_events::CodexEvents,
    thread_end: Option<ThreadEnd>,
    plain: String,
}

#[derive(PartialEq)]
enum ThreadEnd {
    Framed,
    Incomplete,
    FinalItem,
}

impl StreamCollector {
    pub fn finish(self, tx: &Events, error: Option<String>) -> Reply {
        if let Some(mut reply) = self.result {
            if let Some(msg) = error
                && reply.stop.is_none()
            {
                reply = Reply::stopped(reply.answer, "failed", &msg);
            }
            return reply;
        }
        if error.is_none() && self.thread_end == Some(ThreadEnd::FinalItem) {
            return self.thread.finish(
                tx,
                self.session.as_deref().unwrap_or_default(),
                &json!({"status":"completed"}),
            );
        }
        let msg = error
            .as_deref()
            .unwrap_or("Process exited before the turn result");
        self.interrupted(tx, "failed", msg)
    }

    fn interrupted(mut self, tx: &Events, reason: &str, message: &str) -> Reply {
        if let Some(reply) = self.result {
            return Reply::stopped(reply.answer, reason, message);
        }
        if self.thread_end.is_some() {
            let session = self.session.as_deref().unwrap_or_default();
            let end = if reason == "cancelled" {
                json!({"status":"interrupted"})
            } else {
                json!({"status":"failed","error":{"message":message}})
            };
            return self.thread.finish(tx, session, &end);
        }
        if !self.plain.is_empty() {
            return Reply::stopped(self.plain, reason, message);
        }
        self.current.interrupted(tx, reason, message)
    }

    pub fn resume(&mut self, tx: &Events) {
        if let Some(reply) = self.result.take()
            && !reply.answer.is_empty()
        {
            let _ = tx.send(json!({"type":"assistant_segment","text":reply.answer}));
        }
        self.current = crate::claude_events::ClaudeEvents::default();
    }
}

async fn execute_cli_spec(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    spec: &CliSpec,
    tx: &mpsc::UnboundedSender<Value>,
    cancel_rx: &mut oneshot::Receiver<()>,
) -> crate::turn::Outcome {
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
                return Ok(collector.interrupted(tx,"cancelled",""));
            }
            line = lines.next_line() => line,
        };
        match next {
            Ok(Some(line)) => {
                process_stream_line(state, req, &line, tx, &mut collector).await;
                if req.ephemeral && collector.result.is_some() {
                    let stopped =
                        tokio::time::timeout(std::time::Duration::from_millis(300), child.wait())
                            .await;
                    if stopped.is_err() {
                        let _ = child.kill().await;
                        return Ok(collector.finish(tx, None));
                    }
                    break;
                }
            }
            Ok(None) => break,
            Err(e) => return Ok(collector.finish(tx, Some(format!("read error: {e}")))),
        }
    }
    if req.harness.launch.jsonl_dialect == AcpJsonlDialect::PlainText {
        collector.result = Some(Reply::success(std::mem::take(&mut collector.plain)));
    }
    finish_cli_child(child, &spec.program, collector, tx).await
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
    tx: &Events,
) -> crate::turn::Outcome {
    let status = child
        .wait()
        .await
        .map_err(|e| format!("failed waiting for `{program}`: {e}"))?;
    let error = (!status.success()).then(|| format!("`{program}` exited with status {status}"));
    Ok(collector.finish(tx, error))
}

pub(crate) async fn process_stream_line(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    line: &str,
    tx: &Events,
    collector: &mut StreamCollector,
) {
    let dialect = req.harness.launch.jsonl_dialect;
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return;
    }
    if dialect == AcpJsonlDialect::PlainText {
        collector.plain.push_str(trimmed);
        collector.plain.push('\n');
        let _ = tx.send(json!({"type":"delta","text":format!("{trimmed}\n")}));
        return;
    }
    let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
        turn::notice(tx, "warning", "Ignored a malformed JSON stream frame.");
        return;
    };
    process_json(state, req, &val, tx, collector).await;
}

pub(crate) fn matches_session(collector: &StreamCollector, val: &Value) -> bool {
    if val["parent_tool_use_id"].is_string() || val["agent_id"].is_string() {
        return true;
    }
    let id = val["session_id"]
        .as_str()
        .or_else(|| val["thread_id"].as_str())
        .filter(|s| !s.is_empty());
    collector
        .session
        .as_deref()
        .zip(id)
        .is_none_or(|(left, right)| left == right)
}

pub(crate) async fn process_json(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    val: &Value,
    tx: &Events,
    collector: &mut StreamCollector,
) {
    if collector.result.is_some() || !matches_session(collector, val) {
        return;
    }
    if val["parent_tool_use_id"].is_null()
        && val["agent_id"].is_null()
        && let Some(id) = val["session_id"]
            .as_str()
            .or_else(|| val["thread_id"].as_str())
            .filter(|s| !s.is_empty())
        && collector.session.as_deref() != Some(id)
    {
        collector.session = Some(id.to_owned());
        if !req.ephemeral {
            state.set_external_id(&req.session_id, id.to_owned()).await;
        }
    }
    match req.harness.launch.jsonl_dialect {
        AcpJsonlDialect::AssistantContentStream => {
            if req.service_tier.as_deref() == Some("fast") {
                crate::speed::report_control_fallback(tx, val);
            }
            if let Some(reply) = collector.current.observe(tx, val) {
                let follow = val["queued_turn_count"].as_u64().is_some_and(|n| n > 0)
                    && reply.stop.is_none();
                collector.result = Some(reply);
                if follow {
                    collector.resume(tx);
                }
            }
        }
        AcpJsonlDialect::ThreadItemStream => thread_item(val, tx, collector),
        AcpJsonlDialect::PlainText => {}
    }
}

fn thread_item(v: &Value, tx: &Events, c: &mut StreamCollector) {
    let session = c.session.as_deref().unwrap_or_default();
    let kind = v["type"].as_str().unwrap_or_default();
    if c.thread_end != Some(ThreadEnd::Framed) {
        c.thread_end = Some(match kind {
            "thread.started" | "turn.started" => ThreadEnd::Framed,
            "item.completed"
                if v["item"]["type"] == "agent_message" && v["item"]["text"].is_string() =>
            {
                ThreadEnd::FinalItem
            }
            _ => ThreadEnd::Incomplete,
        });
    }
    match kind {
        "thread.started" => {}
        "turn.started" => turn::status(tx, "Thinking..."),
        "turn.completed" | "turn.failed" => {
            if !v["usage"].is_null() {
                c.thread.observe(
                    tx,
                    &json!({"method":"thread/tokenUsage/updated","params":{"usage":v["usage"]}}),
                );
            }
            let result = json!({"status":if v["type"]=="turn.failed" {"failed"} else {"completed"},"error":v["error"]});
            c.result = Some(std::mem::take(&mut c.thread).finish(tx, session, &result));
        }
        "item.started" | "item.updated" | "item.completed" => {
            let mut item = v["item"].clone();
            let name = match item["type"].as_str().unwrap_or_default() {
                "agent_message" => "agentMessage",
                "command_execution" => "commandExecution",
                "mcp_tool_call" => "mcpToolCall",
                "file_change" => "fileChange",
                "web_search" => "webSearch",
                "todo_list" => "plan",
                "reasoning" => "reasoning",
                name => return turn::unknown(tx, name),
            };
            item["type"] = json!(name);
            item["exitCode"] = item["exit_code"].clone();
            item["aggregatedOutput"] = item["aggregated_output"].clone();
            let method = if v["type"] == "item.completed" {
                "item/completed"
            } else {
                "item/started"
            };
            c.thread
                .observe(tx, &json!({"method":method,"params":{"item":item}}));
        }
        "error" => {
            c.thread.observe(tx, &json!({"method":"error","params":v}));
        }
        name => turn::unknown(tx, name),
    }
}
