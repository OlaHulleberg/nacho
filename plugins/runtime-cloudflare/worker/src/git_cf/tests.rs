#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use nacho_contracts::github::NACHO_COAUTHOR_TRAILER;
use nacho_contracts::workspace_git::WorkspaceGitProofCommit;
use serde_json::json;

use super::binding::{UpsertBinding, parse_origin};
use super::db::Db;
use super::grants::{
    GitScopes, PendingInvocation, RedeemTarget, capability_digest, constant_time_equal,
    valid_capability_shape, valid_handle_shape,
};
use super::permits::{ClaimTuple, NewPermit, PERMIT_CLAIM_WINDOW_MS};

fn memory() -> Db {
    let db = Db::memory().unwrap();
    db.initialize().unwrap();
    db
}

fn bind(db: &Db, session: &str, origin: &str, now: i64) -> u64 {
    db.upsert_binding(UpsertBinding {
        session_id: session,
        workspace_session_id: session,
        project_id: "project",
        origin,
        repo_id: Some(42),
        now,
    })
    .unwrap()
    .0
    .binding_generation
}

fn mint(
    db: &Db,
    session: &str,
    kind: &str,
    deadline: Option<u64>,
    now: i64,
) -> (String, String, String) {
    let binding = db.load_binding(session).unwrap().unwrap();
    let (handle, _invocation) = db
        .create_pending_invocation(
            PendingInvocation {
                session_id: session,
                logical_session_id: session,
                root_session_id: session,
                workspace_session_id: session,
                kind,
                turn_id: Some("turn-1"),
                call_id: Some("call-1"),
                external: false,
                scope: GitScopes {
                    read: true,
                    intent: true,
                },
                deadline_ms: deadline,
                now,
            },
            &binding,
        )
        .unwrap();
    let (row, capability) = db
        .redeem_handle(
            &handle,
            &RedeemTarget {
                provider_id: "cloudflare",
                provider_service: "service.sandbox.cloudflare",
                instance_id: "instance-1",
                instance_generation: 7,
                boot_id: Some("boot-1"),
            },
            Some(session),
            now,
        )
        .unwrap();
    (handle, capability, row.invocation_id)
}

fn permit_for<'a>(invocation_id: &'a str, old_oid: &'a str, new_oid: &'a str, now: i64) -> NewPermit<'a> {
    NewPermit {
        invocation_id,
        decision_id: None,
        write_request_id: None,
        authorization: "current_full_access",
        binding_generation: 1,
        credential_generation: 0,
        policy_revision: 0,
        owner: "octocat",
        repo: "demo",
        repo_id: Some(42),
        ref_name: "refs/heads/feature/test",
        old_oid,
        new_oid,
        proof_verdict: Some("verified"),
        now,
    }
}

#[test]
fn origin_normalization_accepts_ssh_and_https_and_rejects_unsafe_forms() {
    for (raw, expected) in [
        ("https://github.com/octocat/demo.git", "https://github.com/octocat/demo.git"),
        ("https://github.com/octocat/demo", "https://github.com/octocat/demo.git"),
        ("git@github.com:octocat/demo.git", "https://github.com/octocat/demo.git"),
        ("ssh://git@github.com/octocat/demo", "https://github.com/octocat/demo.git"),
    ] {
        let parsed = parse_origin(raw).unwrap();
        assert_eq!(parsed.canonical, expected);
        assert_eq!(parsed.owner, "octocat");
        assert_eq!(parsed.repo, "demo");
    }
    for bad in [
        "",
        "http://github.com/octocat/demo.git",
        "https://token@github.com/octocat/demo.git",
        "https://github.com:443/octocat/demo.git",
        "https://github.com.evil/octocat/demo.git",
        "https://notgithub.com/octocat/demo.git",
        "https://github.com/octocat/demo?token=1",
        "https://github.com/octocat/../secret",
        "git@evil.com:octocat/demo.git",
        "ssh://git@github.com:22/octocat/demo.git",
        "https://github.com/octocat/demo%2f..",
    ] {
        assert!(parse_origin(bad).is_err(), "{bad}");
    }
}

#[test]
fn binding_generation_bumps_on_rebind_and_account_generation() {
    let db = memory();
    assert_eq!(bind(&db, "root", "https://github.com/octocat/demo.git", 1), 1);
    let (same, bumped) = db
        .upsert_binding(UpsertBinding {
            session_id: "root",
            workspace_session_id: "root",
            project_id: "project",
            origin: "git@github.com:octocat/demo.git",
            repo_id: Some(42),
            now: 2,
        })
        .unwrap();
    assert!(!bumped);
    assert_eq!(same.binding_generation, 1);
    let (rebound, bumped) = db
        .upsert_binding(UpsertBinding {
            session_id: "root",
            workspace_session_id: "root",
            project_id: "project",
            origin: "https://github.com/octocat/other.git",
            repo_id: Some(42),
            now: 3,
        })
        .unwrap();
    assert!(bumped);
    assert_eq!(rebound.binding_generation, 2);
    let (updated, bumped) = db
        .ensure_binding_account_generation("root", 5, 9, 4)
        .unwrap();
    assert!(bumped);
    assert_eq!(updated.binding_generation, 3);
    assert_eq!(updated.credential_generation, 5);
    let (policy_only, bumped) = db
        .ensure_binding_account_generation("root", 5, 10, 5)
        .unwrap();
    assert!(!bumped);
    assert_eq!(policy_only.binding_generation, 3);
    assert_eq!(policy_only.policy_revision, 10);
}

#[test]
fn repository_identity_mismatch_requires_rebind() {
    let db = memory();
    bind(&db, "root", "https://github.com/octocat/demo.git", 1);
    let verified = db.verify_repo_identity("root", 42, "octocat/demo").unwrap();
    assert_eq!(verified.repo_id, Some(42));
    assert_eq!(
        db.verify_repo_identity("root", 99, "octocat/demo")
            .unwrap_err()
            .status,
        409
    );
    assert_eq!(
        db.verify_repo_identity("root", 42, "octocat/moved")
            .unwrap_err()
            .status,
        409
    );
}

#[test]
fn capability_is_single_audience_bound_and_expires() {
    let db = memory();
    bind(&db, "root", "https://github.com/octocat/demo.git", 1);
    let (handle, capability, invocation_id) = mint(&db, "root", "user", Some(1000), 10);
    assert!(valid_handle_shape(&handle));
    assert!(valid_capability_shape(&capability));
    assert_ne!(capability, handle);
    assert_ne!(capability_digest(&capability), capability_digest(&handle));
    assert!(constant_time_equal(&capability_digest(&capability), &capability_digest(&capability)));
    let stored = db
        .rows(
            "SELECT capability_digest FROM git_invocation WHERE invocation_id=?",
            vec![json!(invocation_id)],
        )
        .unwrap();
    assert_eq!(stored[0]["capability_digest"], capability_digest(&capability));
    let (inv, binding) = db.verify_capability(&capability, 20).unwrap();
    assert_eq!(inv.invocation_id, invocation_id);
    assert_eq!(binding.unwrap().owner, "octocat");
    assert!(inv.scope.intent);
    for rejected in [
        "ndev_0123456789abcdef",
        "ngit1_short",
        "ngit1_",
        "ngit2_0000000000000000000000000000000000000000000000000000000000000000",
    ] {
        assert_eq!(db.verify_capability(rejected, 20).unwrap_err().status, 403);
    }
    let wrong = format!("ngit1_{}", "a".repeat(64));
    assert_eq!(db.verify_capability(&wrong, 20).unwrap_err().status, 403);
    assert_eq!(db.verify_capability(&capability, 2000).unwrap_err().status, 403);
}

fn pending_invocation(db: &Db, kind: &str, intent: bool) -> (String, super::grants::InvocationRow) {
    let binding = db.load_binding("root").unwrap().unwrap();
    db.create_pending_invocation(
        PendingInvocation {
            session_id: "root",
            logical_session_id: "root",
            root_session_id: "root",
            workspace_session_id: "root",
            kind,
            turn_id: None,
            call_id: None,
            external: false,
            scope: GitScopes { read: true, intent },
            deadline_ms: Some(60_000),
            now: 1,
        },
        &binding,
    )
    .unwrap()
}

#[test]
fn provider_handle_redeems_once_and_issues_multiple_ref_permits() {
    let db = memory();
    bind(&db, "root", "https://github.com/octocat/demo.git", 1);
    let (handle, _) = pending_invocation(&db, "user", false);
    let target = RedeemTarget {
        provider_id: "cloudflare",
        provider_service: "service.sandbox.cloudflare",
        instance_id: "instance-1",
        instance_generation: 1,
        boot_id: Some("boot"),
    };
    let (_, capability) = db.redeem_handle(&handle, &target, None, 2).unwrap();
    assert_eq!(
        db.redeem_handle(&handle, &target, None, 3).unwrap_err().status,
        409
    );
    let (inv, _) = db.verify_capability(&capability, 4).unwrap();
    let issued = db
        .issue_permit(NewPermit {
            invocation_id: &inv.invocation_id,
            decision_id: None,
            write_request_id: None,
            authorization: "current_full_access",
            binding_generation: 1,
            credential_generation: 0,
            policy_revision: 0,
            owner: "octocat",
            repo: "demo",
            repo_id: Some(42),
            ref_name: "refs/heads/main",
            old_oid: "1111111111111111111111111111111111111111",
            new_oid: "2222222222222222222222222222222222222222",
            proof_verdict: Some("verified"),
            now: 10,
        })
        .unwrap();
    assert_eq!(issued.state, "issued");
    let second = db
        .issue_permit(permit_for(
            &inv.invocation_id,
            "1111111111111111111111111111111111111111",
            "3333333333333333333333333333333333333333",
            11,
        ))
        .unwrap();
    assert_eq!(second.state, "issued");
    assert_ne!(issued.permit_id, second.permit_id);
    assert!(db.close_invocation(&handle, 12).unwrap().is_some());
    assert_eq!(db.verify_capability(&capability, 13).unwrap_err().status, 403);
}

#[test]
fn permit_claim_is_exact_tuple_single_use_and_expires() {
    let db = memory();
    bind(&db, "root", "https://github.com/octocat/demo.git", 1);
    let (_, _, invocation_id) = mint(&db, "root", "user", Some(100_000), 1);
    let old_oid = "1111111111111111111111111111111111111111";
    let new_oid = "2222222222222222222222222222222222222222";
    let permit = db
        .issue_permit(NewPermit {
            decision_id: Some("decision-1"),
            write_request_id: Some("write-1"),
            authorization: "approved_once",
            ..permit_for(&invocation_id, old_oid, new_oid, 10)
        })
        .unwrap();
    reject_mismatched_claims(&db, &invocation_id, old_oid, new_oid);
    let claim = |now| ClaimTuple {
        invocation_id: &invocation_id,
        binding_generation: 1,
        credential_generation: 0,
        policy_revision: 0,
        owner: "octocat",
        repo: "demo",
        ref_name: "refs/heads/feature/test",
        old_oid,
        new_oid,
        now,
    };
    let claimed = db.claim_permit(claim(20)).unwrap();
    assert_eq!(claimed.permit_id, permit.permit_id);
    assert_eq!(claimed.state, "claimed");
    assert_eq!(db.claim_permit(claim(21)).unwrap_err().status, 403);
    let (_, _, second_invocation) = mint(&db, "root", "dispatch", Some(1_000_000), 30);
    db.issue_permit(NewPermit {
        authorization: "thread_grant",
        ..permit_for(&second_invocation, old_oid, new_oid, 40)
    })
    .unwrap();
    let expired = ClaimTuple {
        invocation_id: &second_invocation,
        ..claim(40 + PERMIT_CLAIM_WINDOW_MS as i64)
    };
    assert_eq!(db.claim_permit(expired).unwrap_err().status, 403);
}

fn reject_mismatched_claims(db: &Db, invocation_id: &str, old_oid: &str, new_oid: &str) {
    for (ref_name, old, new, generation, credential, revision) in [
        ("refs/heads/other", old_oid, new_oid, 1, 0, 0),
        ("refs/heads/feature/test", "3333333333333333333333333333333333333333", new_oid, 1, 0, 0),
        ("refs/heads/feature/test", old_oid, "4444444444444444444444444444444444444444", 1, 0, 0),
        ("refs/heads/feature/test", old_oid, new_oid, 2, 0, 0),
        ("refs/heads/feature/test", old_oid, new_oid, 1, 1, 0),
        ("refs/heads/feature/test", old_oid, new_oid, 1, 0, 1),
    ] {
        let error = db
            .claim_permit(ClaimTuple {
                invocation_id,
                binding_generation: generation,
                credential_generation: credential,
                policy_revision: revision,
                owner: "octocat",
                repo: "demo",
                ref_name,
                old_oid: old,
                new_oid: new,
                now: 20,
            })
            .unwrap_err();
        assert_eq!(error.status, 403);
    }
}

#[test]
fn scopes_deserialize_from_scope_flags_and_dot_github_repo_is_allowed() {
    #[derive(serde::Deserialize)]
    struct Wrapper {
        #[serde(flatten)]
        scope: GitScopes,
    }
    let parsed: Wrapper = serde_json::from_value(json!({
        "scope_read": false,
        "scope_intent": true
    }))
    .unwrap();
    assert!(!parsed.scope.read);
    assert!(parsed.scope.intent);
    let defaulted: Wrapper = serde_json::from_value(json!({})).unwrap();
    assert!(defaulted.scope.read);
    let parsed = parse_origin("https://github.com/octocat/.github.git").unwrap();
    assert_eq!(parsed.repo, ".github");
    assert_eq!(
        parsed.canonical,
        "https://github.com/octocat/.github.git"
    );
}

#[test]
fn proof_types_decode_and_reject_shallow_flag() {
    let value = json!({
        "new_oid": "2222222222222222222222222222222222222222",
        "old_oid": "1111111111111111111111111111111111111111",
        "commits": [{"oid":"2222222222222222222222222222222222222222","raw_commit_base64":""}],
        "shallow": true
    });
    let proof: nacho_contracts::workspace_git::WorkspaceGitProofRes =
        serde_json::from_value(value).unwrap();
    assert!(proof.shallow);
    let commit: WorkspaceGitProofCommit =
        serde_json::from_value(json!({"oid":"2222","raw_commit_base64":"eA=="})).unwrap();
    assert_eq!(commit.raw_commit_base64, "eA==");
}

fn verify_dispatch_permit(db: &Db, invocation_id: &str) {
    let accepted = db
        .issue_permit(NewPermit {
            invocation_id,
            decision_id: None,
            write_request_id: Some("request-1"),
            authorization: "current_full_access",
            binding_generation: 1,
            credential_generation: 0,
            policy_revision: 0,
            owner: "octocat",
            repo: "demo",
            repo_id: Some(42),
            ref_name: "refs/heads/main",
            old_oid: "1111111111111111111111111111111111111111",
            new_oid: "2222222222222222222222222222222222222222",
            proof_verdict: Some("verified"),
            now: 10,
        })
        .unwrap();
    let peeked = db
        .peek_claimable_permit(ClaimTuple {
            invocation_id,
            binding_generation: 1,
            credential_generation: 0,
            policy_revision: 0,
            owner: "octocat",
            repo: "demo",
            ref_name: "refs/heads/main",
            old_oid: "1111111111111111111111111111111111111111",
            new_oid: "2222222222222222222222222222222222222222",
            now: 11,
        })
        .unwrap();
    assert_eq!(peeked.permit_id, accepted.permit_id);
    assert!(db.finish_permit(&accepted.permit_id, "spent", 12).unwrap());
    assert!(!db.finish_permit(&accepted.permit_id, "failed", 13).unwrap());
    assert!(!db.finish_permit(&accepted.permit_id, "issued", 14).is_ok());
}

#[test]
fn pinned_dispatch_invocation_rejects_replaced_instance_and_finishes_once() {
    let db = memory();
    bind(&db, "root", "https://github.com/octocat/demo.git", 1);
    let (handle, row) = pending_invocation(&db, "dispatch", true);
    let pinned = RedeemTarget {
        provider_id: "cloudflare",
        provider_service: "service.sandbox.cloudflare",
        instance_id: "instance-1",
        instance_generation: 1,
        boot_id: Some("boot-1"),
    };
    db.pin_invocation_target(&row.invocation_id, &pinned)
        .unwrap();
    let replaced = RedeemTarget {
        instance_id: "instance-2",
        ..pinned
    };
    assert_eq!(
        db.redeem_handle(&handle, &replaced, None, 2)
            .unwrap_err()
            .status,
        409
    );
    let (_, capability) = db.redeem_handle(&handle, &pinned, None, 3).unwrap();
    verify_dispatch_permit(&db, &row.invocation_id);
    db.save_pending_intent(
        &row.invocation_id,
        &nacho_contracts::tools::PendingToolCall {
            request_id: "req".to_owned(),
            summary: "summary".to_owned(),
            detail: "detail".to_owned(),
        },
        15,
    )
    .unwrap();
    let pending = db.load_pending_intent(&row.invocation_id).unwrap().unwrap();
    assert_eq!(pending.request_id, "req");
    db.save_finish_result(&row.invocation_id, "{\"ok\":true}", 16)
        .unwrap();
    db.save_finish_result(&row.invocation_id, "{\"ok\":false}", 17)
        .unwrap();
    assert_eq!(
        db.load_finish_result(&row.invocation_id).unwrap(),
        Some("{\"ok\":true}".to_owned())
    );
    assert_eq!(db.find_invocation(&handle).unwrap().unwrap().invocation_id, row.invocation_id);
    assert!(db.verify_capability(&capability, 18).is_ok());
}

fn helper_env_entries(env: &std::collections::BTreeMap<String, String>) -> Vec<(String, String)> {
    let count: usize = env["GIT_CONFIG_COUNT"].parse().unwrap();
    (0..count)
        .map(|index| {
            (
                env.get(&format!("GIT_CONFIG_KEY_{index}")).unwrap().clone(),
                env.get(&format!("GIT_CONFIG_VALUE_{index}")).unwrap().clone(),
            )
        })
        .collect()
}

fn test_runtime_auth() -> nacho_contracts::github::GithubRuntimeAuthRes {
    nacho_contracts::github::GithubRuntimeAuthRes {
        connected: true,
        git_name: "Octo Cat".to_owned(),
        git_email: "octocat@users.noreply.github.com".to_owned(),
        credential_generation: 1,
        policy_revision: 2,
        git_identity_revision: 0,
        coauthor_commits: true,
    }
}

#[test]
#[allow(clippy::too_many_lines, clippy::cognitive_complexity)]
fn helper_env_defaults_all_github_urls_to_the_session_git_proxy() {
    let remote = "https://worker.example/git/v1/do/octocat/demo.git";
    let auth = test_runtime_auth();
    let env = super::helper_env::helper_env(
        Some(remote),
        "https://worker.example/git/v1/do",
        Some("https://github.com/octocat/demo.git"),
        "ngit1_test".to_owned(),
        Some(&auth),
    );
    assert_eq!(env["NACHO_GIT_PROXY_BASE"], "https://worker.example/git/v1/do");
    assert_eq!(
        env["GIT_CONFIG_SYSTEM"],
        "/tmp/nacho-git/8/gitconfig"
    );
    let entries = helper_env_entries(&env);
    let key = "url.https://worker.example/git/v1/do/.insteadOf";
    let rewrites: Vec<&str> = entries
        .iter()
        .filter(|(entry_key, _)| entry_key == key)
        .map(|(_, value)| value.as_str())
        .collect();
    assert_eq!(rewrites.len(), 4);
    assert!(rewrites.contains(&"https://github.com/"));
    assert!(rewrites.contains(&"git@github.com:"));
    assert!(entries.iter().all(|(entry_key, _)| entry_key != "credential.helper"));
    assert!(entries.contains(&("init.defaultBranch".to_owned(), "main".to_owned())));
    assert!(entries.iter().any(|(entry_key, value)| {
        entry_key == "credential.https://worker.example/git/v1/do/.helper"
            && value.contains("git_access.py credential")
    }));
}

#[test]
#[allow(clippy::cognitive_complexity)]
fn helper_env_sets_git_identity_and_capability_based_gh_auth() {
    let remote = "https://worker.example/git/v1/do/octocat/demo.git";
    let auth = test_runtime_auth();
    let env = super::helper_env::helper_env(
        Some(remote),
        "https://worker.example/git/v1/do",
        Some("https://github.com/octocat/demo.git"),
        "ngit1_test".to_owned(),
        Some(&auth),
    );
    assert_eq!(env["NACHO_GIT_REMOTE_URL"], remote);
    assert_eq!(
        env["NACHO_GIT_CANONICAL_URL"],
        "https://github.com/octocat/demo.git"
    );
    assert_eq!(env["GH_TOKEN"], "ngit1_test");
    assert!(!env.contains_key("GH_REPO"));
    assert_eq!(env["NACHO_GH_FALLBACK_REPO"], "octocat/demo");
    assert_eq!(env["GH_CONFIG_DIR"], "/tmp/nacho-gh/config");
    assert_eq!(
        env["NACHO_GH_PROXY_BASE"],
        "https://worker.example/gh/v1/do"
    );
    let entries = helper_env_entries(&env);
    assert_eq!(env["NACHO_GIT_USER_NAME"], "Octo Cat");
    assert_eq!(env["NACHO_GIT_USER_EMAIL"], "octocat@users.noreply.github.com");
    assert!(entries.iter().all(|(entry_key, _)| entry_key != "user.name"));
    assert!(entries.iter().all(|(entry_key, _)| entry_key != "user.email"));
    assert!(entries.iter().all(|(entry_key, _)| entry_key != "core.hooksPath"));
    assert_eq!(env["NACHO_GIT_COAUTHOR_TRAILER"], NACHO_COAUTHOR_TRAILER);
    let unbound = super::helper_env::helper_env(
        None,
        "https://worker.example/git/v1/do",
        None,
        "ngit1_test".to_owned(),
        None,
    );
    assert!(!unbound.contains_key("NACHO_GIT_REMOTE_URL"));
    assert!(!unbound.contains_key("GH_TOKEN"));
    assert!(!unbound.contains_key("GH_REPO"));
    assert!(!unbound.contains_key("NACHO_GH_FALLBACK_REPO"));
    let mut disabled = test_runtime_auth();
    disabled.coauthor_commits = false;
    let no_coauthor = super::helper_env::helper_env(
        Some(remote),
        "https://worker.example/git/v1/do",
        Some("https://github.com/octocat/demo.git"),
        "ngit1_test".to_owned(),
        Some(&disabled),
    );
    assert!(!no_coauthor.contains_key("NACHO_GIT_COAUTHOR_TRAILER"));
}

#[test]
fn cloud_git_helper_sets_an_explicit_intent_user_agent() {
    let source = include_str!("../../../../github/sandbox/git_access.py");
    assert!(source.contains("\"User-Agent\": \"nacho-cloud-git/1\""));
    assert!(source.contains(&format!(
        "VERSION = \"{}\"",
        super::helper_env::HELPER_VERSION
    )));
}

#[test]
#[allow(clippy::too_many_lines)]
fn unbound_invocation_redeems_capability_and_scopes_permit_to_destination() {
    let db = memory();
    let (handle, row) = db
        .create_unbound_invocation(PendingInvocation {
            session_id: "root",
            logical_session_id: "root",
            root_session_id: "root",
            workspace_session_id: "root",
            kind: "user",
            turn_id: Some("turn-1"),
            call_id: Some("call-1"),
            external: false,
            scope: GitScopes {
                read: true,
                intent: true,
            },
            deadline_ms: Some(60_000),
            now: 1,
        })
        .unwrap();
    assert_eq!(row.binding_generation, 0);
    assert_eq!(row.owner, "");
    let target = RedeemTarget {
        provider_id: "cloudflare",
        provider_service: "service.sandbox.cloudflare",
        instance_id: "instance-1",
        instance_generation: 1,
        boot_id: Some("boot"),
    };
    let (_, capability) = db.redeem_handle(&handle, &target, Some("root"), 2).unwrap();
    let (invocation, binding) = db.verify_capability(&capability, 20).unwrap();
    assert_eq!(invocation.invocation_id, row.invocation_id);
    assert!(binding.is_none());
    let old_oid = "0000000000000000000000000000000000000000";
    let new_oid = "2222222222222222222222222222222222222222";
    let permit = db
        .issue_permit(NewPermit {
            invocation_id: &row.invocation_id,
            decision_id: None,
            write_request_id: None,
            authorization: "current_full_access",
            binding_generation: 0,
            credential_generation: 1,
            policy_revision: 2,
            owner: "other",
            repo: "repo",
            repo_id: Some(99),
            ref_name: "refs/heads/main",
            old_oid,
            new_oid,
            proof_verdict: Some("verified"),
            now: 2,
        })
        .unwrap();
    assert_eq!(permit.owner, "other");
    assert_eq!(permit.repo, "repo");
    let claim = ClaimTuple {
        invocation_id: &row.invocation_id,
        binding_generation: 0,
        credential_generation: 1,
        policy_revision: 2,
        owner: "other",
        repo: "repo",
        ref_name: "refs/heads/main",
        old_oid,
        new_oid,
        now: 5,
    };
    assert_eq!(db.peek_claimable_permit(claim).unwrap().permit_id, permit.permit_id);
}

#[test]
fn thread_authorization_only_bypasses_the_approval_prompt() {
    use super::permits::check_authorization;
    use nacho_contracts::github::GithubCloudWritePolicy::{Ask, FullAccess, ReadOnly};

    assert!(check_authorization("thread_grant", Ask).is_ok());
    assert!(check_authorization("current_full_access", Ask).is_err());
    assert!(check_authorization("current_full_access", FullAccess).is_ok());
    assert!(check_authorization("unknown", FullAccess).is_err());
    for basis in ["thread_grant", "approved_once", "current_full_access"] {
        assert!(check_authorization(basis, ReadOnly).is_err());
    }
}


#[test]
fn github_cli_repo_policy_paths_decode_and_reject_encoded_traversal() {
    use super::gh_policy::{gh_graphql_is_mutation, gh_path_valid, gh_repo_from_path, is_repo_path};
    assert_eq!(
        gh_repo_from_path("/repos/OctoCat/demo/issues?state=all"),
        Some(("OctoCat".to_owned(), "demo".to_owned()))
    );
    assert_eq!(
        gh_repo_from_path("/repos/octo%63at/demo/issues"),
        Some(("octocat".to_owned(), "demo".to_owned()))
    );
    assert!(gh_repo_from_path("/repos/octocat/demo%2fevil/issues").is_none());
    assert!(gh_repo_from_path("/repos/../demo/issues").is_none());
    assert!(gh_repo_from_path("/graphql").is_none());
    assert!(is_repo_path("/repos/octocat/demo/issues"));
    assert!(is_repo_path("/REPOS/octocat/demo"));
    assert!(!is_repo_path("/user/repos"));
    assert!(!is_repo_path("/graphql"));
    assert!(gh_graphql_is_mutation(Some(&json!({"query":"mutation Foo { x }"}))));
    assert!(!gh_graphql_is_mutation(Some(&json!({"query":"query Foo { x }"}))));
    assert!(gh_graphql_is_mutation(None));
    assert!(gh_path_valid("/repos/octocat/demo"));
    assert!(!gh_path_valid("//evil/repos"));
}
