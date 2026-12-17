use nacho_contracts::decision::DecisionFact;

use crate::write::{WriteOp, WriteRequest, truncate_text};

pub(super) fn facts(request: &WriteRequest) -> Vec<DecisionFact> {
    let mut fields = operation(&request.op);
    fields.retain(|field| !field.value.is_empty());
    fields.push(fact("Account", &request.account));
    fields
}

fn operation(op: &WriteOp) -> Vec<DecisionFact> {
    match op {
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
        } => vec![
            fact(
                if args.draft { "Draft title" } else { "Title" },
                truncate_text(&args.title, 120),
            ),
            revision("From", &args.head, head_sha),
            revision("Into", &args.base, base_sha),
        ],
        WriteOp::MergePr { args, head_sha } => {
            vec![fact("Method", &args.method), fact("Head", head_sha)]
        }
        WriteOp::CreateIssue(args) => vec![
            fact("Title", truncate_text(&args.title, 120)),
            fact("Labels", args.labels.join(", ")),
        ],
        WriteOp::CommentIssue(args) => vec![fact("Comment", truncate_text(&args.body, 180))],
        WriteOp::PushBranch(spec) => vec![
            fact("Commit", &spec.source_sha),
            fact(
                "Remote",
                spec.expected_remote_sha.as_deref().unwrap_or("New branch"),
            ),
        ],
    }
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
        WriteOp::CreateRepo(_) => "github",
        WriteOp::CreateBranch { .. } | WriteOp::PushBranch(_) => "git-branch",
    }
}

fn file_change(args: &crate::ops::PutFileArgs, existing: Option<&str>) -> Vec<DecisionFact> {
    let mut fields = vec![
        fact("Branch", args.branch.as_deref().unwrap_or("Default branch")),
        fact("Size", format!("{} bytes", args.content.len())),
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
    ]
}

pub(super) fn inbox_label(op: &WriteOp) -> String {
    match op {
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
        WriteOp::PushBranch(spec) => format!("Push {}", spec.branch),
    }
}
