use nacho_contracts::llm::ToolDef;
use nacho_contracts::services;
use nacho_contracts::tools::{InvokeToolReq, InvokeToolRes, RegisterToolReq};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_void, decode};
use crate::manifest::ID;
use crate::ops;
use crate::write;

pub(crate) async fn register_tools<H: Host>(host: &H) {
    for def in tool_defs() {
        let req = RegisterToolReq {
            plugin_id: ID.to_owned(),
            service: services::GITHUB.to_owned(),
            def,
        };
        let _ = call_void(host, services::TOOLS, "register_tool", &req).await;
    }
}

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

pub(crate) fn tool_defs() -> Vec<ToolDef> {
    let mut defs = repo_defs();
    defs.extend(pr_defs());
    defs.extend(issue_defs());
    defs.push(push_def());
    defs
}

fn repo_defs() -> Vec<ToolDef> {
    vec![
        def("github_whoami", "Check the authenticated GitHub user or GitHub App status.", json!({"type": "object", "properties": {}})),
        def("github_create_repo", "Create a new GitHub repository (private by default). Follows GitHub write policy.", json!({
            "type": "object",
            "properties": {
                "name": {"type": "string"},
                "description": {"type": "string"},
                "private": {"type": "boolean"},
                "auto_init": {"type": "boolean"}
            },
            "required": ["name"]
        })),
        def("github_create_branch", "Create a new git branch on GitHub from a base branch. Follows GitHub write policy.", json!({
            "type": "object",
            "properties": {
                "owner": {"type": "string"},
                "repo": {"type": "string"},
                "branch": {"type": "string"},
                "from_branch": {"type": "string"}
            },
            "required": ["owner", "repo", "branch"]
        })),
        def("github_get_file", "Read a file from a GitHub repository via the Contents API.", json!({
            "type": "object",
            "properties": {
                "owner": {"type": "string"},
                "repo": {"type": "string"},
                "path": {"type": "string"},
                "ref_name": {"type": "string"}
            },
            "required": ["owner", "repo", "path"]
        })),
        def("github_put_file", "Create or update a file on a GitHub repository branch. Follows GitHub write policy.", json!({
            "type": "object",
            "properties": {
                "owner": {"type": "string"},
                "repo": {"type": "string"},
                "path": {"type": "string"},
                "content": {"type": "string"},
                "message": {"type": "string"},
                "branch": {"type": "string"}
            },
            "required": ["owner", "repo", "path", "content", "message"]
        })),
        commit_files_def(),
    ]
}

fn commit_files_def() -> ToolDef {
    def(
        "github_commit_files",
        "Commit file additions, updates, or deletions atomically on top of parent_sha via the Git Data API. Follows GitHub write policy. When create_branch is false (default), verifies the branch tip matches parent_sha upfront and updates with force: false. Omitting mode writes 100644 even over an executable or symlink; pass the desired mode explicitly. Caps apply to decoded content (10 MiB per file, 16 MiB batch, 200 entries).",
        json!({
            "type": "object",
            "properties": {
                "owner": {"type": "string"},
                "repo": {"type": "string"},
                "branch": {"type": "string"},
                "parent_sha": {"type": "string"},
                "message": {"type": "string"},
                "files": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "path": {"type": "string"},
                            "content": {"type": "string"},
                            "encoding": {"type": "string", "enum": ["utf-8", "base64"]},
                            "mode": {"type": "string", "enum": ["100644", "100755", "120000"]}
                        },
                        "required": ["path", "content"]
                    }
                },
                "deleted_paths": {"type": "array", "items": {"type": "string"}},
                "create_branch": {"type": "boolean"}
            },
            "required": ["owner", "repo", "branch", "parent_sha", "message"]
        }),
    )
}

fn push_def() -> ToolDef {
    def(
        "github_push",
        "Push the current project branch from local commits to its GitHub remote using your local Git credentials and helpers. Follows GitHub write policy, pins the exact commit with an explicit lease, and confirms the pushed commit.",
        json!({
            "type": "object",
            "properties": {
                "branch": {"type": "string"}
            }
        }),
    )
}

fn pr_defs() -> Vec<ToolDef> {
    vec![
        def("github_create_pr", "Open a GitHub Pull Request. Follows GitHub write policy.", json!({
            "type": "object",
            "properties": {
                "owner": {"type": "string"},
                "repo": {"type": "string"},
                "title": {"type": "string"},
                "head": {"type": "string"},
                "base": {"type": "string"},
                "body": {"type": "string"},
                "draft": {"type": "boolean"}
            },
            "required": ["owner", "repo", "title", "head"]
        })),
        def("github_list_prs", "List GitHub Pull Requests for a repository.", json!({
            "type": "object",
            "properties": {
                "owner": {"type": "string"},
                "repo": {"type": "string"},
                "state": {"type": "string", "enum": ["open", "closed", "all"]},
                "page": {"type": "integer"},
                "per_page": {"type": "integer"}
            },
            "required": ["owner", "repo"]
        })),
        def("github_read_pr", "Read details and check runs for a GitHub Pull Request.", json!({
            "type": "object",
            "properties": {
                "owner": {"type": "string"},
                "repo": {"type": "string"},
                "number": {"type": "integer"}
            },
            "required": ["owner", "repo", "number"]
        })),
        def("github_merge_pr", "Merge a GitHub Pull Request (squash, merge, or rebase). Follows GitHub write policy and pins the head commit.", json!({
            "type": "object",
            "properties": {
                "owner": {"type": "string"},
                "repo": {"type": "string"},
                "number": {"type": "integer"},
                "method": {"type": "string", "enum": ["squash", "merge", "rebase"]}
            },
            "required": ["owner", "repo", "number"]
        })),
    ]
}

fn issue_defs() -> Vec<ToolDef> {
    vec![
        def("github_create_issue", "Create a new GitHub issue. Follows GitHub write policy.", json!({
            "type": "object",
            "properties": {
                "owner": {"type": "string"},
                "repo": {"type": "string"},
                "title": {"type": "string"},
                "body": {"type": "string"},
                "labels": {"type": "array", "items": {"type": "string"}}
            },
            "required": ["owner", "repo", "title"]
        })),
        def("github_list_issues", "List GitHub issues for a repository.", json!({
            "type": "object",
            "properties": {
                "owner": {"type": "string"},
                "repo": {"type": "string"},
                "state": {"type": "string", "enum": ["open", "closed", "all"]},
                "page": {"type": "integer"},
                "per_page": {"type": "integer"}
            },
            "required": ["owner", "repo"]
        })),
        def("github_read_issue", "Read details of a GitHub issue.", json!({
            "type": "object",
            "properties": {
                "owner": {"type": "string"},
                "repo": {"type": "string"},
                "number": {"type": "integer"}
            },
            "required": ["owner", "repo", "number"]
        })),
        def("github_comment_issue", "Post a comment on a GitHub issue or pull request. Follows GitHub write policy.", json!({
            "type": "object",
            "properties": {
                "owner": {"type": "string"},
                "repo": {"type": "string"},
                "number": {"type": "integer"},
                "body": {"type": "string"}
            },
            "required": ["owner", "repo", "number", "body"]
        })),
    ]
}

fn def(name: &str, description: &str, parameters: Value) -> ToolDef {
    ToolDef {
        name: name.to_owned(),
        description: description.to_owned(),
        parameters,
    }
}
