#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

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
    let db = Db::memory();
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

fn mint(db: &Db, session: &str, kind: &str, intent: bool, deadline: Option<u64>, now: i64) -> (String, String, String) {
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
                scope: GitScopes { read: true, intent },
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
    let (handle, capability, invocation_id) = mint(&db, "root", "user", true, Some(1000), 10);
    assert!(valid_handle_shape(&handle));
    assert!(valid_capability_shape(&capability));
    assert_ne!(capability, handle);
    assert_ne!(capability_digest(&capability), capability_digest(&handle));
    assert!(constant_time_equal(&capability_digest(&capability), &capability_digest(&capability)));
    let stored = db
        .rows(
            "SELECT capability_digest FROM git_invocation WHERE invocation_id=?",
            vec![json!(invocation_id).into()],
        )
        .unwrap();
    assert_eq!(stored[0]["capability_digest"], capability_digest(&capability));
    let (inv, binding) = db.verify_capability(&capability, 20).unwrap();
    assert_eq!(inv.invocation_id, invocation_id);
    assert_eq!(binding.owner, "octocat");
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

#[test]
fn provider_handle_redeems_once_and_allows_one_active_permit() {
    let db = memory();
    bind(&db, "root", "https://github.com/octocat/demo.git", 1);
    let binding = db.load_binding("root").unwrap().unwrap();
    let (handle, _invocation) = db
        .create_pending_invocation(
            PendingInvocation {
                session_id: "root",
                logical_session_id: "root",
                root_session_id: "root",
                workspace_session_id: "root",
                kind: "user",
                turn_id: None,
                call_id: None,
                external: false,
                scope: GitScopes { read: true, intent: false },
                deadline_ms: Some(60_000),
                now: 1,
            },
            &binding,
        )
        .unwrap();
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
    assert_eq!(
        db.issue_permit(permit_for(
            &inv.invocation_id,
            "1111111111111111111111111111111111111111",
            "3333333333333333333333333333333333333333",
            11
        ))
        .unwrap_err()
        .status,
        409
    );
    assert!(db.close_invocation(&handle, 12).unwrap().is_some());
    assert_eq!(db.verify_capability(&capability, 13).unwrap_err().status, 403);
}

#[test]
fn permit_claim_is_exact_tuple_single_use_and_expires() {
    let db = memory();
    bind(&db, "root", "https://github.com/octocat/demo.git", 1);
    let (_, capability, invocation_id) = mint(&db, "root", "user", true, Some(100_000), 1);
    let old_oid = "1111111111111111111111111111111111111111";
    let new_oid = "2222222222222222222222222222222222222222";
    let permit = db
        .issue_permit(NewPermit {
            invocation_id: &invocation_id,
            decision_id: Some("decision-1"),
            write_request_id: Some("write-1"),
            authorization: "approved_once",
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
            now: 10,
        })
        .unwrap();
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
                invocation_id: &invocation_id,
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
    let claimed = db
        .claim_permit(ClaimTuple {
            invocation_id: &invocation_id,
            binding_generation: 1,
            credential_generation: 0,
            policy_revision: 0,
            owner: "octocat",
            repo: "demo",
            ref_name: "refs/heads/feature/test",
            old_oid,
            new_oid,
            now: 20,
        })
        .unwrap();
    assert_eq!(claimed.permit_id, permit.permit_id);
    assert_eq!(claimed.state, "claimed");
    assert_eq!(
        db.claim_permit(ClaimTuple {
            invocation_id: &invocation_id,
            binding_generation: 1,
            credential_generation: 0,
            policy_revision: 0,
            owner: "octocat",
            repo: "demo",
            ref_name: "refs/heads/feature/test",
            old_oid,
            new_oid,
            now: 21,
        })
        .unwrap_err()
        .status,
        403
    );
    let (_, _, second_invocation) = mint(&db, "root", "dispatch", true, Some(1_000_000), 30);
    let _second = db
        .issue_permit(NewPermit {
            invocation_id: &second_invocation,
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
            now: 40,
        })
        .unwrap();
    assert_eq!(
        db.claim_permit(ClaimTuple {
            invocation_id: &second_invocation,
            binding_generation: 1,
            credential_generation: 0,
            policy_revision: 0,
            owner: "octocat",
            repo: "demo",
            ref_name: "refs/heads/feature/test",
            old_oid,
            new_oid,
            now: 40 + PERMIT_CLAIM_WINDOW_MS as i64,
        })
        .unwrap_err()
        .status,
        403
    );
    let _ = capability;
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

#[test]
fn pinned_dispatch_invocation_rejects_replaced_instance_and_finishes_once() {
    let db = memory();
    bind(&db, "root", "https://github.com/octocat/demo.git", 1);
    let binding = db.load_binding("root").unwrap().unwrap();
    let (handle, row) = db
        .create_pending_invocation(
            PendingInvocation {
                session_id: "root",
                logical_session_id: "root",
                root_session_id: "root",
                workspace_session_id: "root",
                kind: "dispatch",
                turn_id: None,
                call_id: None,
                external: false,
                scope: GitScopes {
                    read: true,
                    intent: true,
                },
                deadline_ms: Some(60_000),
                now: 1,
            },
            &binding,
        )
        .unwrap();
    let pinned = RedeemTarget {
        provider_id: "cloudflare",
        provider_service: "service.sandbox.cloudflare",
        instance_id: "instance-1",
        instance_generation: 1,
        boot_id: Some("boot-1"),
    };
    db.pin_invocation_target(&row.invocation_id, &pinned).unwrap();
    let replaced = RedeemTarget {
        instance_id: "instance-2",
        ..pinned
    };
    assert_eq!(db.redeem_handle(&handle, &replaced, None, 2).unwrap_err().status, 409);
    let (_, capability) = db.redeem_handle(&handle, &pinned, None, 3).unwrap();
    let accepted = db
        .issue_permit(NewPermit {
            invocation_id: &row.invocation_id,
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
            invocation_id: &row.invocation_id,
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

#[test]
fn helper_env_rewrites_only_the_bound_github_repository() {
    let remote = "https://worker.example/git/v1/do/octocat/demo.git";
    let env = super::helper_env::helper_env(remote, "octocat", "demo", "ngit1_test".to_owned());
    assert_eq!(env["NACHO_GIT_REMOTE_URL"], remote);
    let count: usize = env["GIT_CONFIG_COUNT"].parse().unwrap();
    let entries: Vec<(String, String)> = (0..count)
        .map(|index| {
            (
                env.get(&format!("GIT_CONFIG_KEY_{index}")).unwrap().clone(),
                env.get(&format!("GIT_CONFIG_VALUE_{index}")).unwrap().clone(),
            )
        })
        .collect();
    let key = "url.https://worker.example/git/v1/do/octocat/demo.git.insteadOf";
    let rewrites: Vec<&str> = entries
        .iter()
        .filter(|(entry_key, _)| entry_key == key)
        .map(|(_, value)| value.as_str())
        .collect();
    assert_eq!(rewrites.len(), 6);
    assert!(rewrites.contains(&"https://github.com/octocat/demo.git"));
    assert!(rewrites.contains(&"https://github.com/octocat/demo"));
    assert!(rewrites.contains(&"git@github.com:octocat/demo.git"));
    assert!(rewrites.contains(&"git@github.com:octocat/demo"));
    assert!(rewrites.contains(&"ssh://git@github.com/octocat/demo.git"));
    assert!(rewrites.contains(&"ssh://git@github.com/octocat/demo"));
    assert!(!rewrites.contains(&"https://github.com/"));
    assert!(entries.iter().any(|(entry_key, value)| {
        entry_key == "credential.useHttpPath" && value == "true"
    }));
}
