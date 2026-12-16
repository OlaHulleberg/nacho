use nacho_contracts::projects::{
    AgentShellPolicy, BlockedShellProgram, ClearAgentShellPolicyReq,
};
use nacho_contracts::services;

use crate::host::{Host, call_void};
use crate::manifest::ID;
use crate::store;

pub(crate) async fn sync<H: Host>(host: &H) {
    let policy = policy(host).await;
    let _ = call_void(host, services::SHELL_LOCAL, "set_shell_policy", &policy).await;
}

pub(crate) async fn clear<H: Host>(host: &H) {
    let req = ClearAgentShellPolicyReq {
        plugin_id: ID.to_owned(),
    };
    let _ = call_void(host, services::SHELL_LOCAL, "clear_shell_policy", &req).await;
}

async fn policy<H: Host>(host: &H) -> AgentShellPolicy {
    let mut hosts = vec!["github.com".to_owned()];
    if let Ok(Some(cfg)) = store::load_config(host).await
        && let Some(base) = cfg.api_base.as_deref().filter(|base| !base.trim().is_empty())
        && let Some(host) = crate::client::extract_url_host(base)
        && host != "api.github.com"
        && !hosts.contains(&host)
    {
        hosts.push(host);
    }
    AgentShellPolicy {
        plugin_id: ID.to_owned(),
        env_remove: vec!["GH_TOKEN".to_owned(), "GITHUB_TOKEN".to_owned()],
        isolated_env_dirs: vec!["GH_CONFIG_DIR".to_owned()],
        blocked_programs: vec![
            BlockedShellProgram {
                program: "git".to_owned(),
                allow_first_args: Vec::new(),
                blocked_subcommands: vec!["push".to_owned()],
                target_hosts: hosts,
                message: "Direct git push to GitHub is disabled in agent shells. Use the github_push tool so Nacho can push the exact commit.".to_owned(),
            },
            BlockedShellProgram {
                program: "gh".to_owned(),
                allow_first_args: vec![
                    "--version".to_owned(),
                    "-v".to_owned(),
                    "--help".to_owned(),
                    "-h".to_owned(),
                ],
                blocked_subcommands: Vec::new(),
                target_hosts: Vec::new(),
                message: "Direct gh commands are disabled in agent shells. Use Nacho GitHub tools (github_push, github_create_pr, github_create_issue, github_comment_issue, github_merge_pr).".to_owned(),
            },
        ],
    }
}
