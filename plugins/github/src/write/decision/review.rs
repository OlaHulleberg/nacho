use nacho_contracts::decision::DecisionFact;

use crate::write::push::PushTarget;
use crate::write::{WriteOp, WriteRequest, truncate_text};

const PREVIEW_CHARS: usize = 240;
const MAX_COMMIT_PATHS: usize = 8;

pub(super) fn facts(request: &WriteRequest) -> Vec<DecisionFact> {
    let mut fields = operation(&request.op);
    fields.retain(|field| !field.value.is_empty());
    fields.push(fact("Account", &request.account));
    fields
}

fn operation(op: &WriteOp) -> Vec<DecisionFact> {
    match op {
        WriteOp::Listener { owner, repo, plan } => listener_facts(owner, repo, plan),
        WriteOp::CreateRepo(args) => vec![
            fact(
                "Visibility",
                if args.private { "Private" } else { "Public" },
            ),
            fact(
                "Description",
                truncate_text(args.description.as_deref().unwrap_or_default(), 160),
            ),
        ],
        WriteOp::CreateBranch { args, base_sha } => {
            vec![revision("From", &args.from_branch, base_sha)]
        }
        WriteOp::PutFile { args, existing_sha } => file_change(args, existing_sha.as_deref()),
        WriteOp::CommitFiles(args) => commit(args),
        WriteOp::CreatePr {
            args,
            head_sha,
            base_sha,
        } => {
            let mut fields = vec![
                fact(
                    if args.draft { "Draft title" } else { "Title" },
                    truncate_text(&args.title, 120),
                ),
                revision("From", &args.head, head_sha),
                revision("Into", &args.base, base_sha),
            ];
            fields.push(fact(
                "Body",
                truncate_text(args.body.as_deref().unwrap_or_default(), PREVIEW_CHARS),
            ));
            fields
        }
        WriteOp::MergePr { args, head_sha } => {
            vec![fact("Method", &args.method), fact("Head", head_sha)]
        }
        WriteOp::CreateIssue(args) => vec![
            fact("Title", truncate_text(&args.title, 120)),
            fact(
                "Body",
                truncate_text(args.body.as_deref().unwrap_or_default(), PREVIEW_CHARS),
            ),
            fact("Labels", args.labels.join(", ")),
        ],
        WriteOp::CommentIssue(args) => {
            vec![fact("Comment", truncate_text(&args.body, PREVIEW_CHARS))]
        }
        WriteOp::PushBranch(spec) => push_facts(spec),
    }
}

fn listener_facts(owner: &str, repo: &str, plan: &serde_json::Value) -> Vec<DecisionFact> {
    let field = |key: &str| truncate_text(plan["config"][key].as_str().unwrap_or_default(), PREVIEW_CHARS);
    vec![
        fact("Repository", format!("{owner}/{repo}")),
        fact("Listener", field("name")),
        fact("Permission", plan["permission_mode"].as_str().unwrap_or_default()),
        fact("Prompt", field("prompt")),
        fact("Code", plan["config"]["code"].as_str().unwrap_or_default()),
    ]
}

fn revision(label: &str, name: &str, sha: &str) -> DecisionFact {
    let short: String = sha.chars().take(12).collect();
    fact(label, format!("{name}  ·  {short}"))
}

fn fact(label: &str, value: impl Into<String>) -> DecisionFact {
    DecisionFact {
        label: label.to_owned(),
        value: value.into(),
    }
}

pub(super) fn icon(op: &WriteOp) -> &'static str {
    match op {
        WriteOp::CreatePr { .. } => "git-pull-request",
        WriteOp::MergePr { .. } => "git-merge",
        WriteOp::PutFile { .. } | WriteOp::CommitFiles(_) => "file-pen",
        WriteOp::CreateIssue(_) | WriteOp::CommentIssue(_) => "message-square",
        WriteOp::CreateRepo(_) | WriteOp::Listener { .. } => "github",
        WriteOp::CreateBranch { .. } | WriteOp::PushBranch(_) => "git-branch",
    }
}

fn file_change(args: &crate::ops::PutFileArgs, existing: Option<&str>) -> Vec<DecisionFact> {
    let mut fields = vec![
        fact("Branch", args.branch.as_deref().unwrap_or("Default branch")),
        fact("Size", format!("{} bytes", args.content.len())),
        fact("Preview", truncate_text(&args.content, PREVIEW_CHARS)),
        fact("Commit", truncate_text(&args.message, 120)),
    ];
    if let Some(sha) = existing {
        fields.push(fact("Replaces", sha));
    }
    fields
}

fn commit(args: &crate::commit::CommitFilesArgs) -> Vec<DecisionFact> {
    let updated = args.files.len();
    let deleted = args.deleted_paths.len();
    vec![
        fact("Commit", truncate_text(&args.message, 120)),
        fact("Parent", &args.parent_sha),
        fact(
            "Changes",
            format!("{updated} added or updated · {deleted} deleted"),
        ),
        fact("Paths", changed_paths(args)),
    ]
}

fn changed_paths(args: &crate::commit::CommitFilesArgs) -> String {
    let mut parts: Vec<String> = args
        .files
        .iter()
        .take(MAX_COMMIT_PATHS)
        .map(|file| format!("{} ({} bytes)", file.path, file.content.len()))
        .collect();
    let remaining = MAX_COMMIT_PATHS.saturating_sub(parts.len());
    parts.extend(
        args.deleted_paths
            .iter()
            .take(remaining)
            .map(|path| format!("{path} (deleted)")),
    );
    let total = args.files.len().saturating_add(args.deleted_paths.len());
    if total > parts.len() {
        parts.push(format!("+{} more", total - parts.len()));
    }
    truncate_text(&parts.join(", "), PREVIEW_CHARS)
}

pub(super) fn inbox_label(op: &WriteOp) -> String {
    match op {
        WriteOp::Listener { repo, .. } => format!("Manage webhook on {repo}"),
        WriteOp::CreateRepo(args) => format!("Create {}", args.name),
        WriteOp::CreateBranch { args, .. } => format!("Create branch {}", args.branch),
        WriteOp::PutFile { args, existing_sha } => {
            let verb = if existing_sha.is_some() {
                "Update"
            } else {
                "Create"
            };
            format!("{verb} {}", args.path)
        }
        WriteOp::CommitFiles(args) => format!("Commit to {}", args.branch),
        WriteOp::CreatePr { .. } => "Open pull request".to_owned(),
        WriteOp::MergePr { args, .. } => format!("Merge pull request #{}", args.number),
        WriteOp::CreateIssue(_) => "Create issue".to_owned(),
        WriteOp::CommentIssue(args) => format!("Comment on #{}", args.number),
        WriteOp::PushBranch(spec) => {
            if spec.is_delete() {
                format!("Delete {}", spec.full_ref())
            } else {
                format!("Push {}", spec.full_ref())
            }
        }
    }
}

fn push_facts(spec: &crate::write::push::PushSpec) -> Vec<DecisionFact> {
    let ref_name = spec.full_ref();
    let change = if spec.is_delete() {
        "Delete ref"
    } else if spec.expected_remote_sha.is_none() {
        "Create ref"
    } else if ref_name.starts_with("refs/heads/") {
        "Fast-forward update"
    } else {
        "Update ref"
    };
    let mut fields = vec![
        fact("Ref", &ref_name),
        fact("Source", &spec.source_sha),
        fact(
            "Remote",
            spec.expected_remote_sha.as_deref().unwrap_or("New ref"),
        ),
        fact(
            "Destination",
            format!("{}/{} {ref_name}", spec.owner, spec.repo),
        ),
        fact("Change", change),
    ];
    match &spec.target {
        PushTarget::Local { root, .. } => {
            fields.push(fact("Project", truncate_text(root, 160)));
        }
        PushTarget::Cloud(cloud) => {
            fields.push(fact(
                "Workspace",
                truncate_text(&cloud.workspace_session_id, 80),
            ));
            if cloud.root_session_id != cloud.workspace_session_id {
                fields.push(fact("Thread", truncate_text(&cloud.root_session_id, 80)));
            }
        }
    }
    fields
}
