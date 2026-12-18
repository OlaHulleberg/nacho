use nacho_contracts::services;
use nacho_contracts::tools::{InvokeToolReq, InvokeToolRes};
use serde_json::json;

use crate::host::{Host, HostError, decode};
use crate::manifest::ID;
use crate::ops;
use crate::write;

pub(crate) async fn unregister_tools<H: Host>(host: &H) {
    let _ = host
        .call(
            services::TOOLS,
            "unregister_plugin",
            json!({ "plugin_id": ID }),
        )
        .await;
}

pub(crate) async fn invoke_tool<H: Host>(
    host: &H,
    request: InvokeToolReq,
) -> Result<InvokeToolRes, HostError> {
    match request.tool_name.as_str() {
        "github_whoami" => {
            let status = ops::whoami(host).await?;
            let who = status.account.as_deref().unwrap_or("connected");
            Ok(ok_json(format!("GitHub authenticated as {who}"), &status))
        }
        "github_get_file" | "github_list_prs" | "github_read_pr" | "github_list_issues"
        | "github_read_issue" => invoke_read_tool(host, request).await,
        "github_create_repo"
        | "github_create_branch"
        | "github_put_file"
        | "github_commit_files"
        | "github_create_pr"
        | "github_merge_pr"
        | "github_create_issue"
        | "github_comment_issue"
        | "github_push" => {
            let session_id = request.session_id;
            let tool_name = request.tool_name;
            write::submit_tool(
                host,
                &session_id,
                &tool_name,
                request.invocation,
                request.arguments,
            )
            .await
        }
        other => Err(HostError::new(
            "unknown_tool",
            format!("github plugin does not provide tool {other}"),
        )),
    }
}

async fn invoke_read_tool<H: Host>(
    host: &H,
    request: InvokeToolReq,
) -> Result<InvokeToolRes, HostError> {
    match request.tool_name.as_str() {
        "github_get_file" => {
            let res = ops::get_file(host, decode(request.arguments)?).await?;
            let path = res["path"].as_str().unwrap_or("file");
            Ok(ok_json(format!("Read {path} from GitHub"), &res))
        }
        "github_list_prs" => {
            let res = ops::list_prs(host, decode(request.arguments)?).await?;
            let count = res["pull_requests"].as_array().map_or(0, Vec::len);
            Ok(ok_json(format!("Listed {count} pull requests"), &res))
        }
        "github_read_pr" => {
            let res = ops::read_pr(host, decode(request.arguments)?).await?;
            let num = res["number"].as_u64().unwrap_or(0);
            Ok(ok_json(format!("Read PR #{num}"), &res))
        }
        "github_list_issues" => {
            let res = ops::list_issues(host, decode(request.arguments)?).await?;
            let count = res["issues"].as_array().map_or(0, Vec::len);
            Ok(ok_json(format!("Listed {count} issues"), &res))
        }
        _ => {
            let res = ops::read_issue(host, decode(request.arguments)?).await?;
            let num = res["number"].as_u64().unwrap_or(0);
            Ok(ok_json(format!("Read issue #{num}"), &res))
        }
    }
}

fn ok_json<T: serde::Serialize>(summary: String, value: &T) -> InvokeToolRes {
    let output = serde_json::to_string_pretty(value).unwrap_or_default();
    InvokeToolRes {
        ok: true,
        summary,
        output,
        file_path: None,
        additions: 0,
        deletions: 0,
        backend_used: None,
        exit_code: None,
        images: Vec::new(),
        pending: None,
    }
}
