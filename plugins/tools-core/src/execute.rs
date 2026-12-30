use nacho_contracts::exec::CodeModeRunReq;
use nacho_contracts::exec::CodeModeRunRes;
use nacho_contracts::exec::{ExecWorkspaceReq, ExecWorkspaceRes};
use nacho_contracts::projects::{
    GetSessionProjectReq, LocalFsEditReq, LocalFsReadReq, LocalFsReadRes, LocalFsWriteReq,
    ProjectInfo, SessionProjectRes, ShellRunReq, ShellRunRes,
};
use nacho_contracts::services;
use nacho_contracts::tools::{InvokeToolReq, InvokeToolRes};
use nacho_contracts::workspace::{ReadFileReq, ReadFileRes, WriteFileReq};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::builtin::{
    CODE_EXEC, CodeArgs, EDIT_FILE, EditArgs, READ_FILE, RUN_COMMAND, ReadArgs, RunArgs,
    WRITE_FILE, WriteArgs, diff_counts, parse_backend, parse_compute_tier, slice_lines,
};
use crate::host::{Host, HostError, call_json, call_void, decode};
use crate::images::validate_tool_images;
use crate::store;

pub(crate) mod outputs;

pub(crate) async fn dispatch_tool<H: Host>(
    host: &H,
    request: &InvokeToolReq,
) -> Result<InvokeToolRes, HostError> {
    if !crate::api::permission_allowed(
        host,
        &request.session_id,
        crate::builtin::permission(&request.tool_name).as_ref(),
    )
    .await
    {
        return Err(HostError::new(
            "permission_denied",
            format!("Permission denied for {}", request.tool_name),
        ));
    }
    if store::disabled_builtins(host)
        .await
        .contains(&request.tool_name)
        && store::list_tools(host)
            .await
            .iter()
            .any(|tool| tool.def.name == request.tool_name)
    {
        return external_tool(host, request).await;
    }
    match request.tool_name.as_str() {
        READ_FILE => read_file_tool(host, request).await,
        crate::builtin::ATTACH_FILE => outputs::attach(host, request).await,
        WRITE_FILE => write_file_tool(host, request).await,
        EDIT_FILE => edit_file_tool(host, request).await,
        RUN_COMMAND => run_command_tool(host, request).await,
        CODE_EXEC => code_exec_tool(host, request).await,
        _ => external_tool(host, request).await,
    }
}

fn decode_args<T: DeserializeOwned>(arguments: &Value) -> Result<T, HostError> {
    decode(arguments.clone()).map_err(|error| {
        HostError::new(
            "invalid_arguments",
            format!("invalid tool arguments: {}", error.message),
        )
    })
}

async fn project_info<H: Host>(host: &H, session_id: &str) -> Option<ProjectInfo> {
    if !crate::api::permission_allowed(
        host,
        session_id,
        Some(&nacho_contracts::permissions::PermissionReq::enabled(
            "runtime.allow_local",
        )),
    )
    .await
    {
        return None;
    }
    let request = GetSessionProjectReq {
        session_id: session_id.to_owned(),
    };
    let response: SessionProjectRes =
        call_json(host, services::PROJECTS, "get_session_project", &request)
            .await
            .ok()?;
    response.project
}

fn service_unavailable(error: &HostError, service: &str) -> bool {
    error.code == "unknown_service"
        || error.code == "service_not_found"
        || (error.message.contains("not found") && error.message.contains(service))
}

fn exec_workspace_unavailable(error: &HostError) -> bool {
    let lower = error.message.to_ascii_lowercase();
    error.code == "unknown"
        || (matches!(
            error.code.as_str(),
            "unknown_method" | "unknown_service" | "service_not_found" | "unknown" | "kernel"
        ) && (lower.contains("unknown method")
            || lower.contains("unknown_method")
            || lower.contains("unknown_service")
            || lower.contains("service_not_found")
            || lower.contains("unknown exec method")))
}

async fn exec_workspace<H: Host>(
    host: &H,
    request: &ExecWorkspaceReq,
) -> Result<Option<ExecWorkspaceRes>, HostError> {
    match call_json::<_, _, ExecWorkspaceRes>(host, services::EXEC, "workspace", request).await {
        Ok(response) => Ok(Some(response)),
        Err(error) if exec_workspace_unavailable(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

async fn read_file_tool<H: Host>(
    host: &H,
    request: &InvokeToolReq,
) -> Result<InvokeToolRes, HostError> {
    let args: ReadArgs = decode_args(&request.arguments)?;
    let mime = outputs::mime(&args.path);
    if mime.starts_with("image/") {
        return read_image(host, &request.session_id, &args.path, mime).await;
    }
    read_text(host, request, args).await
}

async fn read_text(
    host: &impl Host,
    request: &InvokeToolReq,
    args: ReadArgs,
) -> Result<InvokeToolRes, HostError> {
    if let Some(project) = project_info(host, &request.session_id).await {
        let local = LocalFsReadReq {
            root: project.root_path,
            path: args.path.clone(),
            start_line: args.start_line,
            end_line: args.end_line,
            full: false,
        };
        match call_json::<_, _, LocalFsReadRes>(host, services::FS_LOCAL, "read", &local).await {
            Ok(response) => return Ok(read_result(&args.path, response)),
            Err(error) if service_unavailable(&error, services::FS_LOCAL) => {}
            Err(error) => return Err(error),
        }
    }
    let exec = ExecWorkspaceReq {
        session_id: request.session_id.clone(),
        op: "read_file".to_owned(),
        path: Some(args.path.clone()),
        start_line: args.start_line,
        end_line: args.end_line,
        ..ExecWorkspaceReq::default()
    };
    if let Some(response) = exec_workspace(host, &exec).await? {
        let Some(content) = response.content else {
            return Err(not_found(&args.path));
        };
        let total_lines = response
            .total_lines
            .unwrap_or_else(|| content.lines().count() as u32);
        return Ok(read_result(
            &args.path,
            LocalFsReadRes {
                content,
                total_lines,
            },
        ));
    }
    let workspace = ReadFileReq {
        session_id: request.session_id.clone(),
        path: args.path.clone(),
    };
    let response: ReadFileRes =
        call_json(host, services::WORKSPACE, "read_file", &workspace).await?;
    let Some(content) = response.content else {
        return Err(not_found(&args.path));
    };
    let total_lines = content.lines().count() as u32;
    let sliced = slice_lines(&content, args.start_line, args.end_line);
    Ok(read_result(
        &args.path,
        LocalFsReadRes {
            content: sliced,
            total_lines,
        },
    ))
}

async fn read_image(
    host: &impl Host,
    session_id: &str,
    path: &str,
    mime: &str,
) -> Result<InvokeToolRes, HostError> {
    let path = path.strip_prefix("./").unwrap_or(path);
    let name = outputs::filename(path)?;
    let req = ReadFileReq {
        session_id: session_id.to_owned(),
        path: path.to_owned(),
    };
    let data = match outputs::local_bytes(host, &req).await? {
        Some(data) => data,
        None => call_json(host, services::EXEC, "read_container_file", &req).await?,
    };
    let image = crate::images::file_image(name, mime, data)?;
    Ok(InvokeToolRes {
        ok: true,
        summary: format!("Read image {path} ({mime}, {} bytes)", image.size_bytes),
        output: String::new(),
        file_path: Some(path.to_owned()),
        additions: 0,
        deletions: 0,
        backend_used: None,
        exit_code: None,
        images: vec![image],
        pending: None,
    })
}

fn read_result(path: &str, response: LocalFsReadRes) -> InvokeToolRes {
    let lines = response.content.lines().count();
    InvokeToolRes {
        ok: true,
        summary: format!("Read {lines} of {} lines from {path}", response.total_lines),
        output: response.content,
        file_path: Some(path.to_owned()),
        additions: 0,
        deletions: 0,
        backend_used: None,
        exit_code: None,
        images: Vec::new(),
        pending: None,
    }
}

fn require_unconditional(hash: Option<&str>, absent: bool) -> Result<(), HostError> {
    if hash.is_some() || absent {
        return Err(HostError::new(
            "workspace_conflict",
            "This workspace cannot enforce file preconditions",
        ));
    }
    Ok(())
}

async fn write_file_tool<H: Host>(
    host: &H,
    request: &InvokeToolReq,
) -> Result<InvokeToolRes, HostError> {
    let args: WriteArgs = decode_args(&request.arguments)?;
    if let Some(project) = project_info(host, &request.session_id).await {
        let previous = read_local_optional(host, &project.root_path, &args.path).await;
        let local = nacho_contracts::projects::LocalFsMutation {
            expected_sha256: args.expected_sha256.clone(),
            expected_absent: args.expected_absent,
            file: LocalFsWriteReq {
                root: project.root_path,
                path: args.path.clone(),
                content: args.content.clone(),
            },
        };
        match call_json::<_, _, Value>(host, services::FS_LOCAL, "write", &local).await {
            Ok(_) => {
                let (additions, deletions) = diff_counts(&previous, &args.content);
                return Ok(write_result(
                    &args.path,
                    args.content.len(),
                    additions,
                    deletions,
                ));
            }
            Err(error) if service_unavailable(&error, services::FS_LOCAL) => {}
            Err(error) => return Err(error),
        }
    }
    require_unconditional(args.expected_sha256.as_deref(), args.expected_absent)?;
    let exec = ExecWorkspaceReq {
        session_id: request.session_id.clone(),
        op: "write_file".to_owned(),
        path: Some(args.path.clone()),
        content: Some(args.content.clone()),
        ..ExecWorkspaceReq::default()
    };
    if let Some(response) = exec_workspace(host, &exec).await? {
        return Ok(write_result(
            &args.path,
            args.content.len(),
            response.additions,
            response.deletions,
        ));
    }
    let previous = read_workspace(host, &request.session_id, &args.path)
        .await
        .unwrap_or_default();
    let (additions, deletions) = diff_counts(&previous, &args.content);
    let workspace = WriteFileReq {
        session_id: request.session_id.clone(),
        path: args.path.clone(),
        content: args.content.clone(),
    };
    call_void(host, services::WORKSPACE, "write_file", &workspace).await?;
    Ok(write_result(
        &args.path,
        args.content.len(),
        additions,
        deletions,
    ))
}

async fn read_local_optional<H: Host>(host: &H, root: &str, path: &str) -> String {
    let local = LocalFsReadReq {
        root: root.to_owned(),
        path: path.to_owned(),
        start_line: None,
        end_line: None,
        full: false,
    };
    call_json::<_, _, LocalFsReadRes>(host, services::FS_LOCAL, "read", &local)
        .await
        .map_or_else(|_| String::new(), |res| res.content)
}

fn write_result(path: &str, bytes: usize, additions: u32, deletions: u32) -> InvokeToolRes {
    InvokeToolRes {
        ok: true,
        summary: format!("Wrote {bytes} bytes to {path}"),
        output: String::new(),
        file_path: Some(path.to_owned()),
        additions,
        deletions,
        backend_used: None,
        exit_code: None,
        images: Vec::new(),
        pending: None,
    }
}

async fn edit_file_tool<H: Host>(
    host: &H,
    request: &InvokeToolReq,
) -> Result<InvokeToolRes, HostError> {
    let args: EditArgs = decode_args(&request.arguments)?;
    if args.old_text.is_empty() {
        return Err(HostError::new(
            "invalid_arguments",
            "old_text must not be empty",
        ));
    }
    if let Some(project) = project_info(host, &request.session_id).await {
        let local = nacho_contracts::projects::LocalFsMutation {
            expected_sha256: args.expected_sha256.clone(),
            expected_absent: args.expected_absent,
            file: LocalFsEditReq {
                root: project.root_path,
                path: args.path.clone(),
                old_text: args.old_text.clone(),
                new_text: args.new_text.clone(),
            },
        };
        match call_json::<_, _, Value>(host, services::FS_LOCAL, "edit", &local).await {
            Ok(_) => {
                let (additions, deletions) = diff_counts(&args.old_text, &args.new_text);
                return Ok(edit_result(&args.path, additions, deletions));
            }
            Err(error) if service_unavailable(&error, services::FS_LOCAL) => {}
            Err(error) => return Err(error),
        }
    }
    require_unconditional(args.expected_sha256.as_deref(), args.expected_absent)?;
    let exec = ExecWorkspaceReq {
        session_id: request.session_id.clone(),
        op: "edit_file".to_owned(),
        path: Some(args.path.clone()),
        old_text: Some(args.old_text.clone()),
        new_text: Some(args.new_text.clone()),
        ..ExecWorkspaceReq::default()
    };
    if let Some(response) = exec_workspace(host, &exec).await? {
        return Ok(edit_result(
            &args.path,
            response.additions,
            response.deletions,
        ));
    }
    let current = read_workspace(host, &request.session_id, &args.path).await?;
    let updated = apply_edit(&current, &args.old_text, &args.new_text)?;
    let (additions, deletions) = diff_counts(&args.old_text, &args.new_text);
    let workspace = WriteFileReq {
        session_id: request.session_id.clone(),
        path: args.path.clone(),
        content: updated,
    };
    call_void(host, services::WORKSPACE, "write_file", &workspace).await?;
    Ok(edit_result(&args.path, additions, deletions))
}

fn apply_edit(content: &str, old_text: &str, new_text: &str) -> Result<String, HostError> {
    if !content.contains(old_text) {
        return Err(HostError::new(
            "old_text_not_found",
            "old_text was not found in the file",
        ));
    }
    Ok(content.replacen(old_text, new_text, 1))
}

fn edit_result(path: &str, additions: u32, deletions: u32) -> InvokeToolRes {
    InvokeToolRes {
        ok: true,
        summary: format!("Edited {path} (+{additions} -{deletions})"),
        output: format!("additions: {additions}, deletions: {deletions}"),
        file_path: Some(path.to_owned()),
        additions,
        deletions,
        backend_used: None,
        exit_code: None,
        images: Vec::new(),
        pending: None,
    }
}

async fn read_workspace<H: Host>(
    host: &H,
    session_id: &str,
    path: &str,
) -> Result<String, HostError> {
    let request = ReadFileReq {
        session_id: session_id.to_owned(),
        path: path.to_owned(),
    };
    let response: ReadFileRes = call_json(host, services::WORKSPACE, "read_file", &request).await?;
    response.content.ok_or_else(|| not_found(path))
}

async fn run_command_tool<H: Host>(
    host: &H,
    request: &InvokeToolReq,
) -> Result<InvokeToolRes, HostError> {
    let args: RunArgs = decode_args(&request.arguments)?;
    if let Some(project) = project_info(host, &request.session_id).await {
        let local = ShellRunReq {
            cwd: project.root_path,
            command: args.command.clone(),
            timeout_ms: args.timeout_ms,
            session_id: Some(request.session_id.clone()),
            stdin: None,
        };
        match call_json::<_, _, ShellRunRes>(host, services::SHELL_LOCAL, "run", &local).await {
            Ok(response) => return Ok(command_result(&response, args.description.as_deref())),
            Err(error) if service_unavailable(&error, services::SHELL_LOCAL) => {}
            Err(error) => return Err(error),
        }
    }
    let code = CodeModeRunReq {
        session_id: request.session_id.clone(),
        code: args.command,
        language: "shell".to_owned(),
        backend: parse_backend(args.backend.as_deref()),
        compute_tier: parse_compute_tier(args.compute_tier.as_deref()),
        timeout_ms: args.timeout_ms,
        logical_session_id: Some(request.session_id.clone()),
        invocation: request.invocation.clone(),
    };
    let response: CodeModeRunRes = match call_json(host, services::CODEMODE, "run", &code).await {
        Ok(response) => response,
        Err(error) if error.message.contains("SANDBOX_CONTAINER") => {
            return Err(HostError::new(
                "shell_unavailable",
                "Container compute is not configured on this cloud runtime. Use isolate commands, code_exec, or switch this thread to This machine.",
            ));
        }
        Err(error) => return Err(error),
    };
    Ok(code_result(&response, args.description.as_deref()))
}

fn command_result(response: &ShellRunRes, description: Option<&str>) -> InvokeToolRes {
    let summary = description
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map_or_else(
            || format!("Command exited with code {}", response.exit_code),
            str::to_owned,
        );
    InvokeToolRes {
        ok: response.exit_code == 0,
        summary,
        output: combine_output(&response.stdout, &response.stderr),
        file_path: None,
        additions: 0,
        deletions: 0,
        backend_used: Some("local".to_owned()),
        exit_code: Some(response.exit_code),
        images: Vec::new(),
        pending: None,
    }
}

async fn code_exec_tool<H: Host>(
    host: &H,
    request: &InvokeToolReq,
) -> Result<InvokeToolRes, HostError> {
    let args: CodeArgs = decode_args(&request.arguments)?;
    let code = CodeModeRunReq {
        session_id: request.session_id.clone(),
        code: args.code,
        language: args.language.unwrap_or_else(|| "nacho-script".to_owned()),
        backend: parse_backend(args.backend.as_deref()),
        compute_tier: parse_compute_tier(args.compute_tier.as_deref()),
        timeout_ms: args.timeout_ms,
        logical_session_id: Some(request.session_id.clone()),
        invocation: request.invocation.clone(),
    };
    let mut input = json!(code);
    if let Some(guard) = request.arguments.get("_run_guard") {
        input["bindings"] = json!({"guard":guard});
    }
    let response: CodeModeRunRes = call_json(host, services::CODEMODE, "run", &input).await?;
    Ok(code_result(&response, args.description.as_deref()))
}

fn code_result(response: &CodeModeRunRes, description: Option<&str>) -> InvokeToolRes {
    let summary = description
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map_or_else(
            || format!("Code exited with code {}", response.exit_code),
            str::to_owned,
        );
    InvokeToolRes {
        ok: response.exit_code == 0 && response.pending.is_none(),
        summary,
        output: combine_output(&response.stdout, &response.stderr),
        file_path: None,
        additions: 0,
        deletions: 0,
        backend_used: (!response.backend_used.is_empty()).then(|| response.backend_used.clone()),
        exit_code: Some(response.exit_code),
        images: Vec::new(),
        pending: response.pending.clone(),
    }
}

fn combine_output(stdout: &str, stderr: &str) -> String {
    match (stdout.is_empty(), stderr.is_empty()) {
        (_, true) => stdout.to_owned(),
        (true, false) => stderr.to_owned(),
        (false, false) => format!("{stdout}\n{stderr}"),
    }
}

async fn external_tool<H: Host>(
    host: &H,
    request: &InvokeToolReq,
) -> Result<InvokeToolRes, HostError> {
    let tools = store::list_tools(host).await;
    let Some(tool) = tools
        .into_iter()
        .find(|tool| tool.def.name == request.tool_name)
    else {
        return Err(HostError::new(
            "unknown_tool",
            format!("tool {} is not registered", request.tool_name),
        ));
    };
    if !crate::api::permission_allowed(host, &request.session_id, tool.required_permission.as_ref())
        .await
    {
        return Err(HostError::new(
            "permission_denied",
            format!("Permission denied for {}", request.tool_name),
        ));
    }
    let input = json!({
        "session_id": request.session_id,
        "tool_name": request.tool_name,
        "arguments": request.arguments,
        "invocation": request.invocation
    });
    let value = host.call(&tool.service, "invoke_tool", input).await?;
    match serde_json::from_value::<InvokeToolRes>(value.clone()) {
        Ok(response) => {
            let images = validate_tool_images(&response.images)?;
            Ok(InvokeToolRes { images, ..response })
        }
        Err(_) => {
            if value.get("images").is_some() {
                return Err(HostError::new(
                    "invalid_tool_images",
                    "tool result images are malformed",
                ));
            }
            Ok(InvokeToolRes {
                ok: true,
                summary: format!("{} completed", request.tool_name),
                output: value.to_string(),
                file_path: None,
                additions: 0,
                deletions: 0,
                backend_used: None,
                exit_code: None,
                images: Vec::new(),
                pending: None,
            })
        }
    }
}

pub(crate) fn failure(message: impl Into<String>) -> InvokeToolRes {
    InvokeToolRes {
        ok: false,
        summary: "tool failed".to_owned(),
        output: message.into(),
        file_path: None,
        additions: 0,
        deletions: 0,
        backend_used: None,
        exit_code: None,
        images: Vec::new(),
        pending: None,
    }
}

fn not_found(path: &str) -> HostError {
    HostError::new("file_not_found", format!("file not found: {path}"))
}
