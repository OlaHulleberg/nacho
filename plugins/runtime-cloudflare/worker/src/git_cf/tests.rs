#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use serde_json::json;

use super::binding::UpsertBinding;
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
    (root, session): (&str, &str),
    kind: &str,
    deadline: Option<u64>,
    now: i64,
) -> (String, String, String) {
    let pending = PendingInvocation {
        session_id: session,
        logical_session_id: session,
        root_session_id: root,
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
    };
    let (handle, _) = match db.load_binding(session).unwrap() {
        Some(binding) => db.create_pending_invocation(pending, &binding),
        None => db.create_unbound_invocation(pending, (7, 3)),
    }
    .unwrap();
    let (row, capability) = db
        .redeem_handle(
            &handle,
            &RedeemTarget {
                provider_id: "cloudflare",
                provider_service: "service.sandbox.cloudflare",
                instance_id: session,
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
fn sandbox_capability_pins_only_the_child_workspace() {
    let db = memory();
    for session in ["parent", "child"] {
        bind(&db, session, "https://github.com/octocat/demo.git", 1);
    }
    mint(&db, ("parent", "parent"), "user", None, 2);
    let (_, capability, _) = mint(&db, ("parent", "child"), "user", None, 3);
    let (row, binding) = db.verify_capability(&capability, 4).unwrap();
    assert_eq!(row.root_session_id, "parent");
    assert_eq!(row.workspace_session_id, "child");
    let before_expiry = row.deadline_ms as i64 - 1;
    let renewed = db
        .verify_or_renew_capability(&capability, before_expiry, (7, 3))
        .unwrap()
        .0;
    assert!(renewed.deadline_ms > row.deadline_ms);
    db.close_invocation(&capability, before_expiry + 1).unwrap();
    assert_eq!(
        db.verify_or_renew_capability(&capability, before_expiry + 2, (7, 3))
            .unwrap_err()
            .status,
        403
    );
    let binding = binding.unwrap();
    assert_eq!(binding.session_id, "child");
    assert_eq!(binding.instance_id, "child");
    assert_eq!(
        db.load_binding("parent").unwrap().unwrap().instance_id,
        "parent"
    );
}

#[test]
fn capability_is_single_audience_bound_and_expires() {
    let db = memory();
    bind(&db, "root", "https://github.com/octocat/demo.git", 1);
    let (handle, capability, invocation_id) = mint(&db, ("root", "root"), "user", Some(1000), 10);
    assert!(valid_handle_shape(&handle));
    assert!(valid_capability_shape(&capability));
    assert_ne!(capability, handle);
    assert_ne!(capability_digest(&capability), capability_digest(&handle));
    assert!(constant_time_equal(
        &capability_digest(&capability),
        &capability_digest(&capability)
    ));
    let stored = db
        .rows(
            "SELECT capability_digest FROM git_invocation WHERE invocation_id=?",
            vec![json!(invocation_id)],
        )
        .unwrap();
    assert_eq!(
        stored[0]["capability_digest"],
        capability_digest(&capability)
    );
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
    assert_eq!(
        db.verify_or_renew_capability(&capability, 2000, (7, 3))
            .unwrap_err()
            .status,
        403
    );
}

#[test]
fn permit_claim_is_exact_tuple_single_use_and_expires() {
    let db = memory();
    bind(&db, "root", "https://github.com/octocat/demo.git", 1);
    let (_, _, invocation_id) = mint(&db, ("root", "root"), "user", Some(100_000), 1);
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
    let (_, _, second_invocation) = mint(&db, ("root", "root"), "dispatch", Some(1_000_000), 30);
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

#[test]
fn unbound_grants_cannot_renew_after_credentials_change() {
    let db = memory();
    let (_, capability, _) = mint(&db, ("session", "session"), "user", None, 1);
    assert!(
        db.verify_or_renew_capability(&capability, 2, (7, 3))
            .is_ok()
    );
    assert!(
        db.verify_or_renew_capability(&capability, 3, (7, 4))
            .is_err()
    );
    assert_eq!(
        db.verify_or_renew_capability(&capability, 4, (8, 3))
            .unwrap_err()
            .status,
        403
    );
}
